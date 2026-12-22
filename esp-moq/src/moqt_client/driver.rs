//! 制御ストリーム、要求ストリーム、終了処理の I/O 資源を所有するドライバー

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};

use tokio::sync::{mpsc, oneshot};

use shiguredo_moqt::session::types::{FetchState, RecvRequestError};
use shiguredo_moqt::{
    message::ControlMessage, session::core::Session, session::types::DataStreamId,
    session::types::DataStreamResetReason, session::types::RequestStreamEnd,
    session::types::SessionEvent, session::types::SessionState, session::types::TerminationReason,
};

use crate::error::{Result, TransportError};
use crate::quic::{StopSendingObserved, StopSendingReceiver};
use crate::transport::{PeerSessionClose, SendStream, StreamHandle};

use super::control::{BidiMessage, ControlIncoming, StopSendingCommand, StreamRead};
use super::data_plane::DataPlaneHandle;
use super::event::{IncomingRequest, IncomingRequestUpdate};

/// アプリが待機を中断しても、確定済み I/O を保持するスロット
// ドライバーを Box に入れ、処理開始・完了ごとに台帳の全フィールドを移動させない。
pub(super) enum DriverSlot {
    Idle(Box<SessionDriver>),
    Working(DriverFuture),
}

pub(super) type DriverFuture =
    Pin<Box<dyn Future<Output = (Box<SessionDriver>, Result<()>)> + Send + Sync>>;

/// 受信を待つ段階と、その入力に対する処理を始める段階を分ける
// mpsc の recv はキャンセル安全だが、取り出したメッセージの処理は中断できない。
pub(super) enum DriverInput {
    Control(Option<ControlIncoming>),
    Bidi(Option<BidiMessage>),
    StopSending(Option<StopSendingObserved>),
    LocalEvents,
}

/// 制御ストリーム、要求ストリーム、終了処理の I/O 資源を単独で所有する
pub(super) struct SessionDriver {
    pub(super) session: Arc<StdMutex<Session>>,
    /// 自側が受信を許容する制御メッセージ本文の最大長 (バイト)
    ///
    /// SETUP 交換時に `Session::local_max_control_message_size` から確定する
    /// (draft-ietf-moq-transport-23 §9.1.8 (MAX_CONTROL_MESSAGE_SIZE))。request stream 用の
    /// [`ControlStream`] を作るたびに Session のロックを取らずに済むよう保持する。
    pub(super) max_control_message_size: u64,
    pub(super) control_send: SendStream,
    pub(super) handle: StreamHandle,
    pub(super) bidi_sends: HashMap<u64, SendStream>,
    /// bidi 受信タスクへ STOP_SENDING の送出を依頼するチャネル (request_id 単位、値は error code と完了通知)
    pub(super) bidi_stop_txs: HashMap<u64, mpsc::Sender<StopSendingCommand>>,
    pub(super) closed_request_streams: HashSet<u64>,
    /// peer の STOP_SENDING の観測 (transport のストリーム ID と wire のエラーコード)
    ///
    /// 接続確立時に受け取る。`pump_once` が受信し、該当する送信ストリームの終端として扱う。
    /// QUIC 直接接続の STOP_SENDING の観測経路が流す。
    pub(super) stop_sending_rx: Option<StopSendingReceiver>,
    pub(super) data_plane: DataPlaneHandle,
    /// FETCH 応答用 uni stream の stream id → request_id
    ///
    /// `Session::fetch_stop_sending_received` は request_id を要求するため、peer の
    /// STOP_SENDING を受信したときに stream id から対象 FETCH を引き当てるための台帳である。
    /// `send_fetch_response` が登録し、request の回収 (`forget_ready_requests` と
    /// `finish_forgotten`) で破棄する。
    pub(super) outgoing_fetch_streams: HashMap<u64, u64>,
    /// peer から届いた未処理の要求 (relay が転送した SUBSCRIBE / FETCH など)
    pub(super) incoming_requests: VecDeque<IncomingRequest>,
    /// peer から届いた未処理の REQUEST_UPDATE
    pub(super) incoming_updates: VecDeque<IncomingRequestUpdate>,
    /// drain_events が Session から取り出した notable イベント
    ///
    /// `drain_events` は受信メッセージを契機に生成されたイベントも一緒に poll するため、
    /// アプリが観測するイベントをその場で捨てないようここへ移す。
    pub(super) notable_events: VecDeque<SessionEvent>,
    pub(super) control_rx: mpsc::Receiver<ControlIncoming>,
    pub(super) bidi_tx: mpsc::Sender<BidiMessage>,
    pub(super) bidi_rx: mpsc::Receiver<BidiMessage>,
}

