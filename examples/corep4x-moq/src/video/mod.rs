//! CoreP4X の映像パイプライン (USB UVC MJPEG → ハードウェア JPEG デコード → H.264 → PPA プレビュー)
//!
//! USB カメラの MJPEG フレームは esp-usb-cam クレートが JPEG デコーダーで
//! YUV420 (O_UYY_E_VYY) に変換し、最新フレームを保持する。ここではそのフレームを
//! H.264 ハードウェアエンコーダーへ渡し、プレビューは PPA で RGB565 に変換して
//! UI へ渡す。

use core::ffi::c_void;
use std::sync::Mutex;
use std::time::Duration;

use esp_driver_ppa::scaler::{OutputFormat, Scaler, ScalerConfig};
use esp_h264::encoder::{Encoder, EncoderConfig, FrameType};
use esp_idf_svc::sys;
use esp_usb_cam as camera;

use crate::ui;

/// USB カメラの MJPEG をデコードした後の幅
pub const WIDTH: u16 = 640;
/// USB カメラの MJPEG をデコードした後の高さ
pub const HEIGHT: u16 = 480;
/// PPA の変換と LVGL の描画が周期と PSRAM 帯域を消費するため、2 フレームに 1 回に
/// 間引く。既定の 20 fps では 10 fps のプレビュー更新になる。
const PREVIEW_INTERVAL_FRAMES: u32 = 2;
/// esp_cache_msync のフラグ: CPU からメモリーへ書き戻す (esp_cache.h の BIT(2))
const ESP_CACHE_MSYNC_FLAG_DIR_C2M: i32 = 1 << 2;
/// 1 フレームの YUV420 のバイト数
const FRAME_BYTES: usize = WIDTH as usize * HEIGHT as usize * 3 / 2;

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
    /// H.264 の出力幅 (640)
    pub width: u16,
    /// H.264 の出力高さ (480)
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
    /// USB カメラのフレームを待った時間 (マイクロ秒)
    pub capture_wait_us: u32,
    /// 古いフレームを捨てるのに要した時間 (マイクロ秒、UVC では使わない)
    pub drain_us: u32,
    /// スケーリングに要した時間 (マイクロ秒、UVC では使わない)
    pub scale_us: u32,
    /// プレビューの PPA 変換に要した時間 (マイクロ秒)
    pub preview_us: u32,
    /// 捨てた古いフレームの数 (UVC では使わない)
    pub drained_frames: u32,
}

