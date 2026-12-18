use crate::{
    network::Network,
    remote_session::{FrameData, RemoteDesk, RemoteFrame, RemotePhase, RemoteStatus, RemoteToken},
    wire::{
        MAX_REMOTE_DIMENSION, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER, MouseButton, RemoteInput,
        RemoteKey, RemoteResolution, ScreenPoint,
    },
};
use eframe::egui::{
    self, Color32, Event, Pos2, Rect, ViewportBuilder, ViewportId, WindowLevel, pos2, vec2,
};
use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

mod canvas;
#[cfg(windows)]
mod windows_modifiers;
use canvas::Canvas;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum KeyboardLayout {
    #[default]
    Native,
    #[cfg(any(windows, test))]
    MacKeycaps,
}

impl KeyboardLayout {
    fn modifiers(self, value: egui::Modifiers, windows_key: bool) -> u8 {
        let (option, command) = match self {
            Self::Native => (value.alt, value.mac_cmd || windows_key),
            #[cfg(any(windows, test))]
            Self::MacKeycaps => (windows_key, value.alt),
        };
        u8::from(value.ctrl) * MOD_CTRL
            | u8::from(value.shift) * MOD_SHIFT
            | u8::from(option) * MOD_ALT
            | u8::from(command) * MOD_SUPER
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ViewMode {
    #[default]
    Fit,
    ActualSize,
    EdgePan,
}

#[derive(Default)]
pub struct Viewer {
    token: Option<RemoteToken>,
    texture: Option<egui::TextureHandle>,
    decoder: Option<Decoder>,
    input_enabled: bool,
    keyboard_layout: KeyboardLayout,
    #[cfg(windows)]
    keyboard_popup_open: bool,
    #[cfg(windows)]
    windows_modifiers: Option<windows_modifiers::Capture>,
    modifiers: u8,
    buttons: BTreeSet<MouseButton>,
    last_send: Option<Instant>,
    resolution_popup_open: bool,
    resolution_chosen: bool,
    floating_toolbar: Option<Rect>,
    #[cfg(windows)]
    fullscreen_monitor: Option<Rect>,
    resolution_error: Option<String>,
    read_only: bool,
    view_mode: ViewMode,
    pan: egui::Vec2,
    canvas: Canvas,
    traffic: Traffic,
}

#[derive(Default)]
struct Traffic {
    since: Option<Instant>,
    updates: u32,
    bytes: usize,
    label: String,
}

impl Traffic {
    fn tick(&mut self) {
        let now = Instant::now();
        let elapsed = now
            .duration_since(*self.since.get_or_insert(now))
            .as_secs_f32();
        if elapsed >= 1.0 {
            self.label = format!(
                "{:.0} FPS · {:.2} Mbps",
                self.updates as f32 / elapsed,
                self.bytes as f32 * 8.0 / 1_000_000.0 / elapsed
            );
            self.updates = 0;
            self.bytes = 0;
            self.since = Some(now);
        }
    }
}

pub enum FileRequest {
    Choose,
    Dropped(std::path::PathBuf),
}

impl Viewer {
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        network: &Network,
        status: &RemoteStatus,
    ) -> Option<FileRequest> {
        let opening = self.token != Some(status.token);
        if opening {
            let decoder = match Decoder::start(ctx.clone(), network.remote_capture(), status.token)
            {
                Ok(worker) => worker,
                Err(error) => {
                    network.fail_remote(status.token, format!("无法启动画面解码：{error}"));
                    return None;
                }
            };
            *self = Self {
                token: Some(status.token),
                decoder: Some(decoder),
                read_only: status.view_only,
                #[cfg(windows)]
                keyboard_layout: if status.macos {
                    KeyboardLayout::MacKeycaps
                } else {
                    KeyboardLayout::Native
                },
                ..Default::default()
            };
        }
        let decoded = self
            .decoder
            .as_ref()
            .and_then(|decoder| decoder.frame.lock().unwrap().take());
        if let Some(frame) = decoded {
            self.traffic.bytes += frame.bytes;
            if let Some(color) = frame.color {
                self.traffic.updates += 1;
                if let Some(origin) = frame.origin {
                    let Some(texture) = self.texture.as_mut().filter(|texture| {
                        let [width, height] = texture.size();
                        origin[0] + color.size[0] <= width && origin[1] + color.size[1] <= height
                    }) else {
                        network.fail_remote(status.token, "局部更新超出画面范围".into());
                        return None;
                    };
                    texture.set_partial(origin, color, egui::TextureOptions::LINEAR);
                } else if let Some(texture) = &mut self.texture {
                    if texture.size() == color.size {
                        texture.set_partial([0, 0], color, egui::TextureOptions::LINEAR);
                    } else {
                        texture.set(color, egui::TextureOptions::LINEAR);
                    }
                } else {
                    self.texture = Some(ctx.load_texture(
                        "remote-control",
                        color,
                        egui::TextureOptions::LINEAR,
                    ));
                }
            }
            network
                .remote_capture()
                .lock()
                .unwrap()
                .frame_displayed(status.token, frame.sequence);
        }
        self.traffic.tick();

        let mut events = Vec::new();
        let mut file_request = None;
        let mut resolution = status.resolution;
        let view = viewer_window(&status.peer, opening);
        let end = ctx.show_viewport_immediate(
            ViewportId::from_hash_of(("remote-control-viewer", status.token)),
            view,
            |ctx, class| {
                if class == egui::ViewportClass::Embedded
                    || ctx.input(|input| input.viewport().close_requested())
                {
                    return true;
                }
                let mut end = false;
                file_request = ctx.input(|input| {
                    input
                        .raw
                        .dropped_files
                        .iter()
                        .find_map(|file| file.path.clone())
                        .map(FileRequest::Dropped)
                });
                let mut resolution_menu_used = self.resolution_popup_open;
                #[cfg(windows)]
                let mut keyboard_menu_used = self.keyboard_popup_open;
                #[cfg(not(windows))]
                let keyboard_menu_used = false;
                let (fullscreen, maximized) = ctx.input(|input| {
                    let viewport = input.viewport();
                    (
                        viewport.fullscreen == Some(true),
                        viewport.maximized == Some(true),
                    )
                });
                let screen = ctx.screen_rect();
                #[cfg(windows)]
                let screen = if fullscreen {
                    fullscreen_area(ctx, screen, &mut self.fullscreen_monitor)
                } else {
                    self.fullscreen_monitor = None;
                    screen
                };
                let pointer = ctx.input(|input| input.pointer.hover_pos());
                let reveal = Rect::from_center_size(screen.center_top(), vec2(180.0, 14.0));
                let show_toolbar = self.resolution_popup_open
                    || keyboard_menu_used
                    || pointer.is_some_and(|pos| {
                        reveal.contains(pos)
                            || self
                                .floating_toolbar
                                .is_some_and(|rect| rect.expand(5.0).contains(pos))
                    });
                let mut toolbar = |ui: &mut egui::Ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.add(
                            egui::Label::new(egui::RichText::new(&status.peer).strong()).truncate(),
                        );
                        ui.separator();
                        ui.label(if self.texture.is_none() {
                            "正在等待画面…"
                        } else if status.view_only {
                            "对方仅允许查看"
                        } else if self.read_only {
                            "仅查看"
                        } else if self.input_enabled {
                            "键鼠控制中"
                        } else {
                            "点击画面开始控制"
                        });
                        if !status.view_only
                            && ui.selectable_label(self.read_only, "只读").clicked()
                        {
                            self.read_only = !self.read_only;
                            self.release(&mut events);
                        }
                        #[cfg(windows)]
                        if !status.view_only {
                            let choice = egui::ComboBox::from_id_salt("remote-keyboard-layout")
                                .selected_text(match self.keyboard_layout {
                                    KeyboardLayout::Native => "键盘 · 原始键位",
                                    KeyboardLayout::MacKeycaps => "键盘 · Mac 键帽",
                                })
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(
                                        &mut self.keyboard_layout,
                                        KeyboardLayout::Native,
                                        "原始键位（Win → Cmd，Alt → Option）",
                                    );
                                    ui.selectable_value(
                                        &mut self.keyboard_layout,
                                        KeyboardLayout::MacKeycaps,
                                        "Mac 键帽（Alt → Cmd，Win → Option）",
                                    );
                                });
                            self.keyboard_popup_open =
                                egui::ComboBox::is_open(ctx, choice.response.id);
                            keyboard_menu_used |=
                                self.keyboard_popup_open || choice.response.clicked();
                        }
                        if ui.button("发送文件…").clicked() {
                            file_request = Some(FileRequest::Choose);
                        }
                        for (mode, label, hint) in [
                            (ViewMode::ActualSize, "1:1", "按原始像素显示，拖动滚动条浏览"),
                            (ViewMode::EdgePan, "边缘平移", "窗口内靠边平移，Ctrl + 滚轮缩放，按住鼠标中键拖动画布。再次点击恢复适应窗口。"),
                        ] {
                            let selected = self.view_mode == mode;
                            if ui.selectable_label(selected, label).on_hover_text(hint).clicked() {
                                self.view_mode = if selected { ViewMode::Fit } else { mode };
                                self.pan = egui::Vec2::ZERO;
                                self.canvas = Canvas::default();
                            }
                        }
                        if let Some(resolution) = &mut resolution {
                            let response = egui::ComboBox::from_id_salt("remote-resolution")
                                .selected_text(resolution_label(*resolution))
                                .show_ui(ui, |ui| {
                                    for option in [
                                        RemoteResolution::Smooth,
                                        RemoteResolution::Balanced,
                                        RemoteResolution::Sharp,
                                    ] {
                                        if ui
                                            .selectable_value(
                                                resolution,
                                                option,
                                                resolution_label(option),
                                            )
                                            .clicked()
                                        {
                                            self.resolution_chosen = true;
                                        }
                                    }
                                });
                            self.resolution_popup_open =
                                egui::ComboBox::is_open(ctx, response.response.id);
                            resolution_menu_used |=
                                self.resolution_popup_open || response.response.clicked();
                        }
                        if ui
                            .button(if fullscreen { "退出全屏" } else { "全屏" })
                            .on_hover_text("全屏时将鼠标移到屏幕顶部中央可显示工具栏")
                            .clicked()
                        {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fullscreen));
                        }
                        if ui
                            .add_enabled(self.input_enabled, egui::Button::new("释放键鼠"))
                            .clicked()
                        {
                            self.release(&mut events);
                        }
                        end = ui.button("结束会话").clicked();
                    });
                    if let Some(texture) = &self.texture {
                        let [width, height] = texture.size();
                        ui.horizontal_wrapped(|ui| {
                            ui.weak(format!("{width} × {height}"));
                            if !self.traffic.label.is_empty() {
                                ui.weak(&self.traffic.label).on_hover_text(
                                    "每秒显示的画面更新次数和图像数据量。静止时更新率会下降。",
                                );
                            }
                            if self.view_mode == ViewMode::ActualSize {
                                ui.weak("原始像素");
                            } else if self.view_mode == ViewMode::EdgePan && !fullscreen {
                                self.canvas.toolbar(ui);
                            }
                        });
                    }
                    if let Some(error) = &self.resolution_error {
                        ui.label(format!("无法切换分辨率：{error}"));
                    }
                };
                self.floating_toolbar = if fullscreen {
                    if show_toolbar {
                        let width = (screen.width() - 20.0).clamp(240.0, 920.0);
                        let response = egui::Area::new(egui::Id::new("remote-fullscreen-toolbar"))
                            .anchor(egui::Align2::CENTER_TOP, egui::Vec2::ZERO)
                            .movable(false)
                            .default_width(width)
                            .show(ctx, |ui| {
                                egui::Frame::popup(ui.style()).show(ui, |ui| {
                                    ui.set_width(width);
                                    toolbar(ui);
                                });
                            });
                        Some(response.response.rect)
                    } else {
                        None
                    }
                } else {
                    egui::TopBottomPanel::top("remote-control-toolbar").show(ctx, toolbar);
                    None
                };
                #[cfg(windows)]
                if !fullscreen && !maximized && resize_grip(ctx, !resolution_menu_used) {
                    self.release(&mut events);
                    resolution_menu_used = true;
                }
                #[cfg(not(windows))]
                let _ = maximized;
                let edge_pan = !fullscreen && self.view_mode == ViewMode::EdgePan;
                if !edge_pan {
                    self.canvas.cancel_drag();
                }
                let monitor = ctx.input(|input| input.viewport().monitor_size).unwrap_or(screen.size());
                if (fullscreen || edge_pan)
                    && !self.resolution_chosen
                    && resolution == Some(RemoteResolution::Balanced)
                    && monitor.y * ctx.pixels_per_point() > 900.0
                {
                    resolution = Some(RemoteResolution::Sharp);
                    self.resolution_chosen = true;
                }
                let controls_busy = resolution_menu_used || keyboard_menu_used || file_request.is_some();
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE.fill(Color32::BLACK))
                    .show(ctx, |ui| {
                        if let Some(texture) = &self.texture {
                            let size = texture.size_vec2();
                            let texture_id = texture.id();
                            #[cfg(windows)]
                            let mut visible_ui = fullscreen
                                .then(|| ui.new_child(egui::UiBuilder::new().max_rect(screen)));
                            #[cfg(windows)]
                            let ui = visible_ui.as_mut().unwrap_or(ui);
                            let mut navigation = None;
                            let (area, rect, panned) = if edge_pan {
                                let area = ui.available_rect_before_wrap();
                                navigation = self.canvas.navigation_rect(area, size);
                                let (rect, moved) = self.canvas.layout(ctx, area, size, monitor, navigation, !controls_busy, !self.buttons.is_empty());
                                (area, rect, moved)
                            } else {
                                let (area, rect) = desktop_rect(ui, size, self.view_mode == ViewMode::ActualSize, &mut self.pan);
                                (area, rect, false)
                            };
                            let painter = ui.painter().with_clip_rect(area);
                            painter.image(
                                texture_id,
                                rect,
                                Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
                                Color32::WHITE,
                            );
                            if controls_busy || self.read_only {
                                self.release(&mut events);
                            } else {
                                self.collect_input(ctx, rect, area, panned, &mut events);
                            }
                            let local_cursor_in_frame = ctx.input(|input| {
                                input.pointer.hover_pos().is_some_and(|pos| {
                                    area.contains(pos)
                                        && rect.contains(pos)
                                        && !self
                                            .floating_toolbar
                                            .is_some_and(|toolbar| toolbar.contains(pos))
                                })
                            });
                            if status.clear {
                                if !local_cursor_in_frame && let Some(cursor) = status.cursor {
                                    paint_cursor(&painter, rect, cursor);
                                }
                            } else if local_cursor_in_frame && !self.canvas.local_pointer {
                                ctx.set_cursor_icon(egui::CursorIcon::None);
                            }
                            if let Some(map) = navigation {
                                canvas::paint_navigation(&painter, texture_id, map, area, rect);
                            }
                        } else {
                            ui.centered_and_justified(|ui| ui.label("正在等待对方的共享画面"));
                        }
                    });
                if file_request.is_some() && fullscreen {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                }
                #[cfg(windows)]
                if self.input_enabled && !end {
                    let modifiers = self
                        .windows_modifiers
                        .get_or_insert_with(windows_modifiers::Capture::new);
                    modifiers.focus(&viewer_title(&status.peer));
                } else if let Some(modifiers) = &self.windows_modifiers {
                    modifiers.blur();
                }
                end
            },
        );
        if end {
            network.end_remote(status.token);
            return None;
        }
        if let Some(resolution) = resolution.filter(|value| Some(*value) != status.resolution) {
            self.resolution_error = network
                .remote_capture()
                .lock()
                .unwrap()
                .set_resolution(status.token, resolution)
                .err()
                .map(|error| error.to_string());
        }
        if self.texture.is_some()
            && (!events.is_empty()
                || self
                    .last_send
                    .is_none_or(|last| last.elapsed() >= Duration::from_secs(1)))
            && network.remote_input(status.token, events).is_ok()
        {
            self.last_send = Some(Instant::now());
        }
        file_request
    }

    fn release(&mut self, out: &mut Vec<RemoteInput>) {
        #[cfg(windows)]
        if let Some(modifiers) = &self.windows_modifiers {
            modifiers.blur();
        }
        if self.input_enabled {
            self.input_enabled = false;
            self.modifiers = 0;
            self.buttons.clear();
            out.push(RemoteInput::Release);
        }
    }

    fn send_modifiers(&mut self, value: egui::Modifiers, out: &mut Vec<RemoteInput>) {
        #[cfg(windows)]
        let windows_key = windows_modifiers::pressed();
        #[cfg(not(windows))]
        let windows_key = false;
        let next = self.keyboard_layout.modifiers(value, windows_key);
        if self.modifiers != next {
            self.modifiers = next;
            out.push(RemoteInput::Modifiers(next));
        }
    }

    fn collect_input(
        &mut self,
        ctx: &egui::Context,
        rect: Rect,
        area: Rect,
        panned: bool,
        out: &mut Vec<RemoteInput>,
    ) {
        let visible = area.intersect(rect);
        let toolbar = self.floating_toolbar;
        let on_desktop =
            |pos| visible.contains(pos) && !toolbar.is_some_and(|bar| bar.contains(pos));
        let density = ctx.pixels_per_point();
        let screen_point = |pos| point(rect, pos, density);
        ctx.input(|input| {
            if !input.focused || input.viewport().minimized == Some(true) || !rect.is_positive() {
                self.release(out);
                return;
            }
            let mut pointer = input.pointer.hover_pos();
            for event in &input.events {
                match *event {
                    Event::PointerMoved(pos) => {
                        pointer = Some(pos);
                        if self.input_enabled && (on_desktop(pos) || !self.buttons.is_empty()) {
                            self.send_modifiers(input.modifiers, out);
                            let movement = RemoteInput::Move(screen_point(pos));
                            if let Some(last @ RemoteInput::Move(_)) = out.last_mut() {
                                *last = movement;
                            } else {
                                out.push(movement);
                            }
                        }
                    }
                    Event::PointerButton {
                        pos,
                        button,
                        pressed,
                        modifiers,
                    } => {
                        pointer = Some(pos);
                        if pressed && !on_desktop(pos) {
                            self.release(out);
                            continue;
                        }
                        let button = match button {
                            egui::PointerButton::Primary => MouseButton::Left,
                            egui::PointerButton::Secondary => MouseButton::Right,
                            egui::PointerButton::Middle => MouseButton::Middle,
                            _ => continue,
                        };
                        if pressed {
                            self.input_enabled = true;
                            self.buttons.insert(button);
                        } else if !self.buttons.remove(&button) {
                            continue;
                        }
                        self.send_modifiers(modifiers, out);
                        out.push(RemoteInput::Button(screen_point(pos), button, pressed));
                    }
                    Event::MouseWheel {
                        unit,
                        delta,
                        modifiers,
                    } if self.input_enabled => {
                        if let Some(pos) = pointer.filter(|pos| on_desktop(*pos)) {
                            self.send_modifiers(modifiers, out);
                            let scale = match unit {
                                egui::MouseWheelUnit::Point => 3.0,
                                egui::MouseWheelUnit::Line => 120.0,
                                egui::MouseWheelUnit::Page => 480.0,
                            };
                            let delta = delta * scale;
                            out.push(RemoteInput::Wheel(
                                screen_point(pos),
                                delta.x.round() as i16,
                                delta.y.round() as i16,
                            ));
                        }
                    }
                    Event::Key {
                        key,
                        physical_key,
                        pressed,
                        modifiers,
                        ..
                    } if self.input_enabled => {
                        if let Some(key) = to_remote_key(physical_key.unwrap_or(key)) {
                            self.send_modifiers(modifiers, out);
                            out.push(RemoteInput::Key(key, pressed));
                        }
                    }
                    Event::Copy | Event::Cut | Event::Paste(_) if self.input_enabled => {
                        // egui reports these as semantic events. Forward the shortcut, never the local clipboard text.
                        self.send_modifiers(input.modifiers, out);
                        let key = match event {
                            Event::Copy => RemoteKey::C,
                            Event::Cut => RemoteKey::X,
                            _ => RemoteKey::V,
                        };
                        out.extend([RemoteInput::Key(key, true), RemoteInput::Key(key, false)]);
                    }
                    Event::PointerGone => {
                        pointer = None;
                        if !self.buttons.is_empty() {
                            self.release(out);
                        }
                    }
                    Event::WindowFocused(false) => self.release(out),
                    _ => {}
                }
            }
            if self.input_enabled {
                self.send_modifiers(input.modifiers, out);
                if panned && let Some(pos) = pointer.filter(|pos| on_desktop(*pos)) {
                    let target = screen_point(pos);
                    if !matches!(out.last(), Some(RemoteInput::Move(last)) if *last == target) {
                        out.push(RemoteInput::Move(target));
                    }
                }
            }
        });
    }
}

