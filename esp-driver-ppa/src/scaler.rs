//! PPA の SRM クライアントによる YUV420 のスケーリング

use core::ffi::c_void;

use esp_idf_svc::sys;
use esp_idf_svc::sys::ppa;

/// YUV420 のスケーリング設定
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScalerConfig {
    /// 入力映像の幅 (ピクセル)。偶数であること
    pub input_width: u16,
    /// 入力映像の高さ (ピクセル)。偶数であること
    pub input_height: u16,
    /// 出力映像の幅 (ピクセル)。偶数であること
    pub output_width: u16,
    /// 出力映像の高さ (ピクセル)。偶数であること
    pub output_height: u16,
}

/// PPA の操作で発生したエラー
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// PPA の API がエラーコードを返した
    Ppa {
        /// 失敗した API の名前
        operation: &'static str,
        /// esp_err_t の値
        code: i32,
    },
    /// 出力バッファーを確保できなかった
    AllocationFailed,
    /// 幅または高さが YUV420 の条件を満たさない
    InvalidDimensions,
    /// 入力の長さが `input_width * input_height * 3 / 2` バイトと一致しない
    InvalidInputLength {
        /// 期待したバイト数
        expected: usize,
        /// 渡されたバイト数
        actual: usize,
    },
    /// 出力の長さが `output_width * output_height * 3 / 2` バイトと一致しない
    InvalidOutputLength {
        /// 期待したバイト数
        expected: usize,
        /// 渡されたバイト数
        actual: usize,
    },
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::Ppa { operation, code } => write!(f, "{operation} failed: {code}"),
            Error::AllocationFailed => write!(f, "PPA output buffer allocation failed"),
            Error::InvalidDimensions => write!(f, "invalid PPA dimensions for YUV420"),
            Error::InvalidInputLength { expected, actual } => {
                write!(
                    f,
                    "invalid PPA input length: {actual} (expected {expected})"
                )
            }
            Error::InvalidOutputLength { expected, actual } => {
                write!(
                    f,
                    "invalid PPA output length: {actual} (expected {expected})"
                )
            }
        }
    }
}

impl std::error::Error for Error {}

/// YUV420 をスケーリングする PPA クライアントと出力バッファー
///
/// 生成すると PPA クライアントを登録し、出力用の PSRAM バッファーを確保する。
/// 破棄時にはクライアントの登録を解除してバッファーを解放する。
pub struct Scaler {
    handle: ppa::ppa_client_handle_t,
    config: ScalerConfig,
    buffer: *mut u8,
    buffer_len: usize,
}

// ハンドルとバッファーは初期化後に単一のワーカースレッドだけが使う。
unsafe impl Send for Scaler {}

impl Scaler {
    /// 指定した入出力サイズで PPA クライアントを登録し、出力バッファーを確保する
    ///
    /// 幅と高さは 0 でない偶数であること。
    pub fn new(config: ScalerConfig) -> Result<Self, Error> {
        if config.input_width == 0
            || config.input_height == 0
            || config.output_width == 0
            || config.output_height == 0
            || config.input_width % 2 != 0
            || config.input_height % 2 != 0
            || config.output_width % 2 != 0
            || config.output_height % 2 != 0
        {
            return Err(Error::InvalidDimensions);
        }

        let client_config = ppa::ppa_client_config_t {
            oper_type: ppa::ppa_operation_t_PPA_OPERATION_SRM,
            ..Default::default()
        };
        let mut handle: ppa::ppa_client_handle_t = core::ptr::null_mut();
        let err = unsafe { ppa::ppa_register_client(&client_config, &mut handle) };
        if err != sys::ESP_OK || handle.is_null() {
            return Err(Error::Ppa {
                operation: "ppa_register_client",
                code: err,
            });
        }

        let buffer_len =
            usize::from(config.output_width) * usize::from(config.output_height) * 3 / 2;
        let buffer = unsafe {
            sys::heap_caps_aligned_alloc(
                64,
                buffer_len,
                sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT | sys::MALLOC_CAP_DMA,
            )
        } as *mut u8;
        if buffer.is_null() {
            unsafe { ppa::ppa_unregister_client(handle) };
            return Err(Error::AllocationFailed);
        }

        log::info!(
            "PPA scaler ready: {}x{} -> {}x{}",
            config.input_width,
            config.input_height,
            config.output_width,
            config.output_height
        );
        Ok(Self {
            handle,
            config,
            buffer,
            buffer_len,
        })
    }

