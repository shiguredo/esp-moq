//! V4L2 の mmap バッファーを使ったカメラのフレーム取得

use core::ffi::{c_int, c_void};
use std::time::Duration;

use esp_idf_svc::sys;
use esp_idf_svc::sys::esp_video as v4l2;

use crate::Error;

const IOC_OUT: u32 = 0x4000_0000;
const IOC_IN: u32 = 0x8000_0000;
const IOC_INOUT: u32 = IOC_IN | IOC_OUT;

const fn ioc(dir: u32, nr: u32, size: usize) -> c_int {
    (dir | (((size as u32) & 0x7f) << 16) | ((b'V' as u32) << 8) | nr) as c_int
}

const fn vidioc_querycap() -> c_int {
    ioc(IOC_OUT, 0, core::mem::size_of::<v4l2::v4l2_capability>())
}
const fn vidioc_g_fmt() -> c_int {
    ioc(IOC_INOUT, 4, core::mem::size_of::<v4l2::v4l2_format>())
}
const fn vidioc_s_fmt() -> c_int {
    ioc(IOC_INOUT, 5, core::mem::size_of::<v4l2::v4l2_format>())
}
const fn vidioc_reqbufs() -> c_int {
    ioc(
        IOC_INOUT,
        8,
        core::mem::size_of::<v4l2::v4l2_requestbuffers>(),
    )
}
const fn vidioc_querybuf() -> c_int {
    ioc(IOC_INOUT, 9, core::mem::size_of::<v4l2::v4l2_buffer>())
}
const fn vidioc_qbuf() -> c_int {
    ioc(IOC_INOUT, 15, core::mem::size_of::<v4l2::v4l2_buffer>())
}
const fn vidioc_dqbuf() -> c_int {
    ioc(IOC_INOUT, 17, core::mem::size_of::<v4l2::v4l2_buffer>())
}
const fn vidioc_streamon() -> c_int {
    ioc(IOC_IN, 18, core::mem::size_of::<c_int>())
}
const fn vidioc_streamoff() -> c_int {
    ioc(IOC_IN, 19, core::mem::size_of::<c_int>())
}
/// esp_video 独自の ioctl: DQBUF のタイムアウトを設定する
const fn vidioc_s_dqbuf_timeout() -> c_int {
    ioc(IOC_INOUT, 198, core::mem::size_of::<sys::timeval>())
}

/// V4L2_PIX_FMT_YUV420 の値 (fourcc)
fn v4l2_pix_fmt_yuv420() -> u32 {
    // 'YU12' (V4L2_PIX_FMT_YUV420) = ('Y' | ('U' << 8) | ('1' << 16) | ('2' << 24))
    u32::from_le_bytes(*b"YU12")
}

/// 取得した 1 フレーム
///
/// `data` は V4L2 の mmap バッファーを指す。次の取得または
/// [`Capture::requeue`] までに読み終えること。
pub struct Frame<'a> {
    /// フレームのデータ (V4L2 の mmap バッファー)
    pub data: &'a [u8],
    /// 最初のフレームを待った時間 (マイクロ秒)
    pub wait_us: u32,
    /// 古いフレームを捨てるのに要した時間 (マイクロ秒)
    pub drain_us: u32,
    /// 捨てた古いフレームの数
    pub drained_frames: u32,
}

/// mmap した V4L2 のバッファー
struct MappedBuffer {
    data: *mut u8,
    length: usize,
}

/// V4L2 のビデオキャプチャデバイス
///
/// 生成すると mmap バッファーを用意してストリーミングを開始する。
/// 破棄時には STREAMOFF、munmap、REQBUFS(0)、close を行う。
pub struct Capture {
    fd: c_int,
    buffers: Vec<MappedBuffer>,
    held: Option<v4l2::v4l2_buffer>,
    streaming: bool,
}

// fd と mmap バッファーは 1 スレッドから順に使う前提。
unsafe impl Send for Capture {}

