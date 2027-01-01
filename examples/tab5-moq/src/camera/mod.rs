//! Tab5 の SC202CS カメラ入力
//!
//! XCLK の出力、I2C、CAM_RST、esp_video (MIPI-CSI + ISP) の初期化と、
//! V4L2 の mmap バッファーを使った 1280x720 YUV420 の取得を担当する。
//! エンコードやスケーリングは行わない。
//!
//! - [`sensor`]: XCLK / I2C / CAM_RST / esp_video の初期化と SC202CS のレジスター操作

use std::sync::Mutex;

use esp_idf_svc::sys;
use esp_video::capture::Capture;

mod sensor;

use sensor::{
    acquire_i2c_bus, init_camera_xclk, init_video, release_camera_reset, sc202cs_clear_black_level,
};

const CAMERA_BUFFER_COUNT: usize = 4;

/// 1 フレームのカメラ入力
pub struct CameraFrame {
    /// YUV420 (O_UYY_E_VYY) の先頭
    pub data: *const u8,
    /// 有効なバイト数
    pub length: u32,
    /// フレームを待った時間 (マイクロ秒)
    pub capture_wait_us: u32,
    /// 古いフレームを捨てるのに要した時間 (マイクロ秒)
    pub drain_us: u32,
    /// 捨てた古いフレームの数
    pub drained_frames: u32,
}

/// カメラ入力の状態
struct Camera {
    /// V4L2 のビデオキャプチャデバイス
    capture: Capture,
}

// ハンドルとバッファーは初期化後にカメラワーカースレッドだけが使う。
unsafe impl Send for Camera {}

static CAMERA: Mutex<Option<Camera>> = Mutex::new(None);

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

/// カメラを初期化してストリーミングを開始する
pub fn init() -> Result<(), String> {
    {
        let guard = CAMERA
            .lock()
            .map_err(|_| "camera lock poisoned".to_owned())?;
        if guard.is_some() {
            return Err("camera is already initialized".to_owned());
        }
    }

    let mut err = unsafe { sys::nvs_flash_init() };
    if err == sys::ESP_ERR_NVS_NO_FREE_PAGES || err == sys::ESP_ERR_NVS_NEW_VERSION_FOUND {
        err = unsafe { sys::nvs_flash_erase() };
        if err == sys::ESP_OK {
            err = unsafe { sys::nvs_flash_init() };
        }
    }
    if err != sys::ESP_OK {
        return Err(format!("nvs_flash_init failed: {}", esp_err_name(err)));
    }

    init_camera_xclk()?;
    let i2c_bus = acquire_i2c_bus()?;
    release_camera_reset(i2c_bus)?;
    init_video(i2c_bus)?;

    let capture = Capture::open_csi(CAMERA_BUFFER_COUNT).map_err(|error| error.to_string())?;
    sc202cs_clear_black_level(i2c_bus);

    *CAMERA
        .lock()
        .map_err(|_| "camera lock poisoned".to_owned())? = Some(Camera { capture });
    Ok(())
}

/// カメラから 1 フレーム取得する (保持したバッファーは release_frame で返す)
pub fn read_frame() -> Result<CameraFrame, String> {
    let mut guard = CAMERA
        .lock()
        .map_err(|_| "camera lock poisoned".to_owned())?;
    let camera = guard
        .as_mut()
        .ok_or_else(|| "camera is not initialized".to_owned())?;

    let frame = camera
        .capture
        .dequeue_latest()
        .map_err(|error| format!("camera capture failed: {error}"))?;
    Ok(CameraFrame {
        data: frame.data.as_ptr(),
        length: frame.data.len() as u32,
        capture_wait_us: frame.wait_us,
        drain_us: frame.drain_us,
        drained_frames: frame.drained_frames,
    })
}

/// 取得したカメラのバッファーを V4L2 へ返す
pub fn release_frame() -> Result<(), String> {
    let mut guard = CAMERA
        .lock()
        .map_err(|_| "camera lock poisoned".to_owned())?;
    let camera = guard
        .as_mut()
        .ok_or_else(|| "camera is not initialized".to_owned())?;
    camera.capture.requeue().map_err(|error| error.to_string())
}

/// カメラを停止する
pub fn deinit() -> Result<(), String> {
    let mut guard = CAMERA
        .lock()
        .map_err(|_| "camera lock poisoned".to_owned())?;
    *guard = None;
    Ok(())
}
