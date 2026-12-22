//! 対応 PUBLISH の受理待ちで保留する FETCH_HEADER の管理

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};

use tokio::sync::oneshot;

use shiguredo_moqt::session::pending_fetch_headers::{
    PendingFetchHeader as PendingFetchHeaderEntry, PendingFetchHeaders,
};
use shiguredo_moqt::session::types::{DataStreamId, FetchHeaderAcceptance};

use super::data_plane::DataPlaneHandle;

/// 対応 PUBLISH の受理を待つ FETCH_HEADER の上限件数
///
/// draft-ietf-moq-transport-23 §3.4.1 (Opening and Closing Fill Fetch Streams) により、
/// FILL_PARAMETERS 付き PUBLISH を送る publisher は初回 fill の fill fetch stream を開く。
/// PUBLISH の bidi stream と fill fetch stream の到着順序は保証されないため、PUBLISH の
/// 処理前に届いた初回 fill を保留する。保留は接続ごとの資源であり、PUBLISH を送らずに
/// fill だけを開き続ける peer で無制限に増えないよう件数の上限を設ける。
pub(super) const MAX_PENDING_FILL_HEADERS: usize = 64;

/// 保留した FETCH_HEADER の期限 (ミリ秒)
///
/// 期限を過ぎた保留は stream を破棄して Session の会計を解放する。PUBLISH と初回 fill は
/// 同じ接続の別 stream であり、通常は制御メッセージ数往復の間に到達するため数秒で十分である。
const PENDING_FILL_HEADER_TIMEOUT_MS: u64 = 5_000;

/// 保留中の FETCH_HEADER の解決結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchHeaderResolution {
    /// PUBLISH の受理後に Session が FETCH_HEADER を受理した。entry の処理を続けてよい
    Accepted,
    /// 保留の期限・上限の超過、または PUBLISH の不受理により破棄した
    ///
    /// Session の会計は解放済みである。呼び出し側は stream の読み取りを打ち切る。
    Discarded,
}

/// [`DataPlaneHandle::recv_fetch_header`] の登録結果
#[derive(Debug)]
#[must_use = "Pending の場合は wait_fetch_header_registration で受理を待つ必要がある"]
pub enum FetchHeaderRegistration {
    /// Session が受理した。entry の処理を続けてよい
    Accepted,
    /// 対応する PUBLISH が未登録のため保留した。受理は
    /// [`DataPlaneHandle::wait_fetch_header_registration`] で待つ
    Pending(PendingFetchHeader),
    /// 保留の上限に達したため受理も保留もしない。Session の会計は解放済みである
    ///
    /// 呼び出し側は stream を破棄する (STOP_SENDING の送出と読み取りの打ち切り)。
    Rejected,
}

/// 対応 PUBLISH の受理待ちで保留した FETCH_HEADER の待機ハンドル
///
/// [`DataPlaneHandle::recv_fetch_header`] が保留を作ったときに返す。解決結果は
/// [`DataPlaneHandle::wait_fetch_header_registration`] で受け取る。
#[derive(Debug)]
#[must_use = "wait_fetch_header_registration で受理を待つ必要がある"]
pub struct PendingFetchHeader {
    /// 保留のキーである FETCH_HEADER の Request ID
    pub(super) request_id: u64,
    /// fill fetch stream の stream id
    pub(super) stream_id: DataStreamId,
    /// 保留の期限
    pub(super) deadline: tokio::time::Instant,
    /// 解決結果の受信半
    pub(super) receiver: oneshot::Receiver<FetchHeaderResolution>,
}

/// 対応 PUBLISH の受理待ちで保留している FETCH_HEADER の集合
///
/// 上限件数・期限・entry の集合は sans I/O な [`PendingFetchHeaders`] が管理する。この型は
/// その集合を共有ロック越しに保持し、transport 固有の解決結果の送信半と、tokio の時計から
/// `now_ms` を求めるための起点を持つ。
///
/// `DataPlaneHandle` (data plane の受信側) と `MoqtClient` (制御メッセージの受信側) の
/// 両方から更新する必要があるため `Arc<StdMutex<...>>` で共有する。状態の所有者を 1 タスクに
/// 寄せる mpsc 構成は、fill の到着と PUBLISH の受理という 2 つの独立した入力のどちらからも
/// 同じ保留集合を読み書きする必要があり、往復の遅延が保留の期限に影響するため採らない。
/// Session 自体も同じ粒度の `StdMutex` で共有しており、ロック中に await しない規則も揃える。
#[derive(Debug)]
pub(super) struct PendingFillHeaders {
    /// 保留の状態 (上限件数・期限・entry) を管理する sans I/O の集合
    pub(super) state: PendingFetchHeaders,
    /// 期限判定の起点
    ///
    /// tokio の時計を起点とする。`std::time::Instant` を起点にすると、`tokio::time::pause` /
    /// `advance` で時間を止めたテストの仮想時計と実時計が混ざるため、`tokio::time::Instant`
    /// 同士の差から経過ミリ秒を求める。
    pub(super) start: tokio::time::Instant,
    /// Request ID → 解決結果の送信半
    ///
    /// `oneshot` は transport 固有の待機機構であり、ルートの sans I/O な集合には置かない。
    /// 保留の entry と同じロックで更新し、entry と送信半の対応がずれないようにする。
    pub(super) senders: HashMap<u64, oneshot::Sender<FetchHeaderResolution>>,
}

