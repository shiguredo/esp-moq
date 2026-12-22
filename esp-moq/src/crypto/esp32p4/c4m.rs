//! ESP32-P4 の暗号機能を使う C4M (CAT / COSE) の `CoseCrypto` 実装。
//!
//! 署名・検証・ハッシュは ESP-IDF 6 の Mbed TLS 4 / TF-PSA-Crypto が提供する
//! PSA Crypto API を通して行う。`CONFIG_MBEDTLS_HARDWARE_SHA` が有効なので、
//! ハッシュ計算は ESP32-P4 の SHA アクセラレータを使う。ECDSA はチップ
//! revision v1.x でハードウェア署名・検証が無効なため、PSA Crypto のソフトウェア
//! 実装へフォールバックする (ハッシュと MPI は ESP32-P4 のアクセラレータを使う)。
//!
//! Ed25519 はこの ESP-IDF の構成で有効になっていないため、`EdDsa` は
//! `CryptoError::UnsupportedAlgorithm` を返す。

use esp_idf_sys as sys;
use shiguredo_moqt::c4m::cose::Algorithm;
use shiguredo_moqt::c4m::crypto::{CoseCrypto, CoseKey, CryptoError, DigestAlgorithm, EcCurve};

use super::Esp32P4Crypto;

/// PSA Crypto の成功ステータス。
const PSA_SUCCESS: sys::psa_status_t = 0;

// `psa/crypto_values.h` の値。bindgen は関数形式マクロから作られる定数を
// 生成しないため、必要なものだけをこのモジュールに定義する。
const PSA_KEY_TYPE_HMAC: sys::psa_key_type_t = 0x1100;
const PSA_KEY_TYPE_ECC_PUBLIC_KEY_SECP_R1: sys::psa_key_type_t = 0x4112;
const PSA_KEY_TYPE_ECC_KEY_PAIR_SECP_R1: sys::psa_key_type_t = 0x7112;
const PSA_KEY_USAGE_SIGN_MESSAGE: sys::psa_key_usage_t = 0x0000_0400;
const PSA_KEY_USAGE_VERIFY_MESSAGE: sys::psa_key_usage_t = 0x0000_0800;
const PSA_KEY_USAGE_SIGN_HASH: sys::psa_key_usage_t = 0x0000_1000;
const PSA_KEY_USAGE_VERIFY_HASH: sys::psa_key_usage_t = 0x0000_2000;

const PSA_ALG_SHA_256: sys::psa_algorithm_t = 0x0200_0009;
const PSA_ALG_SHA_384: sys::psa_algorithm_t = 0x0200_000a;
const PSA_ALG_SHA_512: sys::psa_algorithm_t = 0x0200_000b;
const PSA_ALG_HMAC_BASE: sys::psa_algorithm_t = 0x0380_0000;
const PSA_ALG_ECDSA_BASE: sys::psa_algorithm_t = 0x0600_0600;

/// ECDSA のアルゴリズムと曲線・ハッシュの対応
struct EcdsaParameters {
    curve: EcCurve,
    psa_hash: sys::psa_algorithm_t,
    psa_algorithm: sys::psa_algorithm_t,
    field_bits: u16,
    hash_len: usize,
}

/// PSA Crypto を初期化する。`Esp32P4Crypto::new` と同じくくりで失敗を返す。
fn ensure_initialized() -> Result<(), CryptoError> {
    Esp32P4Crypto::new().map_err(|_| CryptoError::SigningFailed)?;
    Ok(())
}

/// COSE のアルゴリズムを ECDSA のパラメーターへ対応づける
fn ecdsa_parameters(algorithm: Algorithm) -> Result<EcdsaParameters, CryptoError> {
    let (curve, psa_hash, field_bits, hash_len) = match algorithm {
        Algorithm::Es256 => (EcCurve::P256, PSA_ALG_SHA_256, 256, 32),
        Algorithm::Es384 => (EcCurve::P384, PSA_ALG_SHA_384, 384, 48),
        Algorithm::Es512 => (EcCurve::P521, PSA_ALG_SHA_512, 521, 64),
        _ => return Err(CryptoError::UnsupportedAlgorithm),
    };
    Ok(EcdsaParameters {
        curve,
        psa_hash,
        psa_algorithm: PSA_ALG_ECDSA_BASE | (psa_hash & 0x0000_00ff),
        field_bits,
        hash_len,
    })
}

