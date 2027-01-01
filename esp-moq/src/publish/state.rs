//! publish 状態と、映像・カタログの送信

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::time::Instant;

use bytes::Bytes;
use futures_util::future::join_all;
use shiguredo_moqt::loc::LocProperties;
use shiguredo_moqt::message::common::TrackNamespace;

use crate::moqt_client::{MoqtClient, ObjectFilterOutcome};
use crate::writer::SubgroupWriter;

use super::time::{next_group_id_at, unix_ms};
use super::{
    FIRST_PEER_TRACK_ALIAS, PUBLISHER_PRIORITY, PublishObserver, TrackKind, VIDEO_TRACK_ALIAS,
    VideoFrame,
};

/// 受信 SUBSCRIBE で確立した映像の購読
pub(super) struct VideoPeer {
    /// SUBSCRIBE の Request ID
    pub(super) request_id: u64,
    /// SUBSCRIBE_OK で通知した Track Alias
    pub(super) alias: u64,
    /// 現在の Group のストリーム。Group の途中で参加した購読では次の Group まで `None`
    pub(super) writer: Option<SubgroupWriter>,
}

/// 受信 SUBSCRIBE で確立した音声の購読
pub(super) struct AudioPeer {
    /// SUBSCRIBE の Request ID
    pub(super) request_id: u64,
    /// SUBSCRIBE_OK で通知した Track Alias
    pub(super) alias: u64,
    /// この購読へ Audio Config 付きの最初の audio Object を送ったか
    pub(super) audio_config_sent: bool,
}

/// 受理した SUBSCRIBE_TRACKS 要求と、その要求から送った派生 PUBLISH の記録
///
/// prefix は REQUEST_UPDATE で更新されうる。同じ SUBSCRIBE_TRACKS から同じ Track を
/// 二重に PUBLISH してはならない (draft-ietf-moq-transport-23 §9.5.2) ため、
/// 送った Track の種類を記録する。
pub(super) struct SubscribeTracksRequest {
    /// SUBSCRIBE_TRACKS の Request ID
    pub(super) request_id: u64,
    /// 現在の Track Namespace Prefix
    pub(super) prefix: TrackNamespace,
    /// この要求から派生 PUBLISH を送った Track の種類
    pub(super) sent: Vec<TrackKind>,
}

/// SUBSCRIBE_TRACKS の結果として送った派生 PUBLISH の受理待ち
pub(super) struct PendingDerivedPublish {
    /// 元の SUBSCRIBE_TRACKS の Request ID
    pub(super) subscribe_tracks_request_id: u64,
    /// 派生 PUBLISH の Request ID
    pub(super) request_id: u64,
    /// 派生 PUBLISH の Track 種別
    pub(super) kind: TrackKind,
    /// 派生 PUBLISH の Track Alias
    pub(super) alias: u64,
}