fn edge_pan_rect(
    ctx: &egui::Context,
    area: Rect,
    size: egui::Vec2,
    pan: &mut egui::Vec2,
    enabled: bool,
) -> (Rect, bool) {
    let density = ctx.pixels_per_point();
    let available = (area.size() * density).round();
    let limit = (size - available).max(egui::Vec2::ZERO) * 0.5;
    let previous = pan.clamp(-limit, limit);
    let delta = ctx.input(|input| {
        let pointer = input.pointer.hover_pos().filter(|pos| area.contains(*pos));
        let Some(pos) = pointer else {
            return egui::Vec2::ZERO;
        };
        if !enabled
            || !input.focused
            || input.viewport().minimized == Some(true)
            || input.pointer.any_pressed()
            || input.pointer.any_released()
        {
            return egui::Vec2::ZERO;
        }
        let speed = |distance: f32, length: f32| {
            let band = (length * 0.2).min(32.0);
            let pressure = (1.0 - distance / band).clamp(0.0, 1.0);
            pressure * pressure
        };
        let direction = vec2(
            speed(area.right() - pos.x, area.width()) - speed(pos.x - area.left(), area.width()),
            speed(area.bottom() - pos.y, area.height()) - speed(pos.y - area.top(), area.height()),
        );
        direction * (size.max_elem() * 0.75 * input.stable_dt.min(0.05))
    });
    *pan = (previous + delta).clamp(-limit, limit);
    if *pan != previous {
        ctx.request_repaint_of(ViewportId::ROOT);
    }
    let offset = (limit + *pan).round();
    let origin = (area.min.to_vec2() * density).round() - offset;
    let moved = (limit + previous).round() != offset;
    (
        Rect::from_min_size((origin / density).to_pos2(), size / density),
        moved,
    )
}

