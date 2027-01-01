//! esp_video の MIPI-CSI カメラと ISP の初期化

use esp_idf_svc::sys;
use esp_idf_svc::sys::esp_video as v4l2;

use crate::Error;

/// MIPI-CSI カメラと ISP の初期化設定
pub struct CsiConfig {
    /// SCCB に使う I2C バスのハンドル (esp-idf-sys の `i2c_master_bus_handle_t`)
    pub i2c_handle: sys::i2c_master_bus_handle_t,
    /// SCCB のクロック周波数 (Hz)
    pub sccb_frequency: u32,
    /// センサーのリセットピン。使わないときは `sys::gpio_num_t_GPIO_NUM_NC`
    pub reset_pin: sys::gpio_num_t,
    /// センサーのパワーダウンピン。使わないときは `sys::gpio_num_t_GPIO_NUM_NC`
    pub pwdn_pin: sys::gpio_num_t,
    /// MIPI DPHY の LDO を esp_video に初期化させるか
    pub init_ldo: bool,
}

/// MIPI-CSI カメラと ISP を初期化する
///
/// I2C バスは呼び出し側で初期化したものを共有する (`init_sccb = false`)。
/// 初期化に失敗したときは [`Error::EspVideo`] を返す。
pub fn init_csi(config: &CsiConfig) -> Result<(), Error> {
    let mut sccb_config = v4l2::esp_video_init_sccb_config_t {
        init_sccb: false,
        freq: config.sccb_frequency,
        ..Default::default()
    };
    sccb_config.__bindgen_anon_1.i2c_handle = config.i2c_handle as *mut v4l2::i2c_master_bus_t;
    let csi_config = v4l2::esp_video_init_csi_config_t {
        sccb_config,
        reset_pin: config.reset_pin,
        pwdn_pin: config.pwdn_pin,
        dont_init_ldo: !config.init_ldo,
        ..Default::default()
    };
    let init_config = v4l2::esp_video_init_config_t {
        csi: &csi_config,
        ..Default::default()
    };

    let err = unsafe {
        v4l2::esp_video_init_with_flags(
            &init_config,
            v4l2::ESP_VIDEO_INIT_FLAGS_MIPI_CSI | v4l2::ESP_VIDEO_INIT_FLAGS_ISP,
        )
    };
    if err != sys::ESP_OK {
        return Err(Error::EspVideo {
            operation: "esp_video_init_with_flags",
            code: err,
        });
    }
    Ok(())
}