/// 映像パイプラインの状態
struct VideoPipeline {
    /// プレビューの間引き用カウンター
    preview_frame_counter: u32,
    /// USB カメラからコピーした YUV420 を置くバッファー
    frame_buffer: *mut u8,
    /// バッファーの長さ
    frame_capacity: u32,
    /// H.264 ハードウェアエンコーダー
    encoder: Encoder,
    /// プレビューの YUV420 を RGB565 へ変換する PPA スケーラー
    preview_scaler: Option<Scaler>,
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

/// プレビューを PPA で RGB565 に変換し、間引きに従って UI へ渡す
///
/// 変換に要した時間を返す。プレビューが無効・ミュート中・間引き対象外のときは 0 を返す。
/// プレビューの失敗は映像の配信に影響させないため、ログに留める。
fn submit_preview(pipeline: &mut VideoPipeline, yuv: &[u8]) -> u32 {
    if pipeline.preview_scaler.is_none() || !ui::preview_active() || ui::camera_muted() {
        return 0;
    }
    let counter = pipeline.preview_frame_counter;
    pipeline.preview_frame_counter = counter.wrapping_add(1);
    if !counter.is_multiple_of(PREVIEW_INTERVAL_FRAMES) {
        return 0;
    }
    let slot = ui::preview_rgb_acquire();
    if slot.is_null() {
        return 0;
    }
    let result = match pipeline.preview_scaler.as_ref() {
        Some(scaler) => {
            let output_len = scaler.output_len();
            let output = unsafe { core::slice::from_raw_parts_mut(slot as *mut u8, output_len) };
            let started_us = unsafe { sys::esp_timer_get_time() };
            let result = scaler.scale_into(yuv, output);
            let elapsed_us = (unsafe { sys::esp_timer_get_time() } - started_us) as u32;
            ui::preview_record_convert_us(elapsed_us);
            (result, elapsed_us)
        }
        None => unreachable!(),
    };
    match result {
        (Ok(()), elapsed_us) => {
            ui::preview_rgb_commit(slot);
            elapsed_us
        }
        (Err(error), _) => {
            ui::preview_rgb_discard(slot);
            log::warn!("preview PPA conversion failed: {error}");
            0
        }
    }
}

/// USB カメラを起動し、MJPEG のデコードが始まるのを待って H.264 エンコーダーを初期化する
pub fn init_with_config(config: &VideoConfig) -> Result<(), String> {
    if config.fps == 0
        || config.bitrate == 0
        || config.gop == 0
        || config.qp_min > config.qp_max
        || config.qp_max > 51
    {
        return Err("invalid video configuration".to_owned());
    }
    if config.width != WIDTH || config.height != HEIGHT {
        return Err(format!(
            "unsupported video size: {}x{} (CoreP4X uses {WIDTH}x{HEIGHT})",
            config.width, config.height
        ));
    }
    {
        let guard = PIPELINE
            .lock()
            .map_err(|_| "video lock poisoned".to_owned())?;
        if guard.is_some() {
            return Err("video pipeline is already initialized".to_owned());
        }
    }

    // USB Host と UVC ドライバーを起動する。カメラが接続されるまで待つ。
    let start_config = camera::Config {
        width: WIDTH as u32,
        height: HEIGHT as u32,
        usb_host_power_cycle: Some(sys::corep4x_bsp::corep4x_bsp_usb_host_power_cycle),
    };
    if let Err(error) = camera::start(&start_config) {
        return Err(format!("USB camera initialization failed: {error}"));
    }
    let info = match camera::wait_ready(Duration::from_secs(20)) {
        Ok(info) => info,
        Err(error) => {
            return Err(format!(
                "USB UVC camera did not become ready within 20 seconds: {error}"
            ));
        }
    };
    log::info!(
        "USB UVC camera ready: {}x{} MJPEG decoded to YUV420, camera_fps={}",
        info.width,
        info.height,
        info.fps
    );
    match camera::get_autofocus() {
        Ok(autofocus) => {
            ui::set_autofocus_enabled(autofocus);
            log::info!(
                "autofocus current={}",
                if autofocus { "enabled" } else { "disabled" }
            );
        }
        Err(error) => log::warn!("failed to read autofocus state: {error}"),
    }

    let encoder_config = EncoderConfig {
        fps: config.fps,
        bitrate: config.bitrate,
        gop: config.gop,
        qp_min: config.qp_min,
        qp_max: config.qp_max,
        width: config.width,
        height: config.height,
    };
    let encoder = Encoder::new(&encoder_config)
        .map_err(|error| format!("H.264 encoder initialization failed: {error}"))?;

    let frame_buffer = unsafe {
        sys::heap_caps_aligned_alloc(
            64,
            FRAME_BYTES,
            sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT | sys::MALLOC_CAP_DMA,
        )
    } as *mut u8;
    if frame_buffer.is_null() {
        return Err(format!(
            "failed to allocate the USB camera frame buffer ({FRAME_BYTES} bytes)"
        ));
    }

    // プレビューは PPA で 640x480 の YUV420 を 320x240 の RGB565 に変換する。
    // 液晶なしの構成ではプレビューしないため、スケーラーも作らない。
    let preview_scaler = if ui::preview_active() {
        let config = ScalerConfig {
            input_width: WIDTH,
            input_height: HEIGHT,
            output_width: crate::ui::PREVIEW_RGB_WIDTH as u16,
            output_height: crate::ui::PREVIEW_RGB_HEIGHT as u16,
            output_format: OutputFormat::Rgb565,
            crop: None,
        };
        match Scaler::new(config) {
            Ok(scaler) => Some(scaler),
            Err(error) => {
                log::warn!("preview PPA scaler initialization failed: {error}");
                None
            }
        }
    } else {
        None
    };

    let pipeline = VideoPipeline {
        preview_frame_counter: 0,
        frame_buffer,
        frame_capacity: FRAME_BYTES as u32,
        encoder,
        preview_scaler,
    };
    *PIPELINE
        .lock()
        .map_err(|_| "video lock poisoned".to_owned())? = Some(pipeline);
    Ok(())
}

/// USB カメラが接続されていて、ストリームを開始しているかを返す
///
/// 切断イベントを受けた時点で false になり、カメラを再接続してストリームを
/// 開始すると再び true になる。
pub fn camera_connected() -> bool {
    camera::is_connected()
}

/// USB カメラから 1 フレーム取得して H.264 ハードウェアエンコーダーへ渡す
///
/// カメラは接続されているが、この呼び出しの待ち時間内にフレームが届かなかった
/// 場合は `Ok(None)` を返す。呼び出し側は次の周期で再試行すること。
/// カメラが切断されている場合は `Err` を返す。
pub fn encode_one() -> Result<Option<VideoFrame>, String> {
    if !camera_connected() {
        return Err("USB camera is disconnected".to_owned());
    }
    let mut guard = PIPELINE
        .lock()
        .map_err(|_| "video lock poisoned".to_owned())?;
    let pipeline = guard
        .as_mut()
        .ok_or_else(|| "video pipeline is not initialized".to_owned())?;

    // カメラのフレームは常に H.264 エンコーダー用のバッファーへ取得し、プレビューは
    // その同じ YUV420 を PPA で RGB565 に変換する。プレビュー専用のコピーは作らない。
    let target = pipeline.frame_buffer;
    if target.is_null() {
        return Err("video frame buffer is not available".to_owned());
    }

    let read_start_us = unsafe { sys::esp_timer_get_time() };
    let target_slice =
        unsafe { core::slice::from_raw_parts_mut(target, pipeline.frame_capacity as usize) };
    let frame_length = camera::read_frame(target_slice, Duration::from_millis(200));
    let capture_wait_us = (unsafe { sys::esp_timer_get_time() } - read_start_us) as u32;
    let Some(frame_length) = frame_length else {
        // 読み取り待ちの間に切断された場合だけエラーにする。接続されたまま
        // フレームが届いていないだけなら、呼び出し側に次の周期を待たせる。
        if !camera_connected() {
            return Err("USB camera is disconnected".to_owned());
        }
        return Ok(None);
    };
    let frame_length = frame_length as u32;
    if frame_length as usize != FRAME_BYTES {
        return Err(format!(
            "unexpected USB camera frame length: {frame_length} (expected {FRAME_BYTES})"
        ));
    }

    // CPU でコピーした YUV を H.264 エンコーダーの DMA に読ませるため、キャッシュを書き戻す。
    let sync_error = unsafe {
        sys::esp_cache::esp_cache_msync(
            target as *mut c_void,
            FRAME_BYTES,
            ESP_CACHE_MSYNC_FLAG_DIR_C2M,
        )
    };
    if sync_error != sys::ESP_OK {
        log::warn!(
            "USB camera frame cache writeback failed: {}",
            esp_err_name(sync_error)
        );
    }

    let input_slice = unsafe { core::slice::from_raw_parts(target, FRAME_BYTES) };
    let encode_start_us = unsafe { sys::esp_timer_get_time() };
    let encoded = pipeline.encoder.encode(input_slice);
    let encode_us = (unsafe { sys::esp_timer_get_time() } - encode_start_us) as u32;

    let mut out_frame = zeroed_frame();
    match encoded {
        Ok(frame) => {
            out_frame.frame_type = frame.frame_type;
            out_frame.length = frame.data.len() as u32;
            out_frame.encode_us = encode_us;
            out_frame.data = frame.data.as_ptr();
        }
        Err(error) => {
            log::error!("H.264 encode failed: {error}");
            return Err(error.to_string());
        }
    }
    out_frame.capture_wait_us = capture_wait_us;
    out_frame.drain_us = 0;
    out_frame.scale_us = 0;
    out_frame.drained_frames = 0;

    // エンコードが終わった YUV420 をそのままプレビュー変換へ渡す。
    out_frame.preview_us = submit_preview(pipeline, input_slice);
    Ok(Some(out_frame))
}

/// 配信停止中に USB カメラーのプレビューだけを更新する
pub fn preview_one() -> Result<(), String> {
    if !camera_connected() {
        // カメラが切断されているときは、プレビュー用のフレームを待たずに戻る。
        return Ok(());
    }
    let mut guard = PIPELINE
        .lock()
        .map_err(|_| "video lock poisoned".to_owned())?;
    let pipeline = guard
        .as_mut()
        .ok_or_else(|| "video pipeline is not initialized".to_owned())?;
    let target = pipeline.frame_buffer;
    if target.is_null() {
        return Err("video frame buffer is not available".to_owned());
    }
    let target_slice =
        unsafe { core::slice::from_raw_parts_mut(target, pipeline.frame_capacity as usize) };
    let Some(frame_length) = camera::read_frame(target_slice, Duration::from_millis(100)) else {
        // フレームがまだ届いていないだけなので、エラーにせず次の周期で再試行する。
        return Ok(());
    };
    let frame_length = frame_length as u32;
    if frame_length as usize != FRAME_BYTES {
        return Err(format!(
            "unexpected USB camera frame length: {frame_length} (expected {FRAME_BYTES})"
        ));
    }
    let sync_error = unsafe {
        sys::esp_cache::esp_cache_msync(
            target as *mut c_void,
            FRAME_BYTES,
            ESP_CACHE_MSYNC_FLAG_DIR_C2M,
        )
    };
    if sync_error != sys::ESP_OK {
        log::warn!(
            "USB camera preview cache writeback failed: {}",
            esp_err_name(sync_error)
        );
    }
    let yuv = unsafe { core::slice::from_raw_parts(target, FRAME_BYTES) };
    submit_preview(pipeline, yuv);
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

/// H.264 エンコーダーを停止する。USB カメラのドライバーはプロセス終了まで維持する。
pub fn deinit() -> Result<(), String> {
    let mut guard = PIPELINE
        .lock()
        .map_err(|_| "video lock poisoned".to_owned())?;
    if let Some(pipeline) = guard.as_mut()
        && !pipeline.frame_buffer.is_null()
    {
        unsafe { sys::heap_caps_free(pipeline.frame_buffer as *mut c_void) };
        pipeline.frame_buffer = core::ptr::null_mut();
        pipeline.frame_capacity = 0;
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
