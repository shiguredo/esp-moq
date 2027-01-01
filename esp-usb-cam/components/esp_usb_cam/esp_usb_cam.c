// ESP32-P4 の USB UVC カメラ入力を扱うコンポーネント。
//
// USB Host ライブラリと usb_host_uvc をインストールし、MJPEG フレームを
// ESP32-P4 のハードウェア JPEG デコーダーで YUV420 (O_UYY_E_VYY) に変換する。
// esp_h264 のエンコーダーがそのまま受け取れる形式で最新フレームを保持する。

#include "esp_usb_cam.h"

#include <inttypes.h>
#include <stdlib.h>
#include <string.h>

#include "driver/jpeg_decode.h"
#include "esp_heap_caps.h"
#include "esp_log.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/queue.h"
#include "freertos/semphr.h"
#include "freertos/task.h"
#include "usb/usb_host.h"
#include "usb/uvc_host.h"

#define TAG "esp_usb_cam"

// 初期化時の設定と、1 フレームの YUV420 のバイト数。
static esp_usb_cam_config_t s_config = {0};
static uint32_t s_frame_bytes = 0;

static QueueHandle_t s_frame_queue = NULL;
static SemaphoreHandle_t s_latest_lock = NULL;
static SemaphoreHandle_t s_frame_ready = NULL;
static jpeg_decoder_handle_t s_jpeg_decoder = NULL;
// JPEG デコーダーが書き込むバッファーと、呼び出し側が読む最新バッファーを入れ替えて使う。
static uint8_t *s_decode_buffer = NULL;
static uint8_t *s_latest_buffer = NULL;
static uint32_t s_buffer_bytes = 0;
static uint32_t s_latest_len = 0;
static uvc_host_stream_hdl_t s_stream = NULL;
static TaskHandle_t s_camera_task = NULL;
static TaskHandle_t s_usb_task = NULL;
static volatile bool s_started = false;
static volatile bool s_ready = false;
static volatile bool s_connected = false;
static volatile bool s_stream_error = false;
// ストリームハンドルは camera_task が開閉し、UI のオートフォーカス操作も参照する。
// 制御転送の途中でハンドルが閉じられないよう、ハンドルの取得と解放をこの Mutex で排他する。
static SemaphoreHandle_t s_stream_lock = NULL;
// カメラが見つからないときのログを抑制するための最終出力時刻。
static TickType_t s_last_open_log_tick = 0;
static volatile uint32_t s_decoded_frames = 0;
static volatile uint32_t s_decode_errors = 0;
// UVC のフレームコールバックが受け取ったフレーム数と、キューが満杯で捨てたフレーム数。
static volatile uint32_t s_received_frames = 0;
static volatile uint32_t s_dropped_frames = 0;
// 直近 100 フレームの JPEG デコード時間の合計 (マイクロ秒)。
static volatile uint64_t s_window_decode_us = 0;
static volatile uint32_t s_window_decode_frames = 0;
static esp_usb_cam_info_t s_info = {0};
// オートフォーカスと露出を操作する Camera Terminal の ID と対応状況。
static uint8_t s_camera_terminal_id = 0;
static volatile bool s_focus_auto_supported = false;

static const char *uvc_format_name(enum uvc_host_stream_format format) {
    switch (format) {
        case UVC_VS_FORMAT_MJPEG:
            return "MJPEG";
        case UVC_VS_FORMAT_YUY2:
            return "YUY2";
        case UVC_VS_FORMAT_H264:
            return "H264";
        case UVC_VS_FORMAT_H265:
            return "H265";
        case UVC_VS_FORMAT_NV12:
            return "NV12";
        default:
            return "UNKNOWN";
    }
}

// O_UYY_E_VYY 形式の YUV420 から Y 成分を間引いて平均を求める。
// 露出やゲインの調整で画像が暗くなっていないかを確認するために使う。
static double average_luma(const uint8_t *frame, uint32_t width, uint32_t height) {
    const uint32_t line_bytes = width + (width >> 1);
    uint64_t sum = 0;
    uint64_t count = 0;
    for (uint32_t y = 0; y + 1 < height; y += 2) {
        const uint8_t *row0 = frame + (size_t)y * line_bytes;
        const uint8_t *row1 = row0 + line_bytes;
        for (uint32_t x = 0; x < width; x += 16) {
            const uint32_t pair_offset = (x / 2) * 3;
            const uint32_t y_offset = pair_offset + 1 + (x % 2);
            sum += row0[y_offset];
            sum += row1[y_offset];
            count += 2;
        }
    }
    return count > 0 ? (double)sum / (double)count : 0.0;
}

static void usb_library_task(void *arg) {
    (void)arg;
    while (true) {
        uint32_t event_flags = 0;
        usb_host_lib_handle_events(portMAX_DELAY, &event_flags);
        if (event_flags & USB_HOST_LIB_EVENT_FLAGS_NO_CLIENTS) {
            usb_host_device_free_all();
        }
        if (event_flags & USB_HOST_LIB_EVENT_FLAGS_ALL_FREE) {
            ESP_LOGI(TAG, "all USB devices freed");
        }
    }
}

