//! 480x480 の画面の色・レイアウト寸法・LVGL の定数

use super::*;

pub(super) const SCREEN_WIDTH: i32 = 480;
pub(super) const SCREEN_HEIGHT: i32 = 480;
pub(super) const UPDATE_PERIOD_MS: u32 = 250;
pub(super) const CHART_TICKS_PER_SECOND: u32 = 4;
pub(super) const LOG_INTERVAL_SECONDS: u32 = 10;
pub(super) const LOG_INTERVAL_TICKS: u32 = (LOG_INTERVAL_SECONDS * 1000) / UPDATE_PERIOD_MS;
pub(super) const CHART_FPS_MAX: i32 = 30;
pub(super) const CHART_BITRATE_MAX: u32 = 3000;
pub(super) const PREVIEW_BUFFER_ALIGNMENT: usize = 128;
pub(super) const PREVIEW_BUFFER_COUNT: usize = 3;
pub(super) const PREVIEW_PERIOD_MS: u32 = 10;

/// 画面に出す RGB565 の幅 (YUV420 の半分)
pub const PREVIEW_RGB_WIDTH: i32 = 320;
/// 画面に出す RGB565 の高さ
pub const PREVIEW_RGB_HEIGHT: i32 = 240;
/// 音声波形グラフの点数
pub const AUDIO_WAVEFORM_POINTS: usize = 60;
/// 音声波形グラフの縦軸の範囲 (-100〜100)
pub const AUDIO_WAVEFORM_RANGE: i32 = 100;

pub(super) const COLOR_BACKGROUND: u32 = 0x0B1220;
pub(super) const COLOR_CARD_BACKGROUND: u32 = 0x131C31;
pub(super) const COLOR_CARD_BORDER: u32 = 0x22304D;
pub(super) const COLOR_PREVIEW_BACKGROUND: u32 = 0x050810;
pub(super) const COLOR_TEXT_PRIMARY: u32 = 0xFFFFFF;
pub(super) const COLOR_TEXT_SECONDARY: u32 = 0x94A3B8;
pub(super) const COLOR_TEXT_MUTED: u32 = 0x7C8DA8;
pub(super) const COLOR_ACCENT: u32 = 0x38BDF8;
pub(super) const COLOR_WARNING: u32 = 0xF59E0B;
pub(super) const COLOR_PUBLISH: u32 = 0x22C55E;
pub(super) const COLOR_PUBLISH_BORDER: u32 = 0x86EFAC;
pub(super) const COLOR_STOP: u32 = 0xDC2626;
pub(super) const COLOR_STOP_BORDER: u32 = 0xFCA5A5;
pub(super) const COLOR_STATE_STARTING: u32 = 0x64748B;
pub(super) const COLOR_STATE_CONNECTING: u32 = 0xF59E0B;
pub(super) const COLOR_STATE_PUBLISHING: u32 = 0x22C55E;
pub(super) const COLOR_STATE_ERROR: u32 = 0xEF4444;
pub(super) const COLOR_STATE_STOPPED: u32 = 0x64748B;
pub(super) const COLOR_STATE_NO_CAMERA: u32 = 0xF97316;

pub(super) const HEADER_DIVIDER_Y: i32 = 52;
pub(super) const ENDPOINT_CARD_X: i32 = 16;
pub(super) const ENDPOINT_CARD_Y: i32 = 504;
pub(super) const ENDPOINT_CARD_WIDTH: i32 = 448;
pub(super) const ENDPOINT_CARD_HEIGHT: i32 = 36;
pub(super) const ENDPOINT_CARD_GAP: i32 = 4;
pub(super) const NAMESPACE_CARD_Y: i32 = ENDPOINT_CARD_Y + ENDPOINT_CARD_HEIGHT + ENDPOINT_CARD_GAP;
pub(super) const PUBLISH_BUTTON_X: i32 = 16;
pub(super) const PUBLISH_BUTTON_Y: i32 = 56;
pub(super) const PUBLISH_BUTTON_WIDTH: i32 = 448;
pub(super) const PUBLISH_BUTTON_HEIGHT: i32 = 56;
pub(super) const MUTE_BUTTON_Y: i32 = 120;
pub(super) const MUTE_BUTTON_WIDTH: i32 = 116;
pub(super) const MUTE_BUTTON_HEIGHT: i32 = 56;
pub(super) const MUTE_BUTTON_GAP: i32 = 8;
pub(super) const MICROPHONE_MUTE_BUTTON_X: i32 = 348;
pub(super) const CAMERA_MUTE_BUTTON_X: i32 = 348;
pub(super) const PREVIEW_X: i32 = 16;
pub(super) const PREVIEW_Y: i32 = 120;
pub(super) const PREVIEW_FRAME_BORDER: i32 = 2;
pub(super) const PREVIEW_FRAME_WIDTH: i32 = PREVIEW_RGB_WIDTH + PREVIEW_FRAME_BORDER * 2;
pub(super) const PREVIEW_FRAME_HEIGHT: i32 = PREVIEW_RGB_HEIGHT + PREVIEW_FRAME_BORDER * 2;
pub(super) const PREVIEW_CAPTION_Y: i32 = 366;
pub(super) const STAT_GRID_X: i32 = 16;
pub(super) const STAT_GRID_Y: i32 = 384;
pub(super) const STAT_CARD_WIDTH: i32 = 220;
pub(super) const STAT_CARD_HEIGHT: i32 = 34;
pub(super) const STAT_CARD_GAP_X: i32 = 8;
pub(super) const STAT_CARD_GAP_Y: i32 = 4;
pub(super) const H264_FOOTER_X: i32 = 16;
pub(super) const H264_FOOTER_Y: i32 = 586;
pub(super) const H264_FOOTER_WIDTH: i32 = 448;

pub(super) const STATE_PILL_WIDTH: i32 = 120;
pub(super) const STATE_PILL_HEIGHT: i32 = 26;
pub(super) const STATE_PILL_PAD_TOP: i32 = 5;
pub(super) const UPTIME_LABEL_WIDTH: i32 = 120;

pub(super) const PART_MAIN: lv::lv_style_selector_t = lv::lv_part_t_LV_PART_MAIN;
pub(super) const OPA_COVER: lv::lv_opa_t = 255;
pub(super) const OPA_TRANSP: lv::lv_opa_t = 0;
pub(super) const OPA_50: lv::lv_opa_t = 127;
