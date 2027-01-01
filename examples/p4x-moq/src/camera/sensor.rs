//! カメラの電源・クロック・I2C・esp_video の初期化
//!
//! ESP32-P4X-Function-EV-Board のカメラ (SC2336) は、ボード側で XCLK と電源が
//! 用意される。P4X の BSP でもカメラの XCLK とリセットは GPIO に接続されていない
//! (`BSP_CAMERA_GPIO_XCLK` / `BSP_CAMERA_RST` は `GPIO_NUM_NC`) ため、このアプリでは
//! XCLK の生成もリセットの制御も行わない。SCCB は表示・タッチ・オーディオと共有する
//! BSP の I2C バスを使う。

use esp_idf_svc::sys;
use esp_video::init::{CsiConfig, init_csi};

use super::esp_err_name;

/// SCCB に使う I2C バスを用意する
///
/// 表示・タッチ・オーディオコーデックと同じバスを共有するため、BSP が管理する
/// バスハンドルを返す。すでに BSP が初期化済みなら、そのハンドルを再利用する。
pub(super) fn acquire_i2c_bus() -> Result<sys::i2c_master_bus_handle_t, String> {
    let err = unsafe { sys::bsp_p4x::bsp_i2c_init() };
    if err != sys::ESP_OK {
        return Err(format!("bsp_i2c_init failed: {}", esp_err_name(err)));
    }
    let bus = unsafe { sys::bsp_p4x::bsp_i2c_get_handle() };
    if bus.is_null() {
        return Err("bsp_i2c_get_handle returned null".to_owned());
    }
    log::info!("camera SCCB uses the BSP I2C bus");
    // BSP の bindgen モジュールと esp-idf-svc の sys モジュールは別々に生成された
    // 不透明型を持つため、同じ実体を指すハンドルとして読み替える。
    Ok(bus as sys::i2c_master_bus_handle_t)
}

/// MIPI-CSI カメラと ISP を初期化する
pub(super) fn init_video(i2c_bus: sys::i2c_master_bus_handle_t) -> Result<(), String> {
    // P4X では VDD_MIPI_DPHY が LDO_VO3 (2.5V) につながっている。表示を初期化しない
    // 単独のカメラアプリでは、esp_video にこの LDO を取得させる必要がある。
    let config = CsiConfig {
        i2c_handle: i2c_bus,
        sccb_frequency: 400_000,
        reset_pin: sys::gpio_num_t_GPIO_NUM_NC,
        pwdn_pin: sys::gpio_num_t_GPIO_NUM_NC,
        init_ldo: true,
    };
    init_csi(&config).map_err(|error| error.to_string())
}
