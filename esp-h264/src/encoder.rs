//! H.264 ハードウェアエンコーダーの生成・破棄とパラメーター操作

use core::ffi::c_void;

use esp_idf_svc::sys;
use esp_idf_svc::sys::esp_h264;

/// esp_h264 の成功を表す戻り値
const OK: esp_h264::esp_h264_err_t = esp_h264::esp_h264_err_t_ESP_H264_ERR_OK;

/// H.264 ハードウェアエンコーダーの設定
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderConfig {
    /// 入力フレームレート
    pub fps: u8,
    /// 目標ビットレート (ビット毎秒)
    pub bitrate: u32,
    /// IDR フレーム間隔 (フレーム数)
    pub gop: u8,
    /// 最小 QP (0〜51)
    pub qp_min: u8,
    /// 最大 QP (`qp_min` 以上、51 以下)
    pub qp_max: u8,
    /// 出力映像の幅 (ピクセル)
    pub width: u16,
    /// 出力映像の高さ (ピクセル)
    pub height: u16,
}

/// H.264 エンコーダーの操作で発生したエラー
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// esp_h264 の API がエラーコードを返した
    H264 {
        /// 失敗した API の名前
        operation: &'static str,
        /// esp_h264_err_t の値
        code: i32,
    },
    /// エンコーダーの出力バッファーを確保できなかった
    AllocationFailed,
    /// エンコーダーが開かれていない
    NotOpened,
    /// ビットレートに 0 が指定された
    InvalidBitrate,
    /// 入力の長さが `width * height * 3 / 2` バイトと一致しない
    InvalidInputLength {
        /// 期待したバイト数
        expected: usize,
        /// 渡されたバイト数
        actual: usize,
    },
    /// 設定値が不正
    InvalidConfig,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::H264 { operation, code } => write!(f, "{operation} failed: {code}"),
            Error::AllocationFailed => write!(f, "H.264 output buffer allocation failed"),
            Error::NotOpened => write!(f, "H.264 encoder is not open"),
            Error::InvalidBitrate => write!(f, "invalid H.264 bitrate"),
            Error::InvalidInputLength { expected, actual } => {
                write!(
                    f,
                    "invalid H.264 input length: {actual} (expected {expected})"
                )
            }
            Error::InvalidConfig => write!(f, "invalid H.264 encoder configuration"),
        }
    }
}

impl std::error::Error for Error {}

/// エンコードされたフレームの種類
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameType {
    /// IDR フレーム (キーフレーム)
    Idr,
    /// I フレーム
    I,
    /// P フレーム
    P,
    /// 不明なフレーム種別
    Invalid,
}

impl FrameType {
    /// esp_h264_frame_type_t の値を [`FrameType`] に変換する
    fn from_raw(raw: esp_h264::esp_h264_frame_type_t) -> Self {
        match raw {
            esp_h264::esp_h264_frame_type_t_ESP_H264_FRAME_TYPE_IDR => FrameType::Idr,
            esp_h264::esp_h264_frame_type_t_ESP_H264_FRAME_TYPE_I => FrameType::I,
            esp_h264::esp_h264_frame_type_t_ESP_H264_FRAME_TYPE_P => FrameType::P,
            _ => FrameType::Invalid,
        }
    }

    /// キーフレーム (IDR) か
    pub fn is_keyframe(self) -> bool {
        matches!(self, FrameType::Idr)
    }
}

/// エンコード済みの 1 フレーム
///
/// `data` はエンコーダーが持つ出力バッファーを指す。次の [`Encoder::encode`] を
/// 呼ぶまでに読み終えること。
pub struct EncodedFrame<'a> {
    /// H.264 ビットストリーム (Annex B)
    pub data: &'a [u8],
    /// フレームの種類
    pub frame_type: FrameType,
}

/// H.264 ハードウェアエンコーダー
///
/// 生成すると出力バッファーを PSRAM に確保する。破棄時にはエンコーダーを閉じて
/// ハンドルと出力バッファーを解放する。
pub struct Encoder {
    handle: esp_h264::esp_h264_enc_handle_t,
    opened: bool,
    input_size: usize,
    output_buffer: *mut u8,
    output_capacity: u32,
}

