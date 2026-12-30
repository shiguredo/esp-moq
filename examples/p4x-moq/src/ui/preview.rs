//! カメラのワーカーから LVGL タスクへプレビューの RGB565 バッファーを渡し、キャンバスへ表示する
//!
//! RGB565 への変換は PPA の SRM が行う。ここではバッファーの貸し借りと、
//! 表示中のバッファーを書き込みから守る状態管理だけを扱う。

use super::*;

/// プレビューの RGB565 スロットの状態
pub(super) const SLOT_FREE: u8 = 0;
pub(super) const SLOT_WRITING: u8 = 1;
pub(super) const SLOT_PENDING: u8 = 2;
pub(super) const SLOT_DISPLAYED: u8 = 3;

/// カメラのワーカーと LVGL タスクで RGB565 のバッファーを貸し借りする状態
pub(super) struct PreviewState {
    pub(super) rgb_buffers: [*mut u8; PREVIEW_BUFFER_COUNT],
    pub(super) rgb_states: [u8; PREVIEW_BUFFER_COUNT],
    pub(super) rgb_sequences: [u32; PREVIEW_BUFFER_COUNT],
    pub(super) next_sequence: u32,
    pub(super) displayed_index: i32,
    pub(super) render_total_us: u32,
    pub(super) render_count: u32,
    pub(super) enabled: bool,
    pub(super) user_enabled: bool,
    pub(super) initialized: bool,
}

unsafe impl Send for PreviewState {}

pub(super) static PREVIEW: Mutex<PreviewState> = Mutex::new(PreviewState {
    rgb_buffers: [core::ptr::null_mut(); PREVIEW_BUFFER_COUNT],
    rgb_states: [SLOT_FREE; PREVIEW_BUFFER_COUNT],
    rgb_sequences: [0; PREVIEW_BUFFER_COUNT],
    next_sequence: 0,
    displayed_index: -1,
    render_total_us: 0,
    render_count: 0,
    enabled: false,
    user_enabled: false,
    initialized: false,
});

pub(super) fn preview() -> MutexGuard<'static, PreviewState> {
    PREVIEW.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn update_preview_display(enabled: bool) {
    let camera_muted = get_camera_muted();
    let mut ui = ui();
    if !ui.preview_canvas.is_null() {
        if enabled && !camera_muted {
            unsafe {
                lv::lv_obj_remove_flag(ui.preview_canvas, lv::lv_obj_flag_t_LV_OBJ_FLAG_HIDDEN)
            };
        } else {
            unsafe { lv::lv_obj_add_flag(ui.preview_canvas, lv::lv_obj_flag_t_LV_OBJ_FLAG_HIDDEN) };
        }
    }
    if !ui.preview_placeholder.is_null() {
        let text = if camera_muted {
            "CAMERA MUTED"
        } else if enabled {
            "WAITING FOR VIDEO"
        } else {
            "PREVIEW OFF\nTAP TO PREVIEW"
        };
        set_label_text(ui.preview_placeholder, text);
        unsafe {
            lv::lv_obj_remove_flag(ui.preview_placeholder, lv::lv_obj_flag_t_LV_OBJ_FLAG_HIDDEN);
        }
        ui.preview_placeholder_hidden = false;
    }
}

pub(super) fn toggle_preview() {
    let enabled = {
        let mut preview = preview();
        preview.user_enabled = !preview.user_enabled;
        preview.user_enabled
    };
    update_preview_display(enabled);
    log::info!("preview {}", if enabled { "enabled" } else { "disabled" });
}

pub(super) unsafe extern "C" fn preview_tap_event_callback(event: *mut lv::lv_event_t) {
    if unsafe { lv::lv_event_get_code(event) } != lv::lv_event_code_t_LV_EVENT_CLICKED {
        return;
    }
    toggle_preview();
}

pub(super) unsafe extern "C" fn preview_timer_callback(_timer: *mut lv::lv_timer_t) {
    let camera_muted = get_camera_muted();

    let (new_index, old_index) = {
        let mut preview = preview();
        if !preview.user_enabled || camera_muted {
            // 表示しないフレームは PENDING のまま溜めずに解放する。
            for index in 0..PREVIEW_BUFFER_COUNT {
                if preview.rgb_states[index] == SLOT_PENDING {
                    preview.rgb_states[index] = SLOT_FREE;
                }
            }
            return;
        }
        let mut new_index: i32 = -1;
        let mut newest_sequence: u32 = 0;
        for index in 0..PREVIEW_BUFFER_COUNT {
            if preview.rgb_states[index] == SLOT_PENDING
                && (new_index < 0 || preview.rgb_sequences[index] > newest_sequence)
            {
                new_index = index as i32;
                newest_sequence = preview.rgb_sequences[index];
            }
        }
        if new_index < 0 {
            return;
        }
        let old_index = preview.displayed_index;
        // 表示するバッファーはキャンバスが読んでいる間、書き込みから守る。
        preview.rgb_states[new_index as usize] = SLOT_DISPLAYED;
        preview.displayed_index = new_index;
        (new_index as usize, old_index)
    };

    let rgb_src = {
        let preview = preview();
        preview.rgb_buffers[new_index]
    };
    let (display, canvas, placeholder, placeholder_hidden) = {
        let ui = ui();
        (
            ui.display,
            ui.preview_canvas,
            ui.preview_placeholder,
            ui.preview_placeholder_hidden,
        )
    };

    unsafe {
        lv::lv_canvas_set_buffer(
            canvas,
            rgb_src as *mut c_void,
            PREVIEW_RGB_WIDTH,
            PREVIEW_RGB_HEIGHT,
            lv::lv_color_format_t_LV_COLOR_FORMAT_RGB565,
        );
        lv::lv_obj_invalidate(canvas);
    }
    // キャンバスが新しいバッファーを指したあとに、前の表示用バッファーを解放する。
    if old_index >= 0 && old_index != new_index as i32 {
        let mut preview = preview();
        if preview.rgb_states[old_index as usize] == SLOT_DISPLAYED {
            preview.rgb_states[old_index as usize] = SLOT_FREE;
        }
    }
    let render_start_us = unsafe { sys::esp_timer_get_time() };
    unsafe { lv::lv_refr_now(display) };
    let render_us = (unsafe { sys::esp_timer_get_time() } - render_start_us) as u32;

    if !placeholder_hidden {
        unsafe { lv::lv_obj_set_hidden(placeholder, true) };
        ui().preview_placeholder_hidden = true;
    }

    let mut shared = shared();
    shared.preview_commits = shared.preview_commits.wrapping_add(1);
    let mut preview = preview();
    preview.render_total_us = preview.render_total_us.wrapping_add(render_us);
    preview.render_count = preview.render_count.wrapping_add(1);
}

