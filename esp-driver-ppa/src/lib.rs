//! ESP-IDF の PPA (Pixel Processing Accelerator) の C API を bindgen で Rust に公開し、
//! YUV420 入力のスケーリングを安全な API で扱えるようにするクレート
//!
//! Cargo の `package.metadata.esp-idf-sys.extra_components` で bindgen の設定を宣言する。
//! ESP-IDF ターゲットでは [`scaler`] モジュールが PPA クライアントの登録・解放と
//! スケーリングを提供する。ホストターゲットでは何も公開しない。

#[cfg(target_os = "espidf")]
pub mod scaler;
