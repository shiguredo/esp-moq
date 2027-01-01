// Copyright 2026 Shiguredo Inc.
// SPDX-License-Identifier: Apache-2.0

//! ESP32-P4 / ESP32-P4X の暗号アクセラレータを使う `tobi_crypto::backend::CryptoBackend` 実装。
//!
//! ESP-IDF 6 の Mbed TLS 4 / TF-PSA-Crypto が提供する PSA Crypto API を呼び出す。
//! `CONFIG_MBEDTLS_HARDWARE_AES` / `CONFIG_MBEDTLS_HARDWARE_SHA` が有効なとき、
//! ESP-IDF の PSA ドライバがチップの AES / SHA / ECC / MPI を使う。
//! ただし AES-GCM と AES-ECB は、PSA の ESP-IDF AES ドライバーが操作ごとに
//! コンテキストを確保し、GCM の H テーブルも毎回作り直すため、ESP-IDF の
//! AES-GCM / AES-ECB ハードウェア API を鍵ごとの永続コンテキストで直接使う。
//! ハッシュ、HMAC、HKDF、乱数、C4M は PSA Crypto を使う。
//! P4X (ESP32-P4 revision v3.x 以降) は ECDSA ペリフェラルと P-384 ECC を備えるため、
//! ハードウェアの ECDSA 検証と P-384 ECC を使える。P4 (revision v1.x) にはこれらが
//! 無く、PSA Crypto のソフトウェアフォールバックになる。Rust 側の実装は共通で、
//! 違いは ESP-IDF のチップリビジョンと Mbed TLS の設定で切り替わる。
//! C4M (CAT / COSE) 向けの `CoseCrypto` 実装も同じ PSA Crypto 経由で提供する。
//!
//! このモジュールの unsafe は PSA Crypto の C API 呼び出しにだけ使う。
//! bindgen の出力には `PSA_ALG_*` のような関数形式マクロから作られる定数が
//! 含まれないため、必要な値だけをこのファイルに定義している。

mod c4m;
pub mod rustls_provider;

use std::sync::Mutex;

use esp_idf_sys as sys;
use tobi_core::error::Error;
use tobi_crypto::backend::{
    AeadAlgorithm, AeadKey, CryptoBackend, HashAlgorithm, HashContext, HashOutput,
    HeaderProtectionAlgorithm, HeaderProtectionKey,
};

/// PSA Crypto の成功ステータス。
const PSA_SUCCESS: sys::psa_status_t = 0;

/// AES-GCM の認証タグ長 (バイト)。
const AES_GCM_TAG_LEN: usize = 16;

// `psa/crypto_values.h` の値。
const PSA_KEY_TYPE_HMAC: sys::psa_key_type_t = 0x1100;
const PSA_KEY_USAGE_SIGN_MESSAGE: sys::psa_key_usage_t = 0x0000_0400;
const PSA_ALG_SHA_256: sys::psa_algorithm_t = 0x0200_0009;
const PSA_ALG_SHA_384: sys::psa_algorithm_t = 0x0200_000a;
// PSA_ALG_HMAC(PSA_ALG_SHA_256) = PSA_ALG_HMAC_BASE | (PSA_ALG_SHA_256 & PSA_ALG_HASH_MASK)
const PSA_ALG_HMAC_SHA_256: sys::psa_algorithm_t = 0x0380_0000 | (PSA_ALG_SHA_256 & 0x0000_00ff);
// PSA_ALG_HMAC(PSA_ALG_SHA_384) = PSA_ALG_HMAC_BASE | (PSA_ALG_SHA_384 & PSA_ALG_HASH_MASK)
const PSA_ALG_HMAC_SHA_384: sys::psa_algorithm_t = 0x0380_0000 | (PSA_ALG_SHA_384 & 0x0000_00ff);

/// PSA Crypto のステータスを `tobi_core::error::Error` に変換する。
fn check(status: sys::psa_status_t) -> Result<(), Error> {
    if status == PSA_SUCCESS {
        Ok(())
    } else {
        Err(Error::InvalidData(format!("PSA Crypto error: {status:#x}")))
    }
}

