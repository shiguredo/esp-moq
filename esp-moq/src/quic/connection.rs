//! tobi-quic でネイティブ QUIC 接続を確立する実装

use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use tobi_quic::{Client, ClientTlsConfig, Connect, Connection as TobiConnection, IoConfig};

use super::CloseReason;
use super::tobi;
pub use super::tobi::RecvStream;
use super::{QuicError, StopSendingReceiver};
use crate::error::{Result, TransportError};

/// 接続を確立する前の接続
///
/// `split` でストリームを開くハンドルと、ストリームを受理するハンドルに分ける。
#[derive(Debug)]
pub struct Connected {
    /// tobi-quic の接続
    inner: TobiConnection,
    /// 接続の所有者がすべて drop されたときに接続を閉じるガード
    close_guard: Arc<CloseGuard>,
}

/// tobi-quic の接続を所有者の drop 時に閉じるガード
///
/// STOP_SENDING の観測タスクは接続ハンドルを保持するため、アプリ側のハンドルを drop
/// するだけでは driver が idle timeout まで残る。最後のガードが drop された時点で
/// close を送り、driver と観測タスクを終了させる。
#[derive(Debug)]
struct CloseGuard {
    connection: TobiConnection,
}

impl CloseGuard {
    fn new(connection: TobiConnection) -> Self {
        Self { connection }
    }
}

impl Drop for CloseGuard {
    fn drop(&mut self) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        // Drop の中で close を待てないため、clone したハンドルを別タスクへ渡して
        // close の完了を待つ
        let connection = self.connection.clone();
        runtime.spawn(async move {
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(1),
                connection.close(0, b"closed"),
            )
            .await;
        });
    }
}

impl Connected {
    /// 接続を操作ハンドルとストリーム受理ハンドルに分割する
    pub(crate) fn split(self) -> (Connection, StreamAcceptor) {
        let Self { inner, close_guard } = self;
        let (handle, acceptor) = inner.split();
        (
            Connection {
                inner: handle,
                _close_guard: Arc::clone(&close_guard),
            },
            StreamAcceptor {
                inner: Arc::new(acceptor),
                _close_guard: close_guard,
            },
        )
    }

    /// 接続元のアドレスを返す
    pub async fn remote_addr(&self) -> std::result::Result<SocketAddr, QuicError> {
        self.inner.remote_addr().await.map_err(tobi::map_error)
    }
}

/// QUIC 接続の現在の性能指標
///
/// tobi-quic の帯域推定・パス情報・接続統計のうち、アプリのビットレート制御と
/// 音声の品質監視に必要な値をまとめたスナップショットである。
#[derive(Debug, Clone, Default)]
pub struct TransportMetrics {
    /// 利用可能なパスの帯域推定の合計 (bytes/sec)
    ///
    /// BBR などの帯域推定を持つ輻輳制御のときだけ値が入る。推定を持たない
    /// 輻輳制御や、利用可能なパスが無いときは `None`。
    pub bandwidth_estimate_bytes_per_sec: Option<u64>,
    /// 利用可能なパスの性能指標
    pub paths: Vec<PathMetrics>,
    /// 接続全体の送信パケット数
    pub sent_packets: u64,
    /// 接続全体の送信バイト数
    pub sent_bytes: u64,
    /// 接続全体の受信パケット数
    pub received_packets: u64,
    /// 接続全体の受信バイト数
    pub received_bytes: u64,
    /// 接続全体の損失パケット数
    pub lost_packets: u64,
    /// 接続全体の再送パケット数
    pub retransmitted_packets: u64,
    /// 送信キューの飽和で破棄した DATAGRAM 数
    pub datagram_send_dropped: u64,
    /// 現在の DATAGRAM 送信キュー長
    pub datagram_send_queue_len: usize,
    /// 受信キューの飽和で破棄した DATAGRAM 数
    pub datagram_recv_dropped: u64,
}

