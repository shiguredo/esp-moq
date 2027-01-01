# p4x-moq サンプルアプリについて

## 概要

[ESP32-P4X-Function-EV-Board](https://docs.espressif.com/projects/esp-dev-kits/en/latest/esp32p4/esp32-p4x-function-ev-board/user_guide.html)
向けの esp-moq サンプルアプリです。ES8311 マイクと SC2336 カメラから音声 / 映像を取得し、
Opus / H.264 にエンコードして MOQT で配信します。

有線 Ethernet (IP101GR) でネットワークに接続し、DHCP で IP アドレスを取得します。
ボードに搭載されている ESP32-C6 の Wi-Fi はこのアプリでは使いません。

液晶を接続した場合は LVGL の画面でプレビュー、映像ソースの切り替え、
マイクとカメラのミュート、統計情報を表示します。液晶を接続していない場合も
起動でき、起動直後から自動で配信を開始します。

## 動作環境

- [ESP32-P4X-Function-EV-Board](https://docs.espressif.com/projects/esp-dev-kits/en/latest/esp32p4/esp32-p4x-function-ev-board/user_guide.html)
- ESP32-P4 revision v3.1 以降 (確認済みは v3.2)
- ESP32-C6-MINI-1 (ボードに搭載されているが、このアプリでは使わない)
- 16 MB flash、32 MB PSRAM
- IP101GR Ethernet PHY (有線 LAN、DHCP)
- 7 インチ 1024x600 タッチディスプレイ (接続は任意)
- ES8311 マイク、SC2336 カメラ
- ESP32-P4X の暗号アクセラレータ (ECDSA / P-384 ECC) を `esp32p4x-crypto` feature で使う
- macOS または Linux
- Rust nightly-2026-10-19
- ESP-IDF 6.1.1
- Python 3.10 以降
- cmake、ninja、git

液晶は次のとおり接続します。

- MIPI-DSI コネクターと LCD アダプターボードを、逆向きのリボンケーブルで接続する
- GPIO27 と `RST_LCD`、GPIO26 と `PWM` をデュポンワイヤーで接続する
- LCD アダプターボードの電源を接続する

カメラは MIPI-CSI コネクターとカメラアダプターボードを、順方向のリボンケーブルで接続します。
詳しくは公式のボードユーザーガイドを参照してください。

## 使い方

### セットアップ

esp-moq リポジトリを取得します。

```bash
git clone https://github.com/shiguredo/esp-moq.git
cd esp-moq
examples/p4x-moq/scripts/setup-p4x-moq.sh
```

### 設定

`examples/p4x-moq/cfg.toml.example` を `examples/p4x-moq/cfg.toml` に
コピーし、配信先と液晶の有無を設定します。

```bash
cp examples/p4x-moq/cfg.toml.example examples/p4x-moq/cfg.toml
```

```toml
[p4x-moq]
moqt_uri = "moqt://example.com/#msf:esp-moq--catalog"
display_enabled = false
```

`moqt_uri` は必須で、`#msf:<namespace>--<track>` の `--` より前が Track Namespace です。
Track Namespace も必須で、既定値はありません。`--` の後ろは URL が指す track 名で、
例では `catalog` です。

`display_enabled` は液晶を初期化して LVGL の画面を表示するかどうかです。
液晶を接続していないときは `false` にします。`false` の場合は画面なしで起動し、
起動直後から自動で配信を開始します。`true` にする場合は液晶とタッチの両方を
接続してください。

C4M の CAT を使う場合は、`moqt_uri` の末尾に `&cat=<base64>` を付けます。
`cat` は画面の URI 表示では常に伏せ字になります。

`cfg.toml` は `.gitignore` の対象です。
認証情報をコミットしないでください。

デフォルトでは Let's Encrypt のルート CA 証明書である ISRG Root X2 を
組み込んでいます。利用する接続先に合わせて、証明書は自前で用意してください。

### ビルドと書き込み

```bash
examples/p4x-moq/scripts/build-p4x-moq.sh
examples/p4x-moq/scripts/build-p4x-moq.sh --flash
```

`--flash` を指定すると、書き込み後にシリアルモニターを開きます。
シリアルポートを自動検出できない場合は、環境変数 `ESPFLASH_PORT` で明示します。

```bash
ESPFLASH_PORT=/dev/cu.usbmodem2101 examples/p4x-moq/scripts/build-p4x-moq.sh --flash
```

起動すると、Ethernet の DHCP、SNTP、カメラ、音声、MOQT の初期化がシリアルログに
出力されます。配信が始まると `PUBLISH accepted` と `namespace announced` が出ます。

### 操作

液晶を接続して `display_enabled = true` にした場合の操作です。

- SOURCE: 配信する映像をカメラとダミー映像で切り替える
- MIC / CAM: マイクとカメラをミュートする
- プレビュー枠: 320x180 のプレビューを ON / OFF する
- URI / NAMESPACE: 伏せ字と通常表示を切り替える
- PUBLISH / STOP: 配信を開始 / 停止する

このアプリは起動直後から配信を開始するため、最初は `STOP` が表示されます。
`STOP` を押すと停止し、`PUBLISH` を押すと再開します。

### Sora Labo で試す

Sora Labo で発行した `MOQT URI` を使って ESP32-P4X-Function-EV-Board から配信し、
MOQT DevTools で視聴する手順です。

#### 1. Sora Labo で接続情報を発行する

1. Sora Labo のホーム画面を開く
2. 「MoQ Relay Moegi の接続に必要な情報」でトークン署名鍵を生成する
3. チャネル名を入力して「発行」を押す
4. 表示された `MOQT URI` と `MOQT DevTools の URL` を控える

トークンの有効期限は 23 時間です。`MOQT URI` には認可トークン (`cat`) が含まれるため、
他人と共有しないでください。

#### 2. `cfg.toml` に `MOQT URI` を設定する

`examples/p4x-moq/cfg.toml` の `moqt_uri` に、手順 1 で発行した `MOQT URI` を
そのまま貼り付けます。

```toml
[p4x-moq]
moqt_uri = "moqt://sora-moq.sora-labo.shiguredo.app/#msf:<github-id>-<channelName>--catalog&cat=<token>"
display_enabled = false
```

`<github-id>-<channelName>` と `<token>` は、発行された値に置き換えます。
接続先ホストは `sora-moq.sora-labo.shiguredo.app` です。`#msf:` の後ろの
`<github-id>-<channelName>` が Track Namespace です。

設定したら、「ビルドと書き込み」の手順で書き込みます。

#### 3. 配信を開始する

液晶を接続していない場合 (`display_enabled = false`) は、起動直後から自動で
配信を開始します。シリアルログに `PUBLISH accepted` と `namespace announced` が
出ていることを確認します。

液晶を接続している場合 (`display_enabled = true`) は、画面の状態が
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