/// アプリ (`next_event`) が観測する notable イベントか
///
/// `drain_events` はアプリより先に `Session` のイベントを poll し、配送対象のイベントを
/// 配送キュー (`notable_events`) へ積む。`next_event` はこのキューから取り出すため、
/// 配送対象から漏れたイベントはアプリへ届かない。
///
/// 配送対象の判定は `drain_events` の arm の列挙が行う。この述語は同じ集合を表し、
/// notable / 非配送の 2 つの arm が debug ビルドで一致を検査する (`CloseSession` /
/// `PeerClosed` は専用 arm で配送するため、単体テストで notable であることを固定する)。
/// variant を追加するときは arm の列挙とこの述語の両方を更新する (リリースビルドでは
/// arm の debug_assert は実行されない)。
pub(super) fn is_notable_event(event: &SessionEvent) -> bool {
    matches!(
        event,
        SessionEvent::GoawayReceived { .. }
            | SessionEvent::GoawayDrainReady
            | SessionEvent::CloseSession(_)
            | SessionEvent::PeerClosed(_)
            | SessionEvent::PublishDoneReceived { .. }
            // Malformed Track の検出による request の cancel は、draft §12.1 がアプリへの
            // エラー通知を SHOULD とする終端である。Session は該当 Track の購読と FETCH を
            // cancel 済みであり、アプリが後始末や再購読を判断できるよう配送する。
            // その他の終端理由 (FIN / RESET_STREAM / 自側 cancel など) は従来どおり配送しない
            | SessionEvent::RequestTerminated {
                reason: TerminationReason::MalformedTrack { .. },
                ..
            }
            // ResetDataStream は「I/O 層が当該 uni data stream を RESET_STREAM で閉じる」指示であり、
            // ワイヤを閉じるのも Session へ終端を通知するのも I/O 層 (example) の責務である。
            // ここで捨てると保留 PUBLISH_DONE の flush 条件が満たされないため、アプリへ届ける
            | SessionEvent::ResetDataStream { .. }
            // OpenFillFetchStream は「FILL_PARAMETERS 付き SUBSCRIBE / REQUEST_UPDATE を
            // 処理した publisher、または FILL_PARAMETERS 付き PUBLISH を送る publisher が
            // uni stream を開く」指示である (draft-ietf-moq-transport-23 §3.4.1 (Opening and
            // Closing Fill Fetch Streams))。stream を開いて FETCH_HEADER と fill range の
            // Object を書くのは I/O 層 (example) の責務であり、ここで捨てると fill に
            // 応答できないため、アプリへ届ける
            | SessionEvent::OpenFillFetchStream { .. }
            // FetchOkReceived は自側が FETCH を発行したときの初回応答である
            // (draft-ietf-moq-transport-23 §3.2 (Fetch) / §9.3 (REQUEST_OK))。応答範囲の
            // 終端はアプリが応答 stream を読む範囲の決定に使うため、アプリへ届ける
            | SessionEvent::FetchOkReceived { .. }
            // TrackStatusUnsupported は自側が送った TRACK_STATUS への応答が未知の
            // Mandatory Track Property を含むことを示す
            // (draft-ietf-moq-transport-23 §3.7 (Mandatory to Understand Track Properties))。
            // 未対応の型はアプリが Track を利用しない判断に使うため、アプリへ届ける
            | SessionEvent::TrackStatusUnsupported { .. }
            // RequestErrorReceived は自側が送った request (FETCH / SUBSCRIBE / PUBLISH /
            // TRACK_STATUS / REQUEST_UPDATE) の拒否である (draft-ietf-moq-transport-23 §9.4
            // (REQUEST_ERROR))。Retry Interval と Error Details (REDIRECT を含む) は再試行や
            // 代替の判断材料であり、FETCH の拒否は他の経路では観測できないため、アプリへ届ける
            | SessionEvent::RequestErrorReceived { .. }
            // namespace 発見・告知系の受信イベントは、アプリが応答や購読の判断に使う
            // (draft-ietf-moq-transport-23 §4 (Namespace Discovery))
            | SessionEvent::PublishNamespaceReceived { .. }
            | SessionEvent::SubscribeNamespaceReceived { .. }
            | SessionEvent::SubscribeTracksReceived { .. }
            | SessionEvent::SubscribeTracksUpdated { .. }
            | SessionEvent::SubscribeTracksTerminated { .. }
            | SessionEvent::NamespaceReceived { .. }
            | SessionEvent::NamespaceDoneReceived { .. }
            | SessionEvent::PublishSkippedReceived { .. }
            // RequestOkReceived は自側が送った PUBLISH などの受理である。
            // SUBSCRIBE_TRACKS の結果として送る派生 PUBLISH は、ここで受理を観測して
            // 送信先へ登録する必要があるため、アプリへ配送する
            | SessionEvent::RequestOkReceived { .. }
    )
}

