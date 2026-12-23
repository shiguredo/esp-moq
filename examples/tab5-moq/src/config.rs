//! cfg.toml から読み込むアプリの設定
//!
//! esp-rs の `cfg.toml` の慣習に合わせて、`examples/tab5-moq/cfg.toml` の
//! `[tab5-moq]` セクションの値を build.rs が shiguredo_toml で読み、
//! `OUT_DIR/config.rs` に生成する。このファイルはその生成結果を `include!` して
//! `CONFIG` として公開する。`cfg.toml` が無いときはビルドエラーになる。
//! Track Namespace は `moqt_uri` の `#msf:<namespace>--<track>` fragment に含める。
//! CAT を使う場合は `moqt_uri` の末尾に `&cat=<base64>` を付ける。
//! Opus のビットレートとチャンネル数は `opus_bitrate_kbps` と `opus_channels` で指定する。

/// アプリの設定
pub struct Config {
    /// Wi-Fi の SSID
    pub wifi_ssid: &'static str,
    /// Wi-Fi のパスワード
    pub wifi_pass: &'static str,
    /// 配信先の MOQT URL (`#msf:` fragment に Track Namespace を含む)
    pub moqt_uri: &'static str,
    /// Opus の目標ビットレート (kbps)。32 または 64 (省略時は 64)
    pub opus_bitrate_kbps: u32,
    /// Opus のチャンネル数 (1 = mono、2 = stereo。省略時は 1)
    pub opus_channels: u8,
}

include!(concat!(env!("OUT_DIR"), "/config.rs"));
