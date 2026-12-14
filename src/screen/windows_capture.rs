use super::Bounds;
use anyhow::{Result, ensure};
use image::RgbaImage;
use std::ptr::null_mut;
use windows_sys::Win32::{Foundation::POINT, Graphics::Gdi::*};

pub(super) struct Capture {
    bounds: Bounds,
    monitor: HMONITOR,
    memory: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    pixels: *mut u8,
    length: usize,
}

impl Capture {
    pub(super) fn new(display: u32, bounds: Bounds) -> Option<Self> {
        let (left, top, width, height) = bounds;
        let length = width.checked_mul(height)?.checked_mul(4)?;
        if length == 0 || length > i32::MAX as u32 {
            return None;
        }
        let monitor = unsafe { MonitorFromPoint(POINT { x: left, y: top }, MONITOR_DEFAULTTONULL) };
        if monitor.is_null() || monitor as u32 != display {
            return None;
        }
        let mut capture = Self {
            bounds,
            monitor,
            memory: null_mut(),
            bitmap: null_mut(),
            previous: null_mut(),
            pixels: null_mut(),
            length: length as usize,
        };
        if !capture.same_display() {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            capture.memory = CreateCompatibleDC(null_mut());
            if capture.memory.is_null() {
                return None;
            }
            let mut pixels = null_mut();
            capture.bitmap = CreateDIBSection(
                capture.memory,
                &info,
                DIB_RGB_COLORS,
                &mut pixels,
                null_mut(),
                0,
            );
            if capture.bitmap.is_null() || pixels.is_null() {
                return None;
            }
            capture.pixels = pixels.cast();
            capture.previous = SelectObject(capture.memory, capture.bitmap);
            if capture.previous.is_null() {
                return None;
            }
        }
        Some(capture)
    }

    fn same_display(&self) -> bool {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(self.monitor, &mut info) } == 0 {
            return false;
        }
        let rect = info.rcMonitor;
        (
            rect.left,
            rect.top,
            rect.left.abs_diff(rect.right),
            rect.top.abs_diff(rect.bottom),
        ) == self.bounds
    }

    pub(super) fn read(&mut self) -> Result<RgbaImage> {
        ensure!(self.same_display(), "显示器位置或大小已更改");
        let (left, top, width, height) = self.bounds;
        let mut buffer = unsafe {
            let desktop = GetDC(null_mut());
            ensure!(!desktop.is_null(), "无法访问桌面");
            let copied = BitBlt(
                self.memory,
                0,
                0,
                width as i32,
                height as i32,
                desktop,
                left,
                top,
                SRCCOPY,
            );
            let flushed = GdiFlush();
            ReleaseDC(null_mut(), desktop);
            ensure!(copied != 0 && flushed != 0, "无法读取桌面图像");
            ensure!(self.same_display(), "显示器位置或大小已更改");
            std::slice::from_raw_parts(self.pixels, self.length).to_vec()
        };
        for pixel in buffer.chunks_exact_mut(4) {
            pixel.swap(0, 2);
            pixel[3] = 255;
        }
        RgbaImage::from_raw(width, height, buffer).ok_or_else(|| anyhow::anyhow!("截图尺寸无效"))
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        unsafe {
            if !self.previous.is_null() {
                SelectObject(self.memory, self.previous);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            if !self.memory.is_null() {
                DeleteDC(self.memory);
            }
        }
    }
}
