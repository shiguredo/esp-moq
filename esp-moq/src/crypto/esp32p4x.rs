// Copyright 2026 Shiguredo Inc.
// SPDX-License-Identifier: Apache-2.0

//! ESP32-P4X (ESP32-P4 revision v3.x 以降) 向けの暗号バックエンド。
//!
//! P4X は ECDSA ペリフェラルと P-384 ECC を備えるため、PSA Crypto の
//! ハードウェア ECDSA 検証と P-384 ECC を使う。実装はチップ共通の
//! [`super::psa`] と共有する。

pub use super::psa::{Esp32PsaCrypto as Esp32P4XCrypto, rustls_provider};
