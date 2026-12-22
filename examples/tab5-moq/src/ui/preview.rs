//! カメラのワーカーから LVGL タスクへプレビューの YUV420 バッファーを渡し、RGB565 に変換する

use super::*;

/// プレビューの YUV スロットの状態
pub(super) const SLOT_FREE: u8 = 0;
pub(super) const SLOT_WRITING: u8 = 1;
pub(super) const SLOT_PENDING: u8 = 2;
pub(super) const SLOT_READING: u8 = 3;

/// カメラのワーカーと LVGL タスクで YUV のバッファーを貸し借りする状態
pub(super) struct PreviewState {
    pub(super) rgb_buffers: [*mut u16; PREVIEW_BUFFER_COUNT],
    pub(super) yuv_buffers: [*mut u8; PREVIEW_BUFFER_COUNT],
    pub(super) yuv_states: [u8; PREVIEW_BUFFER_COUNT],
    pub(super) yuv_sequences: [u32; PREVIEW_BUFFER_COUNT],
    pub(super) next_sequence: u32,
    pub(super) displayed_index: i32,
    pub(super) convert_total_us: u32,
    pub(super) convert_count: u32,
    pub(super) render_total_us: u32,
    pub(super) render_count: u32,
    pub(super) enabled: bool,
    pub(super) user_enabled: bool,
    pub(super) initialized: bool,
}

unsafe impl Send for PreviewState {}

