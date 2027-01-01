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
        // 20 fps のフレーム間隔 (50 ms) の 2 倍を目標にする。
        // P4X の実測ではスケール約 12 ms、エンコード約 5 ms、送信約 6 ms で、
        // 275 ms は余裕を取りすぎていたため 100 ms まで下げる。
        target_latency_ms: 100,
        cat_tokens: &tokens,
    };
    shiguredo_esp_moq::publish::build_catalog(&config, avc_config)
}
