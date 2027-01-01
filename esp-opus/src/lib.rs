//! espressif/esp_audio_codec の esp_opus_enc / esp_opus_dec (Opus エンコーダー /
//! デコーダー) の薄いラッパー
//!
//! Cargo の `package.metadata.esp-idf-sys.extra_components` で bindgen の設定を宣言し、
//! ESP-IDF ターゲットでは esp-idf-sys が生成する `esp_opus` モジュールを
//! [`encoder`] / [`decoder`] モジュールの安全な API で使えるようにする。
//! ホストターゲットでは何も公開しない。

#[cfg(target_os = "espidf")]
pub mod decoder;
#[cfg(target_os = "espidf")]
pub mod encoder;
#[cfg(target_os = "espidf")]
pub mod error;
#[cfg(target_os = "espidf")]
pub mod frame_duration;
