// Copyright 2026 Shiguredo Inc.
// SPDX-License-Identifier: Apache-2.0

//! ESP32-P4 (revision v1.x) 向けの暗号バックエンド。
//!
//! P4 は ECDSA ペリフェラルと P-384 ECC を持たないため、PSA Crypto の
//! ソフトウェアフォールバックを使う。実装はチップ共通の [`super::psa`] と共有する。

pub use super::psa::{Esp32PsaCrypto as Esp32P4Crypto, rustls_provider};