fn desktop_rect(
    ui: &mut egui::Ui,
    pixels: egui::Vec2,
    actual_size: bool,
    pan: &mut egui::Vec2,
) -> (Rect, Rect) {
    let area = ui.available_rect_before_wrap();
    let density = ui.ctx().pixels_per_point();
    if !actual_size || !area.is_positive() {
        let available = (area.size() * density).round();
        let scale = (available / pixels).min_elem().max(0.0);
        let size = (pixels * scale).round();
        let origin = (area.min.to_vec2() * density + (available - size) * 0.5).round();
        return (
            area,
            Rect::from_min_size((origin / density).to_pos2(), size / density),
        );
    }
    let size = pixels / density;
    ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
    let scroll = egui::ScrollArea::both()
        .scroll_source(egui::scroll_area::ScrollSource::SCROLL_BAR)
        .scroll_offset(*pan)
        .min_scrolled_height(0.0)
        .auto_shrink([false, false])
        .show(ui, |ui| ui.set_min_size(size));
    let area = scroll.inner_rect.intersect(area);
    let overflow = (size - area.size()).max(egui::Vec2::ZERO);
    *pan = scroll.state.offset.clamp(egui::Vec2::ZERO, overflow);
    let offset = (area.size() - size).max(egui::Vec2::ZERO) * 0.5 - *pan;
    let origin = ((area.min.to_vec2() + offset) * density).round() / density;
    (area, Rect::from_min_size(origin.to_pos2(), size))
}

