//! QUIC 接続からの MOQT セッション確立と SETUP 交換

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Instant;

use tokio::sync::mpsc;

use shiguredo_moqt::decoder::MessageDecoder;
use shiguredo_moqt::error::{SESSION_INVALID_STREAM_HEADER, STREAM_CANCELLED};
use shiguredo_moqt::parameter::DEFAULT_MAX_CONTROL_MESSAGE_SIZE;
use shiguredo_moqt::stream::encode_control_stream_setup;
use shiguredo_moqt::stream::{DataStreamType, SETUP_STREAM_TYPE, classify_data_stream_type};
use shiguredo_moqt::{
    error::SESSION_PROTOCOL_VIOLATION, message::ControlMessage,
    message_parameter::AuthorizationToken, session::core::Session, session::types::SessionError,
    session::types::SessionEvent, session::types::SessionState,
    session::types::Transport as MoqtTransport,
};

use crate::error::{Result, TransportError, session_error_code};
use crate::quic::StopSendingReceiver;
use crate::transport::{
    BidiStreamAcceptor, RecvChunk, RecvStream, SendStream, StreamAcceptor, StreamHandle,
};

use super::client::MoqtClient;
use super::control::{BidiMessage, ControlStream, StopSendingSignals, StreamRead};
use super::data_plane::DataPlaneHandle;
use super::driver::{DriverSlot, SessionDriver, lock_session};
use super::fetch_headers::PendingFillHeaders;
use super::tasks::{spawn_control_recv_task, spawn_peer_bidi_accept_task};

// `finish_handshake` の引数を 7 個以下に保つため、接続確立済みの I/O 資源をまとめて渡す
// (`clippy::too_many_arguments`)。
/// `finish_handshake` へ渡す接続確立済みの I/O 資源
struct HandshakeIo {
    /// control stream 送信側 (SETUP 送信済み)
    control_send: SendStream,
    /// ストリームを開くためのハンドル
    handle: StreamHandle,
    /// peer の STOP_SENDING の観測。`None` は同一セッションから receiver を 2 回取り出した
    /// 場合 (実装バグ) を表す
    stop_sending_rx: Option<StopSendingReceiver>,
    /// control stream 受信側
    control_recv: ControlStream,
    /// peer 起動の bidi request stream の受理
    bidi_acceptor: BidiStreamAcceptor,
}

