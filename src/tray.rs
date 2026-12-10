use crate::audio::Sharing;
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
    #[cfg(windows)]
    root: isize,
    #[cfg(target_os = "macos")]
    hidden: Arc<AtomicBool>,
    quitting: Arc<AtomicBool>,
    theater_requested: Arc<AtomicBool>,
    pet_todo_requested: Arc<AtomicBool>,
    pet_news_requested: Arc<AtomicBool>,
    pet_news_item: MenuItem,
    pet_news_count: usize,
    inbox_requested: Arc<AtomicBool>,
    inbox_item: MenuItem,
    inbox_count: usize,
    audio_requested: Arc<AtomicBool>,
    audio_item: MenuItem,
    audio_sharing: Sharing,
    port_lookup_requested: Arc<AtomicBool>,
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
pub(crate) fn root_handle(creation: &eframe::CreationContext<'_>) -> Result<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let RawWindowHandle::Win32(handle) = creation.window_handle()?.as_raw() else {
        anyhow::bail!("未找到 Windows 主窗口")
    };
    Ok(handle.hwnd.get())
}

#[cfg(windows)]
pub(crate) fn root_hidden(root: isize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};
    unsafe { IsIconic(root as _) != 0 || IsWindowVisible(root as _) == 0 }
}

#[cfg(windows)]
pub fn mark_instance(
    creation: &eframe::CreationContext<'_>,
    directory: &std::path::Path,
) -> Result<()> {
    use windows_sys::Win32::UI::WindowsAndMessaging::SetPropW;
    let key = window_key(directory)?;
    let window = root_handle(creation)? as _;
    crate::shell_send::listen(window, &creation.egui_ctx)?;
    if unsafe { SetPropW(window, key.as_ptr(), 1usize as _) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

#[cfg(windows)]
pub fn activate_instance(directory: &std::path::Path, selected_file: Option<&str>) -> Result<bool> {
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
                if let Some(path) = selected_file {
                    crate::shell_send::forward(window, path)?;
                }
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
        let inbox_item = MenuItem::with_id("inbox", "设备收件箱", true, None);
        menu.append(&inbox_item)?;
        let audio_sharing = Sharing::Unavailable;
        let audio_item = MenuItem::with_id("audio-sharing", audio_sharing.action(), false, None);
        menu.append(&audio_item)?;
        menu.append(&MenuItem::with_id("port-lookup", "端口查询", true, None))?;
        menu.append(&MenuItem::with_id("pet-todo", "宠物待办", true, None))?;
        let pet_news_item = MenuItem::with_id("pet-news", "宠物小报", true, None);
        menu.append(&pet_news_item)?;
        menu.append(&MenuItem::with_id(
            "pet-theater",
            "摸鱼半分钟 · 宠物短剧",
            true,
            None,
        ))?;
        menu.append(&MenuItem::with_id("hide", "隐藏到托盘", true, None))?;
        menu.append(&MenuItem::with_id("quit", "退出 EryFlow", true, None))?;
        let pixels = crate::icon::status()?;
        let (width, height) = pixels.dimensions();
        let quitting = Arc::new(AtomicBool::new(false));
        let exit = quitting.clone();
        #[cfg(target_os = "macos")]
        let hidden = Arc::new(AtomicBool::new(false));
        #[cfg(target_os = "macos")]
        let hidden_from_menu = hidden.clone();
        let theater_requested = Arc::new(AtomicBool::new(false));
        let play = theater_requested.clone();
        let pet_todo_requested = Arc::new(AtomicBool::new(false));
        let todo = pet_todo_requested.clone();
        let pet_news_requested = Arc::new(AtomicBool::new(false));
        let news = pet_news_requested.clone();
        let inbox_requested = Arc::new(AtomicBool::new(false));
        let inbox = inbox_requested.clone();
        let audio_requested = Arc::new(AtomicBool::new(false));
        let audio = audio_requested.clone();
        let port_lookup_requested = Arc::new(AtomicBool::new(false));
        let port_lookup = port_lookup_requested.clone();
        let menu_ctx = ctx.clone();
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| match event.id.as_ref() {
            "show" => {
                #[cfg(target_os = "macos")]
                hidden_from_menu.store(false, Ordering::Release);
                show(
                    &menu_ctx,
                    #[cfg(windows)]
                    window,
                );
            }
            "inbox" => {
                inbox.store(true, Ordering::Release);
                #[cfg(target_os = "macos")]
                hidden_from_menu.store(false, Ordering::Release);
                show(
                    &menu_ctx,
                    #[cfg(windows)]
                    window,
                );
            }
            "hide" => {
                #[cfg(target_os = "macos")]
                hidden_from_menu.store(true, Ordering::Release);
                menu_ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Visible(false));
            }
            "audio-sharing" => {
                audio.store(true, Ordering::Release);
                menu_ctx.request_repaint_of(ViewportId::ROOT);
            }
            "port-lookup" => {
                port_lookup.store(true, Ordering::Release);
                menu_ctx.request_repaint_of(ViewportId::ROOT);
            }
            "pet-theater" => {
                play.store(true, Ordering::Release);
                menu_ctx.request_repaint_of(ViewportId::ROOT);
            }
            "pet-todo" => {
                todo.store(true, Ordering::Release);
                menu_ctx.request_repaint_of(ViewportId::ROOT);
            }
            "pet-news" => {
                news.store(true, Ordering::Release);
                menu_ctx.request_repaint_of(ViewportId::ROOT);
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
        Ok(Self {
            icon,
            #[cfg(windows)]
            root: window,
            #[cfg(target_os = "macos")]
            hidden,
            quitting,
            theater_requested,
            pet_todo_requested,
            pet_news_requested,
            pet_news_item,
            pet_news_count: 0,
            inbox_requested,
            inbox_item,
            inbox_count: 0,
            audio_requested,
            audio_item,
            audio_sharing,
            port_lookup_requested,
        })
    }

    pub fn take_audio_request(&self) -> bool {
        self.audio_requested.swap(false, Ordering::AcqRel)
    }

    pub fn take_port_lookup_request(&self) -> bool {
        self.port_lookup_requested.swap(false, Ordering::AcqRel)
    }

    pub fn update_audio_sharing(&mut self, sharing: Sharing) {
        if sharing != self.audio_sharing {
            self.audio_sharing = sharing;
            self.audio_item.set_text(sharing.action());
            self.audio_item.set_enabled(sharing.can_toggle());
        }
    }

    pub fn take_theater_request(&self) -> bool {
        self.theater_requested.swap(false, Ordering::AcqRel)
    }

    pub fn take_pet_todo_request(&self) -> bool {
        self.pet_todo_requested.swap(false, Ordering::AcqRel)
    }

    pub fn take_pet_news_request(&self) -> bool {
        self.pet_news_requested.swap(false, Ordering::AcqRel)
    }

    pub fn update_pet_news_count(&mut self, count: usize) {
        if count != self.pet_news_count {
            self.pet_news_count = count;
            self.pet_news_item.set_text(if count == 0 {
                "宠物小报".into()
            } else {
                format!("宠物小报（{count} 条未读）")
            });
        }
    }

    pub fn take_inbox_request(&self) -> bool {
        self.inbox_requested.swap(false, Ordering::AcqRel)
    }

    pub fn update_inbox_count(&mut self, count: usize) {
        if self.inbox_count != count {
            self.inbox_count = count;
            self.inbox_item.set_text(crate::app::inbox_label(count));
        }
    }

    pub fn root_hidden(&self) -> bool {
        #[cfg(windows)]
        return root_hidden(self.root);
        #[cfg(target_os = "macos")]
        return self.hidden.load(Ordering::Acquire);
    }

    pub fn handle_close(&self, ctx: &Context) -> bool {
        if ctx.input(|input| input.viewport().close_requested())
            && !self.quitting.load(Ordering::Acquire)
        {
            #[cfg(target_os = "macos")]
            self.hidden.store(true, Ordering::Release);
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            return true;
        }
        false
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        let _ = self.icon.set_visible(false);
    }
}