/// publish 状態。接続済みの MOQT クライアントでトラックを PUBLISH し、
/// カタログ・映像・音声の Object を送る
pub struct PublishState {
    /// MOQT クライアント
    pub client: MoqtClient,
    /// 配信する Track Namespace
    pub(super) namespace: TrackNamespace,
    /// カタログの object payload
    pub(super) catalog_json: Vec<u8>,
    /// 映像キーフレーム Object の VIDEO_CONFIG に載せる avcC (LOC 0x0D)
    pub(super) video_config: Vec<u8>,
    /// 映像を PUBLISH したときの Request ID
    pub(super) video_request_id: u64,
    /// 音声を PUBLISH したときの Request ID
    pub audio_request_id: u64,
    /// 最初の audio Object に載せる OpusHead (Audio Config)
    pub audio_opus_head: Vec<u8>,
    /// 受信 SUBSCRIBE に割り当てる次の Track Alias
    pub(super) next_peer_alias: u64,
    /// カタログで最後に使った Group ID
    pub(super) last_catalog_group_id: u64,
    /// 映像で最後に使った Group ID
    pub(super) last_video_group_id: u64,
    /// 音声で最後に使った Group ID
    pub(super) last_audio_group_id: u64,
    /// 送信中なら現在の映像 Group ID
    pub(super) active_video_group_id: Option<u64>,
    /// 現在の映像 Group で次に送る Object ID
    pub(super) video_object_id: u64,
    /// PUBLISH した映像トラックへ送るストリーム
    pub(super) video_writer: Option<SubgroupWriter>,
    /// 受信 SUBSCRIBE で確立した映像購読
    pub(super) video_peers: Vec<VideoPeer>,
    /// 受信 SUBSCRIBE で確立した音声購読
    pub(super) audio_peers: Vec<AudioPeer>,
    /// 受理した SUBSCRIBE_TRACKS 要求
    pub(super) subscribe_tracks_requests: Vec<SubscribeTracksRequest>,
    /// SUBSCRIBE_TRACKS の結果として送り、受理を待っている派生 PUBLISH
    pub(super) pending_derived_publishes: Vec<PendingDerivedPublish>,
    /// relay 向けの音声 PUBLISH へ Audio Config 付きの最初の Object を送ったか
    pub(super) audio_config_sent: bool,
    /// 音声送信タスクのキューが満杯で落としたフレーム数
    pub(super) audio_send_queue_drops: u64,
    /// 音声 Object を送った累計フレーム数
    pub(super) audio_frames_sent: u64,
    /// 音声 Object として送信先ごとに送った累計ペイロードバイト数
    pub(super) audio_bytes_sent: u64,
    /// 音声の送信統計ウィンドウの開始時刻
    pub(super) audio_window_started: Instant,
    /// 統計ウィンドウ内で送った音声フレーム数
    pub(super) audio_window_frames: u64,
    /// 統計ウィンドウ内でエンコードした音声ペイロードの合計バイト数
    pub(super) audio_window_bytes: u64,
    /// 統計ウィンドウ内のエンコード時間合計 (マイクロ秒)
    pub(super) audio_window_encode_us: u64,
    /// 統計ウィンドウ内の送信処理時間合計 (マイクロ秒)
    pub(super) audio_window_send_us: u64,
    /// 統計ウィンドウ内のキュー待ち時間合計 (マイクロ秒)
    pub(super) audio_window_queue_us: u64,
    /// 次のフレームを IDR にするようカメラワーカーへ依頼したか
    pub force_idr_requested: Arc<AtomicBool>,
    /// カメラワーカーが適用する H.264 の目標ビットレート
    pub desired_video_bitrate: Arc<AtomicU32>,
    /// アプリへ統計などを通知するフック
    pub(super) observer: Option<Arc<dyn PublishObserver>>,
}

impl PublishState {
    /// カタログを指定した購読または PUBLISH 向けに新しい Group で 1 Object 送る
    pub async fn send_catalog_to(&mut self, request_id: u64, alias: u64) -> Result<(), String> {
        let group_id = next_group_id_at(unix_ms()?, &mut self.last_catalog_group_id)?;
        let start_location = self.client.subscription_filter_start(request_id);
        let handle = self.client.handle();
        let data_plane = self.client.data_plane();
        let mut writer = SubgroupWriter::new(
            &handle,
            &data_plane,
            request_id,
            alias,
            group_id,
            PUBLISHER_PRIORITY,
            false,
            start_location,
        )
        .await?;
        let outcome = writer
            .write_object(&self.catalog_json, &LocProperties::new())
            .await?;
        if outcome == ObjectFilterOutcome::Skip {
            return Err("catalog object was skipped by a subscription filter".to_owned());
        }
        let current_start_location = self.client.subscription_filter_start(request_id);
        writer.finish(current_start_location).await?;
        tracing::info!(
            "catalog object sent: request_id={request_id} group_id={group_id} bytes={}",
            self.catalog_json.len()
        );
        Ok(())
    }

