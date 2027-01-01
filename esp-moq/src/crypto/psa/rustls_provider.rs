// Copyright 2026 Shiguredo Inc.
// SPDX-License-Identifier: Apache-2.0

//! ESP32-P4 / ESP32-P4X の暗号機能を使う rustls の `CryptoProvider`。
//!
//! TLS 1.3 の `TLS_AES_128_GCM_SHA256` だけを提供する。
//! AES-GCM、AES-ECB (Header Protection)、SHA-256、HMAC-SHA256、HKDF-SHA256 は
//! PSA Crypto 経由でチップの暗号アクセラレータを使う。鍵交換は P-256 の ECDH を
//! 使う。証明書の署名検証は ECDSA P-256 / SHA-256 と ECDSA P-384 / SHA-384 を
//! 提供する。P4X (revision v3.x 以降) は ECDSA ペリフェラルと P-384 ECC を備える
//! ため、PSA Crypto のハードウェア検証を使う。P4 (revision v1.x) にはこれらが
//! 無く、mbedTLS のソフトウェアフォールバックになる。
//!
//! アクセラレータを持たない X25519、RSA、ChaCha20-Poly1305 は提供しない。

use std::sync::Arc;

use esp_idf_sys as sys;
use rustls::crypto::cipher::{
    AeadKey, InboundOpaqueMessage, InboundPlainMessage, Iv, MessageDecrypter, MessageEncrypter,
    Nonce, OutboundOpaqueMessage, OutboundPlainMessage, PrefixedPayload, Tls13AeadAlgorithm,
    UnsupportedOperationError, make_tls13_aad,
};
use rustls::crypto::hash::{Context, Hash, HashAlgorithm, Output};
use rustls::crypto::tls13::{Hkdf, HkdfExpander, OkmBlock, OutputLengthError};
use rustls::crypto::{
    ActiveKeyExchange, CryptoProvider, GetRandomFailed, KeyProvider, SecureRandom, SharedSecret,
    SupportedKxGroup, WebPkiSupportedAlgorithms,
};
use rustls::pki_types::alg_id;
use rustls::pki_types::{
    AlgorithmIdentifier, InvalidSignature, PrivateKeyDer, SignatureVerificationAlgorithm,
};
use rustls::sign::SigningKey;
use rustls::{
    CipherSuite, CipherSuiteCommon, ConnectionTrafficSecrets, Error, NamedGroup, PeerMisbehaved,
    SignatureScheme, SupportedCipherSuite, Tls13CipherSuite, quic,
};
use tobi_core::error::Error as TobiError;
use tobi_crypto::backend::{
    AeadAlgorithm, AeadKey as TobiAeadKey, CryptoBackend, HashAlgorithm as TobiHashAlgorithm,
    HeaderProtectionAlgorithm, HeaderProtectionKey as TobiHeaderProtectionKey,
};
use tobi_quic::tobi_rustls::crypto::TobiCryptoProvider;

use super::Esp32PsaCrypto;

/// P-256 の非圧縮公開鍵の先頭バイト (SEC1)。
const SEC1_UNCOMPRESSED: u8 = 0x04;

/// P-256 の非圧縮公開鍵の長さ (バイト)。
const P256_PUBLIC_KEY_LEN: usize = 65;

/// P-256 の共有秘密と署名の各成分の長さ (バイト)。
const P256_FIELD_LEN: usize = 32;

/// P-384 の非圧縮公開鍵の長さ (バイト)。
const P384_PUBLIC_KEY_LEN: usize = 97;

/// P-384 の署名の各成分の長さ (バイト)。
const P384_FIELD_LEN: usize = 48;

// `psa/crypto_values.h` の値。
const PSA_KEY_TYPE_ECC_PUBLIC_KEY_SECP_R1: sys::psa_key_type_t = 0x4112;
const PSA_KEY_TYPE_ECC_KEY_PAIR_SECP_R1: sys::psa_key_type_t = 0x7112;
const PSA_KEY_USAGE_EXPORT: sys::psa_key_usage_t = 0x0000_0001;
const PSA_KEY_USAGE_DERIVE: sys::psa_key_usage_t = 0x0000_4000;
const PSA_KEY_USAGE_VERIFY_HASH: sys::psa_key_usage_t = 0x0000_2000;
const PSA_ALG_ECDH: sys::psa_algorithm_t = 0x0902_0000;
const PSA_ALG_ECDSA_SHA_256: sys::psa_algorithm_t = 0x0600_0600 | (0x0200_0009 & 0x0000_00ff);
const PSA_ALG_SHA_384: sys::psa_algorithm_t = 0x0200_000a;
const PSA_ALG_ECDSA_SHA_384: sys::psa_algorithm_t = 0x0600_0600 | (PSA_ALG_SHA_384 & 0x0000_00ff);

