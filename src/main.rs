#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod audio;
mod clip_preview;
mod clipboard;
mod config;
mod deskflow;
mod discovery;
mod file_clip;
mod html_text;
mod icon;
mod identity;
mod network;
#[cfg(any(windows, target_os = "macos"))]
mod pet;
mod screen;
mod shortcut;
mod transfer;
#[cfg(any(windows, target_os = "macos"))]
mod tray;
mod wire;

fn main() -> anyhow::Result<()> {
    app::run()
}