impl MoqtClient {
    /// QUIC 直接接続で MOQT client を確立する
    /// (draft-ietf-moq-transport-23 §6.2 (Session establishment) / §6.3 (Session initialization))
    ///
    /// `cat_tokens` は URL の MSF fragment から取り出した C4M 認可トークンで、
    /// SETUP の AUTHORIZATION_TOKEN として送り、同じトークンを PUBLISH / SUBSCRIBE /
    /// FETCH / REQUEST_UPDATE の AUTHORIZATION_TOKEN としても付与する。
    ///
    /// `stop_sending_rx` は `crate::quic::connect` が返す peer の STOP_SENDING の観測で、
    /// 該当する送信ストリームの終端として扱う。QUIC の code space のコードがそのまま流れる。
    ///
    /// 戻り値の [`StreamAcceptor`] は data stream を受信する側 (subscriber) が使う。
    /// peer 起動の request stream は MoqtClient 内部の受理タスクが受け取るため、
    /// publisher も本 API を使える。
    pub async fn establish_quic(
        connection: crate::quic::Connected,
        stop_sending_rx: StopSendingReceiver,
        path: &str,
        authority: &str,
        impl_name: &str,
        cat_tokens: &[Vec<u8>],
    ) -> Result<(Self, StreamAcceptor)> {
        let (handle, acceptor) = connection.split();
        // 単方向と双方向の受理を別のタスクから同時に待つため `Arc` で共有する
        let acceptor = std::sync::Arc::new(acceptor);
        let bidi_acceptor = BidiStreamAcceptor::Quic(std::sync::Arc::clone(&acceptor));
        let handle = StreamHandle::Quic(handle);

        // 自側 uni stream (control 送信側) を開く
        let mut control_send = handle.open_send_stream().await?;

        // Session を生成 (初期の SendControl(Setup) イベントが積まれる)
        let options = shiguredo_moqt::parameter::build_client_setup_options(
            Some(path),
            Some(authority),
            impl_name,
            cat_tokens,
            // MAX_FILTER_RANGES はまだ宣言しない。複数の Range Filter を
            // 同時に使う要求は送らないため、上限を通知する必要がない。
            None,
        );
        let mut session = Session::new_client(MoqtTransport::Quic, options)?;

        // SETUP を取り出して送信する
        let setup_msg = pop_send_control(&mut session)?;
        send_control_stream_setup(
            &mut control_send,
            &setup_msg,
            session.peer_control_message_size_limit().bytes(),
        )
        .await?;
        tracing::info!("Sent SETUP message");

        // 制御ストリームを受理するまで peer uni stream を分類し、既知のデータストリームは
        // SETUP 完了まで保持する
        let max_control_message_size = session.local_max_control_message_size();
        let mut prefetched = VecDeque::new();
        let control_recv = loop {
            let recv_stream = acceptor.accept_receive_stream().await.map_err(|e| {
                TransportError::Quic(format!("failed to accept unidirectional stream: {e}"))
            })?;
            let stream = RecvStream::new_quic(recv_stream);
            match accept_early_uni_stream(&mut session, &handle, max_control_message_size, stream)
                .await?
            {
                EarlyUniStream::Control(control) => break control,
                EarlyUniStream::Data(stream) => prefetched.push_back(stream),
                EarlyUniStream::Continue => {}
            }
        };

        let client = Self::finish_handshake(
            session,
            HandshakeIo {
                control_send,
                handle,
                stop_sending_rx: Some(stop_sending_rx),
                control_recv,
                bidi_acceptor,
            },
            cat_tokens,
        )
        .await?;
        Ok((
            client,
            StreamAcceptor::Quic(acceptor).with_prefetched(prefetched),
        ))
    }

    async fn finish_handshake(
        mut session: Session,
        io: HandshakeIo,
        cat_tokens: &[Vec<u8>],
    ) -> Result<Self> {
        let HandshakeIo {
            control_send,
            handle,
            stop_sending_rx,
            mut control_recv,
            bidi_acceptor,
        } = io;
        // peer SETUP 受信
        let peer_setup = match control_recv.recv_message().await {
            Ok(StreamRead::Value(message)) => message,
            Ok(StreamRead::Closed(end)) => {
                let _ = session.recv_control_stream_closed(end);
                close_handshake_session(
                    &mut session,
                    &handle,
                    SESSION_PROTOCOL_VIOLATION,
                    "control stream closed before SETUP",
                )
                .await;
                return Err(TransportError::Internal(
                    "control stream closed before SETUP".into(),
                ));
            }
            Err(e) => {
                close_handshake_session_on_message_error(&mut session, &handle, &e).await;
                return Err(e);
            }
        };
        if let Err(e) = session.recv_control(peer_setup) {
            close_handshake_session(
                &mut session,
                &handle,
                SESSION_PROTOCOL_VIOLATION,
                "peer SETUP was rejected",
            )
            .await;
            return Err(e.into());
        }
        if session.state() != SessionState::Established {
            close_handshake_session(
                &mut session,
                &handle,
                SESSION_PROTOCOL_VIOLATION,
                "session not established after SETUP exchange",
            )
            .await;
            return Err(TransportError::Internal(
                "session not established after SETUP exchange".into(),
            ));
        }
        // Established イベントは drain しておく
        while let Some(ev) = session.poll_event() {
            if matches!(ev, SessionEvent::Established) {
                tracing::info!("Session established");
                break;
            }
        }

        let session = Arc::new(StdMutex::new(session));

        // 自側の受信上限は SETUP 交換で確定する。request stream 用の decoder も同じ上限を使う
        let max_control_message_size = lock_session(&session).local_max_control_message_size();

        // 制御 stream の受信を task 化
        let (control_rx, _) = spawn_control_recv_task(control_recv);
        let (bidi_tx, bidi_rx) = mpsc::channel::<BidiMessage>(64);

        // peer (relay) 起動の request stream の受理を task 化
        let _peer_bidi_task =
            spawn_peer_bidi_accept_task(bidi_acceptor, bidi_tx.clone(), max_control_message_size);

        let data_plane = DataPlaneHandle::new(
            Arc::clone(&session),
            Arc::new(StopSendingSignals::default()),
            Arc::new(StdMutex::new(PendingFillHeaders::new())),
        );
        let driver = Box::new(SessionDriver {
            session: Arc::clone(&session),
            max_control_message_size,
            control_send,
            handle: handle.clone(),
            bidi_sends: HashMap::new(),
            bidi_stop_txs: HashMap::new(),
            closed_request_streams: HashSet::new(),
            stop_sending_rx,
            data_plane: data_plane.clone(),
            outgoing_fetch_streams: HashMap::new(),
            incoming_requests: VecDeque::new(),
            incoming_updates: VecDeque::new(),
            notable_events: VecDeque::new(),
            control_rx,
            bidi_tx,
            bidi_rx,
        });
        Ok(Self {
            auth_tokens: cat_tokens
                .iter()
                .map(|token_value| AuthorizationToken::cat_use_value(token_value.as_slice()))
                .collect(),
            tick_epoch: Instant::now(),
            session,
            handle,
            data_plane,
            driver: Some(DriverSlot::Idle(driver)),
        })
    }
}