/// PSA Crypto のステータスが成功かどうかを調べ、失敗なら rustls のエラーにする。
fn psa_result(status: sys::psa_status_t) -> Result<(), Error> {
    if status == 0 {
        Ok(())
    } else {
        Err(Error::General(format!("PSA Crypto error: {status:#x}")))
    }
}

/// tobi のエラーを rustls のエラーにする。
fn tobi_error(error: TobiError) -> Error {
    Error::General(format!("PSA Crypto: {error}"))
}

/// 12 バイトの IV を配列へ写す。
fn iv_bytes(iv: &Iv) -> [u8; 12] {
    let mut bytes = [0u8; 12];
    bytes.copy_from_slice(iv.as_ref());
    bytes
}

/// rustls の鍵素材から tobi の AEAD 鍵を作る。
fn aead_key(algorithm: AeadAlgorithm, key: &[u8]) -> Result<Box<dyn TobiAeadKey>, Error> {
    Esp32PsaCrypto.aead_key(algorithm, key).map_err(tobi_error)
}

/// rustls の鍵素材から tobi の Header Protection 鍵を作る。
fn header_protection_key(
    algorithm: HeaderProtectionAlgorithm,
    key: &[u8],
) -> Result<Box<dyn TobiHeaderProtectionKey>, Error> {
    Esp32PsaCrypto
        .header_protection_key(algorithm, key)
        .map_err(tobi_error)
}

// --- SHA-256 ---

#[derive(Debug)]
struct PsaSha256;

impl Hash for PsaSha256 {
    fn start(&self) -> Box<dyn Context> {
        Box::new(PsaSha256Context { data: Vec::new() })
    }

    fn hash(&self, data: &[u8]) -> Output {
        let digest = Esp32PsaCrypto
            .sha256(data)
            .expect("PSA Crypto SHA-256 should not fail");
        Output::new(&digest)
    }

    fn output_len(&self) -> usize {
        32
    }

    fn algorithm(&self) -> HashAlgorithm {
        HashAlgorithm::SHA256
    }
}

/// SHA-256 の逐次計算。SHA アクセラレータは一括計算で使う。
#[derive(Debug)]
struct PsaSha256Context {
    data: Vec<u8>,
}

impl Context for PsaSha256Context {
    fn fork_finish(&self) -> Output {
        PsaSha256.hash(&self.data)
    }

    fn fork(&self) -> Box<dyn Context> {
        Box::new(Self {
            data: self.data.clone(),
        })
    }

    fn finish(self: Box<Self>) -> Output {
        PsaSha256.hash(&self.data)
    }

    fn update(&mut self, data: &[u8]) {
        self.data.extend_from_slice(data);
    }
}

static PSA_SHA256: PsaSha256 = PsaSha256;

// --- HMAC-SHA256 / HKDF-SHA256 ---

/// PSA Crypto の HMAC と HKDF を使う、rustls の HKDF 実装。
struct PsaHkdfSha256;

impl Hkdf for PsaHkdfSha256 {
    fn extract_from_zero_ikm(&self, salt: Option<&[u8]>) -> Box<dyn HkdfExpander> {
        let zero_ikm = [0u8; 32];
        let prk_output = Esp32PsaCrypto
            .hkdf_extract(TobiHashAlgorithm::Sha256, salt.unwrap_or(&[]), &zero_ikm)
            .expect("PSA Crypto HKDF-Extract should not fail");
        let mut prk = [0u8; 32];
        prk.copy_from_slice(prk_output.as_slice());
        Box::new(PsaHkdfExpander { prk })
    }

    fn extract_from_secret(&self, salt: Option<&[u8]>, secret: &[u8]) -> Box<dyn HkdfExpander> {
        let prk_output = Esp32PsaCrypto
            .hkdf_extract(TobiHashAlgorithm::Sha256, salt.unwrap_or(&[]), secret)
            .expect("PSA Crypto HKDF-Extract should not fail");
        let mut prk = [0u8; 32];
        prk.copy_from_slice(prk_output.as_slice());
        Box::new(PsaHkdfExpander { prk })
    }