pub(super) fn release_preview_buffers() {
    let mut preview = preview();
    for index in 0..PREVIEW_BUFFER_COUNT {
        if !preview.rgb_buffers[index].is_null() {
            unsafe { sys::heap_caps_free(preview.rgb_buffers[index] as *mut c_void) };
            preview.rgb_buffers[index] = core::ptr::null_mut();
        }
    }
    preview.enabled = false;
    for index in 0..PREVIEW_BUFFER_COUNT {
        preview.rgb_states[index] = SLOT_FREE;
        preview.rgb_sequences[index] = 0;
    }
    preview.next_sequence = 0;
    preview.displayed_index = -1;
}

/// プレビューが有効か (初期化済み・有効・ユーザー ON) を返す
pub fn preview_active() -> bool {
    let preview = preview();
    preview.initialized && preview.enabled && preview.user_enabled
}

/// プレビューを表示できる状態か (初期化済みでバッファーを確保済み) を返す
pub fn preview_enabled() -> bool {
    let preview = preview();
    preview.initialized && preview.enabled
}

/// プレビューを利用できない状態にする
///
/// LVGL のタイマーが稼働中のため、ここではバッファーを解放しない。
/// 解放は UI の初期化に失敗したときに行う。
pub fn preview_mark_unavailable() {
    preview().enabled = false;
}

/// プレビュー用の RGB565 バッファーを書き込むために取得する
///
/// 書き込んだバッファーは [`preview_rgb_commit`] で LVGL タスクへ渡すか、
/// [`preview_rgb_discard`] で返すこと。
pub fn preview_rgb_acquire() -> *mut u8 {
    let mut preview = preview();
    if !preview.initialized || !preview.enabled || !preview.user_enabled {
        return core::ptr::null_mut();
    }
    let mut index: i32 = -1;
    for candidate in 0..PREVIEW_BUFFER_COUNT {
        if preview.rgb_states[candidate] == SLOT_FREE {
            index = candidate as i32;
            break;
        }
    }
    if index < 0 {
        // 空きが無いときは、まだ表示していない最も古いフレームを落として再利用する。
        // 表示中のバッファーは LVGL が読んでいるため再利用しない。
        let mut oldest_sequence = u32::MAX;
        for candidate in 0..PREVIEW_BUFFER_COUNT {
            if preview.rgb_states[candidate] == SLOT_PENDING
                && preview.rgb_sequences[candidate] < oldest_sequence
            {
                oldest_sequence = preview.rgb_sequences[candidate];
                index = candidate as i32;
            }
        }
    }
    if index >= 0 {
        preview.rgb_states[index as usize] = SLOT_WRITING;
        preview.rgb_buffers[index as usize]
    } else {
        core::ptr::null_mut()
    }
}

/// 書き込んだプレビュー用の RGB565 バッファーを LVGL タスクへ渡す
pub fn preview_rgb_commit(buffer: *mut u8) {
    if buffer.is_null() {
        return;
    }
    let mut preview = preview();
    for index in 0..PREVIEW_BUFFER_COUNT {
        if preview.rgb_buffers[index] == buffer && preview.rgb_states[index] == SLOT_WRITING {
            preview.rgb_states[index] = SLOT_PENDING;
            preview.rgb_sequences[index] = preview.next_sequence;
            preview.next_sequence = preview.next_sequence.wrapping_add(1);
            break;
        }
    }
}

/// 取得したプレビュー用の RGB565 バッファーを、表示せずに返す
pub fn preview_rgb_discard(buffer: *mut u8) {
    if buffer.is_null() {
        return;
    }
    let mut preview = preview();
    for index in 0..PREVIEW_BUFFER_COUNT {
        if preview.rgb_buffers[index] == buffer && preview.rgb_states[index] == SLOT_WRITING {
            preview.rgb_states[index] = SLOT_FREE;
            break;
        }
    }
}
