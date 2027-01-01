//! QUIC クライアント接続の確立
//!
//! TLS / ALPN / DATAGRAM を設定し、tobi-quic で接続を確立する。

use tokio::sync::mpsc;

use crate::error::TransportError;

/// ALPN プロトコル識別子 (draft-ietf-moq-transport-23 §6.2 (Session establishment))
pub(crate) const ALPN: &[u8] = crate::MOQT_PROTOCOL.as_bytes();

/// tobi-quic を使うヘルパー
pub(crate) mod tobi;

/// tobi-quic の qlog 出力
pub(crate) mod qlog;

mod connection;

// 実装の型は `transport` の公開 enum のフィールドとして外部へ現れるため、
// 型の到達可能性を保つ必要がある。
pub use connection::{
    Connected, Connection, PathMetrics, RecvStream, SendStream, StreamAcceptor, TransportMetrics,
};
pub(crate) use connection::{close_application, connect_with_tls};

/// peer から受信した STOP_SENDING の観測結果
///
/// RFC 9000 §19.5 の STOP_SENDING を、送信ストリームを所有する MOQT 層へ渡すための値である。
/// `error_code` は QUIC の wire コードであり、MOQT のコードと同じ code space を使う。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StopSendingObserved {
    /// STOP_SENDING の対象となったストリーム ID
    pub stream_id: u64,
    /// peer が載せた wire のエラーコード
    pub error_code: u64,
}

/// peer の STOP_SENDING の観測を受け取る receiver
///
/// 接続終了で channel が閉じると `recv` は `None` を返す。呼び出し側は receiver を落として
/// 観測を止めること (閉じた receiver を poll し続けると待たずに `None` が返り続ける)。
pub type StopSendingReceiver = mpsc::UnboundedReceiver<StopSendingObserved>;

/// QUIC 実装のエラー
///
/// tobi-quic のエラー型を、MOQT 層が必要とする分類だけを持つ共通型に写す。
/// 実装固有のメッセージは [`QuicError::Other`] に文字列で保持する。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuicError {
    /// peer が STOP_SENDING で送信方向を終端した (RFC 9000 §19.5)
    Stopped {
        /// peer が載せたアプリケーションエラーコード
        error_code: u64,
    },
    /// peer が RESET_STREAM で受信方向を終端した (RFC 9000 §19.4)
    Reset {
        /// peer が載せたアプリケーションエラーコード
        error_code: u64,
        /// `RESET_STREAM_AT` の Reliable Size (draft-ietf-quic-reliable-stream-reset-11 §5)
        ///
        /// `RESET_STREAM` で終端した場合は `None`。
        reliable_size: Option<u64>,
    },
    /// 接続が終了した
    ConnectionClosed,
    /// peer が application error で接続を終了した
    ///
    /// RFC 9000 §19.19 の `CONNECTION_CLOSE` (type 0x1d) が運ぶ application error code を
    /// 保持する。draft-ietf-moq-transport-23 §6.6 (Termination) の transport 層の終了であり、
    /// コードは §12.2 (Session Termination Codes) の値として扱える。理由 (reason phrase) は
    /// tobi-quic の公開 API から取得できないため保持しない。
    PeerClosed {
        /// peer が載せた application error code
        error_code: u64,
    },
    /// 上記以外のエラー
    Other(String),
}

impl std::fmt::Display for QuicError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stopped { error_code } => {
                write!(f, "stream stopped by peer: error_code={error_code:#x}")
            }
            Self::Reset {
                error_code,
                reliable_size,
            } => match reliable_size {
                Some(reliable_size) => write!(
                    f,
                    "stream reset by peer: error_code={error_code:#x}, reliable_size={reliable_size}"
                ),
                None => write!(f, "stream reset by peer: error_code={error_code:#x}"),
            },
            Self::ConnectionClosed => write!(f, "connection closed"),
            Self::PeerClosed { error_code } => {
                write!(f, "session closed by peer: error_code={error_code:#x}")
            }
            Self::Other(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for QuicError {}

impl From<QuicError> for TransportError {
    fn from(e: QuicError) -> Self {
        match e {
            // peer 起点の終了コードは I/O 層がセッション終了として扱えるよう variant を保つ
            QuicError::PeerClosed { error_code } => Self::PeerSessionClosed { error_code },
            e => Self::Quic(e.to_string()),
        }
    }
}

/// tobi-quic のエラーを共通の QUIC エラーへ写す
impl From<tobi_quic::Error> for QuicError {
    fn from(e: tobi_quic::Error) -> Self {
        match e {
            tobi_quic::Error::Stream(tobi_quic::StreamError::Stopped { error_code }) => {
                Self::Stopped { error_code }
            }
            tobi_quic::Error::Stream(tobi_quic::StreamError::Reset {
                error_code,
                reliable_size,
                ..
            }) => Self::Reset {
                error_code,
                reliable_size,
            },
            tobi_quic::Error::Connection(reason) => connection_lost(reason),
            tobi_quic::Error::Stream(tobi_quic::StreamError::ConnectionLost(reason)) => {
                connection_lost(reason)
            }
            e => Self::Other(e.to_string()),
        }
    }
}

/// tobi-quic の接続終了理由を共通の QUIC エラーへ写す
///
/// tobi-quic の `ConnectionError` は終了の起点 (自側 / peer) を公開しないため、
/// application error による終了は起点を問わず [`QuicError::PeerClosed`] にする。
/// 自側の close 後にこの値が現れても、`Session` は既に Closing / Closed であり
/// I/O 層は新しいセッション終了イベントを発行しない。
fn connection_lost(reason: tobi_quic::ConnectionError) -> QuicError {
    match reason {
        tobi_quic::ConnectionError::Application { code, .. } => {
            QuicError::PeerClosed { error_code: code }
        }
        _ => QuicError::ConnectionClosed,
    }
}

/// 接続の終了理由
///
/// テスト用の peer が、client が送った終了コードを観測するために使う。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseReason {
    /// アプリケーションエラーで閉じた
    Application {
        /// 終了コード
        code: u64,
    },
    /// 正常終了 (終了コード 0)
    Normal,
    /// その他の終了
    Other(String),
}

