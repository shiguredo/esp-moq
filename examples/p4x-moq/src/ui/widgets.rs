//! LVGL の widget へのポインターと、ラベル・カードを作る共通ヘルパー

use super::*;

pub(super) const STAT_CARD_OPUS_PACKET_RATE: usize = 0;
pub(super) const STAT_CARD_OPUS_BITRATE: usize = 1;
pub(super) const STAT_CARD_OPUS_ENCODE: usize = 2;
pub(super) const STAT_CARD_OPUS_SEND: usize = 3;
pub(super) const STAT_CARD_OPUS_QUEUE: usize = 4;
pub(super) const STAT_CARD_OPUS_SENT_TOTAL: usize = 5;
pub(super) const STAT_CARD_H264_FPS: usize = 6;
pub(super) const STAT_CARD_H264_BITRATE: usize = 7;
pub(super) const STAT_CARD_H264_ENCODE: usize = 8;
pub(super) const STAT_CARD_H264_SEND: usize = 9;
pub(super) const STAT_CARD_H264_QUEUE: usize = 10;
pub(super) const STAT_CARD_H264_TARGET: usize = 11;
pub(super) const STAT_CARD_HEAP_FREE: usize = 12;
pub(super) const STAT_CARD_NETWORK_IP: usize = 13;
pub(super) const STAT_CARD_COUNT: usize = 14;

pub(super) struct StatCardDefinition {
    pub(super) title: &'static str,
    pub(super) initial_value: &'static str,
    pub(super) initial_sub: &'static str,
}

pub(super) const STAT_CARD_DEFINITIONS: [StatCardDefinition; STAT_CARD_COUNT] = [
    StatCardDefinition {
        title: "OPUS PACKET RATE",
        initial_value: "0.00 pps",
        initial_sub: "",
    },
    StatCardDefinition {
        title: "OPUS BITRATE",
        initial_value: "0 kbps",
        initial_sub: "",
    },
    StatCardDefinition {
        title: "OPUS ENCODE",
        initial_value: "0.0 ms",
        initial_sub: "",
    },
    StatCardDefinition {
        title: "OPUS SEND",
        initial_value: "0.0 ms",
        initial_sub: "",
    },
    StatCardDefinition {
        title: "OPUS QUEUE",
        initial_value: "0.0 ms",
        initial_sub: "",
    },
    StatCardDefinition {
        title: "OPUS SENT TOTAL",
        initial_value: "0 KB",
        initial_sub: "0 frames",
    },
    StatCardDefinition {
        title: "H.264 FPS",
        initial_value: "0.00",
        initial_sub: "",
    },
    StatCardDefinition {
        title: "H.264 BITRATE",
        initial_value: "0 kbps",
        initial_sub: "",
    },
    StatCardDefinition {
        title: "H.264 ENCODE",
        initial_value: "0.0 ms",
        initial_sub: "",
    },
    StatCardDefinition {
        title: "H.264 SEND",
        initial_value: "0.0 ms",
        initial_sub: "",
    },
    StatCardDefinition {
        title: "H.264 QUEUE",
        initial_value: "0.0 ms",
        initial_sub: "",
    },
    StatCardDefinition {
        title: "H.264 TARGET",
        initial_value: "0.00 Mbps",
        initial_sub: "NORMAL",
    },
    StatCardDefinition {
        title: "HEAP FREE",
        initial_value: "0 KB",
        initial_sub: "PSRAM 0 MB",
    },
    StatCardDefinition {
        title: "NETWORK IP",
        initial_value: "0.0.0.0",
        initial_sub: "",
    },
];

