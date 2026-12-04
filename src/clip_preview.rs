use crate::{
    clipboard, html_text,
    wire::{Clip, ClipKind},
};
use eframe::egui;
use std::{
    collections::VecDeque,
    sync::{Arc, Weak, mpsc},
    time::Duration,
};

const LIST_THUMBNAIL_LIMIT: usize = 96;

#[derive(Default)]
pub struct ListThumbnails {
    cache: VecDeque<(Weak<Clip>, Option<egui::TextureHandle>)>,
    pending: Option<(Weak<Clip>, mpsc::Receiver<Option<egui::ColorImage>>)>,
}

impl ListThumbnails {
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

        if let Some((_, receiver)) = &self.pending {
            let result = match receiver.try_recv() {
                Ok(pixels) => Some(pixels),
                Err(mpsc::TryRecvError::Disconnected) => Some(None),
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(pixels) = result {
                let (key, _) = self.pending.take().unwrap();
                let texture = pixels.map(|pixels| {
                    ui.ctx().load_texture(
                        "clipboard-list-thumbnail",
                        pixels,
                        egui::TextureOptions::LINEAR,
                    )
                });
                self.insert(key, texture);
            }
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

        if self.pending.is_none() {
            let clip = Arc::clone(clip);
            let (sender, receiver) = mpsc::channel();
            let result = std::thread::Builder::new()
                .name("clipboard-thumbnail".into())
                .spawn(move || {
                    let pixels = decode_thumbnail(&clip, 144, 96).map(|(pixels, _, _)| pixels);
                    let _ = sender.send(pixels);
                });
            if result.is_ok() {
                self.pending = Some((key, receiver));
            } else {
                self.insert(key, None);
            }
        }
        if self.pending.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(24));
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

fn decode_thumbnail(
    clip: &Clip,
    max_width: u32,
    max_height: u32,
) -> Option<(egui::ColorImage, u32, u32)> {
    let image = clipboard::decode(&clip.data, image::ImageFormat::Png, 8192).ok()?;
    let (width, height) = image.dimensions();
    let thumbnail = if width > max_width || height > max_height {
        image::DynamicImage::ImageRgba8(image)
            .thumbnail(max_width, max_height)
            .into_rgba8()
    } else {
        image
    };
    let pixels = egui::ColorImage::from_rgba_unmultiplied(
        [thumbnail.width() as usize, thumbnail.height() as usize],
        thumbnail.as_raw(),
    );
    Some((pixels, width, height))
}

#[derive(Default)]
pub struct HoverPreview {
    cached: Option<(Weak<Clip>, Content)>,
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
    fn load(ctx: &egui::Context, clip: &Clip) -> Self {
        match clip.kind {
            ClipKind::Image => {
                let Some((pixels, width, height)) = decode_thumbnail(clip, 640, 480) else {
                    return Self::Text("无法预览：图片损坏或尺寸超限。".into());
                };
                Self::Image(
                    ctx.load_texture("clipboard-hover", pixels, egui::TextureOptions::LINEAR),
                    width,
                    height,
                )
            }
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

impl HoverPreview {
    pub fn show(&mut self, ui: &mut egui::Ui, clip: &Arc<Clip>) {
        let key = Arc::downgrade(clip);
        if !self
            .cached
            .as_ref()
            .is_some_and(|(previous, _)| previous.ptr_eq(&key))
        {
            self.cached = Some((key, Content::load(ui.ctx(), clip)));
        }
        let viewport = ui.ctx().screen_rect().size();
        let width = (viewport.x - 32.0).clamp(64.0, 440.0);
        let height = (viewport.y * 0.55).clamp(48.0, 320.0);
        ui.set_max_width(width);
        match &self.cached.as_ref().unwrap().1 {
            Content::Image(texture, original_width, original_height) => {
                let size = texture.size_vec2();
                let scale = (width / size.x).min(height / size.y).min(1.0);
                ui.image((texture.id(), size * scale));
                ui.weak(format!("{original_width} × {original_height}"));
            }
            Content::Text(text) => {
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

    #[test]
    fn png_becomes_proportional_thumbnail() {
        let image = image::DynamicImage::new_rgba8(800, 400);
        let mut encoded = std::io::Cursor::new(Vec::new());
        image
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        let clip = Clip {
            kind: ClipKind::Image,
            data: encoded.into_inner(),
        };
        let (pixels, width, height) = decode_thumbnail(&clip, 144, 96).unwrap();
        assert_eq!((width, height), (800, 400));
        assert_eq!(pixels.size, [144, 72]);
        let ctx = egui::Context::default();
        let _ = ctx.run(Default::default(), |_| {
            let Content::Image(texture, width, height) = Content::load(&ctx, &clip) else {
                panic!("expected thumbnail")
            };
            assert_eq!((width, height), (800, 400));
            assert_eq!(texture.size(), [640, 320]);
        });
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
        let mut thumbnails = ListThumbnails::default();
        let mut loaded = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !loaded && std::time::Instant::now() < deadline {
            let _ = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    if let Some(image) = thumbnails.image(ui, &clip, egui::vec2(68.0, 32.0)) {
                        let response = ui.add(egui::Button::new((image, "图片")));
                        assert!(response.rect.height() >= 32.0);
                        loaded = true;
                    }
                });
            });
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(loaded);
    }
}