impl CloseReason {
    /// アプリケーションエラーコードを取り出す
    ///
    /// 正常終了はコード 0 として扱う。終了コードを持たない終了 (タイムアウトなど) は
    /// `None` を返す。
    pub fn application_code(&self) -> Option<u64> {
        match self {
            Self::Application { code } => Some(*code),
            Self::Normal => Some(0),
            Self::Other(_) => None,
        }
    }
}

/// パケットの診断を有効にするか (環境変数 `MOQT_PACKET_DIAG=1` で明示的に有効化)
pub(crate) fn packet_diag_enabled() -> bool {
    std::env::var("MOQT_PACKET_DIAG").is_ok_and(|v| v == "1")
}

/// 交渉されたサブプロトコルが MOQT の識別子かを検証する
///
/// draft-ietf-moq-transport-23 §6.2: draft の ALPN は `moqt-` に draft 番号を付けた値で
/// あり、draft-23 では `moqt-23` である。識別子が一致しない接続は MOQT のセッションを
/// 運べないため、確立しない。
pub(crate) fn verify_alpn(selected: Option<&[u8]>) -> std::result::Result<(), TransportError> {
    if selected == Some(ALPN) {
        return Ok(());
    }
    Err(TransportError::Quic(format!(
        "the server did not select the MOQT ALPN ({}): {}",
        crate::MOQT_PROTOCOL,
        selected.map_or_else(
            || "none".to_string(),
            |value| String::from_utf8_lossy(value).into_owned()
        )
    )))
}

/// 接続終了を表すエラーかどうか
///
/// ストリームの受理は、接続が終了すると [`QuicError::ConnectionClosed`] を返す。
/// MOQT 層は「それ以上ストリームが来ない」ことを `Ok(None)` で扱うため、
/// 接続終了だけを受理の終端として切り分ける。
pub(crate) fn is_connection_closed(error: &QuicError) -> bool {
    matches!(error, QuicError::ConnectionClosed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 選択されたサブプロトコルが moqt-23 なら受理する
    #[test]
    fn verify_alpn_accepts_moqt_23() {
        verify_alpn(Some(crate::MOQT_PROTOCOL.as_bytes())).expect("moqt-23 は受理されること");
    }

    /// draft 22 の識別子と選択なしは交渉失敗にする
    ///
    /// draft の ALPN は `moqt-` に draft 番号を付けた値なので、draft 番号が異なる値は
    /// 別のプロトコルである。空の選択 (サーバーが ALPN を返さない場合) も MOQT の
    /// セッションを運べない。
    #[test]
    fn verify_alpn_rejects_other_identifiers() {
        for selected in [
            Some(&b"moqt-22"[..]),
            Some(b"moqt"),
            Some(b"h3"),
            Some(b""),
            None,
        ] {
            let error = verify_alpn(selected).expect_err("拒否されること");
            let message = match &error {
                TransportError::Quic(message) => message,
                other => panic!("TransportError::Quic を期待したが {other:?} だった"),
            };
            assert!(
                message.contains("did not select the MOQT ALPN"),
                "交渉失敗の error であること: {message}"
            );
        }
    }

    /// 正常終了は終了コード 0 として扱う
    #[test]
    fn close_reason_maps_normal_to_zero() {
        assert_eq!(
            CloseReason::Application { code: 7 }.application_code(),
            Some(7)
        );
        assert_eq!(CloseReason::Normal.application_code(), Some(0));
        assert_eq!(
            CloseReason::Other("timeout".into()).application_code(),
            None
        );
    }
}
