// 暗号バックエンド (esp32p4-crypto / esp32p4x-crypto feature) だけは PSA Crypto の
// C API を呼ぶため unsafe を使う。
// それ以外のモジュールでは unsafe を禁止する。
#![deny(unsafe_code)]

//! MoQ の QUIC トランスポート層を提供する crate (`shiguredo_esp_moq`)
//!
//! ネイティブ QUIC (tobi-quic、ALPN は `moqt-23`) だけを扱い、
//! WebTransport (HTTP/3 / HTTP/2) と QMux は持たない。
//!
//! [`connect_quic`] に接続先のアドレスと TLS 設定を渡すと、MOQT の SETUP を
//! 交換して [`moqt_client::MoqtClient`] と data stream を受信する
//! [`transport::StreamAcceptor`] を返す。
//! `--url` の `moqt://` URI は [`shiguredo_moqt::moqt_uri::parse_url`] でパースし、`--namespace` と `--url` の MSF fragment
//! からの Track Namespace の解決は [`resolve_namespace`] が担う。
//!
//! 1 本の MOQT セッションで publish と subscribe の両方を扱う。送信ストリームを
//! open する処理と受信ストリームを accept する処理は非対称なので、両方の API を
//! ここに置き、利用側は必要なメソッドだけを呼び出す。

use std::net::SocketAddr;

use shiguredo_moqt::message::common::TrackNamespace;
use shiguredo_moqt::moqt_uri::{ServerUrl, host_from_authority};

use crate::error::TransportError;

/// peer が内容を制御できる文字列をログ出力用にサニタイズする
///
/// draft-ietf-moq-transport-23 §15.9 (Logging of Untrusted String Fields): Reason Phrase や
/// MOQT_IMPLEMENTATION は sender 制御のテキストであり、ログや描画の前にサニタイズすることを
/// SHOULD とする ("an endpoint that logs or renders them SHOULD sanitize them first (for example,
/// by escaping bytes outside the printable ASCII range)")。ANSI エスケープシーケンスによる
/// 端末制御・ログ注入を防ぐため、printable ASCII (0x20-0x7E) 以外の文字を `\xNN` /
/// `\u{...}` へエスケープする。タブ (0x09) も printable ASCII ではないためエスケープする。
pub fn sanitize_for_log(value: &str) -> String {
    let mut sanitized = String::with_capacity(value.len());
    for c in value.chars() {
        if c.is_ascii() && (0x20..=0x7E).contains(&(c as u32)) {
            sanitized.push(c);
        } else if (c as u32) <= 0xFF {
            use core::fmt::Write;
            write!(sanitized, "\\x{:02X}", c as u32).expect("writing to String cannot fail");
        } else {
            use core::fmt::Write;
            write!(sanitized, "\\u{{{:X}}}", c as u32).expect("writing to String cannot fail");
        }
    }
    sanitized
}

/// MOQT のプロトコル識別子 (draft-ietf-moq-transport-23 §6.2 (Session establishment))
///
/// QUIC の ALPN に使う。draft の ALPN は `moqt-` に draft 番号を付けた値であり、
/// draft-23 では `moqt-23` である。識別子が一致しない
/// 相手とは交渉が成立しないため、draft-22 の識別子 (`moqt-22`) だけを提示する相手を
/// draft-23 として受け入れない。
pub const MOQT_PROTOCOL: &str = "moqt-23";
pub mod error;
pub mod moqt_client;
pub mod publish;
pub mod quic;
pub mod subscribe;
pub mod transport;
pub mod writer;

/// 暗号バックエンドの feature はデプロイ先のチップに合わせて、`esp32p4-crypto` と
/// `esp32p4x-crypto` のどちらか一方だけを有効にする。
#[cfg(all(feature = "esp32p4-crypto", feature = "esp32p4x-crypto"))]
compile_error!(
    "esp32p4-crypto と esp32p4x-crypto は同時に有効にできない。デプロイ先のチップに合わせてどちらか一方だけを有効にする"
);

