use crate::{
    network::MediaSender,
    remote_input::InputState,
    remote_session::{RemoteDesk, RemoteToken},
    wire::{MAX_SCREEN, Packet},
};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::watch;

pub struct ScreenCapture {
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl ScreenCapture {
    pub fn start(
        sender: MediaSender,
        mut requested: watch::Receiver<bool>,
        display: usize,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let worker = std::thread::spawn({
            let stop = stop.clone();
            move || {
                let mut monitor = None;
                let mut warned = false;
                while !stop.load(Ordering::Acquire) {
                    let start = std::time::Instant::now();
                    if *requested.borrow_and_update() {
                        if monitor.is_none() && !warned {
                            match xcap::Monitor::all().and_then(|list| {
                                list.into_iter()
                                    .nth(display.saturating_sub(1))
                                    .ok_or_else(|| xcap::XCapError::new("没有找到选择的显示器"))
                            }) {
                                Ok(found) => monitor = Some(found),
                                Err(error) => {
                                    sender.send(Packet::ScreenError(format!(
                                        "无法访问显示器：{error}"
                                    )));
                                    warned = true;
                                }
                            }
                        }
                        if let Some(monitor) = &monitor {
                            match jpeg(monitor) {
                                Ok(bytes) if bytes.len() <= MAX_SCREEN => {
                                    sender.send(Packet::Screen(bytes));
                                    warned = false;
                                }
                                Ok(_) => {}
                                Err(error) => {
                                    if !warned {
                                        sender.send(Packet::ScreenError(format!(
                                            "屏幕采集失败：{error:#}"
                                        )));
                                        warned = true;
                                    }
                                }
                            }
                        }
                    } else {
                        monitor = None;
                        warned = false;
                    }
                    std::thread::sleep(Duration::from_millis(55).saturating_sub(start.elapsed()));
                }
            }
        });
        Self {
            stop,
            worker: Some(worker),
        }
    }

    pub fn start_remote(
        desk: Arc<Mutex<RemoteDesk>>,
        token: RemoteToken,
        display_id: u32,
    ) -> anyhow::Result<Self> {
        use anyhow::Context;
        let stop = Arc::new(AtomicBool::new(false));
        let worker = std::thread::Builder::new()
            .name("remote-desktop-capture".into())
            .spawn({
                let stop = stop.clone();
                move || {
                    let get_monitor = || -> anyhow::Result<_> {
                        let monitor = xcap::Monitor::all()?
                            .into_iter()
                            .find(|monitor| monitor.id().is_ok_and(|id| id == display_id))
                            .context("没有找到选择的显示器")?;
                        let bounds = monitor_bounds(&monitor)?;
                        anyhow::ensure!(bounds.2 > 0 && bounds.3 > 0, "显示器不可用");
                        Ok((monitor, bounds))
                    };
                    let (monitor, initial_bounds) = match get_monitor() {
                        Ok(value) => value,
                        Err(error) => {
                            desk.lock().unwrap().end(
                                token,
                                &format!("屏幕采集失败：{error:#}"),
                                true,
                            );
                            return;
                        }
                    };
                    let mut input = InputState::default();
                    while !stop.load(Ordering::Acquire) {
                        let start = std::time::Instant::now();
                        if desk.lock().unwrap().capture() != Some(token) {
                            break;
                        }
                        let frame = (|| {
                            let current = monitor_bounds(&monitor)?;
                            anyhow::ensure!(current == initial_bounds, "显示器位置或大小已更改");
                            let frame = jpeg(&monitor)?;
                            anyhow::ensure!(frame.len() <= MAX_SCREEN, "画面超过大小限制");
                            Ok::<_, anyhow::Error>(frame)
                        })();
                        {
                            let mut desk = desk.lock().unwrap();
                            match frame {
                                Ok(frame) => desk.send_frame(token, frame),
                                Err(error) => {
                                    desk.end(token, &format!("屏幕采集失败：{error:#}"), true);
                                    break;
                                }
                            }
                            desk.apply_input(token, |event| input.apply(event, initial_bounds));
                        }
                        std::thread::sleep(
                            Duration::from_millis(55).saturating_sub(start.elapsed()),
                        );
                    }
                }
            })?;
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }
}

fn monitor_bounds(monitor: &xcap::Monitor) -> xcap::XCapResult<(i32, i32, u32, u32)> {
    Ok((
        monitor.x()?,
        monitor.y()?,
        monitor.width()?,
        monitor.height()?,
    ))
}
impl Drop for ScreenCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn jpeg(monitor: &xcap::Monitor) -> anyhow::Result<Vec<u8>> {
    let picture = image::DynamicImage::ImageRgba8(monitor.capture_image()?);
    let picture = if picture.width() > 1920 || picture.height() > 1200 {
        picture.resize(1920, 1200, image::imageops::FilterType::Triangle)
    } else {
        picture
    };
    let mut picture = picture.into_rgb8();
    if let Ok((width, height)) = monitor
        .width()
        .and_then(|width| monitor.height().map(|height| (width, height)))
        && let Ok((left, top)) = monitor
            .x()
            .and_then(|left| monitor.y().map(|top| (left, top)))
        && let Some((x, y)) = pointer()
    {
        let x = x - f64::from(left);
        let y = y - f64::from(top);
        if x >= 0.0 && x < f64::from(width) && y >= 0.0 && y < f64::from(height) {
            let x = (x * f64::from(picture.width()) / f64::from(width)) as i32;
            let y = (y * f64::from(picture.height()) / f64::from(height)) as i32;
            pointer_shape(&mut picture, x, y);
        }
    }
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 78).encode_image(&picture)?;
    Ok(bytes)
}

fn pointer_shape(picture: &mut image::RgbImage, left: i32, top: i32) {
    let rows = [
        "#",
        "##",
        "#.#",
        "#..#",
        "#...#",
        "#....#",
        "#.....#",
        "#......#",
        "#.......#",
        "#........#",
        "#.....####",
        "#..#..#",
        "#.# #..#",
        "##  #..#",
        "#    ##",
    ];
    for (row, pixels) in rows.iter().enumerate() {
        for (column, color) in pixels.bytes().enumerate() {
            let x = (left + column as i32) as u32;
            let y = (top + row as i32) as u32;
            if let Some(pixel) = picture.get_pixel_mut_checked(x, y) {
                match color {
                    b'#' => *pixel = image::Rgb([18; 3]),
                    b'.' => *pixel = image::Rgb([245; 3]),
                    _ => {}
                }
            }
        }
    }
}

#[cfg(windows)]
fn pointer() -> Option<(f64, f64)> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{CURSOR_SHOWING, CURSORINFO, GetCursorInfo};
    let mut cursor = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    (unsafe { GetCursorInfo(&mut cursor) } != 0 && cursor.flags == CURSOR_SHOWING).then_some((
        f64::from(cursor.ptScreenPos.x),
        f64::from(cursor.ptScreenPos.y),
    ))
}

#[cfg(target_os = "macos")]
fn pointer() -> Option<(f64, f64)> {
    use core_graphics::{
        event::CGEvent,
        event_source::{CGEventSource, CGEventSourceStateID},
    };
    let event =
        CGEvent::new(CGEventSource::new(CGEventSourceStateID::CombinedSessionState).ok()?).ok()?;
    let point = event.location();
    Some((point.x, point.y))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn pointer() -> Option<(f64, f64)> {
    None
}
