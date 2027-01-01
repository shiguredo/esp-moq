#pragma once

// esp_audio_codec (espressif/esp_audio_codec) の esp_opus_enc / esp_opus_dec API を
// Rust から直接呼ぶための bindgen 用ヘッダー。
// ヘッダーの探索は ESP-IDF のコンポーネントインクルードパスに任せる。
#include <esp_opus_enc.h>
#include <esp_opus_dec.h>
