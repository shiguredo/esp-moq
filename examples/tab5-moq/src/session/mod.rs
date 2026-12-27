//! Tab5 のカメラ映像と音声を配信先へ送る MOQT セッション

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use shiguredo_esp_moq::moqt_client::MoqtClient;
use shiguredo_esp_moq::publish::{
    AudioWindowStats, CATALOG_TRACK_ALIAS, PublishConfig, PublishObserver, PublishState, TrackKind,
    opus_head, publish_namespace, publish_track,
};
use shiguredo_moqt::message::common::TrackNamespace;

use crate::h264::H264Converter;

/// 配信先の MOQT URL (cfg.toml の `moqt_uri` でビルド時に上書きできる)
pub const MOQT_URI: &str = crate::config::CONFIG.moqt_uri;
/// SETUP の MOQT IMPLEMENTATION に載せる名前
const IMPLEMENTATION_NAME: &str = "tab5-moq";

/// `moqt_uri` の `#msf:` fragment から Track Namespace とそのテキストを取り出す
///
/// `moqt_uri` には `#msf:<namespace>--<track>` が必要で、`--` より前が
/// Track Namespace になる。CAT を使う場合の `&cat=` は namespace の解決に使わない。
pub fn namespace_from_uri() -> Result<(TrackNamespace, String), String> {
    let url = shiguredo_moqt::moqt_uri::parse_url(MOQT_URI)
        .map_err(|error| format!("invalid MOQT URL: {error}"))?;
    let namespace = shiguredo_esp_moq::resolve_namespace(None, &url)?;
    let namespace_text = shiguredo_moqt::name::serialize_namespace(&namespace);
    Ok((namespace, namespace_text))
}

/// `moqt_uri` の `#msf:` fragment から Track Namespace のテキストを取り出す
pub fn namespace_text() -> Result<String, String> {
    Ok(namespace_from_uri()?.1)
}

/// `moqt_uri` の `#msf:` fragment から C4M の CAT 認可トークンを取り出す
pub fn cat_tokens() -> Result<Vec<Vec<u8>>, String> {
    let url = shiguredo_moqt::moqt_uri::parse_url(MOQT_URI)
        .map_err(|error| format!("invalid MOQT URL: {error}"))?;
    Ok(url.cat_tokens)
}

