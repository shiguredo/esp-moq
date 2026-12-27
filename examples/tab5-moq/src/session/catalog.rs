//! MSF カタログの構築

use shiguredo_esp_moq::publish::CatalogConfig;

use super::*;

/// 検出した映像 codec と avcC、音声の設定から MSF のカタログ JSON を組み立てる
pub fn build_catalog(codec: &str, avc_config: &[u8]) -> Result<Vec<u8>, String> {
    // `moqt_uri` の `#msf:` fragment から取り出した namespace を使う。
    // MSF catalog には `/` 区切りで入れる。
    let catalog_namespace = namespace_text()?.replace('-', "/");
    let tokens = cat_tokens()?;
    let config = CatalogConfig {
        namespace: &catalog_namespace,
        codec,
        video_width: VIDEO_WIDTH,
        video_height: VIDEO_HEIGHT,
        video_fps: VIDEO_FPS,
        video_bitrate: VIDEO_BITRATE,
        video_gop: VIDEO_GOP,
        audio_sample_rate: crate::audio::sample_rate(),
        audio_channels: crate::audio::channels(),
        audio_bitrate: crate::audio::bitrate(),
        // 既定の 20 fps のフレーム間隔 (50 ms) の 5.5 倍を目標にする。
        // SPS VUI と 900 kbps フォールバックで 2 台同時 90 秒が安定している。
        target_latency_ms: 275,
        cat_tokens: &tokens,
    };
    shiguredo_esp_moq::publish::build_catalog(&config, avc_config)
}
