pub fn window() -> eframe::egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../assets/icons/window.png"))
        .expect("embedded EryFlow window icon")
}

#[cfg(any(windows, target_os = "macos"))]
pub fn status() -> image::ImageResult<image::RgbaImage> {
    let bytes: &[u8] = if cfg!(target_os = "macos") {
        include_bytes!("../assets/icons/template.png")
    } else {
        include_bytes!("../assets/icons/tray.png")
    };
    Ok(image::load_from_memory_with_format(bytes, image::ImageFormat::Png)?.into_rgba8())
}