static void stream_event_callback(const uvc_host_stream_event_data_t *event, void *user_ctx) {
    (void)user_ctx;
    switch (event->type) {
        case UVC_HOST_TRANSFER_ERROR:
            ESP_LOGE(TAG, "UVC transfer error: %s", esp_err_to_name(event->transfer_error.error));
            break;
        case UVC_HOST_DEVICE_DISCONNECTED:
            ESP_LOGW(TAG, "UVC camera disconnected");
            // 切断を検出したら即座に未接続として通知し、camera_task にストリームを閉じさせる。
            // 切断時のストリーム終了は USB ホストライブラリのデバイス解放とポート復帰に必要である。
            s_connected = false;
            s_stream_error = true;
            break;
        case UVC_HOST_FRAME_BUFFER_OVERFLOW:
            ESP_LOGW(TAG, "UVC frame buffer overflow");
            break;
        case UVC_HOST_FRAME_BUFFER_UNDERFLOW:
            ESP_LOGW(TAG, "UVC frame buffer underflow");
            break;
#ifdef UVC_HOST_SUSPEND_RESUME_API_SUPPORTED
        case UVC_HOST_DEVICE_SUSPENDED:
            ESP_LOGW(TAG, "UVC camera suspended");
            break;
        case UVC_HOST_DEVICE_RESUMED:
            ESP_LOGI(TAG, "UVC camera resumed");
            break;
#endif
        default:
            ESP_LOGW(TAG, "unsupported UVC event: %d", (int)event->type);
            break;
    }
}

// UVC のフレームコールバックは、処理タスクへフレームの所有権を渡すため false を返す。
// キューが満杯のときだけ、そのフレームを捨てるため true を返す。
static bool frame_callback(const uvc_host_frame_t *frame, void *user_ctx) {
    (void)user_ctx;
    if (frame->vs_format.format != UVC_VS_FORMAT_MJPEG) {
        return true;
    }
    if (s_frame_queue == NULL) {
        return true;
    }
    s_received_frames++;
    if (xQueueSendToBack(s_frame_queue, &frame, 0) != pdTRUE) {
        s_dropped_frames++;
        return true;
    }
    return false;
}

static void uvc_driver_event_callback(const uvc_host_driver_event_data_t *event,
                                      void *user_ctx) {
    (void)user_ctx;
    if (event->type != UVC_HOST_DRIVER_EVENT_DEVICE_CONNECTED) {
        return;
    }
    const uint8_t dev_addr = event->device_connected.dev_addr;
    const uint8_t stream_index = event->device_connected.uvc_stream_index;
    ESP_LOGI(TAG, "UVC device connected: dev_addr=%u stream_index=%u frame_info_num=%zu", dev_addr,
             stream_index, event->device_connected.frame_info_num);

    // 対応フォーマットをログへ残す。解像度や FPS の交渉に失敗したときの切り分けに使う。
    size_t count = 0;
    if (uvc_host_get_frame_list(dev_addr, stream_index, NULL, &count) != ESP_OK || count == 0) {
        ESP_LOGW(TAG, "failed to read the UVC frame list");
        return;
    }
    if (count > 64) {
        ESP_LOGW(TAG, "UVC frame list is too large: %zu", count);
        return;
    }
    uvc_host_frame_info_t *list = calloc(count, sizeof(*list));
    if (list == NULL) {
        return;
    }
    size_t list_size = count;
    if (uvc_host_get_frame_list(dev_addr, stream_index,
                                (uvc_host_frame_info_t (*)[])list, &list_size) == ESP_OK) {
        for (size_t i = 0; i < list_size; i++) {
            const float fps = list[i].default_interval > 0
                                  ? 10000000.0f / (float)list[i].default_interval
                                  : 0.0f;
            ESP_LOGI(TAG, "  UVC format=%s %ux%u default_interval=%" PRIu32 " (~%.1f fps)",
                     uvc_format_name(list[i].format), list[i].h_res, list[i].v_res,
                     list[i].default_interval, fps);
            if (list[i].interval_type == 0) {
                const float min_fps = list[i].interval_max > 0
                                          ? 10000000.0f / (float)list[i].interval_max
                                          : 0.0f;
                const float max_fps = list[i].interval_min > 0
                                          ? 10000000.0f / (float)list[i].interval_min
                                          : 0.0f;
                ESP_LOGI(TAG,
                         "    intervals=continuous min=%" PRIu32 " max=%" PRIu32
                         " step=%" PRIu32 " fps=%.1f..%.1f",
                         list[i].interval_min, list[i].interval_max, list[i].interval_step,
                         min_fps, max_fps);
            } else {
                for (size_t j = 0; j < list[i].interval_type &&
                                   j < CONFIG_UVC_INTERVAL_ARRAY_SIZE;
                     j++) {
                    const uint32_t interval = list[i].interval[j];
                    const float interval_fps =
                        interval > 0 ? 10000000.0f / (float)interval : 0.0f;
                    ESP_LOGI(TAG, "    interval[%zu]=%" PRIu32 " (~%.1f fps)", j, interval,
                             interval_fps);
                }
            }
        }
    }
    free(list);
}

