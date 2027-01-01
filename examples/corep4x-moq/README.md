# corep4x-moq サンプルアプリについて

## 概要

[M5Stack CoreP4X](https://docs.m5stack.com/en/core/CoreP4X)
向けの esp-moq サンプルアプリです。USB Host に接続した UVC カメラの MJPEG を
ESP32-P4 のハードウェア JPEG デコーダーで YUV420 に変換し、H.264 にエンコードして
MOQT で配信します。音声は ES7210 マイクから取得して Opus にエンコードします。

有線 Ethernet (IP101GRI) でネットワークに接続し、DHCP で IP アドレスを取得します。
CoreP4X の 480x480 MIPI-DSI 液晶 (ST7102) とタッチ (CST3530) でプレビューや
配信状態、統計情報を表示します。

映像の目標ビットレートは 4 Mbps です。送信キューが詰まったときは 2 Mbps に
フォールバックし、安定すると 4 Mbps に戻します。

## 動作環境

- M5Stack CoreP4X (ESP32-P4NRW32X)
- ESP32-P4 revision v3.0 以降 (確認済みは v3.2)
- 16 MB flash、32 MB PSRAM
- USB Host に接続した UVC カメラ
  - MJPEG の 640x480 を出力できるもの
  - USB-A Host ポートに接続する
- IP101GRI Ethernet PHY (有線 LAN、DHCP)
- ST7102 の 480x480 MIPI-DSI 液晶
- CST3530 タッチコントローラー
- ES7210 マイク
- macOS または Linux
- Rust nightly-2026-10-19
- ESP-IDF 6.1.1
- Python 3.10 以降
- cmake、ninja、git

CoreP4X の USB Type-C ポートは書き込みとデバッグに使います。USB カメラは
USB-A Host ポートに接続します。CoreP4X の BSP は M5IOE1 の G2 で USB-A Host の
5V を供給し、M5PM1 の 5V レールを有効にします。

## 使い方

### セットアップ

esp-moq リポジトリを取得します。

```bash
git clone https://github.com/shiguredo/esp-moq.git
cd esp-moq
examples/corep4x-moq/scripts/setup-corep4x-moq.sh
```

### 設定

`examples/corep4x-moq/cfg.toml.example` を `examples/corep4x-moq/cfg.toml` に
コピーし、配信先と液晶の有無を設定します。

```bash
cp examples/corep4x-moq/cfg.toml.example examples/corep4x-moq/cfg.toml
```

```toml
[corep4x-moq]
moqt_uri = "moqt://example.com/#msf:esp-moq--catalog"
display_enabled = true
```

`moqt_uri` は必須で、`#msf:<namespace>--<track>` の `--` より前が
Track Namespace です。Track Namespace も必須で、既定値はありません。
`--` の後ろは URL が指す track 名で、例では `catalog` です。

`display_enabled` は液晶を初期化して LVGL の画面を表示するかどうかです。
`false` の場合は画面なしで起動し、起動直後から自動で配信を開始します。

C4M の CAT を使う場合は、`moqt_uri` の末尾に `&cat=<base64>` を付けます。
`cat` は画面の URI 表示では常に伏せ字になります。

`cfg.toml` は `.gitignore` の対象です。認証情報をコミットしないでください。

デフォルトでは Let's Encrypt のルート CA 証明書である ISRG Root X2 を
組み込んでいます。利用する接続先に合わせて、証明書は自前で用意してください。

### ビルドと書き込み

```bash
examples/corep4x-moq/scripts/build-corep4x-moq.sh
examples/corep4x-moq/scripts/build-corep4x-moq.sh --flash
```

`--flash` を指定すると、書き込み後にシリアルモニターを開きます。
アプリのイメージは 4 MB を超えるため、書き込みでは 16 MB フラッシュ向けの
`partitions.csv` とプロジェクトの bootloader を espflash に渡します。
シリアルポートを自動検出できない場合は、環境変数 `ESPFLASH_PORT` で明示します。

```bash
ESPFLASH_PORT=/dev/cu.usbmodem1101 examples/corep4x-moq/scripts/build-corep4x-moq.sh --flash
```

起動すると、M5IOE1 と M5PM1 の初期化、ST7102 液晶と CST3XX タッチの初期化、
USB UVC カメラのフォーマット一覧と MJPEG のデコード、ES7210 の初期化、
Ethernet の DHCP、SNTP、H.264 / Opus の初期化がシリアルログに出力されます。
配信が始まると `PUBLISH accepted` と `namespace announced` が出ます。

USB カメラのフォーマット一覧に `UVC format=MJPEG 640x480` が含まれていることを
確認してください。起動時にカメラが接続されていない場合は、20 秒待って起動を
エラーにします。

### カメラの抜き差し

配信中に USB カメラを抜くと、配信を止めて画面の状態を `NO CAMERA` にします。
カメラを挿し直すと、カメラを開き直して配信を自動で再開します。
停止中にカメラを抜いた場合は、`PUBLISH` を押したときに `NO CAMERA` で
カメラの復帰を待ちます。`STOP` を押すと復帰待ちをやめて停止します。

### 既知の問題

長時間の UVC 配信で、USB カメラからフレームが届かなくなることがあります
([espressif/esp-usb #681](https://github.com/espressif/esp-usb/issues/681))。
5 秒以上フレームが届かない場合は USB ルートポートと USB Host の 5V を入れ直して
自動復旧します。復旧中は一瞬 `NO CAMERA` になり、配信の再開まで数十秒かかる
ことがあります。

### 操作

CoreP4X の 480x480 液晶と CST3530 タッチで操作します。

- PUBLISH / STOP: 配信を開始 / 停止する
- MIC / CAM: マイクとカメラをミュートする
- AF: オートフォーカスを ON / OFF する
- プレビュー枠: 320x240 のプレビューを ON / OFF する
- URI / NAMESPACE: 伏せ字と通常表示を切り替える
- CAT: C4M の認可トークンがある場合にクレームとスコープを表示する

480x480 の画面には主要な統計だけを表示しています。URI、Track Namespace、
H.264 の詳細設定を見る場合は画面を下へスクロールしてください。

このアプリは起動直後から配信を開始するため、最初は `STOP` が表示されます。
`STOP` を押すと停止し、`PUBLISH` を押すと再開します。

### Sora Labo で試す

Sora Labo で発行した `MOQT URI` を使って CoreP4X から配信し、
MOQT DevTools で視聴する手順です。

#### 1. Sora Labo で接続情報を発行する

1. Sora Labo のホーム画面を開く
2. 「MoQ Relay Moegi の接続に必要な情報」でトークン署名鍵を生成する
3. チャネル名を入力して「発行」を押す
4. 表示された `MOQT URI` と `MOQT DevTools の URL` を控える

トークンの有効期限は 23 時間です。`MOQT URI` には認可トークン (`cat`) が含まれるため、
他人と共有しないでください。

#### 2. `cfg.toml` に `MOQT URI` を設定する

`examples/corep4x-moq/cfg.toml` の `moqt_uri` に、手順 1 で発行した `MOQT URI` を
そのまま貼り付けます。

```toml
[corep4x-moq]
moqt_uri = "moqt://sora-moq.sora-labo.shiguredo.app/#msf:<github-id>-<channelName>--catalog&cat=<token>"
display_enabled = true
```

`<github-id>-<channelName>` と `<token>` は、発行された値に置き換えます。
接続先ホストは `sora-moq.sora-labo.shiguredo.app` です。`#msf:` の後ろの
`<github-id>-<channelName>` が Track Namespace です。

設定したら、「ビルドと書き込み」の手順で書き込みます。

#### 3. 配信を開始する

起動直後から自動で配信を開始します。シリアルログに `PUBLISH accepted` と
`namespace announced` が出ていることを確認します。液晶の状態が
`PUBLISHING` になっていれば配信は開始されています。停止中は `PUBLISH` を押します。

#### 4. MOQT DevTools で視聴する

受信側は [MOQT DevTools](https://moqt-devtools.shiguredo.app/) を使います。
手順 1 の `MOQT DevTools の URL` を開くと、`MOQT URI` が引き継がれます。
MOQT DevTools を直接開いた場合は、`Connection Settings` の `MOQT URI` に
手順 1 の `MOQT URI` を入力します。

1. ブラウザーで、手順 1 の `MOQT DevTools の URL` を開く
2. ヘッダーの `Subscriber` を選ぶ
3. `Connection Settings` の `MOQT URI` と `Track Namespace` を確認する
4. `Subscriber` パネルの `SUBSCRIBE_TRACKS` (`Accept PUBLISH`) が有効になって
   いることを確認する
5. `Setup` を押して接続し、`Subscribe` を押す
6. 音声を再生する場合は `Play Audio` を押す

`#msf:` で namespace が固定されている場合は、`Track Namespace` に
`<github-id>-<channelName>` が自動で設定されます。固定されていない場合は、
`Track Namespace` に `<github-id>-<channelName>` を入力します。
`SUBSCRIBE_TRACKS` (`Accept PUBLISH`) は既定で有効です。

配信開始より先に `Subscribe` を押した場合は、配信開始後に
`Subscribe` を押し直してください。映像が表示されない場合は、シリアルログで
`PUBLISH accepted` が出ているか、液晶の画面が `PUBLISHING` になっているか確認してください。

#### 再接続したとき

再接続しても、`Subscribe` を押し直す必要はありません。再接続のたびに
`PUBLISH_NAMESPACE` で namespace を告知し直し、relay から転送される
`SUBSCRIBE_TRACKS` に応答します。そのため、一度確立した `SUBSCRIBE_TRACKS` の購読は
維持され、relay から届く新しい `PUBLISH` へ引き継がれます。
