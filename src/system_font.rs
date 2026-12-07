use eframe::egui::FontData;
use std::fs;

#[cfg(windows)]
pub fn cjk() -> Option<FontData> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf, sync::OnceLock};
    use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;

    static PRIMARY: OnceLock<Option<(memmap2::Mmap, fs::File)>> = OnceLock::new();
    static FALLBACK: OnceLock<Option<(memmap2::Mmap, fs::File)>> = OnceLock::new();
    let mut directory = [0; 260];
    let length =
        unsafe { GetSystemWindowsDirectoryW(directory.as_mut_ptr(), directory.len() as u32) }
            as usize;
    if length == 0 || length >= directory.len() {
        return None;
    }
    let fonts = PathBuf::from(OsString::from_wide(&directory[..length])).join("Fonts");
    for (name, cache) in [("msyh.ttc", &PRIMARY), ("simhei.ttf", &FALLBACK)] {
        let path = fonts.join(name);
        if let Some((mapped, _deny_writes_and_deletion)) =
            cache.get_or_init(|| map_system_font(&path))
        {
            return Some(FontData::from_static(mapped));
        }
        if let Ok(font) = fs::read(path) {
            return Some(FontData::from_owned(font));
        }
    }
    None
}

#[cfg(windows)]
fn map_system_font(path: &std::path::Path) -> Option<(memmap2::Mmap, fs::File)> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

    let deny_writes_and_deletion = fs::File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .ok()?;
    let mapped = unsafe { memmap2::Mmap::map(&deny_writes_and_deletion) }.ok()?;
    Some((mapped, deny_writes_and_deletion))
}

#[cfg(not(windows))]
pub fn cjk() -> Option<FontData> {
    [
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/Supplemental/Songti.ttc",
    ]
    .into_iter()
    .find_map(|path| fs::read(path).ok().map(FontData::from_owned))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use eframe::egui::{self, FontFamily, FontId};

    #[test]
    fn mapped_system_font_is_reused_and_renders_cjk() {
        let Some(font) = cjk() else { return };
        let std::borrow::Cow::Borrowed(bytes) = font.font else {
            panic!("expected a mapped system font");
        };
        assert_eq!(bytes.as_ptr(), cjk().unwrap().as_ref().as_ptr());

        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert("system-cjk".into(), font.into());
        fonts
            .families
            .insert(FontFamily::Proportional, vec!["system-cjk".into()]);
        ctx.set_fonts(fonts);
        let _ = ctx.run(Default::default(), |ctx| {
            ctx.fonts(|fonts| {
                let font = FontId::proportional(16.0);
                for character in ['剪', '贴', '板', '宠', '物'] {
                    assert!(fonts.has_glyph(&font, character));
                }
            });
        });
    }
}