/// 利用可能な 1 パスの性能指標
#[derive(Debug, Clone, Default)]
pub struct PathMetrics {
    /// このパスの帯域推定 (bytes/sec)
    pub bandwidth_estimate_bytes_per_sec: Option<u64>,
    /// pacing rate (bytes/sec)
    pub pacing_rate_bytes_per_sec: Option<u64>,
    /// 輻輳ウィンドウ (bytes)
    pub congestion_window: u64,
    /// 未 ACK の in-flight バイト数
    pub bytes_in_flight: u64,
    /// 平滑化 RTT (マイクロ秒)
    pub smoothed_rtt_us: u64,
    /// 最小 RTT (マイクロ秒)
    pub min_rtt_us: u64,
    /// 最新 RTT (マイクロ秒)
    pub latest_rtt_us: u64,
    /// このパスの損失パケット数
    pub lost_packets: u64,
    /// このパスの再送パケット数
    pub retransmitted_packets: u64,
}

/// ストリームを開く側の接続ハンドル
#[derive(Debug, Clone)]
pub struct Connection {
    /// tobi-quic の接続ハンドル
    inner: TobiConnection,
    /// 接続の所有者がすべて drop されたときに接続を閉じるガード
    _close_guard: Arc<CloseGuard>,
}

impl Connection {
    /// 新しい単方向ストリームを開く
    pub(crate) async fn open_send_stream_wait(&self) -> std::result::Result<SendStream, QuicError> {
        let stream = self
            .inner
            .open_send_stream_wait()
            .await
            .map_err(tobi::map_error)?;
        Ok(SendStream { inner: stream })
    }

    /// 新しい双方向ストリームを開く
    pub(crate) async fn open_bidirectional_stream_wait(
        &self,
    ) -> std::result::Result<(SendStream, RecvStream), QuicError> {
        let stream = self
            .inner
            .open_bidirectional_stream_wait()
            .await
            .map_err(tobi::map_error)?;
        let (send, recv) = stream.split();
        Ok((SendStream { inner: send }, RecvStream::new(recv)))
    }

    /// datagram を送信する
    ///
    /// 送信キューの空きができるまで待つ。待たずに捨てると、再送されない datagram が
    /// 失われる。
    pub(crate) async fn send_datagram_wait(
        &self,
        data: Bytes,
    ) -> std::result::Result<(), QuicError> {
        self.inner
            .send_datagram_wait(data)
            .await
            .map_err(tobi::map_error)
    }

    /// datagram を待たずに送信する
    ///
    /// 送信キューの空きが無いときは、tobi-quic がキュー内の最も古い payload を
    /// 捨てて新しい payload を積む。再送されない音声で古いフレームを待つより、
    /// 新しいフレームを届けることを優先する。
    pub(crate) async fn send_datagram_nowait(
        &self,
        data: Bytes,
    ) -> std::result::Result<(), QuicError> {
        self.inner
            .send_datagram(data)
            .await
            .map_err(tobi::map_error)
    }

    /// datagram を 1 つ受信する
    pub(crate) async fn receive_datagram(&self) -> std::result::Result<Bytes, QuicError> {
        self.inner.receive_datagram().await.map_err(tobi::map_error)
    }

    /// peer 起点のセッション終了コード (取得できた場合のみ)
    ///
    /// tobi-quic の接続ハンドルからは peer の application error code を同期的に取得できない。
    /// tobi-quic ではストリーム受信 / 受理 API のエラー (`QuicError::PeerClosed`) が
    /// コードを運ぶため、ここでは保持しない。
    pub(crate) fn peer_session_close(&self) -> Option<u64> {
        None
    }

    /// 接続が終了するまで待ち、終了理由を返す
    pub async fn closed(&self) -> Option<CloseReason> {
        self.inner.closed().await.map(|reason| match reason {
            tobi_quic::ConnectionError::Application { code, .. } => {
                CloseReason::Application { code }
            }
            tobi_quic::ConnectionError::Closed => CloseReason::Normal,
            other => CloseReason::Other(other.to_string()),
        })
    }

