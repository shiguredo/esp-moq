//! P4X の映像パイプライン (カメラ / ダミー映像 → PPA スケール → H.264、PPA で RGB565 プレビュー)
//!
//! カメラ入力は [`crate::camera`]、プレビューは [`crate::ui`] に任せ、
//! H.264 エンコードは esp-h264 クレートのラッパーを使う。
//! ここでは入力元の切り替え、PPA スケーリング、PPA によるプレビュー用の RGB565 変換、
//! ダミー映像の生成、統計用の時間計測を扱う。

use core::ffi::c_void;
use std::sync::Mutex;

use esp_driver_ppa::scaler::{CropRect, OutputFormat, Scaler, ScalerConfig};
use esp_h264::encoder::{Encoder, EncoderConfig, FrameType};
use esp_idf_svc::sys;

use crate::{camera, ui};
mod dummy;

use dummy::encode_dummy_frame;

pub const WIDTH: u16 = 1280;
/// 出力映像の高さ (スケールなし)
pub const HEIGHT: u16 = 720;
/// PPA で縮小するときの幅
pub const SCALED_WIDTH: u16 = 640;
/// PPA で縮小するときの高さ
pub const SCALED_HEIGHT: u16 = 360;
/// PPA で切り出す入力映像の幅。1280x720 の中央 1024x576 を使う
const PPA_CROP_WIDTH: u16 = 1024;
/// PPA で切り出す入力映像の高さ
const PPA_CROP_HEIGHT: u16 = 576;

// プレビューの描画が CPU と PSRAM 帯域を消費し、PPA の変換もカメラワーカーの
// 周期に載るため、2 フレームに 1 回 (10 fps) に間引く。1 フレームごと (20 fps) だと
// 配信が 15 fps を切る。
const PREVIEW_INTERVAL_FRAMES: u32 = 2;

/// 映像パイプラインの設定
#[derive(Clone, Copy)]
pub struct VideoConfig {
    /// 入力フレームレート
    pub fps: u8,
    /// 目標ビットレート (ビット毎秒)
    pub bitrate: u32,
    /// IDR フレーム間隔 (フレーム数)
    pub gop: u8,
    /// 最小 QP (0〜51)
    pub qp_min: u8,
    /// 最大 QP (qp_min 以上、51 以下)
    pub qp_max: u8,
    /// H.264 の出力幅 (1280 または 640)
    pub width: u16,
    /// H.264 の出力高さ (720 または 360)
    pub height: u16,
}

/// エンコード済みの 1 フレーム
///
/// `data` はコンポーネント内の再利用可能なバッファーを指す。
/// 次の `encode_one()` を呼ぶまでに読み終えること。
pub struct VideoFrame {
    /// フレームの種類
    pub frame_type: FrameType,
    /// H.264 ビットストリームの長さ (バイト)
    pub length: u32,
    /// 1 フレームのエンコードに要した時間 (マイクロ秒)
    pub encode_us: u32,
    /// H.264 ビットストリームへのポインター
    pub data: *const u8,
    /// カメラのフレームを待った時間 (マイクロ秒)
    pub capture_wait_us: u32,
    /// 古い V4L2 フレームを捨てるのに要した時間 (マイクロ秒)
    pub drain_us: u32,
    /// PPA スケーリングに要した時間 (マイクロ秒)
    pub scale_us: u32,
    /// プレビュー用の RGB565 変換に要した時間 (マイクロ秒)
    pub preview_us: u32,
    /// 捨てた古い V4L2 フレームの数
    pub drained_frames: u32,
}

/// 映像パイプラインの状態
struct VideoPipeline {
    output_width: u16,
    output_height: u16,
    /// H.264 用の PPA クライアントと YUV420 出力バッファー (スケールなしのときは None)
    scaler: Option<Scaler>,
    /// プレビュー用の PPA クライアントと RGB565 出力バッファー (プレビュー無効のときは None)
    preview_scaler: Option<Scaler>,
    /// プレビューの間引き用カウンター
    preview_frame_counter: u32,
    /// ダミー映像用バッファー (スケールなしのときだけ使う)
    dummy_buffer: *mut u8,
    /// ダミー映像用バッファーの長さ
    dummy_capacity: u32,
    /// ダミー映像のフレーム番号
    dummy_frame_index: u32,
    /// ダミー映像のカラーバーの横ずれ
    dummy_phase: u32,
    /// 現在の入力元
    source: ui::Source,
    /// H.264 ハードウェアエンコーダー
    encoder: Encoder,
}

// ハンドルとバッファーは初期化後、カメラワーカースレッドだけが使う。
unsafe impl Send for VideoPipeline {}

static PIPELINE: Mutex<Option<VideoPipeline>> = Mutex::new(None);