pub(super) static PREVIEW: Mutex<PreviewState> = Mutex::new(PreviewState {
    rgb_buffers: [core::ptr::null_mut(); PREVIEW_BUFFER_COUNT],
    yuv_buffers: [core::ptr::null_mut(); PREVIEW_BUFFER_COUNT],
    yuv_states: [SLOT_FREE; PREVIEW_BUFFER_COUNT],
    yuv_sequences: [0; PREVIEW_BUFFER_COUNT],
    next_sequence: 0,
    displayed_index: -1,
    convert_total_us: 0,
    convert_count: 0,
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

pub(super) fn clamp_preview_u8(value: i32) -> i32 {
    value.clamp(0, 255)
}

pub(super) fn pack_preview_rgb565(y: i32, r_offset: i32, g_offset: i32, b_offset: i32) -> u16 {
    let r = clamp_preview_u8((y + r_offset + 128) >> 8);
    let g = clamp_preview_u8((y + g_offset + 128) >> 8);
    let b = clamp_preview_u8((y + b_offset + 128) >> 8);
    ((((r as u16) & 0xF8) << 8) | (((g as u16) & 0xFC) << 3) | ((b as u16) >> 3)) as u16
}

/// O_UYY_E_VYY 形式の YUV420 を RGB565 へ変換する
pub(super) fn convert_preview_yuv_to_rgb565(
    dst: *mut u16,
    src: *const u8,
    width: u32,
    height: u32,
) {
    let line_bytes = width + (width >> 1);
    let dst_width = width / 2;
    let dst_height = height / 2;
    for y in 0..dst_height {
        let even = unsafe { src.add((y * 2 * line_bytes) as usize) };
        let odd = unsafe { even.add(line_bytes as usize) };
        let out = unsafe { dst.add((y * dst_width) as usize) };
        let mut even = even;
        let mut odd = odd;
        for x in 0..dst_width {
            let u = i32::from(unsafe { *even }) - 128;
            let v = i32::from(unsafe { *odd }) - 128;
            let r_offset = 409 * v;
            let g_offset = -100 * u - 208 * v;
            let b_offset = 516 * u;
            let y0 = 298 * (i32::from(unsafe { *even.add(1) }) - 16);
            unsafe { *out.add(x as usize) = pack_preview_rgb565(y0, r_offset, g_offset, b_offset) };
            even = unsafe { even.add(3) };
            odd = unsafe { odd.add(3) };
        }
    }
}

pub(super) unsafe extern "C" fn preview_timer_callback(_timer: *mut lv::lv_timer_t) {
    let camera_muted = get_camera_muted();

    let (yuv_index, _newest) = {
        let mut preview = preview();
        if !preview.user_enabled || camera_muted {
            for index in 0..PREVIEW_BUFFER_COUNT {
                if preview.yuv_states[index] == SLOT_PENDING {
                    preview.yuv_states[index] = SLOT_FREE;
                }
            }
            return;
        }
        let mut yuv_index: i32 = -1;
        let mut newest_sequence: u32 = 0;
        for index in 0..PREVIEW_BUFFER_COUNT {
            if preview.yuv_states[index] == SLOT_PENDING
                && (yuv_index < 0 || preview.yuv_sequences[index] > newest_sequence)
            {
                yuv_index = index as i32;
                newest_sequence = preview.yuv_sequences[index];
            }
        }
        if yuv_index >= 0 {
            preview.yuv_states[yuv_index as usize] = SLOT_READING;
        }
        (yuv_index, newest_sequence)
    };
    if yuv_index < 0 {
        return;
    }

    let (new_index, rgb_src, yuv_src, convert_us) = {
        let preview = preview();
        let new_index =
            (preview.displayed_index + 1).rem_euclid(PREVIEW_BUFFER_COUNT as i32) as usize;
        let rgb = preview.rgb_buffers[new_index];
        let yuv = preview.yuv_buffers[yuv_index as usize];
        drop(preview);
        let convert_start_us = unsafe { sys::esp_timer_get_time() };
        convert_preview_yuv_to_rgb565(rgb, yuv, PREVIEW_WIDTH, PREVIEW_HEIGHT);
        let convert_us = (unsafe { sys::esp_timer_get_time() } - convert_start_us) as u32;
        (new_index, rgb, yuv, convert_us)
    };
    let _ = yuv_src;

    {
        let mut preview = preview();
        preview.yuv_states[yuv_index as usize] = SLOT_FREE;
        preview.displayed_index = new_index as i32;
    }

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
    preview.convert_total_us = preview.convert_total_us.wrapping_add(convert_us);
    preview.convert_count = preview.convert_count.wrapping_add(1);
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
        if !preview.yuv_buffers[index].is_null() {
            unsafe { sys::heap_caps_free(preview.yuv_buffers[index] as *mut c_void) };
            preview.yuv_buffers[index] = core::ptr::null_mut();
        }
    }
    preview.enabled = false;
    for index in 0..PREVIEW_BUFFER_COUNT {
        preview.yuv_states[index] = SLOT_FREE;
        preview.yuv_sequences[index] = 0;
    }
    preview.next_sequence = 0;
    preview.displayed_index = -1;
}

/// プレビューが有効か (初期化済み・有効・ユーザー ON) を返す
pub fn preview_active() -> bool {
    let preview = preview();
    preview.initialized && preview.enabled && preview.user_enabled
}

/// プレビュー用の YUV420 バッファーを書き込むために取得する
pub fn preview_yuv_acquire() -> *mut u8 {
    let mut preview = preview();
    if !preview.initialized || !preview.enabled || !preview.user_enabled {
        return core::ptr::null_mut();
    }
    let mut index: i32 = -1;
    for candidate in 0..PREVIEW_BUFFER_COUNT {
        if preview.yuv_states[candidate] == SLOT_FREE {
            index = candidate as i32;
            break;
        }
    }
    if index < 0 {
        // 空きが無いときは、まだ表示していない最も古いフレームを落として再利用する。
        let mut oldest_sequence = u32::MAX;
        for candidate in 0..PREVIEW_BUFFER_COUNT {
            if preview.yuv_states[candidate] == SLOT_PENDING
                && preview.yuv_sequences[candidate] < oldest_sequence
            {
                oldest_sequence = preview.yuv_sequences[candidate];
                index = candidate as i32;
            }
        }
    }
    if index >= 0 {
        preview.yuv_states[index as usize] = SLOT_WRITING;
        preview.yuv_buffers[index as usize]
    } else {
        core::ptr::null_mut()
    }
}

/// 書き込んだプレビュー用の YUV420 バッファーを LVGL タスクへ渡す
pub fn preview_yuv_commit(buffer: *mut u8) {
    if buffer.is_null() {
        return;
    }
    let mut preview = preview();
    for index in 0..PREVIEW_BUFFER_COUNT {
        if preview.yuv_buffers[index] == buffer && preview.yuv_states[index] == SLOT_WRITING {
            preview.yuv_states[index] = SLOT_PENDING;
            preview.yuv_sequences[index] = preview.next_sequence;
            preview.next_sequence = preview.next_sequence.wrapping_add(1);
            break;
        }
    }
}

/// 取得したプレビュー用の YUV420 バッファーを、表示せずに返す
pub fn preview_yuv_discard(buffer: *mut u8) {
    if buffer.is_null() {
        return;
    }
    let mut preview = preview();
    for index in 0..PREVIEW_BUFFER_COUNT {
        if preview.yuv_buffers[index] == buffer && preview.yuv_states[index] == SLOT_WRITING {
            preview.yuv_states[index] = SLOT_FREE;
            break;
        }
    }
}
