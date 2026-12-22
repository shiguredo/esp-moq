//! M5Stack Tab5 のカメラ映像を H.264 に変換し、MOQT セッションで配信する

mod audio;
mod audio_input;
mod camera;
mod config;
mod h264;
mod platform;
mod session;
mod ui;
mod video;
mod wifi_power;

use std::ffi::CStr;
use std::thread;
use std::time::{Duration, Instant};

use esp_idf_svc::hal::i2c::{I2cConfig, I2cDriver};
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::sys;

use crate::h264::H264Converter;
use crate::platform::{
    configure_psram_thread_stack, configure_psram_thread_stack_with_priority, connect_wifi,
    log_heap, quiet_isp_logs, register_eventfd_vfs, sync_time,
};

/// MOQT セッションのスレッドは PSRAM のスタックで TLS ハンドシェイクと Tokio を実行する。
pub(crate) const SESSION_THREAD_STACK_SIZE: usize = 256 * 1024;
/// 再接続を待つ最初の時間
const RECONNECT_BACKOFF_INITIAL: Duration = Duration::from_secs(1);
/// 再接続を待つ最大の時間
const RECONNECT_BACKOFF_MAX: Duration = Duration::from_secs(10);

fn main() {
    // esp-idf-sys のランタイムパッチを有効にする。最初に 1 回だけ呼ぶ。
    sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();

    let idf_version = unsafe {
        CStr::from_ptr(sys::esp_get_idf_version())
            .to_string_lossy()
            .into_owned()
    };
    log::info!("tab5-moq H.264 MOQT session");
    log::info!("ESP-IDF: {idf_version}");
    log_heap("before setup");

    if let Err(error) = run_app() {
        log::error!("session failed: {error}");
        ui::set_state(ui::STATE_ERROR);
    }
    loop {
        thread::sleep(Duration::from_secs(3600));
    }
}

/// アプリの初期化と MOQT セッションスレッドの起動
fn run_app() -> Result<(), String> {
    let namespace_text = session::namespace_text()?;
    register_eventfd_vfs()?;
    let peripherals = Peripherals::take().map_err(|error| error.to_string())?;

    // Tab5 の C6 は IO エキスパンダの WLAN_PWR_EN で電源を制御する。P4 のリセットだけでは
    // C6 の状態が残るので、起動時に一度電源を入れ直してから SDIO で接続する。
    // BSP が I2C0 を作る前に済ませる。
    {
        let i2c_config = I2cConfig::new().baudrate(400_000.into());
        let mut i2c = I2cDriver::new(
            peripherals.i2c0,
            peripherals.pins.gpio31,
            peripherals.pins.gpio32,
            &i2c_config,
        )
        .map_err(|error| format!("failed to initialize the Tab5 IO expander I2C bus: {error}"))?;

        wifi_power::power_cycle_wifi(&mut i2c)?;
        wifi_power::select_internal_antenna(&mut i2c)?;
    }

    // ディスプレイとタッチを先に初期化する。Wi-Fi や SNTP の待ちで画面が
    // 暗いままにならないようにする。BSP が I2C0 と IO エキスパンダーを初期化する。
    match ui::init(session::MOQT_URI, &namespace_text) {
        Ok(()) => log::info!("LVGL UI initialized"),
        Err(error) => log::warn!("{error}; continuing without the display"),
    }
    log_heap("after UI init");

    let wifi = connect_wifi(peripherals.modem)?;
    log_heap("after Wi-Fi");
    let sntp = sync_time()?;
    log_heap("after SNTP");

    // Wi-Fi と SNTP の状態は MOQT セッションの実行中ずっと保持する。
    let _wifi = wifi;
    let _sntp = sntp;

    // 起動時にエンコーダーを初期化して保持する。停止中はワーカーを止めて
    // エンコード処理だけを止め、再開時の初期化待ちをなくす。
    init_encoders()?;
    // 配信の開始・停止と関係なく、カメラのプレビューを更新し続けるワーカーを起動する。
    session::spawn_preview_worker()?;

    // 画面の PUBLISH/STOP トグルに合わせてセッションを開始・停止する。
    let mut reconnect_backoff = RECONNECT_BACKOFF_INITIAL;
    loop {
        while !ui::publish_requested() {
            thread::sleep(Duration::from_millis(50));
        }

        ui::set_state(ui::STATE_CONNECTING);
        log::info!("starting MOQT session");

        // 最初のフレームを取得する間だけ、プレビューワーカーのカメラ取得を止める。
        let prepared = {
            let _camera_guard = session::lock_camera_access();
            prepare_session()
        };
        let (converter, codec, catalog_json) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                log::error!("session setup failed: {error}");
                if reconnect_wait(&mut reconnect_backoff) {
                    continue;
                }
                ui::set_state(ui::STATE_STOPPED);
                continue;
            }
        };

        match configure_psram_thread_stack(1) {
            Ok(()) => log::info!("session thread stack will be allocated from PSRAM"),
            Err(error) => log::warn!("{error}; using the default pthread stack allocation"),
        }

        let handle = match thread::Builder::new()
            .name("tab5-moq".to_owned())
            .stack_size(SESSION_THREAD_STACK_SIZE)
            .spawn(move || -> Result<(), String> {
                log_heap("session thread start");
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|error| {
                        format!("tokio current-thread runtime build failed: {error}")
                    })?;
                log::info!(
                    "tokio current-thread runtime: built (session_thread_stack_bytes={})",
                    SESSION_THREAD_STACK_SIZE
                );
                runtime.block_on(session::run(catalog_json, converter, codec))
            }) {
            Ok(handle) => handle,
            Err(error) => {
                log::error!("failed to spawn the session thread: {error}");
                if reconnect_wait(&mut reconnect_backoff) {
                    continue;
                }
                ui::set_state(ui::STATE_STOPPED);
                continue;
            }
        };

        let join_result = handle.join();
        let failure = match join_result {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(error),
            Err(_) => Some("session thread panicked".to_owned()),
        };
        if let Some(error) = failure {
            log::error!("session failed: {error}");
            if ui::current_state() == ui::STATE_PUBLISHING {
                // 一度配信まで到達したセッションの切断は、短い待ち時間から再開する。
                reconnect_backoff = RECONNECT_BACKOFF_INITIAL;
            }
            if ui::publish_requested() {
                ui::set_state(ui::STATE_CONNECTING);
                if reconnect_wait(&mut reconnect_backoff) {
                    log::info!("retrying MOQT session");
                    continue;
                }
            }
        } else {
            log::info!("publish session stopped");
        }
        reconnect_backoff = RECONNECT_BACKOFF_INITIAL;
        ui::set_state(ui::STATE_STOPPED);
        if !ui::publish_requested() {
            log::info!("session stopped by user");
        }
    }
}

