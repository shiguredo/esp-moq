//! PublishState の音声送信処理 (1 フレーム = 1 Object = 1 Group)

use std::sync::Arc;
use std::time::Instant;

use shiguredo_moqt::loc::LocProperties;

use crate::moqt_client::{DataPlaneHandle, MoqtClient, ObjectFilterOutcome};
use crate::transport::StreamHandle;

use super::audio_sender::{send_audio_datagram, send_audio_subgroup};
use super::time::{next_group_id_at, unix_ms};
use super::{
    AUDIO_DELIVERY, AUDIO_LOG_WINDOW_FRAMES, AUDIO_TRACK_ALIAS, AudioDelivery, AudioFrame,
    AudioWindowStats, PublishState,
};

/// 音声 Object を送る購読者
#[derive(Debug, Clone, Copy)]
pub struct AudioSendPeer {
    /// 購読の Request ID
    pub request_id: u64,
    /// 購読の Track Alias
    pub alias: u64,
}

/// relay と購読者向けの音声 Object を送信タスクへ渡すジョブ
pub struct AudioSendJob {
    /// Opus パケットのバイト列
    pub payload: Vec<u8>,
    /// Group ID
    pub group_id: u64,
    /// フレーム先頭の TIMESTAMP (Unix epoch マイクロ秒)
    pub timestamp_us: u64,
    /// エンコード時間 (マイクロ秒)
    pub encode_us: u32,
    /// publish タスクのキュー待ち時間 (マイクロ秒)
    pub queue_wait_us: u64,
    /// このフレームを送る音声購読者
    pub peers: Arc<[AudioSendPeer]>,
}

/// 音声送信タスクが返す 1 フレーム分の送信結果
pub struct AudioSendResult {
    /// Group ID
    pub group_id: u64,
    /// FRAME 先頭の TIMESTAMP
    pub timestamp_us: u64,
    /// Opus パケットの長さ
    pub payload_len: usize,
    /// エンコード時間 (マイクロ秒)
    pub encode_us: u32,
    /// publish タスクのキュー待ち時間 (マイクロ秒)
    pub queue_wait_us: u64,
    /// 送信タスクが要した時間 (マイクロ秒)
    pub send_us: u64,
    /// 購読フィルターを通過したか
    pub passed: bool,
    /// 購読フィルターを通過した音声購読者の Request ID
    pub passed_peer_request_ids: Vec<u64>,
    /// 通過した送信先ごとの payload バイト数の合計
    pub sent_payload_bytes: u64,
}

/// 音声フレームから送信タスクへ渡すジョブを作る
///
/// Group ID は音声フレームごとに単調増加させる。PublishState の select ループから
/// 切り離した音声ディスパッチタスクが使う。
pub fn make_audio_send_job(
    frame: AudioFrame,
    last_group_id: &mut u64,
    peers: Arc<[AudioSendPeer]>,
) -> Result<AudioSendJob, String> {
    let group_id = next_group_id_at(unix_ms()?, last_group_id)?;
    let queue_wait_us = frame.completed_at.elapsed().as_micros() as u64;
    Ok(AudioSendJob {
        payload: frame.payload,
        group_id,
        timestamp_us: frame.timestamp_us,
        encode_us: frame.encode_us,
        queue_wait_us,
        peers,
    })
}

impl PublishState {
    /// 現在の音声購読者を送信タスク向けの一覧にして返す
    pub fn audio_send_peers(&self) -> Arc<[AudioSendPeer]> {
        self.audio_peers
            .iter()
            .map(|peer| AudioSendPeer {
                request_id: peer.request_id,
                alias: peer.alias,
            })
            .collect::<Vec<_>>()
            .into()
    }