fn viewer_title(peer: &str) -> String {
    format!("EryFlow · 远程桌面 · {peer}")
}

fn viewer_window(peer: &str, opening: bool) -> ViewportBuilder {
    let view = ViewportBuilder::default()
        .with_title(viewer_title(peer))
        .with_decorations(true)
        .with_resizable(true)
        .with_maximize_button(true)
        .with_min_inner_size([300.0, 180.0]);
    if opening {
        view.with_inner_size([980.0, 660.0])
    } else {
        view
    }
}

#[cfg(windows)]
fn fullscreen_area(ctx: &egui::Context, screen: Rect, adjusted: &mut Option<Rect>) -> Rect {
    let Some((window, monitor)) = ctx.input(|input| {
        let viewport = input.viewport();
        Some((viewport.inner_rect?, viewport.monitor_size?))
    }) else {
        return screen;
    };
    let density = ctx.pixels_per_point();
    let size = (monitor * density).round();
    let bounds = Rect::from_min_size((window.min * density).round(), size);
    let extra = (screen.size() * density).round() - size;
    if extra == egui::Vec2::ZERO && *adjusted != Some(bounds) {
        *adjusted = Some(bounds);
        if let Some(padded) = padded_surface(bounds, intersects_monitor) {
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(padded / density));
        }
    }
    if extra == vec2(0.0, 1.0) || extra == vec2(1.0, 0.0) {
        Rect::from_min_size(screen.min, monitor)
    } else {
        screen
    }
}

