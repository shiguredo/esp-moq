//! relay 向け音声 Object の datagram / subgroup 送信と、専用の送信タスク

use super::*;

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
    let properties_data = Some(
        properties
            .encode()
            .map_err(|error| format!("failed to encode audio LOC properties: {error}"))?,
    );
    let object_id = 0u64;
    let datagram = ObjectDatagram {
        track_alias,
        group_id,
        object_id,
        publisher_priority: Some(PUBLISHER_PRIORITY),
        properties_data: properties_data.clone(),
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
            properties_data,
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
        .send_datagram_nowait(&buf)
        .await
        .map_err(|error| format!("failed to send an audio datagram: {error}"))?;
    Ok(outcome)
}

/// relay 向けの音声 Object を送り続けるタスク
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
    while let Some(job) = jobs.recv().await {
        let properties = LocProperties::audio_object(
            job.timestamp_us,
            None,
            if config_sent {
                None
            } else {
                Some(opus_head.as_slice())
            },
        );
        let send_started = Instant::now();
        let outcome = send_audio_datagram(
            &handle,
            &data_plane,
            request_id,
            AUDIO_TRACK_ALIAS,
            job.group_id,
            &properties,
            &job.payload,
        )
        .await;
        let send_us = send_started.elapsed().as_micros() as u64;
        match outcome {
            Ok(outcome) => {
                let passed = outcome == ObjectFilterOutcome::Pass;
                if passed {
                    config_sent = true;
                }
                let result = AudioSendResult {
                    group_id: job.group_id,
                    timestamp_us: job.timestamp_us,
                    payload_len: job.payload.len(),
                    encode_us: job.encode_us,
                    queue_wait_us: job.queue_wait_us,
                    send_us,
                    passed,
                    sent_payload_bytes: if passed { job.payload.len() as u64 } else { 0 },
                };
                if results.send(Ok(result)).is_err() {
                    return;
                }
            }
            Err(error) => {
                let _ = results.send(Err(error));
                return;
            }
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