fn pop_send_control(session: &mut Session) -> Result<ControlMessage> {
    match session.poll_event() {
        Some(SessionEvent::SendControl(msg)) => Ok(msg),
        other => Err(TransportError::Internal(format!(
            "expected SendControl as initial event, got {other:?}"
        ))),
    }
}

/// 自側の SETUP を制御ストリームへ送る
///
/// `max_control_message_size` は peer の `MAX_CONTROL_MESSAGE_SIZE`
/// (draft-ietf-moq-transport-23 §9.1.8 (MAX_CONTROL_MESSAGE_SIZE))。peer の SETUP を
/// 受信する前は既定値 65535 が適用されるため、呼び出し側は
/// `Session::peer_control_message_size_limit().bytes()` を渡す。
async fn send_control_stream_setup(
    control_send: &mut SendStream,
    setup: &ControlMessage,
    max_control_message_size: u64,
) -> Result<()> {
    control_send
        .send_owned(encode_control_stream_setup(
            setup,
            max_control_message_size,
        )?)
        .await?;
    Ok(())
}

/// SETUP 交換中に失敗した session を終了コード付きで閉じる
///
/// draft-ietf-moq-transport-23 §8.3 (Key-Value-Pair Structure) は書式違反の受信を
/// MALFORMED_KEY_VALUE で、§8.9 (Authorization Token Compression) は Token 構造を
/// decode できない場合を MALFORMED_AUTH_TOKEN で、それぞれセッションを閉じることを
/// MUST で要求する (§8.9 の整形式だが不正な Token はメッセージ単位の reject を要求するが、
/// SETUP は Request ID を持たず reject できないため、同じくセッションを閉じる)。
/// 確立前の失敗では `MoqtClient` がまだ存在しないため、この関数が Session と送信ハンドルを
/// 直接使って終了コードを送る (`drain_events` の `CloseSession` 処理と同じ経路)。
///
/// session が `CloseSession` を積んでいれば (session 層の検証失敗) そのコードと理由を使い、
/// 積んでいなければ (decode 失敗) 呼び出し側が渡したコードと理由を使う。終了コードを wire に
/// 載せるのは [`StreamHandle::close`] であり、QUIC では CONNECTION_CLOSE になる
/// (draft-ietf-moq-transport-23 §6.6 (Termination))。制御ストリームへメッセージを書くのでは
/// ない。
async fn close_handshake_session(
    session: &mut Session,
    handle: &StreamHandle,
    fallback_code: u64,
    fallback_reason: &'static str,
) {
    let mut close_session = take_close_session(session);
    if close_session.is_none() {
        // session が `CloseSession` を積んでいない場合は渡されたコードで閉じる。
        // `Session::close` はローカル専用コードを `INTERNAL_ERROR` に置換するため、
        // 正規化後のコードと理由を改めて取り出す。既に Closing / Closed の場合は `close` が
        // no-op になり正規化できないが、呼び出し側が渡すコードはレジストリのコードに限る
        session.close(fallback_code, fallback_reason);
        close_session = take_close_session(session);
    }
    let (code, reason) = match close_session {
        Some(error) => (error.code, error.reason),
        None => (fallback_code, std::borrow::Cow::Borrowed(fallback_reason)),
    };
    tracing::warn!("Closing session during SETUP exchange: {code:#x} {reason}");
    if let Err(e) = handle.close(code, reason.as_ref()).await {
        tracing::warn!("Failed to close session during SETUP exchange: {e}");
    }
}

