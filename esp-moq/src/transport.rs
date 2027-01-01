//! QUIC トランスポート抽象化層
//!
//! QUIC 直接接続のストリームと datagram を扱う型を定義する。
//! publisher (送信側) と subscriber (受信側) の双方が利用する union API を提供し、
//! 利用側は必要なメソッドだけを呼び出す。

use std::collections::VecDeque;
use std::sync::Arc;

use bytes::Bytes;
use shiguredo_moqt::session::types::RequestStreamEnd;

use crate::error::TransportError;
use crate::quic::QuicError;

/// 受信ストリームから取り出した 1 要素
pub enum RecvChunk {
    /// 受信したデータ
    Data(Bytes),
    /// peer によるストリームの終端
    End(RequestStreamEnd),
}

/// peer が transport 層でセッションを終了したときに観測した終了コードと理由
///
/// native QUIC は `CONNECTION_CLOSE` の application error code だけを取得でき、理由は
/// 取得できないため空文字列になる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PeerSessionClose {
    /// peer が載せた application error code
    pub(crate) code: u64,
    /// peer が載せた理由 (QUIC では取得できないため空文字列)
    pub(crate) reason: String,
}

/// 送信ストリーム
pub enum SendStream {
    /// QUIC 直接接続の送信ストリーム
    Quic(crate::quic::SendStream),
}

impl SendStream {
    /// データを送信する
    pub async fn send(&mut self, data: impl AsRef<[u8]>) -> Result<(), TransportError> {
        match self {
            SendStream::Quic(s) => s.send_all(data.as_ref()).await.map_err(|e| {
                TransportError::from_send_error(e, |e| TransportError::Quic(format!("{e}")))
            }),
        }
    }

    /// 所有する `Vec<u8>` をコピーせずに送信する
    ///
    /// `Vec<u8>` を `Bytes` へゼロコピーで変換し、tobi-quic の `send_all_bytes` へ渡す。
    pub async fn send_owned(&mut self, data: Vec<u8>) -> Result<(), TransportError> {
        match self {
            SendStream::Quic(s) => s.send_all_bytes(Bytes::from(data)).await.map_err(|e| {
                TransportError::from_send_error(e, |e| TransportError::Quic(format!("{e}")))
            }),
        }
    }

    /// 所有する `Bytes` のチャンク列を連結せずに送信する
    ///
    /// ヘッダーと payload を別バッファのまま tobi-quic へ渡す。チャンクは
    /// 1 KiB 以上の部分が `Bytes` の確保を共有する。
    pub async fn send_owned_chunks(&mut self, chunks: &[Bytes]) -> Result<(), TransportError> {
        match self {
            SendStream::Quic(s) => s.send_all_bytes_vectored(chunks).await.map_err(|e| {
                TransportError::from_send_error(e, |e| TransportError::Quic(format!("{e}")))
            }),
        }
    }

    /// ストリーム ID を返す
    pub fn stream_id(&self) -> u64 {
        match self {
            SendStream::Quic(s) => s.id(),
        }
    }

    /// ストリームを終了する
    pub async fn finish(&mut self) -> Result<(), TransportError> {
        match self {
            SendStream::Quic(s) => s.finish().await.map_err(|e| {
                TransportError::from_send_error(e, |e| TransportError::Quic(format!("{e}")))
            }),
        }
    }

    /// ストリームの送信方向を reset する
    ///
    /// `reliable_size` が `Some(n)` の場合は `RESET_STREAM_AT` を使うが、QUIC 直接接続は
    /// 未対応のため [`TransportError::Unsupported`] を返す。`None` は従来の RESET_STREAM である。
    pub async fn reset(
        &mut self,
        error_code: u64,
        reliable_size: Option<u64>,
    ) -> Result<(), TransportError> {
        match self {
            SendStream::Quic(s) => {
                reject_reliable_size(reliable_size)?;
                s.reset(error_code).await.map_err(|e| {
                    TransportError::from_send_error(e, |e| TransportError::Quic(format!("{e}")))
                })
            }
        }
    }
}

/// Reliable Size 付き reset がこの transport で未対応であることを表すエラー
fn unsupported_reliable_size() -> TransportError {
    TransportError::Unsupported(
        "RESET_STREAM_AT is not supported by the native QUIC transport".to_string(),
    )
}

/// QUIC 直接接続で Reliable Size 付き reset を拒否する
fn reject_reliable_size(reliable_size: Option<u64>) -> Result<(), TransportError> {
    if reliable_size.is_some() {
        return Err(unsupported_reliable_size());
    }
    Ok(())
}

