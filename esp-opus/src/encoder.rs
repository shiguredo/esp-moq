//! Opus エンコーダーの生成・破棄と 1 フレームのエンコード

use core::ffi::c_void;

use esp_idf_svc::sys::esp_opus;

use crate::error::Error;
use crate::frame_duration::FrameDuration;

/// esp_audio_codec の成功を表す戻り値
const OK: esp_opus::esp_audio_err_t = esp_opus::esp_audio_err_t_ESP_AUDIO_ERR_OK;

/// エンコーダーの用途
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Application {
    /// 音楽向け (デコード結果を入力に近づける)
    Audio,
    /// VoIP 向け (聞き取りやすさを優先する)
    Voip,
    /// 低遅延向け
    LowDelay,
}

impl Application {
    /// esp_opus_enc_application_t の値に変換する
    fn to_raw(self) -> esp_opus::esp_opus_enc_application_t {
        match self {
            Application::Audio => {
                esp_opus::esp_opus_enc_application_t_ESP_OPUS_ENC_APPLICATION_AUDIO
            }
            Application::Voip => esp_opus::esp_opus_enc_application_t_ESP_OPUS_ENC_APPLICATION_VOIP,
            Application::LowDelay => {
                esp_opus::esp_opus_enc_application_t_ESP_OPUS_ENC_APPLICATION_LOWDELAY
            }
        }
    }
}

/// Opus エンコーダーの設定
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderConfig {
    /// サンプリングレート (Hz)。8000 / 12000 / 16000 / 24000 / 48000 のいずれか
    pub sample_rate: u32,
    /// チャンネル数 (1 = mono、2 = stereo)
    pub channels: u8,
    /// 目標ビットレート (ビット毎秒)
    pub bitrate: u32,
    /// 1 フレームの長さ
    pub frame_duration: FrameDuration,
    /// エンコーダーの用途
    pub application: Application,
    /// エンコードの複雑さ (0〜10)
    pub complexity: u8,
    /// 帯域内前方誤り訂正 (FEC) を有効にするか
    pub fec: bool,
    /// 無音時に送信を止める DTX を有効にするか
    pub dtx: bool,
    /// 可変ビットレート (VBR) を有効にするか
    pub vbr: bool,
}

/// Opus エンコーダー
///
/// 破棄時には `esp_opus_enc_close` を呼んでハンドルを解放する。
pub struct Encoder {
    handle: *mut c_void,
    input_size: usize,
    output_size: usize,
}

impl Encoder {
    /// 指定した設定で Opus エンコーダーを開く
    pub fn new(config: &EncoderConfig) -> Result<Self, Error> {
        if !matches!(config.sample_rate, 8000 | 12000 | 16000 | 24000 | 48000)
            || !matches!(config.channels, 1 | 2)
            || config.bitrate == 0
            || config.complexity > 10
        {
            return Err(Error::InvalidConfig);
        }

        let mut raw_config: esp_opus::esp_opus_enc_config_t = unsafe { core::mem::zeroed() };
        raw_config.sample_rate = config.sample_rate as core::ffi::c_int;
        raw_config.channel = core::ffi::c_int::from(config.channels);
        raw_config.bits_per_sample = 16;
        raw_config.bitrate = config.bitrate as core::ffi::c_int;
        raw_config.frame_duration = config.frame_duration.to_encoder_raw();
        raw_config.application_mode = config.application.to_raw();
        raw_config.complexity = core::ffi::c_int::from(config.complexity);
        raw_config.enable_fec = config.fec;
        raw_config.enable_dtx = config.dtx;
        raw_config.enable_vbr = config.vbr;

        let mut handle: *mut c_void = core::ptr::null_mut();
        let err = unsafe {
            esp_opus::esp_opus_enc_open(
                &mut raw_config as *mut _ as *mut c_void,
                core::mem::size_of::<esp_opus::esp_opus_enc_config_t>() as u32,
                &mut handle,
            )
        };
        if err != OK || handle.is_null() {
            return Err(Error::Opus {
                operation: "esp_opus_enc_open",
                code: err,
            });
        }

        let mut in_size: core::ffi::c_int = 0;
        let mut out_size: core::ffi::c_int = 0;
        let err =
            unsafe { esp_opus::esp_opus_enc_get_frame_size(handle, &mut in_size, &mut out_size) };
        if err != OK {
            unsafe { esp_opus::esp_opus_enc_close(handle) };
            return Err(Error::Opus {
                operation: "esp_opus_enc_get_frame_size",
                code: err,
            });
        }
        if in_size <= 0 || out_size <= 0 {
            unsafe { esp_opus::esp_opus_enc_close(handle) };
            return Err(Error::InvalidConfig);
        }

        Ok(Encoder {
            handle,
            input_size: in_size as usize,
            output_size: out_size as usize,
        })
    }

    /// 1 フレームの PCM のバイト数
    pub fn input_size(&self) -> usize {
        self.input_size
    }

    /// 1 フレームの出力の推奨バッファーサイズ (バイト)
    pub fn output_size(&self) -> usize {
        self.output_size
    }

    /// PCM 1 フレームを Opus にエンコードし、パケットのバイト数を返す
    ///
    /// `pcm` は [`Encoder::input_size`] バイト (16 bit サンプルの並び)、
    /// `packet` は [`Encoder::output_size`] バイト以上が必要。
    pub fn encode(&mut self, pcm: &[i16], packet: &mut [u8]) -> Result<usize, Error> {
        if self.handle.is_null() {
            return Err(Error::NotOpened);
        }
        let input_bytes = pcm.len() * core::mem::size_of::<i16>();
        if input_bytes != self.input_size {
            return Err(Error::InvalidInputLength {
                expected: self.input_size,
                actual: input_bytes,
            });
        }
        if packet.len() < self.output_size {
            return Err(Error::OutputBufferTooSmall {
                required: self.output_size,
                actual: packet.len(),
            });
        }

        let mut in_frame = esp_opus::esp_audio_enc_in_frame_t {
            buffer: pcm.as_ptr() as *mut u8,
            len: input_bytes as u32,
        };
        let mut out_frame = esp_opus::esp_audio_enc_out_frame_t {
            buffer: packet.as_mut_ptr(),
            len: packet.len() as u32,
            encoded_bytes: 0,
            pts: 0,
        };
        let err =
            unsafe { esp_opus::esp_opus_enc_process(self.handle, &mut in_frame, &mut out_frame) };
        if err != OK {
            return Err(Error::Opus {
                operation: "esp_opus_enc_process",
                code: err,
            });
        }
        Ok(out_frame.encoded_bytes as usize)
    }

    /// エンコーダーの内部状態をリセットする
    pub fn reset(&mut self) -> Result<(), Error> {
        if self.handle.is_null() {
            return Err(Error::NotOpened);
        }
        let err = unsafe { esp_opus::esp_opus_enc_reset(self.handle) };
        if err != OK {
            return Err(Error::Opus {
                operation: "esp_opus_enc_reset",
                code: err,
            });
        }
        Ok(())
    }
}

// `esp_opus_enc_*` は単一スレッドから順に呼ぶ。ハンドルは生成後に
// ワーカースレッドへ移動して使うため Send を実装する。
unsafe impl Send for Encoder {}

impl Drop for Encoder {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { esp_opus::esp_opus_enc_close(self.handle) };
        }
    }
}
