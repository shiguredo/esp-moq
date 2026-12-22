# esp-opus

`espressif/esp_audio_codec` 2.5.0 の `esp_opus_enc` / `esp_opus_dec` を Rust から使う薄いラッパーです。ESP-IDF ターゲットでだけビルドされ、ホストターゲットでは空のクレートになります。

## モジュール

- `encoder::Encoder`: Opus エンコーダーの生成、`encode`、`reset`、破棄
- `encoder::EncoderConfig` / `encoder::Application`: エンコーダー設定
- `decoder::Decoder`: Opus デコーダーの生成、`decode`、`reset`、破棄
- `decoder::DecoderConfig`: サンプリングレート、チャンネル数、フレーム長、自己区切り形式の設定
- `frame_duration::FrameDuration`: 2.5 ms〜120 ms のフレーム長
- `error::Error`: エンコーダーとデコーダーの共通エラー

## デコーダーの注意点

- 入力は 1 つ以上の Opus フレームを含むパケット、出力は 16 bit のインターリーブ PCM です
- `Decoder::decode` はデコードしたサンプル数と消費した入力バイト数を返します。複数フレームを含むパケットは `consumed` だけ進めて再度呼び出します
- 出力バッファーが足りない場合は `Error::OutputBufferTooSmall` の `required` バイト以上を確保して再試行します
- `self_delimited` はエンコーダー側の設定と一致させる必要があります。通常の Opus パケットは `false` です
- ESP32-P4 rev1.0 では `esp_audio_codec` 2.6.0 以降がビルドできないため、2.5.0 を固定しています
