#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod audio;
mod clipboard;
mod config;
mod deskflow;
mod discovery;
mod file_clip;
mod identity;
mod network;
mod screen;
mod transfer;
mod wire;

fn main() -> anyhow::Result<()> {
    app::run()
}