impl Encoder {
    /// 指定した設定で H.264 ハードウェアエンコーダーを開く
    ///
    /// 入力は `width * height * 3 / 2` バイトの YUV420 (O_UYY_E_VYY 形式) を想定する。
    pub fn new(config: &EncoderConfig) -> Result<Self, Error> {
        if config.fps == 0
            || config.gop == 0
            || config.bitrate == 0
            || config.width == 0
            || config.height == 0
            || config.qp_min > config.qp_max
            || config.qp_max > 51
        {
            return Err(Error::InvalidConfig);
        }
        let encoder_config = esp_h264::esp_h264_enc_cfg_hw_t {
            pic_type: esp_h264::esp_h264_raw_format_t_ESP_H264_RAW_FMT_O_UYY_E_VYY,
            gop: config.gop,
            fps: config.fps,
            res: esp_h264::esp_h264_resolution_t {
                width: config.width,
                height: config.height,
            },
            rc: esp_h264::esp_h264_enc_rc_t {
                bitrate: config.bitrate,
                qp_min: config.qp_min,
                qp_max: config.qp_max,
            },
        };

        let mut handle: esp_h264::esp_h264_enc_handle_t = core::ptr::null_mut();
        let ret = unsafe { esp_h264::esp_h264_enc_hw_new(&encoder_config, &mut handle) };
        if ret != OK {
            return Err(Error::H264 {
                operation: "esp_h264_enc_hw_new",
                code: ret,
            });
        }

        // ここから先で失敗したときは、この構造体の Drop がハンドルを破棄する。
        let mut encoder = Encoder {
            handle,
            opened: false,
            input_size: 0,
            output_buffer: core::ptr::null_mut(),
            output_capacity: 0,
        };

        let ret = unsafe { esp_h264::esp_h264_enc_open(encoder.handle) };
        if ret != OK {
            return Err(Error::H264 {
                operation: "esp_h264_enc_open",
                code: ret,
            });
        }
        encoder.opened = true;

        let frame_capacity = u32::from(config.width) * u32::from(config.height) * 3 / 2;
        let mut actual_size: u32 = 0;
        let output_buffer = unsafe {
            esp_h264::esp_h264_aligned_calloc(
                16,
                1,
                frame_capacity,
                &mut actual_size,
                esp_h264::ESP_H264_MEM_SPIRAM,
            )
        } as *mut u8;
        if output_buffer.is_null() {
            return Err(Error::AllocationFailed);
        }
        encoder.output_buffer = output_buffer;
        encoder.output_capacity = actual_size;
        encoder.input_size = frame_capacity as usize;

        log::info!(
            "H.264 hardware encoder ready: {}x{} @ {}fps, {} bps, GOP {}, QP {}..{}",
            config.width,
            config.height,
            config.fps,
            config.bitrate,
            config.gop,
            config.qp_min,
            config.qp_max
        );
        Ok(encoder)
    }

    /// YUV420 (O_UYY_E_VYY 形式) の 1 フレームをエンコードする
    ///
    /// `input` は `width * height * 3 / 2` バイトが必要。
    pub fn encode(&mut self, input: &[u8]) -> Result<EncodedFrame<'_>, Error> {
        if !self.opened {
            return Err(Error::NotOpened);
        }
        if input.len() != self.input_size {
            return Err(Error::InvalidInputLength {
                expected: self.input_size,
                actual: input.len(),
            });
        }
        // esp_h264 は入力を書き換えないが、C API の型が `*mut u8` なのでキャストする。
        let mut in_frame = esp_h264::esp_h264_enc_in_frame_t {
            raw_data: esp_h264::esp_h264_pkt_t {
                buffer: input.as_ptr() as *mut u8,
                len: input.len() as u32,
            },
            pts: 0,
        };
        let mut out = esp_h264::esp_h264_enc_out_frame_t {
            raw_data: esp_h264::esp_h264_pkt_t {
                buffer: self.output_buffer,
                len: self.output_capacity,
            },
            ..Default::default()
        };
        let ret = unsafe { esp_h264::esp_h264_enc_process(self.handle, &mut in_frame, &mut out) };
        if ret != OK {
            return Err(Error::H264 {
                operation: "esp_h264_enc_process",
                code: ret,
            });
        }
        let data = unsafe { core::slice::from_raw_parts(self.output_buffer, out.length as usize) };
        Ok(EncodedFrame {
            data,
            frame_type: FrameType::from_raw(out.frame_type),
        })
    }

    /// 次にエンコードするフレームを IDR にする
    pub fn force_idr(&mut self) -> Result<(), Error> {
        let param = self.param_handle()?;
        let ret = unsafe { esp_h264::esp_h264_enc_force_idr(&mut (*param).base) };
        if ret != OK {
            return Err(Error::H264 {
                operation: "esp_h264_enc_force_idr",
                code: ret,
            });
        }
        Ok(())
    }

    /// 実行中のエンコーダーの目標ビットレートを変更する
    ///
    /// `bitrate` に 0 を指定するとエラーになる。
    pub fn set_bitrate(&mut self, bitrate: u32) -> Result<(), Error> {
        if bitrate == 0 {
            return Err(Error::InvalidBitrate);
        }
        let param = self.param_handle()?;
        let ret = unsafe { esp_h264::esp_h264_enc_set_bitrate(&mut (*param).base, bitrate) };
        if ret != OK {
            return Err(Error::H264 {
                operation: "esp_h264_enc_set_bitrate",
                code: ret,
            });
        }
        Ok(())
    }

    /// エンコーダーのパラメーター操作に使うハンドルを取得する
    fn param_handle(&self) -> Result<esp_h264::esp_h264_enc_param_hw_handle_t, Error> {
        if !self.opened {
            return Err(Error::NotOpened);
        }
        let mut param: esp_h264::esp_h264_enc_param_hw_handle_t = core::ptr::null_mut();
        let ret = unsafe { esp_h264::esp_h264_enc_hw_get_param_hd(self.handle, &mut param) };
        if ret != OK || param.is_null() {
            return Err(Error::H264 {
                operation: "esp_h264_enc_hw_get_param_hd",
                code: ret,
            });
        }
        Ok(param)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            if self.opened {
                let ret = unsafe { esp_h264::esp_h264_enc_close(self.handle) };
                if ret != OK {
                    log::warn!("esp_h264_enc_close failed: {ret}");
                }
            }
            let ret = unsafe { esp_h264::esp_h264_enc_del(self.handle) };
            if ret != OK {
                log::warn!("esp_h264_enc_del failed: {ret}");
            }
        }
        if !self.output_buffer.is_null() {
            unsafe { sys::heap_caps_free(self.output_buffer as *mut c_void) };
        }
    }
}
