//! 画面上のボタン (PUBLISH/STOP・SOURCE・MIC/CAM・URI/NAMESPACE) の表示更新とタップ処理

use super::*;

pub(super) fn update_publish_button(requested: bool) {
    let mut ui = ui();
    ui.publish_button_shown_requested = requested;
    let label = ui.publish_button_label;
    if label.is_null() {
        return;
    }
    set_label_text(label, if requested { "STOP" } else { "PUBLISH" });
    let button = unsafe { lv::lv_obj_get_parent(label) };
    if !button.is_null() {
        unsafe {
            lv::lv_obj_set_style_bg_color(
                button,
                lv::lv_color_hex(if requested { COLOR_STOP } else { COLOR_PUBLISH }),
                PART_MAIN,
            );
            lv::lv_obj_set_style_border_color(
                button,
                lv::lv_color_hex(if requested {
                    COLOR_STOP_BORDER
                } else {
                    COLOR_PUBLISH_BORDER
                }),
                PART_MAIN,
            );
        }
    }
}

pub(super) fn toggle_publish_requested() {
    let requested = {
        let mut shared = shared();
        shared.publish_requested = !shared.publish_requested;
        shared.publish_requested
    };
    update_publish_button(requested);
    log::info!(
        "publish {} requested",
        if requested { "start" } else { "stop" }
    );
}

pub(super) unsafe extern "C" fn publish_button_event_callback(event: *mut lv::lv_event_t) {
    if unsafe { lv::lv_event_get_code(event) } != lv::lv_event_code_t_LV_EVENT_CLICKED {
        return;
    }
    toggle_publish_requested();
}

pub(super) fn update_mute_button(
    button: *mut lv::lv_obj_t,
    label: *mut lv::lv_obj_t,
    prefix: &str,
    muted: bool,
) {
    if button.is_null() || label.is_null() {
        return;
    }
    let text = format!("{prefix}: {}", if muted { "MUTED" } else { "ON" });
    set_label_text(label, &text);
    unsafe {
        lv::lv_obj_set_style_bg_color(
            button,
            lv::lv_color_hex(if muted {
                COLOR_STOP
            } else {
                COLOR_CARD_BACKGROUND
            }),
            PART_MAIN,
        );
        lv::lv_obj_set_style_border_color(
            button,
            lv::lv_color_hex(if muted {
                COLOR_STOP_BORDER
            } else {
                COLOR_ACCENT
            }),
            PART_MAIN,
        );
    }
}

pub(super) fn toggle_camera_muted() {
    let muted = {
        let mut shared = shared();
        shared.camera_muted = !shared.camera_muted;
        shared.camera_muted
    };
    log::info!("camera mute {}", if muted { "enabled" } else { "disabled" });
}

pub(super) unsafe extern "C" fn camera_mute_button_event_callback(event: *mut lv::lv_event_t) {
    if unsafe { lv::lv_event_get_code(event) } != lv::lv_event_code_t_LV_EVENT_CLICKED {
        return;
    }
    toggle_camera_muted();
}

pub(super) fn toggle_microphone_muted() {
    let muted = {
        let mut shared = shared();
        shared.microphone_muted = !shared.microphone_muted;
        shared.microphone_muted
    };
    log::info!(
        "microphone mute {}",
        if muted { "enabled" } else { "disabled" }
    );
}

pub(super) unsafe extern "C" fn microphone_mute_button_event_callback(event: *mut lv::lv_event_t) {
    if unsafe { lv::lv_event_get_code(event) } != lv::lv_event_code_t_LV_EVENT_CLICKED {
        return;
    }
    toggle_microphone_muted();
}

pub(super) fn update_autofocus_button(
    button: *mut lv::lv_obj_t,
    label: *mut lv::lv_obj_t,
    enabled: bool,
) {
    if button.is_null() || label.is_null() {
        return;
    }
    set_label_text(label, if enabled { "AF: ON" } else { "AF: OFF" });
    unsafe {
        lv::lv_obj_set_style_bg_color(
            button,
            lv::lv_color_hex(if enabled {
                COLOR_CARD_BACKGROUND
            } else {
                COLOR_STOP
            }),
            PART_MAIN,
        );
        lv::lv_obj_set_style_border_color(
            button,
            lv::lv_color_hex(if enabled {
                COLOR_ACCENT
            } else {
                COLOR_STOP_BORDER
            }),
            PART_MAIN,
        );
    }
}

pub(super) fn toggle_autofocus() {
    let next = !autofocus_enabled();
    let error = unsafe { camera::corep4x_camera_set_autofocus(next) };
    if error != sys::ESP_OK {
        log::warn!(
            "failed to set autofocus to {}: ESP error {error}",
            if next { "enabled" } else { "disabled" }
        );
        return;
    }
    set_autofocus_enabled(next);
    log::info!("autofocus {}", if next { "enabled" } else { "disabled" });
}

