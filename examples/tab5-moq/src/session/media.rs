//! カメラ・音声ワーカーを回し、esp-moq の publish 状態へフレームを送るメインループ

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use shiguredo_esp_moq::publish::{
    AUDIO_SEND_QUEUE_FRAMES, AudioFrame, AudioSendJob, AudioSendPeer, AudioSendResult,
    PublishState, VideoFrame, run_audio_dispatch, run_audio_sender,
};

use super::*;

/// カメラワーカーから届くフレームを esp-moq の publish_state セッションへ送り続ける
pub(super) async fn run(
    mut publish_state: PublishState,
    converter: H264Converter,
    codec: String,
) -> Result<(), String> {
    if !crate::ui::publish_requested() {
        return Ok(());
    }
    // カタログを送った直後にメディアを送り始めると、購読側がカタログを受けてから
    // 映像・音声の SUBSCRIBE を確立する前に relay が Largest Object を持ち、
    // 購読成立時の FETCH を誘発する。購読確立の往復を待つ小さな猶予を置く。
    tokio::time::sleep(Duration::from_millis(500)).await;
    if !crate::ui::publish_requested() {
        return Ok(());
    }
    // 送信待ちに溜まるフレームが遅延にならないようキューを絞りつつ、
    // 送信の一時的な詰まりで設定 fps の周期が崩れないよう 3 枠にする。
    let (frame_tx, mut frame_rx) = tokio::sync::mpsc::channel::<Result<CameraFrame, String>>(3);
    let desired_video_bitrate = publish_state.desired_video_bitrate.clone();
    // 再開直後でも待たずに新しい Group を始められるよう、最初のフレームを IDR にする。
    publish_state
        .force_idr_requested
        .store(true, Ordering::Release);
    let (audio_tx, audio_rx) =
        tokio::sync::mpsc::channel::<Result<AudioFrame, String>>(AUDIO_QUEUE_FRAMES);
    let audio_worker = crate::audio::spawn_audio_worker(AUDIO_WORKER_CORE, audio_tx)?;
    // 配信のカメラワーカーが動いている間は、プレビュー用のカメラ取得を止める。
    camera_worker_started();
    let camera_worker = match spawn_camera_worker(
        converter,
        publish_state.force_idr_requested.clone(),
        desired_video_bitrate.clone(),
        frame_tx,
    ) {
        Ok(worker) => worker,
        Err(error) => {
            camera_worker_stopped();
            return Err(error);
        }
    };
    let audio_handle = publish_state.client.handle();
    let audio_data_plane = publish_state.client.data_plane();
    let (audio_job_tx, audio_job_rx) =
        tokio::sync::mpsc::channel::<AudioSendJob>(AUDIO_SEND_QUEUE_FRAMES);
    let (audio_peers_tx, audio_peers_rx) =
        tokio::sync::watch::channel(Arc::<[AudioSendPeer]>::from(Vec::<AudioSendPeer>::new()));
    let (audio_result_tx, mut audio_result_rx) =
        tokio::sync::mpsc::unbounded_channel::<Result<AudioSendResult, String>>();
    let audio_sender = tokio::spawn(run_audio_sender(
        audio_handle,
        audio_data_plane,
        publish_state.audio_opus_head.clone(),
        publish_state.audio_request_id,
        audio_job_rx,
        audio_result_tx.clone(),
    ));
    let audio_dispatch = tokio::spawn(run_audio_dispatch(
        audio_rx,
        audio_job_tx,
        audio_peers_rx,
        audio_result_tx,
    ));
    let mut stop_tick = tokio::time::interval(Duration::from_millis(100));
    stop_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    stop_tick.tick().await;

    let mut encoded_frames = 0u64;
    let mut congested_windows = 0u32;
    let mut deficit_windows = 0u32;
    let mut stable_windows = 0u32;
    let mut sent_bytes = 0u64;
    let mut encode_wall_total_us = 0u128;
    let mut send_total_us = 0u128;
    let mut capture_wait_total_us = 0u128;
    let mut drain_total_us = 0u128;
    let mut scale_total_us = 0u128;
    let mut preview_total_us = 0u128;
    let mut drained_total = 0u128;
    let mut period_total_us = 0u128;
    let mut period_max_us = 0u128;
    let mut queue_total_us = 0u128;
    let mut window_started = Instant::now();
    let mut window_bytes = 0u64;
    // QUIC の累積統計は前回窓との差分も出す。最初の窓には接続確立分が含まれる。
    let mut previous_lost_packets = 0u64;
    let mut previous_retransmitted_packets = 0u64;
    let mut previous_sent_packets = 0u64;
    let mut previous_datagram_send_dropped = 0u64;

    let (result, stopped_by_ui) = loop {
        tokio::select! {
            // 制御メッセージと切断イベントを映像フレームより先に処理する。
            // 購読者ありでは映像送信が長くなるため、制御応答の遅れを防ぐ。
            biased;
            _ = stop_tick.tick() => {
                if !crate::ui::publish_requested() {
                    log::info!("publish stop requested from UI");
                    break (Ok(()), true);
                }
            }
            event = publish_state.client.next_event() => {
                let event = match event {
                    Ok(Some(event)) => event,
                    Ok(None) => break (Err("MOQT event stream ended".to_owned()), false),
                    Err(error) => {
                        break (
                            Err(format!("failed to receive a MOQT event: {error}")),
                            false,
                        );
                    }
                };
                match publish_state.handle_event(event).await {
                    Ok(true) => {
                        // 購読者の増減を音声ディスパッチタスクへ伝える。
                        let _ = audio_peers_tx.send(publish_state.audio_send_peers());
                    }
                    Ok(false) => break (Err("MOQT session ended".to_owned()), false),
                    Err(error) => break (Err(error), false),
                }
            }
            result = audio_result_rx.recv() => {
                let Some(result) = result else {
                    break (Err("audio sender ended".to_owned()), false);
                };
                match result {
                    Ok(result) => publish_state.handle_audio_send_result(result),
                    Err(error) => break (Err(error), false),
                }
            }
            message = frame_rx.recv() => {
                let Some(message) = message else {
                    break (Err("camera worker ended".to_owned()), false);
                };
                let message = match message {
                    Ok(message) => message,
                    Err(error) => break (Err(error), false),
                };
                let CameraFrame {
                    encoded,
                    timestamp_us,
                    encode_wall_us,
                    period_us,
                    completed_at,
                } = message;
                let EncodedCameraFrame {
                    converted,
                    encode_us,
                    length,
                    capture_wait_us,
                    drain_us,
                    scale_us,
                    preview_us,
                    drained_frames,
                } = encoded;
                let queue_wait_us = completed_at.elapsed().as_micros();
                let send_started = tokio::time::Instant::now();
                let frame = VideoFrame {
                    payload: converted.payload,
                    is_keyframe: converted.is_keyframe,
                };
                if let Err(error) = publish_state.send_video_frame(frame, timestamp_us).await {
                    break (Err(error), false);
                }
                // 終了した音声購読者を送信前の確認で取り除いた結果を反映する。
                let _ = audio_peers_tx.send(publish_state.audio_send_peers());
                let send_us = send_started.elapsed().as_micros();
                encoded_frames += 1;
                sent_bytes += u64::from(length);
                window_bytes += u64::from(length);
                encode_wall_total_us += encode_wall_us;
                send_total_us += send_us;
                capture_wait_total_us += u128::from(capture_wait_us);
                drain_total_us += u128::from(drain_us);
                scale_total_us += u128::from(scale_us);
                preview_total_us += u128::from(preview_us);
                drained_total += u128::from(drained_frames);
                period_total_us += period_us;
                period_max_us = period_max_us.max(period_us);
                queue_total_us += queue_wait_us;
                if encoded_frames % u64::from(VIDEO_FPS) == 0 {
                    let window = u128::from(VIDEO_FPS);
                    let send_avg_us = send_total_us / window;
                    let queue_avg_us = queue_total_us / window;
                    let window_elapsed_us = window_started.elapsed().as_micros().max(1);
                    log::info!(
                        "video encoded: frames={encoded_frames} bytes={sent_bytes} encode_us={encode_us} encode_wall_us={} send_us={} capture_wait_us={} drain_us={} scale_us={} preview_us={} drained={} period_us={} period_max_us={} queue_us={}",
                        encode_wall_total_us / window,
                        send_avg_us,
                        capture_wait_total_us / window,
                        drain_total_us / window,
                        scale_total_us / window,
                        preview_total_us / window,
                        drained_total / window,
                        period_total_us / window,
                        period_max_us,
                        queue_avg_us,
                    );
                    let transport = publish_state.client.transport_metrics().await;
                    let current_target = desired_video_bitrate.load(Ordering::Acquire);
                    let target_bytes_per_sec = u64::from(VIDEO_BITRATE) / 8;
                    let bwe_has_headroom = transport
                        .bandwidth_estimate_bytes_per_sec
                        .is_none_or(|bwe| {
                            bwe >= target_bytes_per_sec
                                .saturating_mul(BWE_HEADROOM_FACTOR)
                        });
                    let bwe_has_severe_deficit = transport
                        .bandwidth_estimate_bytes_per_sec
                        .is_some_and(|bwe| {
                            bwe < target_bytes_per_sec
                                .saturating_mul(BWE_DEFICIT_NUMERATOR)
                                / BWE_DEFICIT_DENOMINATOR
                        });
                    let congested = send_avg_us > CONGESTION_SEND_US
                        || queue_avg_us > CONGESTION_QUEUE_US
                        || !bwe_has_headroom;
                    if congested {
                        congested_windows = congested_windows.saturating_add(1);
                        if bwe_has_severe_deficit {
                            deficit_windows = deficit_windows.saturating_add(1);
                        } else {
                            deficit_windows = 0;
                        }
                        stable_windows = 0;
                    } else if current_target < VIDEO_BITRATE
                        && send_avg_us <= RECOVERY_SEND_US
                        && queue_avg_us <= RECOVERY_QUEUE_US
                        && bwe_has_headroom
                    {
                        congested_windows = 0;
                        deficit_windows = 0;
                        stable_windows = stable_windows.saturating_add(1);
                    } else {
                        congested_windows = 0;
                        deficit_windows = 0;
                        stable_windows = 0;
                    }
                    if (congested_windows >= CONGESTION_WINDOWS
                        || deficit_windows >= BWE_DEFICIT_WINDOWS)
                        && current_target > FALLBACK_VIDEO_BITRATE
                    {
                        desired_video_bitrate
                            .store(FALLBACK_VIDEO_BITRATE, Ordering::Release);
                        congested_windows = 0;
                        deficit_windows = 0;
                        stable_windows = 0;
                        log::info!(
                            "video send is congested: reducing H.264 target bitrate from {} to {} bps (send_avg_us={} queue_avg_us={} bwe_bytes_per_sec={:?} required_bwe_bytes_per_sec={})",
                            current_target,
                            FALLBACK_VIDEO_BITRATE,
                            send_avg_us,
                            queue_avg_us,
                            transport.bandwidth_estimate_bytes_per_sec,
                            target_bytes_per_sec.saturating_mul(BWE_HEADROOM_FACTOR),
                        );
                    } else if stable_windows >= RECOVERY_STABLE_WINDOWS
                        && current_target < VIDEO_BITRATE
                    {
                        desired_video_bitrate.store(VIDEO_BITRATE, Ordering::Release);
                        congested_windows = 0;
                        deficit_windows = 0;
                        stable_windows = 0;
                        log::info!(
                            "video send is stable: raising H.264 target bitrate from {} to {} bps",
                            current_target,
                            VIDEO_BITRATE
                        );
                    }
                    let target_bitrate = desired_video_bitrate.load(Ordering::Acquire);
                    let target_kbps = target_bitrate / 1000;
                    crate::ui::update_stats(&crate::ui::WindowStats {
                        fps_x100: ((window * 100 * 1_000_000) / window_elapsed_us) as u32,
                        bitrate_kbps: ((u128::from(window_bytes) * 8 * 1000) / window_elapsed_us)
                            as u32,
                        encode_avg_us: (encode_wall_total_us / window) as u32,
                        send_avg_us: send_avg_us as u32,
                        capture_wait_avg_us: (capture_wait_total_us / window) as u32,
                        queue_avg_us: queue_avg_us as u32,
                        target_kbps,
                        fallback_active: target_bitrate < VIDEO_BITRATE,
                        frames_total: encoded_frames,
                        bytes_total: sent_bytes,
                        codec: &codec,
                        video_width: VIDEO_WIDTH,
                        video_height: VIDEO_HEIGHT,
                        video_fps: VIDEO_FPS,
                        video_gop: VIDEO_GOP,
                        video_qp_min: VIDEO_QP_MIN,
                        video_qp_max: VIDEO_QP_MAX,
                        video_target_kbps: VIDEO_BITRATE / 1000,
                        fallback_kbps: FALLBACK_VIDEO_BITRATE / 1000,
                        fallback_send_us: CONGESTION_SEND_US as u32,
                        fallback_queue_us: CONGESTION_QUEUE_US as u32,
                        fallback_bwe_headroom_factor: BWE_HEADROOM_FACTOR as u32,
                    });
                    // QUIC の帯域推定・パス状態・損失・DATAGRAM 破棄を 1 秒窓で記録する。
                    // 累積値は前回窓との差分も出し、レートの変化を読み取れるようにする。
                    let lost_delta = transport
                        .lost_packets
                        .saturating_sub(previous_lost_packets);
                    let retransmitted_delta = transport
                        .retransmitted_packets
                        .saturating_sub(previous_retransmitted_packets);
                    let sent_packets_delta = transport
                        .sent_packets
                        .saturating_sub(previous_sent_packets);
                    let datagram_dropped_delta = transport
                        .datagram_send_dropped
                        .saturating_sub(previous_datagram_send_dropped);
                    previous_lost_packets = transport.lost_packets;
                    previous_retransmitted_packets = transport.retransmitted_packets;
                    previous_sent_packets = transport.sent_packets;
                    previous_datagram_send_dropped = transport.datagram_send_dropped;
                    log::info!(
                        "transport: bwe_bytes_per_sec={:?} paths={} sent_packets={} sent_packets_delta={} lost_packets={} lost_delta={} retransmitted_packets={} retransmitted_delta={} datagram_send_dropped={} datagram_send_dropped_delta={} datagram_send_queue_len={} datagram_recv_dropped={}",
                        transport.bandwidth_estimate_bytes_per_sec,
                        transport.paths.len(),
                        transport.sent_packets,
                        sent_packets_delta,
                        transport.lost_packets,
                        lost_delta,
                        transport.retransmitted_packets,
                        retransmitted_delta,
                        transport.datagram_send_dropped,
                        datagram_dropped_delta,
                        transport.datagram_send_queue_len,
                        transport.datagram_recv_dropped,
                    );
                    for (index, path) in transport.paths.iter().enumerate() {
                        log::info!(
                            "transport path: index={} bwe_bytes_per_sec={:?} pacing_bytes_per_sec={:?} cwnd={} inflight={} srtt_us={} min_rtt_us={} latest_rtt_us={} lost_packets={} retransmitted_packets={}",
                            index,
                            path.bandwidth_estimate_bytes_per_sec,
                            path.pacing_rate_bytes_per_sec,
                            path.congestion_window,
                            path.bytes_in_flight,
                            path.smoothed_rtt_us,
                            path.min_rtt_us,
                            path.latest_rtt_us,
                            path.lost_packets,
                            path.retransmitted_packets,
                        );
                    }
                    encode_wall_total_us = 0;
                    send_total_us = 0;
                    capture_wait_total_us = 0;
                    drain_total_us = 0;
                    scale_total_us = 0;
                    preview_total_us = 0;
                    drained_total = 0;
                    period_total_us = 0;
                    period_max_us = 0;
                    queue_total_us = 0;
                    window_bytes = 0;
                    window_started = Instant::now();
                }
            }
        }
    };
    // カメラと音声のワーカーを確実に終了させてから、次のセッションのために返す。
    drop(frame_rx);
    audio_dispatch.abort();
    let _ = audio_dispatch.await;
    let _ = camera_worker.join();
    camera_worker_stopped();
    let _ = audio_worker.join();
    let _ = audio_sender.await;
    drop(audio_result_rx);
    if stopped_by_ui {
        close_session_gracefully(&mut publish_state.client, "publish stopped").await;
        log::info!("MOQT session stopped");
    }
    result
}
