//! espressif/esp_h264 のハードウェア H.264 エンコーダーの薄いラッパー
//!
//! Cargo の `package.metadata.esp-idf-sys.extra_components` で bindgen の設定を宣言し、
//! ESP-IDF ターゲットでは esp-idf-sys が生成する `esp_h264` モジュールを
//! [`encoder`] モジュールの安全な API で使えるようにする。
//! ホストターゲットでは何も公開しない。

#[cfg(target_os = "espidf")]
pub mod encoder;