// ストリームを止め、キューに残っているフレームをすべて UVC ドライバーへ返してから閉じる。
static uvc_host_stream_hdl_t detach_stream(void) {
    uvc_host_stream_hdl_t stream = NULL;
    if (s_stream_lock == NULL ||
        xSemaphoreTake(s_stream_lock, portMAX_DELAY) != pdTRUE) {
        return NULL;
    }
    stream = s_stream;
    s_stream = NULL;
    xSemaphoreGive(s_stream_lock);
    return stream;
}

// 切断時は UVC ドライバーがすでにストリームを一時停止している。制御転送を伴う stop は
// 呼ばず、フレームを返してから close する。close の内部でストリームが停止済みかを確認する。
static void close_stream(bool disconnected) {
    uvc_host_stream_hdl_t stream = detach_stream();
    if (stream == NULL) {
        s_connected = false;
        s_ready = false;
        s_stream_error = false;
        return;
    }

    s_connected = false;
    s_ready = false;
    s_focus_auto_supported = false;

    if (!disconnected) {
        esp_err_t stop_error = uvc_host_stream_stop(stream);
        if (stop_error != ESP_OK && stop_error != ESP_ERR_INVALID_STATE) {
            ESP_LOGW(TAG, "uvc_host_stream_stop failed: %s", esp_err_to_name(stop_error));
        }
    } else {
        // UVC ドライバーのクライアントタスクがエンドポイントの完了イベントを処理し、
        // USB ホストライブラリがエンドポイントを halt / flush し終えるのを待つ。
        // ここで待たないと、インターフェース解放が失敗してデバイスが解放されず、
        // ルートポートの復帰と再接続検出が行われないことがある。
        vTaskDelay(pdMS_TO_TICKS(100));
    }

    uvc_host_frame_t *queued = NULL;
    while (xQueueReceive(s_frame_queue, &queued, 0) == pdTRUE) {
        uvc_host_frame_return(stream, queued);
    }
    // 切断前に届いたフレームの完了通知が残っていれば捨てる。
    if (s_frame_ready != NULL) {
        xSemaphoreTake(s_frame_ready, 0);
    }

    esp_err_t error = uvc_host_stream_close(stream);
    if (error != ESP_OK) {
        ESP_LOGW(TAG, "uvc_host_stream_close failed: %s", esp_err_to_name(error));
    }

    s_stream_error = false;
    if (s_latest_lock != NULL &&
        xSemaphoreTake(s_latest_lock, portMAX_DELAY) == pdTRUE) {
        s_latest_len = 0;
        xSemaphoreGive(s_latest_lock);
    }
    ESP_LOGI(TAG, "UVC camera stream closed");
}

static void publish_decoded_frame(uint32_t decoded_len) {
    if (s_latest_lock == NULL ||
        xSemaphoreTake(s_latest_lock, portMAX_DELAY) != pdTRUE) {
        return;
    }
    // デコードに使ったバッファーを最新フレームと入れ替える。次回のデコードは
    // 古いバッファーへ書き込むため、呼び出し側のコピーとデコードが重ならない。
    uint8_t *old_latest = s_latest_buffer;
    s_latest_buffer = s_decode_buffer;
    s_decode_buffer = old_latest;
    s_latest_len = decoded_len;
    s_ready = true;
    xSemaphoreGive(s_latest_lock);
    xSemaphoreGive(s_frame_ready);
}

