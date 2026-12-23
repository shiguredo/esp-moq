//! Tab5 の ES7210 マイク入力 (I2S1 TDM 4ch)
//!
//! ボード固有の I2C / I2S ピン設定だけを持ち、ES7210 と I2S の初期化・読み出しは
//! esp-codec-dev のラッパーへ任せる。波形の間引きとマイクのミュートを担当する。

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use esp_codec_dev::es7210::{Es7210Config, Es7210Input, I2sPins};
use esp_idf_svc::sys;

/// サンプリングレート (Hz)
pub const SAMPLE_RATE: i32 = 48000;
/// 20 ms あたりのチャンネルごとのサンプル数
pub const FRAME_SAMPLES: usize = 960;
/// 音声波形グラフの点数
pub const WAVEFORM_POINTS: usize = 60;

/// マイク入力の状態
struct Microphone {
    /// ES7210 の TDM 入力
    input: Es7210Input,
    /// 波形グラフへ渡す直近の 60 点
    waveform: [i8; WAVEFORM_POINTS],
    /// マイクがミュートされているか
    microphone_muted: bool,
}

static MICROPHONE: Mutex<Option<Microphone>> = Mutex::new(None);

/// ESP-IDF のエラーコードを名前へ変換する
fn esp_err_name(error: sys::esp_err_t) -> String {
    let name = unsafe { sys::esp_err_to_name(error) };
    if name.is_null() {
        format!("ESP error {error}")
    } else {
        let name = unsafe { core::ffi::CStr::from_ptr(name) };
        format!("{} (ESP error {error})", name.to_string_lossy())
    }
}

/// 音声入力と Opus エンコーダーを初期化する
pub fn init() -> Result<(), String> {
    {
        let guard = MICROPHONE
            .lock()
            .map_err(|_| "audio input lock poisoned".to_owned())?;
        if guard.is_some() {
            return Ok(());
        }
    }

    let err = unsafe { sys::bsp_tab5::bsp_i2c_init() };
    if err != sys::ESP_OK {
        return Err(format!("bsp_i2c_init failed: {}", esp_err_name(err)));
    }

    // ES7210 は I2C0 にぶら下がる。ディスプレイやカメラと同じバスを共有するため、
    // BSP が初期化したバスハンドルを使う。
    let config = Es7210Config {
        i2s_port: sys::CONFIG_BSP_I2S_NUM as i32,
        i2c_port: sys::CONFIG_BSP_I2C_NUM as u8,
        i2c_bus: unsafe { sys::bsp_tab5::bsp_i2c_get_handle() } as sys::i2c_master_bus_handle_t,
        i2c_addr: sys::esp_codec_dev::ES7210_CODEC_DEFAULT_ADDR as u8,
        sample_rate: SAMPLE_RATE as u32,
        frame_duration_us: 20_000,
        pins: I2sPins {
            mclk: sys::gpio_num_t_GPIO_NUM_30,
            bclk: sys::gpio_num_t_GPIO_NUM_27,
            ws: sys::gpio_num_t_GPIO_NUM_29,
            dout: sys::gpio_num_t_GPIO_NUM_26,
            din: sys::gpio_num_t_GPIO_NUM_28,
        },
        gain: 240.0,
    };
    let input = Es7210Input::new(&config)
        .map_err(|error| format!("ES7210 input initialization failed: {error}"))?;
    let frame_samples = input.frame_samples();
    let channels = input.channels();

    *MICROPHONE
        .lock()
        .map_err(|_| "audio input lock poisoned".to_owned())? = Some(Microphone {
        input,
        waveform: [0; WAVEFORM_POINTS],
        microphone_muted: false,
    });

    log::info!(
        "microphone input ready: sample_rate={} frame_samples={} mic_channels={}",
        SAMPLE_RATE,
        frame_samples,
        channels
    );
    Ok(())
}

