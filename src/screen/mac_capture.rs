use super::{Bounds, RemoteResolution, encoding_options, fit_size, unpack_bgra};
use anyhow::{Context, Result, ensure};
use image::RgbaImage;
use screencapturekit::{CVPixelBuffer, cm::SCFrameStatus, prelude::*};
use std::{
    ffi::c_void,
    ptr::NonNull,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

unsafe extern "C" {
    fn ery_remote_display_open(
        virtual_screen: bool,
        cover: bool,
        display: *mut u32,
        excluded: *mut u32,
    ) -> *mut c_void;
    fn ery_remote_display_close(handle: *mut c_void);
    fn ery_remote_display_stopped(handle: *mut c_void) -> bool;
    fn ery_remote_display_extended(display: u32) -> bool;
}

pub(super) struct DisplaySession(NonNull<c_void>);

#[derive(Clone, Copy)]
pub(super) struct Target {
    pub id: u32,
    pub extended: bool,
    cover_window: u32,
}

impl DisplaySession {
    pub(super) fn open(display: Option<u32>, cover: bool) -> Result<(Self, Target)> {
        let mut target = Target {
            id: display.unwrap_or_default(),
            extended: display.is_none(),
            cover_window: 0,
        };
        let handle = unsafe {
            ery_remote_display_open(
                target.extended,
                cover,
                &mut target.id,
                &mut target.cover_window,
            )
        };
        let session = Self(
            NonNull::new(handle)
                .context("无法创建所选的虚拟屏或内建屏遮罩，请检查 Mac 的显示器设置")?,
        );
        ensure!(
            target.id != 0 && (!cover || target.cover_window != 0),
            "屏幕共享初始化失败"
        );
        Ok((session, target))
    }

    pub(super) fn stopped(&self) -> bool {
        unsafe { ery_remote_display_stopped(self.0.as_ptr()) }
    }
}

impl Drop for DisplaySession {
    fn drop(&mut self) {
        unsafe { ery_remote_display_close(self.0.as_ptr()) };
    }
}

impl Target {
    pub(super) fn available(self) -> bool {
        !self.extended || unsafe { ery_remote_display_extended(self.id) }
    }

    pub(super) fn requires_stream(self) -> bool {
        self.extended || self.cover_window != 0
    }
}

#[derive(Default)]
struct Latest {
    frame: Option<CVPixelBuffer>,
    error: Option<String>,
    paused: bool,
}

pub(super) struct Capture {
    stream: SCStream,
    latest: Arc<Mutex<Latest>>,
    source: (u32, u32),
    size: (u32, u32),
    first_deadline: Option<Instant>,
    paused: bool,
}

fn output_size(source: (u32, u32), resolution: RemoteResolution) -> (u32, u32) {
    let (long, short, _) = encoding_options(resolution).1[0];
    fit_size(source, long, short)
}

fn configuration((width, height): (u32, u32)) -> SCStreamConfiguration {
    SCStreamConfiguration::new()
        .with_width(width)
        .with_height(height)
        .with_scales_to_fit(true)
        .with_shows_cursor(false)
        .with_pixel_format(PixelFormat::BGRA)
        .with_queue_depth(3)
        .with_minimum_frame_interval(&CMTime::new(1, 60))
}

impl Capture {
    pub(super) fn start(
        monitor: &xcap::Monitor,
        bounds: Bounds,
        resolution: RemoteResolution,
        target: Target,
    ) -> Result<Self> {
        let display_id = monitor.id()?;
        let scale = monitor.scale_factor()?.max(1.0);
        let source = (
            (bounds.2 as f32 * scale).round() as u32,
            (bounds.3 as f32 * scale).round() as u32,
        );
        let size = output_size(source, resolution);
        let content = SCShareableContent::get()?;
        let display = content
            .displays()
            .into_iter()
            .find(|display| display.display_id() == display_id)
            .context("找不到所选的共享显示器")?;
        let windows = content.windows();
        let excluded: Vec<_> = windows
            .iter()
            .filter(|window| target.cover_window != 0 && window.window_id() == target.cover_window)
            .collect();
        ensure!(
            target.extended || target.cover_window == 0 || excluded.len() == 1,
            "无法从共享画面排除本机遮罩，请重新连接"
        );
        let filter = SCContentFilter::create()
            .with_display(&display)
            .with_excluding_windows(&excluded)
            .build();
        let latest = Arc::new(Mutex::new(Latest::default()));
        let errors = latest.clone();
        let handler = ErrorHandler::new(move |error| {
            errors.lock().unwrap().error = Some(error.to_string());
        });
        let mut stream = SCStream::new_with_delegate(&filter, &configuration(size), handler);
        let output = latest.clone();
        let worker = thread::current();
        let registration = stream.add_output_handler(
            move |sample: CMSampleBuffer, _kind: SCStreamOutputType| {
                match sample.frame_status() {
                    Some(SCFrameStatus::Idle) => return,
                    Some(SCFrameStatus::Stopped) => {
                        output.lock().unwrap().error = Some("系统已停止屏幕共享".into());
                    }
                    Some(SCFrameStatus::Suspended | SCFrameStatus::Blank) => {
                        let mut latest = output.lock().unwrap();
                        latest.paused = true;
                        latest.frame = None;
                    }
                    _ => {
                        let Some(frame) = sample.image_buffer() else {
                            return;
                        };
                        output.lock().unwrap().frame = Some(frame);
                    }
                }
                worker.unpark();
            },
            SCStreamOutputType::Screen,
        );
        ensure!(registration.is_some(), "无法注册屏幕输出");
        stream.start_capture()?;
        Ok(Self {
            stream,
            latest,
            source,
            size,
            first_deadline: Some(Instant::now() + Duration::from_secs(2)),
            paused: false,
        })
    }

    pub(super) fn first_frame_overdue(&self) -> bool {
        self.first_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    pub(super) fn has_pending(&self) -> bool {
        let latest = self.latest.lock().unwrap();
        latest.frame.is_some() || latest.paused
    }

    pub(super) fn paused(&self) -> bool {
        self.paused
    }

    pub(super) fn read(&mut self, resolution: RemoteResolution) -> Result<Option<RgbaImage>> {
        let size = output_size(self.source, resolution);
        if size != self.size {
            self.stream.update_configuration(&configuration(size))?;
            self.size = size;
            self.first_deadline = Some(Instant::now() + Duration::from_secs(2));
        }
        let mut latest = self.latest.lock().unwrap();
        if let Some(error) = latest.error.take() {
            anyhow::bail!(error);
        }
        if std::mem::take(&mut latest.paused) {
            self.paused = true;
            self.first_deadline = None;
            return Ok(None);
        }
        let Some(frame) = latest.frame.take() else {
            return Ok(None);
        };
        drop(latest);
        if frame.width() != size.0 as usize || frame.height() != size.1 as usize {
            return Ok(None);
        }
        ensure!(
            frame.pixel_format() == u32::from_be_bytes(*b"BGRA"),
            "未知屏幕像素格式"
        );
        let lock = frame
            .lock_read_only()
            .map_err(|code| anyhow::anyhow!("无法读取屏幕帧（{code}）"))?;
        let image = unpack_bgra(lock.as_slice(), lock.bytes_per_row(), size)?;
        self.paused = false;
        self.first_deadline = None;
        Ok(Some(image))
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.stream.stop_capture();
    }
}
