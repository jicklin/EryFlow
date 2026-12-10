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
    sync::{Arc, Weak, mpsc},
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Serialize, Deserialize)]
pub struct Entry {
    pub clip: Arc<Clip>,
    pub origin: String,
    pub timestamp: u64,
    pub pinned: bool,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct History {
    pub entries: Vec<Entry>,
}
impl History {
    pub fn record(
        &mut self,
        origin: String,
        clip: Arc<Clip>,
        limit: usize,
        capacity: Option<usize>,
    ) -> bool {
        if capacity.is_some_and(|capacity| clip.data.len() > capacity) {
            return false;
        }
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
        self.trim(limit, capacity);
        true
    }
    pub fn trim(&mut self, limit: usize, capacity: Option<usize>) -> bool {
        let original_len = self.entries.len();
        let mut bytes = capacity.map(|_| {
            self.entries
                .iter()
                .map(|entry| entry.clip.data.len())
                .sum::<usize>()
        });
        while self.entries.len() > limit
            || bytes
                .zip(capacity)
                .is_some_and(|(bytes, capacity)| bytes > capacity)
        {
            let index = self
                .entries
                .iter()
                .rposition(|entry| !entry.pinned)
                .unwrap_or(self.entries.len() - 1);
            let removed_bytes = self.entries.remove(index).clip.data.len();
            if let Some(bytes) = &mut bytes {
                *bytes -= removed_bytes;
            }
        }
        self.entries.len() != original_len
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(content: &[u8]) -> Arc<Clip> {
        Arc::new(Clip {
            kind: ClipKind::Text,
            data: content.to_vec(),
        })
    }

    #[test]
    fn history_capacity_evicts_oldest_unpinned_first() {
        let mut history = History::default();
        history.record("local".into(), text(b"pin"), 10, Some(12));
        history.entries[0].pinned = true;
        history.record("local".into(), text(b"old"), 10, Some(12));
        history.record("peer".into(), text(b"new"), 10, Some(12));

        assert!(history.trim(10, Some(6)));
        assert_eq!(history.entries.len(), 2);
        assert_eq!(history.entries[0].clip.data, b"new");
        assert!(history.entries[1].pinned);
        assert!(!history.record("local".into(), text(b"oversized"), 10, Some(6)));
        assert_eq!(history.entries.len(), 2);

        assert!(history.trim(1, Some(6)));
        assert!(history.entries[0].pinned);
        assert!(history.trim(1, Some(2)));
        assert!(history.entries.is_empty());
    }

    #[test]
    fn unlimited_capacity_still_respects_record_count() {
        let mut history = History::default();
        assert!(history.record("local".into(), text(b"old"), 2, Some(3)));
        assert!(history.record("local".into(), text(b"larger than the old limit"), 2, None));
        assert_eq!(history.entries.len(), 2);

        assert!(history.record("peer".into(), text(b"new"), 2, None));
        assert_eq!(history.entries.len(), 2);
        assert_eq!(history.entries[1].clip.data, b"larger than the old limit");
    }
}

enum Job {
    Poll(ClipPolicy, bool),
    Copy(Arc<Clip>, Option<Weak<()>>),
    QuickCopy(Arc<Clip>, u64),
    DeveloperText(String),
}

pub enum Outcome {
    QuickCopy(u64, Result<()>),
    Polled(Result<Option<Arc<Clip>>>),
    Notice(String),
}

pub struct Worker {
    jobs: Option<mpsc::SyncSender<Job>>,
    pub results: mpsc::Receiver<Outcome>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Worker {
    pub fn start(wake: impl Fn() + Send + 'static) -> Result<Self> {
        let (jobs, requests) = mpsc::sync_channel(4);
        let (events, results) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("clipboard".into())
            .spawn(move || {
                #[cfg(target_os = "macos")]
                let desktop = objc2::rc::autoreleasepool(|_| Desktop::open());
                #[cfg(not(target_os = "macos"))]
                let desktop = Desktop::open();
                let mut desktop = match desktop {
                    Ok(desktop) => desktop,
                    Err(error) => {
                        let _ =
                            events.send(Outcome::Notice(format!("无法打开系统剪贴板：{error:#}")));
                        wake();
                        return;
                    }
                };
                for job in requests {
                    let process = || match job {
                        Job::Poll(policy, history) => {
                            Some(Outcome::Polled(desktop.poll(&policy, history)))
                        }
                        Job::QuickCopy(clip, generation) => Some(Outcome::QuickCopy(
                            generation,
                            desktop.copy(&clip, || true).map(|_| ()),
                        )),
                        Job::DeveloperText(text) => {
                            let message = match desktop.copy_developer_text(text) {
                                Ok(()) => "已复制开发工具结果（仅本机）。".into(),
                                Err(error) => format!("写入剪贴板失败：{error:#}"),
                            };
                            Some(Outcome::Notice(message))
                        }
                        Job::Copy(clip, session) => {
                            let active = || {
                                session
                                    .as_ref()
                                    .is_none_or(|token| token.strong_count() != 0)
                            };
                            if !active() {
                                return None;
                            }
                            match desktop.copy(&clip, active) {
                                Ok(true) if session.is_none() => {
                                    Some(Outcome::Notice("已复制。返回目标窗口后粘贴。".into()))
                                }
                                Err(error) => {
                                    Some(Outcome::Notice(format!("写入剪贴板失败：{error:#}")))
                                }
                                _ => None,
                            }
                        }
                    };
                    #[cfg(target_os = "macos")]
                    let outcome = objc2::rc::autoreleasepool(|_| process());
                    #[cfg(not(target_os = "macos"))]
                    let outcome = process();
                    if let Some(outcome) = outcome {
                        let changed = !matches!(&outcome, Outcome::Polled(Ok(None)));
                        if events.send(outcome).is_err() {
                            break;
                        }
                        if changed {
                            wake();
                        }
                    }
                }
            })?;
        Ok(Self {
            jobs: Some(jobs),
            results,
            thread: Some(thread),
        })
    }

    pub fn poll(&self, policy: ClipPolicy, history: bool) -> bool {
        self.jobs
            .as_ref()
            .is_some_and(|jobs| jobs.try_send(Job::Poll(policy, history)).is_ok())
    }

    pub fn copy(&self, clip: Arc<Clip>, session: Option<Weak<()>>) -> Result<()> {
        self.submit(Job::Copy(clip, session))
    }
    pub fn quick_copy(&self, clip: Arc<Clip>, generation: u64) -> Result<()> {
        self.submit(Job::QuickCopy(clip, generation))
    }
    pub fn copy_developer_text(&self, text: String) -> Result<()> {
        self.submit(Job::DeveloperText(text))
    }
    fn submit(&self, job: Job) -> Result<()> {
        match self
            .jobs
            .as_ref()
            .context("剪贴板线程已关闭")?
            .try_send(job)
        {
            Ok(()) => Ok(()),
            Err(mpsc::TrySendError::Full(_)) => anyhow::bail!("剪贴板正忙，请稍后重试"),
            Err(mpsc::TrySendError::Disconnected(_)) => anyhow::bail!("剪贴板线程已关闭"),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.jobs.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Desktop {
    clipboard: Clipboard,
    last: Option<[u8; 32]>,
    sequence: Option<i64>,
    staged_files: Option<tempfile::TempDir>,
}
impl Desktop {
    pub fn open() -> Result<Self> {
        Ok(Self {
            clipboard: Clipboard::new()?,
            last: None,
            sequence: sequence(),
            staged_files: None,
        })
    }

    pub fn poll(&mut self, sync: &ClipPolicy, keep_history: bool) -> Result<Option<Arc<Clip>>> {
        if !keep_history && !sync.sync {
            return Ok(None);
        }
        let current = sequence();
        if current.is_some() && current == self.sequence {
            return Ok(None);
        }
        if sensitive() {
            self.sequence = current;
            return Ok(None);
        }
        let clip = if let Ok(paths) = self.clipboard.get().file_list()
            && !paths.is_empty()
        {
            self.sequence = current;
            if !sync.files {
                return Ok(None);
            }
            let limit = if keep_history {
                MAX_CLIP
            } else {
                sync.max_kib.saturating_mul(1024)
            };
            Clip {
                kind: ClipKind::Files,
                data: crate::file_clip::capture(&paths, limit)?,
            }
        } else if let Some(clip) = self.read(sync, keep_history) {
            clip
        } else {
            return Ok(None);
        };
        self.sequence = current;
        let fingerprint = digest(&clip);
        if self.last.replace(fingerprint) == Some(fingerprint) {
            return Ok(None);
        }
        Ok(Some(Arc::new(clip)))
    }

    fn read(&mut self, sync: &ClipPolicy, keep_history: bool) -> Option<Clip> {
        let max = if keep_history {
            MAX_CLIP
        } else {
            sync.max_kib.saturating_mul(1024).min(MAX_CLIP)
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

    fn copy_developer_text(&mut self, text: String) -> Result<()> {
        let clip = Clip {
            kind: ClipKind::Text,
            data: text.into_bytes(),
        };
        if clip.data.is_empty() {
            self.clipboard.clear()?;
            self.staged_files = None;
            self.last = None;
            self.sequence = sequence();
        } else {
            self.copy(&clip, || true)?;
        }
        Ok(())
    }

    fn copy(&mut self, clip: &Clip, active: impl Fn() -> bool) -> Result<bool> {
        ensure!(clip.valid(), "剪贴板内容无效");
        let before = sequence();
        match clip.kind {
            ClipKind::Text => self
                .clipboard
                .set_text(std::str::from_utf8(&clip.data)?.to_owned())?,
            ClipKind::Html => {
                let html = std::str::from_utf8(&clip.data)?;
                let plain = crate::html_text::extract(html);
                self.clipboard
                    .set_html(html, (!plain.is_empty()).then_some(plain.as_str()))?;
            }
            ClipKind::Image => {
                let image = decode(&clip.data, ImageFormat::Png, 8192)?;
                if !active() {
                    return Ok(false);
                }
                ensure!(sequence() == before, "系统剪贴板已变化，未覆盖新内容");
                self.clipboard.set_image(ImageData {
                    width: image.width() as usize,
                    height: image.height() as usize,
                    bytes: Cow::Owned(image.into_raw()),
                })?;
            }
            ClipKind::Files => {
                let (directory, paths) = crate::file_clip::stage(&clip.data)?;
                if !active() {
                    return Ok(false);
                }
                ensure!(sequence() == before, "系统剪贴板已变化，未覆盖新内容");
                self.clipboard.set().file_list(&paths)?;
                self.staged_files = Some(directory);
            }
        }
        if clip.kind != ClipKind::Files {
            self.staged_files = None;
        }
        self.last = Some(digest(clip));
        self.sequence = sequence();
        Ok(true)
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