    /// 新しい IDR で映像 Group を開始し、既存の Group のストリームを終端する
    pub(super) async fn begin_video_group(&mut self) -> Result<(), String> {
        let first_group = self.active_video_group_id.is_none();
        if let Some(writer) = self.video_writer.take() {
            let start_location = self.client.subscription_filter_start(self.video_request_id);
            writer.finish(start_location).await?;
        }
        for peer in &mut self.video_peers {
            if let Some(writer) = peer.writer.take() {
                let start_location = self.client.subscription_filter_start(peer.request_id);
                writer.finish(start_location).await?;
            }
        }

        let group_id = next_group_id_at(unix_ms()?, &mut self.last_video_group_id)?;
        let handle = self.client.handle();
        let data_plane = self.client.data_plane();
        let start_location = self.client.subscription_filter_start(self.video_request_id);
        self.video_writer = Some(
            SubgroupWriter::new(
                &handle,
                &data_plane,
                self.video_request_id,
                VIDEO_TRACK_ALIAS,
                group_id,
                PUBLISHER_PRIORITY,
                true,
                start_location,
            )
            .await?,
        );
        for peer in &mut self.video_peers {
            let start_location = self.client.subscription_filter_start(peer.request_id);
            peer.writer = Some(
                SubgroupWriter::new(
                    &handle,
                    &data_plane,
                    peer.request_id,
                    peer.alias,
                    group_id,
                    PUBLISHER_PRIORITY,
                    true,
                    start_location,
                )
                .await?,
            );
        }
        self.active_video_group_id = Some(group_id);
        self.video_object_id = 0;
        if first_group && let Some(observer) = &self.observer {
            observer.log_heap("after first video group opened");
        }
        tracing::info!(
            "video group started: group_id={group_id} peers={}",
            self.video_peers.len()
        );
        Ok(())
    }

    /// 1 フレームをすべての映像送信先へ書く
    pub async fn send_video_frame(
        &mut self,
        frame: VideoFrame,
        timestamp_us: u64,
    ) -> Result<(), String> {
        // relay が購読をキャンセルした peer へ書き込むと Session がエラーを返すため、
        // 送信前に確立済みの購読だけを残す
        self.remove_terminated_peers();
        if frame.is_keyframe {
            self.begin_video_group().await?;
        }
        let Some(group_id) = self.active_video_group_id else {
            tracing::debug!("skipping a non-keyframe before the first IDR");
            return Ok(());
        };
        let object_id = self.video_object_id;
        // LOC の VIDEO_CONFIG (0x0D) は avcC を運ぶ。カタログの inline initData は
        // ブラウザー向けだが、moq-sub の MP4 録画は最初のキーフレーム Object の
        // VIDEO_CONFIG から H.264 の sample entry を組み立てるため、キーフレームに載せる。
        let video_config = frame.is_keyframe.then_some(self.video_config.as_slice());
        // プロパティは送信先によらず同じなので、先に 1 回だけエンコードして全 writer で共有する
        let properties_data =
            LocProperties::video_object(timestamp_us, None, frame.is_keyframe, video_config)
                .encode()
                .map_err(|error| format!("failed to encode LOC properties: {error}"))?;
        // payload は 1 回だけ `Bytes` へ変換し、全 writer で確保を共有する。
        let payload = Bytes::from(frame.payload);
        let payload_len = payload.len();
        // relay と各購読者へのストリーム書き込みは独立しているため、並行して待つ。
        // 1 本ずつ待つと、購読者がいる間はセッションループが映像送信待ちで長く止まり、
        // 音声フレームの受信が遅れる。
        let mut writes = Vec::with_capacity(1 + self.video_peers.len());
        if let Some(writer) = self.video_writer.as_mut() {
            writes.push(writer.write_object_encoded_bytes(payload.clone(), Some(&properties_data)));
        }
        for peer in &mut self.video_peers {
            if let Some(writer) = peer.writer.as_mut() {
                writes.push(
                    writer.write_object_encoded_bytes(payload.clone(), Some(&properties_data)),
                );
            }
        }
        for result in join_all(writes).await {
            let _ = result?;
        }
        self.video_object_id += 1;
        tracing::debug!(
            "video object sent: group_id={group_id} object_id={object_id} keyframe={} bytes={}",
            frame.is_keyframe,
            payload_len
        );
        Ok(())
    }

