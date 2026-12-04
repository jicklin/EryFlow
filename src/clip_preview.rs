use crate::{
    clipboard, html_text,
    wire::{Clip, ClipKind},
};
use eframe::egui;
use std::sync::{Arc, Weak};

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
                let Ok(image) = clipboard::decode(&clip.data, image::ImageFormat::Png, 8192) else {
                    return Self::Text("无法预览：图片损坏或尺寸超限。".into());
                };
                let (width, height) = image.dimensions();
                let image = if width > 640 || height > 480 {
                    image::DynamicImage::ImageRgba8(image)
                        .thumbnail(640, 480)
                        .into_rgba8()
                } else {
                    image
                };
                let pixels = egui::ColorImage::from_rgba_unmultiplied(
                    [image.width() as usize, image.height() as usize],
                    image.as_raw(),
                );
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
        let ctx = egui::Context::default();
        let _ = ctx.run(Default::default(), |_| {
            let Content::Image(texture, width, height) = Content::load(&ctx, &clip) else {
                panic!("expected thumbnail")
            };
            assert_eq!((width, height), (800, 400));
            assert_eq!(texture.size(), [640, 320]);
        });
    }
}
