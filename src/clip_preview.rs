use crate::{
    html_text,
    wire::{Clip, ClipKind},
};
use eframe::egui;
use image::{ImageDecoder, ImageFormat, ImageReader, Limits};
use std::{
    collections::VecDeque,
    io::Cursor,
    sync::{Arc, Weak, mpsc},
};

const LIST_THUMBNAIL_LIMIT: usize = 96;
const DECODE_BUDGET: u64 = 40 * 1024 * 1024;
type Pixels = (egui::ColorImage, u32, u32);

#[derive(Clone, Copy)]
enum PreviewKind {
    List,
    Hover,
}

struct DecodeJob {
    key: Weak<Clip>,
    kind: PreviewKind,
    result: mpsc::Receiver<Option<Pixels>>,
    discard: bool,
}

#[derive(Default)]
pub struct Previews {
    cache: VecDeque<(Weak<Clip>, Option<egui::TextureHandle>)>,
    pending: Option<DecodeJob>,
    list_candidate: Option<(Arc<Clip>, egui::Context)>,
    hover: Option<(Weak<Clip>, Option<Content>)>,
}

impl Previews {
    pub fn begin_pass(&mut self) {
        self.cache.retain(|(clip, _)| clip.strong_count() != 0);
        if self
            .hover
            .as_ref()
            .is_some_and(|(clip, _)| clip.strong_count() == 0)
        {
            self.hover = None;
        }
    }

    pub fn collect(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.pending else { return };
        let pixels = match job.result.try_recv() {
            Ok(pixels) => pixels,
            Err(mpsc::TryRecvError::Disconnected) => None,
            Err(mpsc::TryRecvError::Empty) => return,
        };
        let job = self.pending.take().unwrap();
        if job.discard || job.key.strong_count() == 0 {
            return;
        }
        match job.kind {
            PreviewKind::List => self.insert(
                job.key,
                pixels.map(|(pixels, _, _)| {
                    ctx.load_texture(
                        "clipboard-list-thumbnail",
                        pixels,
                        egui::TextureOptions::LINEAR,
                    )
                }),
            ),
            PreviewKind::Hover => {
                if let Some((key, content)) = &mut self.hover
                    && key.ptr_eq(&job.key)
                {
                    *content = Some(match pixels {
                        Some((pixels, width, height)) => Content::Image(
                            ctx.load_texture(
                                "clipboard-hover",
                                pixels,
                                egui::TextureOptions::LINEAR,
                            ),
                            width,
                            height,
                        ),
                        None => unavailable(),
                    });
                }
            }
        }
    }

    pub fn end_pass(&mut self, active: bool) {
        let candidate = self.list_candidate.take();
        if !active {
            self.cache.clear();
            self.hover = None;
            if let Some(job) = &mut self.pending {
                job.discard = true;
            }
            return;
        }
        if self.pending.is_none()
            && let Some((clip, ctx)) = candidate
        {
            let key = Arc::downgrade(&clip);
            if !self.start(clip, ctx, PreviewKind::List) {
                self.insert(key, None);
            }
        }
    }

    fn start(&mut self, clip: Arc<Clip>, ctx: egui::Context, kind: PreviewKind) -> bool {
        let key = Arc::downgrade(&clip);
        let (sender, result) = mpsc::channel();
        let started = std::thread::Builder::new()
            .name("clipboard-preview".into())
            .spawn(move || {
                let (width, height) = match kind {
                    PreviewKind::List => (144, 96),
                    PreviewKind::Hover => (640, 480),
                };
                let pixels = decode_thumbnail(&clip, width, height);
                drop(clip);
                let _ = sender.send(pixels);
                ctx.request_repaint_of(egui::ViewportId::ROOT);
            });
        if started.is_err() {
            return false;
        }
        self.pending = Some(DecodeJob {
            key,
            kind,
            result,
            discard: false,
        });
        true
    }

    pub fn image(
        &mut self,
        ui: &egui::Ui,
        clip: &Arc<Clip>,
        bounds: egui::Vec2,
    ) -> Option<egui::Image<'static>> {
        if clip.kind != ClipKind::Image
            || !ui.is_rect_visible(egui::Rect::from_min_size(ui.next_widget_position(), bounds))
        {
            return None;
        }

