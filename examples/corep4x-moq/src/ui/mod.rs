//! M5Stack CoreP4X の 480x480 縦画面へ MOQT セッションの状態と統計、USB カメラの
//! プレビューを表示する LVGL 9 の UI と、UI と各タスクの間の状態共有
//!
//! - [`theme`][]: 色・寸法の定数
//! - [`state`][]: 画面状態と統計の共有、公開 API
//! - [`widgets`][]: widget へのポインターと作成ヘルパー
//! - [`screen`][]: 画面レイアウトの構築
//! - [`controls`][]: ボタンの表示更新とタップ処理
//! - [`stats`][]: 統計カード・チャートの表示更新
//! - [`preview`][]: プレビューの RGB565 バッファーの受け渡し
//!
//! サブモジュールは `use super::*` でこのモジュールの再エクスポートを共有する。

pub(super) use core::ffi::c_void;
pub(super) use esp_idf_svc::sys;
pub(super) use esp_idf_svc::sys::corep4x_bsp as bsp;
pub(super) use esp_idf_svc::sys::corep4x_camera as camera;
pub(super) use esp_idf_svc::sys::lvgl as lv;
pub(super) use std::ffi::CString;
pub(super) use std::sync::atomic::{AtomicI32, Ordering};
pub(super) use std::sync::{Mutex, MutexGuard};

mod cat_modal;
mod controls;
mod preview;
mod screen;
mod state;
mod stats;
mod theme;
mod widgets;

use cat_modal::*;
use controls::*;
pub(super) use preview::*;
use screen::*;
pub(super) use state::*;
use stats::*;
pub(super) use theme::*;
use widgets::*;

/// LVGL UI を初期化する。失敗しても配信は続けられるよう、呼び出し側は警告に留める。
pub fn init(moqt_uri: &str, namespace: &str) -> Result<(), String> {
    set_endpoint(moqt_uri, namespace);
    prepare_cat_content(moqt_uri);
    {
        let mut ui = ui();
        if ui.init_started {
            log::warn!("corep4x_ui_init called more than once");
            return Err("UI is already initialized".to_owned());
        }
        ui.init_started = true;
    }

    // プレビュー用の RGB565 バッファーを 3 枚 PSRAM に確保する。YUV420 は
    // カメラのワーカーが H.264 エンコーダーへ渡すバッファーをそのまま PPA で
    // 変換するため、プレビュー専用の YUV420 バッファーは持たない。
    let preview_buffer_bytes =
        PREVIEW_RGB_WIDTH as usize * PREVIEW_RGB_HEIGHT as usize * core::mem::size_of::<u16>();
    let mut preview_buffers_ready = true;
    {
        let mut preview = preview();
        for buffer in preview.rgb_buffers.iter_mut() {
            *buffer = unsafe {
                sys::heap_caps_aligned_alloc(
                    PREVIEW_BUFFER_ALIGNMENT,
                    preview_buffer_bytes,
                    sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT,
                )
            } as *mut u16;
            if (*buffer).is_null() {
                preview_buffers_ready = false;
                break;
            }
        }
    }
    if !preview_buffers_ready {
        let internal_free = unsafe { sys::heap_caps_get_free_size(sys::MALLOC_CAP_INTERNAL) };
        let psram_free = unsafe { sys::heap_caps_get_free_size(sys::MALLOC_CAP_SPIRAM) };
        log::error!(
            "preview buffer allocation failed ({} bytes x {}, alignment {}): internal free={}, PSRAM free={}; continuing without preview",
            preview_buffer_bytes,
            PREVIEW_BUFFER_COUNT,
            PREVIEW_BUFFER_ALIGNMENT,
            internal_free,
            psram_free
        );
        release_preview_buffers();
    } else {
        let mut preview = preview();
        let PreviewState {
            rgb_states,
            rgb_sequences,
            ..
        } = &mut *preview;
        for (state, sequence) in rgb_states.iter_mut().zip(rgb_sequences.iter_mut()) {
            *state = SLOT_FREE;
            *sequence = 0;
        }
        preview.next_sequence = 0;
        preview.displayed_index = -1;
        preview.enabled = true;
    }

    // CoreP4X BSP が MIPI-DSI の ST7102 と CST3530 を初期化し、LVGL のディスプレイを
    // 登録する。LVGL の描画バッファーは PSRAM、タスクスタックも PSRAM に置く。
    let mut display_ptr: *mut c_void = core::ptr::null_mut();
    let display_error = unsafe { bsp::corep4x_bsp_display_start(&mut display_ptr) };
    if display_error != sys::ESP_OK {
        log::error!("corep4x_bsp_display_start failed: ESP error {display_error}");
        release_preview_buffers();
        return Err(format!(
            "corep4x_bsp_display_start failed: ESP error {display_error}"
        ));
    }
    let display = display_ptr as *mut lv::lv_display_t;
    ui().display = display;

    if !unsafe { bsp::corep4x_bsp_display_lock(0) } {
        log::error!("corep4x_bsp_display_lock failed during initialization");
        release_preview_buffers();
        return Err("corep4x_bsp_display_lock failed during initialization".to_owned());
    }

    let display_width = unsafe { lv::lv_display_get_horizontal_resolution(display) };
    let display_height = unsafe { lv::lv_display_get_vertical_resolution(display) };

    let screen = unsafe { lv::lv_display_get_screen_active(display) };
    unsafe { build_screen(screen) };

    let update_timer = unsafe {
        lv::lv_timer_create(
            Some(update_timer_callback),
            UPDATE_PERIOD_MS,
            core::ptr::null_mut(),
        )
    };
    if update_timer.is_null() {
        log::error!("lv_timer_create failed");
        unsafe { bsp::corep4x_bsp_display_unlock() };
        release_preview_buffers();
        return Err("lv_timer_create failed".to_owned());
    }
    ui().update_timer = update_timer;
    let preview_timer = unsafe {
        lv::lv_timer_create(
            Some(preview_timer_callback),
            PREVIEW_PERIOD_MS,
            core::ptr::null_mut(),
        )
    };
    if preview_timer.is_null() {
        log::warn!("preview timer creation failed; preview will not be displayed");
    }
    ui().preview_timer = preview_timer;

    // 最初のフレームをここで描き切ってからバックライトを点ける。
    unsafe { lv::lv_refr_now(display) };

    ui().initialized = true;
    preview().initialized = true;
    unsafe { bsp::corep4x_bsp_display_unlock() };

    let backlight_error = unsafe { bsp::corep4x_bsp_backlight_set(100) };
    if backlight_error != sys::ESP_OK {
        log::error!("corep4x_bsp_backlight_set failed: ESP error {backlight_error}");
        return Err("corep4x_bsp_backlight_set failed".to_owned());
    }

    if preview().enabled {
        log::info!(
            "corep4x_ui initialized: {}x{}, preview {}x{}",
            display_width,
            display_height,
            PREVIEW_RGB_WIDTH,
            PREVIEW_RGB_HEIGHT
        );
    } else {
        log::info!(
            "corep4x_ui initialized: {}x{}, preview unavailable",
            display_width,
            display_height
        );
    }
    Ok(())
}
