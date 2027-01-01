# shiguredo_esp_moq

> [!WARNING]
> このリポジトリは開発中であり、仕様が積極的に変更される場合があります。

利用前に [時雨堂のオープンソースソフトウェアについて](https://github.com/shiguredo/oss) をお読みください。

ESP-IDF 向けの MoQ トランスポート層ライブラリです。[tobi-quic](https://github.com/shiguredo/tobi-quic) と [moqt-rs](https://github.com/shiguredo/moqt-rs) を利用し、Media over QUIC Transport (MOQT) のクライアント機能を提供します。

対応する draft は次のとおりです。

- [MOQT draft-23](https://datatracker.ietf.org/doc/html/draft-ietf-moq-transport-23)
- [LOC draft-05](https://datatracker.ietf.org/doc/html/draft-ietf-moq-loc-05)
- [MSF draft-02](https://datatracker.ietf.org/doc/html/draft-ietf-moq-msf-02)
- [C4M draft-02](https://datatracker.ietf.org/doc/html/draft-ietf-moq-c4m-02)

## 特徴

- QUIC 接続の確立と MOQT セッションの駆動
- publish / subscribe 向けの API
- MSF カタログ、映像、音声の送信
- subgroup stream と datagram の送受信
- C4M の CAT 認可トークン
- ESP32-P4 の暗号アクセラレータによる QUIC と COSE の処理
- Linux / macOS / Windows のホスト環境でのビルドとテスト

### 注意

次のプロトコルには対応していません。

- HTTP/3 over WebTransport
- HTTP/2 over WebTransport
- QMux over TLS

## 動作環境

- Rust 1.95 以降
- [ESP-IDF 6.1.1](https://docs.espressif.com/projects/esp-idf/en/v6.1.1/esp32p4/index.html)
- ESP-IDF 向けビルド: Rust nightly-2026-10-19
- ホスト: Linux / macOS / Windows

## Cargo feature

- `esp32p4-crypto`: ESP32-P4 (revision v1.x) の暗号アクセラレータを利用する場合に有効にします。ESP32-P4 向けの ESP-IDF ビルドで使用します。`connect` を利用する場合は必要です
- `esp32p4x-crypto`: ESP32-P4X (ESP32-P4 revision v3.x 以降) の暗号アクセラレータを利用する場合に有効にします。P4X の ECDSA ペリフェラルと P-384 ECC を PSA Crypto 経由で使います。`esp32p4-crypto` とは同時に有効にできません
- ホストでのテストでは feature を有効にする必要はありません

## 使い方

### 依存に追加

```toml
shiguredo_esp_moq = { path = "../esp-moq", default-features = false, features = ["esp32p4-crypto"] }
```

### 接続する

`connect` は `moqt://` URL の名前解決、IPv4 候補への接続、暗号プロバイダと TLS 設定の組み立て、MOQT の SETUP 交換までをまとめて行います。名前解決は 15 秒、1 候補への接続は 5 秒でタイムアウトします。

```rust
let (client, acceptor) = shiguredo_esp_moq::connect(
    "moqt://example.com/#msf:example--catalog",
    "my-impl",
    &[root_certificate_der],
)
.await?;
```

名前解決と TLS 設定を呼び出し側で行う場合は、`connect_quic` を利用します。`connect_quic` は指定した `SocketAddr` への接続だけを試し、複数アドレスの試行やタイムアウトは呼び出し側で行います。

```rust
let url = shiguredo_moqt::moqt_uri::parse_url("moqt://example.com/#msf:example--catalog")
    .expect("valid MOQT URL");
let (client, acceptor) = shiguredo_esp_moq::connect_quic(
    remote_addr,
    &url,
    "my-impl",
    tls_config,
    |builder| builder,
)
.await?;
```

`tls_config` には `tobi_rustls::crypto::TlsClientConfig` を渡します。`configure_builder` は tobi-quic のクライアント設定を追加するために使います。

### URL と Track Namespace を扱う

`shiguredo_moqt::moqt_uri::parse_url` は `moqt://host[:port]/path` を解釈します。`port` を省略すると 443 を使います。`host` は IP リテラルと DNS 名の両方を受け付けます。

```rust
use shiguredo_moqt::moqt_uri::parse_url;

let url = parse_url("moqt://example.com/#msf:esp-moq--catalog")
    .expect("valid MOQT URL");
let namespace = shiguredo_esp_moq::resolve_namespace(None, &url)
    .expect("namespace in the MSF fragment");
```

`resolve_namespace` に明示的な namespace を渡すこともできます。

```rust
let namespace = shiguredo_esp_moq::resolve_namespace(Some("esp-moq"), &url)
    .expect("valid Track Namespace");
```

`/` と `-` 区切りのテキストから Track Namespace を作る場合は、`parse_track_namespace` を使います。

```rust
let namespace = shiguredo_esp_moq::parse_track_namespace("esp-moq")
    .expect("valid Track Namespace");
```

`#msf:<namespace>--<track>` の fragment では、`--` より前が Track Namespace になります。`ServerUrl::msf_namespace()` でこの namespace を取得できます。

### C4M の CAT 認可トークン

`#msf:...&cat=<base64>` の `cat` に Base64 でエンコードした C4M の CAT トークンを指定できます。指定したトークンは SETUP と各 request の `AUTHORIZATION_TOKEN` (Token Type CAT) として自動的に付与されます。

```rust
let url = shiguredo_moqt::moqt_uri::parse_url(
    "moqt://example.com/#msf:esp-moq--catalog&cat=AQID",
)
.expect("valid MOQT URL");
let (client, acceptor) = shiguredo_esp_moq::connect_quic(
    remote_addr,
    &url,
    "my-impl",
    tls_config,
    |builder| builder,
)
.await?;
```

対象となる request は `PUBLISH`、`PUBLISH_NAMESPACE`、`SUBSCRIBE`、`SUBSCRIBE_NAMESPACE`、`SUBSCRIBE_TRACKS`、`FETCH`、`REQUEST_UPDATE` です。

### セッションを駆動する

アプリケーションは `MoqtClient::next_event` を繰り返し呼び出し、`tick` または `tick_now` でプロトコルの期限を進めます。`DataPlaneHandle` が制御メッセージの送信やセッションの終了を必要とするイベントを作ると、待機中の `next_event` が処理を再開します。

```rust
use shiguredo_esp_moq::moqt_client::ClientEvent;

loop {
    tokio::select! {
        event = client.next_event() => {
            let Some(event) = event? else {
                break;
            };
            match event {
                ClientEvent::Session(event) => {
                    // セッションイベントを処理する
                }
                ClientEvent::Request(request) => {
                    // peer からの要求へ応答する
                }
                ClientEvent::RequestUpdate(update) => {
                    // REQUEST_UPDATE へ応答する
                }
            }
        }
        _ = tokio::time::sleep(std::time::Duration::from_millis(10)) => {
            client.tick_now();
        }
    }
}
```

### カタログを構築する

`build_catalog` と `CatalogConfig` で MSF カタログの JSON を構築します。`namespace` は `/` 区切りの文字列です。`cat_tokens` に URL の `cat` パラメータから取り出したトークンを渡すと、各トラックの `authInfo` に `{"cat":"%cat%"}` が入ります。空の場合は `authInfo` を入れません。

```rust
use shiguredo_esp_moq::publish::{CatalogConfig, build_catalog};

let catalog_json = build_catalog(
    &CatalogConfig {
        namespace: "tab5/moq/office",
        codec: "avc1.42C016",
        video_width: 1280,
        video_height: 720,
        video_fps: 30,
        video_bitrate: 2_000_000,
        video_gop: 30,
        audio_sample_rate: 48_000,
        audio_channels: 2,
        audio_bitrate: 128_000,
        target_latency_ms: 500,
        // URL の cat パラメータから取り出したトークン
        cat_tokens: &cat_tokens,
    },
    &avc_config,
)?;
```

### トラックを PUBLISH する

`publish_track` で映像、音声、カタログのトラックを PUBLISH します。

```rust
use shiguredo_esp_moq::publish::{TrackKind, publish_namespace, publish_track};

let video_request_id = publish_track(&mut client, &namespace, TrackKind::Video).await?;
let audio_request_id = publish_track(&mut client, &namespace, TrackKind::Audio).await?;
let catalog_request_id = publish_track(&mut client, &namespace, TrackKind::Catalog).await?;
let namespace_request_id = publish_namespace(&mut client, &namespace).await?;
```

`publish_namespace` は `PUBLISH_NAMESPACE` を送り、relay に Track Namespace を告知します。draft-ietf-moq-transport-23 §7.7 (Publisher Interactions) は、namespace への購読を自分へルーティングさせたい publisher に `PUBLISH_NAMESPACE` を MUST としています。セッションを張り直すときは `publish_track` と `publish_namespace` を呼び直してください。

`PublishState` は PUBLISH 済みのトラックへ Object を送り、peer からの SUBSCRIBE に応答します。relay から転送された SUBSCRIBE_TRACKS も受理し、Track Namespace Prefix に一致する video / audio / catalog の Track へ `SUBSCRIBE_TRACKS_ID` (0x36) 付きの PUBLISH を返します。そのため、SUBSCRIBE_TRACKS の購読者は publisher の再接続後に relay から届く新しい PUBLISH へ引き継げます。`PublishState::new` に `PublishConfig` を渡して作成します。

```rust
use shiguredo_esp_moq::publish::{
    CATALOG_TRACK_ALIAS, PublishState, PublishConfig, opus_head,
};

let mut publish_state = PublishState::new(
    client,
    namespace,
    PublishConfig {
        catalog_json,
        video_config: avc_config.clone(),
        video_request_id,
        audio_request_id,
        audio_opus_head: opus_head(48_000, 2),
        video_bitrate: 2_000_000,
        observer: None,
    },
);
publish_state
    .send_catalog_to(catalog_request_id, CATALOG_TRACK_ALIAS)
    .await?;
```

### 映像と音声を送る

映像フレームは `VideoFrame` として `send_video_frame` へ渡します。`payload` は H.264 の AVCC 形式のアクセスユニットです。

```rust
use shiguredo_esp_moq::publish::VideoFrame;

let frame = VideoFrame {
    payload: encoded_video,
    is_keyframe: true,
};
publish_state.send_video_frame(frame, timestamp_us).await?;
```

音声フレームは `AudioFrame` として `send_audio_frame` へ渡します。音声 Object の送信は専用タスクへ分離できます。

```rust
use shiguredo_esp_moq::publish::{
    AUDIO_SEND_QUEUE_FRAMES, AudioFrame, AudioSendJob, AudioSendResult, run_audio_sender,
};

let (audio_job_tx, audio_job_rx) =
    tokio::sync::mpsc::channel::<AudioSendJob>(AUDIO_SEND_QUEUE_FRAMES);
let (audio_result_tx, mut audio_result_rx) =
    tokio::sync::mpsc::unbounded_channel::<Result<AudioSendResult, String>>();
let _audio_sender = tokio::spawn(run_audio_sender(
    publish_state.client.handle(),
    publish_state.client.data_plane(),
    publish_state.audio_opus_head.clone(),
    publish_state.audio_request_id,
    audio_job_rx,
    audio_result_tx,
));

let frame = AudioFrame {
    payload: opus_packet,
    timestamp_us,
    encode_us,
    completed_at: std::time::Instant::now(),
};
publish_state.send_audio_frame(frame, &audio_job_tx).await?;
```

`run_audio_sender` が返した結果は `audio_result_rx` から受け取り、`handle_audio_send_result` へ渡します。

```rust
if let Some(result) = audio_result_rx.recv().await {
    match result {
        Ok(result) => publish_state.handle_audio_send_result(result),
        Err(error) => return Err(error),
    }
}
```

### events トラックを購読する

`subscribe` モジュールの `subscribe_events` で events トラックを購読し、`receive_event_messages` で受信したイベントメッセージを受け取ります。`events` トラック名は `EVENTS_TRACK_NAME` (`b"events"`) に固定です。

```rust
use shiguredo_esp_moq::subscribe::{receive_event_messages, subscribe_events};

subscribe_events(&mut client, &namespace).await?;
let data_plane = client.data_plane();
tokio::spawn(async move {
    if let Err(error) = receive_event_messages(acceptor, data_plane, |message| {
        println!("{message}");
    })
    .await
    {
        eprintln!("events subscription stopped: {error}");
    }
});
```

## ライセンス

Apache License 2.0 です。詳細は [LICENSE](LICENSE) を参照してください。
