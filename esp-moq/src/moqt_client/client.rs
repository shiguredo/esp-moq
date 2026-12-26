//! MOQT クライアント本体と、ドライバーを保持する駆動 API

use std::borrow::Cow;
use std::future::Future;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Instant;

use shiguredo_moqt::{
    message::common::Location, message_parameter::AuthorizationToken, session::core::Session,
    session::types::SubscriptionState,
};

use crate::error::Result;
use crate::quic::TransportMetrics;
use crate::transport::StreamHandle;

use super::data_plane::DataPlaneHandle;
use super::driver::{DriverSlot, SessionDriver, lock_session};
use super::event::ClientEvent;

/// publisher / subscriber 共通の MOQT クライアント (Session ドライバ)
pub struct MoqtClient {
    /// URL の MSF fragment (`#msf:...&cat=...`) から取り出した認可トークン
    ///
    /// PUBLISH / SUBSCRIBE / FETCH / REQUEST_UPDATE には [`with_auth_parameters`] が
    /// この一覧をすべて載せる。SETUP に載せる分はここではなく、`establish_*` の
    /// `cat_tokens` 引数から `shiguredo_moqt::parameter::build_client_setup_options` が別に組み立てる。
    pub(super) auth_tokens: Vec<AuthorizationToken>,
    /// `tick` / `tick_now` の時刻起点
    ///
    /// Session の deadline は単調増加ミリ秒で管理される。クライアントごとに起点を持ち、
    /// 受信待ちの内部ループでも `tick_now` を呼べるようにする。
    pub(super) tick_epoch: Instant,
    pub(super) session: Arc<StdMutex<Session>>,
    pub(super) handle: StreamHandle,
    pub(super) data_plane: DataPlaneHandle,
    /// 処理開始時に所有権を移す間を除いて、常にドライバーか実行中の処理を保持する。
    pub(super) driver: Option<DriverSlot>,
}

impl MoqtClient {
    /// ストリーム開設用ハンドルのクローン
    pub fn handle(&self) -> StreamHandle {
        self.handle.clone()
    }

    /// QUIC 接続の現在の性能指標を返す
    ///
    /// BBR 系の輻輳制御の帯域推定、パスごとの RTT / cwnd / pacing、接続全体の
    /// 損失と DATAGRAM 破棄を返す。アプリのビットレート制御や音声品質の監視に使う。
    pub async fn transport_metrics(&self) -> TransportMetrics {
        self.handle.transport_metrics().await
    }

    /// 終端済み subscription の cleanup 状態を返す
    ///
    /// `Session::subscription_cleanup_ready` の値 (Subscription::cleanup_ready の結果) を
    /// そのまま返す。`None` は Session にその request id の subscription が無いこと
    /// (回収済み / 未知の request id) を表す。`Some(true)` は open な受信 stream が 0 で、
    /// drain timer 満了または PUBLISH_DONE の Stream Count 超過に達したことを表す。
    ///
    /// 終端済み subscription の回収 (`forget_ready_requests`) はこの値を見て行う
    /// (`pending_publish_done` は Publisher 起点の経路にのみ現れるため、Subscriber では
    /// `Some(true)` の直後に cleanup が回収する)。
    pub fn subscription_cleanup_ready(&self, request_id: u64) -> Option<bool> {
        let session = lock_session(&self.session);
        session.subscription_cleanup_ready(request_id)
    }

    /// data plane 通知用ハンドルのクローン
    pub fn data_plane(&self) -> DataPlaneHandle {
        self.data_plane.clone()
    }

    /// peer が SETUP で送ったオプションを返す (SETUP 未受信なら `None`)
    ///
    /// draft-ietf-moq-transport-23 §6.3.2 (Extension Negotiation): 拡張は SETUP の Option で
    /// ネゴシエートする。ライブラリの `SetupOptions` を clone して返すため、呼び出し側は
    /// `iter` / `moqt_implementation` などで peer の宣言を読める。
    pub fn peer_setup_options(&self) -> Option<shiguredo_moqt::parameter::SetupOptions> {
        lock_session(&self.session).peer_setup_options().cloned()
    }