/// ESP32-P4 / ESP32-P4X の暗号アクセラレータを使う `tobi_crypto::backend::CryptoBackend` と
/// rustls の `CryptoProvider`
///
/// ESP-IDF の PSA Crypto API を呼ぶため、`esp32p4-crypto` か `esp32p4x-crypto` の
/// どちらか一方の feature を有効にしたときだけビルドする。実装は feature で切り替わる。
#[cfg(any(feature = "esp32p4-crypto", feature = "esp32p4x-crypto"))]
#[expect(unsafe_code)]
pub mod crypto;

// 型はサブモジュールパス (`error::...` / `transport::...` / `quic::...`) 経由で
// 参照する。最上位再エクスポートは設けない。

/// `--namespace` の指定と `--url` の MSF fragment から Track Namespace を解決する
///
/// `explicit` が `Some` のときは draft-ietf-moq-transport-23 §8.8 (Representing Namespace and
/// Track Names) の表現としてパースする。`None` のときは `--url` の `msf` fragment
/// (draft-ietf-moq-msf-02 §11.1 (URL construction and interpretation)) の track-identifier が
/// 示す namespace を使う。
///
/// 解決した namespace は 1 つ以上のフィールドを持つ必要がある。このクレートの利用者が扱う catalog と
/// トラックは 1 つ以上のフィールドを持つ namespace に置くため、0 フィールドは
/// `--namespace` の空文字と同じくエラーにする。
///
/// # Errors
///
/// - `explicit` が空文字 / §8.8 として不正: namespace の解釈エラー
/// - `explicit` が無く、`--url` に `msf` fragment も無い: `--namespace` を要求するエラー
/// - 解決した namespace が 0 フィールド: 1 つ以上のフィールドを要求するエラー
pub fn resolve_namespace(
    explicit: Option<&str>,
    url: &ServerUrl,
) -> Result<TrackNamespace, String> {
    let namespace = match explicit {
        Some(value) => {
            // 空文字は §8.8 では 0 フィールドの namespace になるが、利用側は 1 つ以上の
            // フィールドを持つ namespace を扱うため、指定の欠如と同じくエラーにする
            if value.is_empty() {
                return Err("--namespace must not be empty".to_string());
            }
            // §8.8 の正規形として解釈する。`-` は namespace フィールドの区切りであり、
            // フィールド内のリテラルな `-` は `.2d` として書く
            shiguredo_moqt::name::parse_namespace(value).map_err(|e| {
                format!(
                    "{e} ('-' separates namespace fields; use the draft-ietf-moq-transport-23 §8.8 form)"
                )
            })?
        }
        None => url.msf_namespace().cloned().ok_or_else(|| {
            "--namespace is required when --url has no 'msf' fragment (e.g. --namespace moq-example, or --url 'moqt://host:4443#msf:moq-example--video')".to_string()
        })?,
    };
    if namespace.fields().is_empty() {
        return Err("the namespace must have at least one field (e.g. 'moq-example')".to_string());
    }
    Ok(namespace)
}

/// Track Namespace のテキストを [`TrackNamespace`] にする
///
/// `/` と `-` をフィールドの区切りとして受け付ける。フィールドは 1 から 32 個で、
/// 空のフィールドは含めない。
///
/// # Errors
///
/// フィールドの数が範囲外、空のフィールドがある、または [`TrackNamespace`] として
/// 不正な場合はエラーメッセージを返す。
pub fn parse_track_namespace(text: &str) -> Result<TrackNamespace, String> {
    let fields: Vec<Vec<u8>> = text
        .split(['/', '-'])
        .map(|field| field.as_bytes().to_vec())
        .collect();
    if fields.is_empty() || fields.len() > 32 || fields.iter().any(|field| field.is_empty()) {
        return Err("namespace must contain 1 to 32 non-empty `/`-separated fields".to_owned());
    }
    TrackNamespace::new(fields).map_err(|error| format!("invalid track namespace: {error}"))
}

