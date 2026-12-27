//! 画面状態と統計の共有。MOQT セッションと LVGL タスクの間で値を受け渡す

use super::*;

use shiguredo_esp_moq::publish::AudioWindowStats;

/// 画面右上のステータス表示に使う状態
pub type UiState = i32;
/// 起動直後
pub const STATE_STARTING: UiState = 0;
/// 配信先へ接続中
pub const STATE_CONNECTING: UiState = 1;
/// 映像と catalog の PUBLISH が完了
pub const STATE_PUBLISHING: UiState = 2;
/// エラーで停止
pub const STATE_ERROR: UiState = 3;
/// ユーザー操作で配信を停止
pub const STATE_STOPPED: UiState = 4;

/// 配信する映像の入力元
pub type Source = i32;
/// Tab5 のカメラ
pub const SOURCE_CAMERA: Source = 0;
/// 生成したカラーパターンのダミー映像
pub const SOURCE_DUMMY: Source = 1;

/// 直近 1 秒の窓で集計した送信の統計
pub struct WindowStats<'a> {
    pub fps_x100: u32,
    pub bitrate_kbps: u32,
    pub encode_avg_us: u32,
    pub send_avg_us: u32,
    pub capture_wait_avg_us: u32,
    pub queue_avg_us: u32,
    pub target_kbps: u32,
    pub fallback_active: bool,
    pub frames_total: u64,
    pub bytes_total: u64,
    pub codec: &'a str,
    pub video_width: u32,
    pub video_height: u32,
    pub video_fps: u8,
    pub video_gop: u8,
    pub video_qp_min: u8,
    pub video_qp_max: u8,
    pub video_target_kbps: u32,
    pub fallback_kbps: u32,
    pub fallback_send_us: u32,
    pub fallback_queue_us: u32,
    pub fallback_bwe_headroom_factor: u32,
}

/// 画面に表示する送信の統計スナップショット
#[derive(Clone)]
pub(super) struct StatsSnapshot {
    pub(super) fps_x100: u32,
    pub(super) bitrate_kbps: u32,
    pub(super) encode_avg_us: u32,
    pub(super) send_avg_us: u32,
    pub(super) capture_wait_avg_us: u32,
    pub(super) queue_avg_us: u32,
    pub(super) target_kbps: u32,
    pub(super) fallback_active: u32,
    pub(super) frames_total: u32,
    pub(super) bytes_total: u64,
    pub(super) heap_internal_free_kb: u32,
    pub(super) heap_psram_free_kb: u32,
    pub(super) wifi_rssi_dbm: i32,
    pub(super) uptime_s: u32,
    pub(super) codec: [u8; 16],
    pub(super) video_width: u32,
    pub(super) video_height: u32,
    pub(super) video_fps: u32,
    pub(super) video_gop: u32,
    pub(super) video_qp_min: u32,
    pub(super) video_qp_max: u32,
    pub(super) video_target_kbps: u32,
    pub(super) fallback_kbps: u32,
    pub(super) fallback_send_us: u32,
    pub(super) fallback_queue_us: u32,
    pub(super) fallback_bwe_headroom_factor: u32,
}

impl StatsSnapshot {
    const fn new() -> Self {
        Self {
            fps_x100: 0,
            bitrate_kbps: 0,
            encode_avg_us: 0,
            send_avg_us: 0,
            capture_wait_avg_us: 0,
            queue_avg_us: 0,
            target_kbps: 0,
            fallback_active: 0,
            frames_total: 0,
            bytes_total: 0,
            heap_internal_free_kb: 0,
            heap_psram_free_kb: 0,
            wifi_rssi_dbm: 0,
            uptime_s: 0,
            codec: [0; 16],
            video_width: 0,
            video_height: 0,
            video_fps: 0,
            video_gop: 0,
            video_qp_min: 0,
            video_qp_max: 0,
            video_target_kbps: 0,
            fallback_kbps: 0,
            fallback_send_us: 0,
            fallback_queue_us: 0,
            fallback_bwe_headroom_factor: 0,
        }
    }
}

