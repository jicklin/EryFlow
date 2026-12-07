use anyhow::{Context as _, Result, ensure};
use eframe::egui::{Context, ViewportId};
use std::{cell::RefCell, ffi::OsString, fs, mem::size_of, path::Path, ptr};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    System::DataExchange::COPYDATASTRUCT,
    UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            MB_ICONERROR, MessageBoxW, SMTO_ABORTIFHUNG, SMTO_BLOCK, SMTO_ERRORONEXIT,
            SendMessageTimeoutW, WM_COPYDATA, WM_NCDESTROY,
        },
    },
};

const SEND_FILE: &str = "--send-file";
const MESSAGE_TAG: usize = 0x4552_5946;
const MAX_PATH_UNITS: usize = 32767;

thread_local! {
    static INBOX: RefCell<Option<Inbox>> = const { RefCell::new(None) };
}

struct Inbox {
    ctx: Context,
    pending: Option<String>,
}

pub fn launch_requested() -> bool {
    std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == SEND_FILE)
}

pub fn selected_file() -> Result<Option<String>> {
    parse(std::env::args_os().skip(1))
}

fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Option<String>> {
    if args.next().is_none_or(|arg| arg != SEND_FILE) {
        return Ok(None);
    }
    let path = args.next().context("请选择一个文件")?;
    ensure!(args.next().is_none(), "一次只能发送一个文件");
    let path = path
        .into_string()
        .map_err(|_| anyhow::anyhow!("文件路径无法识别"))?;
    ensure!(Path::new(&path).is_absolute(), "需要文件的完整路径");
    ensure!(
        fs::symlink_metadata(&path)
            .context("无法访问选中的文件")?
            .is_file(),
        "请选择普通文件，不支持文件夹或符号链接"
    );
    Ok(Some(path))
}

pub fn listen(window: HWND, ctx: &Context) -> Result<()> {
    ensure!(
        unsafe { SetWindowSubclass(window, Some(receive), MESSAGE_TAG, 0) } != 0,
        "无法启用资源管理器发送入口"
    );
    INBOX.with_borrow_mut(|inbox| {
        *inbox = Some(Inbox {
            ctx: ctx.clone(),
            pending: None,
        })
    });
    Ok(())
}

pub fn take_file() -> Option<String> {
    INBOX.with_borrow_mut(|inbox| inbox.as_mut()?.pending.take())
}

fn decode_path(units: &[u16]) -> Option<String> {
    if units.is_empty() || units.len() > MAX_PATH_UNITS || units.contains(&0) {
        return None;
    }
    let path = String::from_utf16(units).ok()?;
    Path::new(&path).is_absolute().then_some(path)
}

unsafe extern "system" fn receive(
    window: HWND,
    message: u32,
    param: WPARAM,
    data: LPARAM,
    subclass: usize,
    _reference: usize,
) -> LRESULT {
    if message == WM_NCDESTROY {
        unsafe { RemoveWindowSubclass(window, Some(receive), subclass) };
        let _ = INBOX.try_with(|inbox| inbox.replace(None));
    } else if message == WM_COPYDATA && data != 0 {
        let packet = unsafe { &*(data as *const COPYDATASTRUCT) };
        if packet.dwData == MESSAGE_TAG {
            let bytes = packet.cbData as usize;
            let accepted = if bytes != 0
                && bytes <= MAX_PATH_UNITS * size_of::<u16>()
                && bytes.is_multiple_of(size_of::<u16>())
                && !packet.lpData.is_null()
            {
                let raw = unsafe { std::slice::from_raw_parts(packet.lpData.cast::<u8>(), bytes) };
                let units: Vec<_> = raw
                    .chunks_exact(2)
                    .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                    .collect();
                decode_path(&units).and_then(|path| {
                    INBOX.with_borrow_mut(|inbox| {
                        let inbox = inbox.as_mut()?;
                        inbox.pending = Some(path);
                        Some(inbox.ctx.clone())
                    })
                })
            } else {
                None
            };
            if let Some(ctx) = accepted {
                ctx.request_repaint_of(ViewportId::ROOT);
                return 1;
            }
            return 0;
        }
    }
    unsafe { DefSubclassProc(window, message, param, data) }
}

pub fn forward(window: HWND, path: &str) -> Result<()> {
    let mut units: Vec<_> = path.encode_utf16().collect();
    ensure!(units.len() <= MAX_PATH_UNITS, "文件路径过长");
    let packet = COPYDATASTRUCT {
        dwData: MESSAGE_TAG,
        cbData: (units.len() * size_of::<u16>()) as u32,
        lpData: units.as_mut_ptr().cast(),
    };
    let mut accepted = 0;
    let delivered = unsafe {
        SendMessageTimeoutW(
            window,
            WM_COPYDATA,
            0,
            &packet as *const _ as LPARAM,
            SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT,
            1500,
            &mut accepted,
        )
    };
    ensure!(
        delivered != 0 && accepted == 1,
        "无法把文件交给正在运行的 EryFlow，请更新或重启该程序后重试"
    );
    Ok(())
}

pub fn show_error(error: &anyhow::Error) {
    let title: Vec<_> = "通过 EryFlow 发送".encode_utf16().chain([0]).collect();
    let text: Vec<_> = format!("{error:#}").encode_utf16().chain([0]).collect();
    unsafe { MessageBoxW(ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_ICONERROR) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_exactly_one_regular_file() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("测试 文件 & 1.txt");
        fs::write(&path, b"test")?;
        let flag = OsString::from(SEND_FILE);
        assert!(parse([flag.clone()].into_iter()).is_err());
        assert!(parse([flag.clone(), "relative.txt".into()].into_iter()).is_err());
        assert!(parse([flag.clone(), temp.path().into()].into_iter()).is_err());
        assert!(
            parse([flag.clone(), path.as_os_str().into(), "extra".into()].into_iter()).is_err()
        );
        assert_eq!(
            parse([flag, path.as_os_str().into()].into_iter())?,
            Some(path.to_string_lossy().into_owned())
        );
        Ok(())
    }

    #[test]
    fn validates_forwarded_unicode_path() {
        let path = r"C:\文件 夹\报告 & 结果.txt";
        assert_eq!(
            decode_path(&path.encode_utf16().collect::<Vec<_>>()).as_deref(),
            Some(path)
        );
        assert!(decode_path(&[0xd800]).is_none());
        assert!(decode_path(&[67, 58, 92, 0, 65]).is_none());
        assert!(decode_path(&vec![65; MAX_PATH_UNITS + 1]).is_none());
    }

    #[test]
    fn forwards_file_to_existing_window_inbox() -> Result<()> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE,
        };

        let class: Vec<_> = "STATIC".encode_utf16().chain([0]).collect();
        let window = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        ensure!(!window.is_null(), "无法创建测试窗口");
        let path = r"C:\文件 夹\报告 & 结果.txt";
        let result = listen(window, &Context::default()).and_then(|()| forward(window, path));
        let received = take_file();
        unsafe { DestroyWindow(window) };
        result?;
        assert_eq!(received.as_deref(), Some(path));
        assert!(take_file().is_none());
        Ok(())
    }
}