/// LVGL の widget へのポインター (LVGL タスクだけが触る)
pub(super) struct UiWidgets {
    pub(super) initialized: bool,
    pub(super) init_started: bool,
    pub(super) display: *mut lv::lv_display_t,
    pub(super) update_timer: *mut lv::lv_timer_t,
    pub(super) preview_timer: *mut lv::lv_timer_t,
    pub(super) update_tick_count: u32,
    pub(super) preview_placeholder_hidden: bool,
    pub(super) preview_frame: *mut lv::lv_obj_t,
    pub(super) preview_canvas: *mut lv::lv_obj_t,
    pub(super) preview_placeholder: *mut lv::lv_obj_t,
    pub(super) camera_mute_button: *mut lv::lv_obj_t,
    pub(super) camera_mute_button_label: *mut lv::lv_obj_t,
    pub(super) microphone_mute_button: *mut lv::lv_obj_t,
    pub(super) microphone_mute_button_label: *mut lv::lv_obj_t,
    pub(super) uptime_label: *mut lv::lv_obj_t,
    pub(super) state_pill_label: *mut lv::lv_obj_t,
    pub(super) source_button_label: *mut lv::lv_obj_t,
    pub(super) publish_button_label: *mut lv::lv_obj_t,
    pub(super) publish_button_shown_requested: bool,
    pub(super) uri_label: *mut lv::lv_obj_t,
    pub(super) namespace_label: *mut lv::lv_obj_t,
    pub(super) uri_masked: bool,
    pub(super) namespace_masked: bool,
    pub(super) fps_chart: *mut lv::lv_obj_t,
    pub(super) fps_series: *mut lv::lv_chart_series_t,
    pub(super) bitrate_chart: *mut lv::lv_obj_t,
    pub(super) bitrate_series: *mut lv::lv_chart_series_t,
    pub(super) audio_chart: *mut lv::lv_obj_t,
    pub(super) audio_series: *mut lv::lv_chart_series_t,
    pub(super) audio_chart_title_label: *mut lv::lv_obj_t,
    pub(super) audio_waveform_points: [i32; AUDIO_WAVEFORM_POINTS],
    pub(super) audio_bitrate_kbps_shown: u32,
    pub(super) audio_waveform_updates_shown: u32,
    pub(super) stat_value_labels: [*mut lv::lv_obj_t; STAT_CARD_COUNT],
    pub(super) stat_sub_labels: [*mut lv::lv_obj_t; STAT_CARD_COUNT],
    pub(super) h264_footer_label: *mut lv::lv_obj_t,
    pub(super) camera_muted_shown: bool,
    pub(super) microphone_muted_shown: bool,
    pub(super) cat_button: *mut lv::lv_obj_t,
    pub(super) cat_content: Option<String>,
    pub(super) cat_modal: *mut lv::lv_obj_t,
    pub(super) cat_modal_body: *mut lv::lv_obj_t,
    pub(super) cat_modal_close_button: *mut lv::lv_obj_t,
}

unsafe impl Send for UiWidgets {}

impl UiWidgets {
    const fn new() -> Self {
        Self {
            initialized: false,
            init_started: false,
            display: core::ptr::null_mut(),
            update_timer: core::ptr::null_mut(),
            preview_timer: core::ptr::null_mut(),
            update_tick_count: 0,
            preview_placeholder_hidden: false,
            preview_frame: core::ptr::null_mut(),
            preview_canvas: core::ptr::null_mut(),
            preview_placeholder: core::ptr::null_mut(),
            camera_mute_button: core::ptr::null_mut(),
            camera_mute_button_label: core::ptr::null_mut(),
            microphone_mute_button: core::ptr::null_mut(),
            microphone_mute_button_label: core::ptr::null_mut(),
            uptime_label: core::ptr::null_mut(),
            state_pill_label: core::ptr::null_mut(),
            source_button_label: core::ptr::null_mut(),
            publish_button_label: core::ptr::null_mut(),
            publish_button_shown_requested: false,
            uri_label: core::ptr::null_mut(),
            namespace_label: core::ptr::null_mut(),
            uri_masked: false,
            namespace_masked: false,
            fps_chart: core::ptr::null_mut(),
            fps_series: core::ptr::null_mut(),
            bitrate_chart: core::ptr::null_mut(),
            bitrate_series: core::ptr::null_mut(),
            audio_chart: core::ptr::null_mut(),
            audio_series: core::ptr::null_mut(),
            audio_chart_title_label: core::ptr::null_mut(),
            audio_waveform_points: [0; AUDIO_WAVEFORM_POINTS],
            audio_bitrate_kbps_shown: 0,
            audio_waveform_updates_shown: 0,
            stat_value_labels: [core::ptr::null_mut(); STAT_CARD_COUNT],
            stat_sub_labels: [core::ptr::null_mut(); STAT_CARD_COUNT],
            h264_footer_label: core::ptr::null_mut(),
            camera_muted_shown: false,
            microphone_muted_shown: false,
            cat_button: core::ptr::null_mut(),
            cat_content: None,
            cat_modal: core::ptr::null_mut(),
            cat_modal_body: core::ptr::null_mut(),
            cat_modal_close_button: core::ptr::null_mut(),
        }
    }
}

pub(super) static UI: Mutex<UiWidgets> = Mutex::new(UiWidgets::new());

pub(super) fn ui() -> MutexGuard<'static, UiWidgets> {
    UI.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn cstring(text: &str) -> CString {
    match CString::new(text) {
        Ok(value) => value,
        Err(_) => CString::new(text.replace('\0', " ")).expect("text without NUL"),
    }
}

pub(super) fn set_label_text(label: *mut lv::lv_obj_t, text: &str) {
    if label.is_null() {
        return;
    }
    let text = cstring(text);
    unsafe { lv::lv_label_set_text(label, text.as_ptr()) };
}

pub(super) fn font_14() -> *const lv::lv_font_t {
    core::ptr::addr_of!(lv::lv_font_montserrat_14)
}
/// 日本語を含むイベントメッセージ用の 16 px CJK フォント
pub(super) fn font_jp_16() -> *const lv::lv_font_t {
    core::ptr::addr_of!(lv::lv_font_source_han_sans_sc_16_cjk)
}

