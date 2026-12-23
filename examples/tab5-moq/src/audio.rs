//! Tab5 のマイク音声 (tab5_audio) を esp-opus クレートで Opus にエンコードし、
//! MOQT セッションへ渡す音声ワーカー

use std::sync::Mutex;
use std::time::Instant;

use esp_opus::encoder::{Application, Encoder, EncoderConfig};
use esp_opus::frame_duration::FrameDuration;

/// 音声波形グラフへ渡すサンプル点数 (tab5_audio.h の点数と一致させる)
const AUDIO_WAVEFORM_POINTS: usize = 60;
/// 1 フレーム (20 ms) の PCM サンプル数 (tab5_audio.h の値と一致させる)
const AUDIO_FRAME_SAMPLES: usize = 960;
/// stereo を含む 1 フレームの PCM バッファーの最大サンプル数
const AUDIO_PCM_SAMPLES: usize = AUDIO_FRAME_SAMPLES * 2;
/// Opus の complexity (0〜10)
const OPUS_COMPLEXITY: u8 = 0;
/// 1 フレームの長さ (マイクロ秒)
const OPUS_FRAME_DURATION_US: u64 = 20000;

static OPUS_ENCODER: Mutex<Option<Encoder>> = Mutex::new(None);

/// 1 フレーム (20 ms) の Opus パケット
pub struct EncodedAudioFrame {
    /// Opus パケットのバイト列
    pub payload: Vec<u8>,
    /// フレーム先頭のキャプチャー時刻 (Unix epoch マイクロ秒)
    pub timestamp_us: u64,
    /// `esp_opus_enc_process` の処理時間 (マイクロ秒)
    pub encode_us: u32,
    /// ワーカーがフレームの処理を終えた時刻
    pub completed_at: Instant,
}

/// 音声入力と Opus エンコーダーを初期化する
pub fn init() -> Result<(), String> {
    crate::audio_input::init().map_err(|error| format!("audio initialization failed: {error}"))?;

    let channel_count = channels();
    let config = EncoderConfig {
        sample_rate: crate::audio_input::sample_rate() as u32,
        channels: channel_count,
        bitrate: bitrate(),
        frame_duration: FrameDuration::Ms20,
        // 32 kbps の音声では、音楽向けの Audio より音声向けの Voip の方が聞き取りやすい
        application: Application::Voip,
        complexity: OPUS_COMPLEXITY,
        fec: false,
        dtx: false,
        vbr: false,
    };
    let encoder = Encoder::new(&config)
        .map_err(|error| format!("Opus encoder initialization failed: {error}"))?;
    let expected_in_size =
        AUDIO_FRAME_SAMPLES * usize::from(channel_count) * core::mem::size_of::<i16>();
    if encoder.input_size() != expected_in_size {
        return Err(format!(
            "unexpected Opus input frame size: in_size={} expected={expected_in_size}",
            encoder.input_size()
        ));
    }
    log::info!(
        "Opus encoder ready: sample_rate={} channels={} bitrate={} complexity={} in_size={} out_size={}",
        config.sample_rate,
        config.channels,
        config.bitrate,
        config.complexity,
        encoder.input_size(),
        encoder.output_size()
    );
    *OPUS_ENCODER
        .lock()
        .map_err(|_| "Opus encoder lock poisoned".to_owned())? = Some(encoder);
    Ok(())
}

/// Opus のチャンネル数 (1 = mono、2 = stereo)
pub fn channels() -> u8 {
    crate::config::CONFIG.opus_channels
}

/// Opus のサンプリングレート (Hz)
pub fn sample_rate() -> u32 {
    crate::audio_input::sample_rate() as u32
}

/// Opus の目標ビットレート (bps)。cfg.toml の kbps 設定を bps へ換算する
pub fn bitrate() -> u32 {
    crate::config::CONFIG.opus_bitrate_kbps * 1000
}

/// 1 音声フレームの長さ (マイクロ秒)
pub fn frame_duration_us() -> u64 {
    OPUS_FRAME_DURATION_US
}

/// Opus エンコーダーの状態をリセットする
fn reset_encoder() -> Result<(), String> {
    let mut guard = OPUS_ENCODER
        .lock()
        .map_err(|_| "Opus encoder lock poisoned".to_owned())?;
    let encoder = guard
        .as_mut()
        .ok_or_else(|| "Opus encoder is not initialized".to_owned())?;
    encoder.reset().map_err(|error| error.to_string())
}

/// エンコーダーが推奨する 1 フレームの出力バッファーサイズ (バイト)
fn output_size() -> Result<usize, String> {
    let guard = OPUS_ENCODER
        .lock()
        .map_err(|_| "Opus encoder lock poisoned".to_owned())?;
    let encoder = guard
        .as_ref()
        .ok_or_else(|| "Opus encoder is not initialized".to_owned())?;
    Ok(encoder.output_size())
}

/// PCM 1 フレームを Opus エンコードし、パケット長とエンコード時間 (マイクロ秒) を返す
fn encode_opus(pcm: &[i16], packet: &mut [u8]) -> Result<(usize, u32), String> {
    let mut guard = OPUS_ENCODER
        .lock()
        .map_err(|_| "Opus encoder lock poisoned".to_owned())?;
    let encoder = guard
        .as_mut()
        .ok_or_else(|| "Opus encoder is not initialized".to_owned())?;
    let started = Instant::now();
    let encoded_bytes = encoder
        .encode(pcm, packet)
        .map_err(|error| error.to_string())?;
    let encode_us = started.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;
    Ok((encoded_bytes, encode_us))
}

