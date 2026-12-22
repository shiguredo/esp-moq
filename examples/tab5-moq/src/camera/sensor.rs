//! カメラの電源・クロック・I2C・esp_video の初期化と SC202CS の設定

use esp_idf_svc::sys;
use esp_video::init::{CsiConfig, init_csi};

use super::esp_err_name;

const LEDC_GAMMA_RAM_CLK_EN_MASK: u32 = 0x3fc;

pub(super) fn init_camera_xclk() -> Result<(), String> {
    // Tab5 のカメラへ供給する 24 MHz XCLK を GPIO36 に出す。
    // BSP はバックライトを LEDC で制御するが、このアプリでは GPIO 固定にしている。
    // 将来の取り違えを避けるため、カメラはタイマー 2 / チャンネル 2 を使う。
    let timer = sys::ledc_timer_config_t {
        speed_mode: sys::ledc_mode_t_LEDC_LOW_SPEED_MODE,
        duty_resolution: sys::ledc_timer_bit_t_LEDC_TIMER_1_BIT,
        timer_num: sys::ledc_timer_t_LEDC_TIMER_2,
        freq_hz: 24_000_000,
        clk_cfg: sys::soc_periph_ledc_clk_src_legacy_t_LEDC_AUTO_CLK,
        deconfigure: false,
    };
    let err = unsafe { sys::ledc_timer_config(&timer) };
    if err != sys::ESP_OK {
        return Err(format!("ledc_timer_config failed: {}", esp_err_name(err)));
    }

    // ESP32-P4 rev1.0 では LEDC のガンマ RAM を自動クロックゲートのまま書くと
    // ストアアクセスフォルトになる。初回の ledc_timer_config が LEDC 全体を
    // リセットするので、そのあとでガンマ RAM のクロックゲートを強制オープンする。
    unsafe {
        let conf_reg = (sys::DR_REG_LEDC_BASE + 0x170) as *mut u32;
        let value = core::ptr::read_volatile(conf_reg);
        core::ptr::write_volatile(conf_reg, value | LEDC_GAMMA_RAM_CLK_EN_MASK);
    }

    let channel = sys::ledc_channel_config_t {
        gpio_num: 36,
        speed_mode: sys::ledc_mode_t_LEDC_LOW_SPEED_MODE,
        channel: sys::ledc_channel_t_LEDC_CHANNEL_2,
        timer_sel: sys::ledc_timer_t_LEDC_TIMER_2,
        duty: 1,
        hpoint: 0,
        sleep_mode: sys::ledc_sleep_mode_t_LEDC_SLEEP_MODE_KEEP_ALIVE,
        deconfigure: false,
        ..Default::default()
    };
    let err = unsafe { sys::ledc_channel_config(&channel) };
    if err != sys::ESP_OK {
        return Err(format!("ledc_channel_config failed: {}", esp_err_name(err)));
    }

    log::info!("camera XCLK 24 MHz started on GPIO36");
    Ok(())
}

pub(super) fn acquire_i2c_bus() -> Result<sys::i2c_master_bus_handle_t, String> {
    // 表示とタッチを初期化する BSP が先に I2C0 を作っていれば、そのバスを共有する。
    // 同じ GPIO31/32 を 2 つの I2C ペリフェラルで同時に使わないためである。
    let mut bus: sys::i2c_master_bus_handle_t = core::ptr::null_mut();
    let existing = unsafe { sys::i2c_master_get_bus_handle(0, &mut bus) };
    if existing == sys::ESP_OK {
        log::info!("reusing the existing I2C0 bus");
        return Ok(bus);
    }

    let mut bus_config = sys::i2c_master_bus_config_t {
        i2c_port: 0,
        scl_io_num: sys::gpio_num_t_GPIO_NUM_32,
        sda_io_num: sys::gpio_num_t_GPIO_NUM_31,
        glitch_ignore_cnt: 7,
        ..Default::default()
    };
    bus_config.__bindgen_anon_1.clk_source = sys::soc_periph_i2c_clk_src_t_I2C_CLK_SRC_DEFAULT;
    bus_config.flags.set_enable_internal_pullup(1);
    let err = unsafe { sys::i2c_new_master_bus(&bus_config, &mut bus) };
    if err == sys::ESP_OK {
        log::info!("created the I2C0 bus");
    }
    if err != sys::ESP_OK {
        return Err(format!("i2c_new_master_bus failed: {}", esp_err_name(err)));
    }
    Ok(bus)
}

