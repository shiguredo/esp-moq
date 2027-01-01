//! tab5-moq のビルド設定。
//!
//! `esp-idf-sys` に ESP-IDF のビルド設定を出力させる。
//!
//! `bindings/` の bindgen 用ヘッダーの変更は `esp-idf-sys` のネイティブビルドを
//! 自動では再実行させない。`scripts/build-tab5-moq.sh` が更新時刻を見て
//! `cargo clean -p esp-idf-sys` を実行する。

use std::env;
use std::fs;
use std::path::Path;

/// 映像の目標ビットレートの既定値 (ビット毎秒)
const DEFAULT_VIDEO_TARGET_BITRATE_BPS: u32 = 2_000_000;
/// 映像のフレームレートの既定値 (fps)
const DEFAULT_VIDEO_FPS: u8 = 20;
/// 映像のフレームレートの下限
const MIN_VIDEO_FPS: u8 = 1;
/// 映像のフレームレートの上限。現在のカメラ出力の最大値に合わせる
const MAX_VIDEO_FPS: u8 = 30;

/// `cfg.toml` の `[tab5-moq]` セクションから読んだアプリの設定
struct AppConfig {
    wifi_ssid: String,
    wifi_pass: String,
    moqt_uri: String,
    video_target_bitrate_bps: u32,
    video_fps: u8,
}

/// `cfg.toml` の `[tab5-moq]` セクションからアプリの設定を読む
///
/// `cfg.toml` が無いときはエラーにする。Track Namespace は `moqt_uri` の
/// `#msf:` fragment に含める。`moqt_uri` は必須で、既定値を持たない。
fn load_app_config(path: &Path) -> Result<AppConfig, String> {
    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!(
                "{} was not found; copy cfg.toml.example to cfg.toml",
                path.display()
            ));
        }
        Err(error) => return Err(format!("failed to read {}: {error}", path.display())),
    };
    let table = shiguredo_toml::from_str(&contents)
        .map_err(|error| format!("failed to parse {}: {error}", path.display()))?;
    let section = table
        .get("tab5-moq")
        .and_then(shiguredo_toml::Value::as_table)
        .ok_or_else(|| format!("{} has no [tab5-moq] section", path.display()))?;

    let string = |key: &str, default: &str| -> Result<String, String> {
        match section.get(key) {
            Some(value) => value
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("{key} in {} is not a string", path.display())),
            None => Ok(default.to_owned()),
        }
    };
    let positive_u32 = |key: &str, default: u32| -> Result<u32, String> {
        match section.get(key) {
            Some(value) => {
                let integer = value
                    .as_integer()
                    .ok_or_else(|| format!("{key} in {} is not an integer", path.display()))?;
                if integer <= 0 {
                    return Err(format!(
                        "{key} in {} must be greater than zero",
                        path.display()
                    ));
                }
                u32::try_from(integer)
                    .map_err(|_| format!("{key} in {} is too large", path.display()))
            }
            None => Ok(default),
        }
    };
    let bounded_u8 = |key: &str, default: u8, min: u8, max: u8| -> Result<u8, String> {
        match section.get(key) {
            Some(value) => {
                let integer = value
                    .as_integer()
                    .ok_or_else(|| format!("{key} in {} is not an integer", path.display()))?;
                let value = u8::try_from(integer).map_err(|_| {
                    format!(
                        "{key} in {} must be between {min} and {max}",
                        path.display()
                    )
                })?;
                if !(min..=max).contains(&value) {
                    return Err(format!(
                        "{key} in {} must be between {min} and {max}",
                        path.display()
                    ));
                }
                Ok(value)
            }
            None => Ok(default),
        }
    };
    let moqt_uri = section
        .get("moqt_uri")
        .ok_or_else(|| format!("moqt_uri in {} is required", path.display()))?
        .as_str()
        .ok_or_else(|| format!("moqt_uri in {} is not a string", path.display()))?
        .to_owned();
    // Track Namespace は `#msf:<namespace>--<track>` の fragment から解決する。
    // URL の解析は実行時に行うが、明らかな設定ミスはビルド時に止める。
    if !moqt_uri.contains("#msf:") {
        return Err(format!(
            "moqt_uri in {} must include an #msf: fragment with a Track Namespace",
            path.display()
        ));
    }
    Ok(AppConfig {
        wifi_ssid: string("wifi_ssid", "")?,
        wifi_pass: string("wifi_pass", "")?,
        moqt_uri,
        video_target_bitrate_bps: positive_u32(
            "video_target_bitrate_bps",
            DEFAULT_VIDEO_TARGET_BITRATE_BPS,
        )?,
        video_fps: bounded_u8("video_fps", DEFAULT_VIDEO_FPS, MIN_VIDEO_FPS, MAX_VIDEO_FPS)?,
    })
}

fn main() {
    embuild::espidf::sysenv::output();

    // BSP のバックライト用 LEDC 呼び出しを src/ui/linker_wrap.rs のラッパーへ差し替える。
    // 以前は C コンポーネントの CMakeLists.txt が INTERFACE のリンカーオプションで
    // 渡していた。C コンポーネントを無くしたので、ここから同じフラグを渡す。
    println!("cargo:rustc-link-arg=-Wl,--wrap=ledc_timer_config");
    println!("cargo:rustc-link-arg=-Wl,--wrap=ledc_channel_config");

    // アプリの設定 (Wi-Fi の認証情報、MOQT の URL と Track Namespace) は
    // cfg.toml から読む (esp-rs の慣習)。値はログへ出さず、コンパイル時にだけ
    // 埋め込む。cfg.toml はリポジトリに含めない。
    let manifest_dir =
        env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is not set by Cargo");
    let cfg_path = Path::new(&manifest_dir).join("cfg.toml");
    println!("cargo:rerun-if-changed={}", cfg_path.display());
    let config = match load_app_config(&cfg_path) {
        Ok(config) => config,
        Err(error) => panic!("{error}"),
    };
    // cfg.toml の値を Rust のソースとして OUT_DIR に生成する。独自の環境変数で
    // 受け渡さず、config.rs が Cargo の OUT_DIR から include する。
    let out_dir = env::var("OUT_DIR").expect("OUT_DIR is not set by Cargo");
    let generated_path = Path::new(&out_dir).join("config.rs");
    let generated = format!(
        "/// ビルド時に cfg.toml から読み込んだ設定\n\
         pub const CONFIG: Config = Config {{\n    \
         wifi_ssid: {:?},\n    \
         wifi_pass: {:?},\n    \
         moqt_uri: {:?},\n\
         video_target_bitrate_bps: {},\n\
         video_fps: {},\n\
         }};\n",
        config.wifi_ssid,
        config.wifi_pass,
        config.moqt_uri,
        config.video_target_bitrate_bps,
        config.video_fps
    );
    fs::write(&generated_path, generated).expect("failed to write the generated config");
}