/// `moqt://` URL へ TLS と MOQT で接続する
///
/// URL の authority を DNS で解決し (15 秒でタイムアウト)、IPv4 の候補へ順に
/// TLS + MOQT の SETUP を試す (1 候補あたり 5 秒でタイムアウト)。ALPN は
/// [`MOQT_PROTOCOL`] を使う。TLS のルート証明書は DER で渡す。
/// URL の `#msf:` fragment に `cat=<base64>` がある場合は、デコードした CAT を
/// AUTHORIZATION_TOKEN (Token Type CAT) として SETUP と各 request に付与する。
///
/// # Errors
///
/// URL の解釈、DNS 解決、すべての候補への接続のいずれかに失敗した場合は
/// エラーメッセージを返す。
#[cfg(any(feature = "esp32p4-crypto", feature = "esp32p4x-crypto"))]
pub async fn connect(
    url: &str,
    implementation_name: &str,
    root_certificates_der: &[&[u8]],
) -> Result<
    (
        crate::moqt_client::MoqtClient,
        crate::transport::StreamAcceptor,
    ),
    String,
> {
    use std::sync::Arc;
    use std::time::Duration;

    use shiguredo_moqt::moqt_uri::{authority_parts, parse_url};

    let url = parse_url(url).map_err(|error| format!("invalid MOQT URL: {error}"))?;
    let authority = authority_parts(&url.authority)
        .map_err(|error| format!("invalid MOQT URL authority: {error}"))?;
    let host = authority.host.to_owned();
    let port = authority.port;
    let addrs = tokio::time::timeout(
        Duration::from_secs(15),
        tokio::net::lookup_host((host.as_str(), port)),
    )
    .await
    .map_err(|_| "DNS lookup timed out".to_owned())?
    .map_err(|error| format!("DNS lookup failed: {error}"))?;
    let mut resolved = Vec::new();
    for addr in addrs {
        if addr.is_ipv4() && !resolved.contains(&addr) {
            resolved.push(addr);
        }
    }
    if resolved.is_empty() {
        return Err("DNS lookup returned no IPv4 address".to_owned());
    }
    tracing::info!("MOQT endpoints resolved: {host}:{port} -> {resolved:?}");

    let provider = crate::crypto::rustls_provider::crypto_provider()
        .map_err(|error| format!("failed to create the crypto provider: {error}"))?;
    let connect_start = std::time::Instant::now();
    let mut connected = None;
    let mut last_error = None;
    for remote_addr in &resolved {
        let tls_config = tls_client_config(Arc::clone(&provider), root_certificates_der)?;
        let attempt = tokio::time::timeout(
            Duration::from_secs(5),
            connect_quic(
                *remote_addr,
                &url,
                implementation_name,
                tls_config,
                |builder| builder,
            ),
        )
        .await;
        match attempt {
            Ok(Ok(connection)) => {
                tracing::info!("MOQT connected candidate: {remote_addr}");
                connected = Some(connection);
                break;
            }
            Ok(Err(error)) => {
                tracing::warn!(
                    "MOQT connect failed: {remote_addr}: {error}; trying next candidate"
                );
                last_error = Some(format!("{remote_addr}: {error}"));
            }
            Err(_) => {
                tracing::warn!("MOQT connect timed out: {remote_addr}; trying next candidate");
                last_error = Some(format!("{remote_addr}: handshake timed out after 5000 ms"));
            }
        }
    }
    let Some((client, acceptor)) = connected else {
        return Err(format!(
            "MOQT connection failed: {}",
            last_error.unwrap_or_else(|| "no candidate connected".to_owned())
        ));
    };
    tracing::info!(
        "MOQT session established: alpn={} handshake_ms={}",
        MOQT_PROTOCOL,
        connect_start.elapsed().as_millis()
    );
    Ok((client, acceptor))
}

