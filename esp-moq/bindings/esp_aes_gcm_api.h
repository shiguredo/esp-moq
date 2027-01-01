#pragma once

// ESP-IDF の AES / AES-GCM API を bindgen で Rust に公開する。
// PSA Crypto の AES ドライバーは操作ごとにコンテキストを確保するため、
// 鍵ごとにコンテキストを保持して再利用する実装で使う。
#include "aes/esp_aes.h"
#include "aes/esp_aes_gcm.h"
