//! ESP32-P4X-Function-EV-Board の ES8311 マイク入力 (I2S std mono)
//!
//! ボード BSP が初期化する I2C / I2S と ES8311 コーデックデバイスを使う。
//! 波形の間引きとマイクのミュートを担当する。

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use esp_idf_svc::sys;
use esp_idf_svc::sys::esp_codec_dev;

/// サンプリングレート (Hz)
pub const SAMPLE_RATE: i32 = 48000;
/// 20 ms あたりのチャンネルごとのサンプル数
pub const FRAME_SAMPLES: usize = 960;
/// 音声波形グラフの点数
pub const WAVEFORM_POINTS: usize = 60;
/// マイク入力のチャンネル数 (ES8311 はモノラル)
const MIC_CHANNELS: usize = 1;
/// マイク入力のゲイン (dB)
const INPUT_GAIN_DB: f32 = 30.0;

/// マイク入力の状態
struct Microphone {
    /// BSP が作った ES8311 のコーデックデバイス
    dev: esp_codec_dev::esp_codec_dev_handle_t,
    /// 1 フレーム分の PCM バッファー
    frame: [i16; FRAME_SAMPLES],
    /// 波形グラフへ渡す直近の 60 点
    waveform: [i8; WAVEFORM_POINTS],
    /// マイクがミュートされているか
    microphone_muted: bool,
}

// コーデックハンドルは初期化後に単一のワーカースレッドだけが使う。
unsafe impl Send for Microphone {}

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

    // BSP が I2C バスと I2S (std mono) を初期化し、ES8311 のコーデックデバイスを返す。
    // 表示・タッチ・カメラと同じ I2C バスを共有する。
    let dev = unsafe { sys::bsp_p4x::bsp_audio_codec_microphone_init() };
    if dev.is_null() {
        return Err("bsp_audio_codec_microphone_init returned null".to_owned());
    }

    let mut fs = esp_codec_dev::esp_codec_dev_sample_info_t {
        bits_per_sample: 16,
        channel: MIC_CHANNELS as u8,
        channel_mask: 0,
        sample_rate: SAMPLE_RATE as u32,
        mclk_multiple: 256,
    };
    let ret = unsafe { esp_codec_dev::esp_codec_dev_open(dev, &mut fs) };
    if ret != esp_codec_dev::ESP_CODEC_DEV_OK as i32 {
        unsafe {
            esp_codec_dev::esp_codec_dev_delete(dev);
        }
        return Err(format!("esp_codec_dev_open failed: {}", esp_err_name(ret)));
    }
    let ret = unsafe { esp_codec_dev::esp_codec_dev_set_in_gain(dev, INPUT_GAIN_DB) };
    if ret != esp_codec_dev::ESP_CODEC_DEV_OK as i32 {
        unsafe {
            esp_codec_dev::esp_codec_dev_close(dev);
            esp_codec_dev::esp_codec_dev_delete(dev);
        }
        return Err(format!(
            "esp_codec_dev_set_in_gain failed: {}",
            esp_err_name(ret)
        ));
    }

    *MICROPHONE
        .lock()
        .map_err(|_| "audio input lock poisoned".to_owned())? = Some(Microphone {
        dev,
        frame: [0; FRAME_SAMPLES],
        waveform: [0; WAVEFORM_POINTS],
        microphone_muted: false,
    });

    log::info!(
        "microphone input ready: sample_rate={} frame_samples={} mic_channels={} gain_db={}",
        SAMPLE_RATE,
        FRAME_SAMPLES,
        MIC_CHANNELS,
        INPUT_GAIN_DB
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
    for _ in 0..2 {
        let ret = unsafe {
            esp_codec_dev::esp_codec_dev_read(
                mic.dev,
                mic.frame.as_mut_ptr().cast(),
                core::mem::size_of_val(&mic.frame) as i32,
            )
        };
        if ret != esp_codec_dev::ESP_CODEC_DEV_OK as i32 {
            return Err(format!(
                "failed to discard stale microphone frames: {}",
                esp_err_name(ret)
            ));
        }
    }
    Ok(())
}

/// 1 フレームの PCM を読み、mono PCM として返す
pub fn read_frame(pcm: &mut [i16], capture_end_us: &mut i64) -> Result<(), String> {
    if pcm.len() < FRAME_SAMPLES {
        return Err(format!(
            "PCM buffer is too small: {} < {FRAME_SAMPLES}",
            pcm.len()
        ));
    }
    let mut guard = MICROPHONE
        .lock()
        .map_err(|_| "audio input lock poisoned".to_owned())?;
    let mic = guard
        .as_mut()
        .ok_or_else(|| "audio input is not initialized".to_owned())?;

    let ret = unsafe {
        esp_codec_dev::esp_codec_dev_read(
            mic.dev,
            mic.frame.as_mut_ptr().cast(),
            core::mem::size_of_val(&mic.frame) as i32,
        )
    };
    if ret != esp_codec_dev::ESP_CODEC_DEV_OK as i32 {
        return Err(format!(
            "failed to read microphone frame: {}",
            esp_err_name(ret)
        ));
    }
    pcm[..FRAME_SAMPLES].copy_from_slice(&mic.frame);

    // 読み出しが返った時点は 20 ms フレームの末尾に近い。フレーム先頭の時刻は
    // 呼び出し側でフレーム長を引いて求める。
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "system clock is before the Unix epoch".to_owned())?;
    *capture_end_us = now.as_micros() as i64;

    if mic.microphone_muted {
        pcm[..FRAME_SAMPLES].fill(0);
    }

    // 波形グラフ用に 20 ms の PCM を 60 点へ間引き、可視性のため約 8 倍へ増幅する。
    // ゲインは固定で、発話が無いときやミュート中の無音は 0 になる。
    const WAVEFORM_STEP: usize = FRAME_SAMPLES / WAVEFORM_POINTS;
    for (i, point) in mic.waveform.iter_mut().enumerate() {
        let scaled = (pcm[i * WAVEFORM_STEP] as i32 / 32).clamp(-100, 100);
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