/// ESP32-P4 / ESP32-P4X の暗号プロバイダで、DER のルート証明書と MOQT の ALPN から
/// TLS クライアント設定を作る
#[cfg(any(feature = "esp32p4-crypto", feature = "esp32p4x-crypto"))]
fn tls_client_config(
    provider: std::sync::Arc<tobi_quic::tobi_rustls::crypto::TobiCryptoProvider>,
    root_certificates_der: &[&[u8]],
) -> Result<std::sync::Arc<tobi_quic::tobi_rustls::crypto::TlsClientConfig>, String> {
    use std::sync::Arc;

    use tobi_quic::tobi_rustls::crypto::TlsClientConfig as TobiTlsClientConfig;
    use tobi_quic::tobi_rustls::rustls;

    let mut roots = rustls::RootCertStore::empty();
    for der in root_certificates_der {
        roots
            .add(rustls::pki_types::CertificateDer::from(der.to_vec()))
            .map_err(|error| format!("failed to add a root certificate: {error}"))?;
    }
    let mut tls_config = rustls::ClientConfig::builder_with_provider(provider.rustls_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|error| format!("failed to configure TLS 1.3: {error}"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    tls_config.alpn_protocols = vec![MOQT_PROTOCOL.as_bytes().to_vec()];
    let tls_config = TobiTlsClientConfig::new(provider, Arc::new(tls_config))
        .map_err(|error| format!("failed to configure tobi TLS client config: {error}"))?;
    Ok(Arc::new(tls_config))
}

/// 呼び出し側が構築した TLS 設定でネイティブ QUIC の MOQT セッションを確立する
///
/// ESP-IDF では OS の信頼ストアと rustls の既定暗号プロバイダを使えないため、
/// `tls_config` に暗号プロバイダと rustls の設定を束ねた
/// [`tobi_quic::tobi_rustls::crypto::TlsClientConfig`] を渡す。ALPN は呼び出し側が
/// `moqt-23` に設定しておくこと。`configure_builder` は tobi-quic の
/// クライアント設定を追加するために使う。
/// `url.cat_tokens` は AUTHORIZATION_TOKEN (Token Type CAT) として SETUP と
/// 各 request に付与する。
///
/// 名前解決と複数候補の競争は行わず、`socket_addr` への接続だけを試す。
///
/// # Errors
///
/// QUIC 接続、ALPN の確認、MOQT の SETUP のいずれかに失敗した場合は
/// [`TransportError`] を返す。
pub async fn connect_quic<F>(
    socket_addr: SocketAddr,
    url: &ServerUrl,
    impl_name: &str,
    tls_config: std::sync::Arc<tobi_quic::tobi_rustls::crypto::TlsClientConfig>,
    configure_builder: F,
) -> Result<
    (
        crate::moqt_client::MoqtClient,
        crate::transport::StreamAcceptor,
    ),
    TransportError,
>
where
    F: FnOnce(tobi_quic::ClientBuilder) -> tobi_quic::ClientBuilder,
{
    let server_name = host_from_authority(&url.authority);
    let (connection, stop_sending_rx) =
        crate::quic::connect_with_tls(socket_addr, server_name, tls_config, configure_builder)
            .await?;
    crate::moqt_client::MoqtClient::establish_quic(
        connection,
        stop_sending_rx,
        &url.path,
        &url.authority,
        impl_name,
        &url.cat_tokens,
    )
    .await
}

/// 接続先のアドレスファミリに合わせた、OS に任せるローカルバインドアドレスを返す
pub(crate) fn local_bind_addr(remote: SocketAddr) -> SocketAddr {
    let wildcard = if remote.is_ipv6() {
        "[::]:0"
    } else {
        "0.0.0.0:0"
    };
    wildcard
        .parse()
        .expect("ワイルドカードアドレスのリテラルを解析できること")
}

#[cfg(test)]
mod tests {
    use super::*;

    use shiguredo_moqt::moqt_uri::parse_url;
    use shiguredo_moqt::name::serialize_namespace;

    /// IPv4 の接続先には IPv4 のローカルソケットを使う
    #[test]
    fn local_bind_addr_uses_ipv4_for_ipv4_remote() {
        let remote: std::net::SocketAddr = "127.0.0.1:4443"
            .parse()
            .expect("アドレスの解釈に成功すること");
        assert_eq!(
            local_bind_addr(remote),
            "0.0.0.0:0"
                .parse::<std::net::SocketAddr>()
                .expect("アドレスの解釈に成功すること")
        );
    }

    /// IPv6 の接続先には IPv6 のローカルソケットを使う
    #[test]
    fn local_bind_addr_uses_ipv6_for_ipv6_remote() {
        let remote: std::net::SocketAddr =
            "[::1]:4443".parse().expect("アドレスの解釈に成功すること");
        assert_eq!(
            local_bind_addr(remote),
            "[::]:0"
                .parse::<std::net::SocketAddr>()
                .expect("アドレスの解釈に成功すること")
        );
    }

    /// SETUP の PATH option に fragment を含めない (draft-ietf-moq-transport-23 §9.1.2)
    #[test]
    fn setup_options_path_excludes_fragment() {
        let url =
            parse_url("moqt://example.com/app#type:value").expect("URL のパースに成功すること");
        let options = shiguredo_moqt::parameter::build_client_setup_options(
            Some(&url.path),
            Some(&url.authority),
            "impl",
            &[],
            None,
        );
        // PATH option の値そのものを確認する
        assert_eq!(options.path(), Some(b"/app".as_slice()));
        // エンコード全体にも `#` が現れないことを確認する
        let mut encoded = Vec::new();
        options
            .encode(&mut encoded)
            .expect("SETUP option のエンコードに成功すること");
        assert!(
            !encoded.contains(&b'#'),
            "SETUP のどこにも fragment を含めないこと: {encoded:?}"
        );
    }

    /// `--namespace` を指定した場合は §8.8 表現として解釈する
    #[test]
    fn resolve_namespace_uses_explicit_option() {
        let url = parse_url("moqt://example.com/app#msf:spam-egg--video")
            .expect("URL のパースに成功すること");
        let namespace = resolve_namespace(Some("moq-example"), &url).expect("解決に成功すること");
        assert_eq!(
            serialize_namespace(&namespace),
            "moq-example",
            "指定した namespace が msf fragment より優先されること"
        );
    }

    /// `--namespace` が無い場合は `--url` の msf fragment の namespace を使う
    #[test]
    fn resolve_namespace_falls_back_to_msf_fragment() {
        let url = parse_url("moqt://example.com/app#msf:spam-egg--video&cat=AQID")
            .expect("URL のパースに成功すること");
        let namespace = resolve_namespace(None, &url).expect("解決に成功すること");
        assert_eq!(serialize_namespace(&namespace), "spam-egg");
        assert_eq!(namespace.fields().len(), 2);
    }

    /// `--namespace` も msf fragment も無い場合はエラーになる
    #[test]
    fn resolve_namespace_requires_namespace_or_msf_fragment() {
        for text in [
            // fragment が無い
            "moqt://example.com/app",
            // msf 以外の fragment type
            "moqt://example.com/app#type:moq-example--video",
        ] {
            let url = parse_url(text).expect("URL のパースに成功すること");
            let err = resolve_namespace(None, &url).expect_err("エラーになること");
            assert!(
                err.contains("--namespace is required"),
                "ケース {text}: {err}"
            );
        }
    }

    /// 0 フィールドの namespace は `--namespace` の空文字と同じくこのクレートでは扱わない。
    #[test]
    fn resolve_namespace_rejects_msf_fragment_without_namespace_fields() {
        let url =
            parse_url("moqt://example.com/app#msf:--video").expect("URL のパースに成功すること");
        let err = resolve_namespace(None, &url).expect_err("エラーになること");
        assert!(err.contains("at least one field"), "エラー: {err}");
    }

    /// `--namespace` の空文字と §8.8 として不正な値はエラーになる
    #[test]
    fn resolve_namespace_rejects_invalid_explicit_option() {
        let url = parse_url("moqt://example.com/app").expect("URL のパースに成功すること");
        let err = resolve_namespace(Some(""), &url).expect_err("空文字はエラーになること");
        assert!(err.contains("must not be empty"), "エラー: {err}");
        let err = resolve_namespace(Some("moq/example"), &url)
            .expect_err("§8.8 として不正な値はエラーになること");
        assert!(err.contains("§8.8"), "エラー: {err}");
    }

    /// ログ用サニタイズが printable ASCII 以外をエスケープし、通常の ASCII を残すこと
    #[test]
    fn sanitize_for_log_escapes_untrusted_characters() {
        assert_eq!(super::sanitize_for_log("hello world"), "hello world");
        // ESC (0x1B) / タブ (0x09) / DEL (0x7F)
        assert_eq!(
            super::sanitize_for_log("\u{1b}[31m\t\u{7f}"),
            "\\x1B[31m\\x09\\x7F"
        );
        // Latin-1 は \xNN、それ以外の Unicode は \u{...}
        assert_eq!(super::sanitize_for_log("é"), "\\xE9");
        assert_eq!(super::sanitize_for_log("あ"), "\\u{3042}");
    }
}