/// 受信ストリーム
pub enum RecvStream {
    /// QUIC 直接接続の受信ストリーム
    Quic(crate::quic::RecvStream),
    /// 型判定で読み取ったバイト列を再供給する受信ストリーム
    ///
    /// SETUP 完了前に制御ストリームより先に到着したデータストリームを保持するときに使う。
    /// 先頭の stream type varint だけでなく、同じチャンクで読み取った後続バイトも `prefix` に
    /// 入れておき、利用側が改めて型とヘッダを読めるようにする。
    Prefetched {
        /// 型判定で読み取ったバイト列
        prefix: Bytes,
        /// `prefix` の何バイト目まで再生したか
        offset: usize,
        /// 本来の受信ストリーム
        stream: Box<RecvStream>,
    },
}

impl RecvStream {
    /// QUIC の受信ストリームを作る
    pub(crate) fn new_quic(stream: crate::quic::RecvStream) -> Self {
        Self::Quic(stream)
    }

    /// 型判定で読み取ったバイト列を保持する受信ストリームを作る
    pub(crate) fn new_prefetched(prefix: Bytes, stream: RecvStream) -> Self {
        Self::Prefetched {
            prefix,
            offset: 0,
            stream: Box::new(stream),
        }
    }

    /// データまたは終端を受信する
    pub async fn receive_chunk(&mut self) -> Result<RecvChunk, TransportError> {
        match self {
            RecvStream::Quic(stream) => match stream.receive().await {
                Ok(Some(data)) => Ok(RecvChunk::Data(data)),
                Ok(None) => Ok(RecvChunk::End(RequestStreamEnd::Fin)),
                Err(QuicError::Reset {
                    error_code,
                    reliable_size,
                }) => {
                    // QUIC 経路は QUIC のコード空間であり常にコードがあるため Some にする。
                    // `RESET_STREAM_AT` を受信した場合は Reliable Size が載る
                    Ok(RecvChunk::End(RequestStreamEnd::Reset {
                        error_code: Some(error_code),
                        reliable_size,
                    }))
                }
                // QUIC のコード空間の情報 (peer の application error など) を失わないよう、
                // 文字列へ畳まずに共通の写像を通す
                Err(e) => Err(TransportError::from(e)),
            },
            RecvStream::Prefetched {
                prefix,
                offset,
                stream,
            } => {
                if *offset < prefix.len() {
                    let data = prefix.slice(*offset..);
                    *offset = prefix.len();
                    Ok(RecvChunk::Data(data))
                } else {
                    Box::pin(stream.receive_chunk()).await
                }
            }
        }
    }

    /// 受信方向へ STOP_SENDING を送出する
    ///
    /// draft-ietf-moq-transport-23 §6.4.2.3 (Request Cancellation and Rejection): 受信方向の
    /// cancel は STOP_SENDING で行う。error code は §12.5 (Stream Reset Error Codes) から選ぶ。
    /// この節番号・規則は draft 由来であり将来の draft 改版で変わる可能性がある。
    pub async fn stop_sending(&mut self, error_code: u64) -> Result<(), TransportError> {
        match self {
            RecvStream::Quic(stream) => stream
                .stop_sending(error_code)
                .await
                .map_err(|e| TransportError::Quic(format!("{e}"))),
            RecvStream::Prefetched { stream, .. } => {
                Box::pin(stream.stop_sending(error_code)).await
            }
        }
    }

    /// ストリーム ID を返す
    pub fn stream_id(&self) -> u64 {
        match self {
            RecvStream::Quic(stream) => stream.id(),
            RecvStream::Prefetched { stream, .. } => stream.stream_id(),
        }
    }
}

/// 送信ストリームを開くためのハンドル (Clone 可能)
///
/// 将来の FETCH 等でデータストリームを開く際にも使用する。
#[derive(Clone)]
pub enum StreamHandle {
    /// QUIC 直接接続の接続ハンドル
    ///
    /// Clone 可能であり、複数タスクから同じ接続を操作できる。
    Quic(crate::quic::Connection),
}

impl StreamHandle {
    /// 新しい送信ストリームを開く
    pub async fn open_send_stream(&self) -> Result<SendStream, TransportError> {
        match self {
            StreamHandle::Quic(handle) => {
                // ピアが許可した枠が空くまで待つ
                let stream = handle
                    .open_send_stream_wait()
                    .await
                    .map_err(|e| TransportError::Quic(format!("{e}")))?;
                Ok(SendStream::Quic(stream))
            }
        }
    }