/// ESP-IDF のエラーコードを名前へ変換する
fn esp_err_name(error: sys::esp_err_t) -> String {
    let name = unsafe { sys::esp_err_to_name(error) };
    if name.is_null() {
        format!("ESP error {error}")
    } else {
        let name = unsafe { core::ffi::CStr::from_ptr(name) };
        format!("{} (ESP error {error})", name.to_string_lossy())
    }
}

/// YUV420 のフレームを PPA でプレビュー用の RGB565 へ変換し、LVGL タスクへ渡す
///
/// 間引きの対象外のフレームでは何もせず 0 を返す。PPA の変換に要した時間をマイクロ秒で返す。
/// プレビューの失敗は配信の失敗にしないため、ここでは警告だけを出す。
fn render_preview_from_yuv(
    preview_scaler: Option<&Scaler>,
    preview_frame_counter: &mut u32,
    yuv: *const u8,
    yuv_len: usize,
) -> u32 {
    let should_render = *preview_frame_counter % PREVIEW_INTERVAL_FRAMES == 0;
    *preview_frame_counter = preview_frame_counter.wrapping_add(1);
    if !should_render {
        return 0;
    }
    let Some(scaler) = preview_scaler else {
        return 0;
    };
    let slot = ui::preview_rgb_acquire();
    if slot.is_null() {
        return 0;
    }
    let start_us = unsafe { sys::esp_timer_get_time() };
    let input = unsafe { core::slice::from_raw_parts(yuv, yuv_len) };
    let output = unsafe { core::slice::from_raw_parts_mut(slot, scaler.output_len()) };
    match scaler.scale_into(input, output) {
        Ok(()) => ui::preview_rgb_commit(slot),
        Err(error) => {
            ui::preview_rgb_discard(slot);
            log::warn!("preview PPA scaling failed: {error}");
        }
    }
    (unsafe { sys::esp_timer_get_time() } - start_us) as u32
}

/// 指定した設定でカメラと H.264 ハードウェアエンコーダーを初期化してストリーミングを開始する
pub fn init_with_config(config: &VideoConfig) -> Result<(), String> {
    if config.fps == 0
        || config.bitrate == 0
        || config.gop == 0
        || config.qp_min > config.qp_max
        || config.qp_max > 51
        || config.width == 0
        || config.height == 0
    {
        return Err("invalid video configuration".to_owned());
    }
    let no_scale = config.width == WIDTH && config.height == HEIGHT;
    let scale_to_640x360 = config.width == SCALED_WIDTH && config.height == SCALED_HEIGHT;
    if !no_scale && !scale_to_640x360 {
        return Err("unsupported video size".to_owned());
    }
    {
        let guard = PIPELINE
            .lock()
            .map_err(|_| "video lock poisoned".to_owned())?;
        if guard.is_some() {
            return Err("video pipeline is already initialized".to_owned());
        }
    }

    camera::init()?;

    let encoder_config = EncoderConfig {
        fps: config.fps,
        bitrate: config.bitrate,
        gop: config.gop,
        qp_min: config.qp_min,
        qp_max: config.qp_max,
        width: config.width,
        height: config.height,
    };
    let encoder = match Encoder::new(&encoder_config) {
        Ok(encoder) => encoder,
        Err(error) => {
            log::error!("H.264 encoder initialization failed: {error}");
            let _ = camera::deinit();
            return Err(error.to_string());
        }
    };

    let mut pipeline = VideoPipeline {
        output_width: config.width,
        output_height: config.height,
        scaler: None,
        preview_scaler: None,
        preview_frame_counter: 0,
        dummy_buffer: core::ptr::null_mut(),
        dummy_capacity: 0,
        dummy_frame_index: 0,
        dummy_phase: 0,
        source: ui::get_source(),
        encoder,
    };

    if scale_to_640x360 {
        let scaler_config = ScalerConfig {
            input_width: WIDTH,
            input_height: HEIGHT,
            output_width: config.width,
            output_height: config.height,
            output_format: OutputFormat::Yuv420,
            // PPA の処理時間は入力ブロックの画素数に比例する。1280x720 全体を渡さず、
            // 中央 1024x576 を切り出して 0.625 倍で 640x360 に縮小する。
            crop: Some(CropRect {
                x: (WIDTH - PPA_CROP_WIDTH) / 2,
                y: (HEIGHT - PPA_CROP_HEIGHT) / 2,
                width: PPA_CROP_WIDTH,
                height: PPA_CROP_HEIGHT,
            }),
        };
        match Scaler::new(scaler_config) {
            Ok(scaler) => pipeline.scaler = Some(scaler),
            Err(error) => {
                drop(pipeline);
                let _ = camera::deinit();
                return Err(error.to_string());
            }
        }
    }

    // プレビューは H.264 用の出力とは別に、入力の YUV420 から RGB565 を直接作る。
    // 1280x720 の H.264 出力では PPA のスケーラーを作らないが、プレビュー用の PPA は
    // 必要になるため、出力解像度と関係なくプレビューが有効なら用意する。
    if ui::preview_enabled() {
        let preview_scaler_config = ScalerConfig {
            input_width: config.width,
            input_height: config.height,
            output_width: ui::PREVIEW_RGB_WIDTH as u16,
            output_height: ui::PREVIEW_RGB_HEIGHT as u16,
            output_format: OutputFormat::Rgb565,
            // 1280x720 のときは H.264 と同じく中央の 1024x576 を切り出して縮小する。
            // 640x360 のときは入力全体が 16:9 なので crop しない。
            crop: if no_scale {
                Some(CropRect {
                    x: (WIDTH - PPA_CROP_WIDTH) / 2,
                    y: (HEIGHT - PPA_CROP_HEIGHT) / 2,
                    width: PPA_CROP_WIDTH,
                    height: PPA_CROP_HEIGHT,
                })
            } else {
                None
            },
        };
        match Scaler::new(preview_scaler_config) {
            Ok(scaler) => pipeline.preview_scaler = Some(scaler),
            Err(error) => {
                log::warn!(
                    "preview PPA initialization failed: {error}; continuing without preview"
                );
                ui::preview_mark_unavailable();
            }
        }
    }

    *PIPELINE
        .lock()
        .map_err(|_| "video lock poisoned".to_owned())? = Some(pipeline);
    Ok(())
}

