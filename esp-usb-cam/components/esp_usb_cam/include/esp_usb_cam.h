#pragma once

// ESP32-P4 の USB UVC カメラ入力を扱うコンポーネント。
//
// USB Host ライブラリと usb_host_uvc をインストールし、MJPEG フレームを
// ESP32-P4 のハードウェア JPEG デコーダーで YUV420 (O_UYY_E_VYY) に変換する。
// esp_h264 のエンコーダーがそのまま受け取れる形式で最新フレームを保持する。

#include <stdbool.h>
#include <stdint.h>

#include "esp_err.h"

#ifdef __cplusplus
extern "C" {
#endif

// カメラの設定
typedef struct {
    // 要求する MJPEG の解像度。幅と高さは 2 以上かつ偶数であること。
    uint32_t width;
    uint32_t height;
    // USB カメラが応答しなくなったときに USB Host の 5V を入れ直すコールバック。
    // NULL の場合は USB ルートポートの電源断だけを行う。
    esp_err_t (*usb_host_power_cycle)(void);
} esp_usb_cam_config_t;

// カメラから取得できたストリームの情報
typedef struct {
    uint32_t width;
    uint32_t height;
    uint32_t fps;
} esp_usb_cam_info_t;

// USB Host と UVC ドライバーをインストールし、カメラの接続待ちタスクを起動する。
// 何度呼んでもよいが、最初の呼び出しだけが実際の初期化を行う。
esp_err_t esp_usb_cam_start(const esp_usb_cam_config_t *config);

// カメラのストリームが開き、最初のフレームをデコードできるまで待つ。
esp_err_t esp_usb_cam_wait_ready(uint32_t timeout_ms, esp_usb_cam_info_t *info);

// 最新の YUV420 (O_UYY_E_VYY) フレームを out へコピーする。
// 新しいフレームがデコードされるまで最大 timeout_ms 待つ。成功したら true を返す。
bool esp_usb_cam_read_frame(uint8_t *out, uint32_t out_capacity, uint32_t timeout_ms,
                            uint32_t *out_len);

// UVC のストリームが開いていて、カメラが接続されているなら true を返す。
// 切断イベントを受けた時点で false になり、カメラを再接続してストリームを
// 開始すると再び true になる。
bool esp_usb_cam_is_connected(void);

// UVC の Camera Terminal がオートフォーカス制御に対応しているなら true を返す。
bool esp_usb_cam_autofocus_supported(void);

// オートフォーカスの現在値を取得する。ストリームが未接続なら ESP_ERR_INVALID_STATE を返す。
esp_err_t esp_usb_cam_get_autofocus(bool *enabled);

// オートフォーカスを有効または無効にする。ストリームが未接続なら ESP_ERR_INVALID_STATE を返す。
esp_err_t esp_usb_cam_set_autofocus(bool enabled);

#ifdef __cplusplus
}
#endif
