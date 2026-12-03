use anyhow::Result;
use eframe::egui::{Context, ViewportCommand, ViewportId};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder,
    menu::{Menu, MenuEvent, MenuItem},
};

pub struct Tray {
    icon: TrayIcon,
    quitting: Arc<AtomicBool>,
}

#[cfg(windows)]
fn window_key(directory: &std::path::Path) -> Result<Vec<u16>> {
    use sha2::{Digest, Sha256};
    let path = directory.canonicalize()?;
    let digest = Sha256::digest(path.to_string_lossy().to_lowercase().as_bytes());
    Ok(format!("EryFlow.Root.{}", hex::encode(digest))
        .encode_utf16()
        .chain([0])
        .collect())
}

#[cfg(windows)]
fn root_handle(creation: &eframe::CreationContext<'_>) -> Result<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let RawWindowHandle::Win32(handle) = creation.window_handle()?.as_raw() else {
        anyhow::bail!("未找到 Windows 主窗口")
    };
    Ok(handle.hwnd.get())
}

#[cfg(windows)]
pub fn mark_instance(
    creation: &eframe::CreationContext<'_>,
    directory: &std::path::Path,
) -> Result<()> {
    use windows_sys::Win32::UI::WindowsAndMessaging::SetPropW;
    let key = window_key(directory)?;
    if unsafe { SetPropW(root_handle(creation)? as _, key.as_ptr(), 1usize as _) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

#[cfg(windows)]
pub fn activate_instance(directory: &std::path::Path) -> Result<bool> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetPropW};
    let key = window_key(directory)?;
    for _ in 0..30 {
        let mut window = std::ptr::null_mut();
        loop {
            window = unsafe {
                FindWindowExW(
                    std::ptr::null_mut(),
                    window,
                    std::ptr::null(),
                    std::ptr::null(),
                )
            };
            if window.is_null() {
                break;
            }
            if !unsafe { GetPropW(window, key.as_ptr()) }.is_null() {
                show_native(window as isize);
                return Ok(true);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Ok(false)
}

#[cfg(windows)]
fn show_native(window: isize) {
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            IsIconic, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindowAsync,
        };
        let hwnd = window as windows_sys::Win32::Foundation::HWND;
        ShowWindowAsync(
            hwnd,
            if IsIconic(hwnd) != 0 {
                SW_RESTORE
            } else {
                SW_SHOW
            },
        );
        SetForegroundWindow(hwnd);
    }
}

fn show(ctx: &Context, #[cfg(windows)] window: isize) {
    #[cfg(windows)]
    show_native(window);
    for command in [
        ViewportCommand::Visible(true),
        ViewportCommand::Minimized(false),
        ViewportCommand::Focus,
    ] {
        ctx.send_viewport_cmd_to(ViewportId::ROOT, command);
    }
    ctx.request_repaint_of(ViewportId::ROOT);
}

impl Tray {
    pub fn new(creation: &eframe::CreationContext<'_>) -> Result<Self> {
        let ctx = &creation.egui_ctx;
        #[cfg(windows)]
        let window = root_handle(creation)?;
        let menu = Menu::new();
        menu.append(&MenuItem::with_id("show", "显示主窗口", true, None))?;
        menu.append(&MenuItem::with_id("hide", "隐藏到托盘", true, None))?;
        menu.append(&MenuItem::with_id("quit", "退出 EryFlow", true, None))?;
        let pixels = crate::icon::status()?;
        let (width, height) = pixels.dimensions();
        let quitting = Arc::new(AtomicBool::new(false));
        let exit = quitting.clone();
        let menu_ctx = ctx.clone();
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| match event.id.as_ref() {
            "show" => show(
                &menu_ctx,
                #[cfg(windows)]
                window,
            ),
            "hide" => {
                menu_ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Visible(false))
            }
            "quit" => {
                exit.store(true, Ordering::Release);
                #[cfg(windows)]
                unsafe {
                    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
                    show(&menu_ctx, window);
                    PostMessageW(window as _, WM_CLOSE, 0, 0);
                }
                #[cfg(not(windows))]
                menu_ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close);
            }
            _ => {}
        }));
        #[cfg(windows)]
        {
            use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};
            let icon_ctx = ctx.clone();
            TrayIconEvent::set_event_handler(Some(move |event| {
                if matches!(
                    event,
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    }
                ) {
                    show(&icon_ctx, window);
                }
            }));
        }
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(cfg!(target_os = "macos"))
            .with_icon_as_template(cfg!(target_os = "macos"))
            .with_tooltip("EryFlow")
            .with_icon(Icon::from_rgba(pixels.into_raw(), width, height)?)
            .build()?;
        Ok(Self { icon, quitting })
    }

    pub fn handle_close(&self, ctx: &Context) {
        if ctx.input(|input| input.viewport().close_requested())
            && !self.quitting.load(Ordering::Acquire)
        {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        let _ = self.icon.set_visible(false);
    }
}
