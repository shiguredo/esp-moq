//! data stream と datagram を Session の data plane へ結び付けるハンドル

use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use tokio::sync::{Notify, oneshot};

use shiguredo_moqt::session::types::{
    DatagramAcceptance, FetchHeaderAcceptance, RecvDataStreamError, SendRequestError,
    TrackDataAcceptance,
};
use shiguredo_moqt::stream::decoder::DecodedFetchEntry;
use shiguredo_moqt::{
    message::common::Location, session::core::Session, session::types::DataStreamId,
    session::types::RequestStreamEnd, stream::decoder::DecodedSubgroupObject,
    stream::fetch::FetchHeader, stream::subgroup::SubgroupHeader,
};

use crate::error::{Result, TransportError};

use super::control::StopSendingSignals;
use super::driver::lock_session;
use super::event::ObjectFilterOutcome;
use super::fetch_headers::{
    FetchHeaderRegistration, FetchHeaderResolution, PendingFetchHeader, PendingFillHeaders,
    discard_pending_fill_header, lock_pending_fill_headers, resolve_pending_fill_header,
};

/// data stream から Session の data plane を駆動するためのハンドル
#[derive(Clone)]
pub struct DataPlaneHandle {
    pub(super) session: Arc<StdMutex<Session>>,
    /// Session が指示した受信 data stream の STOP_SENDING
    pub(super) stop_sending: Arc<StopSendingSignals>,
    /// 対応 PUBLISH の受理待ちで保留している FETCH_HEADER
    ///
    /// `MoqtClient` と共有する。PUBLISH の受理は制御メッセージの受信側で観測されるため、
    /// 同じ集合を両者から更新できる必要がある。
    pub(super) pending_fill_headers: Arc<StdMutex<PendingFillHeaders>>,
    pub(super) events_ready: Arc<Notify>,
}

impl DataPlaneHandle {
    pub(super) fn new(
        session: Arc<StdMutex<Session>>,
        stop_sending: Arc<StopSendingSignals>,
        pending_fill_headers: Arc<StdMutex<PendingFillHeaders>>,
    ) -> Self {
        Self {
            session,
            stop_sending,
            pending_fill_headers,
            events_ready: Arc::new(Notify::new()),
        }
    }

    pub(super) fn with_session<T>(&self, operation: impl FnOnce(&mut Session) -> T) -> T {
        let (result, has_events) = {
            let mut session = lock_session(&self.session);
            let result = operation(&mut session);
            (result, session.has_pending_events())
        };
        if has_events {
            // notify_one は受信待機の登録前でも許可を 1 つ保持する。キューの空を確認した直後に
            // 別タスクがイベントを追加しても、制御ドライバーは通信なしで再開できる。
            self.events_ready.notify_one();
        }
        result
    }

    /// Session が指示した STOP_SENDING を待つ
    ///
    /// draft-ietf-moq-transport-23 §12.2 (Session Termination Codes): open な subgroup stream で
    /// 新しい object header を待って timeout した場合、Session はセッションを閉じず
    /// [`SessionEvent::StopSendingDataStream`](shiguredo_moqt::session::types::SessionEvent::StopSendingDataStream) を発行する。購読状態の削除
    /// (`Session::forget_subscription`、§9.9 (PUBLISH_DONE)) と subscriber 役 subscription への
    /// REQUEST_ERROR 送信 (§9.8 (PUBLISH)) でも同じイベントが発行される。受信タスクは
    /// `stream.receive_chunk()` と併せて本 future を select し、完了したら
    /// `transport::RecvStream::stop_sending` に本メソッドが返す error code を渡す。
    /// 既に指示済みの場合は即座に返る。
    pub async fn wait_data_stream_stop_sending(&self, stream_id: DataStreamId) -> u64 {
        self.stop_sending.wait(stream_id.0).await
    }

    /// 受信 data stream の STOP_SENDING 指示の登録を破棄する
    ///
    /// 受信タスクの読み取り終了時に呼ぶ。登録を残すと指示が出た stream 数に比例して
    /// メモリが増える。待機中のタスクがある間に呼ぶと、その待機は以後の指示を観測できないため、
    /// 読み取りを終えてから呼ぶこと。指示より先に読み取りが終わった stream では登録が残りうるが、
    /// その場合の `request` は新しい登録を作るだけで、既に終了した stream には影響しない。
    pub fn clear_data_stream_stop_sending(&self, stream_id: DataStreamId) {
        self.stop_sending.clear(stream_id.0);
    }

