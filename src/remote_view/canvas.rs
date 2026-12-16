use eframe::egui::{
    self, Color32, CursorIcon, Event, MouseWheelUnit, PointerButton, Pos2, Rect, Vec2, pos2, vec2,
};

enum Drag {
    Canvas(Pos2),
    Map(Vec2),
}

pub(super) struct Canvas {
    zoom: f32,
    pan: Vec2,
    show_map: bool,
    drag: Option<Drag>,
    pub(super) local_pointer: bool,
}

impl Default for Canvas {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan: Vec2::ZERO,
            show_map: true,
            drag: None,
            local_pointer: false,
        }
    }
}

impl Canvas {
    pub(super) fn toolbar(&mut self, ui: &mut egui::Ui) {
        if ui
            .small_button(format!("{:.0}%", self.zoom * 100.0))
            .on_hover_text("Ctrl + 滚轮缩放，中键拖动画布。点击恢复默认比例并居中")
            .clicked()
        {
            self.zoom = 1.0;
            self.pan = Vec2::ZERO;
        }
        ui.toggle_value(&mut self.show_map, "导航图")
            .on_hover_text("点击定位，拖动蓝框浏览桌面");
    }

    pub(super) fn cancel_drag(&mut self) {
        self.drag = None;
        self.local_pointer = false;
    }

    pub(super) fn navigation_rect(&self, area: Rect, pixels: Vec2) -> Option<Rect> {
        if !self.show_map || !area.is_positive() {
            return None;
        }
        let bounds = (area.size() * 0.28).min(vec2(190.0, 120.0));
        let size = pixels * (bounds / pixels).min_elem();
        let corner = area.max - Vec2::splat(12.0);
        (size.min_elem() >= 24.0).then(|| Rect::from_min_max(corner - size, corner))
    }

    pub(super) fn layout(
        &mut self,
        ctx: &egui::Context,
        area: Rect,
        pixels: Vec2,
        monitor: Vec2,
        map: Option<Rect>,
        enabled: bool,
        remote_drag: bool,
    ) -> (Rect, bool) {
        if !area.is_positive() {
            self.cancel_drag();
            return (area, false);
        }
        let density = ctx.pixels_per_point();
        let available = (area.size() * density).round();
        let scale = ((monitor * density).round() / pixels)
            .min_elem()
            .max((available / pixels).max_elem());
        let base = pixels * scale;
        let min_zoom = (available / base).max_elem().min(1.0);
        self.zoom = self.zoom.max(min_zoom);
        let mut size = (base * self.zoom)
            .round()
            .max(available)
            .max(Vec2::splat(1.0));
        let mut limit = (size - available) * 0.5;
        self.pan = self.pan.clamp(-limit, limit);
        let over_map = |pos| map.is_some_and(|rect| rect.expand(3.0).contains(pos));
        let mut cursor = None;
        ctx.input_mut(|input| {
            if !enabled || !input.focused || input.viewport().minimized == Some(true) {
                self.cancel_drag();
                return;
            }
            let mut pointer = input.pointer.hover_pos();
            let mut forwarding = remote_drag;
            self.local_pointer = self.drag.is_some();
            input.events.retain(|event| {
                match *event {
                    Event::PointerGone | Event::WindowFocused(false) => {
                        self.cancel_drag();
                        pointer = None;
                    }
                    Event::PointerMoved(pos) => {
                        pointer = Some(pos);
                        match &mut self.drag {
                            Some(Drag::Canvas(previous)) => {
                                self.pan -= (pos - *previous) * density;
                                *previous = pos;
                            }
                            Some(Drag::Map(offset)) => {
                                if let Some(map) = map {
                                    self.pan = (pos - map.center() - *offset) / map.size() * size;
                                }
                            }
                            None => return forwarding || !over_map(pos),
                        }
                        self.pan = self.pan.clamp(-limit, limit);
                        return false;
                    }
                    Event::PointerButton {
                        pos,
                        button,
                        pressed,
                        ..
                    } => {
                        pointer = Some(pos);
                        if let Some(drag) = &self.drag {
                            let owner = match drag {
                                Drag::Canvas(_) => PointerButton::Middle,
                                Drag::Map(_) => PointerButton::Primary,
                            };
                            if !pressed && button == owner {
                                self.drag = None;
                            }
                            return false;
                        }
                        if forwarding || !area.contains(pos) {
                            return true;
                        }
                        if pressed && button == PointerButton::Middle {
                            self.drag = Some(Drag::Canvas(pos));
                        } else if let Some(map) = map.filter(|_| over_map(pos)) {
                            if pressed && button == PointerButton::Primary {
                                let center = map.center() + self.pan / size * map.size();
                                let visible =
                                    Rect::from_center_size(center, available / size * map.size());
                                let offset = if visible.contains(pos) {
                                    pos - center
                                } else {
                                    Vec2::ZERO
                                };
                                self.pan = ((pos - map.center() - offset) / map.size() * size)
                                    .clamp(-limit, limit);
                                self.drag = Some(Drag::Map(offset));
                            }
                        } else {
                            forwarding = pressed;
                            return true;
                        }
                        self.local_pointer = true;
                        return false;
                    }
                    Event::MouseWheel {
                        unit,
                        delta,
                        modifiers,
                    } => {
                        if self.drag.is_some() || pointer.is_some_and(over_map) {
                            return false;
                        }
                        if modifiers.ctrl
                            && let Some(pos) = pointer.filter(|pos| area.contains(*pos))
                        {
                            let lines = match unit {
                                MouseWheelUnit::Point => delta.y / 40.0,
                                MouseWheelUnit::Line => delta.y,
                                MouseWheelUnit::Page => delta.y * 4.0,
                            };
                            let anchor = (pos - area.center()) * density;
                            self.zoom = (self.zoom * (lines * 0.12).exp()).clamp(min_zoom, 4.0);
                            let next = (base * self.zoom)
                                .round()
                                .max(available)
                                .max(Vec2::splat(1.0));
                            limit = (next - available) * 0.5;
                            self.pan =
                                ((self.pan + anchor) * (next / size) - anchor).clamp(-limit, limit);
                            size = next;
                            self.local_pointer = true;
                            return false;
                        }
                    }
                    _ => {}
                }
                true
            });
            if self.drag.is_some() {
                cursor = Some(CursorIcon::Grabbing);
            } else if !forwarding && pointer.is_some_and(over_map) {
                self.local_pointer = true;
                cursor = Some(CursorIcon::Grab);
            }
        });
        if let Some(icon) = cursor {
            ctx.set_cursor_icon(icon);
        }
        super::edge_pan_rect(
            ctx,
            area,
            size,
            &mut self.pan,
            enabled && !self.local_pointer,
        )
    }
}

