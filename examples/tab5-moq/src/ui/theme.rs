//! 画面の色・レイアウト寸法・LVGL の定数

use super::*;

pub(super) const SCREEN_WIDTH: i32 = 1280;
pub(super) const SCREEN_HEIGHT: i32 = 720;
pub(super) const LVGL_TASK_STACK_SIZE: i32 = 12288;
pub(super) const LVGL_DRAW_BUFFER_LINES: u32 = 40;
pub(super) const UPDATE_PERIOD_MS: u32 = 250;
pub(super) const CHART_TICKS_PER_SECOND: u32 = 4;
pub(super) const LOG_INTERVAL_SECONDS: u32 = 10;
pub(super) const LOG_INTERVAL_TICKS: u32 = (LOG_INTERVAL_SECONDS * 1000) / UPDATE_PERIOD_MS;
pub(super) const CHART_POINT_COUNT: u32 = 60;
pub(super) const CHART_FPS_MAX: i32 = 30;
pub(super) const CHART_BITRATE_MAX: u32 = 3000;
pub(super) const PREVIEW_BUFFER_ALIGNMENT: usize = 128;
pub(super) const PREVIEW_BUFFER_COUNT: usize = 3;
pub(super) const PREVIEW_PERIOD_MS: u32 = 10;

/// プレビューの YUV420 の幅
pub const PREVIEW_WIDTH: u32 = 640;
/// プレビューの YUV420 の高さ
pub const PREVIEW_HEIGHT: u32 = 360;
/// 画面に出す RGB565 の幅
pub const PREVIEW_RGB_WIDTH: i32 = 320;
/// 画面に出す RGB565 の高さ
pub const PREVIEW_RGB_HEIGHT: i32 = 180;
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
pub(super) const COLOR_CHART_FPS: u32 = 0x22D3EE;
pub(super) const COLOR_CHART_BITRATE: u32 = 0xFB923C;
pub(super) const COLOR_CHART_AUDIO: u32 = 0x34D399;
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

pub(super) const HEADER_DIVIDER_Y: i32 = 82;
pub(super) const ENDPOINT_CARD_X: i32 = 32;
pub(super) const ENDPOINT_CARD_Y: i32 = 88;
pub(super) const ENDPOINT_CARD_WIDTH: i32 = 640;
pub(super) const ENDPOINT_CARD_HEIGHT: i32 = 38;
pub(super) const ENDPOINT_CARD_GAP: i32 = 4;
pub(super) const NAMESPACE_CARD_Y: i32 = ENDPOINT_CARD_Y + ENDPOINT_CARD_HEIGHT + ENDPOINT_CARD_GAP;
pub(super) const PUBLISH_BUTTON_X: i32 = 32;
pub(super) const PUBLISH_BUTTON_Y: i32 = 178;
pub(super) const PUBLISH_BUTTON_WIDTH: i32 = 640;
pub(super) const PUBLISH_BUTTON_HEIGHT: i32 = 88;
pub(super) const SOURCE_BUTTON_X: i32 = 368;
pub(super) const SOURCE_BUTTON_Y: i32 = 280;
pub(super) const SOURCE_BUTTON_WIDTH: i32 = 304;
pub(super) const SOURCE_BUTTON_HEIGHT: i32 = 84;
pub(super) const MUTE_BUTTON_Y: i32 = 372;
pub(super) const MUTE_BUTTON_WIDTH: i32 = 148;
pub(super) const MUTE_BUTTON_HEIGHT: i32 = 84;
pub(super) const MUTE_BUTTON_GAP: i32 = 8;
pub(super) const MICROPHONE_MUTE_BUTTON_X: i32 = 368;
pub(super) const CAMERA_MUTE_BUTTON_X: i32 =
    MICROPHONE_MUTE_BUTTON_X + MUTE_BUTTON_WIDTH + MUTE_BUTTON_GAP;
pub(super) const PREVIEW_X: i32 = 32;
pub(super) const PREVIEW_Y: i32 = 276;
pub(super) const PREVIEW_FRAME_BORDER: i32 = 2;
pub(super) const PREVIEW_FRAME_WIDTH: i32 = PREVIEW_RGB_WIDTH + PREVIEW_FRAME_BORDER * 2;
pub(super) const PREVIEW_FRAME_HEIGHT: i32 = PREVIEW_RGB_HEIGHT + PREVIEW_FRAME_BORDER * 2;
pub(super) const PREVIEW_CAPTION_Y: i32 = 464;
pub(super) const CHART_CARD_Y: i32 = 484;
pub(super) const CHART_CARD_WIDTH: i32 = 202;
pub(super) const CHART_CARD_HEIGHT: i32 = 202;
pub(super) const CHART_CARD_GAP: i32 = 16;
pub(super) const CHART_X: i32 = 10;
pub(super) const CHART_Y: i32 = 34;
pub(super) const CHART_WIDTH: i32 = CHART_CARD_WIDTH - 20;
pub(super) const CHART_HEIGHT: i32 = 158;
pub(super) const STAT_GRID_X: i32 = 700;
pub(super) const STAT_GRID_Y: i32 = 88;
pub(super) const STAT_CARD_WIDTH: i32 = 268;
pub(super) const STAT_CARD_HEIGHT: i32 = 80;
pub(super) const STAT_CARD_GAP_X: i32 = 12;
pub(super) const STAT_CARD_GAP_Y: i32 = 6;
pub(super) const H264_FOOTER_X: i32 = 14;
pub(super) const H264_FOOTER_Y: i32 = 692;
pub(super) const H264_FOOTER_WIDTH: i32 = 1252;

pub(super) const STATE_PILL_WIDTH: i32 = 140;
pub(super) const STATE_PILL_HEIGHT: i32 = 30;
pub(super) const STATE_PILL_PAD_TOP: i32 = 7;
pub(super) const UPTIME_LABEL_WIDTH: i32 = 220;

/// BSP の LCD バックライトの GPIO (BSP_LCD_BACKLIGHT = GPIO_NUM_22)
pub(super) const BACKLIGHT_GPIO: i32 = 22;

pub(super) const PART_MAIN: lv::lv_style_selector_t = lv::lv_part_t_LV_PART_MAIN;
pub(super) const PART_ITEMS: lv::lv_style_selector_t = lv::lv_part_t_LV_PART_ITEMS;
pub(super) const OPA_COVER: lv::lv_opa_t = 255;
pub(super) const OPA_TRANSP: lv::lv_opa_t = 0;
pub(super) const OPA_50: lv::lv_opa_t = 127;