    /// 新しい双方向ストリームを開く (リクエスト-レスポンス用)
    ///
    /// draft-ietf-moq-transport-23 §6.3 (Session initialization): PUBLISH / SUBSCRIBE 等の
    /// リクエストメッセージは双方向ストリームで送受信する。
    pub async fn open_bidi_stream(&self) -> Result<(SendStream, RecvStream), TransportError> {
        match self {
            StreamHandle::Quic(handle) => {
                // `open_send_stream` と同じ理由で、枠が空くまで待つ variant を使う
                let (send, recv) = handle
                    .open_bidirectional_stream_wait()
                    .await
                    .map_err(|e| TransportError::Quic(format!("{e}")))?;
                Ok((SendStream::Quic(send), RecvStream::new_quic(recv)))
            }
        }
    }

    /// 接続の現在の性能指標を返す
    ///
    /// BBR 系の輻輳制御の帯域推定、パスごとの RTT / cwnd / pacing、接続全体の
    /// 損失と DATAGRAM 破棄を返す。アプリのビットレート制御や音声品質の監視に使う。
    pub async fn transport_metrics(&self) -> crate::quic::TransportMetrics {
        match self {
            StreamHandle::Quic(handle) => handle.transport_metrics().await,
        }
    }

    /// peer が transport 層でセッションを終了したときの終了コードと理由を返す
    ///
    /// native QUIC は `CONNECTION_CLOSE` の application error code だけを返し、理由は
    /// 空文字列になる (`Connection::peer_session_close` の doc を参照)。
    /// peer の終了をまだ観測していない場合も `None` を返す。
    pub(crate) async fn peer_session_close(&self) -> Option<PeerSessionClose> {
        match self {
            StreamHandle::Quic(handle) => {
                handle.peer_session_close().map(|code| PeerSessionClose {
                    code,
                    reason: String::new(),
                })
            }
        }
    }

    /// 接続をクローズする
    ///
    /// QUIC では application error code を `CONNECTION_CLOSE` に載せる。
    /// セッション状態を終了へ移すため、以降は新しいストリームの open と datagram の送信が
    /// 拒否される (§6)。
    pub async fn close(&self, code: u64, _reason: &str) -> Result<(), TransportError> {
        match self {
            StreamHandle::Quic(handle) => {
                // 可変長整数に収まらないコードは UNKNOWN (0) で閉じる
                crate::quic::close_application(handle, code).await?;
                Ok(())
            }
        }
    }

    /// datagram を送信する (publisher 側で使用)
    ///
    /// QUIC の送信のキューが満杯のときは、空きができるまで待つ。datagram は再送されないため、
    /// ここで捨てると音声が飛ぶ。満杯になるのは回線が詰まっているときであり、待てば送れる。
    /// 待たずにエラーを返すと、購読側は音声を一切受け取れないまま publisher が終了する。
    pub async fn send_datagram(&self, data: &[u8]) -> Result<(), TransportError> {
        match self {
            StreamHandle::Quic(handle) => {
                // 送信キューの空きができるまで待つ。待たずに捨てると音声が飛ぶ
                handle
                    .send_datagram_wait(Bytes::copy_from_slice(data))
                    .await
                    .map_err(|e| TransportError::Quic(format!("datagram send error: {e}")))
            }
        }
    }

    /// datagram を待たずに送信する (publisher の音声向け)
    ///
    /// QUIC の送信キューが満杯のときは、tobi-quic がキュー内の最も古い payload を
    /// 捨てて新しい payload を積む。音声は再送されないため、古いフレームを待って
    /// publisher タスクを詰まらせるより、新しいフレームを優先する。
    pub async fn send_datagram_nowait(&self, data: &[u8]) -> Result<(), TransportError> {
        self.send_datagram_nowait_owned(data.to_vec()).await
    }

    /// 組み立て済みの datagram を、複製せずに待たずで送信する
    ///
    /// 音声送信のように送信直前に datagram のバイト列を組み立てる経路では、組み立てた
    /// `Vec` をそのまま QUIC へ渡して余分な全量コピーを避ける。
    pub(crate) async fn send_datagram_nowait_owned(
        &self,
        data: Vec<u8>,
    ) -> Result<(), TransportError> {
        match self {
            StreamHandle::Quic(handle) => handle
                .send_datagram_nowait(Bytes::from(data))
                .await
                .map_err(|e| TransportError::Quic(format!("datagram send error: {e}"))),
        }
    }