/// session が積んだ `CloseSession` を取り出す
///
/// `CloseSession` はキューの先頭とは限らないため、見つかるまで取り出す。`Session::fail` は
/// Closing / Closed で早期 return するため、キューに積まれる `CloseSession` は高々 1 件である。
/// 見つかるまでに取り出した他のイベントは捨てる (SETUP 交換中の失敗経路からのみ呼ぶため、
/// 捨てても問題になるイベントは積まれていない)。
fn take_close_session(session: &mut Session) -> Option<SessionError> {
    while let Some(event) = session.poll_event() {
        if let SessionEvent::CloseSession(error) = event {
            return Some(error);
        }
    }
    None
}

/// SETUP 完了前に受理した単方向ストリームの分類結果
enum EarlyUniStream {
    /// 制御ストリームとして SETUP の受信へ進む
    Control(ControlStream),
    /// SETUP 完了まで保持するデータストリーム
    Data(RecvStream),
    /// PADDING を cancel したので次のストリームを受理する
    Continue,
}

/// 単方向ストリームの先頭 varint を読み、読み取ったチャンク全体を返す
///
/// 先頭 varint と後続のヘッダや本文が同じチャンクに含まれることがあるため、
/// `bytes` には varint より後ろの未消費バイトも含める。呼び出し側はこのバイト列を
/// 制御ストリームまたはデータストリームの再生用に使う。
async fn read_uni_stream_type(stream: &mut RecvStream) -> Result<StreamRead<(u64, Vec<u8>)>> {
    let mut decoder = MessageDecoder::new(DEFAULT_MAX_CONTROL_MESSAGE_SIZE);
    let mut bytes = Vec::new();
    loop {
        if let Some(stream_type) = decoder.try_decode_varint()? {
            return Ok(StreamRead::Value((stream_type, bytes)));
        }
        match stream.receive_chunk().await? {
            RecvChunk::Data(data) => {
                bytes.extend_from_slice(&data);
                decoder.push(&data);
            }
            RecvChunk::End(end) => return Ok(StreamRead::Closed(end)),
        }
    }
}