impl Capture {
    /// デバイスを開き、YUV420 のフォーマットと mmap バッファーを設定して
    /// ストリーミングを開始する
    ///
    /// `buffer_count` は要求するバッファー数 (1 以上)。
    /// 失敗したときは途中まで確保したものを解放して [`Error`] を返す。
    pub fn open(device: &str, buffer_count: usize) -> Result<Self, Error> {
        if buffer_count == 0 {
            return Err(Error::InvalidState(
                "camera buffer count must be greater than zero",
            ));
        }
        let path = std::ffi::CString::new(device)
            .map_err(|_| Error::InvalidState("camera device name contains a NUL byte"))?;
        let fd = unsafe { sys::open(path.as_ptr(), sys::O_RDONLY as c_int) };
        if fd < 0 {
            return Err(Error::Io {
                operation: "open",
                source: std::io::Error::last_os_error(),
            });
        }

        // ここから先で失敗したときは、この構造体の Drop が後始末する。
        let mut capture = Capture {
            fd,
            buffers: Vec::new(),
            held: None,
            streaming: false,
        };
        capture.query_capability()?;
        capture.set_timeout(Duration::from_secs(5))?;
        capture.set_format_yuv420()?;
        capture.request_buffers(buffer_count)?;
        capture.start_streaming()?;
        Ok(capture)
    }

    /// MIPI-CSI カメラの V4L2 デバイスを開く
    ///
    /// デバイス名は esp_video の `ESP_VIDEO_MIPI_CSI_DEVICE_NAME` と同じ。
    pub fn open_csi(buffer_count: usize) -> Result<Self, Error> {
        let name = v4l2::ESP_VIDEO_MIPI_CSI_DEVICE_NAME;
        let device = core::str::from_utf8(&name[..name.len() - 1])
            .map_err(|_| Error::InvalidState("invalid camera device name"))?;
        Self::open(device, buffer_count)
    }

    /// DQBUF のタイムアウトを設定する
    ///
    /// `Duration::ZERO` で待たずに戻る。既定は [`Capture::open`] で 5 秒に設定される。
    pub fn set_timeout(&mut self, timeout: Duration) -> Result<(), Error> {
        let timeval = sys::timeval {
            tv_sec: timeout.as_secs() as _,
            tv_usec: timeout.subsec_micros() as _,
        };
        self.ioctl(
            vidioc_s_dqbuf_timeout(),
            "VIDIOC_S_DQBUF_TIMEOUT",
            &timeval as *const _ as *mut c_void,
        )
    }

