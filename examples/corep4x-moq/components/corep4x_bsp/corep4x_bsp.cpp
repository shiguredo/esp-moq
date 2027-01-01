// M5Stack CoreP4X のボード初期化。
//
// M5IOE1 と M5PM1 の C++ クラスを Rust から直接扱わずに済むよう、ここに C API を
// 用意する。ST7102 の初期化コマンドは M5Stack の CoreP4X 用ファームウェアと同じ表を使う。

#include "corep4x_bsp.h"

#include <cstring>

#include "M5IOE1.h"
#include "M5PM1.h"
#include "driver/i2c_master.h"
#include "esp_check.h"
#include "esp_ldo_regulator.h"
#include "esp_lcd_mipi_dsi.h"
#include "esp_lcd_panel_io.h"
#include "esp_lcd_panel_ops.h"
#include "esp_lcd_st7102.h"
#include "esp_lcd_touch.h"
#include "esp_lcd_touch_cst3xx.h"
#include "esp_lvgl_port.h"
#include "esp_log.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "lvgl.h"

namespace {

constexpr char TAG[] = "corep4x_bsp";

// CoreP4X のシステム I2C (M5IOE1 / M5PM1 / ES8311 / ES7210 / CST3530 が接続される)
constexpr gpio_num_t I2C_SDA = GPIO_NUM_11;
constexpr gpio_num_t I2C_SCL = GPIO_NUM_9;
// M5IOE1 の I2C アドレスは CoreP4X では 0x4F
constexpr uint8_t IOE1_ADDR = M5IOE1_DEFAULT_ADDR_2;

// IO エキスパンダーに接続されている電源とリセットのピン (M5IOE1 の番号)
constexpr uint8_t PIN_LCD_BL = M5IOE1_PIN_9;       // G9 / PWM1
constexpr uint8_t PIN_LCD_PWR = M5IOE1_PIN_10;     // G10
constexpr uint8_t PIN_LCD_RST = M5IOE1_PIN_11;     // G11
constexpr uint8_t PIN_TOUCH_RST = M5IOE1_PIN_8;    // G8
constexpr uint8_t PIN_AUDIO_PWR = M5IOE1_PIN_1;    // G1
constexpr uint8_t PIN_PA_EN = M5IOE1_PIN_3;        // G3
constexpr uint8_t PIN_L3B_EN = M5IOE1_PIN_12;      // G12
constexpr uint8_t PIN_USBA_PWR = M5IOE1_PIN_2;     // G2 USB-A Host 5V
constexpr uint8_t PIN_P4USBC_PWR = M5IOE1_PIN_4;   // G4 USB-C Device 5V

constexpr uint32_t LCD_PWM_FREQUENCY_HZ = 50000;

// CoreP4X の ST7102 液晶に必要な初期化コマンド。
// M5Stack の CoreP4X 用ファームウェア (M5CoreP4X-UserDemo) の表と同じ内容。
const st7102_lcd_init_cmd_t ST7102_INIT_COMMANDS[] = {
    {.cmd = 0x99, .data = (uint8_t[]){0x71, 0x02, 0xA2}, .data_bytes = 3, .delay_ms = 0},
    {.cmd = 0x99, .data = (uint8_t[]){0x71, 0x02, 0xA3}, .data_bytes = 3, .delay_ms = 0},
    {.cmd = 0x99, .data = (uint8_t[]){0x71, 0x02, 0xA4}, .data_bytes = 3, .delay_ms = 0},
    {.cmd = 0x78, .data = (uint8_t[]){0x21}, .data_bytes = 1, .delay_ms = 0},
    {.cmd = 0x79, .data = (uint8_t[]){0xCF}, .data_bytes = 1, .delay_ms = 0},
    {.cmd = 0xB0, .data = (uint8_t[]){0x22, 0x43, 0x1E, 0x43, 0x2F, 0x57, 0x57}, .data_bytes = 7, .delay_ms = 0},
    {.cmd = 0xB7, .data = (uint8_t[]){0x7D, 0x7D}, .data_bytes = 2, .delay_ms = 0},
    {.cmd = 0xBF, .data = (uint8_t[]){0x7A, 0x7A}, .data_bytes = 2, .delay_ms = 0},
    {.cmd = 0xC8,
     .data = (uint8_t[]){0x00, 0x00, 0x13, 0x23, 0x3E, 0x00, 0x6A, 0x03, 0xB0, 0x06, 0x11, 0x0F, 0x07,
                         0x85, 0x03, 0x21, 0xD5, 0x01, 0x18, 0x00, 0x22, 0x56, 0x0F, 0x98, 0x0A, 0x32,
                         0xF8, 0x0D, 0x48, 0x0F, 0xF3, 0x80, 0x0F, 0xAC, 0xC1, 0x03, 0xC4},
     .data_bytes = 37,
     .delay_ms = 0},
    {.cmd = 0xC9,
     .data = (uint8_t[]){0x00, 0x00, 0x13, 0x23, 0x3E, 0x00, 0x6A, 0x03, 0xB0, 0x06, 0x11, 0x0F, 0x07,
                         0x85, 0x03, 0x21, 0xD5, 0x01, 0x18, 0x00, 0x22, 0x56, 0x0F, 0x98, 0x0A, 0x32,
                         0xF8, 0x0D, 0x48, 0x0F, 0xF3, 0x80, 0x0F, 0xAC, 0xC1, 0x03, 0xC4},
     .data_bytes = 37,
     .delay_ms = 0},
    {.cmd = 0xD7, .data = (uint8_t[]){0x10, 0x0C, 0x02, 0x19, 0x40, 0x40}, .data_bytes = 6, .delay_ms = 0},
    {.cmd = 0xA3,
     .data = (uint8_t[]){0x40, 0x03, 0x80, 0xCF, 0x44, 0x00, 0x00, 0x00, 0x02, 0x05, 0x6F,
                         0x6F, 0x00, 0x1A, 0x00, 0x45, 0x05, 0x00, 0x00, 0x00, 0x00, 0x46,
                         0x00, 0x00, 0x02, 0x20, 0x52, 0x00, 0x05, 0x00, 0x00, 0xFF},
     .data_bytes = 32,
     .delay_ms = 0},
    {.cmd = 0xA6,
     .data = (uint8_t[]){0x02, 0x00, 0x24, 0x55, 0x35, 0x00, 0x38, 0x00, 0x97, 0x97, 0x00, 0x24, 0x55, 0x36, 0x00,
                         0x37, 0x00, 0x97, 0x97, 0x02, 0xAC, 0x51, 0x3A, 0x00, 0x00, 0x00, 0x97, 0x97, 0x00, 0xAC,
                         0x21, 0x00, 0x0B, 0x00, 0x00, 0x97, 0x97, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x00},
     .data_bytes = 44,
     .delay_ms = 0},
    {.cmd = 0xA7,
     .data = (uint8_t[]){0x19, 0x19, 0x00, 0x64, 0x40, 0x07, 0x16, 0x40, 0x00, 0x04, 0x03, 0x97,
                         0x97, 0x00, 0x64, 0x40, 0x25, 0x34, 0x00, 0x00, 0x02, 0x01, 0x97, 0x97,
                         0x00, 0x64, 0x40, 0x4B, 0x5A, 0x00, 0x00, 0x02, 0x01, 0x97, 0x97, 0x00,
                         0x24, 0x40, 0x69, 0x78, 0x00, 0x00, 0x00, 0x00, 0x97, 0x97, 0x00, 0x44},
     .data_bytes = 48,
     .delay_ms = 0},
    {.cmd = 0xAC,
     .data = (uint8_t[]){0x11, 0x08, 0x13, 0x0A, 0x18, 0x1A, 0x1B, 0x00, 0x06, 0x03, 0x19, 0x1B, 0x1B,
                         0x1B, 0x18, 0x1B, 0x10, 0x09, 0x12, 0x0B, 0x18, 0x1A, 0x1B, 0x02, 0x06, 0x01,
                         0x19, 0x1B, 0x1B, 0x1B, 0x18, 0x1B, 0xFF, 0x67, 0xFF, 0x67, 0x00},
     .data_bytes = 37,
     .delay_ms = 0},
    {.cmd = 0xAD, .data = (uint8_t[]){0xCC, 0x40, 0x46, 0x11, 0x04, 0x6F, 0x6F}, .data_bytes = 7, .delay_ms = 0},
    {.cmd = 0xE8,
     .data = (uint8_t[]){0x30, 0x07, 0x00, 0xB3, 0xB3, 0x9C, 0x00, 0xE2, 0x04, 0x00, 0x00, 0x00, 0x00, 0xEF},
     .data_bytes = 14,
     .delay_ms = 0},
    {.cmd = 0x75, .data = (uint8_t[]){0x03, 0x04}, .data_bytes = 2, .delay_ms = 0},
    {.cmd = 0xE7,
     .data = (uint8_t[]){0x8B, 0x3C, 0x00, 0x0C, 0xF0, 0x5D, 0x00, 0x5D, 0x00, 0x5D, 0x00,
                         0x5D, 0x00, 0xFF, 0x00, 0x08, 0x7B, 0x00, 0x00, 0xC8, 0x6A, 0x5A,
                         0x08, 0x1A, 0x3C, 0x00, 0x71, 0x01, 0x8C, 0x01, 0x7F, 0xF0, 0x22},
     .data_bytes = 33,
     .delay_ms = 0},
    {.cmd = 0xE9,
     .data = (uint8_t[]){0x3C, 0x7F, 0x08, 0x07, 0x1A, 0x7A, 0x22, 0x1A, 0x33},
     .data_bytes = 9,
     .delay_ms = 0},
    {.cmd = 0x11, .data = nullptr, .data_bytes = 0, .delay_ms = 120},
    {.cmd = 0x36, .data = (uint8_t[]){0b11}, .data_bytes = 1, .delay_ms = 0},
    {.cmd = 0x29, .data = nullptr, .data_bytes = 0, .delay_ms = 20},
    {.cmd = 0x35, .data = (uint8_t[]){0x00}, .data_bytes = 1, .delay_ms = 0},
    {.cmd = 0x29, .data = nullptr, .data_bytes = 0, .delay_ms = 0},
};

i2c_master_bus_handle_t s_i2c_bus = nullptr;
M5IOE1 s_ioe;
M5PM1 s_pm1;
bool s_ioe_ready = false;
esp_lcd_touch_handle_t s_touch = nullptr;
// CST3530 ドライバーの読み出し関数を LVGL タスクから呼ぶ前に退避しておく。
// esp_lvgl_port は読み出しエラーで abort するため、エラー時はタッチ無しとして扱う。
esp_err_t (*s_touch_read_data)(esp_lcd_touch_handle_t) = nullptr;
lv_display_t *s_display = nullptr;

esp_err_t check_ioe(m5ioe1_err_t error, const char *operation) {
    if (error == M5IOE1_OK) {
        return ESP_OK;
    }
    ESP_LOGE(TAG, "%s failed: %d", operation, static_cast<int>(error));
    return ESP_FAIL;
}

esp_err_t set_ioe_output(uint8_t pin, uint8_t level, uint8_t drive_mode) {
    s_ioe.pinMode(pin, OUTPUT);
    esp_err_t error = check_ioe(s_ioe.setDriveMode(pin, drive_mode), "M5IOE1 setDriveMode");
    if (error != ESP_OK) {
        return error;
    }
    s_ioe.digitalWrite(pin, level);
    return ESP_OK;
}

esp_err_t init_i2c() {
    if (s_i2c_bus != nullptr) {
        return ESP_OK;
    }

    i2c_master_bus_config_t config = {};
    config.i2c_port = I2C_NUM_0;
    config.sda_io_num = I2C_SDA;
    config.scl_io_num = I2C_SCL;
    config.clk_source = I2C_CLK_SRC_DEFAULT;
    config.glitch_ignore_cnt = 7;
    config.intr_priority = 0;
    config.trans_queue_depth = 0;
    config.flags.enable_internal_pullup = true;

    esp_err_t error = i2c_new_master_bus(&config, &s_i2c_bus);
    if (error != ESP_OK) {
        ESP_LOGE(TAG, "i2c_new_master_bus failed: %s", esp_err_to_name(error));
        return error;
    }
    ESP_LOGI(TAG, "internal I2C initialized: port=I2C_NUM_0 sda=GPIO11 scl=GPIO9");
    return ESP_OK;
}

esp_err_t init_power_rails() {
    // LCD とタッチのリセット線は開ドレインで駆動する。外部から引かれる前に
    // 出力を HIGH にしておき、リセットが誤って掛からないようにする。
    esp_err_t error = set_ioe_output(PIN_LCD_RST, HIGH, M5IOE1_DRIVE_OPENDRAIN);
    if (error != ESP_OK) {
        return error;
    }
    error = set_ioe_output(PIN_TOUCH_RST, HIGH, M5IOE1_DRIVE_OPENDRAIN);
    if (error != ESP_OK) {
        return error;
    }

    // L3B は Ethernet・IMU・赤外線・M5-Bus に電源を供給する共有レール。
    error = set_ioe_output(PIN_L3B_EN, HIGH, M5IOE1_DRIVE_PUSHPULL);
    if (error != ESP_OK) {
        return error;
    }
    vTaskDelay(pdMS_TO_TICKS(50));

    // PM1 を初期化して充電を有効にする。PM1 は 0x6E に接続されている。
    m5pm1_err_t pm_error = s_pm1.begin(s_i2c_bus, M5PM1_DEFAULT_ADDR, M5PM1_I2C_FREQ_100K);
    if (pm_error != M5PM1_OK) {
        ESP_LOGE(TAG, "M5PM1 begin failed: %d", static_cast<int>(pm_error));
        return ESP_FAIL;
    }
    pm_error = s_pm1.setChargeEnable(true);
    if (pm_error != M5PM1_OK) {
        ESP_LOGW(TAG, "M5PM1 setChargeEnable failed: %d", static_cast<int>(pm_error));
    }
    pm_error = s_pm1.setBoostEnable(true);
    if (pm_error != M5PM1_OK) {
        ESP_LOGW(TAG, "M5PM1 setBoostEnable failed: %d", static_cast<int>(pm_error));
    }
    ESP_LOGI(TAG, "M5PM1 initialized");

    // USB カメラを接続する USB-A Host の 5V を供給する。USB-C Device 側の
    // 電源も有効にして、どちらのポートに接続してもカメラが動くようにする。
    error = set_ioe_output(PIN_USBA_PWR, HIGH, M5IOE1_DRIVE_PUSHPULL);
    if (error != ESP_OK) {
        return error;
    }
    error = set_ioe_output(PIN_P4USBC_PWR, HIGH, M5IOE1_DRIVE_PUSHPULL);
    if (error != ESP_OK) {
        return error;
    }

    // 液晶に電源を入れ、リセットパルスを送る。リセット解除後は内部回路の安定を待つ。
    error = set_ioe_output(PIN_LCD_PWR, HIGH, M5IOE1_DRIVE_PUSHPULL);
    if (error != ESP_OK) {
        return error;
    }
    vTaskDelay(pdMS_TO_TICKS(10));
    s_ioe.digitalWrite(PIN_LCD_RST, LOW);
    vTaskDelay(pdMS_TO_TICKS(100));
    s_ioe.digitalWrite(PIN_LCD_RST, HIGH);
    vTaskDelay(pdMS_TO_TICKS(120));

    // タッチコントローラーも同じ手順でリセットする。
    s_ioe.digitalWrite(PIN_TOUCH_RST, LOW);
    vTaskDelay(pdMS_TO_TICKS(100));
    s_ioe.digitalWrite(PIN_TOUCH_RST, HIGH);
    vTaskDelay(pdMS_TO_TICKS(10));

    // バックライトは最初は消しておく。UI を描き終えてから点灯する。
    error = set_ioe_output(PIN_LCD_BL, HIGH, M5IOE1_DRIVE_PUSHPULL);
    if (error != ESP_OK) {
        return error;
    }
    error = check_ioe(s_ioe.setPwmFrequency(LCD_PWM_FREQUENCY_HZ), "M5IOE1 setPwmFrequency");
    if (error != ESP_OK) {
        return error;
    }
    error = check_ioe(s_ioe.setPwmDuty(M5IOE1_PWM_CH1, 0, false, false), "M5IOE1 setPwmDuty");
    if (error != ESP_OK) {
        return error;
    }
    return ESP_OK;
}

esp_err_t init_bus_power() {
    esp_err_t error = init_i2c();
    if (error != ESP_OK) {
        return error;
    }
    if (s_ioe_ready) {
        return ESP_OK;
    }

    // M5IOE1 は CoreP4X では 0x4F。ポーリングや割り込みは使わないので disabled にする。
    error = check_ioe(
        s_ioe.begin(s_i2c_bus, IOE1_ADDR, M5IOE1_I2C_FREQ_400K, M5IOE1_INT_MODE_DISABLED),
        "M5IOE1 begin");
    if (error != ESP_OK) {
        return error;
    }
    s_ioe_ready = true;
    ESP_LOGI(TAG, "M5IOE1 initialized: address=0x%02X", IOE1_ADDR);

    error = init_power_rails();
    if (error != ESP_OK) {
        return error;
    }
    ESP_LOGI(TAG, "CoreP4X power rails initialized");
    return ESP_OK;
}

// CST3530 の読み出し失敗を LVGL タスクへ伝播させない。
// esp_lvgl_port は読み出しエラーで abort するため、失敗時はタッチ点数 0 として返す。
esp_err_t touch_read_data_for_lvgl(esp_lcd_touch_handle_t touch) {
    if (s_touch_read_data == nullptr) {
        return ESP_ERR_INVALID_STATE;
    }
    esp_err_t error = s_touch_read_data(touch);
    if (error != ESP_OK) {
        portENTER_CRITICAL(&touch->data.lock);
        touch->data.points = 0;
        portEXIT_CRITICAL(&touch->data.lock);
    }
    return ESP_OK;
}

esp_err_t init_lvgl_display(lv_display_t **out_display) {
    // MIPI-DSI PHY の電源は内部 LDO のチャンネル 3 (2.5 V) から供給する。
    esp_ldo_channel_handle_t ldo_channel = nullptr;
    esp_ldo_channel_config_t ldo_config = {};
    ldo_config.chan_id = 3;
    ldo_config.voltage_mv = 2500;
    ESP_RETURN_ON_ERROR(esp_ldo_acquire_channel(&ldo_config, &ldo_channel), TAG,
                        "MIPI-DSI PHY LDO acquire failed");

    esp_lcd_dsi_bus_handle_t dsi_bus = nullptr;
    esp_lcd_dsi_bus_config_t bus_config = {};
    bus_config.bus_id = 0;
    bus_config.num_data_lanes = 2;
    bus_config.phy_clk_src = MIPI_DSI_PHY_PLLREF_CLK_SRC_DEFAULT;
    bus_config.lane_bit_rate_mbps = 700;
    ESP_RETURN_ON_ERROR(esp_lcd_new_dsi_bus(&bus_config, &dsi_bus), TAG,
                        "esp_lcd_new_dsi_bus failed");

    esp_lcd_panel_io_handle_t dbi_io = nullptr;
    esp_lcd_dbi_io_config_t dbi_config = {};
    dbi_config.virtual_channel = 0;
    dbi_config.lcd_cmd_bits = 8;
    dbi_config.lcd_param_bits = 8;
    ESP_RETURN_ON_ERROR(esp_lcd_new_panel_io_dbi(dsi_bus, &dbi_config, &dbi_io), TAG,
                        "esp_lcd_new_panel_io_dbi failed");

    esp_lcd_dpi_panel_config_t dpi_config = {};
    dpi_config.virtual_channel = 0;
    dpi_config.dpi_clk_src = MIPI_DSI_DPI_CLK_SRC_DEFAULT;
    dpi_config.dpi_clock_freq_mhz = 24;
    dpi_config.in_color_format = LCD_COLOR_FMT_RGB565;
    dpi_config.out_color_format = LCD_COLOR_FMT_RGB565;
    dpi_config.num_fbs = 2;
    dpi_config.video_timing.h_size = 480;
    dpi_config.video_timing.v_size = 480;
    dpi_config.video_timing.hsync_pulse_width = 2;
    dpi_config.video_timing.hsync_back_porch = 40;
    dpi_config.video_timing.hsync_front_porch = 40;
    dpi_config.video_timing.vsync_pulse_width = 4;
    dpi_config.video_timing.vsync_back_porch = 8;
    dpi_config.video_timing.vsync_front_porch = 200;

    st7102_vendor_config_t vendor_config = {};
    vendor_config.init_cmds = ST7102_INIT_COMMANDS;
    vendor_config.init_cmds_size =
        sizeof(ST7102_INIT_COMMANDS) / sizeof(ST7102_INIT_COMMANDS[0]);
    vendor_config.mipi_config.dsi_bus = dsi_bus;
    vendor_config.mipi_config.dpi_config = &dpi_config;
    vendor_config.flags.use_mipi_interface = 1;

    esp_lcd_panel_dev_config_t panel_config = {};
    panel_config.reset_gpio_num = GPIO_NUM_NC;
    panel_config.rgb_ele_order = LCD_RGB_ELEMENT_ORDER_RGB;
    panel_config.bits_per_pixel = 16;
    panel_config.vendor_config = &vendor_config;

    esp_lcd_panel_handle_t panel = nullptr;
    ESP_RETURN_ON_ERROR(esp_lcd_new_panel_st7102(dbi_io, &panel_config, &panel), TAG,
                        "esp_lcd_new_panel_st7102 failed");
    ESP_RETURN_ON_ERROR(esp_lcd_panel_reset(panel), TAG, "LCD panel reset failed");
    ESP_RETURN_ON_ERROR(esp_lcd_panel_init(panel), TAG, "LCD panel init failed");
    ESP_RETURN_ON_ERROR(esp_lcd_panel_disp_on_off(panel, true), TAG,
                        "LCD panel display on failed");

    // LVGL のタスクは音声エンコーダーや MOQT セッションより低い優先度にする。
    // スタックは PSRAM に置き、内部 SRAM を空ける。
    lvgl_port_cfg_t lvgl_config = {};
    lvgl_config.task_priority = 4;
    lvgl_config.task_stack = 12288;
    lvgl_config.task_affinity = 1;
    lvgl_config.task_max_sleep_ms = 500;
    lvgl_config.task_stack_caps = MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT;
    lvgl_config.timer_period_ms = 10;
    ESP_RETURN_ON_ERROR(lvgl_port_init(&lvgl_config), TAG, "lvgl_port_init failed");

    lvgl_port_display_cfg_t display_config = {};
    display_config.panel_handle = panel;
    display_config.buffer_size = 480 * 480;
    display_config.double_buffer = true;
    display_config.hres = 480;
    display_config.vres = 480;
    display_config.monochrome = false;
    display_config.color_format = LV_COLOR_FORMAT_RGB565;
    display_config.flags.buff_dma = 1;
    display_config.flags.buff_spiram = 1;
    display_config.flags.sw_rotate = 1;
    display_config.flags.swap_bytes = 0;
    display_config.flags.full_refresh = 0;
    display_config.flags.direct_mode = 0;

    lvgl_port_display_dsi_cfg_t dsi_config = {};
    dsi_config.flags.avoid_tearing = 0;

    lv_display_t *display = lvgl_port_add_disp_dsi(&display_config, &dsi_config);
    if (display == nullptr) {
        ESP_LOGE(TAG, "lvgl_port_add_disp_dsi failed");
        return ESP_FAIL;
    }
    ESP_LOGI(TAG, "ST7102 display initialized: 480x480 RGB565");

    // CST3530 はシステム I2C (I2C_NUM_0) の 0x58。ドライバーはパネル IO 経由で読み書きする。
    esp_lcd_panel_io_handle_t touch_io = nullptr;
    esp_lcd_panel_io_i2c_config_t touch_io_config = {};
    touch_io_config.dev_addr = ESP_LCD_TOUCH_IO_I2C_CST3XX_ADDRESS;
    touch_io_config.scl_speed_hz = 100000;
    touch_io_config.control_phase_bytes = 1;
    touch_io_config.dc_bit_offset = 0;
    touch_io_config.lcd_cmd_bits = 8;
    touch_io_config.flags.disable_control_phase = 1;
    ESP_RETURN_ON_ERROR(esp_lcd_new_panel_io_i2c(s_i2c_bus, &touch_io_config, &touch_io), TAG,
                        "esp_lcd_new_panel_io_i2c failed for the touch panel");

    esp_lcd_touch_config_t touch_config = {};
    touch_config.x_max = 480;
    touch_config.y_max = 480;
    touch_config.rst_gpio_num = GPIO_NUM_NC;
    touch_config.int_gpio_num = GPIO_NUM_1;
    touch_config.levels.reset = 0;
    touch_config.levels.interrupt = 0;
    touch_config.flags.swap_xy = 0;
    // 液晶を 180 度回転して使うため、タッチの座標も X / Y を反転する。
    touch_config.flags.mirror_x = 1;
    touch_config.flags.mirror_y = 1;
    touch_config.driver_data = s_i2c_bus;

    ESP_RETURN_ON_ERROR(esp_lcd_touch_new_i2c_cst3xx(touch_io, &touch_config, &s_touch), TAG,
                        "esp_lcd_touch_new_i2c_cst3xx failed");
    s_touch_read_data = s_touch->read_data;
    s_touch->read_data = touch_read_data_for_lvgl;

    lvgl_port_touch_cfg_t touch_port_config = {};
    touch_port_config.disp = display;
    touch_port_config.handle = s_touch;
    touch_port_config.scale.x = 1.0f;
    touch_port_config.scale.y = 1.0f;
    if (lvgl_port_add_touch(&touch_port_config) == nullptr) {
        ESP_LOGE(TAG, "lvgl_port_add_touch failed");
        return ESP_FAIL;
    }

    // CoreP4X は液晶が上下逆に実装されているため、LVGL の表示を 180 度回転する。
    if (!lvgl_port_lock(0)) {
        ESP_LOGE(TAG, "lvgl_port_lock failed while rotating the display");
        return ESP_FAIL;
    }
    lv_display_set_rotation(display, LV_DISPLAY_ROTATION_180);
    lvgl_port_unlock();

    *out_display = display;
    ESP_LOGI(TAG, "CST3XX touch initialized: 480x480");
    return ESP_OK;
}

}  // namespace