impl PendingFillHeaders {
    /// 上限件数と期限を既定値で初期化する
    pub(super) fn new() -> Self {
        Self {
            state: PendingFetchHeaders::new(
                MAX_PENDING_FILL_HEADERS,
                PENDING_FILL_HEADER_TIMEOUT_MS,
            ),
            start: tokio::time::Instant::now(),
            senders: HashMap::new(),
        }
    }

    /// 起点から現在までの経過ミリ秒
    ///
    /// tokio の時計を止めたテストでも同じ経過を観測できるよう、`tokio::time::Instant` 同士の
    /// 差を使う。経過ミリ秒が `u64` に収まらないのは現実的ではないが、期限判定を panic
    /// させないため飽和させる。
    pub(super) fn now_ms(&self) -> u64 {
        let elapsed = tokio::time::Instant::now().saturating_duration_since(self.start);
        u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
    }
}

/// 保留集合のロックを取る
pub(super) fn lock_pending_fill_headers(
    pending: &Arc<StdMutex<PendingFillHeaders>>,
) -> std::sync::MutexGuard<'_, PendingFillHeaders> {
    pending.lock().expect("pending fill headers mutex poisoned")
}

/// 保留した FETCH_HEADER を破棄し、Session の会計を解放する
///
/// `AwaitingHeader` の受信 data stream を Session から除去する
/// ([`Session::send_data_stream_stop_sending`])。これにより stream の open 数の会計と
/// DATA_STREAM_TIMEOUT の監視が残らない。
pub(super) fn discard_pending_fill_header(
    data_plane: &DataPlaneHandle,
    entry: PendingFetchHeaderEntry,
    resolution: Option<oneshot::Sender<FetchHeaderResolution>>,
) {
    // Session が既に閉じている場合は会計も不要である。エラーは無視する。
    let _ =
        data_plane.with_session(|session| session.send_data_stream_stop_sending(entry.stream_id));
    // 待機側が既に期限超過で諦めている場合は送信できない。結果を捨てるだけでよい
    // (呼び出し側は会計の解放を済ませている)。
    if let Some(resolution) = resolution {
        let _ = resolution.send(FetchHeaderResolution::Discarded);
    }
}

/// PUBLISH が受理されたことを、対応する保留中の FETCH_HEADER へ通知する
///
/// 制御メッセージの処理側 (`MoqtClient::pump_once`) が PUBLISH を Session に受理させた
/// 直後に呼ぶ。保留のヘッダを Session へ再通知し、受理された場合だけ待機側へ
/// [`FetchHeaderResolution::Accepted`] を渡す。
///
/// PUBLISH を処理した後もまだ要求が登録されていない場合 (PUBLISH が REQUEST_ERROR で
/// 拒否された等) は、対応する subscription が存在しないため保留を破棄する。
pub(super) fn resolve_pending_fill_header(data_plane: &DataPlaneHandle, publish_request_id: u64) {
    let (entry, resolution) = {
        let mut pending = lock_pending_fill_headers(&data_plane.pending_fill_headers);
        let entry = pending.state.resolve(publish_request_id);
        // entry と送信半は同じロック内で対で取り出す。entry が無ければ送信半も無い
        let resolution = if entry.is_some() {
            pending.senders.remove(&publish_request_id)
        } else {
            None
        };
        (entry, resolution)
    };
    let Some(entry) = entry else {
        return;
    };
    let result = data_plane
        .with_session(|session| session.recv_fetch_header(entry.stream_id, &entry.header));
    match result {
        Ok(FetchHeaderAcceptance::Accepted) => {
            if let Some(resolution) = resolution {
                // 待機側が期限超過で諦めている場合は送信できない。結果は捨てるだけでよい
                let _ = resolution.send(FetchHeaderResolution::Accepted);
            }
        }
        // PUBLISH の受理後も要求が未登録である。PUBLISH が拒否された等で fill の帰属先が
        // 存在しないため、保留を破棄して会計を解放する
        Ok(FetchHeaderAcceptance::RequestNotRegistered) => {
            discard_pending_fill_header(data_plane, entry, resolution);
        }
        // Session が closing へ遷移した。会計は Session の終了とともに不要になるが、
        // stream を残さないため同じ経路で破棄する
        Err(_) => discard_pending_fill_header(data_plane, entry, resolution),
    }
}