    /// 接続の現在の性能指標を返す
    ///
    /// BBR 系の輻輳制御が推定した帯域、利用可能なパスの RTT / cwnd / pacing、
    /// 接続全体の損失と DATAGRAM 破棄をスナップショットで返す。アプリの
    /// ビットレート制御や音声の品質監視に使う。
    pub(crate) async fn transport_metrics(&self) -> TransportMetrics {
        let stats = self.inner.stats().await;
        let mut bandwidth_estimate_bytes_per_sec = None;
        let mut paths = Vec::new();
        for path in self
            .inner
            .paths()
            .await
            .into_iter()
            .filter(|path| path.is_usable)
        {
            if let Some(estimate) = path.bandwidth_estimate {
                let total = bandwidth_estimate_bytes_per_sec
                    .unwrap_or(0u64)
                    .saturating_add(estimate);
                bandwidth_estimate_bytes_per_sec = Some(total);
            }
            paths.push(PathMetrics {
                bandwidth_estimate_bytes_per_sec: path.bandwidth_estimate,
                pacing_rate_bytes_per_sec: path.pacing_rate,
                congestion_window: path.congestion_window,
                bytes_in_flight: path.bytes_in_flight,
                smoothed_rtt_us: path.smoothed_rtt.as_micros() as u64,
                min_rtt_us: path.min_rtt.as_micros() as u64,
                latest_rtt_us: path.latest_rtt.as_micros() as u64,
                lost_packets: path.stats.lost_packets,
                retransmitted_packets: path.stats.retransmitted_packets,
            });
        }
        TransportMetrics {
            bandwidth_estimate_bytes_per_sec,
            paths,
            sent_packets: stats.sent_packets,
            sent_bytes: stats.sent_bytes,
            received_packets: stats.received_packets,
            received_bytes: stats.received_bytes,
            lost_packets: stats.lost_packets,
            retransmitted_packets: stats.retransmitted_packets,
            datagram_send_dropped: stats.datagram_send_dropped,
            datagram_send_queue_len: stats.datagram_send_queue_len,
            datagram_recv_dropped: stats.datagram_recv_dropped,
        }
    }
}

/// 接続をアプリケーションエラーで閉じる
pub(crate) async fn close_application(connection: &Connection, code: u64) -> Result<()> {
    tobi::close_application(&connection.inner, code).await?;
    Ok(())
}

/// 送信ストリーム
#[derive(Debug)]
pub struct SendStream {
    /// tobi-quic の送信ストリーム
    ///
    /// `tobi_quic::SendStream` は `Send + Sync` であり、`&SendStream` を async ブロック
    /// 越しに保持しても `tokio::spawn` できる。
    inner: tobi_quic::SendStream,
}

impl SendStream {
    /// データをすべて送信する
    pub(crate) async fn send_all(&mut self, data: &[u8]) -> std::result::Result<(), QuicError> {
        self.inner.send_all(data).await.map_err(tobi::map_error)
    }

    /// 所有する `Bytes` をすべて送信する
    ///
    /// tobi-quic の `send_all_bytes` を使い、送信側でデータをコピーしない。
    pub(crate) async fn send_all_bytes(
        &mut self,
        data: Bytes,
    ) -> std::result::Result<(), QuicError> {
        self.inner
            .send_all_bytes(data)
            .await
            .map_err(tobi::map_error)
    }

    /// 所有する `Bytes` のチャンク列をすべて送信する
    ///
    /// tobi-quic の `send_all_bytes_vectored` を使い、チャンクを連結せずに
    /// 送信バッファへ渡す。
    pub(crate) async fn send_all_bytes_vectored(
        &mut self,
        chunks: &[Bytes],
    ) -> std::result::Result<(), QuicError> {
        self.inner
            .send_all_bytes_vectored(chunks)
            .await
            .map_err(tobi::map_error)
    }

    /// 送信方向を終了する (FIN)
    pub(crate) async fn finish(&mut self) -> std::result::Result<(), QuicError> {
        self.inner.finish().await.map_err(tobi::map_error)
    }

    /// 送信方向を reset する (RESET_STREAM)
    pub(crate) async fn reset(&mut self, error_code: u64) -> std::result::Result<(), QuicError> {
        self.inner
            .reset_stream(error_code)
            .await
            .map_err(tobi::map_error)
    }

    /// ストリーム ID を返す
    pub(crate) fn id(&self) -> u64 {
        self.inner.id()
    }
}

/// ストリームを受理する側のハンドル
///
/// tobi-quic の `StreamAcceptor` は単方向と双方向の両方を受け付けられ、受理は `&self` を
/// 取る。単方向と双方向を別のタスクから同時に待つため `Arc` で共有する。
#[derive(Debug)]
pub struct StreamAcceptor {
    /// tobi-quic のストリーム受理
    inner: Arc<tobi_quic::StreamAcceptor>,
    /// 接続の所有者がすべて drop されたときに接続を閉じるガード
    _close_guard: Arc<CloseGuard>,
}