/// SETUP 完了前に単方向ストリームを受理し、制御・保持・PADDING cancel・未知型のいずれかへ分類する
///
/// 制御ストリームを受理するまでこの関数を繰り返し呼ぶ。既知のデータストリームは
/// SETUP 完了まで保持し、PADDING は受信データを破棄するために cancel する。未知の型は
/// `INVALID_STREAM_HEADER` でセッションを閉じる。
async fn accept_early_uni_stream(
    session: &mut Session,
    handle: &StreamHandle,
    max_control_message_size: u64,
    mut stream: RecvStream,
) -> Result<EarlyUniStream> {
    let (stream_type, bytes) = match read_uni_stream_type(&mut stream).await {
        Ok(StreamRead::Value(value)) => value,
        Ok(StreamRead::Closed(end)) => {
            let _ = session.recv_control_stream_closed(end);
            close_handshake_session(
                session,
                handle,
                SESSION_PROTOCOL_VIOLATION,
                "unidirectional stream closed before stream type",
            )
            .await;
            return Err(TransportError::Internal(
                "unidirectional stream closed before stream type".into(),
            ));
        }
        Err(e) => {
            close_handshake_session_on_message_error(session, handle, &e).await;
            return Err(e);
        }
    };

    if stream_type == SETUP_STREAM_TYPE {
        let mut control =
            ControlStream::with_initial_bytes(stream, max_control_message_size, &bytes);
        recv_control_stream_type(session, handle, &mut control).await?;
        return Ok(EarlyUniStream::Control(control));
    }

    match classify_data_stream_type(stream_type) {
        Some(DataStreamType::Fetch | DataStreamType::Subgroup) => Ok(EarlyUniStream::Data(
            RecvStream::new_prefetched(bytes.into(), stream),
        )),
        Some(DataStreamType::Padding) => {
            // draft-ietf-moq-transport-23 §11.5.1 (Padding Streams): 受信側は PADDING の
            // データをすべて破棄しなければならず、送受信どちらの端点もいつでも cancel
            // できる。SETUP 完了まで保持すると flow control を消費するため、ここで cancel する。
            stream.stop_sending(STREAM_CANCELLED).await?;
            Ok(EarlyUniStream::Continue)
        }
        None => {
            let result = session.recv_unknown_unidirectional_stream_type(stream_type);
            close_handshake_session(
                session,
                handle,
                SESSION_INVALID_STREAM_HEADER,
                "unknown unidirectional stream type",
            )
            .await;
            match result {
                Err(e) => Err(e.into()),
                Ok(()) => Err(TransportError::Internal(
                    "unknown unidirectional stream type".into(),
                )),
            }
        }
    }
}

/// peer の control stream の先頭 varint を peek して stream type を検証する
///
/// SETUP 交換中の失敗は終了コード付きで閉じる。control stream の先頭 varint は
/// SETUP メッセージの Type `SETUP_STREAM_TYPE` (0x2F00) が stream type を兼ね、
/// 未知の値の受信は `INVALID_STREAM_HEADER` で閉じる (draft-ietf-moq-transport-23 §6.4.1
/// (Unidirectional Streams) / §12.2 (Session Termination Codes))。ストリームが先頭 varint を
/// 読む前に終端した場合も同じである。検証する値は [`ControlStream::read_stream_type`] が
/// peek したものであり、バッファは消費されない。したがって直後の
/// [`ControlStream::recv_message`] が同じ varint を SETUP の Type としてデコードする。
/// 呼び出し側は既知のデータストリームを `accept_early_uni_stream` で別経路に分類した後、
/// 制御ストリームと判定したストリームについて本関数を呼ぶ。
async fn recv_control_stream_type(
    session: &mut Session,
    handle: &StreamHandle,
    control_recv: &mut ControlStream,
) -> Result<()> {
    let stream_type = match control_recv.read_stream_type().await {
        Ok(StreamRead::Value(stream_type)) => stream_type,
        Ok(StreamRead::Closed(end)) => {
            let _ = session.recv_control_stream_closed(end);
            close_handshake_session(
                session,
                handle,
                SESSION_PROTOCOL_VIOLATION,
                "control stream closed before stream type",
            )
            .await;
            return Err(TransportError::Internal(
                "control stream closed before stream type".into(),
            ));
        }
        Err(e) => {
            close_handshake_session_on_message_error(session, handle, &e).await;
            return Err(e);
        }
    };
    if let Err(e) = session.recv_control_stream_type(stream_type) {
        close_handshake_session(
            session,
            handle,
            SESSION_PROTOCOL_VIOLATION,
            "control stream has an unexpected stream type",
        )
        .await;
        return Err(e.into());
    }
    Ok(())
}

/// decode 失敗で SETUP 交換中の session を閉じる
///
/// 終了コードは [`session_error_code`] の写像で決める。decode 失敗以外 (transport 自体の
/// 失敗) は接続が死んでいるため終了コードを送れず、何もしない。
async fn close_handshake_session_on_message_error(
    session: &mut Session,
    handle: &StreamHandle,
    error: &TransportError,
) {
    let TransportError::Moqt(message_error) = error else {
        return;
    };
    close_handshake_session(
        session,
        handle,
        session_error_code(message_error),
        message_error.reason(),
    )
    .await;
}
