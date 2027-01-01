//! relay 向け音声 Object の datagram / subgroup 送信と、専用の送信タスク

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use shiguredo_moqt::loc::LocProperties;
use shiguredo_moqt::stream::datagram::ObjectDatagram;

use crate::moqt_client::{DataPlaneHandle, MoqtClient, ObjectFilterOutcome};
use crate::transport::StreamHandle;
use crate::writer::SubgroupWriter;

use super::audio::{AudioSendJob, AudioSendPeer, AudioSendResult, make_audio_send_job};
use super::{AUDIO_DATAGRAM_MAX_SIZE, AUDIO_TRACK_ALIAS, AudioFrame, PUBLISHER_PRIORITY};

/// 音声 Object を OBJECT_DATAGRAM として 1 つ送る
///
/// 送信前に `DataPlaneHandle::send_object_datagram` で購読フィルターを評価し、
/// 通った場合だけヘッダーに payload を連結して QUIC の datagram として待たずに送る。
/// 送信キューの空きが無いときは古い音声フレームが捨てられ、publish タスクは
/// 輻輳待ちで止まらない (draft-ietf-moq-loc-05 §4.1、draft-ietf-moq-transport-23 §11.2.1)。
pub async fn send_audio_datagram(
    handle: &StreamHandle,
    data_plane: &DataPlaneHandle,
    request_id: u64,
    track_alias: u64,
    group_id: u64,
    properties: &LocProperties,
    payload: &[u8],
) -> Result<ObjectFilterOutcome, String> {
    let properties_data = properties
        .encode()
        .map_err(|error| format!("failed to encode audio LOC properties: {error}"))?;
    send_audio_datagram_encoded(
        handle,
        data_plane,
        request_id,
        track_alias,
        group_id,
        &properties_data,
        payload,
    )
    .await
}

/// 事前にエンコードしたプロパティで音声 Object を OBJECT_DATAGRAM として 1 つ送る
///
/// 同じフレームを relay と複数の購読者へ送るとき、プロパティは送信先によらず同じである。
/// 呼び出し側が 1 回だけエンコードしたバイト列を渡し、送信先ごとの再エンコードを避ける。
async fn send_audio_datagram_encoded(
    handle: &StreamHandle,
    data_plane: &DataPlaneHandle,
    request_id: u64,
    track_alias: u64,
    group_id: u64,
    properties_data: &[u8],
    payload: &[u8],
) -> Result<ObjectFilterOutcome, String> {
    let object_id = 0u64;
    let mut datagram = ObjectDatagram {
        track_alias,
        group_id,
        object_id,
        publisher_priority: Some(PUBLISHER_PRIORITY),
        properties_data: Some(properties_data.to_vec()),
        end_of_group: false,
        status: None,
    };
    let header = datagram
        .encode()
        .map_err(|error| format!("failed to encode an audio OBJECT_DATAGRAM: {error}"))?;
    let total_len = header.len().saturating_add(payload.len());
    if total_len > AUDIO_DATAGRAM_MAX_SIZE {
        return Err(format!(
            "audio OBJECT_DATAGRAM is too large: {total_len} bytes (maximum {AUDIO_DATAGRAM_MAX_SIZE})"
        ));
    }
    let outcome = data_plane
        .send_object_datagram(
            request_id,
            group_id,
            object_id,
            datagram.properties_data.take(),
            None,
            false,
        )
        .map_err(|error| format!("failed to evaluate the audio subscription filter: {error}"))?;
    if outcome == ObjectFilterOutcome::Skip {
        return Ok(outcome);
    }
    let mut buf = Vec::with_capacity(total_len);
    buf.extend_from_slice(&header);
    buf.extend_from_slice(payload);
    handle
        .send_datagram_nowait_owned(buf)
        .await
        .map_err(|error| format!("failed to send an audio datagram: {error}"))?;
    Ok(outcome)
}

/// 音声ワーカーから届いたフレームを送信ジョブへ変換するタスク
///
/// PublishState の select ループから音声フレームの受け渡しを切り離す。映像送信で
/// セッションループが待っている間も、音声フレームを音声 sender task のキューへ積める。
/// 購読者一覧は watch チャネルで受け取り、フレームごとに現在の値を読む。
pub async fn run_audio_dispatch(
    mut frames: tokio::sync::mpsc::Receiver<Result<AudioFrame, String>>,
    jobs: tokio::sync::mpsc::Sender<AudioSendJob>,
    peers: tokio::sync::watch::Receiver<Arc<[AudioSendPeer]>>,
    results: tokio::sync::mpsc::UnboundedSender<Result<AudioSendResult, String>>,
) {
    let mut last_group_id = 0u64;
    let mut queue_drops = 0u64;
    while let Some(frame) = frames.recv().await {
        let frame = match frame {
            Ok(frame) => frame,
            Err(error) => {
                let _ = results.send(Err(error));
                return;
            }
        };
        let peer_list = peers.borrow().clone();
        let job = match make_audio_send_job(frame, &mut last_group_id, peer_list) {
            Ok(job) => job,
            Err(error) => {
                let _ = results.send(Err(error));
                return;
            }
        };
        match jobs.try_send(job) {
            Ok(()) => {}
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                queue_drops += 1;
                if queue_drops == 1 || queue_drops % 50 == 0 {
                    tracing::warn!(
                        "audio frame dropped: sender queue is full (sender_queue_drops={queue_drops})"
                    );
                }
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => return,
        }
    }
}

/// 音声 Object の LOC プロパティを 1 フレーム分エンコードする
fn encode_audio_properties(timestamp_us: u64, opus_head: Option<&[u8]>) -> Result<Vec<u8>, String> {
    LocProperties::audio_object(timestamp_us, None, opus_head)
        .encode()
        .map_err(|error| format!("failed to encode audio LOC properties: {error}"))
}