/// カメラ (またはダミー映像) から 1 フレーム取得して H.264 ハードウェアエンコーダーへ渡す
pub fn encode_one() -> Result<VideoFrame, String> {
    let mut guard = PIPELINE
        .lock()
        .map_err(|_| "video lock poisoned".to_owned())?;
    let pipeline = guard
        .as_mut()
        .ok_or_else(|| "video pipeline is not initialized".to_owned())?;

    let requested_source = ui::get_source();
    if requested_source != pipeline.source {
        pipeline.source = requested_source;
        log::info!(
            "video source switched to {}",
            if pipeline.source == ui::SOURCE_DUMMY {
                "dummy"
            } else {
                "camera"
            }
        );
        // 入力元が変わると参照ピクチャーが変わるため、次のフレームを IDR にする。
        if let Err(error) = pipeline.encoder.force_idr() {
            log::warn!("failed to force an IDR on the video source switch: {error}");
        }
    }
    if pipeline.source == ui::SOURCE_DUMMY {
        let mut frame = zeroed_frame();
        encode_dummy_frame(pipeline, &mut frame)?;
        return Ok(frame);
    }

    let camera_frame = camera::read_frame()?;

    let mut encoder_input = camera_frame.data;
    let mut encoder_input_length = camera_frame.length;
    let mut scale_us = 0u32;
    if let Some(scaler) = pipeline.scaler.as_mut() {
        let output_len = scaler.output_len();
        let dst_ptr = scaler.output_mut().as_mut_ptr();
        let scale_start_us = unsafe { sys::esp_timer_get_time() };
        let input =
            unsafe { core::slice::from_raw_parts(camera_frame.data, camera_frame.length as usize) };
        let output = unsafe { core::slice::from_raw_parts_mut(dst_ptr, output_len) };
        let result = scaler.scale_into(input, output);
        scale_us = (unsafe { sys::esp_timer_get_time() } - scale_start_us) as u32;
        if let Err(error) = result {
            let _ = camera::release_frame();
            return Err(error.to_string());
        }
        encoder_input = dst_ptr;
        encoder_input_length = output_len as u32;
    }

    let encoder_input_slice =
        unsafe { core::slice::from_raw_parts(encoder_input, encoder_input_length as usize) };
    let encode_start_us = unsafe { sys::esp_timer_get_time() };
    let encoded = pipeline.encoder.encode(encoder_input_slice);
    let encode_us = unsafe { sys::esp_timer_get_time() } - encode_start_us;

    let mut out_frame = zeroed_frame();
    match encoded {
        Ok(frame) => {
            out_frame.frame_type = frame.frame_type;
            out_frame.length = frame.data.len() as u32;
            out_frame.encode_us = encode_us as u32;
            out_frame.data = frame.data.as_ptr();
        }
        Err(error) => {
            log::error!("H.264 encode failed: {error}");
            let _ = camera::release_frame();
            return Err(error.to_string());
        }
    }
    out_frame.capture_wait_us = camera_frame.capture_wait_us;
    out_frame.drain_us = camera_frame.drain_us;
    out_frame.scale_us = scale_us;
    out_frame.drained_frames = camera_frame.drained_frames;

    // プレビューはエンコーダーへ入力を渡したあとに、PPA で RGB565 へ変換して UI へ渡す。
    // 描画は LVGL タスクが行うので、エンコードの周期を待たせない。
    // プレビューの失敗は配信の失敗にしない。
    out_frame.preview_us = render_preview_from_yuv(
        pipeline.preview_scaler.as_ref(),
        &mut pipeline.preview_frame_counter,
        encoder_input,
        encoder_input_length as usize,
    );

    if let Err(error) = camera::release_frame() {
        log::error!("failed to release the camera frame: {error}");
        return Err(error);
    }
    Ok(out_frame)
}