/// transport のエラーが peer 起点のセッション終了コードを運んでいるかを取り出す
///
/// native QUIC はストリーム受信 / 受理 API のエラーに `CONNECTION_CLOSE` の
/// application error code を載せる ([`TransportError::PeerSessionClosed`])。
/// 理由は tobi-quic の公開 API から取得できないため空文字列になる。
fn peer_session_close_from_error(error: &TransportError) -> Option<PeerSessionClose> {
    match error {
        TransportError::PeerSessionClosed { error_code } => Some(PeerSessionClose {
            code: *error_code,
            reason: String::new(),
        }),
        _ => None,
    }
}

/// `SessionEvent::SendOnStream` の処理方法
///
/// 送信半がある場合は、メッセージと必要な FIN の送出を試みる。FIN が失敗した場合は、
/// 以降の処理でも送信半を参照できるよう台帳に残す。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SendOnStreamStep {
    /// 送信半が台帳に無い。encode も送信もしない
    Skip,
    /// 送信半がある。encode して送信し、`fin` が真なら送信の完了後に FIN する。台帳からの
    /// 取り出しは FIN が成功したときだけ行う ([`MoqtClient::next_event`] の doc を参照)
    Send {
        /// 送信の完了後に FIN するか (library の `SessionEvent::SendOnStream` の `fin` に対応)
        fin: bool,
    },
}

/// `SessionEvent::SendOnStream` の処理方法を決める
///
/// 送信半が台帳にあるかと `fin` だけで決まる純関数にする。判定が `Skip` のときは encode も
/// 送信もしないため、送信半が無い request への送信で example を停止させない。
/// 送信の完了後に台帳から取り出すのは `fin` のときだけである。
pub(super) fn plan_send_on_stream(send_present: bool, fin: bool) -> SendOnStreamStep {
    if send_present {
        SendOnStreamStep::Send { fin }
    } else {
        SendOnStreamStep::Skip
    }
}

/// `Session` を排他ロックして取り出す
///
/// `Session` は sans-I/O な状態機械で、control / bidi / data plane の複数の非同期タスクから
/// 共有される。各操作は await をまたがず短時間で完結するため、チャネルで単一所有者へ
/// 操作を依頼する構成より `Mutex` の方が状態の一貫性を保ったまま構成を単純にできる。
pub(super) fn lock_session(session: &Arc<StdMutex<Session>>) -> std::sync::MutexGuard<'_, Session> {
    session.lock().expect("session mutex poisoned")
}

impl SessionDriver {
    /// 同期的な要求待ちに拒否理由を添える。`next_event` にも渡すためキューには残す。
    pub(super) fn request_error(&self, request_id: u64) -> Option<(u64, &str)> {
        self.notable_events
            .iter()
            .rev()
            .find_map(|event| match event {
                SessionEvent::RequestErrorReceived {
                    request_id: rejected_id,
                    error_code,
                    reason,
                    ..
                } if *rejected_id == request_id => Some((*error_code, reason.as_str())),
                _ => None,
            })
    }

