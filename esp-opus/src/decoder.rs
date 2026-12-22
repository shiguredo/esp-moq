//! Opus デコーダーの生成・破棄と 1 フレームのデコード

use core::ffi::c_void;

use esp_idf_svc::sys::esp_opus;

use crate::error::Error;
use crate::frame_duration::FrameDuration;

/// esp_audio_codec の成功を表す戻り値
const OK: esp_opus::esp_audio_err_t = esp_opus::esp_audio_err_t_ESP_AUDIO_ERR_OK;
/// 出力バッファーが足りないことを表す戻り値
const BUFF_NOT_ENOUGH: esp_opus::esp_audio_err_t =
    esp_opus::esp_audio_err_t_ESP_AUDIO_ERR_BUFF_NOT_ENOUGH;

/// Opus デコーダーの設定
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecoderConfig {
    /// サンプリングレート (Hz)。8000 / 12000 / 16000 / 24000 / 48000 のいずれか
    pub sample_rate: u32,
    /// チャンネル数 (1 = mono、2 = stereo)
    pub channels: u8,
    /// 入力パケットの 1 フレームの長さ
    ///
    /// `None` の場合はフレーム長を固定せず、最大 60 ms の出力バッファーを
    /// 前提とする (`ESP_OPUS_DEC_FRAME_DURATION_INVALID`)。
    pub frame_duration: Option<FrameDuration>,
    /// 入力パケットが自己区切り形式か
    ///
    /// エンコーダー側の設定と一致させる必要がある。通常の Opus パケットは `false`。
    pub self_delimited: bool,
}

/// デコード後の音声情報
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DecoderInfo {
    /// サンプリングレート (Hz)
    pub sample_rate: u32,
    /// サンプルあたりのビット数
    pub bits_per_sample: u8,
    /// チャンネル数
    pub channels: u8,
    /// 推定ビットレート (ビット毎秒)
    pub bitrate: u32,
    /// 1 フレームのサンプル数
    pub frame_size: u32,
}

/// 1 回のデコード結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodedFrame {
    /// 出力した PCM のサンプル数 (全チャンネル合計)
    pub samples: usize,
    /// 入力パケットから消費したバイト数
    pub consumed: usize,
}

/// Opus デコーダー
///
/// 破棄時には `esp_opus_dec_close` を呼んでハンドルを解放する。
pub struct Decoder {
    handle: *mut c_void,
    config: DecoderConfig,
    info: DecoderInfo,
}

impl Decoder {
    /// 指定した設定で Opus デコーダーを開く
    pub fn new(config: &DecoderConfig) -> Result<Self, Error> {
        if !matches!(config.sample_rate, 8000 | 12000 | 16000 | 24000 | 48000)
            || !matches!(config.channels, 1 | 2)
        {
            return Err(Error::InvalidConfig);
        }

        let mut raw_config: esp_opus::esp_opus_dec_cfg_t = unsafe { core::mem::zeroed() };
        raw_config.sample_rate = config.sample_rate;
        raw_config.channel = config.channels;
        raw_config.frame_duration = config
            .frame_duration
            .map(FrameDuration::to_decoder_raw)
            .unwrap_or(esp_opus::esp_opus_dec_frame_duration_t_ESP_OPUS_DEC_FRAME_DURATION_INVALID);
        raw_config.self_delimited = config.self_delimited;

        let mut handle: *mut c_void = core::ptr::null_mut();
        let err = unsafe {
            esp_opus::esp_opus_dec_open(
                &mut raw_config as *mut _ as *mut c_void,
                core::mem::size_of::<esp_opus::esp_opus_dec_cfg_t>() as u32,
                &mut handle,
            )
        };
        if err != OK || handle.is_null() {
            return Err(Error::Opus {
                operation: "esp_opus_dec_open",
                code: err,
            });
        }

        Ok(Self {
            handle,
            config: *config,
            info: DecoderInfo::default(),
        })
    }

