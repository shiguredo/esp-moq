# esp-moq

[![GitHub](https://img.shields.io/badge/GitHub-shiguredo%2Fesp--moq-181717?logo=github)](https://github.com/shiguredo/esp-moq)
[![License](https://img.shields.io/badge/License-Apache%202.0-blue.svg)](https://opensource.org/licenses/Apache-2.0)
[![Discord](https://img.shields.io/badge/Discord-%235865F2.svg?logo=discord&logoColor=white)](https://discord.gg/shiguredo)

> [!WARNING]
> このリポジトリは開発中であり、
> 仕様が積極的に変更される場合があります。

## 時雨堂のオープンソースソフトウェアについて

利用前に <https://github.com/shiguredo/oss> をお読みください。

## esp-moq について

esp-moq は、[時雨堂](https://shiguredo.jp/) の
[QUIC](https://www.rfc-editor.org/rfc/rfc9000) 実装
[tobi-quic](https://github.com/shiguredo/tobi-quic) と
[MOQT](https://datatracker.ietf.org/doc/html/draft-ietf-moq-transport-23) 実装
[moqt-rs](https://github.com/shiguredo/moqt-rs) を組み合わせて、
[ESP-IDF](https://docs.espressif.com/projects/esp-idf/en/stable/esp32p4/index.html) で
MoQ を利用するためのライブラリです。MoQ は Media over
[QUIC](https://www.rfc-editor.org/rfc/rfc9000) の略称で、
QUIC を利用して任意のデータをやり取りするためのプロトコルです。

## 特徴

- Media over QUIC クライアント
  - [MOQT の draft-23](https://datatracker.ietf.org/doc/html/draft-ietf-moq-transport-23) に対応する
  - [LOC の draft-05](https://datatracker.ietf.org/doc/html/draft-ietf-moq-loc-05) に対応し、音声や映像の Object にタイムスタンプやコーデック設定を付けられる
  - [MSF の draft-02](https://datatracker.ietf.org/doc/html/draft-ietf-moq-msf-02) に対応し、音声、映像、カタログの Object を送信できる
  - [C4M の draft-02](https://datatracker.ietf.org/doc/html/draft-ietf-moq-c4m-02) に対応し、認可トークンを発行・検証できる
- 暗号処理
  - QUIC の TLS 1.3 ハンドシェイクとパケット保護に PSA Crypto を使う
  - TLS 1.3 の鍵交換、署名検証、暗号化、メッセージ認証を PSA Crypto で処理する
  - C4M の CAT / COSE の署名、検証、ハッシュ計算も PSA Crypto で処理する
  - AES-GCM、AES-ECB、SHA、HMAC、HKDF、乱数を提供する
  - HMAC-SHA256 / HMAC-SHA384 / HMAC-SHA512
  - SHA-256 / SHA-384 / SHA-512
  - ECDSA の ES256 / ES384 / ES512
- ESP-IDF ラッパー
  - `esp-opus`: Opus エンコーダーとデコーダー
  - `esp-codec-dev`: ES7210 の TDM 入力
  - `esp-h264`: H.264 ハードウェアエンコーダー
  - `esp-video`: カメラの Camera Serial Interface 初期化と
    Video for Linux 2 キャプチャ
  - `esp-usb-cam`: USB UVC カメラの MJPEG をハードウェア JPEG デコーダーで
    YUV420 に変換し、最新フレームを保持する
  - `esp-driver-ppa`: Pixel Processing Accelerator (PPA) の YUV420 スケーリング
  - `esp-cache`: ESP-IDF のキャッシュ機能

## 動作環境

- Rust nightly-2026-10-19
- [ESP-IDF 6.1.1](https://docs.espressif.com/projects/esp-idf/en/v6.1.1/esp32p4/index.html)
- Python 3.10 以降
- cmake、ninja、git
- 時雨堂の [tobi-quic](https://github.com/shiguredo/tobi-quic) と
  [moqt-rs](https://github.com/shiguredo/moqt-rs)

ESP-IDF の C ライブラリを使うラッパークレートは
ESP-IDF ターゲットでビルドします。

## 使い方

### ライブラリとして使う

Cargo の依存にこのライブラリを追加します。

```toml
shiguredo_esp_moq = { path = "../esp-moq", default-features = false, features = ["esp32p4-crypto"] }
```

ESP32-P4 で `moqt://` URL へ接続する場合は、
ルート証明書の DER を渡して接続処理を呼び出します。

```rust
let (client, acceptor) = shiguredo_esp_moq::connect(
    "moqt://example.com/",
    "my-impl",
    &[root_certificate_der],
).await?;
```

- 接続処理は DNS 解決から QUIC 接続、MOQT の SETUP 交換までを
  まとめる
- 名前解決を自分で行う場合は、接続先のアドレスを直接渡す
  接続処理を使う
- 詳しい使い方は
  [esp-moq/README.md](./esp-moq/README.md) を参照する

## サンプル

### tab5-moq

[M5Stack Tab5](https://docs.m5stack.com/en/core/Tab5) 向けのサンプルアプリです。ES7210 マイクと SC202CS カメラから
音声 / 映像を取得し、Opus / H.264 にエンコードして MOQT で配信します。

- ES7210 マイクの音声を Opus にエンコードする
- SC202CS カメラの映像を Pixel Processing Accelerator (PPA) で
  640x360 に縮小し、H.264 でエンコードする
- audio、video、catalog の 3 トラックを PUBLISH する
- LVGL の UI でプレビュー、映像ソースの切り替え、ミュート、統計表示を
  行い、切断時は指数バックオフで再接続する

tab5-moq サンプルアプリでは、デフォルトで Let's Encrypt のルート CA 証明書である
ISRG Root X2 を組み込んでいます。利用する接続先に合わせて、証明書は自前で
用意してください。

セットアップと使い方は
[examples/tab5-moq/README.md](./examples/tab5-moq/README.md) を参照してください。

#### デモ

[![Image from Gyazo](https://i.gyazo.com/thumb/600/3ccd4de13a17d1e76e8e7ac2363fb143.jpg)](https://gyazo.com/3ccd4de13a17d1e76e8e7ac2363fb143)

*[Sora Labo](https://sora-labo.shiguredo.app/) の MoQ Relay Moegi へ配信している様子*

### p4x-moq

[ESP32-P4X-Function-EV-Board](https://docs.espressif.com/projects/esp-dev-kits/en/latest/esp32p4/esp32-p4x-function-ev-board/user_guide.html)
向けのサンプルアプリです。ES8311 マイクと SC2336 カメラから音声 / 映像を取得し、
Opus / H.264 にエンコードして MOQT で配信します。

- ES8311 マイクの音声を Opus にエンコードする
- SC2336 カメラの映像を H.264 でエンコードする (必要に応じて PPA で 640x360 に縮小する)
- audio、video、catalog の 3 トラックを PUBLISH する
- 有線 Ethernet (IP101GR) で DHCP 接続する
- 液晶を接続した場合は LVGL の UI でプレビュー、映像ソースの切り替え、
  ミュート、統計表示を行う。液晶なしでも起動でき、起動直後から配信を開始する

セットアップと使い方は
[examples/p4x-moq/README.md](./examples/p4x-moq/README.md) を参照してください。

### corep4x-moq

[M5Stack CoreP4X](https://docs.m5stack.com/en/core/CoreP4X) 向けのサンプルアプリです。
USB Host に接続した UVC カメラから MJPEG を取得し、ESP32-P4 のハードウェア
JPEG デコーダーで YUV420 に変換して H.264 で配信します。音声は ES7210 マイクから
取得して Opus にエンコードします。

- USB UVC カメラの MJPEG (640x480) を H.264 に変換する
- ES7210 マイクの音声を Opus にエンコードする
- audio、video、catalog の 3 トラックを PUBLISH する
- 有線 Ethernet (IP101GRI) で DHCP 接続する
- ST7102 の 480x480 液晶と CST3530 タッチでプレビュー、ミュート、統計表示を行う

セットアップと使い方は
[examples/corep4x-moq/README.md](./examples/corep4x-moq/README.md) を参照してください。

## 対応予定

- Tab5X
  - 未発売
- [ESP32-P4X-EYE](https://docs.espressif.com/projects/esp-dev-kits/en/latest/esp32p4/esp32-p4x-eye/index.html)
- [ESP32-P4-Function-EV-Board](https://docs.espressif.com/projects/esp-dev-kits/en/latest/esp32p4/esp32-p4-function-ev-board/index.html)

## ライセンス

Apache License 2.0

```text
Copyright 2026 Shiguredo Inc.

Licensed under the Apache License, Version 2.0 (the "License");
you may not use this file except in compliance with the License.
You may obtain a copy of the License at

    http://www.apache.org/licenses/LICENSE-2.0

Unless required by applicable law or agreed to in writing, software
distributed under the License is distributed on an "AS IS" BASIS,
WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
See the License for the specific language governing permissions and
limitations under the License.
```