    /// bidi 受信タスクへ STOP_SENDING を指示する (失敗は warn のみ)
    ///
    /// draft-ietf-moq-transport-23 §6.4.2.3 (Request Cancellation and Rejection):
    /// 受信方向の cancel は STOP_SENDING で行う。
    pub(super) async fn request_stop_sending(&mut self, request_id: u64, error_code: u64) {
        let Some(stop_tx) = self.bidi_stop_txs.remove(&request_id) else {
            tracing::warn!(
                "Failed to send STOP_SENDING: no bidi receive task (request_id={request_id})"
            );
            return;
        };
        let (ack_tx, ack_rx) = oneshot::channel();
        let command = StopSendingCommand {
            error_code,
            ack: ack_tx,
        };
        if stop_tx.send(command).await.is_err() {
            tracing::warn!(
                "Failed to send STOP_SENDING: bidi receive task already finished (request_id={request_id})"
            );
            return;
        }
        // 受信タスクが bidi メッセージ送信でブロックしている場合に備え、ack 待ちに上限を設ける
        match tokio::time::timeout(std::time::Duration::from_secs(1), ack_rx).await {
            Ok(Ok(Ok(()))) => tracing::info!("Sent STOP_SENDING (request_id={request_id})"),
            Ok(Ok(Err(e))) => {
                tracing::warn!("Failed to send STOP_SENDING (request_id={request_id}): {e}");
            }
            Ok(Err(_)) => {
                tracing::warn!(
                    "Failed to send STOP_SENDING: bidi receive task dropped the command (request_id={request_id})"
                );
            }
            Err(_) => {
                tracing::warn!(
                    "Failed to send STOP_SENDING: timed out waiting for the bidi receive task (request_id={request_id})"
                );
            }
        }
    }

    pub(super) async fn reset_request(
        &mut self,
        request_id: u64,
        stop_sending: bool,
    ) -> Result<()> {
        self.drain_events().await?;
        // draft-ietf-moq-transport-23 §6.4.2.3 / §12.5: 自側の送信を CANCELLED で打ち切る。
        // FETCH の受信方向を終端する指示は Session が発行し、上の drain で処理済みである。
        // draft 由来の仕様であり将来変更されうる。
        let error_code = DataStreamResetReason::Cancelled.error_code();
        if let Some(mut send) = self.bidi_sends.remove(&request_id)
            && let Err(e) = send.reset(error_code, None).await
        {
            tracing::warn!(
                "Failed to reset the bidi request stream (request_id={request_id}): {e}"
            );
        }
        // 受信タスクが停止すると peer の FIN / RESET を観測できないため、回収対象へ登録する。
        self.closed_request_streams.insert(request_id);
        if stop_sending {
            self.request_stop_sending(request_id, error_code).await;
        }
        Ok(())
    }