    fn expander_for_okm(&self, okm: &OkmBlock) -> Box<dyn HkdfExpander> {
        let mut prk = [0u8; 32];
        prk.copy_from_slice(okm.as_ref());
        Box::new(PsaHkdfExpander { prk })
    }

    fn hmac_sign(&self, key: &OkmBlock, message: &[u8]) -> rustls::crypto::hmac::Tag {
        let mac = Esp32PsaCrypto
            .hmac(TobiHashAlgorithm::Sha256, key.as_ref(), message)
            .expect("PSA Crypto HMAC-SHA256 should not fail");
        rustls::crypto::hmac::Tag::new(mac.as_slice())
    }
}

struct PsaHkdfExpander {
    prk: [u8; 32],
}

impl HkdfExpander for PsaHkdfExpander {
    fn expand_slice(&self, info: &[&[u8]], output: &mut [u8]) -> Result<(), OutputLengthError> {
        Esp32PsaCrypto
            .hkdf_expand(TobiHashAlgorithm::Sha256, &self.prk, info, output)
            .map_err(|_| OutputLengthError)
    }

    fn expand_block(&self, info: &[&[u8]]) -> OkmBlock {
        let mut output = [0u8; 32];
        self.expand_slice(info, &mut output)
            .expect("SHA-256 output always fits");
        OkmBlock::new(&output)
    }

    fn hash_len(&self) -> usize {
        32
    }
}

static PSA_HKDF_SHA256: PsaHkdfSha256 = PsaHkdfSha256;

// --- TLS 1.3 の AEAD (AES-128-GCM) ---

struct PsaAes128GcmAead;

impl Tls13AeadAlgorithm for PsaAes128GcmAead {
    fn encrypter(&self, key: AeadKey, iv: Iv) -> Box<dyn MessageEncrypter> {
        Box::new(PsaMessageEncrypter {
            aead: aead_key(AeadAlgorithm::Aes128Gcm, key.as_ref())
                .expect("rustls supplies a valid AES-128-GCM key"),
            iv: iv_bytes(&iv),
        })
    }

    fn decrypter(&self, key: AeadKey, iv: Iv) -> Box<dyn MessageDecrypter> {
        Box::new(PsaMessageDecrypter {
            aead: aead_key(AeadAlgorithm::Aes128Gcm, key.as_ref())
                .expect("rustls supplies a valid AES-128-GCM key"),
            iv: iv_bytes(&iv),
        })
    }

    fn key_len(&self) -> usize {
        16
    }

    fn extract_keys(
        &self,
        key: AeadKey,
        iv: Iv,
    ) -> Result<ConnectionTrafficSecrets, UnsupportedOperationError> {
        Ok(ConnectionTrafficSecrets::Aes128Gcm { key, iv })
    }
}

struct PsaMessageEncrypter {
    aead: Box<dyn TobiAeadKey>,
    iv: [u8; 12],
}

impl MessageEncrypter for PsaMessageEncrypter {
    fn encrypt(
        &mut self,
        msg: OutboundPlainMessage<'_>,
        seq: u64,
    ) -> Result<OutboundOpaqueMessage, Error> {
        let total_len = self.encrypted_payload_len(msg.payload.len());
        let mut plaintext = Vec::with_capacity(total_len);
        msg.payload.copy_to_vec(&mut plaintext);
        plaintext.extend_from_slice(&msg.typ.to_array());

        let nonce = Nonce::new(&Iv::from(self.iv), seq).0;
        let aad = make_tls13_aad(total_len);
        let tag = self
            .aead
            .seal_in_place_separate_tag(&nonce, &aad, &mut plaintext)
            .map_err(tobi_error)?;
        plaintext.extend_from_slice(&tag);

        let mut payload = PrefixedPayload::with_capacity(total_len);
        payload.extend_from_slice(&plaintext);
        Ok(OutboundOpaqueMessage::new(
            rustls::ContentType::ApplicationData,
            rustls::ProtocolVersion::TLSv1_2,
            payload,
        ))
    }

    fn encrypted_payload_len(&self, payload_len: usize) -> usize {
        payload_len + 1 + 16
    }
}

struct PsaMessageDecrypter {
    aead: Box<dyn TobiAeadKey>,
    iv: [u8; 12],
}

