//! 起動時のプラットフォーム設定 (PSRAM スタック、ヒープログ、eventfd VFS、Ethernet、SNTP)

use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use esp_idf_svc::eth::{
    BlockingEth, EspEth, EthConfiguration, EthDriver, RmiiClockConfig, RmiiEth, RmiiEthChipset,
};
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::sntp::{EspSntp, SntpConf, SyncStatus};
use esp_idf_svc::sys;

use super::SESSION_THREAD_STACK_SIZE;

/// Number of eventfd entries registered for mio.
const EVENTFD_MAX_FDS: usize = 8;

/// DHCP で得たネットワークの IPv4 アドレス (ネットワークバイトオーダー)。未取得は 0。
static NETWORK_IPV4: AtomicU32 = AtomicU32::new(0);

/// DHCP で得たネットワークの IPv4 アドレスを返す。未取得のときは 0。
pub(crate) fn network_ipv4() -> u32 {
    NETWORK_IPV4.load(Ordering::Acquire)
}

/// pthread のスタックを PSRAM から確保し、指定したコアへ固定する。
///
/// カメラのワーカーは Core 0、MOQT セッションと LVGL は Core 1 に分け、送信処理と
/// 描画がカメラの周期を取り合わないようにする。
pub(crate) fn configure_psram_thread_stack(pin_to_core: i32) -> Result<(), String> {
    configure_psram_thread_stack_with_priority(pin_to_core, None)
}

/// スタックを PSRAM から確保し、必要ならスレッド優先度も指定する。
pub(crate) fn configure_psram_thread_stack_with_priority(
    pin_to_core: i32,
    priority: Option<usize>,
) -> Result<(), String> {
    let mut cfg = unsafe { sys::esp_pthread_get_default_config() };
    cfg.stack_size = SESSION_THREAD_STACK_SIZE;
    cfg.stack_alloc_caps = sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT;
    cfg.thread_name = c"p4x-moq".as_ptr();
    cfg.pin_to_core = pin_to_core;
    cfg.inherit_cfg = false;
    if let Some(priority) = priority {
        cfg.prio = priority;
    }
    let error = unsafe { sys::esp_pthread_set_cfg(&cfg) };
    if error != sys::ESP_OK {
        return Err(format!(
            "esp_pthread_set_cfg for a PSRAM stack failed: ESP error {error}"
        ));
    }
    Ok(())
}

/// カメラ初期化後に繰り返し出る ISP の AWB エラーログを抑える
pub(crate) fn quiet_isp_logs() {
    for tag in ["ISP_CCM", "isp_video", "esp_video", "ISP"] {
        let tag = format!("{tag}\0");
        unsafe {
            sys::esp_log_level_set(tag.as_ptr().cast(), sys::esp_log_level_t_ESP_LOG_NONE);
        }
    }
}

/// 全体・内部 SRAM・PSRAM の空きヒープをログへ出す
pub fn log_heap(stage: &str) {
    let free = unsafe { sys::esp_get_free_heap_size() };
    let internal = unsafe { sys::heap_caps_get_free_size(sys::MALLOC_CAP_INTERNAL) };
    let spiram = unsafe { sys::heap_caps_get_free_size(sys::MALLOC_CAP_SPIRAM) };
    let internal_dma =
        unsafe { sys::heap_caps_get_free_size(sys::MALLOC_CAP_INTERNAL | sys::MALLOC_CAP_DMA) };
    let internal_largest = unsafe {
        sys::heap_caps_get_largest_free_block(sys::MALLOC_CAP_INTERNAL | sys::MALLOC_CAP_8BIT)
    };
    let internal_minimum =
        unsafe { sys::heap_caps_get_minimum_free_size(sys::MALLOC_CAP_INTERNAL) };
    log::info!(
        "heap {stage}: free={free} internal={internal} internal_dma={internal_dma} \
         internal_largest={internal_largest} internal_minimum={internal_minimum} spiram={spiram}"
    );
}

/// mio が使う ESP-IDF の eventfd VFS を登録する
pub(crate) fn register_eventfd_vfs() -> Result<(), String> {
    let config = sys::esp_vfs_eventfd_config_t {
        max_fds: EVENTFD_MAX_FDS,
    };
    let error = unsafe { sys::esp_vfs_eventfd_register(&config) };
    if error != sys::ESP_OK {
        return Err(format!(
            "esp_vfs_eventfd_register failed: ESP error {error}"
        ));
    }
    log::info!("ESP-IDF eventfd VFS: registered (max_fds={EVENTFD_MAX_FDS})");
    Ok(())
}

