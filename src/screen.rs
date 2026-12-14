use crate::{
    network::MediaSender,
    remote_input::InputState,
    remote_session::{RemoteDesk, RemoteToken},
    wire::{
        ClearFrame, MAX_REGION_BYTES, MAX_REGION_PIXELS, MAX_SCREEN, Packet, RemoteResolution,
        ScreenPoint,
    },
};
use fast_image_resize as resize;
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
    #[cfg(target_os = "macos")]
    display_session: Option<mac_capture::DisplaySession>,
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
            #[cfg(target_os = "macos")]
            display_session: None,
        }
    }

    #[cfg(target_os = "macos")]
    pub fn local_stop_requested(&self) -> bool {
        self.display_session
            .as_ref()
            .is_some_and(mac_capture::DisplaySession::stopped)
    }

    pub fn start_remote(
        desk: Arc<Mutex<RemoteDesk>>,
        token: RemoteToken,
        display_id: Option<u32>,
        cover: bool,
        clear: bool,
    ) -> anyhow::Result<Self> {
        use anyhow::Context;
        #[cfg(target_os = "macos")]
        let (display_session, target) = mac_capture::DisplaySession::open(display_id, cover)?;
        #[cfg(target_os = "macos")]
        let display_id = target.id;
        #[cfg(not(target_os = "macos"))]
        let display_id = display_id
            .filter(|_| !cover)
            .context("所选显示模式仅适用于 macOS")?;
        let stop = Arc::new(AtomicBool::new(false));
        let worker = std::thread::Builder::new()
            .name("remote-desktop-capture".into())
            .spawn({
                let stop = stop.clone();
                move || {
                    let get_monitor = || -> anyhow::Result<_> {
                        #[cfg(target_os = "macos")]
                        if target.extended {
                            let deadline = Instant::now() + Duration::from_secs(2);
                            while !target.available()
                                && !stop.load(Ordering::Acquire)
                                && Instant::now() < deadline
                            {
                                std::thread::sleep(Duration::from_millis(30));
                            }
                            anyhow::ensure!(target.available(), "虚拟屏未就绪或正在镜像其他显示器");
                        }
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
                    let result = stream_remote(
                        &monitor,
                        initial_bounds,
                        &desk,
                        token,
                        &stop,
                        clear,
                        #[cfg(target_os = "macos")]
                        target,
                    );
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
            #[cfg(target_os = "macos")]
            display_session: Some(display_session),
        })
    }
}

type Bounds = (i32, i32, u32, u32);

#[cfg(windows)]
mod windows_capture;

#[cfg(target_os = "macos")]
mod mac_capture;

#[cfg(any(target_os = "macos", test))]
fn unpack_bgra(
    bytes: &[u8],
    stride: usize,
    (width, height): (u32, u32),
) -> anyhow::Result<RgbaImage> {
    let row_bytes = width as usize * 4;
    anyhow::ensure!(
        row_bytes > 0
            && height > 0
            && stride >= row_bytes
            && bytes.len() / stride >= height as usize,
        "屏幕帧数据不完整"
    );
    let mut image = RgbaImage::new(width, height);
    for (source, target) in bytes
        .chunks_exact(stride)
        .zip(image.chunks_exact_mut(row_bytes))
    {
        for (bgra, rgba) in source
            .as_chunks::<4>()
            .0
            .iter()
            .zip(target.as_chunks_mut::<4>().0)
        {
            *rgba = [bgra[2], bgra[1], bgra[0], 255];
        }
    }
    Ok(image)
}

#[cfg(any(target_os = "macos", test))]
fn pause_frame() -> anyhow::Result<Arc<ClearFrame>> {
    let mut picture = RgbaImage::from_pixel(320, 180, image::Rgba([22, 28, 39, 255]));
    for row in 66..114 {
        for column in (142..154).chain(166..178) {
            picture.put_pixel(column, row, image::Rgba([210, 222, 238, 255]));
        }
    }
    Ok(Arc::new(ClearFrame {
        jpeg: encode_desktop(&picture, 85)?,
    }))
}

enum Prepared {
    Full(FrameCache),
    Region([u16; 2], Vec<u8>, RgbaImage),
    Refined(Arc<ClearFrame>),
    Refresh,
}

fn stream_remote(
    monitor: &xcap::Monitor,
    bounds: Bounds,
    desk: &Mutex<RemoteDesk>,
    token: RemoteToken,
    stop: &AtomicBool,
    clear: bool,
    #[cfg(target_os = "macos")] target: mac_capture::Target,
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
    let mut measured = Instant::now();
    let mut retry_quality = Instant::now();
    #[cfg(target_os = "macos")]
    let mut native = if clear {
        let Some(initial) = desk.lock().unwrap().prepare_resolution(token) else {
            return Ok(());
        };
        match mac_capture::Capture::start(monitor, bounds, initial, target) {
            Ok(stream) => Some(stream),
            Err(error) if target.requires_stream() => return Err(error),
            Err(_) => None,
        }
    } else {
        None
    };
    #[cfg(target_os = "macos")]
    let mut paused = false;
    #[cfg(windows)]
    let mut native = if clear {
        windows_capture::Capture::new(monitor.id()?, bounds)
    } else {
        None
    };
    while !stop.load(Ordering::Acquire) && desk.lock().unwrap().capture() == Some(token) {
        let start = Instant::now();
        if clear {
            let resolution = desk.lock().unwrap().prepare_resolution(token);
            let Some(resolution) = resolution else {
                break;
            };
            let fallback = || -> anyhow::Result<_> {
                anyhow::ensure!(monitor_bounds(monitor)? == bounds, "显示器位置或大小已更改");
                Ok(monitor.capture_image()?)
            };
            #[cfg(windows)]
            let image = Some(match &mut native {
                Some(capture) => capture.read()?,
                None => fallback()?,
            });
            #[cfg(target_os = "macos")]
            let image = if let Some(capture) = &mut native {
                anyhow::ensure!(
                    target.available() && monitor_bounds(monitor)? == bounds,
                    "显示器位置、模式或大小已更改"
                );
                let next = capture.read(resolution)?;
                if capture.paused() {
                    let mut session = desk.lock().unwrap();
                    session.pause_input(token);
                    cached = None;
                    if (!paused || last_sent.elapsed() >= refresh) && session.ready_for_frame(token)
                    {
                        session.send_clear_frame(token, pause_frame()?);
                        last_sent = Instant::now();
                    } else if !paused {
                        last_sent = Instant::now() - refresh;
                    }
                    paused = true;
                    drop(session);
                    std::thread::park_timeout(Duration::from_millis(40));
                    continue;
                }
                if capture.first_frame_overdue() {
                    anyhow::ensure!(
                        !target.requires_stream(),
                        "未收到所选屏幕的画面，请重新连接"
                    );
                    native = None;
                    Some(fallback()?)
                } else if next.is_none()
                    && cached
                        .as_ref()
                        .is_none_or(|frame| frame.resolution != resolution)
                {
                    std::thread::park_timeout(Duration::from_millis(20));
                    continue;
                } else {
                    next
                }
            } else {
                Some(fallback()?)
            };
            #[cfg(not(any(windows, target_os = "macos")))]
            let image = Some(fallback()?);
            let captured = Instant::now();
            let prepared = if let Some(previous) = &mut cached
                && resolution == previous.resolution
                && image.as_ref().is_none_or(|frame| frame == &previous.image)
            {
                if updates && previous.refine && last_sent.elapsed() >= Duration::from_millis(550) {
                    previous.refine = false;
                    if previous.candidate > 0 {
                        let source = image.unwrap_or_else(|| previous.image.clone());
                        let mut restored = FrameCache::encode(source, resolution, 0)?;
                        if restored.candidate < previous.candidate {
                            restored.refine = resolution != RemoteResolution::Smooth;
                            Some(Prepared::Full(restored))
                        } else {
                            previous.refined_frame()?.map(Prepared::Refined)
                        }
                    } else {
                        previous.refined_frame()?.map(Prepared::Refined)
                    }
                } else if last_sent.elapsed() >= refresh {
                    Some(Prepared::Refresh)
                } else {
                    None
                }
            } else if let Some(image) = image {
                if updates
                    && let Some(previous) = &cached
                    && previous.resolution == resolution
                    && let Some((origin, png)) = previous.region(&image)?
                {
                    Some(Prepared::Region(origin, png, image))
                } else {
                    let first = cached
                        .as_ref()
                        .filter(|previous| {
                            previous.resolution == resolution && start < retry_quality
                        })
                        .map_or(0, |previous| previous.candidate);
                    let cache = FrameCache::encode(image, resolution, first)?;
                    if first == 0 || cache.candidate > first {
                        retry_quality = start + Duration::from_secs(1);
                    }
                    Some(Prepared::Full(cache))
                }
            } else {
                None
            };
            if let Some(prepared) = prepared {
                let encoded = Instant::now();
                let mut session = desk.lock().unwrap();
                while session.capture() == Some(token)
                    && !session.ready_for_frame(token)
                    && !stop.load(Ordering::Acquire)
                {
                    drop(session);
                    std::thread::park_timeout(Duration::from_millis(20));
                    session = desk.lock().unwrap();
                }
                if stop.load(Ordering::Acquire) || session.capture() != Some(token) {
                    break;
                }
                #[cfg(target_os = "macos")]
                let superseded = native
                    .as_ref()
                    .is_none_or(mac_capture::Capture::has_pending);
                #[cfg(not(target_os = "macos"))]
                let superseded = true;
                if session.capture_resolution(token) != Some(resolution)
                    || (superseded && encoded.elapsed() > Duration::from_millis(100))
                {
                    continue;
                }
                if !matches!(prepared, Prepared::Refresh)
                    && measured.elapsed() >= Duration::from_secs(1)
                {
                    session.record_timing(token, captured - start, encoded - captured);
                    measured = Instant::now();
                }
                match prepared {
                    #[cfg(target_os = "macos")]
                    Prepared::Full(cache) if paused => {
                        session.resume_with_frame(token, cache.frame.clone());
                        cached = Some(cache);
                        paused = false;
                    }
                    Prepared::Full(cache) => {
                        session.send_clear_frame(token, cache.frame.clone());
                        cached = Some(cache);
                    }
                    Prepared::Region(origin, png, image) => {
                        session.send_region(token, origin, png);
                        cached.as_mut().unwrap().image = image;
                    }
                    Prepared::Refined(frame) => session.send_clear_frame(token, frame),
                    Prepared::Refresh if updates => session.send_unchanged(token),
                    Prepared::Refresh => {
                        session.send_clear_frame(token, cached.as_ref().unwrap().frame.clone())
                    }
                }
                last_sent = Instant::now();
            }
        } else {
            anyhow::ensure!(monitor_bounds(monitor)? == bounds, "显示器位置或大小已更改");
            let frame = jpeg_at(monitor.capture_image()?, screen_point(bounds))?;
            anyhow::ensure!(frame.len() <= MAX_SCREEN, "画面超过大小限制");
            desk.lock().unwrap().send_frame(token, frame);
        }
        #[cfg(target_os = "macos")]
        if native.is_some() {
            if !native
                .as_ref()
                .is_some_and(mac_capture::Capture::has_pending)
            {
                std::thread::park_timeout(Duration::from_millis(40));
            }
            continue;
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
            1024 * 1024,
            &[
                (1920, 1080, 88),
                (1920, 1080, 82),
                (1600, 900, 82),
                (1280, 720, 70),
                (800, 450, 60),
            ][..],
        ),
    }
}

struct FrameCache {
    resolution: RemoteResolution,
    candidate: usize,
    image: RgbaImage,
    size: (u32, u32),
    frame: Arc<ClearFrame>,
    refine: bool,
}

fn scaled(
    image: &RgbaImage,
    (width, height): (u32, u32),
    resolution: RemoteResolution,
) -> Cow<'_, RgbaImage> {
    if image.dimensions() == (width, height) {
        Cow::Borrowed(image)
    } else {
        let source = resize::images::ImageRef::new(
            image.width(),
            image.height(),
            image,
            resize::PixelType::U8x4,
        )
        .expect("RGBA buffer matches image dimensions");
        let mut output = resize::images::Image::new(width, height, resize::PixelType::U8x4);
        let filter = match resolution {
            RemoteResolution::Sharp => resize::FilterType::CatmullRom,
            _ => resize::FilterType::Bilinear,
        };
        let options = resize::ResizeOptions::new()
            .resize_alg(resize::ResizeAlg::Convolution(filter))
            .use_alpha(false);
        if resize::Resizer::new()
            .resize(&source, &mut output, &options)
            .is_err()
        {
            return Cow::Owned(image::imageops::thumbnail(image, width, height));
        }
        Cow::Owned(RgbaImage::from_raw(width, height, output.into_vec()).expect("RGBA output"))
    }
}