impl MessageDecrypter for PsaMessageDecrypter {
    fn decrypt<'a>(
        &mut self,
        mut msg: InboundOpaqueMessage<'a>,
        seq: u64,
    ) -> Result<InboundPlainMessage<'a>, Error> {
        let payload = msg.payload.as_mut();
        if payload.len() < 16 {
            return Err(Error::DecryptError);
        }

        let nonce = Nonce::new(&Iv::from(self.iv), seq).0;
        let aad = make_tls13_aad(payload.len());
        let plain_len = self
            .aead
            .open_in_place(&nonce, &aad, payload)
            .map_err(|_| Error::DecryptError)?;
        msg.payload.truncate(plain_len);
        msg.into_tls13_unpadded_message()
    }
}

static PSA_AES_128_GCM_AEAD: PsaAes128GcmAead = PsaAes128GcmAead;

// --- QUIC のパケット保護と Header Protection ---

struct PsaQuicAes128Gcm;

impl quic::Algorithm for PsaQuicAes128Gcm {
    fn packet_key(&self, key: AeadKey, iv: Iv) -> Box<dyn quic::PacketKey> {
        Box::new(PsaQuicPacketKey {
            aead: aead_key(AeadAlgorithm::Aes128Gcm, key.as_ref())
                .expect("rustls supplies a valid AES-128-GCM key"),
            iv: iv_bytes(&iv),
        })
    }

    fn header_protection_key(&self, key: AeadKey) -> Box<dyn quic::HeaderProtectionKey> {
        Box::new(PsaQuicHeaderProtectionKey {
            key: header_protection_key(HeaderProtectionAlgorithm::Aes128, key.as_ref())
                .expect("rustls supplies a valid AES-128 header protection key"),
        })
    }

    fn aead_key_len(&self) -> usize {
        16
    }
}

struct PsaQuicPacketKey {
    aead: Box<dyn TobiAeadKey>,
    iv: [u8; 12],
}

impl quic::PacketKey for PsaQuicPacketKey {
    fn encrypt_in_place(
        &self,
        packet_number: u64,
        header: &[u8],
        payload: &mut [u8],
    ) -> Result<quic::Tag, Error> {
        let nonce = Nonce::new(&Iv::from(self.iv), packet_number).0;
        let tag = self
            .aead
            .seal_in_place_separate_tag(&nonce, header, payload)
            .map_err(|_| Error::EncryptError)?;
        Ok(quic::Tag::from(&tag[..]))
    }

    fn encrypt_in_place_for_path(
        &self,
        path_id: u32,
        packet_number: u64,
        header: &[u8],
        payload: &mut [u8],
    ) -> Result<quic::Tag, Error> {
        let nonce = Nonce::for_path(path_id, &Iv::from(self.iv), packet_number).0;
        let tag = self
            .aead
            .seal_in_place_separate_tag(&nonce, header, payload)
            .map_err(|_| Error::EncryptError)?;
        Ok(quic::Tag::from(&tag[..]))
    }

    fn decrypt_in_place<'a>(
        &self,
        packet_number: u64,
        header: &[u8],
        payload: &'a mut [u8],
    ) -> Result<&'a [u8], Error> {
        let nonce = Nonce::new(&Iv::from(self.iv), packet_number).0;
        let length = self
            .aead
            .open_in_place(&nonce, header, payload)
            .map_err(|_| Error::DecryptError)?;
        Ok(&payload[..length])
    }

    fn decrypt_in_place_for_path<'a>(
        &self,
        path_id: u32,
        packet_number: u64,
        header: &[u8],
        payload: &'a mut [u8],
    ) -> Result<&'a [u8], Error> {
        let nonce = Nonce::for_path(path_id, &Iv::from(self.iv), packet_number).0;
        let length = self
            .aead
            .open_in_place(&nonce, header, payload)
            .map_err(|_| Error::DecryptError)?;
        Ok(&payload[..length])
    }

    fn tag_len(&self) -> usize {
        16
    }

    fn confidentiality_limit(&self) -> u64 {
        // RFC 9001 Section B.1.1
        1 << 23
    }

    fn integrity_limit(&self) -> u64 {
        // RFC 9001 Section B.1.2
        1 << 52
    }
}

struct PsaQuicHeaderProtectionKey {
    key: Box<dyn TobiHeaderProtectionKey>,
}