    /// ブロッキングで 1 フレーム取得する (取得したフレームは [`Capture::requeue`] で返す)
    pub fn dequeue(&mut self) -> Result<Frame<'_>, Error> {
        if self.held.is_some() {
            return Err(Error::InvalidState("camera frame is still held"));
        }
        let wait_start_us = unsafe { sys::esp_timer_get_time() };
        let buffer = self.dequeue_buffer()?;
        let wait_us = (unsafe { sys::esp_timer_get_time() } - wait_start_us) as u32;
        self.frame_from_buffer(buffer, wait_us, 0, 0)
    }

    /// キューにたまっている古いフレームを読み捨てて、最新のフレームを取得する
    ///
    /// 最初のフレームは設定済みのタイムアウトで待ち、そのあとはタイムアウト 0 で
    /// 取得できる分を読み捨てる。捨てたフレームはそのつど V4L2 へ返す。
    /// 捨てたフレームの数は [`Frame::drained_frames`] に入る。
    pub fn dequeue_latest(&mut self) -> Result<Frame<'_>, Error> {
        if self.held.is_some() {
            return Err(Error::InvalidState("camera frame is still held"));
        }
        let wait_start_us = unsafe { sys::esp_timer_get_time() };
        let mut buffer = self.dequeue_buffer()?;
        let wait_us = (unsafe { sys::esp_timer_get_time() } - wait_start_us) as u32;

        let drain_start_us = unsafe { sys::esp_timer_get_time() };
        let mut drained_frames = 0usize;
        if let Err(error) = self.set_timeout(Duration::ZERO) {
            log::warn!("failed to set zero DQBUF timeout: {error}");
        } else {
            loop {
                match self.dequeue_buffer() {
                    Ok(newer) => {
                        let mut old = buffer;
                        if let Err(error) = self.ioctl(
                            vidioc_qbuf(),
                            "VIDIOC_QBUF",
                            &mut old as *mut _ as *mut c_void,
                        ) {
                            log::warn!("VIDIOC_QBUF while draining failed: {error}");
                            buffer = newer;
                            break;
                        }
                        buffer = newer;
                        drained_frames += 1;
                    }
                    Err(error) => {
                        // 取得できるフレームが無くなった (ETIMEDOUT / EAGAIN / EWOULDBLOCK)
                        if !is_no_more_frames(&error) {
                            log::warn!("VIDIOC_DQBUF while draining failed: {error}");
                        }
                        break;
                    }
                }
            }
            if let Err(error) = self.set_timeout(Duration::from_secs(3600)) {
                log::warn!("failed to restore blocking DQBUF timeout: {error}");
            }
        }
        let drain_us = (unsafe { sys::esp_timer_get_time() } - drain_start_us) as u32;

        self.frame_from_buffer(buffer, wait_us, drain_us, drained_frames as u32)
    }

    /// 取得したフレームを V4L2 へ返す
    pub fn requeue(&mut self) -> Result<(), Error> {
        let Some(mut buffer) = self.held.take() else {
            return Err(Error::InvalidState("no camera frame is held"));
        };
        self.ioctl(
            vidioc_qbuf(),
            "VIDIOC_QBUF",
            &mut buffer as *mut _ as *mut c_void,
        )
    }

    /// DQBUF を 1 回呼ぶ
    fn dequeue_buffer(&mut self) -> Result<v4l2::v4l2_buffer, Error> {
        let mut buffer: v4l2::v4l2_buffer = unsafe { core::mem::zeroed() };
        buffer.type_ = v4l2::v4l2_buf_type_V4L2_BUF_TYPE_VIDEO_CAPTURE;
        buffer.memory = v4l2::v4l2_memory_V4L2_MEMORY_MMAP;
        self.ioctl(
            vidioc_dqbuf(),
            "VIDIOC_DQBUF",
            &mut buffer as *mut _ as *mut c_void,
        )?;
        Ok(buffer)
    }

    /// 取得したバッファーを保持して [`Frame`] を作る
    fn frame_from_buffer(
        &mut self,
        buffer: v4l2::v4l2_buffer,
        wait_us: u32,
        drain_us: u32,
        drained_frames: u32,
    ) -> Result<Frame<'_>, Error> {
        let index = buffer.index as usize;
        let Some(mapped) = self.buffers.get(index) else {
            let mut buffer = buffer;
            let _ = self.ioctl(
                vidioc_qbuf(),
                "VIDIOC_QBUF",
                &mut buffer as *mut _ as *mut c_void,
            );
            return Err(Error::InvalidState("invalid camera buffer index"));
        };
        let length = if buffer.bytesused > 0 {
            buffer.bytesused as usize
        } else {
            mapped.length
        };
        if length == 0 {
            let mut buffer = buffer;
            let _ = self.ioctl(
                vidioc_qbuf(),
                "VIDIOC_QBUF",
                &mut buffer as *mut _ as *mut c_void,
            );
            return Err(Error::InvalidState("camera frame has zero bytes"));
        }
        let data = unsafe { core::slice::from_raw_parts(mapped.data, length) };
        self.held = Some(buffer);
        Ok(Frame {
            data,
            wait_us,
            drain_us,
            drained_frames,
        })
    }

    /// VIDIOC_QUERYCAP でドライバーとカード名をログに出す
    fn query_capability(&mut self) -> Result<(), Error> {
        let mut capability: v4l2::v4l2_capability = unsafe { core::mem::zeroed() };
        self.ioctl(
            vidioc_querycap(),
            "VIDIOC_QUERYCAP",
            &mut capability as *mut _ as *mut c_void,
        )?;
        log::info!(
            "camera card={} driver={}",
            c_str_field(&capability.card),
            c_str_field(&capability.driver)
        );
        Ok(())
    }

    /// フォーマットを YUV420 に設定する
    fn set_format_yuv420(&mut self) -> Result<(), Error> {
        let mut format: v4l2::v4l2_format = unsafe { core::mem::zeroed() };
        format.type_ = v4l2::v4l2_buf_type_V4L2_BUF_TYPE_VIDEO_CAPTURE;
        self.ioctl(
            vidioc_g_fmt(),
            "VIDIOC_G_FMT",
            &mut format as *mut _ as *mut c_void,
        )?;
        format.fmt.pix.pixelformat = v4l2_pix_fmt_yuv420();
        self.ioctl(
            vidioc_s_fmt(),
            "VIDIOC_S_FMT(YUV420)",
            &mut format as *mut _ as *mut c_void,
        )?;
        unsafe {
            log::info!(
                "camera format: width={} height={} pixel=0x{:08x}",
                format.fmt.pix.width,
                format.fmt.pix.height,
                format.fmt.pix.pixelformat
            );
        }
        Ok(())
    }

    /// mmap バッファーを要求して確保し、キューへ入れる
    fn request_buffers(&mut self, buffer_count: usize) -> Result<(), Error> {
        let mut request = v4l2::v4l2_requestbuffers {
            count: buffer_count as u32,
            type_: v4l2::v4l2_buf_type_V4L2_BUF_TYPE_VIDEO_CAPTURE,
            memory: v4l2::v4l2_memory_V4L2_MEMORY_MMAP,
            ..unsafe { core::mem::zeroed() }
        };
        self.ioctl(
            vidioc_reqbufs(),
            "VIDIOC_REQBUFS",
            &mut request as *mut _ as *mut c_void,
        )?;
        if request.count < 1 {
            return Err(Error::InvalidState("no camera buffer was allocated"));
        }
        let count = (request.count as usize).min(buffer_count);
        log::info!(
            "camera buffers: requested={} mapped={}",
            buffer_count,
            count
        );
        for index in 0..count {
            let mut buffer: v4l2::v4l2_buffer = unsafe { core::mem::zeroed() };
            buffer.type_ = v4l2::v4l2_buf_type_V4L2_BUF_TYPE_VIDEO_CAPTURE;
            buffer.memory = v4l2::v4l2_memory_V4L2_MEMORY_MMAP;
            buffer.index = index as u32;
            self.ioctl(
                vidioc_querybuf(),
                "VIDIOC_QUERYBUF",
                &mut buffer as *mut _ as *mut c_void,
            )?;
            let address = unsafe {
                v4l2::mmap(
                    core::ptr::null_mut(),
                    buffer.length as usize,
                    (v4l2::PROT_READ | v4l2::PROT_WRITE) as c_int,
                    v4l2::MAP_SHARED as c_int,
                    self.fd,
                    buffer.m.offset as i32,
                )
            };
            if address == usize::MAX as *mut c_void {
                return Err(Error::Io {
                    operation: "mmap",
                    source: std::io::Error::last_os_error(),
                });
            }
            self.buffers.push(MappedBuffer {
                data: address as *mut u8,
                length: buffer.length as usize,
            });
            self.ioctl(
                vidioc_qbuf(),
                "VIDIOC_QBUF",
                &mut buffer as *mut _ as *mut c_void,
            )?;
        }
        Ok(())
    }

    /// ストリーミングを開始する
    fn start_streaming(&mut self) -> Result<(), Error> {
        let mut buf_type: c_int = v4l2::v4l2_buf_type_V4L2_BUF_TYPE_VIDEO_CAPTURE as c_int;
        self.ioctl(
            vidioc_streamon(),
            "VIDIOC_STREAMON",
            &mut buf_type as *mut _ as *mut c_void,
        )?;
        self.streaming = true;
        log::info!("camera streaming started");
        Ok(())
    }

    /// ioctl を呼び、失敗したら [`Error::Io`] を返す
    fn ioctl(
        &self,
        request: c_int,
        operation: &'static str,
        arg: *mut c_void,
    ) -> Result<(), Error> {
        if unsafe { sys::ioctl(self.fd, request, arg) } != 0 {
            return Err(Error::Io {
                operation,
                source: std::io::Error::last_os_error(),
            });
        }
        Ok(())
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if self.fd < 0 {
            return;
        }
        if self.streaming {
            let mut buf_type: c_int = v4l2::v4l2_buf_type_V4L2_BUF_TYPE_VIDEO_CAPTURE as c_int;
            if let Err(error) = self.ioctl(
                vidioc_streamoff(),
                "VIDIOC_STREAMOFF",
                &mut buf_type as *mut _ as *mut c_void,
            ) {
                log::warn!("{error}");
            }
            self.streaming = false;
        }
        for buffer in self.buffers.drain(..) {
            unsafe { v4l2::munmap(buffer.data as *mut c_void, buffer.length) };
        }
        let request = v4l2::v4l2_requestbuffers {
            count: 0,
            type_: v4l2::v4l2_buf_type_V4L2_BUF_TYPE_VIDEO_CAPTURE,
            memory: v4l2::v4l2_memory_V4L2_MEMORY_MMAP,
            ..unsafe { core::mem::zeroed() }
        };
        if let Err(error) = self.ioctl(
            vidioc_reqbufs(),
            "VIDIOC_REQBUFS(0)",
            &request as *const _ as *mut c_void,
        ) {
            log::warn!("{error}");
        }
        unsafe { sys::close(self.fd) };
        self.fd = -1;
    }
}

/// DQBUF が「取得できるフレームが無い」で返したか
fn is_no_more_frames(error: &Error) -> bool {
    let Error::Io { source, .. } = error else {
        return false;
    };
    let Some(errno) = source.raw_os_error() else {
        return false;
    };
    let errno = errno as u32;
    errno == v4l2::ETIMEDOUT || errno == v4l2::EAGAIN || errno == v4l2::EWOULDBLOCK
}

/// `char[N]` のフィールドを文字列にする
fn c_str_field(field: &[core::ffi::c_char]) -> String {
    let bytes: Vec<u8> = field
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}
