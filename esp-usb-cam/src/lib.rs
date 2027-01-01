//! ESP32-P4 の USB UVC カメラ入力の薄いラッパー
//!
//! Cargo の `package.metadata.esp-idf-sys.extra_components` でローカルの C
//! コンポーネントと bindgen の設定を宣言し、ESP-IDF ターゲットでは
//! esp-idf-sys が生成する `esp_usb_cam` モジュールを安全な API で使えるようにする。
//! ホストターゲットでは何も公開しない。

#[cfg(target_os = "espidf")]
use std::time::Duration;

#[cfg(target_os = "espidf")]
use esp_idf_svc::sys;

/// USB カメラの設定
#[cfg(target_os = "espidf")]
pub struct Config {
    /// 要求する MJPEG の幅 (2 以上かつ偶数)
    pub width: u32,
    /// 要求する MJPEG の高さ (2 以上かつ偶数)
    pub height: u32,
    /// USB カメラが応答しなくなったときに USB Host の 5V を入れ直すコールバック
    ///
    /// `None` の場合は USB ルートポートの電源断だけを行う。
    pub usb_host_power_cycle: Option<unsafe extern "C" fn() -> sys::esp_err_t>,
}

/// カメラから取得できたストリームの情報
#[cfg(target_os = "espidf")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Info {
    /// 取得したフレームの幅
    pub width: u32,
    /// 取得したフレームの高さ
    pub height: u32,
    /// カメラが返したフレームレート
    pub fps: u32,
}

/// USB カメラの操作で発生したエラー
#[cfg(target_os = "espidf")]
#[derive(Debug)]
pub enum Error {
    /// esp_usb_cam の API がエラーコードを返した
    Esp {
        /// 失敗した API の名前
        operation: &'static str,
        /// esp_err_t の値
        code: i32,
    },
    /// カメラの初期化がタイムアウトした
    Timeout {
        /// タイムアウトした API の名前
        operation: &'static str,
    },
    /// 設定値が不正
    InvalidConfig(&'static str),
}

#[cfg(target_os = "espidf")]
impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::Esp { operation, code } => write!(f, "{operation} failed: ESP error {code}"),
            Error::Timeout { operation } => write!(f, "{operation} timed out"),
            Error::InvalidConfig(message) => write!(f, "{message}"),
        }
    }
}

#[cfg(target_os = "espidf")]
impl std::error::Error for Error {}

/// esp_err_t が成功以外ならエラーにする
#[cfg(target_os = "espidf")]
fn check(error: sys::esp_err_t, operation: &'static str) -> Result<(), Error> {
    if error == sys::ESP_OK {
        Ok(())
    } else {
        Err(Error::Esp {
            operation,
            code: error,
        })
    }
}

/// USB Host と UVC ドライバーをインストールし、カメラの接続待ちタスクを起動する
#[cfg(target_os = "espidf")]
pub fn start(config: &Config) -> Result<(), Error> {
    if config.width < 2 || config.height < 2 || config.width % 2 != 0 || config.height % 2 != 0 {
        return Err(Error::InvalidConfig(
            "camera width and height must be even and at least 2",
        ));
    }
    let raw_config = sys::esp_usb_cam::esp_usb_cam_config_t {
        width: config.width,
        height: config.height,
        usb_host_power_cycle: config.usb_host_power_cycle,
    };
    let error = unsafe { sys::esp_usb_cam::esp_usb_cam_start(&raw_config) };
    check(error, "esp_usb_cam_start")
}

/// カメラのストリームが開き、最初のフレームをデコードできるまで待つ
#[cfg(target_os = "espidf")]
pub fn wait_ready(timeout: Duration) -> Result<Info, Error> {
    let mut info = sys::esp_usb_cam::esp_usb_cam_info_t {
        width: 0,
        height: 0,
        fps: 0,
    };
    let timeout_ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
    let error = unsafe { sys::esp_usb_cam::esp_usb_cam_wait_ready(timeout_ms, &mut info) };
    if error == sys::ESP_ERR_TIMEOUT {
        return Err(Error::Timeout {
            operation: "esp_usb_cam_wait_ready",
        });
    }
    check(error, "esp_usb_cam_wait_ready")?;
    Ok(Info {
        width: info.width,
        height: info.height,
        fps: info.fps,
    })
}

/// 最新の YUV420 (O_UYY_E_VYY) フレームを `out` へコピーする
///
/// 新しいフレームがデコードされるまで最大 `timeout` 待つ。フレームが届かなかった
/// 場合と、`out` の容量が足りなかった場合は `None` を返す。
#[cfg(target_os = "espidf")]
pub fn read_frame(out: &mut [u8], timeout: Duration) -> Option<usize> {
    let timeout_ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
    let capacity = u32::try_from(out.len()).unwrap_or(u32::MAX);
    let mut length = 0u32;
    let ok = unsafe {
        sys::esp_usb_cam::esp_usb_cam_read_frame(
            out.as_mut_ptr(),
            capacity,
            timeout_ms,
            &mut length,
        )
    };
    if ok { Some(length as usize) } else { None }
}

/// UVC のストリームが開いていて、カメラが接続されているなら true を返す
#[cfg(target_os = "espidf")]
pub fn is_connected() -> bool {
    unsafe { sys::esp_usb_cam::esp_usb_cam_is_connected() }
}

/// UVC の Camera Terminal がオートフォーカス制御に対応しているなら true を返す
#[cfg(target_os = "espidf")]
pub fn autofocus_supported() -> bool {
    unsafe { sys::esp_usb_cam::esp_usb_cam_autofocus_supported() }
}

/// オートフォーカスの現在値を取得する
#[cfg(target_os = "espidf")]
pub fn get_autofocus() -> Result<bool, Error> {
    let mut enabled = false;
    let error = unsafe { sys::esp_usb_cam::esp_usb_cam_get_autofocus(&mut enabled) };
    check(error, "esp_usb_cam_get_autofocus")?;
    Ok(enabled)
}

/// オートフォーカスを有効または無効にする
#[cfg(target_os = "espidf")]
pub fn set_autofocus(enabled: bool) -> Result<(), Error> {
    let error = unsafe { sys::esp_usb_cam::esp_usb_cam_set_autofocus(enabled) };
    check(error, "esp_usb_cam_set_autofocus")
}