    /// 次のイベントを返す
    ///
    /// session の注目イベント (GoawayReceived / GoawayDrainReady / CloseSession / PeerClosed /
    /// PublishDoneReceived / ResetDataStream / OpenFillFetchStream / FetchOkReceived /
    /// TrackStatusUnsupported / RequestErrorReceived / RequestOkReceived) に加えて、peer (MOQT relay) から
    /// 届いた要求を [`ClientEvent::Request`]、REQUEST_UPDATE を [`ClientEvent::RequestUpdate`] として返す。
    /// 未処理の要求が溜まっている場合はそちらを優先して返す (アプリ向けキュー
    /// (`incoming_updates` / `incoming_requests`) は notable イベントより優先する)。
    /// REQUEST_UPDATE は応答を待たせると peer の control message timeout を招くため、
    /// 要求より先に返す。
    ///
    /// Session のイベントは `drain_events` で I/O 操作へ変換し、配送対象
    /// (`is_notable_event`) は `notable_events` 経由で返す。
    ///
    /// `RequestErrorReceived` は FETCH に限らず、自側が送った SUBSCRIBE / PUBLISH /
    /// TRACK_STATUS / REQUEST_UPDATE の拒否でも届く。`subscribe_track` / `publish_track` は
    /// 同期 API として戻り値でも失敗を返すため、同じ request の拒否がこのイベントでも
    /// 届き得る (戻り値は同期 API の失敗、イベントはセッションの通知であり、Retry Interval と
    /// Error Details はイベントにだけ載る)。
    /// `RequestOkReceived` は自側が送った PUBLISH などの受理であり、応答を待たずに
    /// 送った派生 PUBLISH の送信先登録に使う。
    ///
    /// `tokio::select!` の分岐が破棄されても、受信した入力や送出途中の指示は失われない。
    /// 次の駆動時には、保留中の I/O を最初から繰り返さず、続きから処理する。
    pub async fn next_event(&mut self) -> Result<Option<ClientEvent>> {
        loop {
            self.finish_driver_work().await?;
            let driver = self.idle_driver();
            if let Some(update) = driver.incoming_updates.pop_front() {
                return Ok(Some(ClientEvent::RequestUpdate(update)));
            }
            if let Some(request) = driver.incoming_requests.pop_front() {
                return Ok(Some(ClientEvent::Request(request)));
            }
            self.drain_events().await?;
            let driver = self.idle_driver();
            // 同じ drain で積まれた更新要求は CloseSession 等より先に配送する。
            if !driver.incoming_updates.is_empty() || !driver.incoming_requests.is_empty() {
                continue;
            }
            if let Some(event) = driver.notable_events.pop_front() {
                return Ok(Some(ClientEvent::Session(event)));
            }
            self.pump_once().await?;
        }
    }

    /// Session::tick を呼び出す (GOAWAY_TIMEOUT の deadline 判定)
    ///
    /// 同期 API のため `drain_events` を呼べない。request の回収は Session のイベントを
    /// I/O へ変換し終えた後にだけ行う契約であり (`forget_ready_requests` /
    /// `cleanup_closed_requests` 参照)、
    /// ここでは行わない。
    pub fn tick(&mut self, now_ms: u64) {
        self.data_plane.with_session(|session| session.tick(now_ms));
    }

    /// クライアント生成時からの経過時間で [`Session::tick`] を呼び出す
    ///
    /// `tick` は呼び出し側が単調増加ミリ秒を渡す設計だが、受信待ちの内部ループ
    /// (`Self::wait_subscription_resolved`) はアプリの tick 周期に依存できない。
    /// 本メソッドでクライアント自身の起点から時刻を進める。
    pub fn tick_now(&mut self) {
        let now_ms = self.tick_epoch.elapsed().as_millis() as u64;
        self.tick(now_ms);
    }

    /// 制御メッセージ応答待ちタイムアウト (ms) を取得する
    pub fn control_message_timeout_ms(&self) -> Option<u64> {
        let session = lock_session(&self.session);
        session.control_message_timeout_ms()
    }

    /// 制御メッセージ応答待ちタイムアウト (ms) を設定する
    pub fn set_control_message_timeout_ms(&mut self, timeout_ms: Option<u64>) {
        let mut session = lock_session(&self.session);
        session.set_control_message_timeout_ms(timeout_ms);
    }

    /// 指定 Request ID の subscription の Start Location を取得する
    ///
    /// 解決済みの Location Filter の Start Location を返す。Location Filter が無い (unfiltered)
    /// 場合と該当 subscription が無い場合はどちらも `None` を返す。
    /// この値は REQUEST_UPDATE で更新されうるため、Subgroup の終端方法を決める側
    /// (draft-ietf-moq-transport-23 §11.3.2 (Closing Subgroup Streams)) が時点を決めて読む。
    pub fn subscription_filter_start(&self, request_id: u64) -> Option<Location> {
        let session = lock_session(&self.session);
        session.subscription(request_id)?.filter_start
    }

