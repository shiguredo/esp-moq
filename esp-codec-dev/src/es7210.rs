//! ES7210 の TDM 4ch マイク入力の初期化と PCM の読み出し

use core::ffi::c_void;

use esp_idf_svc::sys;
use esp_idf_svc::sys::esp_codec_dev;

/// ES7210 の TDM 入力チャンネル数 (MIC-L, AEC, MIC-R, MIC-HP)
pub const TDM_CHANNELS: usize = 4;

/// I2S TDM のピン設定
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct I2sPins {
    /// MCLK の GPIO
    pub mclk: sys::gpio_num_t,
    /// BCLK の GPIO
    pub bclk: sys::gpio_num_t,
    /// WS の GPIO
    pub ws: sys::gpio_num_t,
    /// データ出力の GPIO (入力では使わない)
    pub dout: sys::gpio_num_t,
    /// データ入力の GPIO
    pub din: sys::gpio_num_t,
}

/// ES7210 入力の設定
#[derive(Debug, Clone, Copy)]
pub struct Es7210Config {
    /// I2S ポート番号
    pub i2s_port: i32,
    /// I2C ポート番号
    pub i2c_port: u8,
    /// 初期化済みの I2C バスハンドル
    pub i2c_bus: sys::i2c_master_bus_handle_t,
    /// ES7210 の I2C アドレス
    pub i2c_addr: u8,
    /// サンプリングレート (Hz)
    pub sample_rate: u32,
    /// 1 フレームの長さ (マイクロ秒)
    pub frame_duration_us: u32,
    /// I2S TDM のピン設定
    pub pins: I2sPins,
    /// `esp_codec_dev_set_in_gain` に渡す入力ゲインの値
    pub gain: f32,
}

/// ES7210 入力の操作で発生したエラー
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// ESP-IDF または esp_codec_dev の API がエラーコードを返した
    Esp {
        /// 失敗した API の名前
        operation: &'static str,
        /// esp_err_t または esp_codec_dev の戻り値
        code: i32,
    },
    /// 設定値が不正
    InvalidConfig,
    /// PCM バッファーが 1 フレーム分より小さい
    BufferTooSmall {
        /// 必要なサンプル数
        required: usize,
        /// 渡されたサンプル数
        actual: usize,
    },
    /// 4ch の 1 フレームを読むバッファーを確保できなかった
    AllocationFailed,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::Esp { operation, code } => write!(f, "{operation} failed: {code}"),
            Error::InvalidConfig => write!(f, "invalid ES7210 input configuration"),
            Error::BufferTooSmall { required, actual } => {
                write!(f, "PCM buffer is too small: {actual} < {required}")
            }
            Error::AllocationFailed => {
                write!(f, "failed to allocate the ES7210 microphone frame buffer")
            }
        }
    }
}

impl std::error::Error for Error {}

/// ES7210 の TDM 4ch マイク入力
///
/// 生成すると I2S TDM チャンネルと ES7210 のコーデックデバイスを初期化し、
/// 4ch の 1 フレームを読む PSRAM バッファーを確保する。破棄時にはコーデックと
/// I2S チャンネルを閉じ、バッファーを解放する。
pub struct Es7210Input {
    rx_chan: sys::i2s_chan_handle_t,
    mic: esp_codec_dev::esp_codec_dev_handle_t,
    mic_frame: *mut i16,
    frame_samples: usize,
    frame_bytes: usize,
}

// ハンドルとバッファーは初期化後に単一のワーカースレッドだけが使う。
unsafe impl Send for Es7210Input {}