    /// subgroup stream open を Session に通知する
    pub fn send_subgroup_header(
        &self,
        stream_id: DataStreamId,
        request_id: u64,
        header: &SubgroupHeader,
    ) -> Result<()> {
        self.with_session(|session| {
            session
                .send_subgroup_header(stream_id, request_id, header)
                .map_err(|e| TransportError::Internal(format!("send_subgroup_header: {e}")))
        })
    }

    /// subgroup object を Session に通知し、フィルタ評価の結果を返す
    ///
    /// `SendRequestError::LocalFilterMismatch` (フィルタ不通過) と
    /// `SendRequestError::LocalSubgroupTimeout` (再送時の delivery timeout 超過) は `Skip`
    /// として返し、呼び出し側はワイヤ送信をスキップして処理を続ける。timeout 超過時は
    /// Session が `SessionEvent::ResetDataStream` (`STREAM_DELIVERY_TIMEOUT`) を発行しており、
    /// I/O 層が当該 stream を reset する。その他のエラーは伝播する。
    pub fn send_subgroup_object(
        &self,
        stream_id: DataStreamId,
        object_id: u64,
        properties_bytes: Option<&[u8]>,
    ) -> Result<ObjectFilterOutcome> {
        self.with_session(|session| {
            match session.send_subgroup_object(stream_id, object_id, properties_bytes) {
                Ok(()) => Ok(ObjectFilterOutcome::Pass),
                Err(
                    SendRequestError::LocalFilterMismatch | SendRequestError::LocalSubgroupTimeout,
                ) => Ok(ObjectFilterOutcome::Skip),
                Err(e) => Err(TransportError::Internal(format!(
                    "send_subgroup_object: {e}"
                ))),
            }
        })
    }

    /// Object Datagram 送信を Session に通知し、フィルタ評価の結果を返す
    ///
    /// `SendRequestError::LocalFilterMismatch` (フィルタ不通過) は `Skip` として返し、
    /// 呼び出し側はワイヤ送信をスキップする。その他のエラーは伝播する。
    ///
    /// `end_of_group` は Object Datagram の END_OF_GROUP bit に対応する
    /// (draft-ietf-moq-transport-23 §11.2.1 (Object Datagram))。
    pub fn send_object_datagram(
        &self,
        request_id: u64,
        group_id: u64,
        object_id: u64,
        properties_data: Option<Vec<u8>>,
        status: Option<u64>,
        end_of_group: bool,
    ) -> Result<ObjectFilterOutcome> {
        self.with_session(|session| {
            match session.send_object_datagram(
                request_id,
                group_id,
                object_id,
                properties_data,
                status,
                end_of_group,
            ) {
                Ok(()) => Ok(ObjectFilterOutcome::Pass),
                Err(SendRequestError::LocalFilterMismatch) => Ok(ObjectFilterOutcome::Skip),
                Err(e) => Err(TransportError::Internal(format!(
                    "send_object_datagram: {e}"
                ))),
            }
        })
    }

    /// uni data stream close を Session に通知する (publisher 側)
    pub fn send_data_stream_closed(
        &self,
        stream_id: DataStreamId,
        end: RequestStreamEnd,
    ) -> Result<()> {
        self.with_session(|session| {
            session
                .send_data_stream_closed(stream_id, end)
                .map_err(|e| TransportError::Internal(format!("send_data_stream_closed: {e}")))
        })
    }

    /// FETCH 応答用 uni stream の open を Session に通知する (publisher 側)
    ///
    /// draft-ietf-moq-transport-23 §11.4.1 (Fetch Header): FETCH_OK を返した publisher は
    /// 要求の Request ID を載せた FETCH_HEADER で応答 stream を開く。
    pub fn send_fetch_header(&self, stream_id: DataStreamId, request_id: u64) -> Result<()> {
        self.with_session(|session| {
            session
                .send_fetch_header(stream_id, request_id)
                .map_err(|e| TransportError::Internal(format!("send_fetch_header: {e}")))
        })
    }