    /// datagram を受信する (subscriber 側で使用)
    ///
    /// 1 つ届くまで待つ。空のまま返すと呼び出し側の受信ループが空回りして
    /// CPU を 1 コア使い切り、同じ runtime で動く接続の I/O を飢えさせる。
    pub async fn recv_datagrams(&self) -> Result<Vec<Bytes>, TransportError> {
        match self {
            StreamHandle::Quic(handle) => match handle.receive_datagram().await {
                Ok(datagram) => Ok(vec![datagram]),
                // 接続が終了した。MOQT 層の受信ループを待たせないようセッション終了として返す
                Err(QuicError::ConnectionClosed) => Err(TransportError::ConnectionClosed),
                Err(e) => Err(TransportError::Quic(format!("datagram receive error: {e}"))),
            },
        }
    }
}

/// 単方向ストリーム (data stream) を受け入れるためのアクセプター (subscriber 側で使用)
pub enum StreamAcceptor {
    /// QUIC 直接接続のストリーム受理
    ///
    /// 単方向と双方向の受理を別のタスクから同時に待つため `Arc` で共有する。
    Quic(Arc<crate::quic::StreamAcceptor>),
    /// SETUP 完了前に受理して保持したデータストリームを持つ acceptor
    ///
    /// control stream を探す間に既知のデータストリームが届いた場合、通常の
    /// トランスポートキューより先に保持分を返す。
    Prefetched {
        /// SETUP 完了まで保持したデータストリーム
        pending: VecDeque<RecvStream>,
        /// 保持分を返し終えた後に使う本来の acceptor
        inner: Box<StreamAcceptor>,
    },
}

impl StreamAcceptor {
    /// SETUP 完了前に保持したデータストリームを先に返す acceptor を作る
    pub(crate) fn with_prefetched(self, pending: VecDeque<RecvStream>) -> Self {
        if pending.is_empty() {
            self
        } else {
            Self::Prefetched {
                pending,
                inner: Box::new(self),
            }
        }
    }

    /// 単方向ストリーム (data stream) を 1 つ受け入れる
    ///
    /// 接続が閉じた場合は `Ok(None)` を返す。
    pub async fn accept_recv_stream(&mut self) -> Result<Option<RecvStream>, TransportError> {
        match self {
            StreamAcceptor::Quic(acceptor) => match acceptor.accept_receive_stream().await {
                Ok(stream) => Ok(Some(RecvStream::new_quic(stream))),
                // 接続終了は「これ以上ストリームが来ない」として扱う
                Err(e) if crate::quic::is_connection_closed(&e) => Ok(None),
                // peer の application error は終了コードを保ったまま返す
                Err(e) => Err(TransportError::from(e)),
            },
            StreamAcceptor::Prefetched { pending, inner } => {
                if let Some(stream) = pending.pop_front() {
                    Ok(Some(stream))
                } else {
                    Box::pin(inner.accept_recv_stream()).await
                }
            }
        }
    }
}

/// peer が開始する双方向ストリーム (request stream) を受け入れるためのアクセプター
///
/// MOQT relay は subscriber の SUBSCRIBE / FETCH を publisher 側 session の新しい
/// request stream として転送する (draft-ietf-moq-transport-23 §6.3 (Session initialization))。
/// publisher はこのストリームを受理しなければ要求に応答できない。
pub enum BidiStreamAcceptor {
    /// QUIC 直接接続の双方向ストリーム受理 (`StreamAcceptor` と実体を共有する)
    Quic(Arc<crate::quic::StreamAcceptor>),
}

impl BidiStreamAcceptor {
    /// 双方向ストリーム (peer 起動 request stream) を 1 つ受け入れる
    ///
    /// 接続が閉じた場合は `Ok(None)` を返す。
    pub async fn accept_bidi_stream(
        &mut self,
    ) -> Result<Option<(SendStream, RecvStream)>, TransportError> {
        match self {
            BidiStreamAcceptor::Quic(acceptor) => {
                match acceptor.accept_bidirectional_stream().await {
                    Ok((send, recv)) => {
                        Ok(Some((SendStream::Quic(send), RecvStream::new_quic(recv))))
                    }
                    // 接続終了は「これ以上ストリームが来ない」として扱う
                    Err(e) if crate::quic::is_connection_closed(&e) => Ok(None),
                    // peer の application error は終了コードを保ったまま返す
                    Err(e) => Err(TransportError::from(e)),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reliable Size 付き reset は QUIC 直接接続では拒否する
    #[test]
    fn reliable_size_is_rejected_for_native_quic() {
        assert!(reject_reliable_size(None).is_ok());
        let error = reject_reliable_size(Some(1)).expect_err("拒否されること");
        assert!(
            matches!(error, TransportError::Unsupported(_)),
            "Unsupported になること: {error:?}"
        );
    }
}
