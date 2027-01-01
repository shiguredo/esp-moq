//! cfg.toml から読み込むアプリの設定
//!
//! esp-rs の `cfg.toml` の慣習に合わせて、`examples/corep4x-moq/cfg.toml` の
//! `[corep4x-moq]` セクションの値を build.rs が shiguredo_toml で読み、
//! `OUT_DIR/config.rs` に生成する。このファイルはその生成結果を `include!` して
//! `CONFIG` として公開する。`cfg.toml` が無いときはビルドエラーになる。
//! Track Namespace は `moqt_uri` の `#msf:<namespace>--<track>` fragment に含める。
//! CAT を使う場合は `moqt_uri` の末尾に `&cat=<base64>` を付ける。

/// アプリの設定
pub struct Config {
    /// 配信先の MOQT URL (`#msf:` fragment に Track Namespace を含む)
    pub moqt_uri: &'static str,
    /// 液晶を初期化して LVGL UI を表示するか
    pub display_enabled: bool,
}

include!(concat!(env!("OUT_DIR"), "/config.rs"));
