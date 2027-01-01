//! 制御ストリームと bidi request stream の読み書き、STOP_SENDING の通知

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};

use tokio::sync::{Notify, mpsc, oneshot};

use shiguredo_moqt::decoder::MessageDecoder;
use shiguredo_moqt::{message::ControlMessage, session::types::RequestStreamEnd};

use crate::error::{Result, TransportError};
use crate::transport::{RecvChunk, RecvStream, SendStream};

/// bidi ストリームからメインループへの通知
///
/// 自側が開始した request stream 上のメッセージ (`Response`) と、peer (MOQT relay) が
/// 開始した request stream の先頭メッセージ (`PeerRequest`) を同じチャネルで運ぶ。
/// 同一チャネルに載せることで、ある request stream の先頭メッセージと後続メッセージの
/// 処理順が入れ替わらないことを保証する (先頭メッセージの登録より前に後続メッセージを
/// 処理すると未知の Request ID として扱われる)。
pub(crate) enum BidiMessage {
    /// 自側が開始した request stream 上のメッセージ (応答または追加メッセージ)
    Response(u64, Result<StreamRead<ControlMessage>>),
    /// peer が開始した request stream の先頭メッセージの読み出しに失敗した
    ///
    /// decode 失敗 (draft-ietf-moq-transport-23 §8.3 (Key-Value-Pair Structure) /
    /// §8.9 (Authorization Token Compression) が MUST とするセッション終了の対象) と
    /// transport エラーの両方を運ぶ。warn ログだけで破棄すると終了コード付きの
    /// セッション終了を果たせないため、エラーを保ったまま main ループへ伝える。
    /// 終了コードを決めるのは呼び出し側 (pipeline) である。
    PeerRequestError(TransportError),
    /// peer が開始した request stream の先頭メッセージ
    ///
    /// メインループが `Session::recv_request` で受理した後、`send` を応答用の
    /// 送信半として、`stop_tx` を受信方向の STOP_SENDING 依頼用として登録する。
    PeerRequest {
        /// 開始メッセージに含まれる Request ID
        request_id: u64,
        /// 開始メッセージ (SUBSCRIBE / PUBLISH / FETCH / TRACK_STATUS)
        message: ControlMessage,
        /// 応答を書き戻すための送信半
        send: SendStream,
        /// 受信方向の STOP_SENDING を依頼するチャネル
        stop_tx: mpsc::Sender<StopSendingCommand>,
    },
    /// peer が開始した request stream の先頭メッセージのうち、アプリへ渡さないもの
    ///
    /// decode できる先頭メッセージのうち、本実装が扱う 4 種類以外を運ぶ。§6.3 (Session
    /// initialization) の 7 種類のうち未対応の 3 種類 (PUBLISH_NAMESPACE /
    /// SUBSCRIBE_NAMESPACE / SUBSCRIBE_TRACKS) は `REQUEST_ERROR` (NOT_SUPPORTED、control GOAWAY
    /// を送信済みなら GOING_AWAY、`.` 単独または `.session` の Track Namespace Prefix なら
    /// DOES_NOT_EXIST) で拒否してセッションを維持する。SUBSCRIBE_TRACKS の Range Filter が
    /// §3.3.2 に違反する場合は INVALID_FILTER で拒否し、PUBLISH_NAMESPACE /
    /// SUBSCRIBE_NAMESPACE が Range Filter を載せている場合は §9.19.1 (Parameter Scope) 違反で
    /// セッションを閉じる。7 種類以外は
    /// `UNEXPECTED_MESSAGE` でセッションを閉じる。どちらの判定も `Session::recv_request` が
    /// 持つため、main ループはこの variant をそのまま `Session::recv_request` へ渡す。アプリへ
    /// 要求として渡さないのは、未対応 request にアプリが応答すると
    /// `Session::send_request_error` が未登録の Request ID を拒否して example が致命終了する
    /// ためである。decode できない先頭メッセージは [`BidiMessage::PeerRequestError`] が運ぶ。
    PeerRequestRejected {
        /// 先頭メッセージ
        message: ControlMessage,
        /// 応答 (REQUEST_ERROR) を書き戻すための送信半
        send: SendStream,
    },
    /// 拒否した request stream の終端
    ///
    /// Session は拒否した request の記録を終端通知で回収する
    /// (`Session::recv_request_stream_closed`)。I/O 層が終端を通知しないと記録がセッション
    /// 生存中に残り続けるため、受信半の終端を main ループへ運ぶ。
    RejectedRequestStreamClosed {
        /// 先頭メッセージの Request ID (Request ID を持たないメッセージでは `None`)
        request_id: Option<u64>,
        /// 受信半の終端
        end: RequestStreamEnd,
    },
}