fn encode_desktop(image: &RgbaImage, quality: u8) -> anyhow::Result<Vec<u8>> {
    let mut jpeg = Vec::with_capacity(128 * 1024);
    let mut encoder = jpeg_encoder::Encoder::new(&mut jpeg, quality);
    if quality >= 82 {
        encoder.set_sampling_factor(jpeg_encoder::SamplingFactor::F_1_1);
    }
    encoder.encode(
        image,
        image.width().try_into()?,
        image.height().try_into()?,
        jpeg_encoder::ColorType::Rgba,
    )?;
    Ok(jpeg)
}

fn fit_size((width, height): (u32, u32), long: u32, short: u32) -> (u32, u32) {
    let (max_width, max_height) = if width >= height {
        (long, short)
    } else {
        (short, long)
    };
    let scale = (f64::from(max_width) / f64::from(width))
        .min(f64::from(max_height) / f64::from(height))
        .min(1.0);
    (
        ((f64::from(width) * scale).round() as u32).max(1),
        ((f64::from(height) * scale).round() as u32).max(1),
    )
}

impl FrameCache {
    fn encode(
        image: RgbaImage,
        resolution: RemoteResolution,
        first: usize,
    ) -> anyhow::Result<Self> {
        let (budget, candidates) = encoding_options(resolution);
        let (width, height) = image.dimensions();
        anyhow::ensure!(width > 0 && height > 0, "屏幕画面为空");
        for (candidate, &(long, short, quality)) in candidates.iter().enumerate().skip(first) {
            let size = fit_size((width, height), long, short);
            let jpeg = encode_desktop(&scaled(&image, size, resolution), quality)?;
            if jpeg.len() <= budget {
                return Ok(Self {
                    resolution,
                    candidate,
                    image,
                    size,
                    frame: Arc::new(ClearFrame { jpeg }),
                    refine: resolution != RemoteResolution::Smooth || candidate > 0,
                });
            }
        }
        anyhow::bail!("画面超过大小限制")
    }

