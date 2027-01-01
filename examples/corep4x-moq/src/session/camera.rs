//! カメラワーカー (カメラ取得・PPA・H.264 エンコードを 20 fps で回す) と映像制御

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use shiguredo_esp_moq::publish::unix_us;

use crate::h264::{ConvertedFrame, H264Converter};

use super::*;

/// 次のエンコードフレームを IDR にする
pub(crate) fn force_video_keyframe() -> Result<(), String> {
    crate::video::force_idr()
        .map_err(|error| format!("failed to force the next H.264 frame to be an IDR: {error}"))?;
    log::info!("requested an IDR for the next H.264 frame");
    Ok(())
}

/// 実行中の H.264 エンコーダーの目標ビットレートを変更する
pub(super) fn set_video_bitrate(bitrate: u32) -> Result<(), String> {
    crate::video::set_bitrate(bitrate)
        .map_err(|error| format!("failed to set the H.264 bitrate to {bitrate}: {error}"))
}

/// カメラから取得して AVCC へ変換したフレームと、その処理時間
pub(super) struct EncodedCameraFrame {
    pub(super) converted: ConvertedFrame,
    pub(super) encode_us: u32,
    pub(super) length: u32,
    pub(super) capture_wait_us: u32,
    pub(super) drain_us: u32,
    pub(super) scale_us: u32,
    pub(super) preview_us: u32,
    pub(super) drained_frames: u32,
}

/// カメラワーカーがメインの送信タスクへ渡すフレーム
pub(super) struct CameraFrame {
    pub(super) encoded: EncodedCameraFrame,
    pub(super) timestamp_us: u64,
    pub(super) encode_wall_us: u128,
    pub(super) period_us: u128,
    pub(super) completed_at: Instant,
}