impl PsaQuicHeaderProtectionKey {
    /// Header Protection のマスクを first byte とパケット番号へ適用する
    /// (RFC 9001 Section 5.4.1)。
    fn xor_in_place(
        &self,
        sample: &[u8],
        first: &mut u8,
        packet_number: &mut [u8],
        masked: bool,
    ) -> Result<(), Error> {
        let sample: &[u8; 16] = sample
            .try_into()
            .map_err(|_| Error::General("sample of invalid length".into()))?;
        let mask = self
            .key
            .mask(sample)
            .map_err(|_| Error::General("header protection mask generation failed".into()))?;
        let (first_mask, pn_mask) = mask.split_first().expect("mask is 5 bytes");
        if packet_number.len() > pn_mask.len() {
            return Err(Error::General("packet number too long".into()));
        }

        const LONG_HEADER_FORM: u8 = 0x80;
        let bits = if *first & LONG_HEADER_FORM == LONG_HEADER_FORM {
            0x0f
        } else {
            0x1f
        };

        // 解除時はマスクを外した後の長さビットを使い、適用時は外す前の長さビットを使う。
        let first_plain = if masked {
            *first ^ (first_mask & bits)
        } else {
            *first
        };
        let pn_len = (first_plain & 0x03) as usize + 1;

        *first ^= first_mask & bits;
        for (dst, mask_byte) in packet_number.iter_mut().zip(pn_mask).take(pn_len) {
            *dst ^= mask_byte;
        }
        Ok(())
    }
}

impl quic::HeaderProtectionKey for PsaQuicHeaderProtectionKey {
    fn encrypt_in_place(
        &self,
        sample: &[u8],
        first: &mut u8,
        packet_number: &mut [u8],
    ) -> Result<(), Error> {
        self.xor_in_place(sample, first, packet_number, false)
    }

    fn decrypt_in_place(
        &self,
        sample: &[u8],
        first: &mut u8,
        packet_number: &mut [u8],
    ) -> Result<(), Error> {
        self.xor_in_place(sample, first, packet_number, true)
    }

    fn sample_len(&self) -> usize {
        16
    }
}

static PSA_QUIC_AES_128_GCM: PsaQuicAes128Gcm = PsaQuicAes128Gcm;

// --- P-256 ECDH (ECC アクセラレータを使う) ---

#[derive(Debug)]
struct PsaP256Kx;

impl SupportedKxGroup for PsaP256Kx {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        let kx = PsaP256KeyExchange::generate()?;
        Ok(Box::new(kx))
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::secp256r1
    }
}

struct PsaP256KeyExchange {
    key: sys::mbedtls_svc_key_id_t,
    public_key: [u8; P256_PUBLIC_KEY_LEN],
}

impl PsaP256KeyExchange {
    fn generate() -> Result<Self, Error> {
        let mut attributes = sys::psa_key_attributes_t::default();
        attributes.type_ = PSA_KEY_TYPE_ECC_KEY_PAIR_SECP_R1;
        attributes.bits = 256;
        attributes.policy.usage = PSA_KEY_USAGE_DERIVE | PSA_KEY_USAGE_EXPORT;
        attributes.policy.alg = PSA_ALG_ECDH;

        let mut key = 0;
        psa_result(unsafe { sys::psa_generate_key(&attributes, &mut key) })?;

        let mut public_key = [0u8; P256_PUBLIC_KEY_LEN];
        let mut length = 0usize;
        let status = unsafe {
            sys::psa_export_public_key(key, public_key.as_mut_ptr(), public_key.len(), &mut length)
        };
        if let Err(error) = psa_result(status) {
            let _ = unsafe { sys::psa_destroy_key(key) };
            return Err(error);
        }
        if length != P256_PUBLIC_KEY_LEN {
            let _ = unsafe { sys::psa_destroy_key(key) };
            return Err(Error::General(format!(
                "unexpected P-256 public key length: {length}"
            )));
        }

        Ok(Self { key, public_key })
    }

