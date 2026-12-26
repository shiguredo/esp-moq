//! ESP32-P4 / ESP32-P4X の暗号アクセラレータを使う `tobi_crypto::backend::CryptoBackend`、
//! rustls の `CryptoProvider`、C4M (CAT / COSE) の `CoseCrypto`
//!
//! デプロイ先のチップに合わせて、`esp32p4-crypto` と `esp32p4x-crypto` のどちらか一方の
//! feature を有効にする。呼び出し側はこの `crypto` モジュールの共通パスを使い、
//! チップごとの実装の違いは feature で切り替える。
//! `Esp32P4Crypto` は `shiguredo_moqt::c4m::crypto::CoseCrypto` も実装するため、
//! CAT の発行・検証には `Esp32P4Crypto::new()` の結果をそのまま渡せる。

#[cfg(feature = "esp32p4-crypto")]
mod esp32p4;

#[cfg(feature = "esp32p4-crypto")]
pub use esp32p4::{Esp32P4Crypto, rustls_provider};
