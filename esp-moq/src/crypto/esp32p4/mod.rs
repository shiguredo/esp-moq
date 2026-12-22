// Copyright 2026 Shiguredo Inc.
// SPDX-License-Identifier: Apache-2.0

//! ESP32-P4 の暗号アクセラレータを使う `tobi_crypto::backend::CryptoBackend` 実装。
//!
//! ESP-IDF 6 の Mbed TLS 4 / TF-PSA-Crypto が提供する PSA Crypto API を呼び出す。
//! `CONFIG_MBEDTLS_HARDWARE_AES` / `CONFIG_MBEDTLS_HARDWARE_SHA` が有効なとき、
//! ESP-IDF の PSA ドライバが ESP32-P4 の AES / SHA / ECC / MPI を使う。
//! C4M (CAT / COSE) 向けの `CoseCrypto` 実装も同じ PSA Crypto 経由で提供する。
//!
//! このモジュールの unsafe は PSA Crypto の C API 呼び出しにだけ使う。
//! bindgen の出力には `PSA_ALG_*` のような関数形式マクロから作られる定数が
//! 含まれないため、必要な値だけをこのファイルに定義している。

mod c4m;
pub mod rustls_provider;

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
const PSA_KEY_TYPE_AES: sys::psa_key_type_t = 0x2400;
const PSA_KEY_TYPE_HMAC: sys::psa_key_type_t = 0x1100;
const PSA_KEY_USAGE_ENCRYPT: sys::psa_key_usage_t = 0x0000_0100;
const PSA_KEY_USAGE_DECRYPT: sys::psa_key_usage_t = 0x0000_0200;
const PSA_KEY_USAGE_SIGN_MESSAGE: sys::psa_key_usage_t = 0x0000_0400;
const PSA_ALG_GCM: sys::psa_algorithm_t = 0x0550_0200;
const PSA_ALG_ECB_NO_PADDING: sys::psa_algorithm_t = 0x0440_4400;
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

/// ESP32-P4 の暗号アクセラレータを使う暗号バックエンド。
#[derive(Debug, Clone, Copy, Default)]
pub struct Esp32P4Crypto;

impl Esp32P4Crypto {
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
    /// ESP32-P4 の SHA アクセラレータは SHA-384 に対応している。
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
        Esp32P4Crypto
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

/// PSA Crypto に登録した AES-GCM の鍵。
struct PsaAeadKey {
    key: sys::mbedtls_svc_key_id_t,
}

impl AeadKey for PsaAeadKey {
    fn seal_in_place_separate_tag(
        &self,
        nonce: &[u8; 12],
        aad: &[u8],
        payload: &mut [u8],
    ) -> Result<[u8; 16], Error> {
        // PSA の AEAD は入出力を分ける必要があるため、いったん別のバッファへ書く。
        let mut ciphertext = vec![0u8; payload.len() + AES_GCM_TAG_LEN];
        let mut length = 0usize;
        check(unsafe {
            sys::psa_aead_encrypt(
                self.key,
                PSA_ALG_GCM,
                nonce.as_ptr(),
                nonce.len(),
                aad.as_ptr(),
                aad.len(),
                payload.as_ptr(),
                payload.len(),
                ciphertext.as_mut_ptr(),
                ciphertext.len(),
                &mut length,
            )
        })?;
        if length != ciphertext.len() {
            return Err(Error::InvalidData(format!(
                "PSA AEAD encryption returned {length} bytes"
            )));
        }
        let plaintext_len = payload.len();
        payload.copy_from_slice(&ciphertext[..plaintext_len]);
        let mut tag = [0u8; AES_GCM_TAG_LEN];
        tag.copy_from_slice(&ciphertext[plaintext_len..]);
        Ok(tag)
    }

