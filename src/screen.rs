use crate::{
    network::MediaSender,
    remote_input::InputState,
    remote_session::{RemoteDesk, RemoteToken},
    wire::{ClearFrame, MAX_SCREEN, Packet, RemoteResolution, ScreenPoint},
};
use image::{RgbaImage, imageops::FilterType};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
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
        clear: bool,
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
                    let input_worker = std::thread::Builder::new()
                        .name("remote-desktop-input".into())
                        .spawn({
                            let desk = desk.clone();
                            let stop = stop.clone();
                            move || {
                                let mut input = InputState::default();
                                desk.lock()
                                    .unwrap()
                                    .register_input_worker(token, std::thread::current());
                                while !stop.load(Ordering::Acquire) {
                                    let mut desk = desk.lock().unwrap();
                                    if !desk.apply_input(token, |event| {
                                        input.apply(event, initial_bounds)
                                    }) {
                                        break;
                                    }
                                    if clear {
                                        desk.send_cursor(token, screen_point(initial_bounds));
                                    }
                                    drop(desk);
                                    std::thread::park_timeout(Duration::from_millis(16));
                                }
                            }
                        });
                    let input_worker = match input_worker {
                        Ok(worker) => worker,
                        Err(error) => {
                            desk.lock().unwrap().end(
                                token,
                                &format!("无法启动键鼠处理：{error}"),
                                true,
                            );
                            return;
                        }
                    };
                    let result =
                        stream_remote(&monitor, initial_bounds, &desk, token, &stop, clear);
                    if let Err(error) = result {
                        desk.lock()
                            .unwrap()
                            .end(token, &format!("屏幕采集失败：{error:#}"), true);
                    }
                    input_worker.thread().unpark();
                    let _ = input_worker.join();
                }
            })?;
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }
}

type Bounds = (i32, i32, u32, u32);

fn stream_remote(
    monitor: &xcap::Monitor,
    bounds: Bounds,
    desk: &Mutex<RemoteDesk>,
    token: RemoteToken,
    stop: &AtomicBool,
    clear: bool,
) -> anyhow::Result<()> {
    let period = Duration::from_millis(if clear { 33 } else { 55 });
    let refresh = Duration::from_secs(2);
    let mut cached: Option<(RemoteResolution, RgbaImage, Arc<ClearFrame>)> = None;
    let mut last_sent = Instant::now();
    while !stop.load(Ordering::Acquire) && desk.lock().unwrap().capture() == Some(token) {
        let start = Instant::now();
        if clear {
            let resolution = desk.lock().unwrap().capture_resolution(token);
            let Some(resolution) = resolution else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            anyhow::ensure!(monitor_bounds(monitor)? == bounds, "显示器位置或大小已更改");
            let image = monitor.capture_image()?;
            if let Some((previous_resolution, previous, frame)) = &cached
                && resolution == *previous_resolution
                && &image == previous
            {
                if last_sent.elapsed() >= refresh {
                    desk.lock().unwrap().send_clear_frame(token, frame.clone());
                    last_sent = Instant::now();
                }
            } else {
                let jpeg = clear_jpeg(&image, resolution)?;
                let frame = Arc::new(ClearFrame { jpeg });
                desk.lock().unwrap().send_clear_frame(token, frame.clone());
                cached = Some((resolution, image, frame));
                last_sent = Instant::now();
            }
        } else {
            anyhow::ensure!(monitor_bounds(monitor)? == bounds, "显示器位置或大小已更改");
            let frame = jpeg_at(monitor.capture_image()?, screen_point(bounds))?;
            anyhow::ensure!(frame.len() <= MAX_SCREEN, "画面超过大小限制");
            desk.lock().unwrap().send_frame(token, frame);
        }
        std::thread::sleep(period.saturating_sub(start.elapsed()));
    }
    Ok(())
}

fn monitor_bounds(monitor: &xcap::Monitor) -> xcap::XCapResult<Bounds> {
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
    jpeg_at(
        monitor.capture_image()?,
        monitor_bounds(monitor).ok().and_then(screen_point),
    )
}