/// bidi 受信タスクへの STOP_SENDING 指示
pub(crate) struct StopSendingCommand {
    /// stream reset のエラーコード (draft-ietf-moq-transport-23 §12.5 (Stream Reset Error Codes))
    pub(super) error_code: u64,
    /// 受信半への STOP_SENDING 送出結果の完了通知
    pub(super) ack: oneshot::Sender<Result<()>>,
}

/// 受信 data stream 1 本への STOP_SENDING 指示
///
/// draft-ietf-moq-transport-23 §12.2 (Session Termination Codes) の DATA_STREAM_TIMEOUT (0x12) は、
/// open な subgroup stream で新しい object header を待って timeout した場合の措置として
/// STOP_SENDING または購読終了を挙げる。Session はセッションを閉じずに本指示を発行し、
/// 当該 stream を読んでいるタスクが [`DataPlaneHandle::wait_data_stream_stop_sending`] で
/// 観測して `transport::RecvStream::stop_sending` を呼ぶ。
///
/// `notify` は待機中のタスクを起こすためだけに使い、指示そのものは `code` に保持する。
/// 待機を始める前に指示が届いていても取りこぼさないようにするためである。
/// `Mutex` を使うのは、ロックの保持区間が `code` の読み書きだけで await をまたがず、
/// 指示の到着が受信タスクの起動より先でも値を取りこぼさないためである
/// (チャネルで単一所有者へ依頼する構成では、購読側のタスクが利用側の所有であり
/// 本クレート側で受信タスクを spawn しないため、依頼先を定められない)。
#[derive(Debug, Default)]
struct StopSendingSignal {
    /// 指示された error code (`None` は未指示)
    code: StdMutex<Option<u64>>,
    /// 待機中のタスクを起こすための通知
    notify: Notify,
}

impl StopSendingSignal {
    /// STOP_SENDING の指示があるまで待ち、載せる error code を返す
    async fn wait(&self) -> u64 {
        loop {
            // 待機登録を状態確認より先に行い、確認と通知の競合で取りこぼさないようにする
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(error_code) = *self.code.lock().expect("stop sending mutex poisoned") {
                return error_code;
            }
            notified.await;
        }
    }

    /// STOP_SENDING を指示する
    fn request(&self, error_code: u64) {
        *self.code.lock().expect("stop sending mutex poisoned") = Some(error_code);
        self.notify.notify_waiters();
    }
}

/// 受信 data stream の STOP_SENDING 指示のレジストリ
///
/// Session が `SessionEvent::StopSendingDataStream` を発行したときに対象 stream へ指示を記録し、
/// 当該 stream を読んでいるタスクが [`DataPlaneHandle::wait_data_stream_stop_sending`] で受け取る。
/// 登録は `Mutex` で保護する。ロックの保持区間は map の操作だけで await をまたがない。
#[derive(Debug, Default)]
pub(crate) struct StopSendingSignals {
    signals: StdMutex<HashMap<u64, Arc<StopSendingSignal>>>,
}

impl StopSendingSignals {
    /// 対象 stream の STOP_SENDING 指示を待つ
    pub(super) async fn wait(&self, stream_id: u64) -> u64 {
        let signal = self.entry(stream_id);
        signal.wait().await
    }

    /// 対象 stream に STOP_SENDING を指示する
    pub(super) fn request(&self, stream_id: u64, error_code: u64) {
        self.entry(stream_id).request(error_code);
    }

    /// 終了した stream の登録を破棄する
    pub(super) fn clear(&self, stream_id: u64) {
        self.signals
            .lock()
            .expect("stop sending mutex poisoned")
            .remove(&stream_id);
    }

