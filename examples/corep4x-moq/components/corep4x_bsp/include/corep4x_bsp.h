#pragma once

// M5Stack CoreP4X のボード初期化を Rust から呼び出すための C API。
//
// M5IOE1 (IO エキスパンダ) と M5PM1 (電源管理) の C++ クラスをこのコンポーネントの
// 中に閉じ込め、Rust 側からは C の関数だけを呼べるようにしている。

#include <stdbool.h>
#include <stdint.h>

#include "esp_err.h"

#ifdef __cplusplus
extern "C" {
#endif

// 内部 I2C バスと M5IOE1 / M5PM1 を初期化し、液晶・タッチ・Ethernet に必要な電源を入れる。
esp_err_t corep4x_bsp_init(void);

// 初期化済みの内部 I2C マスターバスのハンドルを返す。未初期化なら NULL を返す。
void *corep4x_bsp_i2c_handle(void);

// 音声チップ (ES8311 / ES7210) の電源を入れる。何度呼んでも同じ結果になる。
esp_err_t corep4x_bsp_audio_power_on(void);

// USB-A と USB-C Host の 5V 出力を落として入れ直し、接続された USB デバイスを
// リセットする。USB カメラが応答しなくなったときの復旧に使う。
esp_err_t corep4x_bsp_usb_host_power_cycle(void);

// ST7102 の MIPI-DSI 液晶と CST3530 タッチを初期化し、LVGL のディスプレイとして登録する。
// 成功したら LVGL の lv_display_t* を *display に格納する。
esp_err_t corep4x_bsp_display_start(void **display);

// LVGL のロックを取得する。timeout_ms 以内に取得できなければ false を返す。
bool corep4x_bsp_display_lock(uint32_t timeout_ms);

// LVGL のロックを解放する。
void corep4x_bsp_display_unlock(void);

// 液晶のバックライトの明るさを 0〜100% で設定する。0% のときは出力を止める。
esp_err_t corep4x_bsp_backlight_set(uint8_t percent);

#ifdef __cplusplus
}
#endif
