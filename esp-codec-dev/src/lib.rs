//! espressif/esp_codec_dev の C API (ES7210 の音声入力を含む) を bindgen で Rust に公開し、
//! ES7210 の TDM マイク入力を安全な API で扱えるようにするクレート
//!
//! Cargo の `package.metadata.esp-idf-sys.extra_components` で bindgen の設定を宣言する。
//! ESP-IDF ターゲットでは [`es7210`] モジュールが I2S TDM 4ch の初期化と PCM の読み出しを
//! 提供する。ホストターゲットでは何も公開しない。

#[cfg(target_os = "espidf")]
pub mod es7210;
