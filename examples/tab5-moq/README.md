# tab5-moq サンプルアプリについて

## 概要

[M5Stack Tab5](https://docs.m5stack.com/en/core/Tab5) 向けの esp-moq サンプルアプリです。ES7210 マイクと
SC202CS カメラから音声 / 映像を取得し、Opus / H.264 にエンコードして
MOQT で配信します。

組み込み画面には LVGL を使い、プレビュー、映像ソースの切り替え、
マイクとカメラのミュート、統計情報を表示します。

## 動作環境

- [M5Stack Tab5](https://docs.m5stack.com/en/core/Tab5)
- ESP32-P4 revision v1.0
- ESP32-C6-MINI-1U
- 16 MB flash、32 MB PSRAM
- 5 インチ 1280x720 タッチディスプレイ
- ES7210 マイク、SC202CS カメラ
- macOS または Linux
- Rust nightly-2026-10-19
- ESP-IDF 6.1.1
- Python 3.10 以降
- cmake、ninja、git

## 使い方

### セットアップ

esp-moq リポジトリを取得します。

```bash
git clone https://github.com/shiguredo/esp-moq.git
cd esp-moq
examples/tab5-moq/scripts/setup-tab5-moq.sh
```

### 設定

`examples/tab5-moq/cfg.toml.example` を `examples/tab5-moq/cfg.toml` に
コピーし、Wi-Fi、配信先、音声の設定を書きます。

```bash
cp examples/tab5-moq/cfg.toml.example examples/tab5-moq/cfg.toml
```

```toml
[tab5-moq]
wifi_ssid = "..."
wifi_pass = "..."
moqt_uri = "moqt://example.com/#msf:tab5-moq-example--catalog"
opus_bitrate_kbps = 32
opus_channels = 1
```

`moqt_uri` は必須で、`#msf:<namespace>--<track>` の `--` より前が Track Namespace です。
Track Namespace も必須で、既定値はありません。`--` の後ろは URL が指す track 名で、
例では `catalog` です。

C4M の CAT を使う場合は、`moqt_uri` の末尾に `&cat=<base64>` を付けます。
`cat` は画面の URI 表示では常に伏せ字になります。

音声の設定は次のとおりです。どちらも省略でき、既定値は 32 kbps の mono です。

- `opus_bitrate_kbps`: Opus のビットレート (kbps)。32 または 64 を指定します。
- `opus_channels`: Opus のチャンネル数。1 (mono、MIC-L のみ) または
  2 (stereo、MIC-L と MIC-R) を指定します。

32 kbps の stereo も指定できます。値が範囲外の場合はビルドエラーになります。
設定はビルド時に埋め込まれるため、変更したら再ビルドして書き込みます。

`cfg.toml` は `.gitignore` の対象です。
認証情報をコミットしないでください。

デフォルトでは Let's Encrypt のルート CA 証明書である ISRG Root X2 を
組み込んでいます。利用する接続先に合わせて、証明書は自前で用意してください。

### ビルドと書き込み

```bash
examples/tab5-moq/scripts/build-tab5-moq.sh
examples/tab5-moq/scripts/build-tab5-moq.sh --flash
```

`--flash` を指定すると、書き込み後にシリアルモニターを開きます。
シリアルポートを自動検出できない場合は `--port` で明示します。

### 操作

- SOURCE: 配信する映像をカメラとダミー映像で切り替える
- MIC / CAM: マイクとカメラをミュートする
- プレビュー枠: 640x360 のプレビューを ON / OFF する
- URI / NAMESPACE: 伏せ字と通常表示を切り替える
- PUBLISH / STOP: 配信を開始 / 停止する

### Sora Labo で試す

Sora Labo で発行した `MOQT URI` を使って Tab5 から配信し、MOQT DevTools で
視聴する手順です。

#### 1. Sora Labo で接続情報を発行する

1. Sora Labo のホーム画面を開く
2. 「Sora MoQ の接続に必要な情報」でトークン署名鍵を生成する
3. チャネル名を入力して「発行」を押す
4. 表示された `MOQT URI` と `MOQT DevTools の URL` を控える

トークンの有効期限は 23 時間です。`MOQT URI` には認可トークン (`cat`) が含まれるため、
他人と共有しないでください。

#### 2. Tab5 の `cfg.toml` に `MOQT URI` を設定する

`examples/tab5-moq/cfg.toml` の `moqt_uri` に、手順 1 で発行した `MOQT URI` を
そのまま貼り付けます。`wifi_ssid` と `wifi_pass` には、Tab5 から接続する Wi-Fi の
情報を設定します。

```toml
[tab5-moq]
wifi_ssid = "..."
wifi_pass = "..."
moqt_uri = "moqt://sora-moq.sora-labo.shiguredo.app/#msf:<github-id>-<channelName>--catalog&cat=<token>"
```

`<github-id>-<channelName>` と `<token>` は、発行された値に置き換えます。
接続先ホストは `sora-moq.sora-labo.shiguredo.app` です。`#msf:` の後ろの
`<github-id>-<channelName>` が Track Namespace です。

設定したら、「ビルドと書き込み」の手順で Tab5 に書き込みます。

#### 3. Tab5 で配信を開始する

Tab5 の画面で `PUBLISH` を押します。状態が `PUBLISHING` になっていれば、
配信は開始されています。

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

Tab5 の配信開始より先に `Subscribe` を押した場合は、Tab5 の配信開始後に
`Subscribe` を押し直してください。映像が表示されない場合は、Tab5 の画面が
`PUBLISHING` になっているか確認してください。

#### Tab5 が再接続したとき

Tab5 が再接続しても、`Subscribe` を押し直す必要はありません。Tab5 は再接続のたびに
`PUBLISH_NAMESPACE` で namespace を告知し直し、relay から転送される
`SUBSCRIBE_TRACKS` に応答します。そのため、一度確立した `SUBSCRIBE_TRACKS` の購読は
維持され、relay から届く新しい `PUBLISH` へ引き継がれます。
