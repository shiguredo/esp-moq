//! アプリケーションが観測する MOQT クライアントのイベントと結果型

use shiguredo_moqt::{
    message::ControlMessage, message::common::Location, message_parameter::MessageParameters,
    session::types::SessionEvent, track_properties::TrackProperties,
};

/// オブジェクト送信前のフィルタ評価の結果
///
/// draft-ietf-moq-transport-23 §3.3.3 (Combining Filters): "The publisher MUST forward only
/// objects that pass all filters."。フィルタ不通過のオブジェクトはワイヤに出さずスキップする。
/// 加えて、再送時の delivery timeout 超過 (draft-ietf-moq-transport-23 §5.2 (Delivery Timeouts
/// and Data Reliability) の SHOULD) もスキップに含める。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "Skip の場合はワイヤ送信を省略する必要がある"]
pub enum ObjectFilterOutcome {
    /// フィルタを通過したため、ワイヤへ送信してよい
    Pass,
    /// 送信しない (SendRequestError::LocalFilterMismatch のフィルタ不通過、または
    /// SendRequestError::LocalSubgroupTimeout の delivery timeout 超過)。
    /// 呼び出し側はワイヤ送信をスキップして処理を続ける
    Skip,
}

/// peer (MOQT relay) から届いた要求
#[derive(Debug)]
pub struct IncomingRequest {
    /// 要求の Request ID
    pub request_id: u64,
    /// 要求メッセージ
    pub message: ControlMessage,
}

/// peer (MOQT relay) から届いた REQUEST_UPDATE
///
/// draft-ietf-moq-transport-23 §9.5 (REQUEST_UPDATE):
/// "The receiver of a REQUEST_UPDATE MUST respond with exactly one REQUEST_OK or
///  REQUEST_ERROR message indicating if the update was successful, unless it is
///  coalescing failed updates."
/// 応答は [`MoqtClient::send_request_ok`](super::client::MoqtClient::send_request_ok) / [`MoqtClient::send_request_error`](super::client::MoqtClient::send_request_error) で行う。
/// パラメータの検証 (scope / Range Filter / PAUSED 値域) は session 層が受信時に
/// 済ませており、ここに来た更新は購読状態へ反映済みである。
///
/// draft-ietf-moq-transport-23 §9.19.19 (NEW GROUP REQUEST Parameter): Track が
/// `DYNAMIC_GROUPS=1` を告知していなくても NEW_GROUP_REQUEST はここに届く。動的 Group に
/// 対応しない original publisher は同節の "it ignores the parameter" に従うため、対応しない
/// Track ではアプリが無視する。
#[derive(Debug)]
pub struct IncomingRequestUpdate {
    /// 対象 request の Request ID
    pub request_id: u64,
    /// 受信したパラメータ (購読の累積パラメータ)
    pub parameters: MessageParameters,
}

/// [`MoqtClient::next_event`](super::client::MoqtClient::next_event) が返すイベント
#[derive(Debug)]
pub enum ClientEvent {
    /// session の注目イベント (GOAWAY / close / PUBLISH_DONE など)
    Session(SessionEvent),
    /// peer から届いた要求 (relay が転送した SUBSCRIBE / FETCH など)
    Request(IncomingRequest),
    /// peer から届いた REQUEST_UPDATE (確立済み購読の変更要求)
    RequestUpdate(IncomingRequestUpdate),
}

/// SUBSCRIBE_OK の結果
pub struct SubscribeResult {
    /// SUBSCRIBE の Request ID
    pub request_id: u64,
    /// SUBSCRIBE_OK が割り当てた Track Alias
    pub track_alias: u64,
    /// SUBSCRIBE_OK が広告した LARGEST_OBJECT (未広告なら `None`)
    ///
    /// draft-ietf-moq-transport-23 §9.19.17 (LARGEST OBJECT Parameter) /
    /// §3.1.4 (Largest Object)。購読の確立時点で track に publish 済みの最新 Location であり、
    /// 購読より前に配られた Object は FILL_PARAMETERS 付き購読の fill fetch stream
    /// (§3.4) で受け取る。LARGEST_OBJECT は fill range の上限を publisher が決めるために使う。
    pub largest_object: Option<Location>,
    /// SUBSCRIBE_OK が運んだ Track Properties
    ///
    /// draft-ietf-moq-transport-23 §8.4 / draft-ietf-moq-msf-02 §12.1。INCLUDE_PROPERTIES=0
    /// 指定時も MSF_COMPRESSION は保持される。application はここから
    /// `TrackProperties::msf_compression` を読める。
    pub track_properties: TrackProperties,
}