    /// 次の受信 SUBSCRIBE 用の Track Alias を払い出す
    pub(super) fn allocate_peer_alias(&mut self) -> Result<u64, String> {
        let alias = self.next_peer_alias;
        self.next_peer_alias = self
            .next_peer_alias
            .checked_add(1)
            .ok_or_else(|| "peer track alias counter overflowed".to_owned())?;
        Ok(alias)
    }

    /// 終端済みの peer 購読を一覧から除く
    ///
    /// relay は購読者からのキャンセルを受けると、その購読へ Object を送る必要がなくなる。
    /// 終端済みの購読へ書き込むと Session がエラーを返すため、フレームを送る前に
    /// 確立済みでない購読を取り除く。relay が要求を終端した通知は
    /// `SessionEvent::RequestTerminated` のうち Malformed Track 以外はアプリへ
    /// 配送されないため、送信直前に Session の状態を見て判定する。
    pub(super) fn remove_terminated_peers(&mut self) {
        let client = &self.client;
        self.video_peers
            .retain(|peer| client.subscription_is_established(peer.request_id));
        self.audio_peers
            .retain(|peer| client.subscription_is_established(peer.request_id));
    }
}

/// publish 状態を作るための設定
pub struct PublishConfig {
    /// カタログの object payload (MSF catalog JSON)
    pub catalog_json: Vec<u8>,
    /// 映像キーフレーム Object の VIDEO_CONFIG に載せる avcC (LOC 0x0D)
    pub video_config: Vec<u8>,
    /// 映像を PUBLISH したときの Request ID
    pub video_request_id: u64,
    /// 音声を PUBLISH したときの Request ID
    pub audio_request_id: u64,
    /// 最初の audio Object に載せる OpusHead (Audio Config)
    pub audio_opus_head: Vec<u8>,
    /// H.264 の初期目標ビットレート (ビット毎秒)
    pub video_bitrate: u32,
    /// 統計などを通知するフック
    pub observer: Option<Arc<dyn PublishObserver>>,
}

impl PublishState {
    /// 接続済みの MOQT クライアントから publish 状態を作る
    pub fn new(client: MoqtClient, namespace: TrackNamespace, config: PublishConfig) -> Self {
        Self {
            client,
            namespace,
            catalog_json: config.catalog_json,
            video_config: config.video_config,
            video_request_id: config.video_request_id,
            audio_request_id: config.audio_request_id,
            audio_opus_head: config.audio_opus_head,
            next_peer_alias: FIRST_PEER_TRACK_ALIAS,
            last_catalog_group_id: 0,
            last_video_group_id: 0,
            last_audio_group_id: 0,
            active_video_group_id: None,
            video_object_id: 0,
            video_writer: None,
            video_peers: Vec::new(),
            audio_peers: Vec::new(),
            subscribe_tracks_requests: Vec::new(),
            pending_derived_publishes: Vec::new(),
            audio_config_sent: false,
            audio_send_queue_drops: 0,
            audio_frames_sent: 0,
            audio_bytes_sent: 0,
            audio_window_started: Instant::now(),
            audio_window_frames: 0,
            audio_window_bytes: 0,
            audio_window_encode_us: 0,
            audio_window_send_us: 0,
            audio_window_queue_us: 0,
            force_idr_requested: Arc::new(AtomicBool::new(false)),
            desired_video_bitrate: Arc::new(AtomicU32::new(config.video_bitrate)),
            observer: config.observer,
        }
    }
}
