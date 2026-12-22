// Copyright 2026 Shiguredo Inc.
// SPDX-License-Identifier: Apache-2.0

//! Tab5 の Wi-Fi 電源とアンテナ選択を扱う。
//!
//! Tab5 の ESP32-C6 は ESP32-P4 の GPIO ではなく、I2C 接続の IO エキスパンダで
//! 電源を制御する。0x44 の P0 が WLAN_PWR_EN、0x43 の P0 が内蔵/外付けアンテナの
//! 選択である。公式ボードサポート (M5Tab5-UserDemo) の初期値に合わせる。

use std::thread;
use std::time::Duration;

use esp_idf_svc::hal::delay::BLOCK;
use esp_idf_svc::hal::i2c::I2cDriver;

/// WLAN_PWR_EN を持つ IO エキスパンダ PI4IOE5V6416 の I2C アドレス。
const WIFI_POWER_ADDR: u8 = 0x44;
/// Wi-Fi アンテナ選択を持つ IO エキスパンダ PI4IOE5V6416 の I2C アドレス。
const ANTENNA_ADDR: u8 = 0x43;
/// IO 方向レジスタ。1 が出力。
const REG_IO_DIR: u8 = 0x03;
/// 出力ラッチレジスタ。
const REG_OUT_SET: u8 = 0x05;
/// 出力ハイインピーダンスレジスタ。0 でプッシュプル出力、1 でハイインピーダンス。
/// 電源投入直後は全ビットが 1 なので、出力として使う前に 0 へ落とす。
const REG_OUT_HIGH_Z: u8 = 0x07;
/// WLAN_PWR_EN のビット。
const WIFI_POWER_BIT: u8 = 0;
/// アンテナ選択のビット。0 が内蔵、1 が外付け MMCX。
const ANTENNA_BIT: u8 = 0;

/// IO エキスパンダのレジスタを読む。
fn read_register(i2c: &mut I2cDriver<'_>, addr: u8, register: u8) -> Result<u8, String> {
    let mut value = [0u8; 1];
    i2c.write_read(addr, &[register], &mut value, BLOCK)
        .map_err(|err| {
            format!("failed to read IO expander 0x{addr:02x} register 0x{register:02x}: {err}")
        })?;
    Ok(value[0])
}

/// IO エキスパンダのレジスタへ書く。
fn write_register(
    i2c: &mut I2cDriver<'_>,
    addr: u8,
    register: u8,
    value: u8,
) -> Result<(), String> {
    i2c.write(addr, &[register, value], BLOCK).map_err(|err| {
        format!("failed to write IO expander 0x{addr:02x} register 0x{register:02x}: {err}")
    })
}

/// レジスタの指定した 1 ビットだけを書き換える。
fn update_bit(
    i2c: &mut I2cDriver<'_>,
    addr: u8,
    register: u8,
    bit: u8,
    high: bool,
) -> Result<(), String> {
    let mut value = read_register(i2c, addr, register)?;
    if high {
        value |= 1 << bit;
    } else {
        value &= !(1 << bit);
    }
    write_register(i2c, addr, register, value)
}

/// WLAN_PWR_EN を一度下げてから上げ、ESP32-C6 を電源から入れ直す。
pub fn power_cycle_wifi(i2c: &mut I2cDriver<'_>) -> Result<(), String> {
    // 出力ラッチを High にしてから出力方向にする。入力のまま出力方向へ切り替えたときに
    // 電源が意図せず落ちる期間を作らないためである。
    update_bit(i2c, WIFI_POWER_ADDR, REG_OUT_SET, WIFI_POWER_BIT, true)?;
    update_bit(i2c, WIFI_POWER_ADDR, REG_OUT_HIGH_Z, WIFI_POWER_BIT, false)?;
    update_bit(i2c, WIFI_POWER_ADDR, REG_IO_DIR, WIFI_POWER_BIT, true)?;
    thread::sleep(Duration::from_millis(10));

    update_bit(i2c, WIFI_POWER_ADDR, REG_OUT_SET, WIFI_POWER_BIT, false)?;
    thread::sleep(Duration::from_millis(10));

    update_bit(i2c, WIFI_POWER_ADDR, REG_OUT_SET, WIFI_POWER_BIT, true)?;
    thread::sleep(Duration::from_millis(50));

    log::info!("Tab5 Wi-Fi power cycle completed");
    Ok(())
}

/// Tab5 の内蔵 Wi-Fi アンテナを選ぶ。
pub fn select_internal_antenna(i2c: &mut I2cDriver<'_>) -> Result<(), String> {
    update_bit(i2c, ANTENNA_ADDR, REG_OUT_SET, ANTENNA_BIT, false)?;
    update_bit(i2c, ANTENNA_ADDR, REG_OUT_HIGH_Z, ANTENNA_BIT, false)?;
    update_bit(i2c, ANTENNA_ADDR, REG_IO_DIR, ANTENNA_BIT, true)?;
    log::info!("Tab5 Wi-Fi antenna set to internal");
    Ok(())
}