pub(super) fn paint_navigation(
    painter: &egui::Painter,
    texture: egui::TextureId,
    map: Rect,
    area: Rect,
    desktop: Rect,
) {
    let project = |pos| map.min + (pos - desktop.min) / desktop.size() * map.size();
    let visible = Rect::from_min_max(project(area.min), project(area.max)).intersect(map);
    painter.rect_filled(map.expand(3.0), 3.0, Color32::from_black_alpha(210));
    let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
    painter.image(texture, map, uv, Color32::from_gray(155));
    painter
        .with_clip_rect(visible)
        .image(texture, map, uv, Color32::WHITE);
    painter.rect_stroke(
        visible,
        0.0,
        (2.0, Color32::from_rgb(50, 175, 255)),
        egui::StrokeKind::Inside,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(canvas: &mut Canvas, events: Vec<Event>) -> (Rect, Vec<Event>) {
        let ctx = egui::Context::default();
        let area = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 450.0));
        let pixels = vec2(1920.0, 1080.0);
        let input = egui::RawInput {
            focused: true,
            events,
            ..Default::default()
        };
        let mut result = None;
        let _ = ctx.run(input, |ctx| {
            let map = canvas.navigation_rect(area, pixels);
            let (desktop, _) = canvas.layout(ctx, area, pixels, pixels, map, true, false);
            result = Some((desktop, ctx.input(|input| input.events.clone())));
        });
        result.unwrap()
    }

    #[test]
    fn zoom_preserves_anchor_and_only_consumes_ctrl_wheel() {
        let mut canvas = Canvas::default();
        let anchor = pos2(220.0, 160.0);
        let wheel = |modifiers| Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: vec2(0.0, 1.0),
            modifiers,
        };
        let (before, _) = run(&mut canvas, vec![]);
        let (after, remaining) = run(
            &mut canvas,
            vec![
                Event::PointerMoved(anchor),
                wheel(egui::Modifiers::CTRL),
                wheel(egui::Modifiers::NONE),
            ],
        );
        assert!(after.width() > before.width());
        let projected = after.min + (anchor - before.min) / before.size() * after.size();
        assert!(projected.distance(anchor) < 1.0);
        assert!(
            matches!(remaining.as_slice(), [Event::PointerMoved(_), Event::MouseWheel { modifiers, .. }] if !modifiers.ctrl)
        );
    }

    #[test]
    fn local_drag_consumes_press_move_and_release_outside_map() {
        for (button, start, end) in [
            (
                PointerButton::Primary,
                pos2(693.0, 385.0),
                pos2(100.0, 100.0),
            ),
            (
                PointerButton::Middle,
                pos2(400.0, 200.0),
                pos2(450.0, 240.0),
            ),
        ] {
            let mut canvas = Canvas::default();
            let click = |pos, pressed| Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let (desktop, remaining) = run(
                &mut canvas,
                vec![
                    click(start, true),
                    Event::PointerMoved(end),
                    click(end, false),
                ],
            );
            assert!(remaining.is_empty());
            assert!(canvas.drag.is_none());
            assert_eq!(
                desktop.min,
                if button == PointerButton::Primary {
                    Pos2::ZERO
                } else {
                    pos2(-510.0, -275.0)
                }
            );
        }
    }
}