/// 画面に表示する音声の統計スナップショット
#[derive(Clone, Copy)]
pub(super) struct AudioStatsSnapshot {
    pub(super) pps_x100: u32,
    pub(super) bitrate_kbps: u32,
    pub(super) encode_avg_us: u32,
    pub(super) send_avg_us: u32,
    pub(super) queue_avg_us: u32,
    pub(super) frames_total: u32,
    pub(super) bytes_total: u64,
}

impl AudioStatsSnapshot {
    const fn new() -> Self {
        Self {
            pps_x100: 0,
            bitrate_kbps: 0,
            encode_avg_us: 0,
            send_avg_us: 0,
            queue_avg_us: 0,
            frames_total: 0,
            bytes_total: 0,
        }
    }
}

/// MOQT セッションと LVGL タスクの間で共有する値
pub(super) struct SharedState {
    pub(super) stats: StatsSnapshot,
    pub(super) audio_stats: AudioStatsSnapshot,
    pub(super) audio_waveform: [i8; AUDIO_WAVEFORM_POINTS],
    pub(super) audio_waveform_updates: u32,
    pub(super) state: UiState,
    pub(super) source: Source,
    pub(super) publish_requested: bool,
    pub(super) moqt_uri: String,
    pub(super) moqt_namespace: String,
    pub(super) stats_updates: u32,
    pub(super) preview_commits: u32,
    pub(super) camera_muted: bool,
    pub(super) microphone_muted: bool,
}

pub(super) static SHARED: Mutex<SharedState> = Mutex::new(SharedState {
    stats: StatsSnapshot::new(),
    audio_stats: AudioStatsSnapshot::new(),
    audio_waveform: [0; AUDIO_WAVEFORM_POINTS],
    audio_waveform_updates: 0,
    state: STATE_STARTING,
    source: SOURCE_CAMERA,
    publish_requested: true,
    moqt_uri: String::new(),
    moqt_namespace: String::new(),
    stats_updates: 0,
    preview_commits: 0,
    camera_muted: false,
    microphone_muted: false,
});

pub(super) fn shared() -> MutexGuard<'static, SharedState> {
    SHARED.lock().unwrap_or_else(|e| e.into_inner())
}

/// 最後に設定した画面状態。再接続のバックオフ判定に使う。
pub(super) static LAST_STATE: AtomicI32 = AtomicI32::new(STATE_STARTING);

/// 現在選択されている配信映像の入力元を返す
pub fn get_source() -> Source {
    shared().source
}

/// カメラミュートの状態を返す
pub fn get_camera_muted() -> bool {
    shared().camera_muted
}

/// マイクミュートの状態を返す
pub fn get_microphone_muted() -> bool {
    shared().microphone_muted
}

/// 画面に表示する接続先の URI と Track Namespace を設定する
pub fn set_endpoint(moqt_uri: &str, namespace: &str) {
    let mut shared = shared();
    shared.moqt_uri = moqt_uri.to_owned();
    shared.moqt_namespace = namespace.to_owned();
}

/// 画面の PUBLISH/STOP ボタンが配信開始を要求しているかを返す
pub fn publish_requested() -> bool {
    shared().publish_requested
}

/// 画面の状態表示を更新する。UI が未初期化のときは無視される。
pub fn set_state(state: UiState) {
    LAST_STATE.store(state as i32, Ordering::Release);
    if !ui().initialized {
        return;
    }
    if !(STATE_STARTING..=STATE_STOPPED).contains(&state) {
        log::warn!("ignoring invalid UI state: {state}");
        return;
    }
    shared().state = state;
}

/// 最後に設定した画面状態を返す。
pub fn current_state() -> UiState {
    LAST_STATE.load(Ordering::Acquire)
}

/// カメラミュート中なら true
pub fn camera_muted() -> bool {
    get_camera_muted()
}

/// マイクミュート中なら true
pub fn microphone_muted() -> bool {
    get_microphone_muted()
}

