//! espressif/esp_video の V4L2 カメラ API の薄いラッパー
//!
//! Cargo の `package.metadata.esp-idf-sys.extra_components` で bindgen の設定を宣言し、
//! ESP-IDF ターゲットでは esp-idf-sys が生成する `esp_video` モジュールを
//! [`init`] と [`capture`] モジュールの安全な API で使えるようにする。
//! ホストターゲットでは何も公開しない。

#[cfg(target_os = "espidf")]
pub mod capture;
#[cfg(target_os = "espidf")]
pub mod init;

/// esp_video の操作で発生したエラー
#[cfg(target_os = "espidf")]
#[derive(Debug)]
pub enum Error {
    /// システムコール (open / ioctl / mmap) が失敗した
    Io {
        /// 失敗した操作の名前
        operation: &'static str,
        /// OS のエラー
        source: std::io::Error,
    },
    /// esp_video の API がエラーコードを返した
    EspVideo {
        /// 失敗した API の名前
        operation: &'static str,
        /// esp_err_t の値
        code: i32,
    },
    /// デバイスの状態が想定と異なる
    InvalidState(&'static str),
}

#[cfg(target_os = "espidf")]
impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::Io { operation, source } => write!(f, "{operation} failed: {source}"),
            Error::EspVideo { operation, code } => write!(f, "{operation} failed: {code}"),
            Error::InvalidState(message) => write!(f, "{message}"),
        }
    }
}

#[cfg(target_os = "espidf")]
impl std::error::Error for Error {}