static void decode_mjpeg_frame(const uvc_host_frame_t *frame) {
    if (frame->data == NULL || frame->data_len == 0) {
        return;
    }
    const int64_t decode_started_us = esp_timer_get_time();

    jpeg_decode_picture_info_t picture = {0};
    esp_err_t error = jpeg_decoder_get_info(frame->data, (uint32_t)frame->data_len, &picture);
    if (error != ESP_OK) {
        s_decode_errors++;
        if (s_decode_errors == 1 || (s_decode_errors % 100) == 0) {
            ESP_LOGW(TAG, "jpeg_decoder_get_info failed: %s (errors=%" PRIu32 ")",
                     esp_err_to_name(error), s_decode_errors);
        }
        return;
    }
    if (picture.width != s_config.width || picture.height != s_config.height) {
        s_decode_errors++;
        if (s_decode_errors == 1 || (s_decode_errors % 100) == 0) {
            ESP_LOGW(TAG, "unexpected MJPEG size: %" PRIu32 "x%" PRIu32 " (errors=%" PRIu32 ")",
                     picture.width, picture.height, s_decode_errors);
        }
        return;
    }

    jpeg_decode_cfg_t decode_config = {0};
    decode_config.output_format = JPEG_DECODE_OUT_FORMAT_YUV420;
    decode_config.rgb_order = JPEG_DEC_RGB_ELEMENT_ORDER_RGB;
    decode_config.conv_std = JPEG_YUV_RGB_CONV_STD_BT601;

    uint32_t decoded_len = 0;
    error = jpeg_decoder_process(s_jpeg_decoder, &decode_config, frame->data,
                                 (uint32_t)frame->data_len, s_decode_buffer, s_buffer_bytes,
                                 &decoded_len);
    if (error != ESP_OK) {
        s_decode_errors++;
        if (s_decode_errors == 1 || (s_decode_errors % 100) == 0) {
            ESP_LOGW(TAG, "jpeg_decoder_process failed: %s (errors=%" PRIu32 ")",
                     esp_err_to_name(error), s_decode_errors);
        }
        return;
    }
    if (decoded_len != s_frame_bytes) {
        s_decode_errors++;
        if (s_decode_errors == 1 || (s_decode_errors % 100) == 0) {
            ESP_LOGW(TAG, "unexpected decoded JPEG size: %" PRIu32 " (expected %u, errors=%" PRIu32 ")",
                     decoded_len, (unsigned)s_frame_bytes, s_decode_errors);
        }
        return;
    }

    if (!s_ready) {
        s_info.width = picture.width;
        s_info.height = picture.height;
        s_info.fps = frame->vs_format.fps > 0.5f ? (uint32_t)(frame->vs_format.fps + 0.5f) : 0;
        ESP_LOGI(TAG, "first MJPEG frame decoded: %" PRIu32 "x%" PRIu32 " yuv420=%" PRIu32
                      " bytes fps=%.1f",
                 picture.width, picture.height, decoded_len, frame->vs_format.fps);
    }

    double luma_avg = 0.0;
    if (((s_decoded_frames + 1) % 100) == 0) {
        luma_avg = average_luma(s_decode_buffer, picture.width, picture.height);
    }
    publish_decoded_frame(decoded_len);
    s_decoded_frames++;
    s_window_decode_us += (uint64_t)(esp_timer_get_time() - decode_started_us);
    s_window_decode_frames++;
    if ((s_decoded_frames % 100) == 0) {
        const uint64_t decode_avg_us =
            s_window_decode_frames > 0 ? s_window_decode_us / s_window_decode_frames : 0;
        ESP_LOGI(TAG,
                 "UVC camera decoded frames=%" PRIu32 " errors=%" PRIu32
                 " received=%" PRIu32 " dropped=%" PRIu32 " decode_avg_us=%" PRIu64
                 " luma_avg=%.1f",
                 s_decoded_frames, s_decode_errors, s_received_frames, s_dropped_frames,
                 decode_avg_us, luma_avg);
        s_window_decode_us = 0;
        s_window_decode_frames = 0;
    }
}

// UVC の Camera Terminal がフォーカス制御を持っているかをログへ出す。
// UVC 1.5 の Camera Terminal bmControls は D5 が Focus (Absolute)、
// D6 が Focus (Relative)、D17 が Focus, Auto である。
static void log_focus_capabilities(uvc_host_stream_hdl_t stream) {
    uint8_t terminal_id = 0;
    // カメラを挿し直したときに前のカメラの Terminal ID を引き継がないようにする。
    s_camera_terminal_id = 0;
    esp_err_t error = uvc_host_stream_find_terminal(stream, UVC_HOST_ITT_CAMERA, &terminal_id);
    if (error != ESP_OK) {
        s_focus_auto_supported = false;
        ESP_LOGW(TAG, "UVC camera terminal not found: %s", esp_err_to_name(error));
        return;
    }

    bool focus_absolute = false;
    bool focus_relative = false;
    bool focus_auto = false;
    esp_err_t absolute_error = uvc_host_stream_unit_supports_control(
        stream, terminal_id, 5, &focus_absolute);
    esp_err_t relative_error = uvc_host_stream_unit_supports_control(
        stream, terminal_id, 6, &focus_relative);
    esp_err_t auto_error =
        uvc_host_stream_unit_supports_control(stream, terminal_id, 17, &focus_auto);
    s_camera_terminal_id = terminal_id;
    s_focus_auto_supported = (auto_error == ESP_OK && focus_auto);

    ESP_LOGI(TAG,
             "UVC camera terminal=%u focus_absolute=%s focus_relative=%s focus_auto=%s",
             (unsigned)terminal_id,
             absolute_error == ESP_OK && focus_absolute ? "supported" : "unsupported",
             relative_error == ESP_OK && focus_relative ? "supported" : "unsupported",
             auto_error == ESP_OK && focus_auto ? "supported" : "unsupported");

    if (auto_error == ESP_OK && focus_auto) {
        uint8_t value = 0;
        esp_err_t current_error = uvc_host_stream_unit_ctrl(
            stream, terminal_id, 0x08, UVC_HOST_REQ_GET_CUR, &value, 1);
        if (current_error == ESP_OK) {
            ESP_LOGI(TAG, "UVC focus auto current=%u", (unsigned)value);
        } else {
            ESP_LOGW(TAG, "UVC focus auto GET_CUR failed: %s", esp_err_to_name(current_error));
        }
    }
}

