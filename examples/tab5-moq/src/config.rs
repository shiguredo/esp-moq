//! cfg.toml から読み込むアプリの設定
//!
//! esp-rs の `cfg.toml` の慣習に合わせて、`examples/tab5-moq/cfg.toml` の
//! `[tab5-moq]` セクションの値を build.rs が shiguredo_toml で読み、
//! `OUT_DIR/config.rs` に生成する。このファイルはその生成結果を `include!` して
//! `CONFIG` として公開する。`cfg.toml` が無いときはビルドエラーになる。
//! Track Namespace は `moqt_uri` の `#msf:<namespace>--<track>` fragment に含める。
//! CAT を使う場合は `moqt_uri` の末尾に `&cat=<base64>` を付ける。

/// アプリの設定
pub struct Config {
    /// Wi-Fi の SSID
    pub wifi_ssid: &'static str,
    /// Wi-Fi のパスワード
    pub wifi_pass: &'static str,
    /// 配信先の MOQT URL (`#msf:` fragment に Track Namespace を含む)
    pub moqt_uri: &'static str,
    /// H.264 の目標ビットレート (ビット毎秒)
    pub video_target_bitrate_bps: u32,
    /// H.264 のフレームレート (fps)
    pub video_fps: u8,
}

include!(concat!(env!("OUT_DIR"), "/config.rs"));