pub(super) unsafe extern "C" fn autofocus_button_event_callback(event: *mut lv::lv_event_t) {
    if unsafe { lv::lv_event_get_code(event) } != lv::lv_event_code_t_LV_EVENT_CLICKED {
        return;
    }
    toggle_autofocus();
}

pub(super) unsafe fn create_mute_button(
    screen: *mut lv::lv_obj_t,
    x: i32,
    y: i32,
    initial_text: &str,
    callback: lv::lv_event_cb_t,
) -> (*mut lv::lv_obj_t, *mut lv::lv_obj_t) {
    let button = unsafe { lv::lv_button_create(screen) };
    unsafe {
        lv::lv_obj_set_pos(button, x, y);
        lv::lv_obj_set_size(button, MUTE_BUTTON_WIDTH, MUTE_BUTTON_HEIGHT);
        lv::lv_obj_set_style_bg_color(button, lv::lv_color_hex(COLOR_CARD_BACKGROUND), PART_MAIN);
        lv::lv_obj_set_style_bg_opa(button, OPA_COVER, PART_MAIN);
        lv::lv_obj_set_style_border_color(button, lv::lv_color_hex(COLOR_ACCENT), PART_MAIN);
        lv::lv_obj_set_style_border_width(button, 1, PART_MAIN);
        lv::lv_obj_set_style_radius(button, MUTE_BUTTON_HEIGHT / 2, PART_MAIN);
        lv::lv_obj_set_style_shadow_width(button, 0, PART_MAIN);
        lv::lv_obj_set_style_pad_all(button, 0, PART_MAIN);
    }
    let label = unsafe { create_label(button, initial_text, font_14(), COLOR_TEXT_PRIMARY) };
    unsafe {
        lv::lv_obj_center(label);
        lv::lv_obj_add_event_cb(
            button,
            callback,
            lv::lv_event_code_t_LV_EVENT_CLICKED,
            core::ptr::null_mut(),
        );
    }
    (button, label)
}

pub(super) fn update_uri_label() {
    let ui = ui();
    if ui.uri_label.is_null() {
        return;
    }
    let full_uri = shared().moqt_uri.clone();
    let uri = uri_without_fragment(&full_uri);
    let text = if ui.uri_masked {
        "URI: ****************".to_owned()
    } else {
        format!("URI: {}", if uri.is_empty() { "(not set)" } else { uri })
    };
    set_label_text(ui.uri_label, &text);
}

/// URI の fragment (`#` 以降) を表示用に取り除く
///
/// fragment には Track Namespace と C4M の CAT 認可トークンが含まれる。画面では
/// `#` より前までを表示し、トークンを含む fragment は表示しない。
fn uri_without_fragment(uri: &str) -> &str {
    uri.split_once('#').map_or(uri, |(base, _)| base)
}

pub(super) fn update_namespace_label() {
    let ui = ui();
    if ui.namespace_label.is_null() {
        return;
    }
    let namespace = shared().moqt_namespace.clone();
    let text = if ui.namespace_masked {
        "NAMESPACE: ****************".to_owned()
    } else {
        format!(
            "NAMESPACE: {}",
            if namespace.is_empty() {
                "(not set)"
            } else {
                &namespace
            }
        )
    };
    set_label_text(ui.namespace_label, &text);
}

pub(super) fn toggle_uri_masked() {
    let masked = {
        let mut ui = ui();
        ui.uri_masked = !ui.uri_masked;
        ui.uri_masked
    };
    update_uri_label();
    log::info!("URI {}", if masked { "masked" } else { "shown" });
}

pub(super) unsafe extern "C" fn uri_card_event_callback(event: *mut lv::lv_event_t) {
    if unsafe { lv::lv_event_get_code(event) } != lv::lv_event_code_t_LV_EVENT_CLICKED {
        return;
    }
    toggle_uri_masked();
}

pub(super) fn toggle_namespace_masked() {
    let masked = {
        let mut ui = ui();
        ui.namespace_masked = !ui.namespace_masked;
        ui.namespace_masked
    };
    update_namespace_label();
    log::info!("NAMESPACE {}", if masked { "masked" } else { "shown" });
}

pub(super) unsafe extern "C" fn namespace_card_event_callback(event: *mut lv::lv_event_t) {
    if unsafe { lv::lv_event_get_code(event) } != lv::lv_event_code_t_LV_EVENT_CLICKED {
        return;
    }
    toggle_namespace_masked();
}