    fn agree(&self, peer_public_key: &[u8]) -> Result<SharedSecret, Error> {
        if peer_public_key.len() != P256_PUBLIC_KEY_LEN || peer_public_key[0] != SEC1_UNCOMPRESSED {
            return Err(Error::from(PeerMisbehaved::InvalidKeyShare));
        }

        let mut secret = [0u8; P256_FIELD_LEN];
        let mut length = 0usize;
        psa_result(unsafe {
            sys::psa_raw_key_agreement(
                PSA_ALG_ECDH,
                self.key,
                peer_public_key.as_ptr(),
                peer_public_key.len(),
                secret.as_mut_ptr(),
                secret.len(),
                &mut length,
            )
        })?;
        if length != P256_FIELD_LEN {
            return Err(Error::General(format!(
                "unexpected P-256 shared secret length: {length}"
            )));
        }
        Ok(SharedSecret::from(&secret[..]))
    }
}

impl ActiveKeyExchange for PsaP256KeyExchange {
    fn complete(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, Error> {
        self.agree(peer_pub_key)
    }

    fn pub_key(&self) -> &[u8] {
        &self.public_key
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::secp256r1
    }
}

impl Drop for PsaP256KeyExchange {
    fn drop(&mut self) {
        let _ = unsafe { sys::psa_destroy_key(self.key) };
    }
}

static PSA_P256_KX: PsaP256Kx = PsaP256Kx;

// --- ECDSA P-256 の署名検証 ---

#[derive(Debug)]
struct PsaEcdsaP256Sha256;

impl SignatureVerificationAlgorithm for PsaEcdsaP256Sha256 {
    fn public_key_alg_id(&self) -> AlgorithmIdentifier {
        alg_id::ECDSA_P256
    }

    fn signature_alg_id(&self) -> AlgorithmIdentifier {
        alg_id::ECDSA_SHA256
    }

    fn verify_signature(
        &self,
        public_key: &[u8],
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), InvalidSignature> {
        verify_ecdsa_p256_sha256(public_key, message, signature).map_err(|_| InvalidSignature)
    }
}

static PSA_ECDSA_P256_SHA256: PsaEcdsaP256Sha256 = PsaEcdsaP256Sha256;

/// ECDSA P-384 / SHA-384 の署名検証アルゴリズム。
///
/// P4X (revision v3.x 以降) はハードウェア ECDSA 検証を使う。P4 (revision v1.x)
/// は P-384 の ECC アクセラレータが無いため、mbedTLS のソフトウェアフォールバックで
/// 検証する。
#[derive(Debug)]
struct PsaEcdsaP384Sha384;

impl SignatureVerificationAlgorithm for PsaEcdsaP384Sha384 {
    fn public_key_alg_id(&self) -> AlgorithmIdentifier {
        alg_id::ECDSA_P384
    }

    fn signature_alg_id(&self) -> AlgorithmIdentifier {
        alg_id::ECDSA_SHA384
    }

    fn verify_signature(
        &self,
        public_key: &[u8],
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), InvalidSignature> {
        verify_ecdsa_p384_sha384(public_key, message, signature).map_err(|_| InvalidSignature)
    }
}

static PSA_ECDSA_P384_SHA384: PsaEcdsaP384Sha384 = PsaEcdsaP384Sha384;

/// TLS / X.509 の ECDSA 署名 (DER の SEQUENCE { r INTEGER, s INTEGER }) を
/// PSA Crypto が使う固定長の r || s 形式へ変換する。
fn der_ecdsa_to_raw(signature: &[u8], field_len: usize) -> Option<Vec<u8>> {
    fn read_length(input: &[u8], pos: &mut usize) -> Option<usize> {
        let first = *input.get(*pos)?;
        *pos += 1;
        if first & 0x80 == 0 {
            return Some(first as usize);
        }
        let count = (first & 0x7f) as usize;
        if count == 0 || count > 2 {
            return None;
        }
        let mut length = 0usize;
        for _ in 0..count {
            length = (length << 8) | *input.get(*pos)? as usize;
            *pos += 1;
        }
        Some(length)
    }

    fn read_integer<'a>(input: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
        if *input.get(*pos)? != 0x02 {
            return None;
        }
        *pos += 1;
        let length = read_length(input, pos)?;
        let end = pos.checked_add(length)?;
        let bytes = input.get(*pos..end)?;
        *pos = end;
        Some(bytes)
    }

    fn copy_integer(source: &[u8], destination: &mut [u8]) -> Option<()> {
        // 最上位ビットが立つと負の整数になる。DER では正の整数の先頭に 0x00 が
        // 付くので、その 0x00 を除いてから右寄せで写す。
        if source.is_empty() || source[0] & 0x80 != 0 {
            return None;
        }
        let source = if source.len() > 1 && source[0] == 0 {
            &source[1..]
        } else {
            source
        };
        if source.len() > destination.len() {
            return None;
        }
        let offset = destination.len() - source.len();
        destination[offset..].copy_from_slice(source);
        Some(())
    }