// UVC 1.5 Camera Terminal の露出制御をログへ出す。
// 露出はカメラの auto 露出に任せる。Auto-Exposure Priority が有効なカメラは
// 低照度でフレームレートを落とすため、現在値を確認できるようにする。
static void log_exposure_controls(uvc_host_stream_hdl_t stream, uint8_t terminal_id) {
    // Camera Terminal の bmControls のビット位置 (D1=AE Mode, D2=AE Priority)
    bool ae_mode_supported = false;
    bool ae_priority_supported = false;
    bool exposure_time_supported = false;
    uvc_host_stream_unit_supports_control(stream, terminal_id, 1, &ae_mode_supported);
    uvc_host_stream_unit_supports_control(stream, terminal_id, 2, &ae_priority_supported);
    uvc_host_stream_unit_supports_control(stream, terminal_id, 3, &exposure_time_supported);

    uint8_t ae_mode = 0;
    uint8_t ae_priority = 0;
    if (ae_mode_supported) {
        esp_err_t error = uvc_host_stream_unit_ctrl(stream, terminal_id, 0x02,
                                                    UVC_HOST_REQ_GET_CUR, &ae_mode, 1);
        if (error != ESP_OK) {
            ESP_LOGW(TAG, "UVC exposure: AE mode GET_CUR failed: %s", esp_err_to_name(error));
        }
    }
    if (ae_priority_supported) {
        esp_err_t error = uvc_host_stream_unit_ctrl(stream, terminal_id, 0x03,
                                                    UVC_HOST_REQ_GET_CUR, &ae_priority, 1);
        if (error != ESP_OK) {
            ESP_LOGW(TAG, "UVC exposure: AE priority GET_CUR failed: %s", esp_err_to_name(error));
        }
    }
    ESP_LOGI(TAG,
             "UVC exposure: ae_mode_supported=%s ae_mode=%u ae_priority_supported=%s ae_priority=%u",
             ae_mode_supported ? "true" : "false", (unsigned)ae_mode,
             ae_priority_supported ? "true" : "false", (unsigned)ae_priority);

    // Exposure Time (Absolute) は 100 マイクロ秒単位。GET_LEN は未対応のカメラが
    // あるため、GET_CUR を 4 バイト (UVC 1.5) と 2 バイト (UVC 1.1) で試す。
    uint32_t exposure_value4 = 0;
    uint16_t exposure_value2 = 0;
    if (exposure_time_supported) {
        esp_err_t error4 = uvc_host_stream_unit_ctrl(stream, terminal_id, 0x04,
                                                     UVC_HOST_REQ_GET_CUR, (uint8_t *)&exposure_value4, 4);
        esp_err_t error2 = uvc_host_stream_unit_ctrl(stream, terminal_id, 0x04,
                                                     UVC_HOST_REQ_GET_CUR, (uint8_t *)&exposure_value2, 2);
        ESP_LOGI(TAG,
                 "UVC exposure: exposure_time_supported=true get4=%s value4=%" PRIu32
                 " us4=%" PRIu32 " get2=%s value2=%u us2=%u",
                 esp_err_to_name(error4), exposure_value4, exposure_value4 * 100U,
                 esp_err_to_name(error2), (unsigned)exposure_value2,
                 (unsigned)exposure_value2 * 100U);
    }
}

// 現在のストリームハンドルを返す。UI のオートフォーカス操作と排他する。
static uvc_host_stream_hdl_t current_stream(void) {
    uvc_host_stream_hdl_t stream = NULL;
    if (s_stream_lock == NULL ||
        xSemaphoreTake(s_stream_lock, portMAX_DELAY) != pdTRUE) {
        return NULL;
    }
    stream = s_stream;
    xSemaphoreGive(s_stream_lock);
    return stream;
}

