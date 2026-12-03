use crate::wire::MAX_CLIP;
use anyhow::{Context, Result, ensure};
use std::{fs, io::Read, path::PathBuf};

const MAX_FILES: usize = 128;

pub(crate) fn valid_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    !name.is_empty()
        && name.len() <= 255
        && !name.ends_with([' ', '.'])
        && !name.contains(|ch: char| ch.is_control() || "<>:\"/\\|?*".contains(ch))
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|tail| {
                matches!(
                    tail,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
}

pub fn capture(paths: &[PathBuf], limit: usize) -> Result<Vec<u8>> {
    ensure!(
        (1..=MAX_FILES).contains(&paths.len()),
        "每条最多支持 {MAX_FILES} 个文件"
    );
    let limit = limit.min(MAX_CLIP);
    let mut data = Vec::new();
    for path in paths {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| valid_name(name))
            .context("文件名无法跨平台使用")?;
        ensure!(
            path.is_absolute() && fs::symlink_metadata(path)?.is_file(),
            "仅支持普通文件，不支持文件夹或链接"
        );
        let file = fs::File::open(path)?;
        let metadata = file.metadata()?;
        let budget = limit
            .checked_sub(data.len() + 5 + name.len())
            .context("文件总大小超过上限")?;
        ensure!(
            metadata.is_file() && metadata.len() <= budget as u64,
            "文件总大小超过上限或不是普通文件"
        );
        data.push(name.len() as u8);
        data.extend_from_slice(&(metadata.len() as u32).to_be_bytes());
        data.extend_from_slice(name.as_bytes());
        let size = file.take(metadata.len() + 1).read_to_end(&mut data)?;
        ensure!(size as u64 == metadata.len(), "读取期间文件大小发生变化");
    }
    Ok(data)
}

pub fn entries(mut data: &[u8]) -> Result<Vec<(&str, &[u8])>> {
    ensure!(
        !data.is_empty() && data.len() <= MAX_CLIP,
        "文件列表大小无效"
    );
    let mut files = Vec::new();
    while !data.is_empty() {
        ensure!(files.len() < MAX_FILES && data.len() >= 5, "文件列表无效");
        let name_len = data[0] as usize;
        let size = u32::from_be_bytes(data[1..5].try_into()?) as usize;
        let (name, rest) = data[5..]
            .split_at_checked(name_len)
            .context("文件名不完整")?;
        let name = std::str::from_utf8(name)?;
        ensure!(valid_name(name), "文件名无效");
        let (bytes, rest) = rest.split_at_checked(size).context("文件内容不完整")?;
        files.push((name, bytes));
        data = rest;
    }
    Ok(files)
}

pub fn stage(data: &[u8]) -> Result<(tempfile::TempDir, Vec<PathBuf>)> {
    let files = entries(data)?;
    let dir = tempfile::Builder::new()
        .prefix("eryflow-clipboard-")
        .tempdir()?;
    let mut paths = Vec::with_capacity(files.len());
    for (index, (name, bytes)) in files.into_iter().enumerate() {
        let parent = dir.path().join(index.to_string());
        fs::create_dir(&parent)?;
        let path = parent.join(name);
        fs::write(&path, bytes)?;
        paths.push(path);
    }
    Ok((dir, paths))
}
