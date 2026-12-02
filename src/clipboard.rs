use crate::{
    config::ClipPolicy,
    wire::{Clip, ClipKind, MAX_CLIP},
};
use anyhow::{Context, Result, ensure};
use arboard::{Clipboard, ImageData};
use image::{ImageEncoder, ImageFormat, ImageReader, Limits, codecs::png::PngEncoder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    io::Cursor,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

const HISTORY_MAX: usize = 150;
const HISTORY_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct Entry {
    pub clip: Arc<Clip>,
    pub origin: String,
    pub timestamp: u64,
    pub pinned: bool,
}

#[derive(Default, Serialize, Deserialize)]
pub struct History {
    pub entries: Vec<Entry>,
}
impl History {
    pub fn record(&mut self, origin: String, clip: Arc<Clip>) {
        let mut pinned = false;
        self.entries.retain(|entry| {
            if entry.clip.kind == clip.kind && entry.clip.data == clip.data {
                pinned |= entry.pinned;
                false
            } else {
                true
            }
        });
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.entries.insert(
            0,
            Entry {
                clip,
                origin,
                timestamp,
                pinned,
            },
        );
        self.trim();
    }
    pub fn trim(&mut self) {
        let mut bytes: usize = self.entries.iter().map(|entry| entry.clip.data.len()).sum();
        while self.entries.len() > HISTORY_MAX || bytes > HISTORY_BYTES {
            let index = self
                .entries
                .iter()
                .rposition(|entry| !entry.pinned)
                .unwrap_or(self.entries.len() - 1);
            bytes -= self.entries.remove(index).clip.data.len();
        }
    }
}

pub struct Desktop {
    clipboard: Clipboard,
    last: Option<[u8; 32]>,
    sequence: Option<i64>,
}
impl Desktop {
    pub fn open() -> Result<Self> {
        Ok(Self {
            clipboard: Clipboard::new()?,
            last: None,
            sequence: sequence(),
        })
    }

    pub fn poll(&mut self, sync: &ClipPolicy, keep_history: bool) -> Option<Arc<Clip>> {
        if !keep_history && !sync.sync {
            return None;
        }
        let current = sequence();
        if current.is_some() && current == self.sequence {
            return None;
        }
        if sensitive() {
            self.sequence = current;
            return None;
        }
        let clip = self.read(sync, keep_history)?;
        self.sequence = current;
        let fingerprint = digest(&clip);
        if self.last.replace(fingerprint) == Some(fingerprint) {
            return None;
        }
        Some(Arc::new(clip))
    }

    fn read(&mut self, sync: &ClipPolicy, keep_history: bool) -> Option<Clip> {
        let max = if keep_history {
            MAX_CLIP
        } else {
            sync.max_kib * 1024
        };
        let allowed = |size: usize| size > 0 && size <= max;
        if (keep_history || sync.image)
            && let Ok(image) = self.clipboard.get_image()
        {
            if image.width > 8192 || image.height > 8192 || image.bytes.len() > 64 * 1024 * 1024 {
                return None;
            }
            let mut data = Vec::new();
            PngEncoder::new(&mut data)
                .write_image(
                    &image.bytes,
                    image.width as u32,
                    image.height as u32,
                    image::ExtendedColorType::Rgba8,
                )
                .ok()?;
            return allowed(data.len()).then_some(Clip {
                kind: ClipKind::Image,
                data,
            });
        }
        if sync.html
            && let Ok(html) = self.clipboard.get().html()
            && allowed(html.len())
        {
            return Some(Clip {
                kind: ClipKind::Html,
                data: html.into_bytes(),
            });
        }
        if (keep_history || sync.text)
            && let Ok(text) = self.clipboard.get_text()
            && allowed(text.len())
        {
            return Some(Clip {
                kind: ClipKind::Text,
                data: text.into_bytes(),
            });
        }
        if keep_history
            && let Ok(html) = self.clipboard.get().html()
            && allowed(html.len())
        {
            return Some(Clip {
                kind: ClipKind::Html,
                data: html.into_bytes(),
            });
        }
        None
    }

    pub fn copy(&mut self, clip: &Clip) -> Result<()> {
        ensure!(clip.valid(), "剪贴板内容无效");
        match clip.kind {
            ClipKind::Text => self
                .clipboard
                .set_text(std::str::from_utf8(&clip.data)?.to_owned())?,
            ClipKind::Html => self
                .clipboard
                .set_html(std::str::from_utf8(&clip.data)?.to_owned(), None)?,
            ClipKind::Image => {
                let image = decode(&clip.data, ImageFormat::Png, 8192)?;
                self.clipboard.set_image(ImageData {
                    width: image.width() as usize,
                    height: image.height() as usize,
                    bytes: Cow::Owned(image.into_raw()),
                })?;
            }
        }
        self.last = Some(digest(clip));
        self.sequence = sequence();
        Ok(())
    }
}

#[cfg(windows)]
fn sequence() -> Option<i64> {
    let count = unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() };
    (count != 0).then_some(i64::from(count))
}

#[cfg(target_os = "macos")]
fn sequence() -> Option<i64> {
    Some(objc2_app_kit::NSPasteboard::generalPasteboard().changeCount() as i64)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn sequence() -> Option<i64> {
    None
}

#[cfg(windows)]
fn sensitive() -> bool {
    use windows_sys::Win32::System::DataExchange::{
        IsClipboardFormatAvailable, RegisterClipboardFormatW,
    };
    [
        "ExcludeClipboardContentFromMonitorProcessing",
        "CanIncludeInClipboardHistory",
        "CanUploadToCloudClipboard",
    ]
    .iter()
    .any(|name| {
        let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let format = unsafe { RegisterClipboardFormatW(name.as_ptr()) };
        format != 0 && unsafe { IsClipboardFormatAvailable(format) } != 0
    })
}

#[cfg(target_os = "macos")]
fn sensitive() -> bool {
    use objc2_app_kit::NSPasteboard;
    use objc2_foundation::NSString;
    let pasteboard = NSPasteboard::generalPasteboard();
    pasteboard.types().is_some_and(|types| {
        [
            "org.nspasteboard.ConcealedType",
            "org.nspasteboard.TransientType",
            "org.nspasteboard.AutoGeneratedType",
        ]
        .iter()
        .any(|name| types.containsObject(&NSString::from_str(name)))
    })
}

#[cfg(not(any(windows, target_os = "macos")))]
fn sensitive() -> bool {
    false
}

pub fn decode(bytes: &[u8], format: ImageFormat, max_dimension: u32) -> Result<image::RgbaImage> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(max_dimension);
    limits.max_image_height = Some(max_dimension);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    Ok(reader.decode().context("无法解码图片")?.into_rgba8())
}

fn digest(clip: &Clip) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update([clip.kind as u8]);
    hasher.update(&clip.data);
    hasher.finalize().into()
}