// 5 秒以上フレームが届かないときに、USB ルートポートの電源を落として
// 実行中の URB を NO_DEVICE で完了させる。
//
// ESP32-P4 の USB ホストは、長時間の UVC 配信で isochronous チャネルが
// 通知なしに停止することがある (espressif/esp-usb #681)。この状態で
// uvc_host_stream_stop() や uvc_host_stream_close() を呼ぶと、制御転送が
// タイムアウトするまでブロックし、インターフェースも解放できない
// (espressif/esp-usb #633)。ルートポートの電源を先に落とすと、実行中の
// URB が NO_DEVICE で完了し、ストリームを閉じて再接続できる。
static void recover_stalled_stream(void) {
    ESP_LOGW(TAG, "no UVC frame for 5 seconds; power cycling the USB root port");
    // 電源が落ちていればデバイスは列挙されていない。列挙されたままなら
    // USB ホストのチャネルだけが停止していると判断できる。
    usb_host_lib_info_t host_info = {0};
    const esp_err_t info_error = usb_host_lib_info(&host_info);
    ESP_LOGI(TAG, "USB host info before recovery: devices=%d clients=%d suspended=%d error=%s",
             (int)host_info.num_devices, (int)host_info.num_clients,
             host_info.root_port_suspended ? 1 : 0, esp_err_to_name(info_error));
    esp_err_t error = usb_host_lib_set_root_port_power(false);
    if (error != ESP_OK) {
        ESP_LOGW(TAG, "usb_host_lib_set_root_port_power(false) failed: %s",
                 esp_err_to_name(error));
    }
    // ルートポートの停止で切断イベントが届き、UVC ドライバーがストリームを
    // 一時停止するまで待つ。ここで待たずに close すると、停止済みのポートへ
    // 制御転送を出してタイムアウトする。
    const TickType_t started = xTaskGetTickCount();
    while (!s_stream_error && (xTaskGetTickCount() - started) < pdMS_TO_TICKS(1000)) {
        vTaskDelay(pdMS_TO_TICKS(10));
    }
    close_stream(true);
    // カメラ側のファームウェアが停止している場合に備えて、USB Host の 5V も
    // 入れ直す。ルートポートの電源が落ちている間にカメラをリセットする。
    if (s_config.usb_host_power_cycle != NULL) {
        const esp_err_t power_error = s_config.usb_host_power_cycle();
        if (power_error != ESP_OK) {
            ESP_LOGW(TAG, "failed to power cycle the USB host 5V: %s",
                     esp_err_to_name(power_error));
        }
    }
    error = usb_host_lib_set_root_port_power(true);
    if (error != ESP_OK) {
        ESP_LOGW(TAG, "usb_host_lib_set_root_port_power(true) failed: %s",
                 esp_err_to_name(error));
    }
    ESP_LOGI(TAG, "USB root port power cycled");
}

static void camera_task(void *arg) {
    (void)arg;
    TickType_t last_frame_tick = 0;
    while (true) {
        uvc_host_stream_hdl_t stream = current_stream();
        if (stream == NULL) {
            uvc_host_stream_config_t config = {0};
            config.event_cb = stream_event_callback;
            config.frame_cb = frame_callback;
            config.usb.vid = UVC_HOST_ANY_VID;
            config.usb.pid = UVC_HOST_ANY_PID;
            config.usb.uvc_stream_index = 0;
            config.vs_format.h_res = s_config.width;
            config.vs_format.v_res = s_config.height;
            // 0 を指定するとカメラの既定のフレーム間隔になる。解像度と格式だけを固定し、
            // FPS はカメラに任せる。映像パイプラインは 20 fps で最新フレームを取り出す。
            config.vs_format.fps = 0.0f;
            config.vs_format.format = UVC_VS_FORMAT_MJPEG;
            config.advanced.number_of_frame_buffers = 3;
            config.advanced.frame_size = 0;
            config.advanced.frame_heap_caps = MALLOC_CAP_SPIRAM;
            config.advanced.number_of_urbs = 3;
            config.advanced.urb_size = 10 * 1024;

            // 前回の切断イベントの残りを消してから新しいストリームを開く。
            s_stream_error = false;
            uvc_host_stream_hdl_t new_stream = NULL;
            esp_err_t error = uvc_host_stream_open(&config, pdMS_TO_TICKS(2000), &new_stream);
            if (error != ESP_OK) {
                TickType_t now = xTaskGetTickCount();
                if (s_last_open_log_tick == 0 ||
                    (now - s_last_open_log_tick) >= pdMS_TO_TICKS(10000)) {
                    ESP_LOGW(TAG, "waiting for a UVC camera (%ux%u MJPEG): %s",
                             (unsigned)s_config.width, (unsigned)s_config.height,
                             esp_err_to_name(error));
                    s_last_open_log_tick = now;
                }
                vTaskDelay(pdMS_TO_TICKS(1000));
                continue;
            }

            error = uvc_host_stream_start(new_stream);
            if (error != ESP_OK) {
                ESP_LOGE(TAG, "uvc_host_stream_start failed: %s", esp_err_to_name(error));
                // 開始に失敗したストリームはハンドルを公開せず閉じる。
                uvc_host_stream_close(new_stream);
                vTaskDelay(pdMS_TO_TICKS(1000));
                continue;
            }
            if (s_stream_lock == NULL ||
                xSemaphoreTake(s_stream_lock, portMAX_DELAY) != pdTRUE) {
                uvc_host_stream_close(new_stream);
                vTaskDelay(pdMS_TO_TICKS(1000));
                continue;
            }
            s_stream = new_stream;
            xSemaphoreGive(s_stream_lock);
            s_connected = true;
            s_last_open_log_tick = 0;
            last_frame_tick = xTaskGetTickCount();
            ESP_LOGI(TAG, "UVC camera stream started: %ux%u MJPEG", (unsigned)s_config.width,
                     (unsigned)s_config.height);
            if (s_stream_error) {
                // 開始処理の途中で切断された場合は、ハンドルを片付けて閉じる。
                close_stream(true);
                continue;
            }
            log_focus_capabilities(new_stream);
            if (s_camera_terminal_id != 0) {
                log_exposure_controls(new_stream, s_camera_terminal_id);
            }
            continue;
        }

        uvc_host_frame_t *frame = NULL;
        if (xQueueReceive(s_frame_queue, &frame, pdMS_TO_TICKS(200)) != pdTRUE) {
            if (s_stream_error) {
                close_stream(true);
            } else if ((xTaskGetTickCount() - last_frame_tick) >= pdMS_TO_TICKS(5000)) {
                // カメラのファームウェアまたは USB ホストのチャネルが停止した
                // 場合は、ルートポートを電源断してからストリームを開き直す。
                recover_stalled_stream();
            }
            continue;
        }
        last_frame_tick = xTaskGetTickCount();
        if (s_stream_error) {
            uvc_host_frame_return(stream, frame);
            close_stream(true);
            continue;
        }
        decode_mjpeg_frame(frame);
        uvc_host_frame_return(stream, frame);
        if (s_stream_error) {
            close_stream(true);
        }
    }
}

