use crate::{
    network::MediaSender,
    remote_input::InputState,
    remote_session::{RemoteDesk, RemoteToken},
    wire::{
        ClearFrame, MAX_REGION_BYTES, MAX_REGION_PIXELS, MAX_SCREEN, Packet, RemoteResolution,
        ScreenPoint,
    },
};
use image::{ImageEncoder, RgbaImage, imageops::FilterType};
use std::borrow::Cow;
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
    let updates = desk
        .lock()
        .unwrap()
        .status()
        .is_some_and(|status| status.token == token && status.updates);
    let mut cached: Option<FrameCache> = None;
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
            if let Some(previous) = &mut cached
                && resolution == previous.resolution
                && image == previous.image
            {
                if updates && previous.refine && last_sent.elapsed() >= Duration::from_millis(550) {
                    previous.refine = false;
                    if let Some(frame) = previous.refined_frame()? {
                        desk.lock().unwrap().send_clear_frame(token, frame);
                        last_sent = Instant::now();
                    }
                } else if last_sent.elapsed() >= refresh {
                    let mut desk = desk.lock().unwrap();
                    if updates {
                        desk.send_unchanged(token);
                    } else {
                        desk.send_clear_frame(token, previous.frame.clone());
                    }
                    last_sent = Instant::now();
                }
            } else if updates
                && let Some(previous) = &mut cached
                && previous.resolution == resolution
                && let Some((origin, png)) = previous.region(&image)?
            {
                desk.lock().unwrap().send_region(token, origin, png);
                previous.image = image;
                last_sent = Instant::now();
            } else {
                let cache = FrameCache::new(image, resolution)?;
                desk.lock()
                    .unwrap()
                    .send_clear_frame(token, cache.frame.clone());
                cached = Some(cache);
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

fn encoding_options(resolution: RemoteResolution) -> (usize, &'static [(u32, u32, u8)]) {
    match resolution {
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
    }
}

struct FrameCache {
    resolution: RemoteResolution,
    image: RgbaImage,
    size: (u32, u32),
    frame: Arc<ClearFrame>,
    refine: bool,
}

fn scaled(image: &RgbaImage, (width, height): (u32, u32)) -> Cow<'_, RgbaImage> {
    if image.dimensions() == (width, height) {
        Cow::Borrowed(image)
    } else {
        Cow::Owned(image::imageops::thumbnail(image, width, height))
    }
}