/// 音声ワーカースレッドを起動する
///
/// Opus エンコーダーは大きいスタックを使うため、MOQT セッションやカメラと同じく
/// PSRAM 上の 256 KiB スタックを持つ専用スレッドで動かす。ワーカーは 20 ms ごとに
/// 音声フレームをエンコードし、`frame_tx` が満杯ならフレームを落とす。
pub fn spawn_audio_worker(
    pin_to_core: i32,
    frame_tx: tokio::sync::mpsc::Sender<Result<EncodedAudioFrame, String>>,
) -> Result<std::thread::JoinHandle<()>, String> {
    crate::configure_psram_thread_stack(pin_to_core)?;
    std::thread::Builder::new()
        .name("moq-audio".to_owned())
        .stack_size(crate::SESSION_THREAD_STACK_SIZE)
        .spawn(move || run_audio_worker(frame_tx))
        .map_err(|error| format!("failed to spawn the audio worker: {error}"))
}

/// 音声ワーカーの本体
fn run_audio_worker(frame_tx: tokio::sync::mpsc::Sender<Result<EncodedAudioFrame, String>>) {
    if let Err(error) = reset_encoder() {
        let _ = frame_tx.blocking_send(Err(error));
        return;
    }
    if let Err(error) = crate::audio_input::start_session() {
        let _ = frame_tx.blocking_send(Err(format!("failed to start the audio session: {error}")));
        return;
    }
    let frame_duration_us = frame_duration_us();
    let channel_count = usize::from(channels());
    log::info!("audio worker started: frame_duration_us={frame_duration_us}");

    // 推奨出力バッファーはビットレートとチャンネル数で変わるため、
    // 固定値ではなくエンコーダーが返すサイズを使う。
    let mut packet = match output_size() {
        Ok(size) => vec![0u8; size],
        Err(error) => {
            let _ = frame_tx.blocking_send(Err(error));
            return;
        }
    };
    let mut dropped_frames = 0u64;
    let mut microphone_muted_applied = false;
    let mut waveform_read_failed = false;
    let mut waveform = [0i8; AUDIO_WAVEFORM_POINTS];
    // stereo のときは MIC-L と MIC-R の 2 倍のサンプルを 1 フレームで扱う。
    let mut pcm = [0i16; AUDIO_PCM_SAMPLES];
    let pcm_samples = AUDIO_FRAME_SAMPLES * channel_count;
    loop {
        // ミュート中は Opus へ渡す PCM をネイティブ側で無音にする。フレーム送信は
        // 続けて音声トラックのタイムラインを維持する。
        let microphone_muted = crate::ui::microphone_muted();
        if microphone_muted != microphone_muted_applied {
            microphone_muted_applied = microphone_muted;
            log::info!(
                "audio worker: microphone {}",
                if microphone_muted {
                    "muted (encoding silence)"
                } else {
                    "unmuted"
                }
            );
        }
        crate::audio_input::set_microphone_muted(microphone_muted);
        let mut capture_end_us: i64 = 0;
        if let Err(error) = crate::audio_input::read_frame(
            &mut pcm[..pcm_samples],
            channel_count,
            &mut capture_end_us,
        ) {
            let _ = frame_tx.blocking_send(Err(format!("audio capture failed: {error}")));
            log::warn!("audio worker stopped after a capture failure");
            return;
        }
        let (out_len, encode_us) = match encode_opus(&pcm[..pcm_samples], &mut packet) {
            Ok(result) => result,
            Err(error) => {
                let _ = frame_tx.blocking_send(Err(error.clone()));
                log::warn!("audio worker stopped after an Opus encode failure: {error}");
                return;
            }
        };
        if out_len > packet.len() {
            let _ = frame_tx.blocking_send(Err(format!("invalid encoded audio length: {out_len}")));
            return;
        }

        // 直近フレームの PCM 波形を UI の音声グラフへ渡す。取得できなくても配信は続ける。
        if let Err(error) = crate::audio_input::read_waveform(&mut waveform) {
            if !waveform_read_failed {
                waveform_read_failed = true;
                log::warn!("audio waveform read failed: {error}");
            }
        } else {
            waveform_read_failed = false;
            crate::ui::update_audio_waveform(&waveform);
        }

        // 読み出し完了時刻は 20 ms フレームの末尾に近い。フレーム先頭の時刻へ戻し、
        // 映像と同じくキャプチャー時刻を TIMESTAMP の基準にする。
        let timestamp_us = u64::try_from(capture_end_us)
            .unwrap_or(0)
            .saturating_sub(frame_duration_us);
        let frame = EncodedAudioFrame {
            payload: packet[..out_len].to_vec(),
            timestamp_us,
            encode_us,
            completed_at: Instant::now(),
        };
        match frame_tx.try_send(Ok(frame)) {
            Ok(()) => {}
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                dropped_frames += 1;
                if dropped_frames == 1 || dropped_frames % 50 == 0 {
                    log::warn!(
                        "audio frame dropped: send queue is full (dropped_total={dropped_frames})"
                    );
                }
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                log::info!("audio worker stopped: send queue is closed");
                return;
            }
        }
    }
}