esp_err_t esp_usb_cam_start(const esp_usb_cam_config_t *config) {
    if (config == NULL || config->width < 2 || config->height < 2 ||
        (config->width % 2) != 0 || (config->height % 2) != 0) {
        ESP_LOGE(TAG, "invalid USB camera size: %ux%u",
                 config != NULL ? (unsigned)config->width : 0U,
                 config != NULL ? (unsigned)config->height : 0U);
        return ESP_ERR_INVALID_ARG;
    }
    if (s_started) {
        return ESP_OK;
    }
    const uint64_t frame_bytes = (uint64_t)config->width * config->height * 3U / 2U;
    if (frame_bytes == 0 || frame_bytes > UINT32_MAX) {
        ESP_LOGE(TAG, "USB camera frame size is out of range: %ux%u",
                 (unsigned)config->width, (unsigned)config->height);
        return ESP_ERR_INVALID_ARG;
    }
    s_config = *config;
    s_frame_bytes = (uint32_t)frame_bytes;

    s_frame_queue = xQueueCreate(3, sizeof(uvc_host_frame_t *));
    s_latest_lock = xSemaphoreCreateMutex();
    s_frame_ready = xSemaphoreCreateBinary();
    s_stream_lock = xSemaphoreCreateMutex();
    if (s_frame_queue == NULL || s_latest_lock == NULL || s_frame_ready == NULL ||
        s_stream_lock == NULL) {
        ESP_LOGE(TAG, "failed to create the UVC camera synchronization objects");
        return ESP_ERR_NO_MEM;
    }

    // JPEG デコーダーの出力バッファーは 2D-DMA とキャッシュのアラインメント制約を
    // 満たす必要があるため、専用のアロケーターで PSRAM に確保する。
    jpeg_decode_memory_alloc_cfg_t memory_config = {0};
    memory_config.buffer_direction = JPEG_DEC_ALLOC_OUTPUT_BUFFER;
    size_t allocated_bytes = 0;
    s_decode_buffer =
        jpeg_alloc_decoder_mem(s_frame_bytes, &memory_config, &allocated_bytes);
    if (s_decode_buffer == NULL) {
        ESP_LOGE(TAG, "failed to allocate the JPEG decoder output buffer");
        return ESP_ERR_NO_MEM;
    }
    s_latest_buffer =
        jpeg_alloc_decoder_mem(s_frame_bytes, &memory_config, &allocated_bytes);
    if (s_latest_buffer == NULL) {
        ESP_LOGE(TAG, "failed to allocate the latest camera frame buffer");
        return ESP_ERR_NO_MEM;
    }
    s_buffer_bytes = (uint32_t)allocated_bytes;

    jpeg_decode_engine_cfg_t decoder_config = {0};
    decoder_config.timeout_ms = 200;
    esp_err_t error = jpeg_new_decoder_engine(&decoder_config, &s_jpeg_decoder);
    if (error != ESP_OK) {
        ESP_LOGE(TAG, "jpeg_new_decoder_engine failed: %s", esp_err_to_name(error));
        return error;
    }

    // USB Host ライブラリをインストールし、ライブラリのイベントを処理するタスクを起動する。
    usb_host_config_t host_config = {0};
    host_config.skip_phy_setup = false;
    host_config.intr_flags = ESP_INTR_FLAG_LOWMED;
    error = usb_host_install(&host_config);
    if (error != ESP_OK) {
        ESP_LOGE(TAG, "usb_host_install failed: %s", esp_err_to_name(error));
        return error;
    }
    // デバイス切断時は halt / flush の処理が深くなるため、USB ライブラリのタスクには
    // 余裕を持ったスタックを割り当てる。
    if (xTaskCreate(usb_library_task, "uvc_usb_lib", 8192, NULL, 12, &s_usb_task) != pdPASS) {
        ESP_LOGE(TAG, "failed to create the USB library task");
        return ESP_FAIL;
    }

    uvc_host_driver_config_t driver_config = {0};
    driver_config.driver_task_stack_size = 6 * 1024;
    driver_config.driver_task_priority = 13;
    driver_config.xCoreID = tskNO_AFFINITY;
    driver_config.create_background_task = true;
    driver_config.event_cb = uvc_driver_event_callback;
    error = uvc_host_install(&driver_config);
    if (error != ESP_OK) {
        ESP_LOGE(TAG, "uvc_host_install failed: %s", esp_err_to_name(error));
        return error;
    }

    // USB のデコード処理はコア 0 に置き、アプリの処理が動くコア 1 を空ける。
    if (xTaskCreatePinnedToCore(camera_task, "uvc_camera", 8192, NULL, 10, &s_camera_task, 0) !=
        pdPASS) {
        ESP_LOGE(TAG, "failed to create the UVC camera task");
        return ESP_FAIL;
    }

    s_started = true;
    ESP_LOGI(TAG, "USB host and UVC driver installed");
    return ESP_OK;
}