    /// 指定 Request ID の購読が確立済みか
    ///
    /// 購読が終端済み、または回収済みの場合は false を返す。relay が購読をキャンセルした
    /// 後もアプリが保持している購読一覧を使い続けないよう、送信前に確認する。
    pub fn subscription_is_established(&self, request_id: u64) -> bool {
        let session = lock_session(&self.session);
        session
            .subscription(request_id)
            .is_some_and(|subscription| subscription.state == SubscriptionState::Established)
    }

    /// Data Stream タイムアウト (ms) を取得する
    pub fn data_stream_timeout_ms(&self) -> Option<u64> {
        let session = lock_session(&self.session);
        session.data_stream_timeout_ms()
    }

    /// Data Stream タイムアウト (ms) を設定する
    pub fn set_data_stream_timeout_ms(&mut self, timeout_ms: Option<u64>) {
        let mut session = lock_session(&self.session);
        session.set_data_stream_timeout_ms(timeout_ms);
    }

    /// セッションを明示的にクローズする
    ///
    /// `Session::close` を呼び出し、`CloseSession` イベントを drain して
    /// transport 層に接続クローズを伝える。`reason` には静的な英語文言だけでなく、
    /// アプリが組み立てた動的な文字列も渡せる。
    pub async fn close(&mut self, code: u64, reason: impl Into<Cow<'static, str>>) -> Result<()> {
        let reason = reason.into();
        {
            let mut session = lock_session(&self.session);
            session.close(code, reason.clone());
        }
        self.drain_events().await?;
        // コード 0 以外はエラー終了なので "gracefully" とは出さない。
        // アプリ側が `Session closed: {:#x} {}` を警告として記録するため、
        // ここでは通常終了と同じ info を出さず debug に留める
        if code == 0 {
            tracing::info!("Session closed gracefully");
        } else {
            tracing::debug!("Session close sent: {code:#x} {reason}");
        }
        Ok(())
    }

    pub(super) fn idle_driver(&mut self) -> &mut SessionDriver {
        match self.driver.as_mut() {
            Some(DriverSlot::Idle(driver)) => driver,
            _ => unreachable!("driver still has in-flight work"),
        }
    }

    /// ドライバーを所有する Future を、現在の API 呼び出しではなくクライアントへ格納する。
    /// 受信確定後には await を挟まず、I/O 開始前に必ず格納を済ませる。
    pub(super) fn start_driver_work<F>(&mut self, work: impl FnOnce(Box<SessionDriver>) -> F)
    where
        F: Future<Output = (Box<SessionDriver>, Result<()>)> + Send + Sync + 'static,
    {
        let Some(DriverSlot::Idle(driver)) = self.driver.take() else {
            unreachable!("driver work already in progress");
        };
        self.driver = Some(DriverSlot::Working(Box::pin(work(driver))));
    }

    pub(super) async fn finish_driver_work(&mut self) -> Result<()> {
        let Some(DriverSlot::Working(work)) = self.driver.as_mut() else {
            return Ok(());
        };
        let (driver, result) = work.await;
        self.driver = Some(DriverSlot::Idle(driver));
        result
    }

    pub(super) async fn drain_events(&mut self) -> Result<()> {
        self.finish_driver_work().await?;
        self.start_driver_work(|mut driver| async move {
            let result = driver.drain_events().await;
            (driver, result)
        });
        self.finish_driver_work().await
    }

    pub(super) async fn pump_once(&mut self) -> Result<()> {
        self.finish_driver_work().await?;
        let input = self.idle_driver().receive().await;
        self.start_driver_work(move |mut driver| async move {
            let result = driver.handle_input(input).await;
            (driver, result)
        });
        self.finish_driver_work().await
    }

    pub(super) async fn reset_request(
        &mut self,
        request_id: u64,
        stop_sending: bool,
    ) -> Result<()> {
        // 呼び出し側が Session を更新した時点で idle のため、待機せずに処理を確定する。
        self.start_driver_work(move |mut driver| async move {
            let result = driver.reset_request(request_id, stop_sending).await;
            (driver, result)
        });
        self.finish_driver_work().await
    }
}