    /// fill fetch stream の open を Session に通知する (publisher 側)
    ///
    /// draft-ietf-moq-transport-23 §3.4 (Fill Semantics) / §11.4.1 (Fetch Header):
    /// `SessionEvent::OpenFillFetchStream` を受けた publisher は uni stream を開き、起因
    /// メッセージの Request ID を載せた FETCH_HEADER を書く。`fill_request_id` には
    /// FETCH_HEADER に載せた値 (= `SessionEvent::OpenFillFetchStream::request_id`) を渡す。
    pub fn send_fill_fetch_header(
        &self,
        stream_id: DataStreamId,
        fill_request_id: u64,
    ) -> Result<()> {
        self.with_session(|session| {
            session
                .send_fill_fetch_header(stream_id, fill_request_id)
                .map_err(|e| TransportError::Internal(format!("send_fill_fetch_header: {e}")))
        })
    }

    /// FETCH 応答 stream 上の Object 送信を Session に通知する (publisher 側)
    ///
    /// `location` は要求範囲の検証に使う (draft-ietf-moq-transport-23 §3.3.1)。
    /// 範囲外なら `LocalFilterMismatch` 由来のエラーになる。
    pub fn send_fetch_object(&self, stream_id: DataStreamId, location: &Location) -> Result<()> {
        self.with_session(|session| {
            session
                .send_fetch_object(stream_id, location)
                .map_err(|e| TransportError::Internal(format!("send_fetch_object: {e}")))
        })
    }

    /// FETCH 応答 stream 上の End of Range 送信を Session に通知する (publisher 側)
    ///
    /// End of Range は Object ではないため Location 検証は行わない
    /// (draft-ietf-moq-transport-23 §11.4.2 (End of Range))。
    pub fn send_fetch_end_of_range(&self, stream_id: DataStreamId) -> Result<()> {
        self.with_session(|session| {
            session
                .send_fetch_end_of_range(stream_id)
                .map_err(|e| TransportError::Internal(format!("send_fetch_end_of_range: {e}")))
        })
    }

    /// FETCH 応答 stream の終端を Session に通知する (publisher 側)
    pub fn send_fetch_data_stream_closed(&self, stream_id: DataStreamId) -> Result<()> {
        self.with_session(|session| {
            session
                .send_fetch_data_stream_closed(stream_id)
                .map_err(|e| {
                    TransportError::Internal(format!("send_fetch_data_stream_closed: {e}"))
                })
        })
    }

    /// uni data stream の type を Session に通知する (subscriber 側)
    pub fn recv_data_stream_type(&self, stream_id: DataStreamId, stream_type: u64) -> Result<()> {
        self.with_session(
            |session| match session.recv_data_stream_type(stream_id, stream_type) {
                Ok(_) => Ok(()),
                Err(RecvDataStreamError::BeforeSessionEstablished) => {
                    Err(TransportError::Internal(
                        "data stream arrived before session established".to_string(),
                    ))
                }
                Err(RecvDataStreamError::InvalidInput(e) | RecvDataStreamError::Session(e)) => Err(
                    TransportError::Internal(format!("recv_data_stream_type: {e}")),
                ),
            },
        )
    }

    /// subgroup header を Session に通知する (subscriber 側)
    pub fn recv_subgroup_header(
        &self,
        stream_id: DataStreamId,
        header: &SubgroupHeader,
    ) -> Result<TrackDataAcceptance> {
        self.with_session(|session| {
            session
                .recv_subgroup_header(stream_id, header)
                .map_err(|e| TransportError::Internal(format!("recv_subgroup_header: {e}")))
        })
    }

    /// subgroup object を Session に通知する (subscriber 側)
    ///
    /// 戻り値は帰属判定 (`Accepted` / `FilteredOut` / `Discarded`)。`FilteredOut` /
    /// `Discarded` の object も wire 上は payload を持つため、呼び出し側は payload を
    /// 読み出して消費する。header 受理済み stream では `UnknownTrackAlias` を返さない。
    pub fn recv_subgroup_object(
        &self,
        stream_id: DataStreamId,
        object: &DecodedSubgroupObject,
    ) -> Result<TrackDataAcceptance> {
        self.with_session(|session| {
            session
                .recv_subgroup_object(stream_id, object)
                .map_err(|e| TransportError::Internal(format!("recv_subgroup_object: {e}")))
        })
    }