    /// 1 音声フレームを relay と全音声購読者へ送る
    ///
    /// 音声は 1 フレーム = 1 Object = 1 Group とし、送信先ごとに最初の Object へ
    /// Audio Config (`OpusHead`) を載せる (draft-ietf-moq-loc-05 §2.3.3.1 / §4.1)。
    ///
    /// datagram 配送は購読者がいる場合も専用の送信タスクへ渡し、PublishState の select
    /// ループが QUIC の送信完了待ちで止まらないようにする。Subgroup 配送ではこの場で送る。
    pub async fn send_audio_frame(
        &mut self,
        frame: AudioFrame,
        audio_jobs: &tokio::sync::mpsc::Sender<AudioSendJob>,
    ) -> Result<(), String> {
        // relay が購読をキャンセルした peer へ書き込むと Session がエラーを返すため、
        // 送信前に確立済みの購読だけを残す
        self.remove_terminated_peers();
        let group_id = next_group_id_at(unix_ms()?, &mut self.last_audio_group_id)?;
        let timestamp_us = frame.timestamp_us;
        let queue_wait_us = frame.completed_at.elapsed().as_micros() as u64;
        if AUDIO_DELIVERY == AudioDelivery::Datagram {
            let job = AudioSendJob {
                payload: frame.payload,
                group_id,
                timestamp_us,
                encode_us: frame.encode_us,
                queue_wait_us,
                peers: self.audio_send_peers(),
            };
            return match audio_jobs.try_send(job) {
                Ok(()) => Ok(()),
                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                    self.audio_send_queue_drops += 1;
                    if self.audio_send_queue_drops == 1 || self.audio_send_queue_drops % 50 == 0 {
                        tracing::warn!(
                            "audio frame dropped: sender queue is full (sender_queue_drops={})",
                            self.audio_send_queue_drops
                        );
                    }
                    Ok(())
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                    Err("audio sender task is not running".to_owned())
                }
            };
        }
        let send_started = Instant::now();
        let handle = self.client.handle();
        let data_plane = self.client.data_plane();
        // OpusHead は送信先の初回 Object に載せるだけで書き換えないため、clone せず借用する
        let opus_head = &self.audio_opus_head;
        let mut sent_payload_bytes = 0u64;

        let properties = LocProperties::audio_object(
            timestamp_us,
            None,
            if self.audio_config_sent {
                None
            } else {
                Some(opus_head.as_slice())
            },
        );
        let outcome = send_audio_object(
            &handle,
            &data_plane,
            &self.client,
            self.audio_request_id,
            AUDIO_TRACK_ALIAS,
            group_id,
            &properties,
            &frame.payload,
        )
        .await?;
        if outcome == ObjectFilterOutcome::Pass {
            self.audio_config_sent = true;
            sent_payload_bytes += frame.payload.len() as u64;
        }
        for index in 0..self.audio_peers.len() {
            let (request_id, alias, config_sent) = {
                let peer = &self.audio_peers[index];
                (peer.request_id, peer.alias, peer.audio_config_sent)
            };
            let properties = LocProperties::audio_object(
                timestamp_us,
                None,
                if config_sent {
                    None
                } else {
                    Some(opus_head.as_slice())
                },
            );
            let outcome = send_audio_object(
                &handle,
                &data_plane,
                &self.client,
                request_id,
                alias,
                group_id,
                &properties,
                &frame.payload,
            )
            .await?;
            if outcome == ObjectFilterOutcome::Pass {
                self.audio_peers[index].audio_config_sent = true;
                sent_payload_bytes += frame.payload.len() as u64;
            }
        }