/// ESP32-P4 の EMAC と IP101GR で有線 Ethernet に接続し、DHCP で IP アドレスを得る
///
/// RMII のピンは ESP-IDF の ESP32-P4 既定値 (MDC=31, MDIO=52, REF_CLK=50,
/// TX_EN=49, TXD0=34, TXD1=35, CRS_DV=28, RXD0=29, RXD1=30) を使う。
/// PHY のリセットは GPIO51、PHY アドレスは 1 を明示する。
/// IP101GR は IEEE 802.3 準拠の汎用 PHY ドライバーで動かす。
pub(crate) fn connect_ethernet(
    peripherals: Peripherals,
) -> Result<BlockingEth<EspEth<'static, RmiiEth>>, String> {
    let sys_loop = EspSystemEventLoop::take().map_err(|error| error.to_string())?;

    let eth = EspEth::wrap(
        EthDriver::new_rmii(
            peripherals.mac,
            peripherals.pins.gpio29,
            peripherals.pins.gpio30,
            peripherals.pins.gpio28,
            peripherals.pins.gpio31,
            peripherals.pins.gpio35,
            peripherals.pins.gpio49,
            peripherals.pins.gpio34,
            peripherals.pins.gpio52,
            RmiiClockConfig::Input(peripherals.pins.gpio50.into()),
            Some(peripherals.pins.gpio51),
            RmiiEthChipset::Generic,
            Some(1),
            &EthConfiguration::new(),
            sys_loop.clone(),
        )
        .map_err(|error| format!("failed to create the Ethernet driver: {error}"))?,
    )
    .map_err(|error| format!("failed to wrap the Ethernet driver: {error}"))?;

    let mut eth = BlockingEth::wrap(eth, sys_loop)
        .map_err(|error| format!("Ethernet wrap failed: {error}"))?;
    eth.start()
        .map_err(|error| format!("Ethernet start failed: {error}"))?;
    log::info!("Ethernet started");
    eth.wait_connected()
        .map_err(|error| format!("Ethernet link did not come up: {error}"))?;
    let speed = eth
        .eth()
        .driver()
        .get_speed()
        .map_err(|error| format!("failed to read the Ethernet speed: {error}"))?;
    let duplex = eth
        .eth()
        .driver()
        .get_duplex()
        .map_err(|error| format!("failed to read the Ethernet duplex: {error}"))?;
    log::info!("Ethernet link up: speed={speed:?} duplex={duplex:?}");

    eth.wait_netif_up()
        .map_err(|error| format!("Ethernet network interface did not come up: {error}"))?;
    log::info!("Ethernet network interface is up");

    let ip_info = eth
        .eth()
        .netif()
        .get_ip_info()
        .map_err(|error| format!("failed to read the Ethernet IP info: {error}"))?;
    NETWORK_IPV4.store(u32::from_be_bytes(ip_info.ip.octets()), Ordering::Release);
    log::info!("Ethernet DHCP info: {ip_info:?}");

    Ok(eth)
}

/// SNTP で時刻を合わせ、TLS 証明書の有効期間検証に使えるようにする
pub(crate) fn sync_time() -> Result<EspSntp<'static>, String> {
    // ネットワークがつながった直後は SNTP の応答が返らないことがあり、一度の 20 秒待ちで
    // あきらめると起動に失敗していた。SNTP を作り直して最大 3 回試す。
    for attempt in 1..=3 {
        // pool.ntp.org の名前解決に失敗することがあるため、DNS を使わない IPv4 の
        // 公開 NTP サーバーへ直接問い合わせる。
        const SNTP_SERVERS: [&str; 3] = ["216.239.35.0", "162.159.200.1", "133.243.238.163"];
        let mut conf = SntpConf::default();
        // lwIP の SNTP_MAX_SERVERS は 1 なので、試行ごとに別のサーバーへ切り替える。
        conf.servers[0] = SNTP_SERVERS[(attempt - 1) as usize];
        let sntp =
            EspSntp::new(&conf).map_err(|error| format!("SNTP initialization failed: {error}"))?;
        // SNTP は同期時にシステム時刻を書き換える。std の Instant の経過時間で
        // 打ち切ると時刻ジャンプで誤って期限切れになるため、250 ms の回数で測る。
        let mut synced = false;
        for _ in 0..40 {
            if matches!(sntp.get_sync_status(), SyncStatus::Completed) {
                synced = true;
                break;
            }
            thread::sleep(Duration::from_millis(250));
        }
        if synced {
            let unix_time = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            log::info!("SNTP synchronized: unix_time={unix_time}");
            return Ok(sntp);
        }
        log::warn!("SNTP sync attempt {attempt}/3 timed out");
        if attempt < 3 {
            thread::sleep(Duration::from_secs(1));
        }
    }
    Err("SNTP synchronization timed out after 3 attempts".to_owned())
}