    /// スケーリングの設定を返す
    pub fn config(&self) -> ScalerConfig {
        self.config
    }

    /// 出力バッファーの長さ (バイト)
    pub fn output_len(&self) -> usize {
        self.buffer_len
    }

    /// 内部の出力バッファーを返す
    pub fn output(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.buffer, self.buffer_len) }
    }

    /// 内部の出力バッファーを書き込み可能なスライスとして返す
    pub fn output_mut(&mut self) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(self.buffer, self.buffer_len) }
    }

    /// YUV420 の入力フレームを指定した出力バッファーへスケーリングする
    ///
    /// `input` は `input_width * input_height * 3 / 2` バイト、
    /// `output` は `output_width * output_height * 3 / 2` バイトが必要。
    pub fn scale_into(&self, input: &[u8], output: &mut [u8]) -> Result<(), Error> {
        let expected_input =
            usize::from(self.config.input_width) * usize::from(self.config.input_height) * 3 / 2;
        if input.len() != expected_input {
            return Err(Error::InvalidInputLength {
                expected: expected_input,
                actual: input.len(),
            });
        }
        if output.len() != self.buffer_len {
            return Err(Error::InvalidOutputLength {
                expected: self.buffer_len,
                actual: output.len(),
            });
        }

        let mut srm = ppa::ppa_srm_oper_config_t {
            in_: ppa::ppa_in_pic_blk_config_t {
                buffer: input.as_ptr() as *const c_void,
                pic_w: u32::from(self.config.input_width),
                pic_h: u32::from(self.config.input_height),
                block_w: u32::from(self.config.input_width),
                block_h: u32::from(self.config.input_height),
                yuv_range: ppa::ppa_color_range_t_PPA_COLOR_RANGE_LIMIT,
                yuv_std: ppa::ppa_color_conv_std_rgb_yuv_t_PPA_COLOR_CONV_STD_RGB_YUV_BT601,
                ..Default::default()
            },
            out: ppa::ppa_out_pic_blk_config_t {
                buffer: output.as_mut_ptr() as *mut c_void,
                buffer_size: output.len() as u32,
                pic_w: u32::from(self.config.output_width),
                pic_h: u32::from(self.config.output_height),
                yuv_range: ppa::ppa_color_range_t_PPA_COLOR_RANGE_LIMIT,
                yuv_std: ppa::ppa_color_conv_std_rgb_yuv_t_PPA_COLOR_CONV_STD_RGB_YUV_BT601,
                ..Default::default()
            },
            rotation_angle: ppa::ppa_srm_rotation_angle_t_PPA_SRM_ROTATION_ANGLE_0,
            scale_x: f32::from(self.config.output_width) / f32::from(self.config.input_width),
            scale_y: f32::from(self.config.output_height) / f32::from(self.config.input_height),
            mode: ppa::ppa_trans_mode_t_PPA_TRANS_MODE_BLOCKING,
            ..Default::default()
        };
        srm.in_.__bindgen_anon_1.srm_cm = ppa::ppa_srm_color_mode_t_PPA_SRM_COLOR_MODE_YUV420;
        srm.out.__bindgen_anon_1.srm_cm = ppa::ppa_srm_color_mode_t_PPA_SRM_COLOR_MODE_YUV420;
        let err = unsafe { ppa::ppa_do_scale_rotate_mirror(self.handle, &mut srm) };
        if err != sys::ESP_OK {
            return Err(Error::Ppa {
                operation: "ppa_do_scale_rotate_mirror",
                code: err,
            });
        }
        Ok(())
    }
}

impl Drop for Scaler {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            let err = unsafe { ppa::ppa_unregister_client(self.handle) };
            if err != sys::ESP_OK {
                log::warn!("ppa_unregister_client failed: {err}");
            }
        }
        if !self.buffer.is_null() {
            unsafe { sys::heap_caps_free(self.buffer as *mut c_void) };
        }
    }
}