    /// 対象 stream の指示スロットを取得する (未登録なら作る)
    fn entry(&self, stream_id: u64) -> Arc<StopSendingSignal> {
        self.signals
            .lock()
            .expect("stop sending mutex poisoned")
            .entry(stream_id)
            .or_insert_with(|| Arc::new(StopSendingSignal::default()))
            .clone()
    }
}

/// 制御ストリーム受信タスクからメインループへの通知
pub type ControlIncoming = Result<StreamRead<ControlMessage>>;

/// 制御ストリームから読み出した値または終端
#[derive(Debug)]
pub enum StreamRead<T> {
    /// ストリームから 1 要素を読み出した
    Value(T),
    /// peer がストリームを終端した
    Closed(RequestStreamEnd),
}

/// バッファ付き制御ストリームリーダー
pub struct ControlStream {
    stream: RecvStream,
    decoder: MessageDecoder,
}

impl ControlStream {
    /// 受信ストリームと自側の受信上限からリーダーを作る
    ///
    /// `max_control_message_size` は `Session::local_max_control_message_size` の値
    /// (自側が SETUP で広告した `MAX_CONTROL_MESSAGE_SIZE`) を渡す。宣言された Length が
    /// この値を超えるメッセージは本文を待たずに FIELD_LENGTH_EXCEEDED として失敗する
    /// (draft-ietf-moq-transport-23 §9 (Control Messages))。transport のフロー制御窓は
    /// ヘッダ込みでこの値以上の 1 メッセージを受け取れる必要がある (§15.5
    /// (Resource Exhaustion))。
    pub fn new(stream: RecvStream, max_control_message_size: u64) -> Self {
        Self {
            stream,
            decoder: MessageDecoder::new(max_control_message_size),
        }
    }

    /// 先頭 varint を含む読み取り済みバイト列を最初に持つ制御ストリームリーダーを作る
    ///
    /// I/O 層が stream type の判定のために読んだバイト列を戻し、`read_stream_type` と
    /// `recv_message` がワイヤと同じ順序でデコードできるようにする。
    pub(crate) fn with_initial_bytes(
        stream: RecvStream,
        max_control_message_size: u64,
        initial_bytes: &[u8],
    ) -> Self {
        let mut control = Self::new(stream, max_control_message_size);
        control.decoder.push(initial_bytes);
        control
    }

    /// 制御ストリーム先頭の varint を peek して返す
    ///
    /// 制御ストリームの先頭 varint は SETUP メッセージの Type (0x2F00) が stream type を
    /// 兼ねる (draft-ietf-moq-transport-23 §6.4.1 (Unidirectional Streams) / §9.1 (SETUP))。
    /// バッファを消費しないため、続く [`Self::recv_message`] が同じ varint を SETUP の Type と
    /// して改めてデコードできる。ワイヤ上の 0x2F00 は 1 回、デコードは stream type の検証と
    /// message type の読み取りで 2 回になる。
    pub async fn read_stream_type(&mut self) -> Result<StreamRead<u64>> {
        loop {
            if let Some(val) = self.decoder.try_peek_varint()? {
                return Ok(StreamRead::Value(val));
            }
            match self.stream.receive_chunk().await? {
                RecvChunk::Data(data) => self.decoder.push(&data),
                RecvChunk::End(end) => return Ok(StreamRead::Closed(end)),
            }
        }
    }

    /// 制御メッセージを 1 つ読む。終端なら `Closed` を返す
    pub async fn recv_message(&mut self) -> Result<StreamRead<ControlMessage>> {
        loop {
            if let Some(msg) = self.decoder.try_decode_message()? {
                return Ok(StreamRead::Value(msg));
            }
            match self.stream.receive_chunk().await? {
                RecvChunk::Data(data) => self.decoder.push(&data),
                RecvChunk::End(end) => return Ok(StreamRead::Closed(end)),
            }
        }
    }

    /// 受信方向へ STOP_SENDING を送出する
    ///
    /// draft-ietf-moq-transport-23 §6.4.2.3 (Request Cancellation and Rejection): 受信方向の
    /// cancel は STOP_SENDING で行う。error code は §12.5 (Stream Reset Error Codes) から選ぶ。
    /// この節番号・規則は draft 由来であり将来の draft 改版で変わる可能性がある。
    pub async fn stop_sending(&mut self, error_code: u64) -> Result<()> {
        self.stream.stop_sending(error_code).await
    }
}