esp_err_t esp_usb_cam_wait_ready(uint32_t timeout_ms, esp_usb_cam_info_t *info) {
    if (!s_started) {
        return ESP_ERR_INVALID_STATE;
    }
    const TickType_t started = xTaskGetTickCount();
    while (!s_ready) {
        if ((xTaskGetTickCount() - started) >= pdMS_TO_TICKS(timeout_ms)) {
            return ESP_ERR_TIMEOUT;
        }
        vTaskDelay(pdMS_TO_TICKS(10));
    }
    if (info != NULL) {
        *info = s_info;
    }
    return ESP_OK;
}

bool esp_usb_cam_read_frame(uint8_t *out, uint32_t out_capacity, uint32_t timeout_ms,
                            uint32_t *out_len) {
    if (out == NULL || out_len == NULL || s_frame_ready == NULL || s_latest_lock == NULL) {
        return false;
    }
    if (xSemaphoreTake(s_frame_ready, pdMS_TO_TICKS(timeout_ms)) != pdTRUE) {
        return false;
    }
    if (xSemaphoreTake(s_latest_lock, portMAX_DELAY) != pdTRUE) {
        return false;
    }
    const bool ok = s_latest_len > 0 && s_latest_len <= out_capacity;
    if (ok) {
        memcpy(out, s_latest_buffer, s_latest_len);
        *out_len = s_latest_len;
    }
    xSemaphoreGive(s_latest_lock);
    return ok;
}

bool esp_usb_cam_is_connected(void) {
    return s_connected;
}

bool esp_usb_cam_autofocus_supported(void) {
    return s_focus_auto_supported;
}

esp_err_t esp_usb_cam_get_autofocus(bool *enabled) {
    if (enabled == NULL) {
        return ESP_ERR_INVALID_ARG;
    }
    if (!s_focus_auto_supported || !s_connected || s_stream_lock == NULL ||
        xSemaphoreTake(s_stream_lock, portMAX_DELAY) != pdTRUE) {
        return ESP_ERR_INVALID_STATE;
    }
    uvc_host_stream_hdl_t stream = s_stream;
    if (stream == NULL) {
        xSemaphoreGive(s_stream_lock);
        return ESP_ERR_INVALID_STATE;
    }
    uint8_t value = 0;
    esp_err_t error = uvc_host_stream_unit_ctrl(
        stream, s_camera_terminal_id, 0x08, UVC_HOST_REQ_GET_CUR, &value, 1);
    xSemaphoreGive(s_stream_lock);
    if (error == ESP_OK) {
        *enabled = value != 0;
    }
    return error;
}

esp_err_t esp_usb_cam_set_autofocus(bool enabled) {
    if (!s_focus_auto_supported || !s_connected || s_stream_lock == NULL ||
        xSemaphoreTake(s_stream_lock, portMAX_DELAY) != pdTRUE) {
        return ESP_ERR_INVALID_STATE;
    }
    uvc_host_stream_hdl_t stream = s_stream;
    if (stream == NULL) {
        xSemaphoreGive(s_stream_lock);
        return ESP_ERR_INVALID_STATE;
    }
    uint8_t value = enabled ? 1 : 0;
    esp_err_t error = uvc_host_stream_unit_ctrl(
        stream, s_camera_terminal_id, 0x08, UVC_HOST_REQ_SET_CUR, &value, 1);
    xSemaphoreGive(s_stream_lock);
    return error;
}