impl Es7210Input {
    /// ES7210 の TDM 4ch 入力を初期化する
    ///
    /// I2C バスは呼び出し側で初期化したものを共有する。
    pub fn new(config: &Es7210Config) -> Result<Self, Error> {
        if config.sample_rate == 0
            || config.frame_duration_us == 0
            || (u64::from(config.sample_rate) * u64::from(config.frame_duration_us)) % 1_000_000
                != 0
        {
            return Err(Error::InvalidConfig);
        }
        let frame_samples = (u64::from(config.sample_rate) * u64::from(config.frame_duration_us)
            / 1_000_000) as usize;
        if frame_samples == 0 {
            return Err(Error::InvalidConfig);
        }
        let frame_bytes = frame_samples * TDM_CHANNELS * core::mem::size_of::<i16>();

        let mut chan_cfg = sys::i2s_chan_config_t {
            id: config.i2s_port,
            role: sys::i2s_role_t_I2S_ROLE_MASTER,
            dma_desc_num: 6,
            dma_frame_num: 240,
            ..Default::default()
        };
        // auto_clear (auto_clear_after_cb の別名) を有効にする。
        chan_cfg.__bindgen_anon_1.auto_clear = true;
        let mut rx_chan: sys::i2s_chan_handle_t = core::ptr::null_mut();
        let err = unsafe { sys::i2s_new_channel(&chan_cfg, core::ptr::null_mut(), &mut rx_chan) };
        if err != sys::ESP_OK {
            return Err(Error::Esp {
                operation: "i2s_new_channel",
                code: err,
            });
        }

        let tdm_cfg = sys::i2s_tdm_config_t {
            clk_cfg: sys::i2s_tdm_clk_config_t {
                sample_rate_hz: config.sample_rate,
                clk_src: sys::soc_periph_i2s_clk_src_t_I2S_CLK_SRC_DEFAULT,
                ext_clk_freq_hz: 0,
                mclk_multiple: sys::i2s_mclk_multiple_t_I2S_MCLK_MULTIPLE_256,
                bclk_div: 8,
            },
            slot_cfg: sys::i2s_tdm_slot_config_t {
                data_bit_width: sys::i2s_data_bit_width_t_I2S_DATA_BIT_WIDTH_16BIT,
                slot_bit_width: sys::i2s_slot_bit_width_t_I2S_SLOT_BIT_WIDTH_AUTO,
                slot_mode: sys::i2s_slot_mode_t_I2S_SLOT_MODE_STEREO,
                slot_mask: sys::i2s_tdm_slot_mask_t_I2S_TDM_SLOT0
                    | sys::i2s_tdm_slot_mask_t_I2S_TDM_SLOT1
                    | sys::i2s_tdm_slot_mask_t_I2S_TDM_SLOT2
                    | sys::i2s_tdm_slot_mask_t_I2S_TDM_SLOT3,
                ws_width: 0,
                ws_pol: false,
                bit_shift: true,
                left_align: false,
                big_endian: false,
                bit_order_lsb: false,
                skip_mask: false,
                total_slot: 0,
            },
            gpio_cfg: sys::i2s_tdm_gpio_config_t {
                mclk: config.pins.mclk,
                bclk: config.pins.bclk,
                ws: config.pins.ws,
                dout: config.pins.dout,
                din: config.pins.din,
                invert_flags: Default::default(),
            },
        };
        let err = unsafe { sys::i2s_channel_init_tdm_mode(rx_chan, &tdm_cfg) };
        if err != sys::ESP_OK {
            cleanup_i2s(rx_chan);
            return Err(Error::Esp {
                operation: "i2s_channel_init_tdm_mode",
                code: err,
            });
        }
        let err = unsafe { sys::i2s_channel_enable(rx_chan) };
        if err != sys::ESP_OK {
            cleanup_i2s(rx_chan);
            return Err(Error::Esp {
                operation: "i2s_channel_enable",
                code: err,
            });
        }

        let mut i2s_cfg = esp_codec_dev::audio_codec_i2s_cfg_t {
            port: config.i2s_port as u8,
            rx_handle: rx_chan as *mut c_void,
            tx_handle: core::ptr::null_mut(),
            clk_src: 0,
        };
        let i2s_data_if = unsafe { esp_codec_dev::audio_codec_new_i2s_data(&mut i2s_cfg) };
        if i2s_data_if.is_null() {
            cleanup_i2s(rx_chan);
            return Err(Error::Esp {
                operation: "audio_codec_new_i2s_data",
                code: sys::ESP_FAIL,
            });
        }

        let mut i2c_cfg = esp_codec_dev::audio_codec_i2c_cfg_t {
            port: config.i2c_port,
            addr: config.i2c_addr,
            bus_handle: config.i2c_bus as *mut c_void,
        };
        let i2c_ctrl_if = unsafe { esp_codec_dev::audio_codec_new_i2c_ctrl(&mut i2c_cfg) };
        if i2c_ctrl_if.is_null() {
            cleanup_i2s(rx_chan);
            return Err(Error::Esp {
                operation: "audio_codec_new_i2c_ctrl",
                code: sys::ESP_FAIL,
            });
        }

        // 4 本すべてのマイクを選ぶ。2 本以下だと ES7210 ドライバーは TDM モードにならない。
        let mut es7210_cfg = esp_codec_dev::es7210_codec_cfg_t {
            ctrl_if: i2c_ctrl_if,
            master_mode: false,
            mic_selected: es7210_mic_selected(),
            ..Default::default()
        };
        let es7210_dev = unsafe { esp_codec_dev::es7210_codec_new(&mut es7210_cfg) };
        if es7210_dev.is_null() {
            cleanup_i2s(rx_chan);
            return Err(Error::Esp {
                operation: "es7210_codec_new",
                code: sys::ESP_FAIL,
            });
        }

        let mut codec_dev_cfg = esp_codec_dev::esp_codec_dev_cfg_t {
            dev_type: esp_codec_dev::esp_codec_dev_type_t_ESP_CODEC_DEV_TYPE_IN,
            codec_if: es7210_dev,
            data_if: i2s_data_if,
        };
        let mic = unsafe { esp_codec_dev::esp_codec_dev_new(&mut codec_dev_cfg) };
        if mic.is_null() {
            cleanup_i2s(rx_chan);
            return Err(Error::Esp {
                operation: "esp_codec_dev_new",
                code: sys::ESP_FAIL,
            });
        }

        let mut fs = esp_codec_dev::esp_codec_dev_sample_info_t {
            bits_per_sample: 16,
            channel: TDM_CHANNELS as u8,
            channel_mask: 0,
            sample_rate: config.sample_rate,
            mclk_multiple: 256,
        };
        let err = unsafe { esp_codec_dev::esp_codec_dev_open(mic, &mut fs) };
        if err != sys::ESP_OK {
            cleanup_codec(mic);
            cleanup_i2s(rx_chan);
            return Err(Error::Esp {
                operation: "esp_codec_dev_open",
                code: err,
            });
        }

        // M5Tab5-UserDemo と同じく最大ゲイン (37.5 dB) にする。既定の 30 dB では
        // 実測で信号が小さすぎた。esp_codec_dev_set_in_gain は実値を int へ切り詰めて
        // から ES7210 ドライバーへ渡すため、240.0 で 37.5 dB になる。
        let err = unsafe { esp_codec_dev::esp_codec_dev_set_in_gain(mic, config.gain) };
        if err != esp_codec_dev::ESP_CODEC_DEV_OK as i32 {
            cleanup_codec(mic);
            cleanup_i2s(rx_chan);
            return Err(Error::Esp {
                operation: "esp_codec_dev_set_in_gain",
                code: err,
            });
        }

        let mut mic_frame = unsafe {
            sys::heap_caps_malloc(frame_bytes, sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT)
        } as *mut i16;
        if mic_frame.is_null() {
            mic_frame = unsafe {
                sys::heap_caps_malloc(frame_bytes, sys::MALLOC_CAP_INTERNAL | sys::MALLOC_CAP_8BIT)
            } as *mut i16;
        }
        if mic_frame.is_null() {
            cleanup_codec(mic);
            cleanup_i2s(rx_chan);
            return Err(Error::AllocationFailed);
        }

        log::info!(
            "ES7210 input ready: sample_rate={} frame_samples={} channels={}",
            config.sample_rate,
            frame_samples,
            TDM_CHANNELS
        );
        Ok(Self {
            rx_chan,
            mic,
            mic_frame,
            frame_samples,
            frame_bytes,
        })
    }

