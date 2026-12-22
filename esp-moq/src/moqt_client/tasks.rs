//! 制御ストリームと bidi request stream を受信する task の起動

use tokio::sync::mpsc;

use shiguredo_moqt::message::ControlMessage;

use crate::transport::BidiStreamAcceptor;

use super::control::{BidiMessage, ControlIncoming, ControlStream, StopSendingCommand, StreamRead};

/// 制御ストリームの受信 task を起動する
pub(super) fn spawn_control_recv_task(
    mut stream: ControlStream,
) -> (mpsc::Receiver<ControlIncoming>, tokio::task::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel::<ControlIncoming>(16);
    let handle = tokio::spawn(async move {
        loop {
            match stream.recv_message().await {
                Ok(message) => {
                    let is_closed = matches!(message, StreamRead::Closed(_));
                    if tx.send(Ok(message)).await.is_err() || is_closed {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e)).await;
                    break;
                }
            }
        }
    });
    (rx, handle)
}

/// bidi request stream の受信 task を起動する
///
/// メインループから停止指示 (`mpsc`) を受けると、受信半に STOP_SENDING を送出し、
/// その結果を `ack` で返して終了する。
pub(super) fn spawn_bidi_recv_task(
    request_id: u64,
    mut stream: ControlStream,
    tx: mpsc::Sender<BidiMessage>,
    mut stop_rx: mpsc::Receiver<StopSendingCommand>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                command = stop_rx.recv() => {
                    // 停止指示を受けたら受信半に STOP_SENDING を送出し、結果を依頼元へ返す
                    if let Some(command) = command {
                        let result = stream.stop_sending(command.error_code).await;
                        let _ = command.ack.send(result);
                    }
                    break;
                }
                message = stream.recv_message() => {
                    match message {
                        Ok(message) => {
                            let is_closed = matches!(message, StreamRead::Closed(_));
                            if tx.send(BidiMessage::Response(request_id, Ok(message))).await.is_err() || is_closed {
                                break;
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(BidiMessage::Response(request_id, Err(e))).await;
                            break;
                        }
                    }
                }
            }
        }
    })
}

/// peer (MOQT relay) が開始する bidi request stream を受け入れる task を起動する
///
/// relay は subscriber の SUBSCRIBE / FETCH を publisher 側 session の新しい
/// request stream として転送する (draft-ietf-moq-transport-23 §6.3 (Session initialization))。
/// ストリームごとに reader task を起こし、decode できる先頭メッセージを
/// [`BidiMessage::PeerRequest`] (本実装が扱う 4 種類) または [`BidiMessage::PeerRequestRejected`]
/// (それ以外) としてメインループへ渡す。decode できない先頭メッセージは
/// [`BidiMessage::PeerRequestError`] として渡す。以降のメッセージは、先頭メッセージをアプリへ
/// 渡したストリームでは通常の bidi メッセージと同じ経路で流し、拒否したストリームでは Session が
/// 受理していないため読み捨て、終端を [`BidiMessage::RejectedRequestStreamClosed`] として渡す。
pub(super) fn spawn_peer_bidi_accept_task(
    mut acceptor: BidiStreamAcceptor,
    tx: mpsc::Sender<BidiMessage>,
    max_control_message_size: u64,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let pair = match acceptor.accept_bidi_stream().await {
                Ok(Some(pair)) => pair,
                Ok(None) => break,
                Err(e) => {
                    tracing::warn!("Failed to accept peer bidi stream: {e}");
                    break;
                }
            };
            let (send, recv) = pair;
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut stream = ControlStream::new(recv, max_control_message_size);
                // 先頭メッセージが request の開始メッセージである
                let first = match stream.recv_message().await {
                    Ok(StreamRead::Value(message)) => message,
                    Ok(StreamRead::Closed(_)) => return,
                    Err(e) => {
                        // decode 失敗は warn ログで破棄せず main ループへ伝える
                        // (破棄すると §8.3 / §8.9 が MUST とするセッション終了を果たせない)
                        tracing::warn!("Failed to read peer request start message: {e}");
                        let _ = tx.send(BidiMessage::PeerRequestError(e)).await;
                        return;
                    }
                };
                // アプリへ渡すのは本実装が扱う 4 種類だけにする。§6.3 (Session initialization) の
                // 7 種類判定と、未対応 request の拒否 / 7 種類以外のセッション終了は Session が
                // 持つため、それ以外はアプリへ渡さず Session に判定させる
                let Some(request_id) = request_id_of(&first) else {
                    // request stream の先頭に置けないメッセージ (応答専用の NAMESPACE /
                    // NAMESPACE_DONE / PUBLISH_SKIPPED など) である。Session に判定させるため
                    // 送信半ごと main ループへ渡し、受信半は終端まで読む (drop すると peer へ
                    // STOP_SENDING が届く)
                    if tx
                        .send(BidiMessage::PeerRequestRejected {
                            message: first,
                            send,
                        })
                        .await
                        .is_err()
                    {
                        return;
                    }
                    read_rejected_request_stream(stream, tx, None).await;
                    return;
                };
                let (stop_tx, mut stop_rx) = mpsc::channel::<StopSendingCommand>(1);
                if tx
                    .send(BidiMessage::PeerRequest {
                        request_id,
                        message: first,
                        send,
                        stop_tx,
                    })
                    .await
                    .is_err()
                {
                    return;
                }
                loop {
                    tokio::select! {
                        biased;
                        command = stop_rx.recv() => {
                            if let Some(command) = command {
                                let result = stream.stop_sending(command.error_code).await;
                                let _ = command.ack.send(result);
                            }
                            break;
                        }
                        message = stream.recv_message() => {
                            match message {
                                Ok(message) => {
                                    let is_closed = matches!(message, StreamRead::Closed(_));
                                    if tx
                                        .send(BidiMessage::Response(request_id, Ok(message)))
                                        .await
                                        .is_err()
                                        || is_closed
                                    {
                                        break;
                                    }
                                }
                                Err(e) => {
                                    let _ = tx
                                        .send(BidiMessage::Response(request_id, Err(e)))
                                        .await;
                                    break;
                                }
                            }
                        }
                    }
                }
            });
        }
    })
}

