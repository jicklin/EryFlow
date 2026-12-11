#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod audio;
mod clip_preview;
mod clipboard;
mod config;
mod deskflow;
mod dev_clipboard;
mod discovery;
mod favorites;
mod file_clip;
#[cfg(any(windows, target_os = "macos"))]
mod file_manager;
mod html_text;
mod icon;
mod identity;
mod network;
#[cfg(any(windows, target_os = "macos"))]
mod pet;
#[cfg(any(windows, target_os = "macos"))]
mod pet_news;
#[cfg(any(windows, target_os = "macos"))]
mod pet_todo;
#[cfg(any(windows, target_os = "macos"))]
mod port_lookup;
mod remote_input;
mod remote_session;
mod remote_view;
mod screen;
#[cfg(windows)]
mod shell_send;
mod shortcut;
mod system_font;
mod transfer;
#[cfg(any(windows, target_os = "macos"))]
mod tray;
#[cfg(windows)]
mod windows_loop;
mod wire;

fn main() -> anyhow::Result<()> {
    let result = app::run();
    #[cfg(windows)]
    if shell_send::launch_requested()
        && let Err(error) = &result
    {
        shell_send::show_error(error);
    }
    result
}
