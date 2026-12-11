use crate::{
    network::Network,
    remote_session::{RemoteDesk, RemoteFrame, RemotePhase, RemoteStatus, RemoteToken},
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

#[derive(Default)]
pub struct Viewer {
    token: Option<RemoteToken>,
    texture: Option<egui::TextureHandle>,
    decoder: Option<Decoder>,
    input_enabled: bool,
    modifiers: u8,
    buttons: BTreeSet<MouseButton>,
    last_send: Option<Instant>,
    resolution_popup_open: bool,
    resolution_error: Option<String>,
}

impl Viewer {
    pub fn show(&mut self, ctx: &egui::Context, network: &Network, status: &RemoteStatus) {
        let opening = self.token != Some(status.token);
        if opening {
            let decoder = match Decoder::start(ctx.clone(), network.remote_capture(), status.token)
            {
                Ok(worker) => worker,
                Err(error) => {
                    network.fail_remote(status.token, format!("无法启动画面解码：{error}"));
                    return;
                }
            };
            *self = Self {
                token: Some(status.token),
                decoder: Some(decoder),
                ..Default::default()
            };
        }
        let decoded = self
            .decoder
            .as_ref()
            .and_then(|decoder| decoder.frame.lock().unwrap().take());
        let displayed = decoded.map(|frame| {
            let Some(color) = frame.color else {
                return frame.sequence;
            };
            if let Some(texture) = &mut self.texture {
                texture.set(color, egui::TextureOptions::LINEAR);
            } else {
                self.texture =
                    Some(ctx.load_texture("remote-control", color, egui::TextureOptions::LINEAR));
            }
            frame.sequence
        });

        let mut events = Vec::new();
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
                let mut resolution_menu_used = self.resolution_popup_open;
                let (fullscreen, maximized) = ctx.input(|input| {
                    let viewport = input.viewport();
                    (
                        viewport.fullscreen == Some(true),
                        viewport.maximized == Some(true),
                    )
                });
                egui::TopBottomPanel::top("remote-control-toolbar").show(ctx, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(&status.peer);
                        ui.separator();
                        ui.label(if self.texture.is_none() {
                            "正在等待画面…"
                        } else if self.input_enabled {
                            "键鼠控制中"
                        } else {
                            "点击画面开始控制"
                        });
                        if let Some(texture) = &self.texture {
                            let [width, height] = texture.size();
                            ui.label(format!("{width} × {height}"));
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
                                        ui.selectable_value(
                                            resolution,
                                            option,
                                            resolution_label(option),
                                        );
                                    }
                                });
                            self.resolution_popup_open =
                                egui::ComboBox::is_open(ctx, response.response.id);
                            resolution_menu_used |=
                                self.resolution_popup_open || response.response.clicked();
                        }
                        if ui
                            .button(if fullscreen { "退出全屏" } else { "全屏" })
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
                    if let Some(error) = &self.resolution_error {
                        ui.label(format!("无法切换分辨率：{error}"));
                    }
                });
                #[cfg(windows)]
                if !fullscreen && !maximized && resize_grip(ctx, !resolution_menu_used) {
                    self.release(&mut events);
                    resolution_menu_used = true;
                }
                #[cfg(not(windows))]
                let _ = maximized;
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE.fill(Color32::BLACK))
                    .show(ctx, |ui| {
                        if let Some(texture) = &self.texture {
                            let area = ui.max_rect();
                            let size = texture.size_vec2();
                            let scale = (area.width() / size.x).min(area.height() / size.y);
                            let rect = Rect::from_center_size(area.center(), size * scale);
                            ui.painter().image(
                                texture.id(),
                                rect,
                                Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
                                Color32::WHITE,
                            );
                            if resolution_menu_used {
                                self.release(&mut events);
                            } else {
                                self.collect_input(ctx, rect, &mut events);
                            }
                            let local_cursor_in_frame = ctx.input(|input| {
                                input
                                    .pointer
                                    .hover_pos()
                                    .is_some_and(|pos| rect.contains(pos))
                            });
                            if status.clear {
                                if !local_cursor_in_frame && let Some(cursor) = status.cursor {
                                    paint_cursor(ui.painter(), rect, cursor);
                                }
                            } else if local_cursor_in_frame {
                                ctx.set_cursor_icon(egui::CursorIcon::None);
                            }
                        } else {
                            ui.centered_and_justified(|ui| ui.label("正在等待对方的共享画面"));
                        }
                    });
                end
            },
        );
        if end {
            network.end_remote(status.token);
            return;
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
        if let Some(sequence) = displayed {
            network
                .remote_capture()
                .lock()
                .unwrap()
                .frame_displayed(status.token, sequence);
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
    }

    fn release(&mut self, out: &mut Vec<RemoteInput>) {
        if self.input_enabled {
            self.input_enabled = false;
            self.modifiers = 0;
            self.buttons.clear();
            out.push(RemoteInput::Release);
        }
    }

    fn send_modifiers(&mut self, value: egui::Modifiers, out: &mut Vec<RemoteInput>) {
        let next = u8::from(value.ctrl) * MOD_CTRL
            | u8::from(value.shift) * MOD_SHIFT
            | u8::from(value.alt) * MOD_ALT
            | u8::from(value.mac_cmd) * MOD_SUPER;
        if self.modifiers != next {
            self.modifiers = next;
            out.push(RemoteInput::Modifiers(next));
        }
    }

    fn collect_input(&mut self, ctx: &egui::Context, rect: Rect, out: &mut Vec<RemoteInput>) {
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
                        if self.input_enabled && (rect.contains(pos) || !self.buttons.is_empty()) {
                            let movement = RemoteInput::Move(point(rect, pos));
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
                        if pressed && !rect.contains(pos) {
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
                        out.push(RemoteInput::Button(point(rect, pos), button, pressed));
                    }
                    Event::MouseWheel {
                        unit,
                        delta,
                        modifiers,
                    } if self.input_enabled => {
                        if let Some(pos) = pointer.filter(|pos| rect.contains(*pos)) {
                            self.send_modifiers(modifiers, out);
                            let scale = match unit {
                                egui::MouseWheelUnit::Point => 3.0,
                                egui::MouseWheelUnit::Line => 120.0,
                                egui::MouseWheelUnit::Page => 480.0,
                            };
                            let delta = delta * scale;
                            out.push(RemoteInput::Wheel(
                                point(rect, pos),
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
            }
        });
    }
}

fn viewer_window(peer: &str, opening: bool) -> ViewportBuilder {
    let view = ViewportBuilder::default()
        .with_title(format!("EryFlow · 远程桌面 · {peer}"))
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
                            let color = if previous
                                .as_ref()
                                .is_some_and(|previous| previous.as_ref() == frame.as_ref())
                            {
                                None
                            } else if let Ok(decoded) = crate::clipboard::decode(
                                frame.as_ref(),
                                image::ImageFormat::Jpeg,
                                MAX_REMOTE_DIMENSION,
                            ) {
                                Some(egui::ColorImage::from_rgba_unmultiplied(
                                    [decoded.width() as usize, decoded.height() as usize],
                                    &decoded,
                                ))
                            } else {
                                continue;
                            };
                            let mut output = output.lock().unwrap();
                            if color.is_some() || output.is_none() {
                                *output = Some(DecodedFrame {
                                    color,
                                    sequence: frame.sequence,
                                });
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
    Allow,
    End,
}

pub fn share_window(
    ctx: &egui::Context,
    status: &RemoteStatus,
    display: Option<&str>,
    permission_error: Option<&str>,
) -> Option<ShareAction> {
    let incoming = status.phase == RemotePhase::Incoming;
    let view = ViewportBuilder::default()
        .with_title("EryFlow · 远程桌面")
        .with_window_level(WindowLevel::AlwaysOnTop)
        .with_resizable(false)
        .with_inner_size([440.0, 192.0]);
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
                } else {
                    format!("{} 正在控制这台电脑", status.peer)
                });
                ui.label(if incoming {
                    "同意后，对方可查看所选显示器并操作本机键鼠。"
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
                        && ui
                            .add_enabled(display.is_some(), egui::Button::new("允许本次控制"))
                            .clicked()
                    {
                        action = Some(ShareAction::Allow);
                    }
                    if ui
                        .button(if incoming { "拒绝" } else { "结束共享" })
                        .clicked()
                    {
                        action = Some(ShareAction::End);
                    }
                });
            });
            action
        },
    )
}

fn point(rect: Rect, pos: Pos2) -> ScreenPoint {
    let normalized = (pos - rect.min) / rect.size();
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