/// ESP-IDF の暗号 API の戻り値を検査する。0 が成功である。
fn check_esp_crypto(ret: core::ffi::c_int, operation: &str) -> Result<(), Error> {
    if ret == 0 {
        Ok(())
    } else {
        Err(Error::InvalidData(format!("{operation} failed: {ret}")))
    }
}

/// ESP32-P4 / ESP32-P4X の暗号アクセラレータを使う暗号バックエンド。
#[derive(Debug, Clone, Copy, Default)]
pub struct Esp32PsaCrypto;

impl Esp32PsaCrypto {
    /// PSA Crypto を初期化してバックエンドを作る。
    pub fn new() -> Result<Self, Error> {
        check(unsafe { sys::psa_crypto_init() })?;
        Ok(Self)
    }

    /// PSA Crypto の一括ハッシュ計算を行う。
    fn hash_bytes(&self, algorithm: HashAlgorithm, data: &[u8]) -> Result<HashOutput, Error> {
        let (psa_algorithm, digest_len) = match algorithm {
            HashAlgorithm::Sha256 => (PSA_ALG_SHA_256, 32),
            HashAlgorithm::Sha384 => (PSA_ALG_SHA_384, 48),
        };
        let mut digest = [0u8; 48];
        let mut length = 0usize;
        check(unsafe {
            sys::psa_hash_compute(
                psa_algorithm,
                data.as_ptr(),
                data.len(),
                digest.as_mut_ptr(),
                digest.len(),
                &mut length,
            )
        })?;
        if length != digest_len {
            return Err(Error::InvalidData(format!(
                "PSA hash returned {length} bytes, expected {digest_len}"
            )));
        }
        HashOutput::from_slice(&digest[..length])
    }

    /// SHA-256 を計算する。
    pub fn sha256(&self, data: &[u8]) -> Result<[u8; 32], Error> {
        let output = self.hash_bytes(HashAlgorithm::Sha256, data)?;
        let mut digest = [0u8; 32];
        digest.copy_from_slice(output.as_slice());
        Ok(digest)
    }

    /// SHA-384 を計算する。
    ///
    /// `CryptoBackend` のハッシュとは別に、P-384 証明書の署名検証で使う。
    /// SHA アクセラレータは SHA-384 に対応している。
    pub fn sha384(&self, data: &[u8]) -> Result<[u8; 48], Error> {
        let output = self.hash_bytes(HashAlgorithm::Sha384, data)?;
        let mut digest = [0u8; 48];
        digest.copy_from_slice(output.as_slice());
        Ok(digest)
    }
}

/// 逐次ハッシュ計算の入力バッファ。
///
/// PSA Crypto の `psa_hash_compute` は一括計算だけを行うため、`finish` まで
/// 入力データを保持する。
struct PsaHashContext {
    algorithm: HashAlgorithm,
    data: Vec<u8>,
}

impl HashContext for PsaHashContext {
    fn update(&mut self, data: &[u8]) {
        self.data.extend_from_slice(data);
    }

    fn fork(&self) -> Box<dyn HashContext> {
        Box::new(Self {
            algorithm: self.algorithm,
            data: self.data.clone(),
        })
    }

    fn finish(self: Box<Self>) -> HashOutput {
        Esp32PsaCrypto
            .hash_bytes(self.algorithm, &self.data)
            .expect("PSA Crypto hash computation should not fail")
    }
}

/// PSA Crypto に登録した HMAC の鍵。
struct PsaHmacKey {
    key: sys::mbedtls_svc_key_id_t,
    algorithm: sys::psa_algorithm_t,
    output_len: usize,
}

impl PsaHmacKey {
    fn new(key: &[u8], hash: HashAlgorithm) -> Result<Self, Error> {
        let (algorithm, output_len) = match hash {
            HashAlgorithm::Sha256 => (PSA_ALG_HMAC_SHA_256, 32),
            HashAlgorithm::Sha384 => (PSA_ALG_HMAC_SHA_384, 48),
        };
        let bits = u16::try_from(key.len().saturating_mul(8))
            .map_err(|_| Error::InvalidData("HMAC key is too long".to_string()))?;
        let mut attributes = sys::psa_key_attributes_t::default();
        attributes.type_ = PSA_KEY_TYPE_HMAC;
        attributes.bits = bits;
        attributes.policy.usage = PSA_KEY_USAGE_SIGN_MESSAGE;
        attributes.policy.alg = algorithm;

        let mut key_id = 0;
        check(unsafe { sys::psa_import_key(&attributes, key.as_ptr(), key.len(), &mut key_id) })?;
        Ok(Self {
            key: key_id,
            algorithm,
            output_len,
        })
    }