/// 配信セッションで使うカメラと音声エンコーダーを初期化する
fn init_encoders() -> Result<(), String> {
    let config = video::VideoConfig {
        fps: session::VIDEO_FPS,
        bitrate: session::VIDEO_BITRATE,
        gop: session::VIDEO_GOP,
        qp_min: session::VIDEO_QP_MIN,
        qp_max: session::VIDEO_QP_MAX,
        width: session::VIDEO_WIDTH as u16,
        height: session::VIDEO_HEIGHT as u16,
    };
    if let Err(error) = video::init_with_config(&config) {
        return Err(format!("camera/H.264 initialization failed: {error}"));
    }
    log::info!(
        "camera and H.264 initialized: {}x{} @ {} fps, {} bps, GOP {}",
        session::VIDEO_WIDTH,
        session::VIDEO_HEIGHT,
        session::VIDEO_FPS,
        session::VIDEO_BITRATE,
        session::VIDEO_GOP
    );
    // このボードの ISP は AWB の行列値が範囲外になりうるが、映像の取得と H.264
    // エンコードは継続する。同じエラーが毎秒何行も出るため、カメラ初期化後は
    // ISP のログだけを抑える。
    quiet_isp_logs();
    log_heap("after camera/H.264 init");

    if let Err(error) = audio::init() {
        let _ = video::deinit();
        return Err(format!("audio initialization failed: {error}"));
    }
    log::info!(
        "audio initialized: {} Hz / {} ch / {} bps Opus",
        audio::sample_rate(),
        audio::channels(),
        audio::bitrate()
    );
    log_heap("after audio init");
    Ok(())
}

/// 次の MOQT セッション試行に向けてカタログと H.264 変換器を準備する
fn prepare_session() -> Result<(H264Converter, String, Vec<u8>), String> {
    let mut converter = H264Converter::new();
    let codec = capture_initial_h264_config(&mut converter)?;
    let Some(avc_config) = converter.avc_config() else {
        return Err("H.264 SPS / PPS did not produce an avcC".to_owned());
    };
    log_heap("after first H.264 frame");
    let catalog_json = session::build_catalog(&codec, avc_config)?;
    log::info!(
        "MSF catalog ready: codec={codec} avcC={} bytes={}",
        avc_config.len(),
        catalog_json.len()
    );
    log::info!(
        "MSF catalog JSON: {}",
        String::from_utf8_lossy(&catalog_json)
    );
    Ok((converter, codec, catalog_json))
}

/// 再接続までの待ち時間を置く。待機中に配信停止が指示されたら false を返す。
fn reconnect_wait(backoff: &mut Duration) -> bool {
    if !ui::publish_requested() {
        return false;
    }
    log::info!("reconnecting in {} ms", backoff.as_millis());
    let deadline = Instant::now() + *backoff;
    while Instant::now() < deadline {
        if !ui::publish_requested() {
            return false;
        }
        thread::sleep(Duration::from_millis(50));
    }
    *backoff = (*backoff * 2).min(RECONNECT_BACKOFF_MAX);
    ui::publish_requested()
}

/// カメラから最初のフレームを取得し、SPS / PPS から codec 文字列を作る
fn capture_initial_h264_config(converter: &mut H264Converter) -> Result<String, String> {
    for attempt in 1..=5 {
        // 配信を再開するときは、エンコーダーが GOP の途中でも SPS / PPS 付きの
        // IDR をすぐ得られるよう、この最初のフレームを IDR に固定する。
        if let Err(error) = session::force_video_keyframe() {
            log::warn!("{error}");
        }
        let frame =
            video::encode_one().map_err(|error| format!("camera/H.264 encode failed: {error}"))?;
        if frame.data.is_null() || frame.length == 0 {
            return Err("camera/H.264 encode returned an empty frame".to_owned());
        }
        let data = unsafe { std::slice::from_raw_parts(frame.data, frame.length as usize) };
        match converter.convert(data, frame.frame_type) {
            Ok(converted) => {
                let codec = converter
                    .codec()
                    .ok_or_else(|| "H.264 SPS did not produce a codec string".to_owned())?;
                log::info!(
                    "initial H.264 frame: length={} encode_us={} keyframe={} codec={} avcC={} bytes",
                    frame.length,
                    frame.encode_us,
                    converted.is_keyframe,
                    codec,
                    converter.avc_config().map_or(0, <[u8]>::len)
                );
                return Ok(codec.to_owned());
            }
            Err(error) => {
                log::warn!("initial H.264 frame conversion failed (attempt {attempt}/5): {error}");
            }
        }
    }
    Err("failed to read the H.264 SPS / PPS from the camera".to_owned())
}