    /// fetch header を Session に通知する (subscriber 側)
    ///
    /// draft-ietf-moq-transport-23 §11.4.1 (Fetch Header) / §3.4.1 (Opening and Closing Fill
    /// Fetch Streams): FETCH_HEADER の Request ID は FETCH の応答なら FETCH の Request ID、
    /// fill fetch stream なら起因メッセージ (SUBSCRIBE / PUBLISH / REQUEST_UPDATE) の
    /// Request ID である。FILL_PARAMETERS 付き PUBLISH を送った publisher は初回 fill の
    /// fill fetch stream を開くが、PUBLISH の bidi stream と fill fetch stream の到着順序は
    /// 保証されないため、Session が「要求が未登録」を返す場合がある。
    ///
    /// その場合は decode 済みヘッダを Request ID をキーに上限 (64 件)・期限 (5 秒) 付きで保留し、
    /// [`FetchHeaderRegistration::Pending`] を返す。呼び出し側は
    /// [`Self::wait_fetch_header_registration`] で受理を待ち、受理された場合だけ entry の
    /// 処理へ進む。期限・上限を超えた場合は stream を破棄して Session の会計を解放する
    /// (呼び出し側は stream の読み取りを打ち切る)。
    ///
    /// 保留の判定と挿入は pending ロックで原子化し、挿入後にも Session へ再通知する。判定と
    /// 挿入の間に制御メッセージの処理側が PUBLISH を受理して
    /// [`Self::notify_publish_accepted`] を呼んでも、先着した fill を取りこぼさないためである。
    pub fn recv_fetch_header(
        &self,
        stream_id: DataStreamId,
        header: &FetchHeader,
    ) -> Result<FetchHeaderRegistration> {
        // 期限切れの保留を先に片付ける。待機側が期限を観測できないまま (タスクが停止した等)
        // 残った保留で会計とメモリが残らないようにする。entry の状態はルートの
        // `PendingFetchHeaders` が持ち、transport は対になる送信半を取り出して破棄する
        let expired = {
            let mut pending = lock_pending_fill_headers(&self.pending_fill_headers);
            let now_ms = pending.now_ms();
            let expired = pending.state.take_expired(now_ms);
            expired
                .into_iter()
                .map(|entry| {
                    let resolution = pending.senders.remove(&entry.header.request_id);
                    (entry, resolution)
                })
                .collect::<Vec<_>>()
        };
        for (entry, resolution) in expired {
            discard_pending_fill_header(self, entry, resolution);
        }
        let acceptance = self
            .with_session(|session| session.recv_fetch_header(stream_id, header))
            .map_err(|e| TransportError::Internal(format!("recv_fetch_header: {e}")))?;
        if acceptance == FetchHeaderAcceptance::Accepted {
            return Ok(FetchHeaderRegistration::Accepted);
        }
        // 保留の判定と挿入を原子化する。上の Session 判定が「要求が未登録」を返してから
        // 保留表へ挿入するまでの間に、制御メッセージの処理側が PUBLISH を受理して
        // [`resolve_pending_fill_header`] を呼ぶと、保留表に entry が無いため通知が
        // 取りこぼされ、先着した fill が期限切れまで誰にも解決されない。pending ロックを
        // 保持したまま挿入し、その後に Session へ再通知することで、この競合を塞ぐ。
        // pending ロック → Session ロックの順序は既存の discard 経路と同じであり、
        // 逆順 (Session → pending) に取る経路は無いため deadlock しない。
        let mut pending = lock_pending_fill_headers(&self.pending_fill_headers);
        // 同じ Request ID の保留が既にある場合 (peer が同じ要求に対して 2 本目を開いた) は、
        // 古い方を破棄する。Request ID をキーに 1 件だけ保持するため、後着を残す。古い entry の
        // stream を Session の会計からも外すため、挿入前に取り出す
        if let Some(old) = pending.state.resolve(header.request_id) {
            let old_resolution = pending.senders.remove(&header.request_id);
            discard_pending_fill_header(self, old, old_resolution);
        }
        let now_ms = pending.now_ms();
        if let Err(rejected) = pending.state.insert(now_ms, stream_id, header.clone()) {
            drop(pending);
            // 上限超過。保留せずに会計だけ解放し、呼び出し側に破棄させる。返った entry は
            // 集合に加わっていないため、その stream をそのまま解放する
            let _ = self
                .with_session(|session| session.send_data_stream_stop_sending(rejected.stream_id));
            return Ok(FetchHeaderRegistration::Rejected);
        }
        let (resolution, receiver) = oneshot::channel();
        pending.senders.insert(header.request_id, resolution);
        // 待機側のタイムアウトもルートが持つ期限に揃える。保留の期限を 2 箇所で計算すると、
        // 期限切れの判定 (ルート) と待機の打ち切り (transport) がずれるためである
        let deadline_ms = pending
            .state
            .get(header.request_id)
            .map(|entry| entry.deadline_ms)
            .expect("entry inserted just above");
        let deadline = pending.start + Duration::from_millis(deadline_ms);
        // 挿入後に Session へ再通知する。挿入までに PUBLISH が受理されていれば、ここで
        // FETCH_HEADER が受理されて保留は不要になる (受理されずに通知だけが先に走った
        // 場合も、この再通知が拾う)。再通知の結果を受け取るまで pending ロックを保持する
        // ため、通知側は「保留を解決する」か「保留がまだ無いので何もしない」のどちらか
        // になり、両者の間で entry が取り残されることはない。
        let retry = self.with_session(|session| session.recv_fetch_header(stream_id, header));
        match retry {
            Ok(FetchHeaderAcceptance::Accepted) => {
                // Session が受理したため保留は不要である。待機側は作らない
                pending.state.resolve(header.request_id);
                let _ = pending.senders.remove(&header.request_id);
                Ok(FetchHeaderRegistration::Accepted)
            }
            Ok(FetchHeaderAcceptance::RequestNotRegistered) => {
                drop(pending);
                Ok(FetchHeaderRegistration::Pending(PendingFetchHeader {
                    request_id: header.request_id,
                    stream_id,
                    deadline,
                    receiver,
                }))
            }
            Err(e) => {
                // Session が closing へ遷移した。保留は解決されないため取り下げる
                pending.state.resolve(header.request_id);
                let _ = pending.senders.remove(&header.request_id);
                Err(TransportError::Internal(format!("recv_fetch_header: {e}")))
            }
        }
    }