    let mut pos = 0usize;
    if *signature.first()? != 0x30 {
        return None;
    }
    pos += 1;
    let sequence_len = read_length(signature, &mut pos)?;
    if pos.checked_add(sequence_len)? != signature.len() {
        return None;
    }
    let r = read_integer(signature, &mut pos)?;
    let s = read_integer(signature, &mut pos)?;
    if pos != signature.len() {
        return None;
    }

    let mut raw = vec![0u8; field_len * 2];
    copy_integer(r, &mut raw[..field_len])?;
    copy_integer(s, &mut raw[field_len..])?;
    Some(raw)
}

/// ECDSA P-256 / SHA-256 の署名を PSA Crypto で検証する。
fn verify_ecdsa_p256_sha256(
    public_key: &[u8],
    message: &[u8],
    signature: &[u8],
) -> Result<(), Error> {
    if public_key.len() != P256_PUBLIC_KEY_LEN || public_key[0] != SEC1_UNCOMPRESSED {
        return Err(Error::General("invalid P-256 public key".into()));
    }
    let raw_signature = der_ecdsa_to_raw(signature, P256_FIELD_LEN)
        .ok_or_else(|| Error::General("invalid ECDSA DER signature".into()))?;

    let hash = Esp32PsaCrypto.sha256(message).map_err(tobi_error)?;

    let mut attributes = sys::psa_key_attributes_t::default();
    attributes.type_ = PSA_KEY_TYPE_ECC_PUBLIC_KEY_SECP_R1;
    attributes.bits = 256;
    attributes.policy.usage = PSA_KEY_USAGE_VERIFY_HASH;
    attributes.policy.alg = PSA_ALG_ECDSA_SHA_256;

    let mut key = 0;
    psa_result(unsafe {
        sys::psa_import_key(&attributes, public_key.as_ptr(), public_key.len(), &mut key)
    })?;
    let status = unsafe {
        sys::psa_verify_hash(
            key,
            PSA_ALG_ECDSA_SHA_256,
            hash.as_ptr(),
            hash.len(),
            raw_signature.as_ptr(),
            raw_signature.len(),
        )
    };
    let _ = unsafe { sys::psa_destroy_key(key) };
    psa_result(status)
}

/// ECDSA P-384 / SHA-384 の署名を PSA Crypto で検証する。
fn verify_ecdsa_p384_sha384(
    public_key: &[u8],
    message: &[u8],
    signature: &[u8],
) -> Result<(), Error> {
    if public_key.len() != P384_PUBLIC_KEY_LEN || public_key[0] != SEC1_UNCOMPRESSED {
        return Err(Error::General("invalid P-384 public key".into()));
    }
    let raw_signature = der_ecdsa_to_raw(signature, P384_FIELD_LEN)
        .ok_or_else(|| Error::General("invalid ECDSA DER signature".into()))?;

    let hash = Esp32PsaCrypto.sha384(message).map_err(tobi_error)?;

    let mut attributes = sys::psa_key_attributes_t::default();
    attributes.type_ = PSA_KEY_TYPE_ECC_PUBLIC_KEY_SECP_R1;
    attributes.bits = 384;
    attributes.policy.usage = PSA_KEY_USAGE_VERIFY_HASH;
    attributes.policy.alg = PSA_ALG_ECDSA_SHA_384;

    let mut key = 0;
    psa_result(unsafe {
        sys::psa_import_key(&attributes, public_key.as_ptr(), public_key.len(), &mut key)
    })?;
    let status = unsafe {
        sys::psa_verify_hash(
            key,
            PSA_ALG_ECDSA_SHA_384,
            hash.as_ptr(),
            hash.len(),
            raw_signature.as_ptr(),
            raw_signature.len(),
        )
    };
    let _ = unsafe { sys::psa_destroy_key(key) };
    psa_result(status)
}

