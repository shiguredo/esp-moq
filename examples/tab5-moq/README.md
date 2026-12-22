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
コピーし、Wi-Fi と配信先を設定します。

```bash
cp examples/tab5-moq/cfg.toml.example examples/tab5-moq/cfg.toml
```

```toml
[tab5-moq]
wifi_ssid = "..."
wifi_pass = "..."
moqt_uri = "moqt://example.com/#msf:tab5-moq-example--catalog"
```

`moqt_uri` は必須で、`#msf:<namespace>--<track>` の `--` より前が Track Namespace です。
Track Namespace も必須で、既定値はありません。`--` の後ろは URL が指す track 名で、
例では `catalog` です。

C4M の CAT を使う場合は、`moqt_uri` の末尾に `&cat=<base64>` を付けます。
`cat` は画面の URI 表示では常に伏せ字になります。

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

Sora Labo のホーム画面「Sora MoQ の接続に必要な情報」でトークン署名鍵を生成し、
チャネル名を入力して「発行」を押します。表示された `MOQT URI` と
`MOQT DevTools の URL` を使います。トークンの有効期限は 23 時間で、
`MOQT URI` には認可トークン (`cat`) が含まれるため共有しないでください。

Tab5 の `cfg.toml` の `moqt_uri` には、Sora Labo で発行した `MOQT URI` を使います。
接続先ホストは `sora-moq.sora-labo.shiguredo.app` です。
`#msf:` の後の `<github-id>-<channelName>` と `cat` は発行された値をそのまま使います。

```toml
[tab5-moq]
wifi_ssid = "..."
wifi_pass = "..."
moqt_uri = "moqt://sora-moq.sora-labo.shiguredo.app/#msf:<github-id>-<channelName>--catalog&cat=<token>"
```

受信側は [MOQT DevTools](https://moqt-devtools.shiguredo.app/) を開き、
ヘッダーの `Subscriber` を選びます。Sora Labo の `MOQT DevTools の URL` を
開いてから `Subscriber` を選ぶと、`MOQT URI` も引き継がれます。

`Connection Settings` の `MOQT URI` と `Track Namespace` を確認します。
`#msf:` で namespace が固定されている場合は `<github-id>-<channelName>` が
自動で設定されます。固定されていない場合は `Track Namespace` に
`<github-id>-<channelName>` を入力します。

`Subscriber` パネルでは `SUBSCRIBE_TRACKS` (`Accept PUBLISH`) を有効のままにします。
既定で有効です。`Setup` で接続を確認してから `Subscribe` を押すと、
catalog から audio / video を購読します。音声を再生する場合は `Play Audio` を押します。

Tab5 を先に配信開始してから `Subscribe` するか、Tab5 の配信開始後に
`Subscribe` を押し直してください。