    /// 保留した FETCH_HEADER が受理されるまで待つ
    ///
    /// [`FetchHeaderRegistration::Pending`] を受け取った直後に呼ぶ。PUBLISH が受理されて
    /// Session が FETCH_HEADER を受理した場合は [`FetchHeaderResolution::Accepted`] を返し、
    /// 呼び出し側は entry の処理へ進む。
    ///
    /// 期限 (5 秒) を過ぎても受理されなかった場合は、保留を破棄し Session の会計を解放して
    /// [`FetchHeaderResolution::Discarded`] を返す。呼び出し側は stream の読み取りを打ち切る。
    pub async fn wait_fetch_header_registration(
        &self,
        pending: PendingFetchHeader,
    ) -> FetchHeaderResolution {
        let PendingFetchHeader {
            request_id,
            stream_id,
            deadline,
            mut receiver,
        } = pending;
        match tokio::time::timeout_at(deadline, &mut receiver).await {
            Ok(Ok(resolution)) => return resolution,
            // 送信半が解決を通知せずに破棄された。保留は既に失われている
            Ok(Err(_)) => return FetchHeaderResolution::Discarded,
            // 期限到達
            Err(_) => {}
        }
        // 期限到達と PUBLISH の受理が競合した場合は、送信済みの解決結果を優先する
        if let Ok(resolution) = receiver.try_recv() {
            return resolution;
        }
        // 保留を取り出せた場合だけ表から外す。取り出せない場合は `notify_publish_accepted` 側が
        // 取り出して処理中であり、その結果は使わない (呼び出し側は stream を破棄する)。
        // 同じ Request ID の後着 fill で置き換えられている場合は、その entry を消さないよう
        // stream id を確認する
        {
            let mut pending = lock_pending_fill_headers(&self.pending_fill_headers);
            let is_own = pending
                .state
                .get(request_id)
                .is_some_and(|entry| entry.stream_id == stream_id);
            if is_own {
                // 待機する entry と送信半を表から外す。送信半を残すと解決されない送信半が
                // セッション終了まで溜まる
                pending.state.resolve(request_id);
                let _ = pending.senders.remove(&request_id);
            }
        }
        // Session の会計を解放する。未登録なら no-op であり、競合して解決側が受理済みでも
        // fill fetch stream の会計と DATA_STREAM_TIMEOUT の監視が戻る。逆にここが先に通った
        // 場合、解決側の再通知は未知 stream id のエラーとなり受理されない (セッションは閉じない)
        {
            let _ = self.with_session(|session| session.send_data_stream_stop_sending(stream_id));
        }
        FetchHeaderResolution::Discarded
    }