    fn refined_frame(&self) -> anyhow::Result<Option<Arc<ClearFrame>>> {
        let (quality, limit) = if self.resolution == RemoteResolution::Sharp {
            (95, 2 * 1024 * 1024)
        } else {
            (92, encoding_options(self.resolution).0)
        };
        let jpeg = encode_desktop(&scaled(&self.image, self.size, self.resolution), quality)?;
        Ok((jpeg.len() <= limit && jpeg != self.frame.jpeg).then(|| Arc::new(ClearFrame { jpeg })))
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
        let scaled_image = scaled(image, self.size, self.resolution);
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
    fn pause_frame_is_an_independent_jpeg() -> anyhow::Result<()> {
        let decoded = image::load_from_memory(&pause_frame()?.jpeg)?.into_rgb8();
        assert_eq!(decoded.dimensions(), (320, 180));
        assert!(decoded.get_pixel(148, 90)[0] > decoded.get_pixel(160, 90)[0]);
        Ok(())
    }

    #[test]
    fn retina_output_skips_bgra_padding_and_rejects_truncated_rows() -> anyhow::Result<()> {
        let size = fit_size((3024, 1964), 1920, 1080);
        assert_eq!(size, (1663, 1080));
        let stride = 1664 * 4;
        let mut bytes = vec![0; stride * 2];
        bytes[stride - 4..stride].fill(123);
        bytes[stride..stride + 4].copy_from_slice(&[30, 20, 10, 0]);
        let output = unpack_bgra(&bytes, stride, (size.0, 2))?;
        assert_eq!(output.get_pixel(0, 1).0, [10, 20, 30, 255]);
        assert!(unpack_bgra(&bytes[1..], stride, (size.0, 2)).is_err());
        Ok(())
    }

    #[test]
    fn fast_candidate_can_recover_full_resolution_when_motion_stops() -> anyhow::Result<()> {
        let desktop = RgbaImage::from_pixel(1600, 900, image::Rgba([96, 128, 160, 255]));
        let moving = FrameCache::encode(desktop, RemoteResolution::Balanced, 1)?;
        assert_eq!(moving.size, (1280, 720));
        assert!(moving.refine);
        let restored = FrameCache::encode(moving.image, moving.resolution, 0)?;
        assert_eq!(restored.size, (1600, 900));
        Ok(())
    }

    #[test]
    fn caret_update_matches_scaled_pixels_and_large_changes_use_full_frames() -> anyhow::Result<()>
    {
        let background = image::Rgba([245, 245, 245, 255]);
        let ink = image::Rgba([12, 42, 96, 255]);
        let desktop = RgbaImage::from_pixel(1920, 1080, background);
        for resolution in [RemoteResolution::Sharp, RemoteResolution::Balanced] {
            let cache = FrameCache::encode(desktop.clone(), resolution, 0)?;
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
            let mut rebuilt = scaled(&desktop, cache.size, resolution).into_owned();
            image::imageops::replace(&mut rebuilt, &patch, origin[0].into(), origin[1].into());
            assert!(rebuilt == *scaled(&changed, cache.size, resolution));
            let full = FrameCache::encode(changed, resolution, 0)?;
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
            (RemoteResolution::Sharp, (3024, 1964), (1663, 1080)),
        ] {
            let picture =
                RgbaImage::from_pixel(source.0, source.1, image::Rgba([96, 128, 160, 255]));
            let encoded = FrameCache::encode(picture, resolution, 0)?;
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
