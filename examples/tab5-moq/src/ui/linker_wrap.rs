//! BSP のバックライト用 LEDC 呼び出しを差し替えるリンカーラップ

use super::*;

unsafe extern "C" {
    fn __real_ledc_timer_config(timer_conf: *const sys::ledc_timer_config_t) -> sys::esp_err_t;
    fn __real_ledc_channel_config(ledc_conf: *const sys::ledc_channel_config_t) -> sys::esp_err_t;
}

/// BSP のバックライト設定 (LEDC タイマー 0) を無視するリンカーラップ
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __wrap_ledc_timer_config(
    timer_conf: *const sys::ledc_timer_config_t,
) -> sys::esp_err_t {
    if !timer_conf.is_null() && unsafe { (*timer_conf).timer_num } == sys::ledc_timer_t_LEDC_TIMER_0
    {
        return sys::ESP_OK;
    }
    unsafe { __real_ledc_timer_config(timer_conf) }
}

/// BSP のバックライト用 LEDC チャンネル設定を、GPIO22 の on/off に置き換える
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __wrap_ledc_channel_config(
    ledc_conf: *const sys::ledc_channel_config_t,
) -> sys::esp_err_t {
    if ledc_conf.is_null() || unsafe { (*ledc_conf).gpio_num } != BACKLIGHT_GPIO {
        return unsafe { __real_ledc_channel_config(ledc_conf) };
    }

    let backlight_config = sys::gpio_config_t {
        pin_bit_mask: 1u64 << BACKLIGHT_GPIO,
        mode: sys::gpio_mode_t_GPIO_MODE_OUTPUT,
        pull_up_en: sys::gpio_pullup_t_GPIO_PULLUP_DISABLE,
        pull_down_en: sys::gpio_pulldown_t_GPIO_PULLDOWN_DISABLE,
        intr_type: sys::gpio_int_type_t_GPIO_INTR_DISABLE,
        ..Default::default()
    };
    let err = unsafe { sys::gpio_config(&backlight_config) };
    if err != sys::ESP_OK {
        log::error!("backlight GPIO configuration failed: {}", esp_err_name(err));
        return err;
    }
    let err = unsafe { sys::gpio_set_level(BACKLIGHT_GPIO, 0) };
    if err != sys::ESP_OK {
        log::error!("backlight GPIO off failed: {}", esp_err_name(err));
        return err;
    }
    log::info!("backlight configured as a plain GPIO (no LEDC PWM)");
    sys::ESP_OK
}

pub(super) fn esp_err_name(error: sys::esp_err_t) -> String {
    let name = unsafe { sys::esp_err_to_name(error) };
    if name.is_null() {
        format!("ESP error {error}")
    } else {
        let name = unsafe { core::ffi::CStr::from_ptr(name) };
        format!("{} (ESP error {error})", name.to_string_lossy())
    }
}