impl FrameCache {
    fn new(image: RgbaImage, resolution: RemoteResolution) -> anyhow::Result<Self> {
        let (budget, candidates) = encoding_options(resolution);
        let (width, height) = image.dimensions();
        anyhow::ensure!(width > 0 && height > 0, "屏幕画面为空");
        let mut jpeg = Vec::new();
        for &(long, short, quality) in candidates {
            let (max_width, max_height) = if width >= height {
                (long, short)
            } else {
                (short, long)
            };
            let scale = (f64::from(max_width) / f64::from(width))
                .min(f64::from(max_height) / f64::from(height))
                .min(1.0);
            let size = (
                ((f64::from(width) * scale).round() as u32).max(1),
                ((f64::from(height) * scale).round() as u32).max(1),
            );
            jpeg.clear();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, quality)
                .encode_image(scaled(&image, size).as_ref())?;
            if jpeg.len() <= budget {
                return Ok(Self {
                    resolution,
                    image,
                    size,
                    frame: Arc::new(ClearFrame { jpeg }),
                    refine: resolution != RemoteResolution::Smooth,
                });
            }
        }
        anyhow::bail!("画面超过大小限制")
    }

    fn refined_frame(&self) -> anyhow::Result<Option<Arc<ClearFrame>>> {
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 92)
            .encode_image(scaled(&self.image, self.size).as_ref())?;
        Ok(
            (jpeg.len() <= encoding_options(self.resolution).0 && jpeg != self.frame.jpeg)
                .then(|| Arc::new(ClearFrame { jpeg })),
        )
    }

    fn region(&self, image: &RgbaImage) -> anyhow::Result<Option<([u16; 2], Vec<u8>)>> {
        if image.dimensions() != self.image.dimensions() {
            return Ok(None);
        }
        let (width, height) = image.dimensions();
        let stride = width as usize * 4;
        let rows = || {
            self.image
                .as_raw()
                .chunks_exact(stride)
                .zip(image.as_raw().chunks_exact(stride))
        };
        let Some(top) = rows().position(|(old, new)| old != new) else {
            return Ok(None);
        };
        let bottom = rows().rposition(|(old, new)| old != new).unwrap() + 1;
        let mut left = width as usize;
        let mut right = 0;
        let project = |start: usize, end: usize, source: u32, target: u32| {
            let scale = f64::from(target) / f64::from(source);
            let lower = ((start as f64 * scale).floor() as u32).saturating_sub(2);
            let upper = ((end as f64 * scale).ceil() as u32 + 2).min(target);
            (lower, upper - lower)
        };
        let (origin_y, region_height) = project(top, bottom, height, self.size.1);
        let limit = MAX_REGION_PIXELS.min(self.size.0 * self.size.1 / 3);
        for (old, new) in rows().take(bottom).skip(top) {
            if old == new {
                continue;
            }
            let pixels = || old.chunks_exact(4).zip(new.chunks_exact(4));
            left = left.min(
                pixels()
                    .position(|(before, after)| before != after)
                    .unwrap(),
            );
            right = right.max(
                pixels()
                    .rposition(|(before, after)| before != after)
                    .unwrap()
                    + 1,
            );
            if project(left, right, width, self.size.0).1 * region_height > limit {
                return Ok(None);
            }
        }
        let (origin_x, region_width) = project(left, right, width, self.size.0);
        let scaled_image = scaled(image, self.size);
        let patch = image::imageops::crop_imm(
            scaled_image.as_ref(),
            origin_x,
            origin_y,
            region_width,
            region_height,
        )
        .to_image();
        let rgb = image::DynamicImage::ImageRgba8(patch).into_rgb8();
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png).write_image(
            &rgb,
            region_width,
            region_height,
            image::ExtendedColorType::Rgb8,
        )?;
        Ok(
            (png.len() <= MAX_REGION_BYTES && png.len() < self.frame.jpeg.len())
                .then_some(([origin_x as u16, origin_y as u16], png)),
        )
    }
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
    fn caret_update_matches_scaled_pixels_and_large_changes_use_full_frames() -> anyhow::Result<()>
    {
        let background = image::Rgba([245, 245, 245, 255]);
        let ink = image::Rgba([12, 42, 96, 255]);
        let desktop = RgbaImage::from_pixel(1920, 1080, background);
        for resolution in [RemoteResolution::Sharp, RemoteResolution::Balanced] {
            let cache = FrameCache::new(desktop.clone(), resolution)?;
            assert!(cache.region(&desktop)?.is_none());
            let mut changed = desktop.clone();
            for row in 1060..1080 {
                for column in 1918..1920 {
                    changed.put_pixel(column, row, ink);
                }
            }
            let (origin, png) = cache.region(&changed)?.unwrap();
            let patch =
                image::load_from_memory_with_format(&png, image::ImageFormat::Png)?.into_rgba8();
            let mut rebuilt = scaled(&desktop, cache.size).into_owned();
            image::imageops::replace(&mut rebuilt, &patch, origin[0].into(), origin[1].into());
            assert!(rebuilt == *scaled(&changed, cache.size));
            let full = FrameCache::new(changed, resolution)?;
            println!(
                "{:?} caret: {} JPEG bytes, {} PNG bytes",
                cache.size,
                full.frame.jpeg.len(),
                png.len()
            );
            assert!(png.len() < full.frame.jpeg.len() / 10);
            assert!(
                cache
                    .region(&RgbaImage::from_pixel(1920, 1080, ink))?
                    .is_none()
            );
            assert!(cache.region(&RgbaImage::new(800, 600))?.is_none());
        }
        Ok(())
    }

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
            let encoded = FrameCache::new(picture, resolution)?;
            let decoded = crate::clipboard::decode(
                &encoded.frame.jpeg,
                image::ImageFormat::Jpeg,
                crate::wire::MAX_REMOTE_DIMENSION,
            )?;
            assert_eq!(decoded.dimensions(), expected);
        }
        Ok(())
    }
}