    fn sign(&self, data: &[u8]) -> Result<HashOutput, Error> {
        let mut mac = [0u8; 48];
        let mut length = 0usize;
        check(unsafe {
            sys::psa_mac_compute(
                self.key,
                self.algorithm,
                data.as_ptr(),
                data.len(),
                mac.as_mut_ptr(),
                mac.len(),
                &mut length,
            )
        })?;
        if length != self.output_len {
            return Err(Error::InvalidData(format!(
                "PSA HMAC returned {length} bytes, expected {}",
                self.output_len
            )));
        }
        HashOutput::from_slice(&mac[..length])
    }
}

impl Drop for PsaHmacKey {
    fn drop(&mut self) {
        // 鍵の破棄に失敗しても、ドロップでは返せるエラーが無い。
        let _ = unsafe { sys::psa_destroy_key(self.key) };
    }
}

/// ESP-IDF の AES-GCM コンテキストをスレッド間で渡せるようにするラッパー
///
/// コンテキストは生ポインターを含むため自動では `Send` にならない。Mutex の内側で
/// だけ使うため、ロックを外へ持ち出さない前提で `Send` を実装する。
struct GcmContext(sys::esp_aes_gcm::esp_gcm_context);
unsafe impl Send for GcmContext {}

/// ESP-IDF の AES-GCM ハードウェア API を鍵ごとの永続コンテキストで使う AEAD の鍵。
///
/// PSA Crypto の ESP-IDF AES-GCM ドライバーは操作ごとにコンテキストを malloc し、
/// GCM の H テーブルも毎回作り直す。パケットごとに暗号化・復号する QUIC では
/// その割り当てと初期化のコストが大きいため、鍵ごとにコンテキストを保持して
/// 再利用する。コンテキストは可変状態を持つため Mutex で保護する。
struct PsaAeadKey {
    context: Mutex<GcmContext>,
    /// 復号時の中間バッファー
    ///
    /// ESP-IDF の GCM 復号は入出力に別のバッファーを要求するため、鍵ごとに
    /// バッファーを保持して再利用する。
    open_scratch: Mutex<Vec<u8>>,
}

impl PsaAeadKey {
    fn new(key: &[u8]) -> Result<Self, Error> {
        let mut context = sys::esp_aes_gcm::esp_gcm_context::default();
        let ret = unsafe {
            sys::esp_aes_gcm::esp_aes_gcm_init(&mut context);
            // cipher 引数は ESP-IDF の PSA ドライバーと同じく AES を表す 2 を渡す。
            // esp_aes_gcm_setkey は鍵長だけを検証する。
            sys::esp_aes_gcm::esp_aes_gcm_setkey(
                &mut context,
                2,
                key.as_ptr(),
                (key.len() * 8) as core::ffi::c_uint,
            )
        };
        check_esp_crypto(ret, "esp_aes_gcm_setkey")?;
        Ok(Self {
            context: Mutex::new(GcmContext(context)),
            open_scratch: Mutex::new(Vec::new()),
        })
    }
}

impl AeadKey for PsaAeadKey {
    fn seal_in_place_separate_tag(
        &self,
        nonce: &[u8; 12],
        aad: &[u8],
        payload: &mut [u8],
    ) -> Result<[u8; 16], Error> {
        let mut context = self.context.lock().unwrap_or_else(|e| e.into_inner());
        let mut tag = [0u8; AES_GCM_TAG_LEN];
        let ret = unsafe {
            // AES-GCM の暗号化は入力と出力に同じバッファーを渡せる。
            sys::esp_aes_gcm::esp_aes_gcm_crypt_and_tag(
                &mut context.0,
                sys::esp_aes_gcm::ESP_AES_ENCRYPT as core::ffi::c_int,
                payload.len(),
                nonce.as_ptr(),
                nonce.len(),
                aad.as_ptr(),
                aad.len(),
                payload.as_ptr(),
                payload.as_mut_ptr(),
                AES_GCM_TAG_LEN,
                tag.as_mut_ptr(),
            )
        };
        check_esp_crypto(ret, "esp_aes_gcm_crypt_and_tag")?;
        Ok(tag)
    }