/// 対応する署名検証アルゴリズム。ECDSA P-256 / SHA-256 と P-384 / SHA-384 を提供する。
const SIGNATURE_VERIFICATION_ALGORITHMS: WebPkiSupportedAlgorithms = WebPkiSupportedAlgorithms {
    all: &[&PSA_ECDSA_P256_SHA256, &PSA_ECDSA_P384_SHA384],
    mapping: &[
        (
            SignatureScheme::ECDSA_NISTP256_SHA256,
            &[&PSA_ECDSA_P256_SHA256],
        ),
        (
            SignatureScheme::ECDSA_NISTP384_SHA384,
            &[&PSA_ECDSA_P384_SHA384],
        ),
    ],
};

/// 乱数は PSA Crypto の `psa_generate_random` を使う (チップの TRNG を利用する)。
#[derive(Debug)]
struct PsaSecureRandom;

impl SecureRandom for PsaSecureRandom {
    fn fill(&self, buf: &mut [u8]) -> Result<(), GetRandomFailed> {
        let status = unsafe { sys::psa_generate_random(buf.as_mut_ptr(), buf.len()) };
        if status == 0 {
            Ok(())
        } else {
            Err(GetRandomFailed)
        }
    }
}

static PSA_SECURE_RANDOM: PsaSecureRandom = PsaSecureRandom;

/// 秘密鍵の読み込みにはまだ対応しない。クライアントの証明書検証では使われない。
#[derive(Debug)]
struct UnsupportedKeyProvider;

impl KeyProvider for UnsupportedKeyProvider {
    fn load_private_key(
        &self,
        _key_der: PrivateKeyDer<'static>,
    ) -> Result<Arc<dyn SigningKey>, Error> {
        Err(Error::General(
            "loading private keys is not supported by the ESP32-P4/P4X provider".into(),
        ))
    }
}

static UNSUPPORTED_KEY_PROVIDER: UnsupportedKeyProvider = UnsupportedKeyProvider;

// --- TLS 1.3 の cipher suite ---

static TLS13_AES_128_GCM_SHA256_SUITE: Tls13CipherSuite = Tls13CipherSuite {
    common: CipherSuiteCommon {
        suite: CipherSuite::TLS13_AES_128_GCM_SHA256,
        hash_provider: &PSA_SHA256,
        confidentiality_limit: 1 << 24,
    },
    hkdf_provider: &PSA_HKDF_SHA256,
    aead_alg: &PSA_AES_128_GCM_AEAD,
    quic: Some(&PSA_QUIC_AES_128_GCM),
};

/// ESP32-P4 / ESP32-P4X の暗号アクセラレータを使う rustls の `CryptoProvider` を作る。
///
/// 提供するのは `TLS_AES_128_GCM_SHA256` だけである。PSA Crypto の初期化も行うので、
/// 返した provider は `Esp32PsaCrypto::new()` を呼び直さずに使える。
pub fn rustls_crypto_provider() -> Result<CryptoProvider, Error> {
    Esp32PsaCrypto::new().map_err(tobi_error)?;
    Ok(CryptoProvider {
        cipher_suites: vec![SupportedCipherSuite::Tls13(&TLS13_AES_128_GCM_SHA256_SUITE)],
        kx_groups: vec![&PSA_P256_KX],
        signature_verification_algorithms: SIGNATURE_VERIFICATION_ALGORITHMS,
        secure_random: &PSA_SECURE_RANDOM,
        key_provider: &UNSUPPORTED_KEY_PROVIDER,
    })
}

/// ESP32-P4 / ESP32-P4X の暗号バックエンドを使う tobi の `TobiCryptoProvider` を作る。
///
/// `TobiCryptoProvider::new` が AEAD / ハッシュ / HKDF / QUIC パケット保護を
/// `Esp32PsaCrypto` 経由で構築する。提供する暗号スイートは
/// `TLS_AES_128_GCM_SHA256` だけに限定し、鍵交換は P-256、署名検証は
/// ECDSA P-256 / SHA-256 と P-384 / SHA-384 を使う。
///
/// PSA Crypto の初期化も `Esp32PsaCrypto::new()` で行う。
pub fn crypto_provider() -> Result<Arc<TobiCryptoProvider>, TobiError> {
    let backend: Arc<dyn CryptoBackend> = Arc::new(Esp32PsaCrypto::new()?);
    TobiCryptoProvider::new(
        backend,
        vec![&PSA_P256_KX],
        SIGNATURE_VERIFICATION_ALGORITHMS,
        &UNSUPPORTED_KEY_PROVIDER,
        Some(&[CipherSuite::TLS13_AES_128_GCM_SHA256]),
    )
}