pub(super) fn init_video(i2c_bus: sys::i2c_master_bus_handle_t) -> Result<(), String> {
    // 既存の I2C0 バスを SCCB に使い、MIPI-CSI と ISP を初期化する。
    // Tab5 では VDD_MIPI_DPHY が LDO_VO3 (2.5V) につながっている。表示を初期化しない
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

fn sc202cs_read_reg(
    device: sys::i2c_master_dev_handle_t,
    reg: u16,
    value: &mut u8,
) -> sys::esp_err_t {
    let address = [(reg >> 8) as u8, (reg & 0xff) as u8];
    unsafe {
        sys::i2c_master_transmit_receive(
            device,
            address.as_ptr(),
            address.len(),
            value as *mut u8,
            1,
            50,
        )
    }
}

fn sc202cs_write_reg(device: sys::i2c_master_dev_handle_t, reg: u16, value: u8) -> sys::esp_err_t {
    let data = [(reg >> 8) as u8, (reg & 0xff) as u8, value];
    unsafe { sys::i2c_master_transmit(device, data.as_ptr(), data.len(), 50) }
}

fn pi4io_read_reg(device: sys::i2c_master_dev_handle_t, reg: u8, value: &mut u8) -> sys::esp_err_t {
    unsafe {
        sys::i2c_master_transmit_receive(device, &reg as *const u8, 1, value as *mut u8, 1, 50)
    }
}

fn pi4io_write_reg(device: sys::i2c_master_dev_handle_t, reg: u8, value: u8) -> sys::esp_err_t {
    let data = [reg, value];
    unsafe { sys::i2c_master_transmit(device, data.as_ptr(), data.len(), 50) }
}

fn add_i2c_device(
    i2c_bus: sys::i2c_master_bus_handle_t,
    address: u16,
) -> Result<sys::i2c_master_dev_handle_t, sys::esp_err_t> {
    let device_config = sys::i2c_device_config_t {
        dev_addr_length: sys::i2c_addr_bit_len_t_I2C_ADDR_BIT_LEN_7,
        device_address: address,
        scl_speed_hz: 400_000,
        ..Default::default()
    };
    let mut device: sys::i2c_master_dev_handle_t = core::ptr::null_mut();
    let err = unsafe { sys::i2c_master_bus_add_device(i2c_bus, &device_config, &mut device) };
    if err != sys::ESP_OK {
        return Err(err);
    }
    Ok(device)
}

pub(super) fn release_camera_reset(i2c_bus: sys::i2c_master_bus_handle_t) -> Result<(), String> {
    // Tab5 の CAM_RST は IO エキスパンダ 0x43 の P6 に接続している。M5Tab5-UserDemo と
    // 同じく出力 high にしてリセットを解除し、センサーを初期化し直す。
    let device = match add_i2c_device(i2c_bus, 0x43) {
        Ok(device) => device,
        Err(err) => {
            return Err(format!(
                "CAM_RST: failed to add I2C device 0x43: {}",
                esp_err_name(err)
            ));
        }
    };

    let mut output = 0u8;
    let mut direction = 0u8;
    let mut err = pi4io_read_reg(device, 0x05, &mut output);
    if err == sys::ESP_OK {
        err = pi4io_write_reg(device, 0x05, output | (1u8 << 6));
    }
    if err == sys::ESP_OK {
        err = pi4io_read_reg(device, 0x03, &mut direction);
    }
    if err == sys::ESP_OK {
        err = pi4io_write_reg(device, 0x03, direction | (1u8 << 6));
    }
    if err == sys::ESP_OK {
        std::thread::sleep(std::time::Duration::from_millis(10));
        err = pi4io_write_reg(device, 0x05, output & !(1u8 << 6));
    }
    if err == sys::ESP_OK {
        std::thread::sleep(std::time::Duration::from_millis(10));
        err = pi4io_write_reg(device, 0x05, output | (1u8 << 6));
    }
    std::thread::sleep(std::time::Duration::from_millis(20));
    unsafe { sys::i2c_master_bus_rm_device(device) };

    if err != sys::ESP_OK {
        return Err(format!(
            "CAM_RST: failed to drive 0x43 P6 high: {}",
            esp_err_name(err)
        ));
    }
    log::info!("CAM_RST: 0x43 P6 output high");
    Ok(())
}

pub(super) fn sc202cs_clear_black_level(i2c_bus: sys::i2c_master_bus_handle_t) {
    let device = match add_i2c_device(i2c_bus, 0x36) {
        Ok(device) => device,
        Err(err) => {
            log::warn!(
                "SC202CS black level: failed to add I2C device: {}",
                esp_err_name(err)
            );
            return;
        }
    };

    let mut id_high = 0u8;
    let mut id_low = 0u8;
    let mut err = sc202cs_read_reg(device, 0x3107, &mut id_high);
    if err == sys::ESP_OK {
        err = sc202cs_read_reg(device, 0x3108, &mut id_low);
    }
    let chip_id = (u16::from(id_high) << 8) | u16::from(id_low);
    if err != sys::ESP_OK || chip_id != 0xeb52 {
        log::warn!(
            "SC202CS black level: unexpected sensor ID 0x{:04x} ({})",
            chip_id,
            esp_err_name(err)
        );
        unsafe { sys::i2c_master_bus_rm_device(device) };
        return;
    }

    let mut high = 0u8;
    let mut low = 0u8;
    err = sc202cs_read_reg(device, 0x3907, &mut high);
    if err == sys::ESP_OK {
        err = sc202cs_read_reg(device, 0x3908, &mut low);
    }
    let before = (u16::from(high & 0x1f) << 8) | u16::from(low);
    if err == sys::ESP_OK {
        err = sc202cs_write_reg(device, 0x3907, high & 0xe0);
    }
    if err == sys::ESP_OK {
        err = sc202cs_write_reg(device, 0x3908, 0x00);
    }
    if err == sys::ESP_OK {
        err = sc202cs_read_reg(device, 0x3907, &mut high);
    }
    if err == sys::ESP_OK {
        err = sc202cs_read_reg(device, 0x3908, &mut low);
    }
    let after = (u16::from(high & 0x1f) << 8) | u16::from(low);
    if err != sys::ESP_OK {
        log::warn!(
            "SC202CS black level: register access failed: {}",
            esp_err_name(err)
        );
    } else {
        log::info!(
            "SC202CS black level target 0x{:03x} -> 0x{:03x} (legacy P4 workaround)",
            before,
            after
        );
    }
    unsafe { sys::i2c_master_bus_rm_device(device) };
}