impl StreamAcceptor {
    /// ピア起動の単方向ストリームを 1 つ受理する
    pub(crate) async fn accept_receive_stream(&self) -> std::result::Result<RecvStream, QuicError> {
        let stream = self
            .inner
            .accept_receive_stream()
            .await
            .map_err(tobi::map_error)?;
        Ok(RecvStream::new(stream))
    }

    /// ピア起動の双方向ストリームを 1 つ受理する
    pub(crate) async fn accept_bidirectional_stream(
        &self,
    ) -> std::result::Result<(SendStream, RecvStream), QuicError> {
        let stream = self
            .inner
            .accept_bidirectional_stream()
            .await
            .map_err(tobi::map_error)?;
        let (send, recv) = stream.split();
        Ok((SendStream { inner: send }, RecvStream::new(recv)))
    }
}

/// あらかじめ構築した TLS 設定で QUIC クライアント接続を確立する
///
/// TLS の暗号プロバイダと証明書検証器を 1 つに束ねた
/// [`tobi_quic::tobi_rustls::crypto::TlsClientConfig`] を呼び出し側から受け取る経路である。
/// tobi-quic 固有の設定は `configure_builder` で追加する。
pub(crate) async fn connect_with_tls<F>(
    socket_addr: SocketAddr,
    server_name: &str,
    tls: Arc<tobi_quic::tobi_rustls::crypto::TlsClientConfig>,
    configure_builder: F,
) -> Result<(Connected, StopSendingReceiver)>
where
    F: FnOnce(tobi_quic::ClientBuilder) -> tobi_quic::ClientBuilder,
{
    // qlog は QLOGDIR が設定されているときだけ有効にする (診断用)
    let qlog_factory = crate::quic::qlog::DirFactory::from_env();

    // ローカルバインドアドレスは接続先のアドレスファミリに合わせて OS に任せる
    let local_bind = crate::local_bind_addr(socket_addr);

    // ビルダーに保持した設定は `start()` で固定順に適用されるため、呼ぶ順序に
    // 依存しない
    let builder = Client::builder()
        .with_tls(ClientTlsConfig::new(tls))
        .with_io(IoConfig::new(local_bind))
        .with_transport(tobi::build_transport_config())
        .with_datagram(tobi::datagram_config())
        // Wi-Fi のようなロスがある経路でも、映像の送信待ちで音声が詰まりにくいよう
        // 帯域推定に強い BBRv3 を使う。
        .with_congestion_control(tobi_quic::CongestionControlAlgorithm::BbrV3 {
            probe_rtt: Default::default(),
        })
        // tobi-quic の既定はコマンド駆動であり、アプリが API を呼んでいない間は受信と
        // タイマーを処理しない。そのままでは MOQT 層が受信待ちに入っている間に ACK や
        // 再送が止まるため、接続の生成時からバックグラウンド駆動を有効にする。
        .with_background_driver(true);
    let client = match qlog_factory {
        Some(factory) => builder.with_qlog_writer_factory(factory),
        None => builder,
    };
    let client = configure_builder(client);
    let client = client
        .start()
        .map_err(|e| TransportError::Quic(format!("client start failed: {e}")))?;

    let connection = client
        .connect(Connect::new(socket_addr, server_name))
        .await
        .map_err(|e| TransportError::Quic(format!("connection failed: {e}")))?;

    // tobi-quic は「ALPN 未確定 (None)」と「ドライバータスク停止などで取得できない
    // (Err)」を区別して返す。取得できない場合は接続が使えない状態なので、
    // 交渉失敗として扱わず取得失敗として返す
    let selected = connection
        .application_protocol()
        .await
        .map_err(|e| TransportError::Quic(format!("failed to read the negotiated ALPN: {e}")))?;
    super::verify_alpn(selected.as_deref())?;
    let close_guard = Arc::new(CloseGuard::new(connection.clone()));

    tobi::spawn_packet_diagnostics(&connection);
    let stop_sending_rx = tobi::spawn_connection_observer(&connection);

    tracing::info!("Connected to {socket_addr}");
    Ok((
        Connected {
            inner: connection,
            close_guard,
        },
        stop_sending_rx,
    ))
}