pub(super) fn font_20() -> *const lv::lv_font_t {
    core::ptr::addr_of!(lv::lv_font_montserrat_20)
}
pub(super) fn font_28() -> *const lv::lv_font_t {
    core::ptr::addr_of!(lv::lv_font_montserrat_28)
}

/// ラベルを作る
pub(super) unsafe fn create_label(
    parent: *mut lv::lv_obj_t,
    text: &str,
    font: *const lv::lv_font_t,
    color_hex: u32,
) -> *mut lv::lv_obj_t {
    let label = unsafe { lv::lv_label_create(parent) };
    let text = cstring(text);
    unsafe {
        lv::lv_label_set_text(label, text.as_ptr());
        lv::lv_obj_set_style_text_font(label, font, PART_MAIN);
        lv::lv_obj_set_style_text_color(label, lv::lv_color_hex(color_hex), PART_MAIN);
    }
    label
}

/// カード (角丸の背景) を作る
pub(super) unsafe fn create_card(
    parent: *mut lv::lv_obj_t,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> *mut lv::lv_obj_t {
    let card = unsafe { lv::lv_obj_create(parent) };
    unsafe {
        lv::lv_obj_set_pos(card, x, y);
        lv::lv_obj_set_size(card, width, height);
        lv::lv_obj_set_style_bg_color(card, lv::lv_color_hex(COLOR_CARD_BACKGROUND), PART_MAIN);
        lv::lv_obj_set_style_bg_opa(card, OPA_COVER, PART_MAIN);
        lv::lv_obj_set_style_border_color(card, lv::lv_color_hex(COLOR_CARD_BORDER), PART_MAIN);
        lv::lv_obj_set_style_border_width(card, 1, PART_MAIN);
        lv::lv_obj_set_style_radius(card, 12, PART_MAIN);
        lv::lv_obj_set_style_pad_all(card, 0, PART_MAIN);
        lv::lv_obj_set_scrollable(card, false);
    }
    card
}

/// チャート付きのカードを作る
pub(super) unsafe fn create_chart_card(
    screen: *mut lv::lv_obj_t,
    x: i32,
    title: &str,
    series_color_hex: u32,
    y_min: i32,
    y_max: i32,
) -> (
    *mut lv::lv_obj_t,
    *mut lv::lv_chart_series_t,
    *mut lv::lv_obj_t,
) {
    let card = unsafe { create_card(screen, x, CHART_CARD_Y, CHART_CARD_WIDTH, CHART_CARD_HEIGHT) };
    let title_label = unsafe { create_label(card, title, font_14(), COLOR_TEXT_MUTED) };
    unsafe { lv::lv_obj_set_pos(title_label, 14, 10) };

    let chart = unsafe { lv::lv_chart_create(card) };
    unsafe {
        lv::lv_obj_set_pos(chart, CHART_X, CHART_Y);
        lv::lv_obj_set_size(chart, CHART_WIDTH, CHART_HEIGHT);
        lv::lv_obj_set_style_bg_opa(chart, OPA_TRANSP, PART_MAIN);
        lv::lv_obj_set_style_border_width(chart, 0, PART_MAIN);
        lv::lv_obj_set_style_radius(chart, 0, PART_MAIN);
        lv::lv_obj_set_style_pad_all(chart, 0, PART_MAIN);
        lv::lv_obj_set_style_line_color(chart, lv::lv_color_hex(COLOR_CARD_BORDER), PART_MAIN);
        lv::lv_obj_set_style_line_opa(chart, OPA_50, PART_MAIN);
        lv::lv_obj_set_style_line_width(chart, 1, PART_MAIN);
        lv::lv_obj_set_style_line_color(chart, lv::lv_color_hex(series_color_hex), PART_ITEMS);
        lv::lv_obj_set_style_line_opa(chart, OPA_COVER, PART_ITEMS);
        lv::lv_obj_set_style_line_width(chart, 2, PART_ITEMS);
        lv::lv_obj_set_scrollable(chart, false);

        lv::lv_chart_set_type(chart, lv::lv_chart_type_t_LV_CHART_TYPE_LINE);
        lv::lv_chart_set_point_count(chart, CHART_POINT_COUNT);
        lv::lv_chart_set_update_mode(chart, lv::lv_chart_update_mode_t_LV_CHART_UPDATE_MODE_SHIFT);
        lv::lv_chart_set_axis_range(
            chart,
            lv::lv_chart_axis_t_LV_CHART_AXIS_PRIMARY_Y,
            y_min,
            y_max,
        );
        lv::lv_chart_set_div_line_count(chart, 4, 6);
    }

    let series = unsafe {
        lv::lv_chart_add_series(
            chart,
            lv::lv_color_hex(series_color_hex),
            lv::lv_chart_axis_t_LV_CHART_AXIS_PRIMARY_Y,
        )
    };
    if series.is_null() {
        log::error!("lv_chart_add_series failed for {title}");
    } else {
        unsafe { lv::lv_chart_set_all_values(chart, series, 0) };
    }

    (chart, series, title_label)
}
