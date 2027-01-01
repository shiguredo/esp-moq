//! ESP32-P4 / ESP32-P4X の暗号アクセラレータを使う `tobi_crypto::backend::CryptoBackend`、
//! rustls の `CryptoProvider`、C4M (CAT / COSE) の `CoseCrypto`
//!
//! デプロイ先のチップに合わせて、`esp32p4-crypto` と `esp32p4x-crypto` のどちらか一方の
//! feature を有効にする。呼び出し側はこの `crypto` モジュールの共通パスを使い、
//! チップごとの実装の違いは feature で切り替える。
//! `Esp32P4Crypto` と `Esp32P4XCrypto` は `shiguredo_moqt::c4m::crypto::CoseCrypto` も
//! 実装するため、CAT の発行・検証にはそれぞれの `new()` の結果をそのまま渡せる。
//!
//! P4X (ESP32-P4 revision v3.x 以降) は ECDSA ペリフェラルと P-384 ECC を備える。
//! P4 (revision v1.x) にはこれらが無く、PSA Crypto のソフトウェアフォールバックに
//! なる。Rust 側の実装は `psa` モジュールで共有する。

#[cfg(any(feature = "esp32p4-crypto", feature = "esp32p4x-crypto"))]
mod psa;

#[cfg(feature = "esp32p4-crypto")]
pub mod esp32p4;
#[cfg(feature = "esp32p4x-crypto")]
pub mod esp32p4x;

#[cfg(feature = "esp32p4-crypto")]
pub use esp32p4::{Esp32P4Crypto, rustls_provider};
#[cfg(feature = "esp32p4x-crypto")]
pub use esp32p4x::{Esp32P4XCrypto, rustls_provider};