/// ハッシュのアルゴリズムと出力長の対応を返す
fn hash_parameters(algorithm: DigestAlgorithm) -> (sys::psa_algorithm_t, usize) {
    match algorithm {
        DigestAlgorithm::Sha256 => (PSA_ALG_SHA_256, 32),
        DigestAlgorithm::Sha384 => (PSA_ALG_SHA_384, 48),
        DigestAlgorithm::Sha512 => (PSA_ALG_SHA_512, 64),
    }
}

/// PSA Crypto でメッセージのハッシュを計算する
fn digest_bytes(
    algorithm: sys::psa_algorithm_t,
    message: &[u8],
    expected_len: usize,
) -> Result<Vec<u8>, CryptoError> {
    let mut output = [0u8; 64];
    let mut length = 0usize;
    let status = unsafe {
        sys::psa_hash_compute(
            algorithm,
            message.as_ptr(),
            message.len(),
            output.as_mut_ptr(),
            output.len(),
            &mut length,
        )
    };
    if status != PSA_SUCCESS || length != expected_len {
        return Err(CryptoError::SigningFailed);
    }
    Ok(output[..length].to_vec())
}

/// 対称鍵を取り出す
fn symmetric_key(key: &CoseKey) -> Result<&[u8], CryptoError> {
    match key {
        CoseKey::Symmetric { key } if !key.is_empty() => Ok(key),
        CoseKey::Symmetric { .. } => Err(CryptoError::InvalidKey),
        _ => Err(CryptoError::UnsupportedKey),
    }
}

/// HMAC を計算する
fn hmac_sign(
    hash_algorithm: sys::psa_algorithm_t,
    hash_len: usize,
    key: &CoseKey,
    message: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let key_bytes = symmetric_key(key)?;
    let bits = u16::try_from(
        key_bytes
            .len()
            .checked_mul(8)
            .ok_or(CryptoError::InvalidKey)?,
    )
    .map_err(|_| CryptoError::InvalidKey)?;
    ensure_initialized()?;

    let algorithm = PSA_ALG_HMAC_BASE | (hash_algorithm & 0x0000_00ff);
    let mut attributes = sys::psa_key_attributes_t::default();
    attributes.type_ = PSA_KEY_TYPE_HMAC;
    attributes.bits = bits;
    attributes.policy.usage = PSA_KEY_USAGE_SIGN_MESSAGE | PSA_KEY_USAGE_VERIFY_MESSAGE;
    attributes.policy.alg = algorithm;

    let mut key_id = 0;
    let status = unsafe {
        sys::psa_import_key(
            &attributes,
            key_bytes.as_ptr(),
            key_bytes.len(),
            &mut key_id,
        )
    };
    if status != PSA_SUCCESS {
        return Err(CryptoError::InvalidKey);
    }
    let mut mac = [0u8; 64];
    let mut length = 0usize;
    let status = unsafe {
        sys::psa_mac_compute(
            key_id,
            algorithm,
            message.as_ptr(),
            message.len(),
            mac.as_mut_ptr(),
            mac.len(),
            &mut length,
        )
    };
    unsafe { sys::psa_destroy_key(key_id) };
    if status != PSA_SUCCESS || length != hash_len {
        return Err(CryptoError::SigningFailed);
    }
    Ok(mac[..length].to_vec())
}