    /// デコーダーの設定を返す
    pub fn config(&self) -> DecoderConfig {
        self.config
    }

    /// 直近のデコードで得た音声情報を返す
    pub fn info(&self) -> DecoderInfo {
        self.info
    }

    /// Opus パケットを 1 フレーム分デコードする
    ///
    /// `packet` は 1 つ以上の Opus フレームを含むパケット、`pcm` は 16 bit の
    /// インターリーブ PCM を書くバッファーである。1 回の呼び出しでデコードした
    /// フレームのサンプル数と消費した入力バイト数を返す。複数フレームを含む
    /// パケットは `consumed` だけ進めて再度呼び出す。
    ///
    /// 出力バッファーが不足した場合は [`Error::OutputBufferTooSmall`] の
    /// `required` バイト以上を確保して再試行する。
    pub fn decode(&mut self, packet: &[u8], pcm: &mut [i16]) -> Result<DecodedFrame, Error> {
        if self.handle.is_null() {
            return Err(Error::NotOpened);
        }
        let packet_len = u32::try_from(packet.len()).map_err(|_| Error::BufferTooLarge)?;
        let pcm_bytes = pcm
            .len()
            .checked_mul(core::mem::size_of::<i16>())
            .and_then(|bytes| u32::try_from(bytes).ok())
            .ok_or(Error::BufferTooLarge)?;

        let mut raw = esp_opus::esp_audio_dec_in_raw_t {
            buffer: packet.as_ptr() as *mut u8,
            len: packet_len,
            consumed: 0,
            frame_recover: esp_opus::esp_audio_dec_recovery_t_ESP_AUDIO_DEC_RECOVERY_NONE,
        };
        let mut out_frame = esp_opus::esp_audio_dec_out_frame_t {
            buffer: pcm.as_mut_ptr() as *mut u8,
            len: pcm_bytes,
            needed_size: 0,
            decoded_size: 0,
        };
        let mut info: esp_opus::esp_audio_dec_info_t = unsafe { core::mem::zeroed() };
        let err = unsafe {
            esp_opus::esp_opus_dec_decode(self.handle, &mut raw, &mut out_frame, &mut info)
        };
        if err == BUFF_NOT_ENOUGH {
            return Err(Error::OutputBufferTooSmall {
                required: out_frame.needed_size as usize,
                actual: pcm_bytes as usize,
            });
        }
        if err != OK {
            return Err(Error::Opus {
                operation: "esp_opus_dec_decode",
                code: err,
            });
        }
        let decoded_size = out_frame.decoded_size as usize;
        if decoded_size % core::mem::size_of::<i16>() != 0 {
            return Err(Error::InvalidDecodedLength {
                bytes: decoded_size,
            });
        }

        self.info = DecoderInfo {
            sample_rate: info.sample_rate,
            bits_per_sample: info.bits_per_sample,
            channels: info.channel,
            bitrate: info.bitrate,
            frame_size: info.frame_size,
        };
        Ok(DecodedFrame {
            samples: decoded_size / core::mem::size_of::<i16>(),
            consumed: raw.consumed as usize,
        })
    }

    /// デコーダーの内部状態をリセットする
    pub fn reset(&mut self) -> Result<(), Error> {
        if self.handle.is_null() {
            return Err(Error::NotOpened);
        }
        let err = unsafe { esp_opus::esp_opus_dec_reset(self.handle) };
        if err != OK {
            return Err(Error::Opus {
                operation: "esp_opus_dec_reset",
                code: err,
            });
        }
        Ok(())
    }
}

// `esp_opus_dec_*` は単一スレッドから順に呼ぶ。ハンドルは生成後に
// ワーカースレッドへ移動して使うため Send を実装する。
unsafe impl Send for Decoder {}

impl Drop for Decoder {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { esp_opus::esp_opus_dec_close(self.handle) };
        }
    }
}
