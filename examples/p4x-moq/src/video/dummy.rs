//! 生成した 8 色カラーバーをダミー映像として H.264 エンコーダーへ渡す

use core::ffi::{c_int, c_void};

use esp_idf_svc::sys;

use crate::ui;

use super::{
    PREVIEW_INTERVAL_FRAMES, VideoFrame, VideoPipeline, esp_err_name, finish_preview_frame,
};

/// esp_cache_msync のフラグ: CPU からメモリーへ書き戻す (esp_cache.h の BIT(2))
const ESP_CACHE_MSYNC_FLAG_DIR_C2M: c_int = 1 << 2;

// esp_h264 の examples/common/pattern_input と同じ BT.601 limited の 8 色カラーバー。
// エンコーダーが受け取る O_UYY_E_VYY 形式 (偶数行 u y y ...、奇数行 v y y ...) で書き、
// phase だけ横へずらして動きを作る。
const DUMMY_COLOR_BARS: [[[u8; 3]; 8]; 2] = [
    [
        [180, 128, 128],
        [162, 44, 142],
        [131, 156, 44],
        [112, 72, 58],
        [84, 184, 198],
        [65, 100, 212],
        [35, 212, 114],
        [16, 128, 128],
    ],
    [
        [16, 128, 128],
        [35, 212, 114],
        [65, 100, 212],
        [84, 184, 198],
        [112, 72, 58],
        [131, 156, 44],
        [162, 44, 142],
        [180, 128, 128],
    ],
];

pub(super) fn fill_dummy_yuv(buffer: *mut u8, width: u16, height: u16, phase: u16, palette: u8) {
    let yuv = &DUMMY_COLOR_BARS[(palette & 1) as usize];
    let bar_width = if width >= 8 { width / 8 } else { 1 };
    let line_bytes = width + (width >> 1);
    let slice =
        unsafe { core::slice::from_raw_parts_mut(buffer, line_bytes as usize * height as usize) };
    for y in 0..height {
        let line_start = y as usize * line_bytes as usize;
        let even_line = (y & 1) == 0;
        let mut x = 0u16;
        let mut offset = 0usize;
        while x < width {
            let bar = (((x + phase) / bar_width) & 7) as usize;
            let luma = yuv[bar][0];
            let chroma = if even_line { yuv[bar][1] } else { yuv[bar][2] };
            slice[line_start + offset] = chroma;
            slice[line_start + offset + 1] = luma;
            slice[line_start + offset + 2] = luma;
            offset += 3;
            x += 2;
        }
    }
}

/// ダミー映像の YUV420 バッファーを返す
pub(super) fn dummy_frame_buffer(pipeline: &mut VideoPipeline) -> (*mut u8, u32) {
    if let Some(scaler) = pipeline.scaler.as_mut() {
        let len = scaler.output_len() as u32;
        let ptr = scaler.output_mut().as_mut_ptr();
        return (ptr, len);
    }

    let needed = u32::from(pipeline.output_width) * u32::from(pipeline.output_height) * 3 / 2;
    if pipeline.dummy_buffer.is_null() || pipeline.dummy_capacity < needed {
        if !pipeline.dummy_buffer.is_null() {
            unsafe { sys::heap_caps_free(pipeline.dummy_buffer as *mut c_void) };
            pipeline.dummy_buffer = core::ptr::null_mut();
            pipeline.dummy_capacity = 0;
        }
        pipeline.dummy_buffer = unsafe {
            sys::heap_caps_aligned_alloc(
                64,
                needed as usize,
                sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT | sys::MALLOC_CAP_DMA,
            )
        } as *mut u8;
        if pipeline.dummy_buffer.is_null() {
            log::error!("dummy frame buffer allocation failed ({needed} bytes)");
            return (core::ptr::null_mut(), 0);
        }
        pipeline.dummy_capacity = needed;
    }
    (pipeline.dummy_buffer, pipeline.dummy_capacity)
}