#[cfg(windows)]
fn padded_surface(bounds: Rect, occupied: impl Fn(Rect) -> bool) -> Option<egui::Vec2> {
    let bottom = Rect::from_min_size(bounds.left_bottom(), vec2(bounds.width(), 1.0));
    let right = Rect::from_min_size(bounds.right_top(), vec2(1.0, bounds.height()));
    if !occupied(bottom) {
        Some(bounds.size() + vec2(0.0, 1.0))
    } else if !occupied(right) {
        Some(bounds.size() + vec2(1.0, 0.0))
    } else {
        None
    }
}

#[cfg(windows)]
fn intersects_monitor(strip: Rect) -> bool {
    use windows_sys::Win32::{
        Foundation::RECT,
        Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromRect},
    };
    let rect = RECT {
        left: strip.left() as i32,
        top: strip.top() as i32,
        right: strip.right() as i32,
        bottom: strip.bottom() as i32,
    };
    !unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONULL) }.is_null()
}

#[cfg(windows)]
fn resize_grip(ctx: &egui::Context, enabled: bool) -> bool {
    egui::TopBottomPanel::bottom("remote-resize-grip")
        .exact_height(14.0)
        .frame(egui::Frame::NONE.fill(Color32::from_gray(24)))
        .show(ctx, |ui| {
            let panel = ui.max_rect();
            let rect = Rect::from_min_max(pos2(panel.right() - 24.0, panel.top()), panel.max);
            let response = ui
                .interact(rect, ui.id().with("grip"), egui::Sense::drag())
                .on_hover_cursor(egui::CursorIcon::ResizeNwSe)
                .on_hover_text("拖动调整窗口大小");
            let stroke = ui.visuals().widgets.style(&response).fg_stroke;
            let corner = rect.max - vec2(4.0, 3.0);
            for offset in [3.0, 6.0, 9.0] {
                ui.painter().line_segment(
                    [corner - vec2(offset, 0.0), corner - vec2(0.0, offset)],
                    stroke,
                );
            }
            let pressed = enabled
                && response.is_pointer_button_down_on()
                && ctx.input(|input| input.pointer.primary_pressed());
            if pressed {
                ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(
                    egui::viewport::ResizeDirection::SouthEast,
                ));
            }
            pressed
        })
        .inner
}

#[cfg(test)]
mod window_tests {
    use super::*;

    #[test]
    fn edge_pan_tracks_a_stationary_pointer_until_the_last_desktop_pixel() {
        let ctx = egui::Context::default();
        let monitor = vec2(1920.0, 1080.0);
        let area = Rect::from_min_size(pos2(0.0, 60.0), vec2(800.0, 450.0));
        let corner = area.max - vec2(1.0, 1.0);
        let mut viewer = Viewer {
            input_enabled: true,
            ..Default::default()
        };
        for frame in 0..90 {
            let mut input = egui::RawInput {
                focused: true,
                ..Default::default()
            };
            if frame == 0 {
                input.events.push(Event::PointerMoved(corner));
            }
            let _ = ctx.run(input, |ctx| {
                let (rect, moved) = viewer.canvas.layout(ctx, area, vec2(1600.0, 900.0), monitor, None, true, false);
                assert_eq!(rect.size(), monitor);
                assert!(rect.contains_rect(area));
                let mut events = Vec::new();
                viewer.collect_input(ctx, rect, area, moved, &mut events);
                if frame == 1 {
                    assert!(moved);
                    assert!(matches!(events.as_slice(), [RemoteInput::Move(pos)] if *pos == point(rect, corner, 1.0)));
                }
                if frame == 89 {
                    assert!(!moved);
                    assert!(events.is_empty());
                    assert_eq!(point(rect, corner, 1.0), [u16::MAX; 2]);
                }
            });
        }
    }

