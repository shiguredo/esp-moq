//! ESP32-P4X-Function-EV-Board の 1024x600 横画面へ MOQT セッションの状態と統計、
//! カメラプレビューを
//! 表示する LVGL 9 の UI と、UI と各タスクの間の状態共有
//!
//! - [`theme`]: 色・寸法の定数
//! - [`state`]: 画面状態と統計の共有、公開 API
//! - [`widgets`]: widget へのポインターと作成ヘルパー
//! - [`screen`]: 画面レイアウトの構築
//! - [`controls`]: ボタンの表示更新とタップ処理
//! - [`stats`]: 統計カード・チャートの表示更新
//! - [`preview`]: プレビューの YUV→RGB565 変換とバッファーの受け渡し
//!
//! サブモジュールは `use super::*` でこのモジュールの再エクスポートを共有する。

pub(super) use core::ffi::c_void;
pub(super) use esp_idf_svc::sys;
pub(super) use esp_idf_svc::sys::bsp_p4x as bsp;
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
            log::warn!("p4x_ui_init called more than once");
            return Err("UI is already initialized".to_owned());
        }
        ui.init_started = true;
    }

    // プレビュー用の RGB565 と YUV420 のバッファーをそれぞれ 3 枚 PSRAM に確保する。
    let preview_buffer_bytes =
        PREVIEW_RGB_WIDTH as usize * PREVIEW_RGB_HEIGHT as usize * core::mem::size_of::<u16>();
    let preview_yuv_bytes = (PREVIEW_WIDTH * PREVIEW_HEIGHT * 3 / 2) as usize;
    let mut preview_buffers_ready = true;
    {
        let mut preview = preview();
        for index in 0..PREVIEW_BUFFER_COUNT {
            preview.rgb_buffers[index] = unsafe {
                sys::heap_caps_aligned_alloc(
                    PREVIEW_BUFFER_ALIGNMENT,
                    preview_buffer_bytes,
                    sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT,
                )
            } as *mut u16;
            preview.yuv_buffers[index] = unsafe {
                sys::heap_caps_aligned_alloc(
                    PREVIEW_BUFFER_ALIGNMENT,
                    preview_yuv_bytes,
                    sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT,
                )
            } as *mut u8;
            if preview.rgb_buffers[index].is_null() || preview.yuv_buffers[index].is_null() {
                preview_buffers_ready = false;
                break;
            }
        }
    }
    if !preview_buffers_ready {
        let internal_free = unsafe { sys::heap_caps_get_free_size(sys::MALLOC_CAP_INTERNAL) };
        let psram_free = unsafe { sys::heap_caps_get_free_size(sys::MALLOC_CAP_SPIRAM) };
        log::error!(
            "preview buffer allocation failed ({} + {} bytes x {}, alignment {}): internal free={}, PSRAM free={}; continuing without preview",
            preview_buffer_bytes,
            preview_yuv_bytes,
            PREVIEW_BUFFER_COUNT,
            PREVIEW_BUFFER_ALIGNMENT,
            internal_free,
            psram_free
        );
        release_preview_buffers();
    } else {
        let mut preview = preview();
        for index in 0..PREVIEW_BUFFER_COUNT {
            preview.yuv_states[index] = SLOT_FREE;
            preview.yuv_sequences[index] = 0;
        }
        preview.next_sequence = 0;
        preview.displayed_index = -1;
        preview.enabled = true;
    }

    // LVGL のタスクスタックは PSRAM に置く。描画バッファーは BSP 既定と同じく
    // 内部 DMA 可能 RAM に置く。PSRAM の描画バッファーと DMA2D の組み合わせでは、
    // 初回起動時に DMA2D のコールバックでクラッシュすることがあった。
    let mut display_config = bsp::bsp_display_cfg_t {
        lvgl_port_cfg: bsp::lvgl_port_cfg_t {
            // 音声・映像の送信と音声の送信タスクを優先するため、LVGL タスクは
            // セッションスレッド (既定の優先度 5) より低い優先度 4 にする。
            task_priority: 4,
            task_stack: 7168,
            task_affinity: -1,
            task_max_sleep_ms: 500,
            // LVGL タスクのスタックを PSRAM へ置き、内部 SRAM を空ける。
            task_stack_caps: sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT,
            timer_period_ms: 5,
        },
        buffer_size: bsp::BSP_LCD_H_RES * LVGL_DRAW_BUFFER_LINES,
        double_buffer: false,
        hw_cfg: bsp::bsp_display_config_t {
            hdmi_resolution: bsp::bsp_hdmi_resolution_t_BSP_HDMI_RES_NONE,
            ..Default::default()
        },
        ..Default::default()
    };
    // P4X の 7 インチ 1024x600 パネルはネイティブ横なので回転しない。
    // MIPI-DSI のレーン速度は BSP の既定値 (2 lane / 1 Gbps) を明示する。
    display_config.hw_cfg.dsi_bus.lane_bit_rate_mbps = bsp::BSP_LCD_MIPI_DSI_LANE_BITRATE_MBPS;
    display_config.flags.set_buff_dma(1);
    display_config.flags.set_buff_spiram(0);
    display_config.flags.set_sw_rotate(0);
    display_config.lvgl_port_cfg.task_stack = LVGL_TASK_STACK_SIZE;
    // LVGL の描画は CPU を使うため Core 1 に寄せ、カメラのワーカーと取り合わない
    // ようにする。タイマー周期も 10 ms にしてタスクの起床回数を抑える。
    display_config.lvgl_port_cfg.task_affinity = 1;
    display_config.lvgl_port_cfg.timer_period_ms = 10;

    let display = unsafe { bsp::bsp_display_start_with_config(&display_config) };
    if display.is_null() {
        log::error!("bsp_display_start_with_config failed");
        release_preview_buffers();
        return Err("bsp_display_start_with_config failed".to_owned());
    }
    // BSP の bindgen モジュールと lvgl のモジュールは別々に生成された不透明型を持つため、
    // 同じ実体を指すポインターとして読み替える。
    let display = display as *mut lv::lv_display_t;
    ui().display = display;

    if !unsafe { bsp::bsp_display_lock(0) } {
        log::error!("bsp_display_lock failed during initialization");
        release_preview_buffers();
        return Err("bsp_display_lock failed during initialization".to_owned());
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
        unsafe { bsp::bsp_display_unlock() };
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
    unsafe { bsp::bsp_display_unlock() };

    // P4X BSP は LEDC の PWM でバックライトを制御する。点灯は BSP の API を使う。
    let backlight_error = unsafe { bsp::bsp_display_backlight_on() };
    if backlight_error != sys::ESP_OK {
        log::error!("bsp_display_backlight_on failed: ESP error {backlight_error}");
        return Err("bsp_display_backlight_on failed".to_owned());
    }

    if preview().enabled {
        log::info!(
            "p4x_ui initialized: {}x{}, preview {}x{}",
            display_width,
            display_height,
            PREVIEW_RGB_WIDTH,
            PREVIEW_RGB_HEIGHT
        );
    } else {
        log::info!(
            "p4x_ui initialized: {}x{}, preview unavailable",
            display_width,
            display_height
        );
    }
    Ok(())
}
