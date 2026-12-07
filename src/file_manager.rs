use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

pub fn reveal(path: &Path) -> Result<()> {
    check_file(path)?;
    reveal_file(path)
}

fn check_file(path: &Path) -> Result<()> {
    ensure!(path.is_absolute(), "记录中的本机路径无效");
    let metadata = fs::symlink_metadata(path).context("文件已移动、删除或暂时无法访问")?;
    ensure!(metadata.is_file(), "原位置已不是普通文件");
    Ok(())
}

#[cfg(windows)]
fn reveal_file(path: &Path) -> Result<()> {
    use std::{os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::{
        System::Com::{
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree,
            CoUninitialize,
        },
        UI::Shell::{SHOpenFolderAndSelectItems, SHParseDisplayName},
    };

    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let init = unsafe {
        CoInitializeEx(
            ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    };
    ensure!(init >= 0, "无法初始化资源管理器（0x{:08X}）", init as u32);

    let mut item = ptr::null_mut();
    let parsed = unsafe {
        SHParseDisplayName(
            path.as_ptr(),
            ptr::null_mut(),
            &mut item,
            0,
            ptr::null_mut(),
        )
    };
    let result = if parsed >= 0 && !item.is_null() {
        let opened = unsafe { SHOpenFolderAndSelectItems(item, 0, ptr::null(), 0) };
        if opened >= 0 {
            Ok(())
        } else {
            Err(anyhow::anyhow!(
                "资源管理器无法显示该文件（0x{:08X}）",
                opened as u32
            ))
        }
    } else {
        Err(anyhow::anyhow!(
            "无法在资源管理器中定位路径（0x{:08X}）",
            parsed as u32
        ))
    };
    unsafe {
        CoTaskMemFree(item.cast());
        CoUninitialize();
    }
    result
}

#[cfg(target_os = "macos")]
fn reveal_file(path: &Path) -> Result<()> {
    let status = std::process::Command::new("/usr/bin/open")
        .arg("-R")
        .arg(path)
        .status()
        .context("无法启动 Finder")?;
    ensure!(status.success(), "Finder 无法显示该文件");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reveals_existing_absolute_file_paths() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let file = directory.path().join("传输 文件,1.txt");
        assert!(check_file(&file).is_err());
        assert!(check_file(directory.path()).is_err());
        assert!(check_file(Path::new("relative.txt")).is_err());
        fs::write(&file, b"test")?;
        check_file(&file)
    }
}