    #[test]
    fn edge_pan_keeps_fullscreen_scale_and_stops_outside_the_edge_band() {
        let ctx = egui::Context::default();
        let mut input = egui::RawInput {
            focused: true,
            events: vec![Event::PointerMoved(pos2(200.0, 150.0))],
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(1.5);
        let _ = ctx.run(input, |ctx| {
            let mut canvas = Canvas::default();
            for size in [vec2(400.0, 300.0), vec2(960.0, 600.0)] {
                let area = Rect::from_min_size(Pos2::ZERO, size);
                let (rect, moved) = canvas.layout(
                    ctx,
                    area,
                    vec2(1920.0, 1080.0),
                    vec2(1280.0, 720.0),
                    None,
                    true,
                    false,
                );
                assert!(!moved);
                assert_eq!(rect.size(), vec2(1280.0, 720.0));
                assert_eq!(rect.center(), area.center());
            }
        });
    }

    #[cfg(windows)]
    #[test]
    fn fullscreen_padding_avoids_neighboring_monitors() {
        let bounds = Rect::from_min_size(pos2(-1920.0, 0.0), vec2(1920.0, 1080.0));
        assert_eq!(
            padded_surface(bounds, |_| false),
            Some(vec2(1920.0, 1081.0))
        );
        assert_eq!(
            padded_surface(bounds, |strip| strip.top() == 1080.0),
            Some(vec2(1921.0, 1080.0))
        );
        assert_eq!(padded_surface(bounds, |_| true), None);
    }

    #[cfg(windows)]
    #[test]
    fn fullscreen_padding_preserves_pixel_mapping_without_repeated_resize() {
        let pixels = vec2(1920.0, 1080.0);
        for density in [1.0, 1.25, 1.5, 2.0] {
            let ctx = egui::Context::default();
            let mut adjusted = None;
            for extra in [
                egui::Vec2::ZERO,
                egui::Vec2::ZERO,
                vec2(0.0, 1.0),
                vec2(1.0, 0.0),
            ] {
                let screen = Rect::from_min_size(Pos2::ZERO, (pixels + extra) / density);
                let mut input = egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                };
                let viewport = input.viewports.get_mut(&ViewportId::ROOT).unwrap();
                viewport.inner_rect = Some(screen);
                viewport.monitor_size = Some(pixels / density);
                viewport.native_pixels_per_point = Some(density);
                let first = adjusted.is_none();
                let output = ctx.run(input, |ctx| {
                    let area = fullscreen_area(ctx, ctx.screen_rect(), &mut adjusted);
                    assert_eq!(area.size(), pixels / density);
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE)
                        .show(ctx, |ui| {
                            let mut visible = ui.new_child(egui::UiBuilder::new().max_rect(area));
                            let mut pan = egui::Vec2::ZERO;
                            let (_, desktop) = desktop_rect(&mut visible, pixels, false, &mut pan);
                            assert_eq!(desktop, area);
                            let last = (pixels - vec2(1.0, 1.0)) / density;
                            assert_eq!(point(desktop, last.to_pos2(), density), [u16::MAX; 2]);
                        });
                });
                assert!(adjusted.is_some());
                if !first {
                    assert!(
                        !output.viewport_output[&ViewportId::ROOT]
                            .commands
                            .iter()
                            .any(|command| matches!(command, egui::ViewportCommand::InnerSize(_)))
                    );
                }
            }
        }
    }

    #[test]
    fn mac_keycaps_send_command_before_undo_and_modified_click() {
        let ctx = egui::Context::default();
        let command = egui::Modifiers::ALT;
        let position = pos2(80.0, 80.0);
        let desktop = Rect::from_min_max(Pos2::ZERO, pos2(200.0, 200.0));
        let mut viewer = Viewer {
            keyboard_layout: KeyboardLayout::MacKeycaps,
            input_enabled: true,
            ..Default::default()
        };
        let key = |pressed| Event::Key {
            key: egui::Key::Z,
            physical_key: Some(egui::Key::Z),
            pressed,
            repeat: false,
            modifiers: command,
        };
        let click = |pressed| Event::PointerButton {
            pos: position,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: command,
        };
        let _ = ctx.run(
            egui::RawInput {
                focused: true,
                events: vec![key(true), key(false), click(true), click(false)],
                ..Default::default()
            },
            |ctx| {
                let mut events = Vec::new();
                viewer.collect_input(ctx, desktop, desktop, false, &mut events);
                assert!(matches!(
                    events.as_slice(),
                    [
                        RemoteInput::Modifiers(MOD_SUPER),
                        RemoteInput::Key(RemoteKey::Z, true),
                        RemoteInput::Key(RemoteKey::Z, false),
                        RemoteInput::Button(_, MouseButton::Left, true),
                        RemoteInput::Button(_, MouseButton::Left, false),
                        RemoteInput::Modifiers(0),
                    ]
                ));
            },
        );
    }

    #[test]
    fn mac_keycaps_keep_control_and_shift_and_turn_win_into_option() {
        let control_shift = egui::Modifiers::CTRL | egui::Modifiers::SHIFT;
        assert_eq!(
            KeyboardLayout::MacKeycaps.modifiers(control_shift, true),
            MOD_CTRL | MOD_SHIFT | MOD_ALT
        );
        assert_eq!(
            KeyboardLayout::MacKeycaps.modifiers(egui::Modifiers::ALT, true),
            MOD_SUPER | MOD_ALT
        );
        assert_eq!(
            KeyboardLayout::Native.modifiers(egui::Modifiers::ALT, true),
            MOD_ALT | MOD_SUPER
        );
        assert_eq!(
            KeyboardLayout::Native.modifiers(egui::Modifiers::MAC_CMD, false),
            MOD_SUPER
        );
    }

    #[test]
    fn retina_frame_aligns_to_physical_pixels_at_fractional_dpi() {
        let ctx = egui::Context::default();
        let density = 1.25;
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                Pos2::ZERO,
                vec2(1920.0, 1080.0) / density,
            )),
            ..Default::default()
        };
        input
            .viewports
            .entry(ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(density);
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    let mut pan = egui::Vec2::ZERO;
                    let (_, rect) = desktop_rect(ui, vec2(1663.0, 1080.0), false, &mut pan);
                    assert_eq!(rect.min.to_vec2() * density, vec2(129.0, 0.0));
                    assert_eq!(rect.max.to_vec2() * density, vec2(1792.0, 1080.0));
                });
        });
    }

    #[test]
    fn native_pixels_and_pointer_follow_pan_at_high_dpi() {
        let ctx = egui::Context::default();
        let mut pan = vec2(120.0, 50.0);
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0))),
            ..Default::default()
        };
        input
            .viewports
            .entry(ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(2.0);
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let (area, rect) = desktop_rect(ui, vec2(1920.0, 1080.0), true, &mut pan);
                assert_eq!(rect.size(), vec2(960.0, 540.0));
                assert_eq!(area.min - rect.min, vec2(120.0, 50.0));
                let mapped = point(rect, area.min + vec2(120.0, 85.0), 2.0);
                assert_eq!(
                    crate::remote_input::cursor_position(mapped, (0, 0, 1920, 1080)),
                    (480, 270)
                );
            });
        });
    }

    #[test]
    fn physical_screen_edges_reach_the_virtual_desktop_at_any_scale() {
        for density in [1.0, 1.25, 1.5, 2.0] {
            for size in [vec2(1920.0, 1080.0), vec2(960.0, 540.0)] {
                let rect = Rect::from_min_size(pos2(12.0, 80.0), size / density);
                let last = rect.max - vec2(1.0, 1.0) / density;
                assert_eq!(point(rect, rect.min, density), [0, 0]);
                assert_eq!(point(rect, last, density), [u16::MAX, u16::MAX]);
                let bottom = point(rect, pos2(rect.center().x, last.y), density);
                let cursor = crate::remote_input::cursor_position(bottom, (-1920, 50, 1920, 1080));
                assert_eq!(cursor.1, 1129);
            }
        }
    }

    #[test]
    fn identical_regions_at_different_origins_are_both_decoded() -> anyhow::Result<()> {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(4, 8).write_to(&mut png, image::ImageFormat::Png)?;
        let region = |origin| RemoteFrame {
            image: FrameData::Region(origin, png.get_ref().clone()),
            sequence: Some(2),
        };
        let decoded = DecodedFrame::decode(&region([8, 0]), Some(&region([0, 0])))?;
        assert_eq!(decoded.origin, Some([8, 0]));
        assert_eq!(decoded.color.unwrap().size, [4, 8]);
        Ok(())
    }

    #[test]
    fn viewer_sets_an_initial_size_and_then_leaves_sizing_to_the_window_manager() {
        let mut initial = viewer_window("peer", true);
        assert_eq!(initial.inner_size, Some(vec2(980.0, 660.0)));
        assert_eq!(initial.resizable, Some(true));
        let redraw = viewer_window("peer", false);
        assert_eq!(redraw.inner_size, None);
        let (commands, recreated) = initial.patch(redraw);
        assert!(commands.is_empty());
        assert!(!recreated);
    }
}