/// relay と購読者向けの音声 Object を送り続けるタスク
///
/// PublishState の select ループから音声 datagram の送信を切り離す。QUIC の送信完了を
/// 待つ間も、Tokio が映像送信や制御メッセージの処理を進められるようにする。
/// 最初の Object には Audio Config (`OpusHead`) を載せ、通過したら次からは省略する。
pub async fn run_audio_sender(
    handle: StreamHandle,
    data_plane: DataPlaneHandle,
    opus_head: Vec<u8>,
    request_id: u64,
    mut jobs: tokio::sync::mpsc::Receiver<AudioSendJob>,
    results: tokio::sync::mpsc::UnboundedSender<Result<AudioSendResult, String>>,
) {
    let mut config_sent = false;
    let mut peer_config_sent = HashSet::new();
    while let Some(job) = jobs.recv().await {
        let send_started = Instant::now();
        let mut sent_payload_bytes = 0u64;
        let mut passed = false;
        let mut passed_peer_request_ids = Vec::new();
        // 購読が終了した peer の Request ID を残し続けると、長期の配信で集合が単調に
        // 増える。現在の送信先に居ない ID をこのフレームで取り除く。
        if peer_config_sent.len() != job.peers.len() {
            peer_config_sent
                .retain(|request_id| job.peers.iter().any(|peer| peer.request_id == *request_id));
        }
        // プロパティは送信先によらず同じである。Audio Config を載せる版と載せない版を
        // 必要なだけ 1 回ずつ先にエンコードし、送信先ごとの再エンコードを避ける。
        let peer_needs_config = job
            .peers
            .iter()
            .any(|peer| !peer_config_sent.contains(&peer.request_id));
        let config_properties = if !config_sent || peer_needs_config {
            match encode_audio_properties(job.timestamp_us, Some(opus_head.as_slice())) {
                Ok(properties) => Some(properties),
                Err(error) => {
                    let _ = results.send(Err(error));
                    return;
                }
            }
        } else {
            None
        };
        let properties = match encode_audio_properties(job.timestamp_us, None) {
            Ok(properties) => properties,
            Err(error) => {
                let _ = results.send(Err(error));
                return;
            }
        };
        let relay_properties = if config_sent {
            properties.as_slice()
        } else {
            config_properties
                .as_deref()
                .expect("config properties are created when Audio Config has not been sent")
        };
        let outcome = send_audio_datagram_encoded(
            &handle,
            &data_plane,
            request_id,
            AUDIO_TRACK_ALIAS,
            job.group_id,
            relay_properties,
            &job.payload,
        )
        .await;
        match outcome {
            Ok(outcome) => {
                if outcome == ObjectFilterOutcome::Pass {
                    config_sent = true;
                    passed = true;
                    sent_payload_bytes += job.payload.len() as u64;
                }
            }
            Err(error) => {
                let _ = results.send(Err(error));
                return;
            }
        }
        for peer in job.peers.iter() {
            let peer_properties = if peer_config_sent.contains(&peer.request_id) {
                properties.as_slice()
            } else {
                config_properties
                    .as_deref()
                    .expect("config properties are created for a peer without Audio Config")
            };
            match send_audio_datagram_encoded(
                &handle,
                &data_plane,
                peer.request_id,
                peer.alias,
                job.group_id,
                peer_properties,
                &job.payload,
            )
            .await
            {
                Ok(outcome) => {
                    if outcome == ObjectFilterOutcome::Pass {
                        peer_config_sent.insert(peer.request_id);
                        passed_peer_request_ids.push(peer.request_id);
                        sent_payload_bytes += job.payload.len() as u64;
                    }
                }
                Err(error) => {
                    // 購読終了と送信の競合で peer への送信だけが失敗することがある。
                    // relay への送信を継続するため、peer の失敗ではタスクを止めない。
                    tracing::warn!(
                        "failed to send an audio datagram to a subscriber: request_id={} error={error}",
                        peer.request_id
                    );
                }
            }
        }
        let send_us = send_started.elapsed().as_micros() as u64;
        let result = AudioSendResult {
            group_id: job.group_id,
            timestamp_us: job.timestamp_us,
            payload_len: job.payload.len(),
            encode_us: job.encode_us,
            queue_wait_us: job.queue_wait_us,
            send_us,
            passed,
            passed_peer_request_ids,
            sent_payload_bytes,
        };
        if results.send(Ok(result)).is_err() {
            return;
        }
    }
}

/// 音声 Object を 1 本の Subgroup stream に 1 Object だけ書いて終端する
///
/// 1 Object = 1 Group のため、フレームごとにストリームを開いて閉じる
/// (draft-ietf-moq-loc-05 §4.1)。遅延したフレームは購読側で落とされるが、
/// Data Stream は再送される。
#[expect(
    clippy::too_many_arguments,
    reason = "音声 Object を送るストリームを開くのに必要な送信先の情報をそのまま受け取るため"
)]
pub async fn send_audio_subgroup(
    handle: &StreamHandle,
    data_plane: &DataPlaneHandle,
    client: &MoqtClient,
    request_id: u64,
    track_alias: u64,
    group_id: u64,
    properties: &LocProperties,
    payload: &[u8],
) -> Result<ObjectFilterOutcome, String> {
    let start_location = client.subscription_filter_start(request_id);
    let mut writer = SubgroupWriter::new(
        handle,
        data_plane,
        request_id,
        track_alias,
        group_id,
        PUBLISHER_PRIORITY,
        true,
        start_location,
    )
    .await?;
    let outcome = writer.write_object(payload, properties).await?;
    let current_start_location = client.subscription_filter_start(request_id);
    writer.finish(current_start_location).await?;
    Ok(outcome)
}