fn jpeg_at(picture: RgbaImage, cursor: Option<ScreenPoint>) -> anyhow::Result<Vec<u8>> {
    let picture = image::DynamicImage::ImageRgba8(picture);
    let mut picture = if picture.width() > 1920 || picture.height() > 1200 {
        picture.resize(1920, 1200, FilterType::Triangle).into_rgb8()
    } else {
        picture.into_rgb8()
    };
    if let Some([x, y]) = cursor {
        let scale = |axis, pixels| ((u32::from(axis) * (pixels - 1)) / u32::from(u16::MAX)) as i32;
        let (x, y) = (scale(x, picture.width()), scale(y, picture.height()));
        pointer_shape(&mut picture, x, y);
    }
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 78).encode_image(&picture)?;
    Ok(bytes)
}

fn clear_jpeg(picture: &RgbaImage, resolution: RemoteResolution) -> anyhow::Result<Vec<u8>> {
    let (budget, candidates) = match resolution {
        RemoteResolution::Smooth => (256 * 1024, &[(1280, 720, 70), (800, 450, 60)][..]),
        RemoteResolution::Balanced => (
            384 * 1024,
            &[(1600, 900, 78), (1280, 720, 70), (800, 450, 60)][..],
        ),
        RemoteResolution::Sharp => (
            512 * 1024,
            &[
                (1920, 1080, 82),
                (1600, 900, 78),
                (1280, 720, 70),
                (800, 450, 60),
            ][..],
        ),
    };
    let mut bytes = Vec::new();
    for &(long, short, quality) in candidates {
        let (width, height) = picture.dimensions();
        let (max_width, max_height) = if width >= height {
            (long, short)
        } else {
            (short, long)
        };
        let scale = (f64::from(max_width) / f64::from(width))
            .min(f64::from(max_height) / f64::from(height));
        let resized;
        let source = if scale < 1.0 {
            resized = image::imageops::thumbnail(
                picture,
                ((f64::from(width) * scale).round() as u32).max(1),
                ((f64::from(height) * scale).round() as u32).max(1),
            );
            &resized
        } else {
            picture
        };
        bytes.clear();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality)
            .encode_image(source)?;
        if bytes.len() <= budget {
            return Ok(bytes);
        }
    }
    anyhow::bail!("画面超过大小限制")
}

fn screen_point((left, top, width, height): Bounds) -> Option<ScreenPoint> {
    let (x, y) = pointer()?;
    let normalize = |offset: f64, extent: u32| {
        (offset >= 0.0 && offset < f64::from(extent)).then(|| {
            let ratio = (offset / f64::from(extent.saturating_sub(1).max(1))).min(1.0);
            (ratio * f64::from(u16::MAX)).round() as u16
        })
    };
    Some([
        normalize(x - f64::from(left), width)?,
        normalize(y - f64::from(top), height)?,
    ])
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_jpeg_preserves_small_displays_and_caps_large_frames() -> anyhow::Result<()> {
        for (resolution, source, expected) in [
            (RemoteResolution::Sharp, (1280, 720), (1280, 720)),
            (RemoteResolution::Smooth, (1920, 1080), (1280, 720)),
            (RemoteResolution::Balanced, (3840, 2160), (1600, 900)),
            (RemoteResolution::Balanced, (1440, 2560), (900, 1600)),
            (RemoteResolution::Sharp, (2560, 1440), (1920, 1080)),
        ] {
            let picture =
                RgbaImage::from_pixel(source.0, source.1, image::Rgba([96, 128, 160, 255]));
            let encoded = clear_jpeg(&picture, resolution)?;
            let decoded = crate::clipboard::decode(
                &encoded,
                image::ImageFormat::Jpeg,
                crate::wire::MAX_REMOTE_DIMENSION,
            )?;
            assert_eq!(decoded.dimensions(), expected);
        }
        Ok(())
    }
}