/// 制御メッセージを待つ時間
const CONTROL_MESSAGE_TIMEOUT_MS: u64 = 30_000;
/// データストリームを待つ時間
const DATA_STREAM_TIMEOUT_MS: u64 = 30_000;
/// 音声ワーカーを固定するコア。カメラワーカー (Core 0) の周期を守るため Core 1 に置く。
const AUDIO_WORKER_CORE: i32 = 1;
/// 音声ワーカーからセッションタスクへ渡すキューの深さ (10 フレーム = 200 ms)
///
/// 映像送信の一時的な詰まりや制御メッセージ処理でセッションタスクが 60 ms 以上
/// 止まっても音声を落とさない深さにする。
const AUDIO_QUEUE_FRAMES: usize = 10;
/// H.264 のフレームレート (fps、`cfg.toml` の `video_fps`)
pub const VIDEO_FPS: u8 = crate::config::CONFIG.video_fps;
/// H.264 の目標ビットレート (ビット毎秒、`cfg.toml` の `video_target_bitrate_bps`)
pub const VIDEO_BITRATE: u32 = crate::config::CONFIG.video_target_bitrate_bps;
/// フォールバック時のビットレート上限
///
/// 目標ビットレートが上限以下のときは目標値と同じにして、フォールバックしない。
const FALLBACK_VIDEO_BITRATE_MAX: u32 = 900_000;
/// 送信キューが詰まったときに落とす H.264 のビットレート
pub const FALLBACK_VIDEO_BITRATE: u32 = if VIDEO_BITRATE < FALLBACK_VIDEO_BITRATE_MAX {
    VIDEO_BITRATE
} else {
    FALLBACK_VIDEO_BITRATE_MAX
};
/// 1 秒窓の平均送信時間がこの値を超えたら送信キューが詰まっているとみなす
///
/// 既定の 2 Mbps 設定では平常値が 22〜24 ms 程度で、従来の 25 ms は平常値に近すぎた。
/// 単発の揺らぎでフォールバックしないよう、連続窓と復帰条件と合わせて余裕を取る。
pub const CONGESTION_SEND_US: u128 = 60_000;
/// 混雑した窓がこの回数続いたらフォールバックする
const CONGESTION_WINDOWS: u32 = 3;
/// 1 秒窓の平均キュー待ちがこの値を超えたら到着遅延が増えているとみなす
const CONGESTION_QUEUE_US: u128 = 15_000;
/// フォールバック後、送信待ちがこの値以下の窓が続いたら復帰を検討する
const RECOVERY_SEND_US: u128 = 30_000;
/// フォールバック後、キュー待ちがこの値以下の窓が続いたら復帰を検討する
const RECOVERY_QUEUE_US: u128 = 10_000;
/// QUIC 帯域推定に要求する目標ビットレートの倍数
///
/// 平常時から目標値の 2 倍の帯域を要求し、帯域が細ったら早めにフォールバックする。
/// フォールバック後もこの余裕が戻るまで目標ビットレートへ戻さない。
const BWE_HEADROOM_FACTOR: u64 = 2;
/// 帯域が目標ビットレートのこの割合を下回る状態が続いたら早期フォールバックする
///
/// 起動直後の帯域推定は目標の 2 倍前後で揺れることがある。正常時は 1 窓で回復する
/// ため、明確な帯域不足のときだけ通常の連続窓数より早く反応する。
const BWE_DEFICIT_NUMERATOR: u64 = 9;
/// 早期フォールバックの帯域不足の割合の分母 (9 / 5 = 1.8 倍)
const BWE_DEFICIT_DENOMINATOR: u64 = 5;
/// 帯域不足がこの回数続いたら早期フォールバックする
const BWE_DEFICIT_WINDOWS: u32 = 2;
/// フォールバック後、送信待ち・キュー待ちが低く、帯域に余裕がある窓がこの回数続いたら目標値に戻す
const RECOVERY_STABLE_WINDOWS: u32 = 20;
/// H.264 の IDR 間隔 (フレーム数)。既定の 20 fps では 10 秒
pub const VIDEO_GOP: u8 = 200;
/// H.264 の出力幅 (カメラは 1280x720 で取得し、PPA で縮小する)
pub const VIDEO_WIDTH: u32 = 640;
/// H.264 の出力高さ
pub const VIDEO_HEIGHT: u32 = 360;
/// H.264 の最小 QP
pub const VIDEO_QP_MIN: u8 = 20;
/// H.264 の最大 QP
pub const VIDEO_QP_MAX: u8 = 38;

mod camera;
mod catalog;
mod media;

use camera::*;

pub(crate) use camera::force_video_keyframe;
pub use catalog::build_catalog;

/// プレビュー用のカメラ取得とセッションのカメラワーカーを排他するロック
static CAMERA_ACCESS: Mutex<()> = Mutex::new(());
/// セッションのカメラワーカーが動いているか
static CAMERA_WORKER_ACTIVE: AtomicBool = AtomicBool::new(false);

/// プレビュー用のカメラ取得が終わるのを待って、セッションのカメラワーカーを開始する
pub(crate) fn camera_worker_started() {
    CAMERA_WORKER_ACTIVE.store(true, Ordering::Release);
    let _guard = CAMERA_ACCESS.lock().unwrap_or_else(|e| e.into_inner());
}

/// セッションのカメラワーカーが終了したことをプレビューワーカーへ知らせる
pub(crate) fn camera_worker_stopped() {
    CAMERA_WORKER_ACTIVE.store(false, Ordering::Release);
}

/// セッション準備中など、プレビューワーカーのカメラ取得を止めるためのロックを取る
pub(crate) fn lock_camera_access() -> std::sync::MutexGuard<'static, ()> {
    CAMERA_ACCESS.lock().unwrap_or_else(|e| e.into_inner())
}