/// 配信開始時に古い I2S DMA フレームを捨てる
pub fn start_session() -> Result<(), String> {
    let mut guard = MICROPHONE
        .lock()
        .map_err(|_| "audio input lock poisoned".to_owned())?;
    let mic = guard
        .as_mut()
        .ok_or_else(|| "audio input is not initialized".to_owned())?;

    // 配信停止中に I2S DMA へ溜まった古いフレームを捨て、現在の音声から始める。
    mic.input
        .discard_frames(2)
        .map_err(|error| format!("failed to discard stale microphone frames: {error}"))
}

/// 4ch PCM を 1 フレーム読み、指定したチャンネル数の PCM を返す
///
/// `channels` は 1 (mono: MIC-L) または 2 (stereo: MIC-L と MIC-R)。
/// stereo の場合は `[L, R, L, R, ...]` のインターリーブで
/// `FRAME_SAMPLES * 2` サンプルを書く。
pub fn read_frame(
    pcm: &mut [i16],
    channels: usize,
    capture_end_us: &mut i64,
) -> Result<(), String> {
    if !matches!(channels, 1 | 2) {
        return Err(format!("unsupported microphone channel count: {channels}"));
    }
    let required_samples = FRAME_SAMPLES * channels;
    if pcm.len() < required_samples {
        return Err(format!(
            "PCM buffer is too small: {} < {required_samples}",
            pcm.len()
        ));
    }
    let mut guard = MICROPHONE
        .lock()
        .map_err(|_| "audio input lock poisoned".to_owned())?;
    let mic = guard
        .as_mut()
        .ok_or_else(|| "audio input is not initialized".to_owned())?;

    mic.input
        .read_frame(&mut pcm[..required_samples], channels)
        .map_err(|error| format!("failed to read microphone frame: {error}"))?;

    // 読み出しが返った時点は 20 ms フレームの末尾に近い。フレーム先頭の時刻は
    // 呼び出し側でフレーム長を引いて求める。
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "system clock is before the Unix epoch".to_owned())?;
    *capture_end_us = now.as_micros() as i64;

    if mic.microphone_muted {
        pcm[..required_samples].fill(0);
    }

    // 波形グラフ用に 20 ms の MIC-L (ch0) の PCM を 60 点へ間引き、可視性のため約 8 倍へ
    // 増幅する。stereo では L と R が交互に並ぶため、チャンネル数の分だけ間隔を広げる。
    // ゲインは固定で、発話が無いときやミュート中の無音は 0 になる。
    const WAVEFORM_STEP: usize = FRAME_SAMPLES / WAVEFORM_POINTS;
    for (i, point) in mic.waveform.iter_mut().enumerate() {
        let scaled = (pcm[i * WAVEFORM_STEP * channels] as i32 / 32).clamp(-100, 100);
        *point = scaled as i8;
    }
    Ok(())
}

/// 直近の PCM から作った 60 点の波形を返す
pub fn read_waveform(out: &mut [i8]) -> Result<(), String> {
    if out.len() < WAVEFORM_POINTS {
        return Err(format!(
            "waveform buffer is too small: {} < {WAVEFORM_POINTS}",
            out.len()
        ));
    }
    let guard = MICROPHONE
        .lock()
        .map_err(|_| "audio input lock poisoned".to_owned())?;
    let mic = guard
        .as_ref()
        .ok_or_else(|| "audio input is not initialized".to_owned())?;
    out[..WAVEFORM_POINTS].copy_from_slice(&mic.waveform);
    Ok(())
}

/// マイクのミュート状態を設定する (PCM を無音にする)
pub fn set_microphone_muted(muted: bool) {
    if let Ok(mut guard) = MICROPHONE.lock()
        && let Some(mic) = guard.as_mut()
    {
        mic.microphone_muted = muted;
    }
}

/// 音声入力のサンプリングレート (Hz)
pub fn sample_rate() -> i32 {
    SAMPLE_RATE
}