/// HMAC を検証する
fn hmac_verify(
    hash_algorithm: sys::psa_algorithm_t,
    hash_len: usize,
    key: &CoseKey,
    message: &[u8],
    signature: &[u8],
) -> Result<(), CryptoError> {
    let key_bytes = symmetric_key(key)?;
    let bits = u16::try_from(
        key_bytes
            .len()
            .checked_mul(8)
            .ok_or(CryptoError::InvalidKey)?,
    )
    .map_err(|_| CryptoError::InvalidKey)?;
    ensure_initialized()?;

    let algorithm = PSA_ALG_HMAC_BASE | (hash_algorithm & 0x0000_00ff);
    let mut attributes = sys::psa_key_attributes_t::default();
    attributes.type_ = PSA_KEY_TYPE_HMAC;
    attributes.bits = bits;
    attributes.policy.usage = PSA_KEY_USAGE_VERIFY_MESSAGE;
    attributes.policy.alg = algorithm;

    let mut key_id = 0;
    let status = unsafe {
        sys::psa_import_key(
            &attributes,
            key_bytes.as_ptr(),
            key_bytes.len(),
            &mut key_id,
        )
    };
    if status != PSA_SUCCESS {
        return Err(CryptoError::InvalidKey);
    }
    if signature.len() != hash_len {
        unsafe { sys::psa_destroy_key(key_id) };
        return Err(CryptoError::SignatureVerificationFailed);
    }
    let status = unsafe {
        sys::psa_mac_verify(
            key_id,
            algorithm,
            message.as_ptr(),
            message.len(),
            signature.as_ptr(),
            signature.len(),
        )
    };
    unsafe { sys::psa_destroy_key(key_id) };
    if status != PSA_SUCCESS {
        return Err(CryptoError::SignatureVerificationFailed);
    }
    Ok(())
}

/// EC2 鍵から SEC1 の非圧縮形式の公開鍵を作る
fn ec2_public_key(curve: EcCurve, x: &[u8], y: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let length = curve.coordinate_length();
    if x.len() != length || y.len() != length {
        return Err(CryptoError::InvalidKey);
    }
    let mut public_key = Vec::with_capacity(1 + length * 2);
    public_key.push(0x04);
    public_key.extend_from_slice(x);
    public_key.extend_from_slice(y);
    Ok(public_key)
}

/// ECDSA の署名を生成する
fn ecdsa_sign(algorithm: Algorithm, key: &CoseKey, message: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let params = ecdsa_parameters(algorithm)?;
    let CoseKey::Ec2 {
        curve,
        x,
        y,
        private_key,
    } = key
    else {
        return Err(CryptoError::UnsupportedKey);
    };
    if *curve != params.curve {
        return Err(CryptoError::UnsupportedKey);
    }
    let coordinate_len = params.curve.coordinate_length();
    let expected_public_key = ec2_public_key(params.curve, x, y)?;
    let private_key = private_key
        .as_deref()
        .ok_or(CryptoError::MissingPrivateKey)?;
    if private_key.len() != coordinate_len {
        return Err(CryptoError::InvalidKey);
    }
    ensure_initialized()?;

    let mut attributes = sys::psa_key_attributes_t::default();
    attributes.type_ = PSA_KEY_TYPE_ECC_KEY_PAIR_SECP_R1;
    attributes.bits = params.field_bits;
    attributes.policy.usage = PSA_KEY_USAGE_SIGN_HASH;
    attributes.policy.alg = params.psa_algorithm;

    let mut key_id = 0;
    let status = unsafe {
        sys::psa_import_key(
            &attributes,
            private_key.as_ptr(),
            private_key.len(),
            &mut key_id,
        )
    };
    if status != PSA_SUCCESS {
        return Err(CryptoError::InvalidKey);
    }

    let result = (|| {
        // 公開鍵の座標が秘密鍵と一致することを確認する。aws-lc-rs 版と同様に、
        // 鍵の公開部分と秘密部分が食い違う入力は InvalidKey として拒否する。
        let mut exported_public_key = [0u8; 133];
        let mut exported_len = 0usize;
        let status = unsafe {
            sys::psa_export_public_key(
                key_id,
                exported_public_key.as_mut_ptr(),
                exported_public_key.len(),
                &mut exported_len,
            )
        };
        if status != PSA_SUCCESS
            || exported_len != expected_public_key.len()
            || exported_public_key[..exported_len] != expected_public_key[..]
        {
            return Err(CryptoError::InvalidKey);
        }

        let hash = digest_bytes(params.psa_hash, message, params.hash_len)?;
        let mut signature = [0u8; 132];
        let mut signature_len = 0usize;
        let status = unsafe {
            sys::psa_sign_hash(
                key_id,
                params.psa_algorithm,
                hash.as_ptr(),
                hash.len(),
                signature.as_mut_ptr(),
                signature.len(),
                &mut signature_len,
            )
        };
        if status != PSA_SUCCESS || signature_len != coordinate_len * 2 {
            return Err(CryptoError::SigningFailed);
        }
        Ok(signature[..signature_len].to_vec())
    })();
    unsafe { sys::psa_destroy_key(key_id) };
    result
}

