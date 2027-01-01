#pragma once

// CoreP4X の USB Host に接続した UVC カメラから MJPEG を取得し、ハードウェア JPEG
// デコーダーで H.264 エンコーダーが受け取れる YUV420 (O_UYY_E_VYY) へ変換する。
//
// USB Host ライブラリと UVC ドライバーのインストール、デバイスの接続待ち、
// MJPEG のデコードはすべてこのコンポーネントの中で行う。Rust 側は最新の
// デコード済みフレームをコピーして受け取るだけになる。

#include <stdbool.h>
#include <stdint.h>

#include "esp_err.h"

#ifdef __cplusplus
extern "C" {
#endif

// CoreP4X で要求する MJPEG の解像度。H.264 エンコーダーの解像度はこの値に合わせる。
#define COREP4X_CAMERA_WIDTH 640
#define COREP4X_CAMERA_HEIGHT 480

// カメラから取得できたストリームの情報
typedef struct {
    uint32_t width;
    uint32_t height;
    uint32_t fps;
} corep4x_camera_info_t;

// USB Host と UVC ドライバーをインストールし、カメラの接続待ちタスクを起動する。
// 何度呼んでもよいが、最初の呼び出しだけが実際の初期化を行う。
esp_err_t corep4x_camera_start(void);

// カメラのストリームが開き、最初のフレームをデコードできるまで待つ。
esp_err_t corep4x_camera_wait_ready(uint32_t timeout_ms, corep4x_camera_info_t *info);

// 最新の YUV420 (O_UYY_E_VYY) フレームを out へコピーする。
// 新しいフレームがデコードされるまで最大 timeout_ms 待つ。成功したら true を返す。
bool corep4x_camera_read_frame(uint8_t *out, uint32_t out_capacity, uint32_t timeout_ms,
                               uint32_t *out_len);

// UVC のストリームが開いていて、カメラが接続されているなら true を返す。
// 切断イベントを受けた時点で false になり、カメラを再接続してストリームを
// 開始すると再び true になる。
bool corep4x_camera_is_connected(void);

// UVC の Camera Terminal がオートフォーカス制御に対応しているなら true を返す。
bool corep4x_camera_autofocus_supported(void);

// オートフォーカスの現在値を取得する。ストリームが未接続なら ESP_ERR_INVALID_STATE を返す。
esp_err_t corep4x_camera_get_autofocus(bool *enabled);

// オートフォーカスを有効または無効にする。ストリームが未接続なら ESP_ERR_INVALID_STATE を返す。
esp_err_t corep4x_camera_set_autofocus(bool enabled);

#ifdef __cplusplus
}
#endif