fn resolution_label(resolution: RemoteResolution) -> &'static str {
    match resolution {
        RemoteResolution::Smooth => "流畅 · 720p",
        RemoteResolution::Balanced => "均衡 · 900p",
        RemoteResolution::Sharp => "清晰 · 1080p",
    }
}

struct Decoder {
    frame: Arc<Mutex<Option<DecodedFrame>>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

struct DecodedFrame {
    color: Option<egui::ColorImage>,
    sequence: Option<u64>,
    origin: Option<[usize; 2]>,
    bytes: usize,
}

impl DecodedFrame {
    fn decode(frame: &RemoteFrame, previous: Option<&RemoteFrame>) -> anyhow::Result<Self> {
        let (format, origin) = match &frame.image {
            FrameData::Full(_) => (image::ImageFormat::Jpeg, None),
            FrameData::Region(origin, png) => {
                let format = image::ImageFormat::Png;
                let (width, height) =
                    image::ImageReader::with_format(std::io::Cursor::new(png), format)
                        .into_dimensions()?;
                anyhow::ensure!(
                    width > 0
                        && height > 0
                        && width <= MAX_REMOTE_DIMENSION
                        && height <= MAX_REMOTE_DIMENSION
                        && width * height <= crate::wire::MAX_REGION_PIXELS,
                    "局部画面尺寸无效"
                );
                (format, Some(origin.map(usize::from)))
            }
        };
        let repeated = origin.is_none()
            && previous.is_some_and(|last| {
                matches!(last.image, FrameData::Full(_)) && last.as_ref() == frame.as_ref()
            });
        let color = if repeated {
            None
        } else {
            let decoded = crate::clipboard::decode(frame.as_ref(), format, MAX_REMOTE_DIMENSION)?;
            Some(egui::ColorImage::from_rgba_unmultiplied(
                [decoded.width() as usize, decoded.height() as usize],
                &decoded,
            ))
        };
        Ok(Self {
            color,
            sequence: frame.sequence,
            origin,
            bytes: frame.as_ref().len(),
        })
    }
}

impl Decoder {
    fn start(
        ctx: egui::Context,
        desk: Arc<Mutex<RemoteDesk>>,
        token: RemoteToken,
    ) -> std::io::Result<Self> {
        let frame = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let worker = thread::Builder::new()
            .name("remote-desktop-decode".into())
            .spawn({
                let output = frame.clone();
                let stop = stop.clone();
                move || {
                    let mut previous: Option<RemoteFrame> = None;
                    let mut desk_guard = desk.lock().unwrap();
                    desk_guard.register_decoder(token, thread::current());
                    drop(desk_guard);
                    while !stop.load(Ordering::Acquire) {
                        let pending = desk.lock().unwrap().frame(token);
                        if let Some(frame) = pending {
                            let decoded = match DecodedFrame::decode(&frame, previous.as_ref()) {
                                Ok(decoded) => decoded,
                                Err(error) => {
                                    desk.lock().unwrap().end(
                                        token,
                                        &format!("画面解码失败：{error:#}"),
                                        true,
                                    );
                                    ctx.request_repaint_of(ViewportId::ROOT);
                                    break;
                                }
                            };
                            let mut output = output.lock().unwrap();
                            if decoded.color.is_some() || output.is_none() {
                                *output = Some(decoded);
                            }
                            previous = Some(frame);
                            drop(output);
                            ctx.request_repaint_of(ViewportId::ROOT);
                        } else {
                            thread::park();
                        }
                    }
                }
            })?;
        Ok(Self {
            frame,
            stop,
            worker: Some(worker),
        })
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            // The worker owns its output and stops after at most one in-flight decode.
        }
    }
}