/// ECDSA の署名を検証する
fn ecdsa_verify(
    algorithm: Algorithm,
    key: &CoseKey,
    message: &[u8],
    signature: &[u8],
) -> Result<(), CryptoError> {
    let params = ecdsa_parameters(algorithm)?;
    let CoseKey::Ec2 { curve, x, y, .. } = key else {
        return Err(CryptoError::UnsupportedKey);
    };
    if *curve != params.curve {
        return Err(CryptoError::UnsupportedKey);
    }
    let coordinate_len = params.curve.coordinate_length();
    let public_key = ec2_public_key(params.curve, x, y)?;
    if signature.len() != coordinate_len * 2 {
        return Err(CryptoError::InvalidSignatureLength);
    }
    ensure_initialized()?;

    let mut attributes = sys::psa_key_attributes_t::default();
    attributes.type_ = PSA_KEY_TYPE_ECC_PUBLIC_KEY_SECP_R1;
    attributes.bits = params.field_bits;
    attributes.policy.usage = PSA_KEY_USAGE_VERIFY_HASH;
    attributes.policy.alg = params.psa_algorithm;

    let mut key_id = 0;
    let status = unsafe {
        sys::psa_import_key(
            &attributes,
            public_key.as_ptr(),
            public_key.len(),
            &mut key_id,
        )
    };
    if status != PSA_SUCCESS {
        return Err(CryptoError::InvalidKey);
    }

    let result = (|| {
        let hash = digest_bytes(params.psa_hash, message, params.hash_len)?;
        let status = unsafe {
            sys::psa_verify_hash(
                key_id,
                params.psa_algorithm,
                hash.as_ptr(),
                hash.len(),
                signature.as_ptr(),
                signature.len(),
            )
        };
        if status != PSA_SUCCESS {
            return Err(CryptoError::SignatureVerificationFailed);
        }
        Ok(())
    })();
    unsafe { sys::psa_destroy_key(key_id) };
    result
}

impl CoseCrypto for Esp32P4Crypto {
    fn sign(
        &self,
        algorithm: Algorithm,
        key: &CoseKey,
        message: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        match algorithm {
            Algorithm::HmacSha256 => hmac_sign(PSA_ALG_SHA_256, 32, key, message),
            Algorithm::HmacSha384 => hmac_sign(PSA_ALG_SHA_384, 48, key, message),
            Algorithm::HmacSha512 => hmac_sign(PSA_ALG_SHA_512, 64, key, message),
            Algorithm::Es256 | Algorithm::Es384 | Algorithm::Es512 => {
                ecdsa_sign(algorithm, key, message)
            }
            Algorithm::EdDsa => Err(CryptoError::UnsupportedAlgorithm),
        }
    }

    fn verify(
        &self,
        algorithm: Algorithm,
        key: &CoseKey,
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), CryptoError> {
        match algorithm {
            Algorithm::HmacSha256 => hmac_verify(PSA_ALG_SHA_256, 32, key, message, signature),
            Algorithm::HmacSha384 => hmac_verify(PSA_ALG_SHA_384, 48, key, message, signature),
            Algorithm::HmacSha512 => hmac_verify(PSA_ALG_SHA_512, 64, key, message, signature),
            Algorithm::Es256 | Algorithm::Es384 | Algorithm::Es512 => {
                ecdsa_verify(algorithm, key, message, signature)
            }
            Algorithm::EdDsa => Err(CryptoError::UnsupportedAlgorithm),
        }
    }

    fn digest(&self, algorithm: DigestAlgorithm, message: &[u8]) -> Result<Vec<u8>, CryptoError> {
        ensure_initialized()?;
        let (psa_algorithm, expected_len) = hash_parameters(algorithm);
        digest_bytes(psa_algorithm, message, expected_len)
    }
}
