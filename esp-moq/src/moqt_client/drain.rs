//! Session のイベントを I/O 操作へ変換するドライバーの処理

use std::collections::HashSet;

use tokio::sync::mpsc;

use shiguredo_moqt::{
    session::core::Session, session::types::SessionEvent, session::types::TerminationReason,
};

use crate::error::Result;

use super::control::ControlStream;
use super::driver::{
    SendOnStreamStep, SessionDriver, is_notable_event, lock_session, plan_send_on_stream,
};
use super::event::IncomingRequestUpdate;
use super::tasks::spawn_bidi_recv_task;

impl SessionDriver {
    /// Session のイベントを取り出した順に I/O 操作へ変換する。
    /// この処理の Future はクライアントが保持するため、await 中にアプリが待機をやめても
    /// 取り出したイベントや FIN の進捗は失われない。
    pub(super) async fn drain_events(&mut self) -> Result<()> {
        loop {
            let (event, forgotten, peer_max_control_message_size) = {
                let mut session = lock_session(&self.session);
                let event = session.poll_event();
                // キューが空である観測と、終端済み request の回収の判定を同一のロック保持で行う。
                // flush は同じロックを取るため、この観測と判定の間に別タスクの flush が
                // `SessionEvent::SendOnStream` (PUBLISH_DONE) を積むことはない。flush が先に
                // 起きていれば、その `SendOnStream` がキューに残り `poll_event` が `Some` を
                // 返すため、この判定では回収しない。
                let forgotten = if event.is_none() {
                    forget_ready_requests(&mut session, &self.closed_request_streams)
                } else {
                    Vec::new()
                };
                // 送信上限 (peer の MAX_CONTROL_MESSAGE_SIZE) は同一ロック保持で読む。
                // SETUP 交換が終わっていれば以降の値は変わらない。
                let limit = session.peer_control_message_size_limit().bytes();
                (event, forgotten, limit)
            };
            // 送信半の後始末はロックを解放してから行う
            self.finish_forgotten(forgotten).await;
            let Some(event) = event else {
                break;
            };
            match event {
                SessionEvent::SendControl(msg) => {
                    // encode の段階で peer の MAX_CONTROL_MESSAGE_SIZE を検証し、
                    // 超過時はワイヤへ書き出す前に失敗する
                    self.control_send
                        .send_owned(msg.encode(peer_max_control_message_size)?)
                        .await?;
                }
                SessionEvent::SendRequest {
                    request_id,
                    message,
                } => {
                    // encode はストリームを開く前に行う (encode 失敗でストリームを開かない)
                    let bytes = message.encode(peer_max_control_message_size)?;
                    let (mut send, recv) = self.handle.open_bidi_stream().await?;
                    // 受信タスクと STOP_SENDING のチャネルを先に整え、即時応答を受け取れるようにする。
                    let (stop_tx, stop_rx) = mpsc::channel(1);
                    self.bidi_stop_txs.insert(request_id, stop_tx);
                    let reader =
                        ControlStream::new(recv, self.max_control_message_size);
                    spawn_bidi_recv_task(
                        request_id,
                        reader,
                        self.bidi_tx.clone(),
                        stop_rx,
                    );
                    send.send_owned(bytes).await?;
                    // ヘッドメッセージの送信に失敗したストリームは台帳へ登録しない。
                    self.bidi_sends.insert(request_id, send);
                }
                SessionEvent::SendOnStream {
                    request_id,
                    message,
                    fin,
                } => {
                    // 送信半が台帳に無い request への送信は no-op にする。Session が同一
                    // request へ 2 度目の fin 付き送信を発行し得るためである (例: 拒否した
                    // REQUEST_UPDATE がパイプラインで届き、同じ request へ 2 度目の
                    // REQUEST_ERROR + fin が発行される)。ResetRequestStream と同じ扱いで
                    // example を停止させず、encode も行わない。
                    match plan_send_on_stream(self.bidi_sends.contains_key(&request_id), fin) {
                        SendOnStreamStep::Skip => {
                            // ログにメッセージ全体を出さない (AUTHORIZATION_TOKEN を含み得る)
                            tracing::warn!(
                                "Dropping send on a request stream with no send half: request_id={request_id}, fin={fin}"
                            );
                        }
                        SendOnStreamStep::Send { fin } => {
                            // 送信がエラーで返った場合も取り出さずに台帳へ残す
                            let send = self
                                .bidi_sends
                                .get_mut(&request_id)
                                .expect("the ledger entry is present");
                            send.send_owned(message.encode(peer_max_control_message_size)?)
                            .await?;
                            if fin {
                                // FIN は必須メッセージを送り終えてから送る
                                // (draft-ietf-moq-transport-23 §6.4.2.2)
                                // 台帳から取り出すのは FIN が成功したときだけにする。
                                let finish_result = self
                                    .bidi_sends
                                    .get_mut(&request_id)
                                    .expect("the ledger entry is present")
                                    .finish()
                                    .await;
                                match finish_result {
                                    Ok(()) => {
                                        self.bidi_sends.remove(&request_id);
                                    }
                                    Err(e) => {
                                        // FIN を送れなかった場合は送信半を台帳へ残し、以後の
                                        // 送信で再試行できるようにする (drain は継続する)
                                        tracing::warn!(
                                            "Failed to finish bidi request stream (request_id={request_id}): {e}"
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                SessionEvent::FinishRequestStream { request_id } => {
                    // draft-ietf-moq-transport-23 §6.4.2.2 (Graceful Request Stream Closure):
                    // responder の FIN で request が完了したため、requester である自側も
                    // 送信方向を FIN で閉じる (SHOULD)。既に FIN 済みなら送信半は台帳に無い。
                    // 台帳から取り出すのは FIN が成功したときだけにする。
                    if let Some(send) = self.bidi_sends.get_mut(&request_id)
                        && let Err(e) = send.finish().await
                    {
                        tracing::warn!(
                            "Failed to finish bidi request stream (request_id={request_id}): {e}"
                        );
                    } else if self.bidi_sends.contains_key(&request_id) {
                        self.bidi_sends.remove(&request_id);
                    }
                }
                SessionEvent::ResetRequestStream {
                    request_id,
                    error_code,
                } => {
                    // 送信方向が既に FIN / RESET 済みの request では no-op にする
                    // (GOING_AWAY timeout reset と malformed cancel が重複して届きうる。
                    // `ResetRequestStream` の doc 参照)
                    if let Some(mut send) = self.bidi_sends.remove(&request_id)
                        && let Err(e) = send.reset(error_code, None).await
                    {
                        tracing::warn!(
                            "Failed to reset bidi request stream (request_id={request_id}): {e}"
                        );
                    }
                }
                SessionEvent::StopSendingRequestStream {
                    request_id,
                    error_code,
                } => {
                    // Session が Malformed Track 検出 (§12.1)、未知の Mandatory Track
                    // Property を含む SUBSCRIBE_OK / FETCH_OK の受信 (§3.7)、アプリ起点の
                    // FETCH cancel (`Session::send_fetch_stop_sending`、§3.2.4) で発行する
                    // 受信方向の cancel (draft-ietf-moq-transport-23 §6.4.2.3)。
                    // bidi 受信タスクへ STOP_SENDING を指示する。
                    // 受信タスク終了後は peer の close を検知できないため、回収対象として登録する
                    self.closed_request_streams.insert(request_id);
                    self.request_stop_sending(request_id, error_code).await;
                }
                SessionEvent::CloseSession(err) => {
                    // 終了理由をアプリへ届けるため配送キューへ積む。ここで積まないと
                    // `next_event` は終了理由を観測できない。自側の `close` 起点でも
                    // 1 度だけ配送される。
                    // transport の close 失敗で終了理由の配送を落とさないよう、エラーは
                    // warn に留める。
                    if let Err(e) = self.handle.close(err.code, err.reason.as_ref()).await {
                        tracing::warn!(
                            "Failed to close the transport with the session error (code={:#x}): {e}",
                            err.code
                        );
                    }
                    self.notable_events
                        .push_back(SessionEvent::CloseSession(err));
                    // 閉じた後は Session のイベントを I/O へ変換できないため drain を終える。
                    // キューが空である観測を伴う通常の回収 (`forget_ready_requests`) には
                    // 到達しないため、ここで回収を済ませる
                    self.cleanup_closed_requests().await;
                    return Ok(());
                }
                SessionEvent::PeerClosed(error) => {
                    // peer 起点の終了は transport が既に閉じているため、`CloseSession` の
                    // ように `handle.close` で終了コードを送り返さない。終了理由をアプリへ
                    // 届けるため配送キューへ積む。
                    self.notable_events
                        .push_back(SessionEvent::PeerClosed(error));
                    // 以後の Session イベントは I/O へ変換できないため drain を終える。
                    // 回収は `CloseSession` と同じ理由でここで済ませる
                    self.cleanup_closed_requests().await;
                    return Ok(());
                }
                SessionEvent::StopSendingDataStream {
                    stream_id,
                    error_code,
                } => {
                    // アプリへ配送せず I/O 層で完結させる (当該 stream の受信半を持つタスクが
                    // 指示を観測して transport へ送出する。ここでは指示を記録するだけ)
                    debug_assert!(
                        !is_notable_event(&event),
                        "notable event predicate is inconsistent with this arm"
                    );
                    tracing::info!(
                        "Session requested STOP_SENDING for data stream: \
                         stream_id={}, error_code={:#x}",
                        stream_id.0,
                        error_code
                    );
                    self.data_plane.stop_sending.request(stream_id.0, error_code);
                }
                SessionEvent::RequestUpdateReceived {
                    request_id,
                    parameters,
                } => {
                    // draft-ietf-moq-transport-23 §9.5 (REQUEST_UPDATE):
                    // 受信側は必ず 1 通の REQUEST_OK または REQUEST_ERROR で応答する MUST。
                    // 黙殺すると peer の control message 応答待ち (CONTROL_MESSAGE_TIMEOUT)
                    // を招くため、応答の判断をアプリへ引き渡す。
                    tracing::info!("Received REQUEST_UPDATE: request_id={request_id}");
                    self.incoming_updates.push_back(IncomingRequestUpdate {
                        request_id,
                        parameters,
                    });
                }
                ev @ (SessionEvent::GoawayReceived { .. }
                | SessionEvent::GoawayDrainReady
                | SessionEvent::PublishDoneReceived { .. }
                | SessionEvent::ResetDataStream { .. }
                // OpenFillFetchStream は「FILL_PARAMETERS 付き SUBSCRIBE / REQUEST_UPDATE を
                // 処理した publisher、または FILL_PARAMETERS 付き PUBLISH を送る publisher が
                // uni stream を開く」指示である (draft-ietf-moq-transport-23 §3.4.1 (Opening
                // and Closing Fill Fetch Streams))。stream を開いて FETCH_HEADER と fill
                // range の Object を書くのは I/O 層 (example) の責務であり、ここで捨てると
                // fill に応答できない
                | SessionEvent::OpenFillFetchStream { .. }
                // FetchOkReceived は自側が FETCH を発行したときの初回応答である
                // (draft-ietf-moq-transport-23 §3.2 (Fetch) / §9.3 (REQUEST_OK))。
                // I/O 層で行うことは無く、アプリが応答範囲の終端を使って応答 stream を読む
                // TrackStatusUnsupported は自側が送った TRACK_STATUS への応答が未知の
                // Mandatory Track Property を含むことを示す
                // (draft-ietf-moq-transport-23 §3.7 (Mandatory to Understand Track
                // Properties))。I/O 層で行うことは無く、未対応の型はアプリが Track を
                // 利用しない判断に使う
                | SessionEvent::TrackStatusUnsupported { .. }
                | SessionEvent::FetchOkReceived { .. }
                | SessionEvent::PublishNamespaceReceived { .. }
                | SessionEvent::SubscribeNamespaceReceived { .. }
                | SessionEvent::SubscribeTracksReceived { .. }
                | SessionEvent::SubscribeTracksUpdated { .. }
                | SessionEvent::SubscribeTracksTerminated { .. }
                | SessionEvent::NamespaceReceived { .. }
                | SessionEvent::NamespaceDoneReceived { .. }
                | SessionEvent::PublishSkippedReceived { .. }) => {
                    // アプリ (`next_event`) が観測する notable イベント。ここで捨てると
                    // `next_event` に届かない。
                    // (配送キューへ積むのはこの drain だけ)。
                    // 配送の判定はこの arm の列挙で行い、`is_notable_event` との一致を
                    // debug ビルドで検査する。
                    debug_assert!(
                        is_notable_event(&ev),
                        "notable event predicate is inconsistent with this arm"
                    );
                    self.notable_events.push_back(ev);
                }
                ev @ SessionEvent::RequestTerminated {
                    reason: TerminationReason::MalformedTrack { .. },
                    ..
                } => {
                    // draft §12.1 (Malformed Tracks): Malformed Track を検出した購読者は、
                    // 該当 Track の購読と FETCH を cancel し、アプリへエラーを通知する
                    // SHOULD がある。Session はその終端を `RequestTerminated` で発行済みで
                    // あるため、アプリが後始末や再購読を判断できるよう配送する。
                    debug_assert!(
                        is_notable_event(&ev),
                        "notable event predicate is inconsistent with this arm"
                    );
                    self.notable_events.push_back(ev);
                }
                ev @ SessionEvent::RequestOkReceived { .. } => {
                    // 自側が送った PUBLISH などの受理をアプリへ配送する。SUBSCRIBE_TRACKS の
                    // 結果として送る派生 PUBLISH は、受理後に送信先へ登録する必要がある
                    debug_assert!(
                        is_notable_event(&ev),
                        "notable event predicate is inconsistent with this arm"
                    );
                    self.notable_events.push_back(ev);
                }
                ev @ (SessionEvent::Established
                | SessionEvent::RequestTerminated { .. }
                | SessionEvent::PublishStateNotifyReceived { .. }
                | SessionEvent::SendPaddingStream { .. }
                | SessionEvent::SendPaddingDatagram { .. }) => {
                    // ここに列挙したイベントはアプリへ配送しない。この列挙も網羅性の担保であり、
                    // variant を追加するとコンパイルエラーになる (`is_notable_event` との一致は
                    // debug ビルドで検査する)。
                    debug_assert!(
                        !is_notable_event(&ev),
                        "notable event predicate is inconsistent with this arm"
                    );
                    // PublishStateNotifyReceived は peer publisher の通知であり、
                    // 本 example では特別な処理を行わない
                    // (draft-ietf-moq-transport-23 §9.10 (PUBLISH_STATE_NOTIFY))。
                    // SendPaddingStream / SendPaddingDatagram は padding を要求していないため
                    // 到達しない。
                    // その他の Received 系 / Established / RequestTerminated は本 example では特別な処理を行わない。
                }
                ev @ SessionEvent::RequestErrorReceived { .. } => {
                    // アプリ (`next_event`) へも届ける notable イベントである。FETCH の拒否は
                    // この経路でしか観測できず、Retry Interval と Error Details もここにだけ載る
                    debug_assert!(
                        is_notable_event(&ev),
                        "notable event predicate is inconsistent with this arm"
                    );
                    self.notable_events.push_back(ev);
                }
            }
        }
        Ok(())
    }

    /// 終端済み request を Session から回収する
    ///
    /// 保留中の PUBLISH_DONE を持つ subscription は破棄しない (`should_forget_subscription`)。
    /// flush は `SessionEvent::SendOnStream` を積むだけで、ワイヤへの書き出しは
    /// `drain_events` が行うため、回収は Session のイベントを I/O へ変換し終えた後にだけ行う。
    /// drain できない同期経路 (`tick`) から呼ぶと、未送出の PUBLISH_DONE を捨ててしまう。
    ///
    /// 通常の回収は `drain_events` が「キューが空である観測」と同じロック保持で行う
    /// (`forget_ready_requests` を参照)。本メソッドは `CloseSession` で早期 return する分岐専用で、
    /// そのときはキューが空であることを観測しない。セッション終了後は flush の契機
    /// (`send_data_stream_closed` / `reset_outgoing_data_stream` / fill への `STOP_SENDING`) が
    /// すべて `require_established` で失敗するため、新たな `SendOnStream` は積まれない。
    /// 保留中の subscription は回収しないので、未送出の保留はそのまま残る。
    /// またイベントが一切来ない間は、回収が次の `drain_events` まで遅延する。
    pub(super) async fn cleanup_closed_requests(&mut self) {
        let forgotten = {
            let mut session = lock_session(&self.session);
            forget_ready_requests(&mut session, &self.closed_request_streams)
        };
        self.finish_forgotten(forgotten).await;
    }

    /// 回収した request の後始末を行う
    ///
    /// `forgotten` は [`forget_ready_requests`] が返した request_id であることを前提とする。
    /// ロックを保持したまま `finish()` を待つと Session を使う他のタスクを止めてしまうため、
    /// 台帳から取り出してから呼ぶ。
    pub(super) async fn finish_forgotten(&mut self, forgotten: Vec<u64>) {
        for request_id in forgotten {
            self.closed_request_streams.remove(&request_id);
            self.bidi_stop_txs.remove(&request_id);
            // FETCH 応答 stream の台帳も request の回収で破棄する
            self.outgoing_fetch_streams
                .retain(|_, rid| *rid != request_id);
            if let Some(mut send) = self.bidi_sends.remove(&request_id)
                && let Err(e) = send.finish().await
            {
                tracing::warn!(
                    "Failed to finish bidi request stream (request_id={request_id}): {e}"
                );
            }
        }
    }
}

/// 回収してよい終端済み request を Session から破棄し、その request_id を返す
///
/// 通常経路 (`drain_events`) では、キューが空であることを観測したのと同じロック保持で呼ぶ。
/// flush は同じロックを取るため、「保留 PUBLISH_DONE がキューに積まれる前に回収してしまう」
/// 競合を閉じる。セッション終了後の `cleanup_closed_requests` はキューが空である観測を伴わないが、
/// flush の契機がすべて `require_established` で失敗するため同じ競合は起きない。判定と
/// `Session::forget_subscription` / `Session::forget_fetch` を分離できない (分離するとロックを
/// 解放した隙に flush が入る) ため、本関数は破棄まで行う。個々の判定は純関数
/// (`should_forget_subscription`) に保つ。
fn forget_ready_requests(session: &mut Session, closed_request_streams: &HashSet<u64>) -> Vec<u64> {
    let mut forgotten = Vec::new();
    for request_id in closed_request_streams.iter().copied() {
        // 保留中の PUBLISH_DONE がある間は Session が cleanup 不可を返す
        let subscription_forgettable = session.subscription_cleanup_ready(request_id) == Some(true);
        if subscription_forgettable && session.forget_subscription(request_id).is_some() {
            forgotten.push(request_id);
            continue;
        }
        // fetch / track_status には保留 PUBLISH_DONE に相当する状態が無いため、
        // Session の判定 (fetch_cleanup_ready) をそのまま使う
        if session.fetch_cleanup_ready(request_id) == Some(true)
            && session.forget_fetch(request_id).is_some()
        {
            forgotten.push(request_id);
        }
    }
    forgotten
}
