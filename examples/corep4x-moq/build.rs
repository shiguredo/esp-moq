//! corep4x-moq のビルド設定。
//!
//! `esp-idf-sys` に ESP-IDF のビルド設定を出力させる。
//!
//! `bindings/` の bindgen 用ヘッダーの変更は `esp-idf-sys` のネイティブビルドを
//! 自動では再実行させない。`scripts/build-corep4x-moq.sh` が更新時刻を見て
//! `cargo clean -p esp-idf-sys` を実行する。

use std::env;
use std::fs;
use std::path::Path;

/// `cfg.toml` の `[corep4x-moq]` セクションから読んだアプリの設定
struct AppConfig {
    moqt_uri: String,
    display_enabled: bool,
}

/// `cfg.toml` の `[corep4x-moq]` セクションからアプリの設定を読む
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
        .get("corep4x-moq")
        .and_then(shiguredo_toml::Value::as_table)
        .ok_or_else(|| format!("{} has no [corep4x-moq] section", path.display()))?;

    let boolean = |key: &str, default: bool| -> Result<bool, String> {
        match section.get(key) {
            Some(value) => value
                .as_bool()
                .ok_or_else(|| format!("{key} in {} is not a boolean", path.display())),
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
        moqt_uri,
        display_enabled: boolean("display_enabled", true)?,
    })
}

fn main() {
    embuild::espidf::sysenv::output();

    // アプリの設定 (MOQT の URL と Track Namespace、液晶の有無) は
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
         moqt_uri: {:?},\n\
         display_enabled: {:?},\n\
         }};\n",
        config.moqt_uri, config.display_enabled
    );
    fs::write(&generated_path, generated).expect("failed to write the generated config");
}
