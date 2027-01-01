//! MSF カタログの構築

use base64ct::{Base64, Encoding};
use shiguredo_moqt::msf::catalog_builder::{
    AudioTrackParams, CatalogSyncParams, VideoTrackParams, build_catalog_json,
};
use shiguredo_moqt::msf::{
    MsfCatalogDocument, MsfCompression, MsfInitData, MsfInitDataKind, MsfPackaging, StreamMapping,
};

/// Catalog の initDataList で avcC を参照する ID
const VIDEO_CONFIG_INIT_DATA_ID: &str = "video-config";

/// MSF カタログを組み立てるための設定
pub struct CatalogConfig<'a> {
    /// カタログに入れる Track Namespace (`/` 区切りの文字列)
    pub namespace: &'a str,
    /// 映像トラックの codec 文字列 (例: avc1.42C016)
    pub codec: &'a str,
    /// 映像の幅
    pub video_width: u32,
    /// 映像の高さ
    pub video_height: u32,
    /// 映像のフレームレート
    pub video_fps: u8,
    /// 映像のビットレート (ビット毎秒)
    pub video_bitrate: u32,
    /// 映像の GOP (フレーム数)
    pub video_gop: u8,
    /// 音声のサンプルレート
    pub audio_sample_rate: u32,
    /// 音声のチャネル数
    pub audio_channels: u8,
    /// 音声のビットレート (ビット毎秒)
    pub audio_bitrate: u32,
    /// 目標レイテンシー (ミリ秒)
    pub target_latency_ms: u64,
    /// C4M の CAT 認可トークン。空でない場合は各 track に authInfo を載せる
    pub cat_tokens: &'a [Vec<u8>],
}

/// 映像の codec と avcC、音声の設定から MSF のカタログ JSON を組み立てる
///
/// `moqt-devtools` は最初の `VideoDecoder.configure()` で catalog の inline
/// 初期化データを `description` に使う。Object の `VIDEO_CONFIG` だけでは
/// configure 前に反映されないため、avcC を inline の initDataList に載せる。
/// 音声の Audio Config (`OpusHead`) は各送信先の最初の audio Object に載せるため、
/// カタログには `initRef` と `object-property` のエントリだけを載せる
/// (draft-ietf-moq-msf-02 §5.1.7 / §5.2.14、draft-ietf-moq-loc-05 §2.3.3.1)。
pub fn build_catalog(config: &CatalogConfig<'_>, avc_config: &[u8]) -> Result<Vec<u8>, String> {
    let video = VideoTrackParams {
        track_name: "video",
        namespace: config.namespace,
        packaging: MsfPackaging::Loc,
        init_segment: None,
        codec: config.codec,
        width: config.video_width,
        height: config.video_height,
        fps: Some(u32::from(config.video_fps)),
        bitrate: config.video_bitrate / 1000,
        max_group_duration_ms: Some(
            u64::from(config.video_gop) * 1000 / u64::from(config.video_fps),
        ),
        stream_mapping: StreamMapping::Group,
        video_config_in_objects: false,
        content_protection_ref_ids: None,
    };
    let channel_config = match config.audio_channels {
        1 => "1",
        2 => "2",
        channels => return Err(format!("unsupported Opus channel count: {channels}")),
    };
    let audio = AudioTrackParams {
        track_name: "audio",
        namespace: config.namespace,
        packaging: MsfPackaging::Loc,
        init_segment: None,
        codec: "opus",
        samplerate: config.audio_sample_rate,
        channel_config,
        // AudioTrackParams の bitrate は kbps。カタログの JSON では bps になる。
        bitrate: config.audio_bitrate / 1000,
        audio_config_in_objects: true,
        content_protection_ref_ids: None,
    };
    let json = build_catalog_json(
        Some(&video),
        Some(&audio),
        CatalogSyncParams {
            render_group: 1,
            target_latency_ms: config.target_latency_ms,
        },
        config.cat_tokens,
        &[],
    )
    .map_err(|error| format!("failed to build the MSF catalog: {error}"))?;

    let document = MsfCatalogDocument::decode(&json, MsfCompression::None)
        .map_err(|error| format!("failed to decode the generated MSF catalog: {error}"))?;
    let MsfCatalogDocument::Full(mut catalog) = document else {
        return Err("the generated MSF catalog was not a full catalog".to_owned());
    };
    let video_track = catalog
        .tracks
        .iter_mut()
        .find(|track| track.name == "video")
        .ok_or_else(|| "the generated MSF catalog has no video track".to_owned())?;
    video_track.init_ref = Some(VIDEO_CONFIG_INIT_DATA_ID.to_owned());
    catalog.init_data_list.push(MsfInitData {
        id: VIDEO_CONFIG_INIT_DATA_ID.to_owned(),
        kind: MsfInitDataKind::Inline,
        data: Base64::encode_string(avc_config),
    });
    MsfCatalogDocument::Full(catalog)
        .encode(MsfCompression::None)
        .map_err(|error| format!("failed to encode the MSF catalog: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config<'a>(cat_tokens: &'a [Vec<u8>]) -> CatalogConfig<'a> {
        CatalogConfig {
            namespace: "test/ns",
            codec: "avc1.42C016",
            video_width: 640,
            video_height: 360,
            video_fps: 20,
            video_bitrate: 2_000_000,
            video_gop: 200,
            audio_sample_rate: 48_000,
            audio_channels: 1,
            audio_bitrate: 64_000,
            target_latency_ms: 275,
            cat_tokens,
        }
    }

    /// CAT トークンがあるときだけ各トラックに authInfo を載せること
    #[test]
    fn catalog_reflects_cat_tokens_in_auth_info() {
        let avc_config = [0x01, 0x02, 0x03];

        let without_tokens = build_catalog(&test_config(&[]), &avc_config)
            .expect("CAT トークンなしでカタログを構築できること");
        let without_text =
            String::from_utf8(without_tokens).expect("カタログは UTF-8 の JSON であること");
        assert!(
            !without_text.contains("authInfo"),
            "CAT トークンが無ければ authInfo を載せないこと: {without_text}"
        );

        let tokens = [vec![0x01, 0x02, 0x03]];
        let with_tokens = build_catalog(&test_config(&tokens), &avc_config)
            .expect("CAT トークンありでカタログを構築できること");
        let with_text =
            String::from_utf8(with_tokens).expect("カタログは UTF-8 の JSON であること");
        assert!(
            with_text.contains(r#""authInfo":{"cat":"%cat%"}"#),
            "CAT トークンがあれば authInfo を載せること: {with_text}"
        );
        assert!(
            !with_text.contains("01,02,03"),
            "トークンの値をカタログに埋め込まないこと: {with_text}"
        );
    }
}