    pub(super) async fn receive(&mut self) -> DriverInput {
        tokio::select! {
            result = self.control_rx.recv() => DriverInput::Control(result),
            message = self.bidi_rx.recv() => DriverInput::Bidi(message),
            () = self.data_plane.events_ready.notified() => DriverInput::LocalEvents,
            observed = async {
                match self.stop_sending_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => DriverInput::StopSending(observed),
        }
    }

    /// peer 起点のセッション終了を Session へ通知する
    ///
    /// transport のエラーが QUIC の application error code を運んでいればそのコードを、
    /// 運んでいなければ transport が観測した `WT_CLOSE_SESSION` の終了コードと理由を使う。
    /// コードを取得できない場合と、Session が既に Closing / Closed の場合は何もせず `false` を
    /// 返す (後続の control stream 終了通知を no-op にする既存のガードが働く)。
    async fn notify_peer_session_closed(&self, error: Option<&TransportError>) -> bool {
        let close = match error.and_then(peer_session_close_from_error) {
            Some(close) => Some(close),
            None => self.handle.peer_session_close().await,
        };
        let Some(close) = close else {
            return false;
        };
        let mut session = lock_session(&self.session);
        if matches!(
            session.state(),
            SessionState::Closing | SessionState::Closed
        ) {
            return false;
        }
        session.recv_session_closed(close.code, close.reason);
        true
    }

    /// 受信した入力を Session に渡し、その結果を I/O に反映する。
    pub(super) async fn handle_input(&mut self, input: DriverInput) -> Result<()> {
        match input {
            DriverInput::Control(maybe) => {
                let Some(res) = maybe else {
                    // 制御チャネルが閉じた。peer 起点のセッション終了を観測していれば、
                    // 終了イベントをアプリへ届ける (以降の呼び出しはエラーになる)
                    if self.notify_peer_session_closed(None).await {
                        self.drain_events().await?;
                        return Ok(());
                    }
                    return Err(TransportError::Internal("control channel closed".into()));
                };
                match res {
                    Ok(StreamRead::Value(msg)) => {
                        let recv_result = {
                            let mut session = lock_session(&self.session);
                            session.recv_control(msg)
                        };
                        if let Err(e) = recv_result {
                            // Session は `fail` で `CloseSession` を積んでいる。`drain_events` が
                            // その `CloseSession` を処理して `handle.close` で終了コードを送る。
                            // `lock_session` のガードは `drain_events` の前に落とす (同一 Mutex の
                            // 再ロックで停止するため)。`pump_once` はこの後 error を返すので、
                            // アプリは同じ呼び出しで `CloseSession` イベントを観測しない。
                            // 終了コードは transport の close として peer が観測する。
                            self.drain_events().await?;
                            return Err(TransportError::Internal(format!("recv_control: {e}")));
                        }
                    }
                    Ok(StreamRead::Closed(end)) => {
                        // peer が transport 層でセッションを終了していれば、その終了コードと
                        // 理由をセッション終了として扱う。単なる control stream の不正終端
                        // (§6.3 違反) は従来どおり CLOSED_CONTROL_STREAM として扱う。
                        if !self.notify_peer_session_closed(None).await {
                            let mut session = lock_session(&self.session);
                            let _ = session.recv_control_stream_closed(end);
                        }
                    }
                    Err(e) => {
                        // peer の接続終了 (QUIC の CONNECTION_CLOSE に伴うストリーム中断) は
                        // control stream の
                        // 受信エラーとして現れる。終了コードを取得できた場合はセッション終了
                        // イベントとしてアプリへ届け、エラーを返さない。
                        if !self.notify_peer_session_closed(Some(&e)).await {
                            return Err(e);
                        }
                    }
                }
                self.drain_events().await?;
            }
            DriverInput::Bidi(maybe) => {
                let Some(message) = maybe else {
                    return Err(TransportError::Internal("bidi channel closed".into()));
                };
                match message {
                    BidiMessage::Response(rid, res) => {
                        match res? {
                            StreamRead::Value(msg) => {
                                let recv_result = {
                                    let mut session = lock_session(&self.session);
                                    session.recv_stream_message(rid, msg)
                                };
                                if let Err(e) = recv_result {
                                    // control stream と同じく、Session が積んだ `CloseSession` を
                                    // `drain_events` で処理してから error を返す。ガードは
                                    // `drain_events` の前に落とす。
                                    self.drain_events().await?;
                                    return Err(TransportError::Internal(format!(
                                        "recv_stream_message: {e}"
                                    )));
                                }
                                self.drain_events().await?;
                            }
                            StreamRead::Closed(end) => {
                                // peer の RESET_STREAM / FIN による終端。同じ cancel に対する
                                // RESET_STREAM と STOP_SENDING の 2 回目の通知は Session が
                                // no-op で吸収する。
                                // 回収済み request (malformed 終端後など) への遅延 close は Session が
                                // no-op 吸収するため、回収対象として登録しない (登録すると誰も除去できない)
                                let register_for_cleanup = {
                                    let mut session = lock_session(&self.session);
                                    if session.recv_request_stream_closed(rid, end).is_err() {
                                        false
                                    } else {
                                        // 正常に終端した request と、STOP_SENDING 側で終端済みの
                                        // request を回収対象にする
                                        session.subscription(rid).is_some()
                                            || session.fetch(rid).is_some()
                                    }
                                };
                                if register_for_cleanup {
                                    self.closed_request_streams.insert(rid);
                                }
                                tracing::debug!("bidi stream {rid} closed by peer");
                                self.drain_events().await?;
                            }
                        }
                    }
                    BidiMessage::PeerRequestError(e) => {
                        // peer request の開始メッセージを復号できない以上この session は
                        // 継続できない。終了コードの決定は呼び出し側 (pipeline) に委ねる。
                        return Err(e);
                    }
                    BidiMessage::PeerRequest {
                        request_id,
                        message,
                        send,
                        stop_tx,
                    } => {
                        // peer (relay) が開始した request stream の受理。
                        // 先頭メッセージを Session に通知して状態を作り、応答用の送信半を
                        // 登録したうえでアプリへ引き渡す。
                        let accepted = {
                            let mut session = lock_session(&self.session);
                            session.recv_request(message.clone())
                        };
                        match accepted {
                            Ok(()) => {}
                            Err(RecvRequestError::Session(_)) => {
                                // parity 違反 / Request ID 重複で Session は closing に遷移して
                                // CloseSession を積んでいる。終了コード付きで閉じるため
                                // drain_events に処理させる (TransportError::Internal に写して
                                // ? で伝播させると drain_events を飛ばし、終了コードが peer に
                                // 届かない)
                                self.drain_events().await?;
                                return Ok(());
                            }
                            Err(e) => {
                                // SETUP 完了前の到着など。Session は状態を変えていない。
                                return Err(TransportError::Internal(format!("recv_request: {e}")));
                            }
                        }
                        self.bidi_sends.insert(request_id, send);
                        self.bidi_stop_txs.insert(request_id, stop_tx);
                        // draft-ietf-moq-transport-23 §3.4.1 (Opening and Closing Fill Fetch
                        // Streams): PUBLISH を送った publisher は初回 fill の fill fetch stream を
                        // 開く。fill fetch stream が PUBLISH より先に届いている場合は、Session が
                        // 受理できるようになったここで保留中の FETCH_HEADER を再通知する
                        // (通知しないと保留の期限まで fill が Session に届かない)。
                        if matches!(message, ControlMessage::Publish(_)) {
                            self.data_plane.notify_publish_accepted(request_id);
                        }
                        // Session が受理しなかった FETCH はアプリへ渡さない。§3.2 の MUST 2 条件
                        // (publish 実績が無い / Start Location が Largest Object より大きい) と
                        // 空 range の INVALID_RANGE は Session が送済みで、request は `fetches` に
                        // 登録されていない。アプリが重ねて応答すると `send_fetch_ok` /
                        // `send_request_error` が未登録の Request ID を拒否して致命終了する
                        let accepted_fetch = match &message {
                            ControlMessage::Fetch(_) => {
                                let session = lock_session(&self.session);
                                session.fetch(request_id).is_some()
                            }
                            _ => true,
                        };
                        if accepted_fetch {
                            tracing::info!("Received peer request: request_id={request_id}");
                            self.incoming_requests.push_back(IncomingRequest {
                                request_id,
                                message,
                            });
                        } else {
                            tracing::info!(
                                "Peer FETCH was rejected by the session; not delivering it to the application: request_id={request_id}"
                            );
                        }
                        // 受理時に Session が自動応答 (REQUEST_ERROR 等) を積むことがある
                        self.drain_events().await?;
                    }
                    BidiMessage::PeerRequestRejected { message, send } => {
                        // request stream の先頭に置けないメッセージの受理。§6.3
                        // (Session initialization) の 7 種類判定と、7 種類以外のセッション
                        // 終了 (UNEXPECTED_MESSAGE) の決定は Session が持つ。アプリへは渡さない
                        // (アプリが応答すると send_request_error が未登録の Request ID を拒否して
                        // 致命終了する)。
                        let _send = send;
                        let accepted = {
                            let mut session = lock_session(&self.session);
                            session.recv_request(message)
                        };
                        match accepted {
                            Ok(()) => {
                                // 7 種類の request はすべて request_id_of が Some を返すため、
                                // ここへ来て受理されることはない (防御)。
                                self.drain_events().await?;
                            }
                            Err(RecvRequestError::Session(_)) => {
                                // Session は closing に遷移して CloseSession を積んでいる。
                                // 終了コード付きで閉じるため drain_events に処理させる
                                self.drain_events().await?;
                            }
                            Err(e) => {
                                // SETUP 完了前の到着など。Session は状態を変えていない。
                                return Err(TransportError::Internal(format!("recv_request: {e}")));
                            }
                        }
                    }
                    BidiMessage::RejectedRequestStreamClosed { request_id, end } => {
                        // 拒否した request stream の終端。Session へ通知して拒否した request の
                        // 記録を回収させ、example 側の台帳からも外す (通知しないと記録が
                        // セッション生存中に残り続ける)。この回収は公開 API から観測できないため
                        // `peer_harness` のテストでは固定できない (通知を削除しても
                        // テストは通る)。回収の要否を判断するときはここを直接確認すること
                        if let Some(request_id) = request_id {
                            let _ = lock_session(&self.session)
                                .recv_request_stream_closed(request_id, end);
                            // 応答を送れなかった場合 (セッション終了など) に備えて外す。
                            // 応答を送れていれば FIN 付きの送信で既に外れている
                            self.bidi_sends.remove(&request_id);
                        }
                    }
                }
            }
            DriverInput::LocalEvents => self.drain_events().await?,
            DriverInput::StopSending(maybe) => {
                match maybe {
                    Some(observed) => self.handle_stop_sending(observed).await?,
                    // 接続終了で観測チャネルが閉じた場合は receiver を落とす。
                    // 閉じた receiver を poll し続けると select が即時完了を繰り返す
                    None => self.stop_sending_rx = None,
                }
            }
        }
        Ok(())
    }

    /// peer から受信した STOP_SENDING を該当する送信ストリームの終端として扱う
    ///
    /// peer の cancel は該当ストリームだけを終端させ、セッションと他のストリームの配信は
    /// 継続する (draft-ietf-moq-transport-23 §6.4.2.3 (Request Cancellation and Rejection) は
    /// cancel の手段を定め、§6.6 (Termination) は request 単位のエラーをセッションエラーとして
    /// 扱うかは端点の判断に委ねている。本 example は扱わない)。
    /// 検知はフレーム観測で行い、送信 API の失敗からは推測しない (FIN ack 済みの
    /// ストリームでは STOP_SENDING に由来するエラーが `send` / `finish` に現れないため)。
    /// wire のコードは QUIC の code space を MOQT と共有するため、そのまま MOQT のコードとして扱う。
    async fn handle_stop_sending(&mut self, observed: StopSendingObserved) -> Result<()> {
        let StopSendingObserved {
            stream_id,
            error_code: wire_code,
        } = observed;
        // QUIC 直接接続は QUIC の code space を MOQT と共有するため、wire のコードを
        // そのまま使う
        let error_code = Some(wire_code);
        // 自側が開いた bidi request stream の送信方向への STOP_SENDING
        if let Some(request_id) = self.request_id_for_outgoing_stream(stream_id) {
            self.terminate_request_stream_by_stop_sending(request_id, error_code)
                .await?;
            return Ok(());
        }
        // FETCH 応答データストリーム (FETCH_OK 後の応答 stream)
        //
        // この経路は `recv_request_stream_closed` を呼ばないため二重通知ガードは使わない。
        // データストリーム側の STOP_SENDING は fetch state の終端だけを行い、bidi request
        // stream の終端通知は後着の close 通知 (`pump_once` の Closed 分岐) が 1 回だけ行う。
        if let Some(request_id) = self.outgoing_fetch_streams.get(&stream_id).copied() {
            {
                let mut session = lock_session(&self.session);
                // bidi request stream 側の STOP_SENDING が先に fetch を終端している場合、
                // 後着の data stream 側は該当ストリームの終端として吸収する
                let terminated = session
                    .fetch(request_id)
                    .is_none_or(|fetch| fetch.state == FetchState::Terminated);
                if terminated {
                    tracing::debug!(
                        "Ignoring STOP_SENDING for a terminated FETCH (request_id={request_id})"
                    );
                } else if let Err(e) = session.fetch_stop_sending_received(request_id, error_code) {
                    // 予期しないエラーも該当ストリームの終端として吸収するが、原因を追えるように warn に残す
                    tracing::warn!(
                        "Failed to handle STOP_SENDING for FETCH (request_id={request_id}): {e}"
                    );
                }
            }
            self.drain_events().await?;
            return Ok(());
        }
        // outgoing subgroup data stream と fill fetch stream。
        // 未知の stream id (終端済みなど) は Session が session を閉じずにエラーを返すため、
        // 該当ストリームの終端として吸収する。STOP_SENDING の観測と、RESET_STREAM / FIN による
        // 終端通知の順序は保証されない (別経路から届く) ため、どちらの順序でも吸収できる
        // ようにしている。
        {
            let mut session = lock_session(&self.session);
            if let Err(e) =
                session.recv_data_stream_stop_sending(DataStreamId(stream_id), error_code)
            {
                tracing::debug!(
                    "Ignoring STOP_SENDING for an unknown outgoing data stream (stream_id={stream_id}): {e}"
                );
            }
        }
        self.drain_events().await?;
        Ok(())
    }

    /// 送信中の bidi request stream の stream id から request_id を引く
    ///
    /// 自側が送信方向を FIN した request は `bidi_sends` から外れているため引き当たらない
    /// (STOP_SENDING は該当ストリームの終端として吸収される)。仕様適合な cancel は
    /// 相手の送信方向を RESET_STREAM / FIN で閉じるため、request の終端はその close 通知で
    /// 確定する (draft-ietf-moq-transport-23 §6.4.2.3)。
    fn request_id_for_outgoing_stream(&self, stream_id: u64) -> Option<u64> {
        self.bidi_sends
            .iter()
            .find(|(_, send)| send.stream_id() == stream_id)
            .map(|(request_id, _)| *request_id)
    }

    /// peer の STOP_SENDING による bidi request stream の終端を Session へ通知する
    ///
    /// Session が request を保持している場合に限り通知する。回収済みの request への
    /// `recv_request_stream_closed` は未知 id としてセッションを閉じるため、
    /// peer の STOP_SENDING だけでセッションを終わらせない。
    /// 同じ cancel の RESET_STREAM と対で届いた場合の二重通知は Session が no-op で吸収する。
    async fn terminate_request_stream_by_stop_sending(
        &mut self,
        request_id: u64,
        error_code: Option<u64>,
    ) -> Result<()> {
        let known = {
            let session = lock_session(&self.session);
            session.subscription(request_id).is_some()
                || session.fetch(request_id).is_some()
                || session.track_status_request(request_id).is_some()
                || session.publish_namespace_request(request_id).is_some()
                || session.namespace_subscription(request_id).is_some()
                || session.track_subscription(request_id).is_some()
        };
        if !known {
            return Ok(());
        }
        {
            let mut session = lock_session(&self.session);
            // 受信方向の RESET_STREAM と同じ終端として扱う。STOP_SENDING には
            // Reliable Size が無いため `reliable_size` は None を渡す。
            // 同じ cancel の 2 回目の通知は Session が no-op で吸収する
            if let Err(e) = session.recv_request_stream_closed(
                request_id,
                RequestStreamEnd::Reset {
                    error_code,
                    reliable_size: None,
                },
            ) {
                tracing::warn!(
                    "Failed to terminate the request stream for STOP_SENDING (request_id={request_id}): {e}"
                );
            }
        }
        // 回収対象 (`closed_request_streams`) への登録は bidi request stream の close 通知
        // (`pump_once` の Closed 分岐) に委ねる。仕様適合な cancel は相手の送信方向を
        // RESET_STREAM または FIN で閉じるため (draft-ietf-moq-transport-23 §6.4.2.3)、
        // その close 通知で登録される。ここで登録すると、保留中の PUBLISH_DONE を
        // 持つ subscription を回収条件だけで破棄する経路を増やしてしまう。
        self.drain_events().await?;
        Ok(())
    }
}
