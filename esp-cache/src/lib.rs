//! ESP-IDF のキャッシュ操作 API を bindgen で Rust に公開するためのクレート
//!
//! Cargo の `package.metadata.esp-idf-sys.extra_components` で bindgen の設定を
//! 宣言するだけのクレートで、Rust のコードは持たない。このクレートを直接依存に
//! すると、esp-idf-sys が `esp_cache` モジュールを生成し、
//! `esp_idf_svc::sys::esp_cache` として使えるようになる。