    fn open_in_place(
        &self,
        nonce: &[u8; 12],
        aad: &[u8],
        payload: &mut [u8],
    ) -> Result<usize, Error> {
        if payload.len() < AES_GCM_TAG_LEN {
            return Err(Error::InvalidData(
                "ESP AES-GCM ciphertext is too short".to_string(),
            ));
        }
        // 認証に失敗した場合は payload を変更しない。
        let ciphertext_len = payload.len() - AES_GCM_TAG_LEN;
        let mut tag = [0u8; AES_GCM_TAG_LEN];
        tag.copy_from_slice(&payload[ciphertext_len..]);
        let mut plaintext = self.open_scratch.lock().unwrap_or_else(|e| e.into_inner());
        plaintext.clear();
        plaintext.resize(ciphertext_len, 0);
        let mut context = self.context.lock().unwrap_or_else(|e| e.into_inner());
        let ret = unsafe {
            sys::esp_aes_gcm::esp_aes_gcm_auth_decrypt(
                &mut context.0,
                ciphertext_len,
                nonce.as_ptr(),
                nonce.len(),
                aad.as_ptr(),
                aad.len(),
                tag.as_ptr(),
                tag.len(),
                payload.as_ptr(),
                plaintext.as_mut_ptr(),
            )
        };
        check_esp_crypto(ret, "esp_aes_gcm_auth_decrypt")?;
        payload[..ciphertext_len].copy_from_slice(&plaintext[..ciphertext_len]);
        Ok(ciphertext_len)
    }
}

impl Drop for PsaAeadKey {
    fn drop(&mut self) {
        let context = self.context.get_mut().unwrap_or_else(|e| e.into_inner());
        unsafe { sys::esp_aes_gcm::esp_aes_gcm_free(&mut context.0) };
    }
}

/// ESP-IDF の AES-ECB ハードウェア API を鍵ごとの永続コンテキストで使う
/// Header Protection の鍵。QUIC のヘッダー保護に使う。
struct PsaHeaderProtectionKey {
    context: Mutex<sys::esp_aes_gcm::esp_aes_context>,
}

impl PsaHeaderProtectionKey {
    fn new(key: &[u8]) -> Result<Self, Error> {
        let mut context = sys::esp_aes_gcm::esp_aes_context::default();
        let ret = unsafe {
            sys::esp_aes_gcm::esp_aes_init(&mut context);
            sys::esp_aes_gcm::esp_aes_setkey(
                &mut context,
                key.as_ptr(),
                (key.len() * 8) as core::ffi::c_uint,
            )
        };
        check_esp_crypto(ret, "esp_aes_setkey")?;
        Ok(Self {
            context: Mutex::new(context),
        })
    }
}

impl HeaderProtectionKey for PsaHeaderProtectionKey {
    fn mask(&self, sample: &[u8; 16]) -> Result<[u8; 5], Error> {
        let mut context = self.context.lock().unwrap_or_else(|e| e.into_inner());
        let mut output = [0u8; 16];
        let ret = unsafe {
            sys::esp_aes_gcm::esp_aes_crypt_ecb(
                &mut *context,
                sys::esp_aes_gcm::ESP_AES_ENCRYPT as core::ffi::c_int,
                sample.as_ptr(),
                output.as_mut_ptr(),
            )
        };
        check_esp_crypto(ret, "esp_aes_crypt_ecb")?;
        let mut mask = [0u8; 5];
        mask.copy_from_slice(&output[..5]);
        Ok(mask)
    }
}

impl Drop for PsaHeaderProtectionKey {
    fn drop(&mut self) {
        let context = self.context.get_mut().unwrap_or_else(|e| e.into_inner());
        unsafe { sys::esp_aes_gcm::esp_aes_free(context) };
    }
}

impl CryptoBackend for Esp32PsaCrypto {
    fn aead_key(&self, algorithm: AeadAlgorithm, key: &[u8]) -> Result<Box<dyn AeadKey>, Error> {
        if !self.supports_aead(algorithm) {
            return Err(Error::InvalidData(format!(
                "AEAD algorithm is not supported on ESP32-P4/P4X: {algorithm:?}"
            )));
        }
        if key.len() != algorithm.key_len() {
            return Err(Error::InvalidData(format!(
                "invalid AEAD key length: {} bytes",
                key.len()
            )));
        }

        Ok(Box::new(PsaAeadKey::new(key)?))
    }

