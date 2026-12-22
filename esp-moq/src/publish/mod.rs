//! MOQT の publish 状態と送信処理
//!
//! 1 本の QUIC 接続上の MOQT でトラックを PUBLISH し、カタログ・映像・音声の
//! Object を送る。SUBSCRIBE / SUBSCRIBE_TRACKS への応答と、購読者ごとの Object の
//! フィルタ通過も扱う。
//!
//! カメラ・音声のワーカーや UI はここには無い。アプリはこの [`PublishState`] を作って
//! イベントとフレームを渡し、[`PublishObserver`] で統計などを受け取る。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use shiguredo_moqt::error::{REQUEST_DOES_NOT_EXIST, REQUEST_NOT_SUPPORTED};
use shiguredo_moqt::loc::LocProperties;
use shiguredo_moqt::loc::audio_config::OpusHead;
use shiguredo_moqt::message::ControlMessage;
use shiguredo_moqt::message::common::TrackNamespace;
use shiguredo_moqt::message_parameter::{
    MessageParameter, MessageParameterValue, MessageParameters, PARAM_SUBSCRIBE_TRACKS_ID,
};
use shiguredo_moqt::msf::group::{next_group_id, next_initial_group_id};
use shiguredo_moqt::session::types::SessionEvent;
use shiguredo_moqt::stream::datagram::ObjectDatagram;
use shiguredo_moqt::track_properties::{
    PROP_DYNAMIC_GROUPS, TrackProperties, TrackProperty, TrackPropertyValue,
};

use crate::moqt_client::{
    ClientEvent, DataPlaneHandle, IncomingRequest, MoqtClient, ObjectFilterOutcome,
};
use crate::transport::StreamHandle;
use crate::writer::SubgroupWriter;

/// 映像トラックの名前
pub const VIDEO_TRACK_NAME: &[u8] = b"video";
/// 音声トラックの名前
pub const AUDIO_TRACK_NAME: &[u8] = b"audio";
/// カタログトラックの名前
pub const CATALOG_TRACK_NAME: &[u8] = b"catalog";
/// PUBLISH で使うカタログの Track Alias
pub const CATALOG_TRACK_ALIAS: u64 = 0;
/// PUBLISH で使う映像の Track Alias
pub const VIDEO_TRACK_ALIAS: u64 = 1;
/// PUBLISH で使う音声の Track Alias
pub const AUDIO_TRACK_ALIAS: u64 = 2;
/// 受信 SUBSCRIBE に割り当てる Track Alias の開始値
const FIRST_PEER_TRACK_ALIAS: u64 = 10;
/// 映像とカタログの Publisher Priority
const PUBLISHER_PRIORITY: u8 = 128;
/// 音声送信タスクへ渡すキューの深さ (8 フレーム = 160 ms)
pub const AUDIO_SEND_QUEUE_FRAMES: usize = 8;
/// 音声の OBJECT_DATAGRAM の最大サイズ (バイト)。moq-pub の既定値に合わせる。
const AUDIO_DATAGRAM_MAX_SIZE: usize = 1160;
/// 音声の送信統計をログへ出す間隔 (フレーム数)。20 ms フレームで 1 秒。
const AUDIO_LOG_WINDOW_FRAMES: u64 = 50;

/// 音声 Object の配送方式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AudioDelivery {
    /// OBJECT_DATAGRAM。1 Object = 1 Group を 1 つの QUIC datagram で送る。
    Datagram,
    /// 1 Object = 1 Group ごとに 1 本の Subgroup stream を開いて送る。
    #[expect(
        dead_code,
        reason = "datagram が利用できない環境へ切り替える候補として保持する"
    )]
    Subgroup,
}

/// 音声の配送方式。まずは moq-pub の LOC ライブ音声と同じ datagram を使う。
/// ESP-IDF の tobi-quic で datagram が使えない場合は Subgroup へ切り替える。
const AUDIO_DELIVERY: AudioDelivery = AudioDelivery::Datagram;

/// 映像トラックの Track Properties。NEW_GROUP_REQUEST を受け付ける
pub fn video_track_properties() -> TrackProperties {
    let mut properties = TrackProperties::new();
    properties.push(TrackProperty {
        prop_type: PROP_DYNAMIC_GROUPS,
        value: TrackPropertyValue::VarInt(1),
    });
    properties
}

/// Opus の Audio Config (`OpusHead`) を組み立てる
pub fn opus_head(sample_rate: u32, channels: u8) -> Vec<u8> {
    OpusHead::new(sample_rate, channels).encode()
}

/// PUBLISH するトラックの種類
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackKind {
    /// 映像トラック
    Video,
    /// 音声トラック
    Audio,
    /// カタログトラック
    Catalog,
}