/// 配信の開始・停止と関係なく、カメラのプレビューを更新し続けるワーカーを起動する
pub(crate) fn spawn_preview_worker() -> Result<(), String> {
    crate::configure_psram_thread_stack(0)?;
    std::thread::Builder::new()
        .name("moq-preview".to_owned())
        .stack_size(256 * 1024)
        .spawn(|| {
            let interval = Duration::from_micros(1_000_000 / u64::from(VIDEO_FPS));
            let mut next_frame = Instant::now();
            loop {
                let now = Instant::now();
                if next_frame > now {
                    std::thread::sleep(next_frame - now);
                }
                next_frame += interval;
                if Instant::now() >= next_frame + interval {
                    next_frame = Instant::now();
                }
                let _guard = lock_camera_access();
                if CAMERA_WORKER_ACTIVE.load(Ordering::Acquire)
                    || crate::ui::camera_muted()
                    || !crate::ui::preview_active()
                {
                    continue;
                }
                if let Err(error) = crate::video::preview_one() {
                    log::warn!("preview frame failed: {error}");
                    drop(_guard);
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        })
        .map_err(|error| format!("failed to spawn the preview worker: {error}"))?;
    Ok(())
}

/// ISRG Root X2 の DER 証明書
const ISRG_ROOT_X2_DER: &[u8] = include_bytes!("../isrg-root-x2.der");

/// relay の旧セッションが同じトラックを所有している間の再試行間隔
const PUBLISH_OWNER_RETRY_INTERVAL: Duration = Duration::from_secs(2);
/// relay の旧セッションの所有権解放を待つ上限
///
/// relay のセッションタイムアウトより長くして、旧セッションが解放されるまで
/// 同じセッションで再試行する。
const PUBLISH_OWNER_MAX_WAIT: Duration = Duration::from_secs(35);

/// relay が旧セッションの所有権を理由に PUBLISH を拒否したか
fn is_already_owned(error: &str) -> bool {
    error.contains("already_owned") || error.contains("code=32")
}

/// `already_owned` の間、PUBLISH を同じセッションで再試行する
///
/// セッションを張り直すと再接続バックオフが伸び、旧セッションのタイムアウトも
/// 待つことになる。所有権が解放されるまで同じセッションで再試行する。
async fn publish_track_retrying(
    client: &mut MoqtClient,
    namespace: &TrackNamespace,
    kind: TrackKind,
) -> Result<u64, String> {
    let started = Instant::now();
    loop {
        match publish_track(client, namespace, kind).await {
            Ok(request_id) => return Ok(request_id),
            Err(error) if is_already_owned(&error) => {
                if started.elapsed() >= PUBLISH_OWNER_MAX_WAIT {
                    return Err(error);
                }
                log::warn!(
                    "PUBLISH {kind:?} is still owned by a previous session; retrying in {} ms",
                    PUBLISH_OWNER_RETRY_INTERVAL.as_millis()
                );
                tokio::time::sleep(PUBLISH_OWNER_RETRY_INTERVAL).await;
                if !crate::ui::publish_requested() {
                    return Err(
                        "publish stopped while waiting for the previous PUBLISH owner".to_owned(),
                    );
                }
            }
            Err(error) => return Err(error),
        }
    }
}

/// `already_owned` の間、PUBLISH_NAMESPACE を同じセッションで再試行する
async fn publish_namespace_retrying(
    client: &mut MoqtClient,
    namespace: &TrackNamespace,
) -> Result<u64, String> {
    let started = Instant::now();
    loop {
        match publish_namespace(client, namespace).await {
            Ok(request_id) => return Ok(request_id),
            Err(error) if is_already_owned(&error) => {
                if started.elapsed() >= PUBLISH_OWNER_MAX_WAIT {
                    return Err(error);
                }
                log::warn!(
                    "PUBLISH_NAMESPACE is still owned by a previous session; retrying in {} ms",
                    PUBLISH_OWNER_RETRY_INTERVAL.as_millis()
                );
                tokio::time::sleep(PUBLISH_OWNER_RETRY_INTERVAL).await;
                if !crate::ui::publish_requested() {
                    return Err(
                        "publish stopped while waiting for the previous PUBLISH_NAMESPACE owner"
                            .to_owned(),
                    );
                }
            }
            Err(error) => return Err(error),
        }
    }
}

/// 映像・音声・カタログを PUBLISH する MOQT セッションを実行する
pub async fn run(
    catalog_json: Vec<u8>,
    converter: H264Converter,
    codec: String,
) -> Result<(), String> {
    if !crate::ui::publish_requested() {
        return Ok(());
    }
    let (mut client, _receiver_acceptor) =
        shiguredo_esp_moq::connect(MOQT_URI, IMPLEMENTATION_NAME, &[ISRG_ROOT_X2_DER]).await?;
    if !crate::ui::publish_requested() {
        close_session_gracefully(&mut client, "publish stopped").await;
        return Ok(());
    }
    crate::log_heap("after MOQT connect");
    client.set_control_message_timeout_ms(Some(CONTROL_MESSAGE_TIMEOUT_MS));
    client.set_data_stream_timeout_ms(Some(DATA_STREAM_TIMEOUT_MS));

    let (namespace, _) = namespace_from_uri()?;
    let video_request_id =
        publish_track_retrying(&mut client, &namespace, TrackKind::Video).await?;
    log::info!("video PUBLISH accepted: request_id={video_request_id}");
    if !crate::ui::publish_requested() {
        close_session_gracefully(&mut client, "publish stopped").await;
        return Ok(());
    }
    let audio_request_id =
        publish_track_retrying(&mut client, &namespace, TrackKind::Audio).await?;
    log::info!("audio PUBLISH accepted: request_id={audio_request_id}");
    if !crate::ui::publish_requested() {
        close_session_gracefully(&mut client, "publish stopped").await;
        return Ok(());
    }
    let catalog_request_id =
        publish_track_retrying(&mut client, &namespace, TrackKind::Catalog).await?;
    log::info!("catalog PUBLISH accepted: request_id={catalog_request_id}");
    if !crate::ui::publish_requested() {
        close_session_gracefully(&mut client, "publish stopped").await;
        return Ok(());
    }
    // relay に namespace を告知し、下流の SUBSCRIBE_TRACKS をこの publisher へ
    // ルーティングさせる (draft-ietf-moq-transport-23 §7.7)。接続を張り直したときも
    // ここを通るため、SUBSCRIBE_TRACKS 購読者は新しい PUBLISH を受け取れる。
    let namespace_request_id = publish_namespace_retrying(&mut client, &namespace).await?;
    log::info!("namespace announced: request_id={namespace_request_id}");
    if !crate::ui::publish_requested() {
        close_session_gracefully(&mut client, "publish stopped").await;
        return Ok(());
    }
    crate::ui::set_state(crate::ui::STATE_PUBLISHING);
    crate::log_heap("after PUBLISH");

    let video_config = converter
        .avc_config()
        .ok_or_else(|| "H.264 avcC is not available before publishing".to_owned())?
        .to_vec();
    let mut publish_state = PublishState::new(
        client,
        namespace,
        PublishConfig {
            catalog_json,
            video_config,
            video_request_id,
            audio_request_id,
            audio_opus_head: opus_head(crate::audio::sample_rate(), crate::audio::channels()),
            video_bitrate: VIDEO_BITRATE,
            observer: Some(Arc::new(UiObserver)),
        },
    );
    publish_state
        .send_catalog_to(catalog_request_id, CATALOG_TRACK_ALIAS)
        .await?;
    crate::log_heap("after initial catalog");
    media::run(publish_state, converter, codec).await
}

/// esp-moq の配信オブジェクトからの通知 (音声の統計とヒープログ) を UI へ渡す
struct UiObserver;

impl PublishObserver for UiObserver {
    fn on_audio_stats(&self, stats: &AudioWindowStats) {
        crate::ui::update_audio_stats(stats);
    }

    fn log_heap(&self, stage: &str) {
        crate::log_heap(stage);
    }
}

/// 配信停止時に MOQT セッションを明示的に閉じ、relay 側のトラック所有を解放する
async fn close_session_gracefully(client: &mut MoqtClient, reason: &'static str) {
    match tokio::time::timeout(Duration::from_secs(2), client.close(0, reason)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => log::warn!("failed to close the MOQT session: {error}"),
        Err(_) => log::warn!("timed out closing the MOQT session"),
    }
}