        let key = Arc::downgrade(clip);
        if let Some(index) = self
            .cache
            .iter()
            .position(|(cached, _)| cached.ptr_eq(&key))
        {
            let entry = self.cache.remove(index).unwrap();
            let image = entry.1.as_ref().map(|texture| {
                let size = texture.size_vec2();
                let scale = (bounds.x / size.x).min(bounds.y / size.y).min(1.0);
                egui::Image::new((texture.id(), size * scale))
            });
            self.cache.push_back(entry);
            return image;
        }

        if self.pending.is_none() && self.list_candidate.is_none() {
            self.list_candidate = Some((Arc::clone(clip), ui.ctx().clone()));
        }
        None
    }

    fn insert(&mut self, key: Weak<Clip>, texture: Option<egui::TextureHandle>) {
        self.cache.retain(|(clip, _)| clip.strong_count() != 0);
        if key.strong_count() != 0 {
            self.cache.push_back((key, texture));
            if self.cache.len() > LIST_THUMBNAIL_LIMIT {
                self.cache.pop_front();
            }
        }
    }
}

fn decode_thumbnail(clip: &Clip, max_width: u32, max_height: u32) -> Option<Pixels> {
    let mut reader = ImageReader::with_format(Cursor::new(&clip.data), ImageFormat::Png);
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(DECODE_BUDGET);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    let decoded_bytes = decoder.total_bytes();
    let bytes_per_pixel = u64::from(decoder.color_type().bytes_per_pixel()).max(4);
    if !fits_decode_budget(width, height, bytes_per_pixel) {
        return None;
    }
    limits.reserve(decoded_bytes).ok()?;
    decoder.set_limits(limits).ok()?;
    let image = image::DynamicImage::from_decoder(decoder).ok()?;
    let thumbnail = if width > max_width || height > max_height {
        image.thumbnail(max_width, max_height).into_rgba8()
    } else {
        image.into_rgba8()
    };
    let pixels = egui::ColorImage::from_rgba_unmultiplied(
        [thumbnail.width() as usize, thumbnail.height() as usize],
        thumbnail.as_raw(),
    );
    Some((pixels, width, height))
}

fn fits_decode_budget(width: u32, height: u32, bytes_per_pixel: u64) -> bool {
    (u64::from(width) * u64::from(height)).saturating_mul(bytes_per_pixel) <= DECODE_BUDGET
}

enum Content {
    Text(String),
    Image(egui::TextureHandle, u32, u32),
}

fn excerpt(text: &str) -> String {
    let mut chars = text.chars();
    let mut visible: String = chars.by_ref().take(16_384).collect();
    if chars.next().is_some() {
        visible.push_str("\n…（仅预览前 16,384 字，复制不受影响）");
    }
    visible
}