        let send_us = send_started.elapsed().as_micros() as u64;
        self.record_audio_send(
            group_id,
            timestamp_us,
            frame.payload.len(),
            frame.encode_us,
            queue_wait_us,
            send_us,
            sent_payload_bytes,
        );
        Ok(())
    }

    /// 1 音声フレーム分の送信結果を統計へ積み、必要ならログへ出す
    #[expect(
        clippy::too_many_arguments,
        reason = "1 音声フレームの送信結果をそのまま受け取るため"
    )]
    pub fn record_audio_send(
        &mut self,
        group_id: u64,
        timestamp_us: u64,
        payload_len: usize,
        encode_us: u32,
        queue_wait_us: u64,
        send_us: u64,
        sent_payload_bytes: u64,
    ) {
        self.audio_frames_sent += 1;
        self.audio_bytes_sent += sent_payload_bytes;
        self.audio_window_frames += 1;
        // ビットレートと平均パケット長は Opus エンコード後の 1 フレーム分の大きさで測る。
        // 同じフレームを relay と各購読者へ送るため、送信先ごとのバイト数を使うと
        // 購読者の人数だけ増えて、エンコードした音声のビットレートと食い違う。
        self.audio_window_bytes += payload_len as u64;
        self.audio_window_encode_us += u64::from(encode_us);
        self.audio_window_send_us += send_us;
        self.audio_window_queue_us += queue_wait_us;
        if self.audio_frames_sent == 1 {
            tracing::info!(
                "first audio object sent: group_id={group_id} timestamp_us={timestamp_us} bytes={payload_len} peers={}",
                self.audio_peers.len()
            );
        }
        if self.audio_window_frames >= AUDIO_LOG_WINDOW_FRAMES {
            let window = self.audio_window_frames;
            let elapsed_us = self.audio_window_started.elapsed().as_micros().max(1);
            let pps_x100 = (window * 100 * 1_000_000) / elapsed_us as u64;
            let kbps = (self.audio_window_bytes * 8 * 1000) / elapsed_us as u64;
            let encode_avg_us = self.audio_window_encode_us / window;
            let send_avg_us = self.audio_window_send_us / window;
            let queue_avg_us = self.audio_window_queue_us / window;
            let stats = AudioWindowStats {
                pps_x100: u32::try_from(pps_x100).unwrap_or(u32::MAX),
                bitrate_kbps: u32::try_from(kbps).unwrap_or(u32::MAX),
                encode_avg_us: u32::try_from(encode_avg_us).unwrap_or(u32::MAX),
                send_avg_us: u32::try_from(send_avg_us).unwrap_or(u32::MAX),
                queue_avg_us: u32::try_from(queue_avg_us).unwrap_or(u32::MAX),
                frames_total: self.audio_frames_sent,
                bytes_total: self.audio_bytes_sent,
            };
            if let Some(observer) = &self.observer {
                observer.on_audio_stats(&stats);
            }
            tracing::info!(
                "audio sent: frames={} pps_x100={} kbps={} avg_bytes={} encode_us={} send_us={} queue_us={} peers={} config_sent={}",
                self.audio_frames_sent,
                pps_x100,
                kbps,
                self.audio_window_bytes / window,
                encode_avg_us,
                send_avg_us,
                queue_avg_us,
                self.audio_peers.len(),
                self.audio_config_sent
            );
            self.audio_window_started = Instant::now();
            self.audio_window_frames = 0;
            self.audio_window_bytes = 0;
            self.audio_window_encode_us = 0;
            self.audio_window_send_us = 0;
            self.audio_window_queue_us = 0;
        }
    }

    /// 音声送信タスクから返った 1 フレームの結果を統計へ反映する
    pub fn handle_audio_send_result(&mut self, result: AudioSendResult) {
        if result.passed {
            self.audio_config_sent = true;
        }
        for request_id in &result.passed_peer_request_ids {
            if let Some(peer) = self
                .audio_peers
                .iter_mut()
                .find(|peer| peer.request_id == *request_id)
            {
                peer.audio_config_sent = true;
            }
        }
        self.record_audio_send(
            result.group_id,
            result.timestamp_us,
            result.payload_len,
            result.encode_us,
            result.queue_wait_us,
            result.send_us,
            result.sent_payload_bytes,
        );
    }
}

/// 設定された配送方式で 1 つの音声 Object を送る
#[expect(
    clippy::too_many_arguments,
    reason = "音声 Object を送るのに必要な送信先と属性をそのまま受け取るため"
)]
async fn send_audio_object(
    handle: &StreamHandle,
    data_plane: &DataPlaneHandle,
    client: &MoqtClient,
    request_id: u64,
    track_alias: u64,
    group_id: u64,
    properties: &LocProperties,
    payload: &[u8],
) -> Result<ObjectFilterOutcome, String> {
    match AUDIO_DELIVERY {
        AudioDelivery::Datagram => {
            send_audio_datagram(
                handle,
                data_plane,
                request_id,
                track_alias,
                group_id,
                properties,
                payload,
            )
            .await
        }
        AudioDelivery::Subgroup => {
            send_audio_subgroup(
                handle,
                data_plane,
                client,
                request_id,
                track_alias,
                group_id,
                properties,
                payload,
            )
            .await
        }
    }
}