/// 音声波形グラフへ直近の波形サンプル (-100〜100) を渡す
pub fn update_audio_waveform(samples: &[i8]) {
    let mut waveform = [0i8; AUDIO_WAVEFORM_POINTS];
    for (index, destination) in waveform.iter_mut().enumerate() {
        let value = i32::from(samples.get(index).copied().unwrap_or(0));
        *destination = value.clamp(-AUDIO_WAVEFORM_RANGE, AUDIO_WAVEFORM_RANGE) as i8;
    }
    let mut shared = shared();
    shared.audio_waveform = waveform;
    shared.audio_waveform_updates = shared.audio_waveform_updates.wrapping_add(1);
}

/// 音声の直近 1 秒の統計を画面へ渡す
pub fn update_audio_stats(stats: &AudioWindowStats) {
    let mut shared = shared();
    shared.audio_stats = AudioStatsSnapshot {
        pps_x100: stats.pps_x100,
        bitrate_kbps: stats.bitrate_kbps,
        encode_avg_us: stats.encode_avg_us,
        send_avg_us: stats.send_avg_us,
        queue_avg_us: stats.queue_avg_us,
        frames_total: u32::try_from(stats.frames_total).unwrap_or(u32::MAX),
        bytes_total: stats.bytes_total,
    };
}

/// 直近 1 秒の統計と、その時点のヒープ・Wi-Fi・稼働時間を画面へ渡す
pub fn update_stats(stats: &WindowStats<'_>) {
    let internal_free = unsafe { sys::heap_caps_get_free_size(sys::MALLOC_CAP_INTERNAL) };
    let psram_free = unsafe { sys::heap_caps_get_free_size(sys::MALLOC_CAP_SPIRAM) };
    let uptime_us = unsafe { sys::esp_timer_get_time() };
    let uptime_s = if uptime_us > 0 {
        uptime_us as u64 / 1_000_000
    } else {
        0
    };
    let mut codec = [0u8; 16];
    let codec_capacity = codec.len() - 1;
    for (destination, source) in codec
        .iter_mut()
        .zip(stats.codec.as_bytes().iter().copied().take(codec_capacity))
    {
        *destination = source;
    }
    let snapshot = StatsSnapshot {
        fps_x100: stats.fps_x100,
        bitrate_kbps: stats.bitrate_kbps,
        encode_avg_us: stats.encode_avg_us,
        send_avg_us: stats.send_avg_us,
        capture_wait_avg_us: stats.capture_wait_avg_us,
        queue_avg_us: stats.queue_avg_us,
        target_kbps: stats.target_kbps,
        fallback_active: u32::from(stats.fallback_active),
        frames_total: u32::try_from(stats.frames_total).unwrap_or(u32::MAX),
        bytes_total: stats.bytes_total,
        heap_internal_free_kb: (internal_free / 1024) as u32,
        heap_psram_free_kb: (psram_free / 1024) as u32,
        wifi_rssi_dbm: wifi_rssi_dbm(),
        uptime_s: u32::try_from(uptime_s).unwrap_or(u32::MAX),
        codec,
        video_width: stats.video_width,
        video_height: stats.video_height,
        video_fps: u32::from(stats.video_fps),
        video_gop: u32::from(stats.video_gop),
        video_qp_min: u32::from(stats.video_qp_min),
        video_qp_max: u32::from(stats.video_qp_max),
        video_target_kbps: stats.video_target_kbps,
        fallback_kbps: stats.fallback_kbps,
        fallback_send_us: stats.fallback_send_us,
        fallback_queue_us: stats.fallback_queue_us,
        fallback_bwe_headroom_factor: stats.fallback_bwe_headroom_factor,
    };
    if !ui().initialized {
        return;
    }
    let mut shared = shared();
    shared.stats = snapshot;
    shared.stats_updates = shared.stats_updates.wrapping_add(1);
}

/// 接続中のアクセスポイントの RSSI (dBm)。取得できなければ 0 を返す。
pub(super) fn wifi_rssi_dbm() -> i32 {
    let mut record: sys::wifi_ap_record_t = unsafe { std::mem::zeroed() };
    let error = unsafe { sys::esp_wifi_sta_get_ap_info(&mut record) };
    if error == sys::ESP_OK {
        i32::from(record.rssi)
    } else {
        0
    }
}