impl Content {
    fn load_text(clip: &Clip) -> Self {
        match clip.kind {
            ClipKind::Image => unreachable!(),
            ClipKind::Text => Self::Text(excerpt(&String::from_utf8_lossy(&clip.data))),
            ClipKind::Html => {
                let body = html_text::extract(&String::from_utf8_lossy(&clip.data));
                Self::Text(if body.trim().is_empty() {
                    "这条 HTML 没有可预览的文字。".into()
                } else {
                    excerpt(&body)
                })
            }
            ClipKind::Files => Self::Text(
                crate::file_clip::entries(&clip.data)
                    .map(|files| {
                        files
                            .into_iter()
                            .map(|(name, data)| format!("{name}（{} 字节）", data.len()))
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_else(|_| "无效的文件记录".into()),
            ),
        }
    }
}

fn unavailable() -> Content {
    Content::Text("无法预览：图片损坏或超出预览预算。仍可复制原图。".into())
}

impl Previews {
    pub fn show_hover(&mut self, ui: &mut egui::Ui, clip: &Arc<Clip>) {
        let key = Arc::downgrade(clip);
        if !self
            .hover
            .as_ref()
            .is_some_and(|(previous, _)| previous.ptr_eq(&key))
        {
            self.hover = Some((
                key,
                (clip.kind != ClipKind::Image).then(|| Content::load_text(clip)),
            ));
        }
        if self
            .hover
            .as_ref()
            .is_some_and(|(_, content)| content.is_none())
            && self.pending.is_none()
            && !self.start(Arc::clone(clip), ui.ctx().clone(), PreviewKind::Hover)
        {
            self.hover.as_mut().unwrap().1 = Some(unavailable());
        }
        let viewport = ui.ctx().screen_rect().size();
        let width = (viewport.x - 32.0).clamp(64.0, 440.0);
        let height = (viewport.y * 0.55).clamp(48.0, 320.0);
        ui.set_max_width(width);
        match self
            .hover
            .as_ref()
            .and_then(|(_, content)| content.as_ref())
        {
            None => {
                ui.weak("正在加载图片预览…");
            }
            Some(Content::Image(texture, original_width, original_height)) => {
                let size = texture.size_vec2();
                let scale = (width / size.x).min(height / size.y).min(1.0);
                ui.image((texture.id(), size * scale));
                ui.weak(format!("{original_width} × {original_height}"));
            }
            Some(Content::Text(text)) => {
                egui::ScrollArea::vertical()
                    .max_height(height)
                    .show(ui, |ui| {
                        ui.add(egui::Label::new(text.as_str()).wrap());
                    });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn png_becomes_proportional_thumbnail() {
        let image = image::DynamicImage::new_rgba8(800, 400);
        let mut encoded = std::io::Cursor::new(Vec::new());
        image
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        let clip = Arc::new(Clip {
            kind: ClipKind::Image,
            data: encoded.into_inner(),
        });
        let (pixels, width, height) = decode_thumbnail(&clip, 144, 96).unwrap();
        assert_eq!((width, height), (800, 400));
        assert_eq!(pixels.size, [144, 72]);
        let ctx = egui::Context::default();
        let mut previews = Previews::default();
        let _ = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| previews.show_hover(ui, &clip));
        });
        assert!(previews.pending.is_some());
        assert!(matches!(previews.hover, Some((_, None))));
        finish_job(&mut previews, &ctx);
        let Some((_, Some(Content::Image(texture, width, height)))) = &previews.hover else {
            panic!("expected decoded hover preview");
        };
        assert_eq!((*width, *height), (800, 400));
        assert_eq!(texture.size(), [640, 320]);
        previews.end_pass(false);
        assert!(previews.hover.is_none());
    }

    #[test]
    fn visible_image_loads_without_hovering() {
        let mut encoded = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(80, 40)
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        let clip = Arc::new(Clip {
            kind: ClipKind::Image,
            data: encoded.into_inner(),
        });
        let ctx = egui::Context::default();
        let mut thumbnails = Previews::default();
        let mut loaded = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !loaded && std::time::Instant::now() < deadline {
            let _ = ctx.run(Default::default(), |ctx| {
                thumbnails.collect(ctx);
                egui::CentralPanel::default().show(ctx, |ui| {
                    if let Some(image) = thumbnails.image(ui, &clip, egui::vec2(68.0, 32.0)) {
                        let response = ui.add(egui::Button::new((image, "图片")));
                        assert!(response.rect.height() >= 32.0);
                        loaded = true;
                    }
                });
                thumbnails.end_pass(true);
            });
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(loaded);
        thumbnails.end_pass(false);
        assert!(thumbnails.cache.is_empty());
    }

    #[test]
    fn preview_budget_keeps_4k_rgba_and_rejects_oversized_rasters() {
        assert!(fits_decode_budget(3840, 2160, 4));
        assert!(!fits_decode_budget(7680, 4320, 4));
        assert!(!fits_decode_budget(3840, 2160, 8));
    }

    #[test]
    fn leaving_history_discards_in_flight_preview() {
        let mut encoded = Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(80, 40)
            .write_to(&mut encoded, ImageFormat::Png)
            .unwrap();
        let clip = Arc::new(Clip {
            kind: ClipKind::Image,
            data: encoded.into_inner(),
        });
        let ctx = egui::Context::default();
        let mut previews = Previews::default();
        assert!(previews.start(clip.clone(), ctx.clone(), PreviewKind::List));
        previews.end_pass(false);
        assert!(previews.pending.is_some());
        finish_job(&mut previews, &ctx);
        assert!(previews.cache.is_empty());
    }

    fn finish_job(previews: &mut Previews, ctx: &egui::Context) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while previews.pending.is_some() && Instant::now() < deadline {
            previews.collect(ctx);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(previews.pending.is_none());
    }
}