/// カメラ取得・PPA・H.264 エンコードを専用スレッドで 20 fps に回す
///
/// メインの Tokio タスクは制御メッセージと MOQT への送信だけを担当する。
/// 送信がフロー制御で待たされている間に、次のフレームの取得とエンコードを
/// ワーカーが進められるようにして、2 Mbps でも 20 fps を保つ。
pub(super) fn spawn_camera_worker(
    mut converter: H264Converter,
    force_idr_requested: Arc<AtomicBool>,
    desired_video_bitrate: Arc<AtomicU32>,
    frame_tx: tokio::sync::mpsc::Sender<Result<CameraFrame, String>>,
) -> Result<std::thread::JoinHandle<()>, String> {
    // MOQT セッションスレッドを作ったあとも PSRAM のスタック設定を使う。既定の内部 RAM に
    // 256 KiB は確保できないため、スレッドを作る直前に既定設定を入れ直す。
    crate::configure_psram_thread_stack(0)?;
    std::thread::Builder::new()
        .name("moq-camera".to_owned())
        .stack_size(256 * 1024)
        .spawn(move || {
            let interval = Duration::from_micros(1_000_000 / u64::from(VIDEO_FPS));
            let mut next_frame = Instant::now();
            let mut previous_frame_started: Option<Instant> = None;
            let mut applied_bitrate = VIDEO_BITRATE;
            let mut camera_muted = false;
            loop {
                let now = Instant::now();
                if next_frame > now {
                    std::thread::sleep(next_frame - now);
                }
                if crate::ui::camera_muted() {
                    if !camera_muted {
                        log::info!("camera muted: pausing video capture and delivery");
                        camera_muted = true;
                    }
                    // ミュート中はカメラの取得とエンコードを行わず、解除の確認だけを続ける。
                    previous_frame_started = None;
                    next_frame = Instant::now() + interval;
                    continue;
                }
                if camera_muted {
                    log::info!("camera unmuted: resuming video capture with a keyframe");
                    camera_muted = false;
                    previous_frame_started = None;
                    next_frame = Instant::now();
                    if let Err(error) = force_video_keyframe() {
                        log::warn!("{error}");
                    }
                }
                let requested_bitrate = desired_video_bitrate.load(Ordering::Acquire);
                if requested_bitrate != applied_bitrate {
                    match set_video_bitrate(requested_bitrate) {
                        Ok(()) => {
                            log::info!(
                                "H.264 target bitrate changed from {} to {} bps",
                                applied_bitrate,
                                requested_bitrate
                            );
                            applied_bitrate = requested_bitrate;
                        }
                        Err(error) => log::warn!("{error}"),
                    }
                }
                if force_idr_requested.swap(false, Ordering::AcqRel)
                    && let Err(error) = force_video_keyframe()
                {
                    log::warn!("{error}");
                }
                let encode_started = Instant::now();
                let period_us = previous_frame_started
                    .map(|previous| encode_started.duration_since(previous).as_micros())
                    .unwrap_or(0);
                previous_frame_started = Some(encode_started);
                // スケジュールの締切より遅く開始した分。TIMESTAMP は実際の開始時刻では
                // なく、20 fps の締切グリッドに置く。遅れは到着側の遅延として扱う。
                let deadline_late_us = encode_started
                    .saturating_duration_since(next_frame)
                    .as_micros() as u64;
                let encoded = match encode_camera_frame(&mut converter) {
                    Ok(Some(encoded)) => encoded,
                    Ok(None) => {
                        // カメラは接続されているが、フレームがまだ届いていない。
                        // この周期はスキップして次の周期で再試行する。
                        previous_frame_started = None;
                        next_frame += interval;
                        let now = Instant::now();
                        if now >= next_frame + interval {
                            next_frame = now;
                        }
                        continue;
                    }
                    Err(error) => {
                        let _ = frame_tx.blocking_send(Err(error));
                        return;
                    }
                };
                let encode_wall_us = encode_started.elapsed().as_micros();
                // スケーリングとエンコードに要した時間だけを引いて、最新フレームを
                // 取得した時刻に近い LOC TIMESTAMP にする。受信側はこの時刻を基準に
                // 遅延を計算する。
                let pipeline_after_capture_us =
                    u64::from(encoded.scale_us) + u64::from(encoded.encode_us);
                let timestamp_us = match unix_us() {
                    Ok(unix_us) => unix_us
                        .saturating_sub(pipeline_after_capture_us)
                        .saturating_sub(deadline_late_us),
                    Err(error) => {
                        let _ = frame_tx.blocking_send(Err(error));
                        return;
                    }
                };
                let completed_at = Instant::now();
                let camera_frame = CameraFrame {
                    encoded,
                    timestamp_us,
                    encode_wall_us,
                    period_us,
                    completed_at,
                };
                if frame_tx.blocking_send(Ok(camera_frame)).is_err() {
                    return;
                }
                next_frame += interval;
                let now = Instant::now();
                if now >= next_frame + interval {
                    next_frame = now;
                }
            }
        })
        .map_err(|error| format!("failed to spawn the camera worker: {error}"))
}

/// カメラから 1 フレームを取得し、AVCC 形式へ変換する
pub(super) fn encode_camera_frame(
    converter: &mut H264Converter,
) -> Result<Option<EncodedCameraFrame>, String> {
    let frame = match crate::video::encode_one()
        .map_err(|error| format!("camera/H.264 encode failed: {error}"))?
    {
        Some(frame) => frame,
        None => return Ok(None),
    };
    if frame.data.is_null() || frame.length == 0 {
        return Err("camera/H.264 encode returned an empty frame".to_owned());
    }
    let data = unsafe { std::slice::from_raw_parts(frame.data, frame.length as usize) };
    let converted = converter.convert(data, frame.frame_type)?;
    Ok(Some(EncodedCameraFrame {
        converted,
        encode_us: frame.encode_us,
        length: frame.length,
        capture_wait_us: frame.capture_wait_us,
        drain_us: frame.drain_us,
        scale_us: frame.scale_us,
        preview_us: frame.preview_us,
        drained_frames: frame.drained_frames,
    }))
}