extern "C" {

esp_err_t corep4x_bsp_init(void) {
    esp_err_t error = init_bus_power();
    if (error != ESP_OK) {
        return error;
    }
    ESP_LOGI(TAG, "CoreP4X board initialized");
    return ESP_OK;
}

void *corep4x_bsp_i2c_handle(void) {
    return s_i2c_bus;
}

esp_err_t corep4x_bsp_audio_power_on(void) {
    if (!s_ioe_ready) {
        return ESP_ERR_INVALID_STATE;
    }
    // スピーカーアンプは今回使わないので OFF のままにする。
    esp_err_t error = set_ioe_output(PIN_PA_EN, LOW, M5IOE1_DRIVE_PUSHPULL);
    if (error != ESP_OK) {
        return error;
    }
    error = set_ioe_output(PIN_AUDIO_PWR, HIGH, M5IOE1_DRIVE_PUSHPULL);
    if (error != ESP_OK) {
        return error;
    }
    vTaskDelay(pdMS_TO_TICKS(20));
    ESP_LOGI(TAG, "audio power enabled");
    return ESP_OK;
}

esp_err_t corep4x_bsp_usb_host_power_cycle(void) {
    if (!s_ioe_ready) {
        return ESP_ERR_INVALID_STATE;
    }
    // USB-A と USB-C Host の 5V を落とし、カメラのファームウェアもリセットする。
    esp_err_t error = set_ioe_output(PIN_USBA_PWR, LOW, M5IOE1_DRIVE_PUSHPULL);
    if (error != ESP_OK) {
        return error;
    }
    error = set_ioe_output(PIN_P4USBC_PWR, LOW, M5IOE1_DRIVE_PUSHPULL);
    if (error != ESP_OK) {
        return error;
    }
    vTaskDelay(pdMS_TO_TICKS(200));
    error = set_ioe_output(PIN_USBA_PWR, HIGH, M5IOE1_DRIVE_PUSHPULL);
    if (error != ESP_OK) {
        return error;
    }
    error = set_ioe_output(PIN_P4USBC_PWR, HIGH, M5IOE1_DRIVE_PUSHPULL);
    if (error != ESP_OK) {
        return error;
    }
    ESP_LOGI(TAG, "USB host 5V power cycled");
    return ESP_OK;
}

esp_err_t corep4x_bsp_display_start(void **display) {
    if (display == nullptr) {
        return ESP_ERR_INVALID_ARG;
    }
    if (!s_ioe_ready) {
        return ESP_ERR_INVALID_STATE;
    }
    if (s_display != nullptr) {
        *display = s_display;
        return ESP_OK;
    }
    lv_display_t *started = nullptr;
    esp_err_t error = init_lvgl_display(&started);
    if (error != ESP_OK) {
        return error;
    }
    s_display = started;
    *display = s_display;
    return ESP_OK;
}

bool corep4x_bsp_display_lock(uint32_t timeout_ms) {
    return lvgl_port_lock(timeout_ms);
}

void corep4x_bsp_display_unlock(void) {
    lvgl_port_unlock();
}

esp_err_t corep4x_bsp_backlight_set(uint8_t percent) {
    if (!s_ioe_ready) {
        return ESP_ERR_INVALID_STATE;
    }
    if (percent > 100) {
        percent = 100;
    }
    esp_err_t error = check_ioe(s_ioe.setPwmFrequency(LCD_PWM_FREQUENCY_HZ),
                                "M5IOE1 setPwmFrequency");
    if (error != ESP_OK) {
        return error;
    }
    error = check_ioe(s_ioe.setPwmDuty(M5IOE1_PWM_CH1, percent, false, percent > 0),
                      "M5IOE1 setPwmDuty");
    if (error != ESP_OK) {
        return error;
    }
    error = check_ioe(s_ioe.setDriveMode(PIN_LCD_BL, M5IOE1_DRIVE_PUSHPULL),
                      "M5IOE1 setDriveMode");
    if (error != ESP_OK) {
        return error;
    }
    ESP_LOGI(TAG, "LCD backlight set to %u%%", static_cast<unsigned>(percent));
    return ESP_OK;
}

}  // extern "C"