fn paint_cursor(painter: &egui::Painter, rect: Rect, [x, y]: ScreenPoint) {
    let origin = rect.min + rect.size() * vec2(f32::from(x), f32::from(y)) / f32::from(u16::MAX);
    let arrow = [vec2(0.0, 0.0), vec2(0.0, 15.0), vec2(10.0, 10.0)];
    painter
        .with_clip_rect(rect)
        .add(egui::Shape::convex_polygon(
            arrow.into_iter().map(|offset| origin + offset).collect(),
            Color32::WHITE,
            egui::Stroke::new(1.0_f32, Color32::BLACK),
        ));
}

pub enum ShareAction {
    Allow { view_only: bool },
    End,
}

fn share_window_builder(incoming: bool, macos: bool) -> ViewportBuilder {
    let view = ViewportBuilder::default()
        .with_title("EryFlow · 远程桌面")
        .with_resizable(false)
        .with_inner_size([470.0, if incoming { 212.0 } else { 132.0 }]);
    if macos && !incoming {
        view.with_window_level(WindowLevel::Normal)
            .with_active(false)
    } else {
        view.with_window_level(WindowLevel::AlwaysOnTop)
    }
}

pub fn share_window(
    ctx: &egui::Context,
    status: &RemoteStatus,
    display: Option<&str>,
    permission_error: Option<&str>,
) -> Option<ShareAction> {
    let incoming = status.phase == RemotePhase::Incoming;
    let view = share_window_builder(incoming, cfg!(target_os = "macos"));
    ctx.show_viewport_immediate(
        ViewportId::from_hash_of(("remote-control-consent", status.token)),
        view,
        |ctx, class| {
            if class == egui::ViewportClass::Embedded
                || ctx.input(|input| input.viewport().close_requested())
            {
                return Some(ShareAction::End);
            }
            let mut action = None;
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 9.0);
                ui.strong(if incoming {
                    format!("{} 请求控制这台电脑", status.peer)
                } else if status.view_only {
                    format!("{} 正在查看这台电脑", status.peer)
                } else {
                    format!("{} 正在控制这台电脑", status.peer)
                });
                ui.label(if incoming {
                    "允许控制后，对方可查看所选显示器并操作本机键鼠。"
                } else if status.view_only {
                    "本次远程桌面仅允许查看。"
                } else {
                    "正在共享所选显示器。你可以随时结束会话。"
                });
                if incoming {
                    ui.label(display.unwrap_or("没有可共享的显示器，请在远程桌面页刷新列表。"));
                    if let Some(error) = permission_error {
                        ui.label(error);
                    }
                }
                ui.horizontal(|ui| {
                    if incoming
                        && status.updates
                        && ui
                            .add_enabled(display.is_some(), egui::Button::new("仅允许查看"))
                            .clicked()
                    {
                        action = Some(ShareAction::Allow { view_only: true });
                    }
                    if incoming
                        && ui
                            .add_enabled(display.is_some(), egui::Button::new("允许本次控制"))
                            .clicked()
                    {
                        action = Some(ShareAction::Allow { view_only: false });
                    }
                    if ui
                        .button(if incoming { "拒绝" } else { "结束共享" })
                        .clicked()
                    {
                        action = Some(ShareAction::End);
                    }
                    if let Some([capture, encode, ack]) = status.frame_timing {
                        ui.weak(format!(
                            "采集 {} ms · 编码 {} ms · 回执 {} ms",
                            capture.as_millis(),
                            encode.as_millis(),
                            ack.as_millis()
                        ))
                        .on_hover_text("回执耗时包括传输、对方解码、提交画面和确认返回的时间");
                    }
                });
            });
            action
        },
    )
}

fn point(rect: Rect, pos: Pos2, density: f32) -> ScreenPoint {
    let last_pixel =
        ((rect.size() * density).round() - egui::Vec2::splat(1.0)).max(egui::Vec2::splat(1.0));
    let normalized = (pos - rect.min) * density / last_pixel;
    [normalized.x, normalized.y]
        .map(|axis| (axis.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16)
}

fn to_remote_key(key: egui::Key) -> Option<RemoteKey> {
    macro_rules! map_keys {
        ($($name:ident),+ $(,)?) => { match key {
            $(egui::Key::$name => Some(RemoteKey::$name),)+
            _ => None,
        } };
    }
    map_keys!(
        A,
        B,
        C,
        D,
        E,
        F,
        G,
        H,
        I,
        J,
        K,
        L,
        M,
        N,
        O,
        P,
        Q,
        R,
        S,
        T,
        U,
        V,
        W,
        X,
        Y,
        Z,
        Num0,
        Num1,
        Num2,
        Num3,
        Num4,
        Num5,
        Num6,
        Num7,
        Num8,
        Num9,
        F1,
        F2,
        F3,
        F4,
        F5,
        F6,
        F7,
        F8,
        F9,
        F10,
        F11,
        F12,
        ArrowDown,
        ArrowLeft,
        ArrowRight,
        ArrowUp,
        Escape,
        Tab,
        Backspace,
        Enter,
        Space,
        Insert,
        Delete,
        Home,
        End,
        PageUp,
        PageDown,
        Comma,
        Backslash,
        Slash,
        OpenBracket,
        CloseBracket,
        Backtick,
        Minus,
        Period,
        Equals,
        Semicolon,
        Quote,
    )
}