/// トラックを 1 つ PUBLISH し、Request ID を返す
///
/// 映像は `NEW_GROUP_REQUEST` を受け付ける Track Properties を付ける。
pub async fn publish_track(
    client: &mut MoqtClient,
    namespace: &TrackNamespace,
    kind: TrackKind,
) -> Result<u64, String> {
    let (name, alias, properties, label) = match kind {
        TrackKind::Video => (
            VIDEO_TRACK_NAME,
            VIDEO_TRACK_ALIAS,
            video_track_properties(),
            "video",
        ),
        TrackKind::Audio => (
            AUDIO_TRACK_NAME,
            AUDIO_TRACK_ALIAS,
            TrackProperties::new(),
            "audio",
        ),
        TrackKind::Catalog => (
            CATALOG_TRACK_NAME,
            CATALOG_TRACK_ALIAS,
            TrackProperties::new(),
            "catalog",
        ),
    };
    client
        .publish_track(namespace.clone(), name.to_vec(), alias, properties)
        .await
        .map_err(|error| format!("failed to PUBLISH {label}: {error}"))
}

/// Track Namespace を PUBLISH_NAMESPACE で告知し、Request ID を返す
///
/// draft-ietf-moq-transport-23 §7.7 (Publisher Interactions): namespace への購読を
/// 自分へルーティングさせる publisher は PUBLISH_NAMESPACE を明示しなければならない
/// (MUST)。relay はこの告知を受けて、下流の SUBSCRIBE_TRACKS をこの publisher へ
/// 転送する。セッションを張り直したときも呼び直す。
pub async fn publish_namespace(
    client: &mut MoqtClient,
    namespace: &TrackNamespace,
) -> Result<u64, String> {
    client
        .publish_namespace(namespace.clone(), MessageParameters::new())
        .await
        .map_err(|error| format!("failed to PUBLISH_NAMESPACE: {error}"))
}

/// 送信する映像フレーム (H.264 の AVCC 形式のアクセスユニット)
pub struct VideoFrame {
    /// SUBGROUP_OBJECT の payload に書く AVCC 形式のアクセスユニット
    pub payload: Vec<u8>,
    /// このフレームが IDR を含むキーフレームか
    pub is_keyframe: bool,
}

/// 送信する音声フレーム (Opus パケット)
pub struct AudioFrame {
    /// Opus パケットのバイト列
    pub payload: Vec<u8>,
    /// フレーム先頭のキャプチャー時刻 (Unix epoch マイクロ秒)
    pub timestamp_us: u64,
    /// エンコード時間 (マイクロ秒)
    pub encode_us: u32,
    /// ワーカーがフレームの処理を終えた時刻
    pub completed_at: Instant,
}

/// 音声の統計ウィンドウ (1 秒ぶん = `AUDIO_LOG_WINDOW_FRAMES` フレーム)
#[derive(Debug, Clone, Copy, Default)]
pub struct AudioWindowStats {
    /// 音声パケットレート (packets/s) × 100
    pub pps_x100: u32,
    /// Opus エンコード後の音声ビットレート (kbps)
    pub bitrate_kbps: u32,
    /// エンコードの平均時間 (マイクロ秒)
    pub encode_avg_us: u32,
    /// 送信の平均時間 (マイクロ秒)
    pub send_avg_us: u32,
    /// キュー待ちの平均時間 (マイクロ秒)
    pub queue_avg_us: u32,
    /// 送った音声フレームの累計
    pub frames_total: u64,
    /// 送信先ごとに数えた音声ペイロードの累計バイト数
    pub bytes_total: u64,
}

/// publish 状態がアプリへ通知するフック
pub trait PublishObserver: Send + Sync {
    /// 音声の統計ウィンドウが締まったときに呼ばれる
    fn on_audio_stats(&self, stats: &AudioWindowStats);
    /// ヒープ使用量をログへ出す (任意)
    fn log_heap(&self, _stage: &str) {}
}

mod audio;
mod audio_sender;
mod catalog;
mod events;
mod state;
mod time;

use audio_sender::*;
use state::*;
use time::*;

pub use audio::{AudioSendJob, AudioSendPeer, AudioSendResult, make_audio_send_job};
pub use audio_sender::{run_audio_dispatch, run_audio_sender};
pub use catalog::{CatalogConfig, build_catalog};
pub use state::{PublishConfig, PublishState};
pub use time::unix_us;

#[cfg(test)]
mod tests {
    use super::*;

    /// 映像の Track Properties は DYNAMIC_GROUPS=1 だけを告知すること
    #[test]
    fn video_track_properties_advertises_dynamic_groups() {
        let properties = video_track_properties();
        assert_eq!(properties.len(), 1, "プロパティは 1 件であること");
        let property = &properties.as_slice()[0];
        assert_eq!(
            property.prop_type, PROP_DYNAMIC_GROUPS,
            "DYNAMIC_GROUPS であること"
        );
        assert_eq!(
            property.value,
            TrackPropertyValue::VarInt(1),
            "DYNAMIC_GROUPS は 1 であること"
        );
    }

    /// OpusHead は Opus の識別子で始まること
    #[test]
    fn opus_head_has_the_opus_identifier() {
        let head = opus_head(48_000, 2);
        assert!(head.starts_with(b"OpusHead"), "OpusHead で始まること");
        assert_eq!(head.len(), 19, "OpusHead の長さが 19 バイトであること");
    }
}
