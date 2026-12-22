//! Opus の 1 フレームの長さ

use esp_idf_svc::sys::esp_opus;

/// 1 フレームの長さ
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameDuration {
    /// 2.5 ms
    Ms2_5,
    /// 5 ms
    Ms5,
    /// 10 ms
    Ms10,
    /// 20 ms
    Ms20,
    /// 40 ms
    Ms40,
    /// 60 ms
    Ms60,
    /// 80 ms
    Ms80,
    /// 100 ms
    Ms100,
    /// 120 ms
    Ms120,
}

impl FrameDuration {
    /// esp_opus_enc_frame_duration_t の値に変換する
    pub(crate) fn to_encoder_raw(self) -> esp_opus::esp_opus_enc_frame_duration_t {
        match self {
            FrameDuration::Ms2_5 => {
                esp_opus::esp_opus_enc_frame_duration_t_ESP_OPUS_ENC_FRAME_DURATION_2_5_MS
            }
            FrameDuration::Ms5 => {
                esp_opus::esp_opus_enc_frame_duration_t_ESP_OPUS_ENC_FRAME_DURATION_5_MS
            }
            FrameDuration::Ms10 => {
                esp_opus::esp_opus_enc_frame_duration_t_ESP_OPUS_ENC_FRAME_DURATION_10_MS
            }
            FrameDuration::Ms20 => {
                esp_opus::esp_opus_enc_frame_duration_t_ESP_OPUS_ENC_FRAME_DURATION_20_MS
            }
            FrameDuration::Ms40 => {
                esp_opus::esp_opus_enc_frame_duration_t_ESP_OPUS_ENC_FRAME_DURATION_40_MS
            }
            FrameDuration::Ms60 => {
                esp_opus::esp_opus_enc_frame_duration_t_ESP_OPUS_ENC_FRAME_DURATION_60_MS
            }
            FrameDuration::Ms80 => {
                esp_opus::esp_opus_enc_frame_duration_t_ESP_OPUS_ENC_FRAME_DURATION_80_MS
            }
            FrameDuration::Ms100 => {
                esp_opus::esp_opus_enc_frame_duration_t_ESP_OPUS_ENC_FRAME_DURATION_100_MS
            }
            FrameDuration::Ms120 => {
                esp_opus::esp_opus_enc_frame_duration_t_ESP_OPUS_ENC_FRAME_DURATION_120_MS
            }
        }
    }

    /// esp_opus_dec_frame_duration_t の値に変換する
    pub(crate) fn to_decoder_raw(self) -> esp_opus::esp_opus_dec_frame_duration_t {
        match self {
            FrameDuration::Ms2_5 => {
                esp_opus::esp_opus_dec_frame_duration_t_ESP_OPUS_DEC_FRAME_DURATION_2_5_MS
            }
            FrameDuration::Ms5 => {
                esp_opus::esp_opus_dec_frame_duration_t_ESP_OPUS_DEC_FRAME_DURATION_5_MS
            }
            FrameDuration::Ms10 => {
                esp_opus::esp_opus_dec_frame_duration_t_ESP_OPUS_DEC_FRAME_DURATION_10_MS
            }
            FrameDuration::Ms20 => {
                esp_opus::esp_opus_dec_frame_duration_t_ESP_OPUS_DEC_FRAME_DURATION_20_MS
            }
            FrameDuration::Ms40 => {
                esp_opus::esp_opus_dec_frame_duration_t_ESP_OPUS_DEC_FRAME_DURATION_40_MS
            }
            FrameDuration::Ms60 => {
                esp_opus::esp_opus_dec_frame_duration_t_ESP_OPUS_DEC_FRAME_DURATION_60_MS
            }
            FrameDuration::Ms80 => {
                esp_opus::esp_opus_dec_frame_duration_t_ESP_OPUS_DEC_FRAME_DURATION_80_MS
            }
            FrameDuration::Ms100 => {
                esp_opus::esp_opus_dec_frame_duration_t_ESP_OPUS_DEC_FRAME_DURATION_100_MS
            }
            FrameDuration::Ms120 => {
                esp_opus::esp_opus_dec_frame_duration_t_ESP_OPUS_DEC_FRAME_DURATION_120_MS
            }
        }
    }
}
