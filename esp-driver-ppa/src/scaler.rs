//! PPA の SRM クライアントによる YUV420 入力のスケーリング
//!
//! 入力は YUV420 固定で、出力は YUV420 または RGB565 を選べる。

use core::ffi::c_void;

use esp_idf_svc::sys;
use esp_idf_svc::sys::ppa;

/// PPA の SRM が出力する画像の色形式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    /// YUV420 (1 ピクセルあたり 1.5 バイト)
    Yuv420,
    /// RGB565 (1 ピクセルあたり 2 バイト)
    Rgb565,
}

impl OutputFormat {
    /// 指定した大きさの画像を格納するのに必要なバイト数
    pub fn buffer_len(self, width: u16, height: u16) -> usize {
        let pixels = usize::from(width) * usize::from(height);
        match self {
            OutputFormat::Yuv420 => pixels * 3 / 2,
            OutputFormat::Rgb565 => pixels * 2,
        }
    }

    /// ログに出す形式名
    fn name(self) -> &'static str {
        match self {
            OutputFormat::Yuv420 => "YUV420",
            OutputFormat::Rgb565 => "RGB565",
        }
    }
}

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
    /// 出力映像の色形式
    pub output_format: OutputFormat,
    /// 入力映像から切り出す領域。`None` のときは入力全体を使う
    pub crop: Option<CropRect>,
}

/// PPA へ渡す入力映像の crop 領域
///
/// 座標は入力映像の左上を原点とする。YUV420 の制約により、`x`、`y`、`width`、`height` は
/// すべて偶数でなければならない。`x + width` と `y + height` は入力サイズを超えてはならない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CropRect {
    /// 切り出しの左端 (ピクセル)
    pub x: u16,
    /// 切り出しの上端 (ピクセル)
    pub y: u16,
    /// 切り出しの幅 (ピクセル)
    pub width: u16,
    /// 切り出しの高さ (ピクセル)
    pub height: u16,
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
    /// 出力の長さが出力色形式から求まるバイト数と一致しない
    InvalidOutputLength {
        /// 期待したバイト数
        expected: usize,
        /// 渡されたバイト数
        actual: usize,
    },
    /// crop 領域が入力映像の範囲外、または YUV420 の偶数条件を満たさない
    InvalidCrop,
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
            Error::InvalidCrop => write!(f, "invalid PPA crop rectangle for YUV420"),
        }
    }
}

impl std::error::Error for Error {}

/// YUV420 をスケーリングして YUV420 または RGB565 を出力する PPA クライアントと出力バッファー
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
        if let Some(crop) = config.crop {
            if crop.x % 2 != 0
                || crop.y % 2 != 0
                || crop.width == 0
                || crop.height == 0
                || crop.width % 2 != 0
                || crop.height % 2 != 0
                || u32::from(crop.x) + u32::from(crop.width) > u32::from(config.input_width)
                || u32::from(crop.y) + u32::from(crop.height) > u32::from(config.input_height)
            {
                return Err(Error::InvalidCrop);
            }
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

        let buffer_len = config
            .output_format
            .buffer_len(config.output_width, config.output_height);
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

        let output_format = config.output_format.name();
        match config.crop {
            Some(crop) => log::info!(
                "PPA scaler ready: {}x{} crop {}x{} at ({}, {}) -> {}x{} {}",
                config.input_width,
                config.input_height,
                crop.width,
                crop.height,
                crop.x,
                crop.y,
                config.output_width,
                config.output_height,
                output_format
            ),
            None => log::info!(
                "PPA scaler ready: {}x{} -> {}x{} {}",
                config.input_width,
                config.input_height,
                config.output_width,
                config.output_height,
                output_format
            ),
        }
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
    /// `output` は `output_format` に応じたバイト数が必要。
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

        let (block_width, block_height, block_offset_x, block_offset_y) =
            if let Some(crop) = self.config.crop {
                (
                    u32::from(crop.width),
                    u32::from(crop.height),
                    u32::from(crop.x),
                    u32::from(crop.y),
                )
            } else {
                (
                    u32::from(self.config.input_width),
                    u32::from(self.config.input_height),
                    0,
                    0,
                )
            };
        let mut srm = ppa::ppa_srm_oper_config_t {
            in_: ppa::ppa_in_pic_blk_config_t {
                buffer: input.as_ptr() as *const c_void,
                pic_w: u32::from(self.config.input_width),
                pic_h: u32::from(self.config.input_height),
                block_w: block_width,
                block_h: block_height,
                block_offset_x,
                block_offset_y,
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
            scale_x: f32::from(self.config.output_width) / block_width as f32,
            scale_y: f32::from(self.config.output_height) / block_height as f32,
            mode: ppa::ppa_trans_mode_t_PPA_TRANS_MODE_BLOCKING,
            ..Default::default()
        };
        srm.in_.__bindgen_anon_1.srm_cm = ppa::ppa_srm_color_mode_t_PPA_SRM_COLOR_MODE_YUV420;
        srm.out.__bindgen_anon_1.srm_cm = match self.config.output_format {
            OutputFormat::Yuv420 => ppa::ppa_srm_color_mode_t_PPA_SRM_COLOR_MODE_YUV420,
            OutputFormat::Rgb565 => ppa::ppa_srm_color_mode_t_PPA_SRM_COLOR_MODE_RGB565,
        };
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