    /// 1 フレームのサンプル数 (4ch のうち 1ch 分)
    pub fn frame_samples(&self) -> usize {
        self.frame_samples
    }

    /// 入力チャンネル数
    pub fn channels(&self) -> usize {
        TDM_CHANNELS
    }

    /// 古い I2S DMA フレームを指定した数だけ捨てる
    pub fn discard_frames(&mut self, count: usize) -> Result<(), Error> {
        for _ in 0..count {
            let ret = unsafe {
                esp_codec_dev::esp_codec_dev_read(
                    self.mic,
                    self.mic_frame as *mut c_void,
                    self.frame_bytes as i32,
                )
            };
            if ret != esp_codec_dev::ESP_CODEC_DEV_OK as i32 {
                return Err(Error::Esp {
                    operation: "esp_codec_dev_read",
                    code: ret,
                });
            }
        }
        Ok(())
    }

    /// 4ch PCM を 1 フレーム読み、指定したチャンネル数の PCM を返す
    ///
    /// `channels` は 1 (mono: MIC-L) または 2 (stereo: MIC-L と MIC-R)。
    /// stereo は MIC-L と MIC-R を `[L, R, L, R, ...]` の順にインターリーブして返す。
    /// チャンネル数が 1 でも 2 でもない場合は [`Error::InvalidConfig`] を返す。
    pub fn read_frame(&mut self, pcm: &mut [i16], channels: usize) -> Result<(), Error> {
        // 4ch の並びは [MIC-L, AEC, MIC-R, MIC-HP]。mono は ch0、stereo は ch0 と ch2 を
        // 使い、AEC と MIC-HP は Opus へ渡さない。
        let channel_offsets: &[usize] = match channels {
            1 => &[0],
            2 => &[0, 2],
            _ => return Err(Error::InvalidConfig),
        };
        let required = self.frame_samples * channels;
        if pcm.len() < required {
            return Err(Error::BufferTooSmall {
                required,
                actual: pcm.len(),
            });
        }
        let ret = unsafe {
            esp_codec_dev::esp_codec_dev_read(
                self.mic,
                self.mic_frame as *mut c_void,
                self.frame_bytes as i32,
            )
        };
        if ret != esp_codec_dev::ESP_CODEC_DEV_OK as i32 {
            return Err(Error::Esp {
                operation: "esp_codec_dev_read",
                code: ret,
            });
        }
        let mic_frame = unsafe {
            core::slice::from_raw_parts(self.mic_frame, self.frame_samples * TDM_CHANNELS)
        };
        for (index, sample) in pcm.iter_mut().take(required).enumerate() {
            let frame_index = index / channels;
            let channel_offset = channel_offsets[index % channels];
            *sample = mic_frame[frame_index * TDM_CHANNELS + channel_offset];
        }
        Ok(())
    }
}

/// ES7210 の 4 本すべてのマイクを選ぶビット
fn es7210_mic_selected() -> u8 {
    // ES7210_SEL_MIC1..4 は esp_codec_dev のヘッダーで (1 << 0)..(1 << 3) のビット。
    (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3)
}

/// コーデックデバイスを閉じて破棄する
fn cleanup_codec(mic: esp_codec_dev::esp_codec_dev_handle_t) {
    if !mic.is_null() {
        unsafe {
            esp_codec_dev::esp_codec_dev_close(mic);
            esp_codec_dev::esp_codec_dev_delete(mic);
        }
    }
}

/// I2S チャンネルを無効にして破棄する
fn cleanup_i2s(rx_chan: sys::i2s_chan_handle_t) {
    if !rx_chan.is_null() {
        unsafe {
            sys::i2s_channel_disable(rx_chan);
            sys::i2s_del_channel(rx_chan);
        }
    }
}

impl Drop for Es7210Input {
    fn drop(&mut self) {
        cleanup_codec(self.mic);
        cleanup_i2s(self.rx_chan);
        if !self.mic_frame.is_null() {
            unsafe { sys::heap_caps_free(self.mic_frame as *mut c_void) };
        }
    }
}