/// 配信停止中にカメラのプレビューだけを更新する
///
/// カメラから 1 フレーム取得し、PPA で 320x180 の RGB565 へ変換して
/// プレビュー用のバッファーへ渡す。H.264 エンコードと送信は行わない。
pub fn preview_one() -> Result<(), String> {
    let mut guard = PIPELINE
        .lock()
        .map_err(|_| "video lock poisoned".to_owned())?;
    let pipeline = guard
        .as_mut()
        .ok_or_else(|| "video pipeline is not initialized".to_owned())?;
    if pipeline.source == ui::SOURCE_DUMMY {
        return dummy::preview_dummy_frame(pipeline);
    }
    let camera_frame = camera::read_frame()?;
    // 間引きの対象外なら、カメラのフレームを読んだだけで返す。
    if pipeline.preview_frame_counter % PREVIEW_INTERVAL_FRAMES != 0 {
        pipeline.preview_frame_counter = pipeline.preview_frame_counter.wrapping_add(1);
        if let Err(error) = camera::release_frame() {
            return Err(error);
        }
        return Ok(());
    }
    // 640x360 の H.264 設定では、まず H.264 用の PPA で 640x360 の YUV420 を作る。
    // 1280x720 の設定ではカメラのフレームをそのままプレビュー用の PPA へ渡す。
    let (yuv_ptr, yuv_len) = if let Some(scaler) = pipeline.scaler.as_mut() {
        let output_len = scaler.output_len();
        let dst_ptr = scaler.output_mut().as_mut_ptr();
        let input =
            unsafe { core::slice::from_raw_parts(camera_frame.data, camera_frame.length as usize) };
        let output = unsafe { core::slice::from_raw_parts_mut(dst_ptr, output_len) };
        if let Err(error) = scaler.scale_into(input, output) {
            let _ = camera::release_frame();
            return Err(error.to_string());
        }
        (dst_ptr as *const u8, output_len)
    } else {
        (camera_frame.data, camera_frame.length as usize)
    };
    let _ = render_preview_from_yuv(
        pipeline.preview_scaler.as_ref(),
        &mut pipeline.preview_frame_counter,
        yuv_ptr,
        yuv_len,
    );
    if let Err(error) = camera::release_frame() {
        return Err(error);
    }
    Ok(())
}

/// 未初期化の `VideoFrame` を作る
fn zeroed_frame() -> VideoFrame {
    VideoFrame {
        frame_type: FrameType::Invalid,
        length: 0,
        encode_us: 0,
        data: core::ptr::null(),
        capture_wait_us: 0,
        drain_us: 0,
        scale_us: 0,
        preview_us: 0,
        drained_frames: 0,
    }
}

/// カメラと H.264 エンコーダーを停止する
pub fn deinit() -> Result<(), String> {
    let mut guard = PIPELINE
        .lock()
        .map_err(|_| "video lock poisoned".to_owned())?;
    if let Some(pipeline) = guard.as_mut() {
        let _ = camera::deinit();
        if !pipeline.dummy_buffer.is_null() {
            unsafe { sys::heap_caps_free(pipeline.dummy_buffer as *mut c_void) };
            pipeline.dummy_buffer = core::ptr::null_mut();
            pipeline.dummy_capacity = 0;
        }
    }
    *guard = None;
    Ok(())
}

/// 次にエンコードするフレームを IDR フレームにする
pub fn force_idr() -> Result<(), String> {
    let mut guard = PIPELINE
        .lock()
        .map_err(|_| "video lock poisoned".to_owned())?;
    let pipeline = guard
        .as_mut()
        .ok_or_else(|| "video pipeline is not initialized".to_owned())?;
    pipeline
        .encoder
        .force_idr()
        .map_err(|error| error.to_string())
}

/// 実行中の H.264 エンコーダーの目標ビットレートを変更する
pub fn set_bitrate(bitrate: u32) -> Result<(), String> {
    let mut guard = PIPELINE
        .lock()
        .map_err(|_| "video lock poisoned".to_owned())?;
    let pipeline = guard
        .as_mut()
        .ok_or_else(|| "video pipeline is not initialized".to_owned())?;
    pipeline
        .encoder
        .set_bitrate(bitrate)
        .map_err(|error| error.to_string())
}