pub(super) fn encode_dummy_frame(
    pipeline: &mut VideoPipeline,
    out_frame: &mut VideoFrame,
) -> Result<(), String> {
    let preview_slot = ui::preview_yuv_acquire();
    let (yuv, yuv_capacity) = if !preview_slot.is_null() {
        (
            preview_slot,
            u32::from(pipeline.output_width) * u32::from(pipeline.output_height) * 3 / 2,
        )
    } else {
        dummy_frame_buffer(pipeline)
    };
    if yuv.is_null() {
        return Err("dummy frame buffer is not available".to_owned());
    }

    let width = pipeline.output_width;
    let height = pipeline.output_height;
    let frame_length = u32::from(width) * u32::from(height) * 3 / 2;
    if frame_length > yuv_capacity {
        log::error!("dummy frame does not fit the buffer: {frame_length} > {yuv_capacity}");
        ui::preview_yuv_discard(preview_slot);
        return Err("dummy frame does not fit the buffer".to_owned());
    }

    fill_dummy_yuv(
        yuv,
        width,
        height,
        (pipeline.dummy_phase % u32::from(width)) as u16,
        ((pipeline.dummy_frame_index / 20) & 1) as u8,
    );
    pipeline.dummy_phase = (pipeline.dummy_phase + 8) % u32::from(width);
    pipeline.dummy_frame_index += 1;

    // CPU で書いた YUV を PPA と H.264 エンコーダーの DMA に読ませるため、キャッシュを書き戻す。
    let sync_error = unsafe {
        sys::esp_cache::esp_cache_msync(
            yuv as *mut c_void,
            frame_length as usize,
            ESP_CACHE_MSYNC_FLAG_DIR_C2M,
        )
    };
    if sync_error != sys::ESP_OK {
        log::warn!(
            "dummy frame cache writeback failed: {}",
            esp_err_name(sync_error)
        );
    }

    let input_slice = unsafe { core::slice::from_raw_parts(yuv, frame_length as usize) };
    let encode_start_us = unsafe { sys::esp_timer_get_time() };
    let encoded = pipeline.encoder.encode(input_slice);
    let encode_us = unsafe { sys::esp_timer_get_time() } - encode_start_us;

    match encoded {
        Ok(frame) => {
            out_frame.frame_type = frame.frame_type;
            out_frame.length = frame.data.len() as u32;
            out_frame.encode_us = encode_us as u32;
            out_frame.data = frame.data.as_ptr();
        }
        Err(error) => {
            log::error!("H.264 encode for the dummy source failed: {error}");
            ui::preview_yuv_discard(preview_slot);
            return Err(error.to_string());
        }
    }
    out_frame.capture_wait_us = 0;
    out_frame.drain_us = 0;
    out_frame.scale_us = 0;
    out_frame.preview_us = 0;
    out_frame.drained_frames = 0;

    finish_preview_frame(pipeline, preview_slot, out_frame);
    Ok(())
}

/// 配信停止中にダミー映像のプレビューだけを更新する
pub(super) fn preview_dummy_frame(pipeline: &mut VideoPipeline) -> Result<(), String> {
    let preview_slot = ui::preview_yuv_acquire();
    if preview_slot.is_null() {
        return Ok(());
    }
    let width = pipeline.output_width;
    let height = pipeline.output_height;
    let frame_length = u32::from(width) * u32::from(height) * 3 / 2;
    let preview_len = ui::PREVIEW_WIDTH * ui::PREVIEW_HEIGHT * 3 / 2;
    if frame_length > preview_len {
        ui::preview_yuv_discard(preview_slot);
        return Err("dummy frame does not fit the preview buffer".to_owned());
    }
    fill_dummy_yuv(
        preview_slot,
        width,
        height,
        (pipeline.dummy_phase % u32::from(width)) as u16,
        ((pipeline.dummy_frame_index / 20) & 1) as u8,
    );
    pipeline.dummy_phase = (pipeline.dummy_phase + 8) % u32::from(width);
    pipeline.dummy_frame_index += 1;
    let sync_error = unsafe {
        sys::esp_cache::esp_cache_msync(
            preview_slot as *mut c_void,
            frame_length as usize,
            ESP_CACHE_MSYNC_FLAG_DIR_C2M,
        )
    };
    if sync_error != sys::ESP_OK {
        log::warn!(
            "dummy preview cache writeback failed: {}",
            esp_err_name(sync_error)
        );
    }
    if pipeline.preview_frame_counter % PREVIEW_INTERVAL_FRAMES == 0 {
        ui::preview_yuv_commit(preview_slot);
    } else {
        ui::preview_yuv_discard(preview_slot);
    }
    pipeline.preview_frame_counter = pipeline.preview_frame_counter.wrapping_add(1);
    Ok(())
}
