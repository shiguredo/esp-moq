//! 起動時のプラットフォーム設定 (PSRAM スタック、ヒープログ、eventfd VFS、Wi-Fi、SNTP)

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::modem::Modem;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sntp::{EspSntp, SntpConf, SyncStatus};
use esp_idf_svc::sys;
use esp_idf_svc::wifi::{
    AuthMethod, BlockingWifi, ClientConfiguration, Configuration, EspWifi, PowerSaveMode, WifiEvent,
};

use super::SESSION_THREAD_STACK_SIZE;

/// Number of eventfd entries registered for mio.
const EVENTFD_MAX_FDS: usize = 8;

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
    cfg.thread_name = c"tab5-moq".as_ptr();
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

/// tobi の Tab5 アプリと同じ手順で ESP-Hosted 経由の Wi-Fi に接続する
pub(crate) fn connect_wifi(
    modem: Modem<'static>,
) -> Result<BlockingWifi<EspWifi<'static>>, String> {
    // 認証情報はログへ出さず、cfg.toml に書いた値だけを使う。
    let ssid = crate::config::CONFIG.wifi_ssid;
    let password = crate::config::CONFIG.wifi_pass;
    if ssid.is_empty() || password.is_empty() {
        return Err(
            "WIFI SSID and password are not set; copy cfg.toml.example to cfg.toml and fill them"
                .to_owned(),
        );
    }

    let sys_loop = EspSystemEventLoop::take().map_err(|error| error.to_string())?;
    let disconnected = Arc::new(AtomicBool::new(false));
    let disconnected_for_events = disconnected.clone();
    let _wifi_events = sys_loop
        .subscribe::<WifiEvent, _>(move |event| {
            if let WifiEvent::StaDisconnected(info) = event {
                log::warn!(
                    "Wi-Fi disconnected: reason={} rssi={}",
                    info.reason(),
                    info.rssi()
                );
                disconnected_for_events.store(true, Ordering::Release);
            }
        })
        .map_err(|error| error.to_string())?;

    let nvs = EspDefaultNvsPartition::take().map_err(|error| error.to_string())?;

    let mut wifi = BlockingWifi::wrap(
        EspWifi::new(modem, sys_loop.clone(), Some(nvs)).map_err(|error| error.to_string())?,
        sys_loop,
    )
    .map_err(|error| error.to_string())?;

    let configuration = Configuration::Client(ClientConfiguration {
        ssid: ssid
            .try_into()
            .map_err(|_| "Wi-Fi SSID is too long (maximum 32 bytes)".to_owned())?,
        password: password
            .try_into()
            .map_err(|_| "Wi-Fi password is too long (maximum 64 bytes)".to_owned())?,
        auth_method: AuthMethod::WPA2Personal,
        ..Default::default()
    });

    wifi.set_configuration(&configuration)
        .map_err(|error| format!("failed to set Wi-Fi configuration: {error}"))?;
    wifi.start().map_err(|error| error.to_string())?;
    log::info!("Wi-Fi started");
    // 既定のモデムスリープ (Minimum) では、AP にバッファされたフレームの受信が
    // DTIM 周期ぶん遅れ、数百 ms の到着スパイクと late drop を生むことがある。
    // 遅延を優先してモデムスリープを無効にする。
    let power_save = wifi
        .wifi()
        .get_power_save()
        .map_err(|error| format!("failed to read Wi-Fi power save mode: {error}"))?;
    log::info!("Wi-Fi power save mode before: {power_save:?}");
    wifi.wifi_mut()
        .set_power_save(PowerSaveMode::None)
        .map_err(|error| format!("failed to disable Wi-Fi power save: {error}"))?;
    let power_save = wifi
        .wifi()
        .get_power_save()
        .map_err(|error| format!("failed to confirm Wi-Fi power save mode: {error}"))?;
    if power_save != PowerSaveMode::None {
        return Err(format!(
            "Wi-Fi power save mode is still {power_save:?} after disabling"
        ));
    }
    log::info!("Wi-Fi power save mode after: {power_save:?}");

    // 起動直後の初回接続では、association のあとすぐに切断されることがある
    // (reason=4)。切断イベントが来たらタイムアウトを待たずに次の試行へ進む。
    // 接続試行は 3 回まで。
    let mut connected = false;
    for attempt in 1..=3 {
        disconnected.store(false, Ordering::Release);
        log::info!("connecting to Wi-Fi (attempt {attempt}/3)");
        if let Err(error) = wifi.wifi_mut().connect() {
            log::warn!("Wi-Fi connect attempt {attempt} failed: {error}");
            if attempt < 3 {
                thread::sleep(Duration::from_secs(1));
            }
            continue;
        }
        let deadline = Instant::now() + Duration::from_secs(12);
        let mut failure = "timeout";
        loop {
            match wifi.is_connected() {
                Ok(true) => {
                    connected = true;
                    break;
                }
                Ok(false) => {}
                Err(error) => {
                    failure = "status error";
                    log::warn!("Wi-Fi status check failed: {error}");
                    break;
                }
            }
            if disconnected.swap(false, Ordering::AcqRel) {
                failure = "disconnected";
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        if connected {
            break;
        }
        log::warn!("Wi-Fi connect attempt {attempt} failed: {failure}");
        if attempt < 3 {
            thread::sleep(Duration::from_secs(1));
        }
    }
    if !connected {
        return Err("Wi-Fi connection failed after 3 attempts".to_owned());
    }
    log::info!("Wi-Fi connected");

    wifi.wait_netif_up().map_err(|error| error.to_string())?;
    log::info!("Wi-Fi network interface is up");

    let ip_info = wifi
        .wifi()
        .sta_netif()
        .get_ip_info()
        .map_err(|error| error.to_string())?;
    log::info!("Wi-Fi DHCP info: {ip_info:?}");

    Ok(wifi)
}

/// SNTP で時刻を合わせ、TLS 証明書の有効期間検証に使えるようにする
pub(crate) fn sync_time() -> Result<EspSntp<'static>, String> {
    // Wi-Fi がつながった直後は SNTP の応答が返らないことがあり、一度の 20 秒待ちで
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