    /// PUBLISH が受理されたことを保留中の FETCH_HEADER へ通知する
    ///
    /// 制御メッセージの処理側が PUBLISH を Session に受理させた直後に呼ぶ。この crate では
    /// `MoqtClient` の受信ループが呼ぶ。呼び出し側 (アプリ) が独自に制御メッセージを
    /// 処理する場合は、PUBLISH の受理後にも同じく呼ぶ必要がある。
    pub fn notify_publish_accepted(&self, publish_request_id: u64) {
        resolve_pending_fill_header(self, publish_request_id);
    }

    /// fetch entry を Session に通知する (subscriber 側)
    ///
    /// `entry` は `FetchStreamDecoder::try_decode_entry` が返したデコード済みの値である。
    /// Location の解決はデコード時に行われ、Session が Gap と不存在区間の意味判定を行う。
    /// data stream の activity 更新 (DATA_STREAM_TIMEOUT の対象) は tick 実行後のみ行われ、
    /// 最初の tick 前 (受信開始直後) に呼んでも更新されない (時刻の起点が無いため)。
    pub fn recv_fetch_entry(
        &self,
        stream_id: DataStreamId,
        entry: &DecodedFetchEntry,
    ) -> Result<()> {
        self.with_session(|session| {
            session
                .recv_fetch_entry(stream_id, entry)
                .map_err(|e| TransportError::Internal(format!("recv_fetch_entry: {e}")))
        })
    }

    /// uni data stream close を Session に通知する (subscriber 側)
    pub fn recv_data_stream_closed(
        &self,
        stream_id: DataStreamId,
        end: RequestStreamEnd,
    ) -> Result<()> {
        self.with_session(|session| {
            session
                .recv_data_stream_closed(stream_id, end)
                .map_err(|e| TransportError::Internal(format!("recv_data_stream_closed: {e}")))
        })
    }

    /// Object のシリアライズ途中で FIN が届いたことを Session に通知する (subscriber 側)
    ///
    /// draft-ietf-moq-transport-23 §11.3 (Subgroup Streams): "If a stream ends gracefully
    /// (i.e., the stream terminates with a FIN) in the middle of a serialized Object, the
    /// receiver SHOULD close the session with TRUNCATED_OBJECT." 破棄対象の stream では
    /// Session が no-op で吸収する。
    pub fn report_mid_object_fin(&self, stream_id: DataStreamId) -> Result<()> {
        self.with_session(|session| {
            session
                .report_mid_object_fin(stream_id)
                .map_err(|e| TransportError::Internal(format!("report_mid_object_fin: {e}")))
        })
    }

    /// data stream へ STOP_SENDING を送信する (subscriber 側)
    pub fn send_data_stream_stop_sending(&self, stream_id: DataStreamId) -> Result<()> {
        self.with_session(|session| {
            session
                .send_data_stream_stop_sending(stream_id)
                .map_err(|e| {
                    TransportError::Internal(format!("send_data_stream_stop_sending: {e}"))
                })
        })
    }

    /// FETCH データストリームの終端を Session に通知する (subscriber 側)
    pub fn recv_fetch_data_stream_closed(
        &self,
        request_id: u64,
        end: RequestStreamEnd,
    ) -> Result<()> {
        self.with_session(|session| {
            session
                .recv_fetch_data_stream_closed(request_id, end)
                .map_err(|e| {
                    TransportError::Internal(format!("recv_fetch_data_stream_closed: {e}"))
                })
        })
    }

    /// 受信 datagram を Session に渡す (subscriber 側)
    ///
    /// type 分岐は Session が行う。未知 type は draft-ietf-moq-transport-23 §11 (Data Streams and Datagrams) に従い
    /// セッションクローズになるため、I/O 層は decode せずそのまま渡す。
    pub fn recv_datagram(&self, raw: &[u8]) -> Result<DatagramAcceptance> {
        self.with_session(|session| {
            session
                .recv_datagram(raw)
                .map_err(|e| TransportError::Internal(format!("recv_datagram: {e}")))
        })
    }
}