/// 拒否した request stream の終端まで読み続ける
///
/// Session が受理しないストリームであるため、先頭メッセージ以外は読み捨てる。受信半を drop
/// すると peer へ STOP_SENDING が届くため終端まで読む。終端は main ループへ伝え、Session が
/// 拒否した request の記録を回収できるようにする。
async fn read_rejected_request_stream(
    mut stream: ControlStream,
    tx: mpsc::Sender<BidiMessage>,
    request_id: Option<u64>,
) {
    loop {
        match stream.recv_message().await {
            Ok(StreamRead::Value(_)) => {
                // 先頭メッセージ以外は Session が受理していないため読み捨てる
                // (メッセージ全体はログに出さない。AUTHORIZATION_TOKEN を含み得る)
                tracing::debug!("Dropping a message on a rejected request stream");
            }
            Ok(StreamRead::Closed(end)) => {
                let _ = tx
                    .send(BidiMessage::RejectedRequestStreamClosed { request_id, end })
                    .await;
                return;
            }
            Err(e) => {
                // 終端を観測できないまま読めなくなった。Session へ終端を通知できないため、
                // 拒否した request の記録はセッション終了まで残る
                tracing::warn!("Failed to read a rejected request stream: {e}");
                return;
            }
        }
    }
}

/// request の開始メッセージから Request ID を取り出す
///
/// draft-ietf-moq-transport-23 §6.3 (Session initialization) は bidi request stream の先頭
/// メッセージを 7 種類 (SUBSCRIBE / PUBLISH / FETCH / PUBLISH_NAMESPACE /
/// SUBSCRIBE_NAMESPACE / TRACK_STATUS / SUBSCRIBE_TRACKS) に限る。7 種類すべてがアプリへ
/// 渡す request であり、それ以外のメッセージは応答専用か未定義である。
fn request_id_of(message: &ControlMessage) -> Option<u64> {
    match message {
        ControlMessage::Subscribe(m) => Some(m.request_id),
        ControlMessage::Publish(m) => Some(m.request_id),
        ControlMessage::Fetch(m) => Some(m.request_id),
        ControlMessage::TrackStatus(m) => Some(m.request_id),
        ControlMessage::PublishNamespace(m) => Some(m.request_id),
        ControlMessage::SubscribeNamespace(m) => Some(m.request_id),
        ControlMessage::SubscribeTracks(m) => Some(m.request_id),
        _ => None,
    }
}
