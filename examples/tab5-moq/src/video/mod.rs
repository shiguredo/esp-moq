//! Tab5 の映像パイプライン (カメラ / ダミー映像 → PPA スケール → H.264、プレビューは PPA で RGB565 へ)
//!
//! カメラ入力は [`crate::camera`]、プレビューは [`crate::ui`] に任せ、
//! H.264 エンコードは esp-h264 クレートのラッパーを使う。
//! ここでは入力元の切り替え、PPA スケーリング、ダミー映像の生成、統計用の時間計測を扱う。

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

// プレビューの PPA 変換と LVGL の描画が PSRAM 帯域と CPU を使うため、2 フレームに
// 1 回に間引く。1 フレームごとにすると配信 fps を切るため、既定の 20 fps では
// 10 fps になる。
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
    /// プレビュー用の PPA 変換 (YUV420 → RGB565) に要した時間 (マイクロ秒)
    pub preview_us: u32,
    /// 捨てた古い V4L2 フレームの数
    pub drained_frames: u32,
}

/// 映像パイプラインの状態
struct VideoPipeline {
    output_width: u16,
    output_height: u16,
    /// PPA のクライアントとスケール出力バッファー (スケールなしのときは None)
    scaler: Option<Scaler>,
    /// プレビュー用の YUV420 → RGB565 の PPA クライアント (640x360 のときだけ使う)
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

/// 640x360 の YUV420 を PPA で 320x180 の RGB565 に変換し、LVGL タスクへ渡す
///
/// プレビューが無効・ミュート中・書き込み先の空きが無いときは何もしない。
/// プレビューの失敗は映像の配信に影響させないため、呼び出し側でログに留める。
fn submit_preview(pipeline: &mut VideoPipeline, yuv: &[u8]) -> Result<(), String> {
    if pipeline.preview_scaler.is_none() || !ui::preview_active() || ui::camera_muted() {
        return Ok(());
    }
    let counter = pipeline.preview_frame_counter;
    pipeline.preview_frame_counter = counter.wrapping_add(1);
    if !counter.is_multiple_of(PREVIEW_INTERVAL_FRAMES) {
        return Ok(());
    }
    let slot = ui::preview_rgb_acquire();
    if slot.is_null() {
        return Ok(());
    }
    let result = match pipeline.preview_scaler.as_ref() {
        Some(scaler) => {
            let output_len = scaler.output_len();
            let output = unsafe { core::slice::from_raw_parts_mut(slot as *mut u8, output_len) };
            scaler.scale_into(yuv, output)
        }
        None => unreachable!(),
    };
    match result {
        Ok(()) => {
            ui::preview_rgb_commit(slot);
            Ok(())
        }
        Err(error) => {
            ui::preview_rgb_discard(slot);
            Err(error.to_string())
        }
    }
}

/// カメラと H.264 ハードウェアエンコーダーを初期化してストリーミングを開始する
///
/// `experiments/tab5_moq_check` から使う調査用アプリ向けの既定設定。
#[expect(
    dead_code,
    reason = "experiments/tab5_moq_check が同じソースを #[path] で使う"
)]
pub fn init() -> Result<(), String> {
    let config = VideoConfig {
        fps: 30,
        bitrate: 2_000_000,
        gop: 30,
        qp_min: 20,
        qp_max: 38,
        width: WIDTH,
        height: HEIGHT,
    };
    init_with_config(&config)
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
        // プレビューは H.264 へ渡す 640x360 の YUV420 を入力にして、PPA の色変換と
        // 縮小で直接 320x180 の RGB565 を作る。CPU での YUV→RGB 変換は行わない。
        let preview_scaler_config = ScalerConfig {
            input_width: config.width,
            input_height: config.height,
            output_width: ui::PREVIEW_RGB_WIDTH as u16,
            output_height: ui::PREVIEW_RGB_HEIGHT as u16,
            output_format: OutputFormat::Rgb565,
            crop: None,
        };
        match Scaler::new(preview_scaler_config) {
            Ok(scaler) => pipeline.preview_scaler = Some(scaler),
            Err(error) => {
                // プレビューが作れなくても、カメラと H.264 の配信は続ける。
                log::warn!("preview PPA scaler initialization failed: {error}");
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
    let mut scaled = false;
    if let Some(scaler) = pipeline.scaler.as_mut() {
        let output_len = scaler.output_len();
        let scale_dst = scaler.output_mut().as_mut_ptr();
        let scale_start_us = unsafe { sys::esp_timer_get_time() };
        let input =
            unsafe { core::slice::from_raw_parts(camera_frame.data, camera_frame.length as usize) };
        let output = unsafe { core::slice::from_raw_parts_mut(scale_dst, output_len) };
        let result = scaler.scale_into(input, output);
        scale_us = (unsafe { sys::esp_timer_get_time() } - scale_start_us) as u32;
        if let Err(error) = result {
            let _ = camera::release_frame();
            return Err(error.to_string());
        }
        encoder_input = scale_dst;
        encoder_input_length = output_len as u32;
        scaled = true;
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

    // プレビューはエンコーダーへ入力を渡したあとに PPA で RGB565 へ変換する。描画は
    // LVGL タスクが行うので、エンコードや PPA スケールの周期を待たせない。
    // プレビューの失敗は配信の失敗にしない。
    let preview_start_us = unsafe { sys::esp_timer_get_time() };
    if scaled {
        let scaled_slice =
            unsafe { core::slice::from_raw_parts(encoder_input, encoder_input_length as usize) };
        if let Err(error) = submit_preview(pipeline, scaled_slice) {
            log::warn!("preview PPA conversion failed: {error}");
        }
    }
    out_frame.preview_us = (unsafe { sys::esp_timer_get_time() } - preview_start_us) as u32;

    if let Err(error) = camera::release_frame() {
        log::error!("failed to release the camera frame: {error}");
        return Err(error);
    }
    Ok(out_frame)
}

/// 配信停止中にカメラのプレビューだけを更新する
///
/// カメラから 1 フレーム取得し、PPA で 640x360 へ縮小してから、もう一度 PPA で
/// 320x180 の RGB565 に変換して LVGL タスクへ渡す。H.264 エンコードと送信は行わない。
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
    let (scaled_ptr, scaled_len) = {
        let scaler = match pipeline.scaler.as_mut() {
            Some(scaler) => scaler,
            None => {
                let _ = camera::release_frame();
                return Err("preview scaling is not available without the PPA scaler".to_owned());
            }
        };
        let output_len = scaler.output_len();
        let dst = scaler.output_mut().as_mut_ptr();
        let input =
            unsafe { core::slice::from_raw_parts(camera_frame.data, camera_frame.length as usize) };
        let output = unsafe { core::slice::from_raw_parts_mut(dst, output_len) };
        if let Err(error) = scaler.scale_into(input, output) {
            let _ = camera::release_frame();
            return Err(error.to_string());
        }
        (dst as *const u8, output_len)
    };
    let scaled_slice = unsafe { core::slice::from_raw_parts(scaled_ptr, scaled_len) };
    if let Err(error) = submit_preview(pipeline, scaled_slice) {
        let _ = camera::release_frame();
        return Err(error);
    }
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