    fn open_in_place(
        &self,
        nonce: &[u8; 12],
        aad: &[u8],
        payload: &mut [u8],
    ) -> Result<usize, Error> {
        // 認証に失敗した場合は payload を変更しない。
        let mut plaintext = vec![0u8; payload.len()];
        let mut length = 0usize;
        check(unsafe {
            sys::psa_aead_decrypt(
                self.key,
                PSA_ALG_GCM,
                nonce.as_ptr(),
                nonce.len(),
                aad.as_ptr(),
                aad.len(),
                payload.as_ptr(),
                payload.len(),
                plaintext.as_mut_ptr(),
                plaintext.len(),
                &mut length,
            )
        })?;
        if length > payload.len() {
            return Err(Error::InvalidData(format!(
                "PSA AEAD decryption returned {length} bytes"
            )));
        }
        payload[..length].copy_from_slice(&plaintext[..length]);
        Ok(length)
    }
}

impl Drop for PsaAeadKey {
    fn drop(&mut self) {
        let _ = unsafe { sys::psa_destroy_key(self.key) };
    }
}

/// PSA Crypto に登録した AES-ECB の鍵。QUIC の Header Protection に使う。
struct PsaHeaderProtectionKey {
    key: sys::mbedtls_svc_key_id_t,
}

impl HeaderProtectionKey for PsaHeaderProtectionKey {
    fn mask(&self, sample: &[u8; 16]) -> Result<[u8; 5], Error> {
        let mut output = [0u8; 16];
        let mut length = 0usize;
        check(unsafe {
            sys::psa_cipher_encrypt(
                self.key,
                PSA_ALG_ECB_NO_PADDING,
                sample.as_ptr(),
                sample.len(),
                output.as_mut_ptr(),
                output.len(),
                &mut length,
            )
        })?;
        if length != output.len() {
            return Err(Error::InvalidData(format!(
                "PSA AES-ECB returned {length} bytes"
            )));
        }
        let mut mask = [0u8; 5];
        mask.copy_from_slice(&output[..5]);
        Ok(mask)
    }
}

impl Drop for PsaHeaderProtectionKey {
    fn drop(&mut self) {
        let _ = unsafe { sys::psa_destroy_key(self.key) };
    }
}

impl CryptoBackend for Esp32P4Crypto {
    fn aead_key(&self, algorithm: AeadAlgorithm, key: &[u8]) -> Result<Box<dyn AeadKey>, Error> {
        if !self.supports_aead(algorithm) {
            return Err(Error::InvalidData(format!(
                "AEAD algorithm is not supported on ESP32-P4: {algorithm:?}"
            )));
        }
        if key.len() != algorithm.key_len() {
            return Err(Error::InvalidData(format!(
                "invalid AEAD key length: {} bytes",
                key.len()
            )));
        }

        let mut attributes = sys::psa_key_attributes_t::default();
        attributes.type_ = PSA_KEY_TYPE_AES;
        attributes.bits = (key.len() * 8) as sys::psa_key_bits_t;
        attributes.policy.usage = PSA_KEY_USAGE_ENCRYPT | PSA_KEY_USAGE_DECRYPT;
        attributes.policy.alg = PSA_ALG_GCM;

        let mut key_id = 0;
        check(unsafe { sys::psa_import_key(&attributes, key.as_ptr(), key.len(), &mut key_id) })?;
        Ok(Box::new(PsaAeadKey { key: key_id }))
    }

    fn header_protection_key(
        &self,
        algorithm: HeaderProtectionAlgorithm,
        key: &[u8],
    ) -> Result<Box<dyn HeaderProtectionKey>, Error> {
        if !self.supports_header_protection(algorithm) {
            return Err(Error::InvalidData(format!(
                "header protection algorithm is not supported on ESP32-P4: {algorithm:?}"
            )));
        }
        if key.len() != algorithm.key_len() {
            return Err(Error::InvalidData(format!(
                "invalid header protection key length: {} bytes",
                key.len()
            )));
        }

        let mut attributes = sys::psa_key_attributes_t::default();
        attributes.type_ = PSA_KEY_TYPE_AES;
        attributes.bits = (key.len() * 8) as sys::psa_key_bits_t;
        attributes.policy.usage = PSA_KEY_USAGE_ENCRYPT;
        attributes.policy.alg = PSA_ALG_ECB_NO_PADDING;

        let mut key_id = 0;
        check(unsafe { sys::psa_import_key(&attributes, key.as_ptr(), key.len(), &mut key_id) })?;
        Ok(Box::new(PsaHeaderProtectionKey { key: key_id }))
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