    fn header_protection_key(
        &self,
        algorithm: HeaderProtectionAlgorithm,
        key: &[u8],
    ) -> Result<Box<dyn HeaderProtectionKey>, Error> {
        if !self.supports_header_protection(algorithm) {
            return Err(Error::InvalidData(format!(
                "header protection algorithm is not supported on ESP32-P4/P4X: {algorithm:?}"
            )));
        }
        if key.len() != algorithm.key_len() {
            return Err(Error::InvalidData(format!(
                "invalid header protection key length: {} bytes",
                key.len()
            )));
        }

        Ok(Box::new(PsaHeaderProtectionKey::new(key)?))
    }

    fn hash_context(&self, algorithm: HashAlgorithm) -> Result<Box<dyn HashContext>, Error> {
        Ok(Box::new(PsaHashContext {
            algorithm,
            data: Vec::new(),
        }))
    }

    fn hmac(
        &self,
        algorithm: HashAlgorithm,
        key: &[u8],
        message: &[u8],
    ) -> Result<HashOutput, Error> {
        PsaHmacKey::new(key, algorithm)?.sign(message)
    }

    fn hkdf_extract(
        &self,
        algorithm: HashAlgorithm,
        salt: &[u8],
        ikm: &[u8],
    ) -> Result<HashOutput, Error> {
        // HKDF-Extract は salt を鍵にした HMAC である。salt が空の場合は
        // RFC 5869 に従い HashLen のゼロ列を使う。
        let zero_salt = [0u8; 48];
        let salt = if salt.is_empty() {
            &zero_salt[..algorithm.output_len()]
        } else {
            salt
        };
        self.hmac(algorithm, salt, ikm)
    }

    fn hkdf_expand(
        &self,
        algorithm: HashAlgorithm,
        prk: &[u8],
        info: &[&[u8]],
        out: &mut [u8],
    ) -> Result<(), Error> {
        let hash_len = algorithm.output_len();
        if out.len() > 255 * hash_len {
            return Err(Error::InvalidData(format!(
                "HKDF output is too long: {} bytes",
                out.len()
            )));
        }
        if prk.len() < hash_len || prk.len() > 64 {
            return Err(Error::InvalidData(format!(
                "HKDF PRK length is out of range: {} bytes",
                prk.len()
            )));
        }
        if out.is_empty() {
            return Ok(());
        }

        // RFC 5869 Section 2.3: T(i) = HMAC-Hash(PRK, T(i-1) || info || i)
        let mut previous = Vec::new();
        let mut offset = 0usize;
        let mut counter: u8 = 1;
        while offset < out.len() {
            let mut message = Vec::with_capacity(previous.len() + 1);
            message.extend_from_slice(&previous);
            for part in info {
                message.extend_from_slice(part);
            }
            message.push(counter);
            let block = self.hmac(algorithm, prk, &message)?;
            let block = block.as_slice();

            let take = std::cmp::min(block.len(), out.len() - offset);
            out[offset..offset + take].copy_from_slice(&block[..take]);
            offset += take;
            previous.clear();
            previous.extend_from_slice(block);
            counter = counter.saturating_add(1);
        }
        Ok(())
    }

    fn fill_random(&self, dest: &mut [u8]) -> Result<(), Error> {
        check(unsafe { sys::psa_generate_random(dest.as_mut_ptr(), dest.len()) })
    }

    fn supports_aead(&self, algorithm: AeadAlgorithm) -> bool {
        matches!(
            algorithm,
            AeadAlgorithm::Aes128Gcm | AeadAlgorithm::Aes256Gcm
        )
    }

    fn supports_header_protection(&self, algorithm: HeaderProtectionAlgorithm) -> bool {
        matches!(algorithm, HeaderProtectionAlgorithm::Aes128)
    }

    fn supports_hash(&self, algorithm: HashAlgorithm) -> bool {
        matches!(algorithm, HashAlgorithm::Sha256 | HashAlgorithm::Sha384)
    }
}
