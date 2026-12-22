//! Opus エンコーダー / デコーダーの共通エラー

/// Opus の操作で発生したエラー
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// esp_opus_enc / esp_opus_dec の API がエラーコードを返した
    Opus {
        /// 失敗した API の名前
        operation: &'static str,
        /// esp_audio_err_t の値
        code: i32,
    },
    /// 設定値が不正
    InvalidConfig,
    /// 入力の長さが 1 フレーム分の PCM と一致しない
    InvalidInputLength {
        /// 期待したバイト数
        expected: usize,
        /// 渡されたバイト数
        actual: usize,
    },
    /// 出力バッファーが推奨サイズより小さい
    OutputBufferTooSmall {
        /// 必要なバイト数
        required: usize,
        /// 渡されたバイト数
        actual: usize,
    },
    /// 入力または出力バッファーの長さが u32 の範囲を超えている
    BufferTooLarge,
    /// デコーダーが返した PCM のバイト数が 16 bit サンプルの境界と一致しない
    InvalidDecodedLength {
        /// デコーダーが返したバイト数
        bytes: usize,
    },
    /// エンコーダーまたはデコーダーが開かれていない
    NotOpened,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::Opus { operation, code } => write!(f, "{operation} failed: {code}"),
            Error::InvalidConfig => write!(f, "invalid Opus configuration"),
            Error::InvalidInputLength { expected, actual } => {
                write!(
                    f,
                    "invalid Opus input length: {actual} (expected {expected})"
                )
            }
            Error::OutputBufferTooSmall { required, actual } => {
                write!(f, "Opus output buffer is too small: {actual} < {required}")
            }
            Error::BufferTooLarge => write!(f, "Opus buffer is too large"),
            Error::InvalidDecodedLength { bytes } => {
                write!(f, "invalid decoded PCM length: {bytes} bytes")
            }
            Error::NotOpened => write!(f, "Opus codec is not open"),
        }
    }
}

impl std::error::Error for Error {}
