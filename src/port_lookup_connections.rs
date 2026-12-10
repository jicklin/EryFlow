#[cfg(test)]
use super::Entry;
use super::{Action, Binding, Panel, Process, Protocol, parse_port, platform};
use eframe::egui::{self, ViewportBuilder, ViewportCommand, ViewportId, WindowLevel};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    MIB_TCP_STATE_CLOSE_WAIT, MIB_TCP_STATE_CLOSED, MIB_TCP_STATE_CLOSING,
    MIB_TCP_STATE_DELETE_TCB, MIB_TCP_STATE_ESTAB, MIB_TCP_STATE_FIN_WAIT1,
    MIB_TCP_STATE_FIN_WAIT2, MIB_TCP_STATE_LAST_ACK, MIB_TCP_STATE_LISTEN, MIB_TCP_STATE_SYN_RCVD,
    MIB_TCP_STATE_SYN_SENT, MIB_TCP_STATE_TIME_WAIT,
};

#[derive(Default)]
pub struct Window {
    state: Arc<Mutex<WindowState>>,
}

#[derive(Default)]
struct WindowState {
    panel: Panel,
    copied: Option<String>,
    created: bool,
    show_requested: bool,
}

impl Window {
    pub fn open(&mut self) {
        let mut state = self.state.lock().unwrap();
        state.panel.open();
        state.show_requested = true;
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Option<String> {
        let (created, show_requested, copied) = {
            let mut state = self.state.lock().unwrap();
            state.created |= state.panel.open;
            (
                state.created,
                std::mem::take(&mut state.show_requested),
                state.copied.take(),
            )
        };
        if created {
            // Keep the OpenGL surface alive while hidden. Destroying it on close
            // can crash the Windows Intel OpenGL driver.
            let state = Arc::clone(&self.state);
            let id = ViewportId::from_hash_of("eryflow-port-lookup");
            ctx.show_viewport_deferred(
                id,
                ViewportBuilder::default()
                    .with_title("EryFlow · 本机连接与端口")
                    .with_inner_size([675.0, 410.0])
                    .with_min_inner_size([560.0, 255.0])
                    .with_taskbar(false)
                    .with_window_level(WindowLevel::AlwaysOnTop),
                move |ctx, _| {
                    let mut state = state.lock().unwrap();
                    if !state.panel.open {
                        return;
                    }
                    state.panel.collect();
                    let copied = state.panel.draw(ctx);
                    if copied.is_some() {
                        state.copied = copied;
                    }
                    if !state.panel.open {
                        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
                    }
                    if state.copied.is_some() {
                        ctx.request_repaint_of(ViewportId::ROOT);
                    }
                },
            );
            if show_requested {
                ctx.send_viewport_cmd_to(id, ViewportCommand::Visible(true));
            }
        }
        copied
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Filter {
    #[default]
    All,
    Listening,
    Established,
    Udp,
}

impl Filter {
    fn matches(self, binding: &Binding) -> bool {
        match self {
            Self::All => true,
            Self::Listening => binding.tcp_state == Some(MIB_TCP_STATE_LISTEN as u32),
            Self::Established => binding.tcp_state == Some(MIB_TCP_STATE_ESTAB as u32),
            Self::Udp => binding.protocol == Protocol::Udp,
        }
    }
}

fn matches_port(binding: &Binding, port: Option<u16>) -> bool {
    port.is_none_or(|port| {
        binding.port == port || binding.remote.is_some_and(|addr| addr.port() == port)
    })
}

const STATE_LABELS: &[(Option<u32>, &str)] = &[
    (None, "绑定"),
    (Some(MIB_TCP_STATE_LISTEN as u32), "监听"),
    (Some(MIB_TCP_STATE_ESTAB as u32), "已连接"),
    (Some(MIB_TCP_STATE_SYN_SENT as u32), "SYN_SENT"),
    (Some(MIB_TCP_STATE_SYN_RCVD as u32), "SYN_RCVD"),
    (Some(MIB_TCP_STATE_FIN_WAIT1 as u32), "FIN_WAIT_1"),
    (Some(MIB_TCP_STATE_FIN_WAIT2 as u32), "FIN_WAIT_2"),
    (Some(MIB_TCP_STATE_CLOSE_WAIT as u32), "CLOSE_WAIT"),
    (Some(MIB_TCP_STATE_CLOSING as u32), "CLOSING"),
    (Some(MIB_TCP_STATE_LAST_ACK as u32), "LAST_ACK"),
    (Some(MIB_TCP_STATE_TIME_WAIT as u32), "TIME_WAIT"),
    (Some(MIB_TCP_STATE_CLOSED as u32), "已关闭"),
    (Some(MIB_TCP_STATE_DELETE_TCB as u32), "已关闭"),
];

const CELL_PADDING: f32 = 5.0;

fn state_label(binding: &Binding) -> &'static str {
    STATE_LABELS
        .iter()
        .find_map(|&(state, label)| (state == binding.tcp_state).then_some(label))
        .unwrap_or("未知")
}

fn state_column_width(ui: &egui::Ui) -> f32 {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let longest = STATE_LABELS
        .iter()
        .map(|&(_, label)| label)
        .chain(["状态", "未知"])
        .map(|label| {
            ui.painter()
                .layout_no_wrap(label.into(), font.clone(), egui::Color32::WHITE)
                .size()
                .x
        })
        .fold(0.0, f32::max);
    longest.ceil() + 2.0 * CELL_PADDING + 2.0
}

impl Panel {
    pub(super) fn show_connections(&mut self, panel: &egui::Context) -> Option<String> {
        let mut copied = None;
        egui::CentralPanel::default().show(panel, |ui| {
            let opening = self.focus;
            let busy = self.pending.is_some();
            let (changed, refresh) = ui
                .horizontal_wrapped(|ui| {
                    let search_width = (ui.available_width() * 0.46).min(300.0);
                    let search = ui.add(
                        egui::TextEdit::singleline(&mut self.input)
                            .hint_text("端口号或 HTTP(S) URL")
                            .desired_width(search_width)
                            .char_limit(2048),
                    );
                    if opening {
                        panel.send_viewport_cmd(ViewportCommand::Focus);
                        search.request_focus();
                        self.focus = false;
                    }
                    let previous = self.filter;
                    for (filter, label) in [
                        (Filter::All, "全部"),
                        (Filter::Listening, "监听"),
                        (Filter::Established, "已连接"),
                        (Filter::Udp, "UDP"),
                    ] {
                        ui.selectable_value(&mut self.filter, filter, label);
                    }
                    let enter =
                        search.lost_focus() && ui.input(|keys| keys.key_pressed(egui::Key::Enter));
                    let refresh =
                        ui.add_enabled(!busy, egui::Button::new("刷新")).clicked() || enter;
                    (search.changed() || self.filter != previous, refresh)
                })
                .inner;
            if !busy && (opening || refresh) {
                self.start(panel, None, None);
            }
            if changed {
                self.visible_rows = None;
            }
            let busy = self.pending.is_some();
            self.show_notice(ui);
            let port = if self.input.trim().is_empty() {
                None
            } else {
                match parse_port(&self.input) {
                    Ok(port) => Some(port),
                    Err(error) => {
                        ui.weak(error.to_string());
                        return;
                    }
                }
            };
            let Some((_, entries)) = &self.results else {
                if busy {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.weak("正在读取系统连接表…");
                    });
                }
                return;
            };
            let visible = self.visible_rows.get_or_insert_with(|| {
                let mut visible: Vec<_> = entries
                    .iter()
                    .enumerate()
                    .filter_map(|(index, entry)| {
                        (matches_port(&entry.binding, port) && self.filter.matches(&entry.binding))
                            .then_some(index)
                    })
                    .collect();
                // Keep local listeners ahead of remote-only matches for port occupation searches.
                if let Some(port) = port {
                    visible.sort_by_key(|&index| {
                        let binding = &entries[index].binding;
                        (binding.port != port, !Filter::Listening.matches(binding))
                    });
                }
                visible
            });
            ui.horizontal(|ui| {
                if busy {
                    ui.spinner();
                }
                ui.weak(format!("{} 条记录　·　右键操作", visible.len()));
            });
            ui.separator();
            ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
            let width = (ui
                .available_rect_before_wrap()
                .intersect(ui.clip_rect())
                .width()
                - ui.spacing().scroll.allocated_width())
            .max(0.0);
            let status_width = state_column_width(ui).min(width);
            let pid_width = 58.0_f32.min((width - status_width) * 0.2);
            let protocol_width = 46.0_f32.min((width - status_width) * 0.16);
            let flexible = width - pid_width - protocol_width - status_width;
            let columns = [
                flexible * 0.32,
                pid_width,
                protocol_width,
                flexible * 0.34,
                flexible * 0.34,
                status_width,
            ];
            let (header, _) = ui.allocate_exact_size(egui::vec2(width, 23.0), egui::Sense::hover());
            let visual = ui.visuals();
            paint_cells(
                ui,
                header,
                &columns,
                ["进程", "PID", "协议", "本地地址", "远程地址", "状态"],
                [visual.weak_text_color(); 6],
            );
            if visible.is_empty() {
                ui.weak("没有符合当前条件的记录。");
                return;
            }
            let mut list = egui::ScrollArea::vertical().auto_shrink([false; 2]);
            if changed {
                list = list.vertical_scroll_offset(0.0);
            }
            let actions_enabled = !busy && self.confirmation.is_none();
            list.show_rows(ui, 24.0, visible.len(), |ui, range| {
                for row in range {
                    let entry = &entries[visible[row]];
                    let binding = &entry.binding;
                    let process_name = entry.process.as_ref().map_or(
                        if binding.pid == 0 {
                            "无所属进程"
                        } else {
                            "未知进程"
                        },
                        Process::name,
                    );
                    let pid = if binding.pid == 0 {
                        "—".into()
                    } else {
                        binding.pid.to_string()
                    };
                    let remote = binding
                        .remote
                        .map_or_else(|| "—".into(), |addr| addr.to_string());
                    let local = &binding.address;
                    let protocol = match (binding.protocol, local.starts_with('[')) {
                        (Protocol::Tcp, true) => "TCPv6",
                        (Protocol::Udp, true) => "UDPv6",
                        (protocol, false) => protocol.label(),
                    };
                    let row_id = ui.make_persistent_id((
                        "connection-row",
                        binding.pid,
                        local,
                        binding.remote,
                        protocol,
                        binding.tcp_state,
                    ));
                    let (_, rect) = ui.allocate_space(egui::vec2(width, 24.0));
                    let response = ui.interact(rect, row_id, egui::Sense::click());
                    let visual = ui.visuals();
                    if response.hovered() || response.context_menu_opened() {
                        ui.painter()
                            .rect_filled(rect, 4.0, visual.widgets.hovered.weak_bg_fill);
                    } else if row % 2 == 1 {
                        ui.painter().rect_filled(rect, 4.0, visual.faint_bg_color);
                    }
                    let local_matches = port == Some(binding.port);
                    let remote_matches =
                        binding.remote.is_some_and(|addr| port == Some(addr.port()));
                    let mut colors = [visual.text_color(); 6];
                    if local_matches {
                        colors[3] = visual.hyperlink_color;
                    }
                    if remote_matches {
                        colors[4] = visual.hyperlink_color;
                    }
                    paint_cells(
                        ui,
                        rect,
                        &columns,
                        [
                            process_name,
                            &pid,
                            protocol,
                            local,
                            &remote,
                            state_label(binding),
                        ],
                        colors,
                    );
                    response.clone().on_hover_ui(|ui| {
                        if let Some(process) = &entry.process {
                            ui.label(process.path.display().to_string());
                        }
                        ui.label(format!("本地 {local}"));
                        if binding.remote.is_some() {
                            ui.label(format!("远程 {remote}"));
                        }
                        if remote_matches && !local_matches {
                            ui.weak("匹配远程端口");
                        }
                    });
                    response.context_menu(|ui| {
                        let manageable = entry
                            .process
                            .as_ref()
                            .is_some_and(|process| process.can_end(binding.pid));
                        if platform::can_disconnect(binding)
                            && ui
                                .add_enabled(
                                    actions_enabled && manageable,
                                    egui::Button::new("断开连接…"),
                                )
                                .on_disabled_hover_text("进程受保护、无法确认身份或正在刷新")
                                .clicked()
                        {
                            self.confirmation = Some((None, Action::Disconnect(entry.clone())));
                            ui.close();
                        }
                        if ui
                            .add_enabled(
                                actions_enabled && manageable,
                                egui::Button::new("结束进程…"),
                            )
                            .on_disabled_hover_text("进程受保护、无法确认身份或正在刷新")
                            .clicked()
                        {
                            self.confirmation = Some((None, Action::End(entry.clone())));
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("复制本地地址").clicked() {
                            copied = Some(local.clone());
                            ui.close();
                        }
                        if ui
                            .add_enabled(
                                binding.remote.is_some(),
                                egui::Button::new("复制远程地址"),
                            )
                            .clicked()
                        {
                            copied = Some(remote.clone());
                            ui.close();
                        }
                        if ui
                            .add_enabled(binding.pid != 0, egui::Button::new("复制 PID"))
                            .clicked()
                        {
                            copied = Some(pid.clone());
                            ui.close();
                        }
                    });
                }
            });
        });
        copied
    }
}

fn paint_cells(
    ui: &egui::Ui,
    row: egui::Rect,
    widths: &[f32; 6],
    values: [&str; 6],
    colors: [egui::Color32; 6],
) {
    let mut x = row.left();
    let font = egui::TextStyle::Body.resolve(ui.style());
    for ((&width, value), color) in widths.iter().zip(values).zip(colors) {
        let cell =
            egui::Rect::from_min_size(egui::pos2(x, row.top()), egui::vec2(width, row.height()));
        let mut job = egui::text::LayoutJob::simple_singleline(value.into(), font.clone(), color);
        job.wrap.max_width = (width - 2.0 * CELL_PADDING).max(0.0);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        let galley = ui.painter().layout_job(job);
        let origin = egui::pos2(x + CELL_PADDING, row.center().y - galley.size().y * 0.5);
        ui.painter()
            .with_clip_rect(cell)
            .galley(origin, galley, color);
        x += width;
    }
}

#[cfg(test)]
#[test]
fn matches_both_endpoints_but_filters_by_connection_state() {
    let established = Binding {
        port: 52190,
        protocol: Protocol::Tcp,
        address: "127.0.0.1:52190".into(),
        pid: 1234,
        tcp_state: Some(MIB_TCP_STATE_ESTAB as u32),
        remote: Some("127.0.0.1:8080".parse().unwrap()),
    };
    assert!(matches_port(&established, Some(8080)));
    assert!(matches_port(&established, Some(52190)));
    assert!(!matches_port(&established, Some(80)));
    assert!(Filter::Established.matches(&established));
    assert!(!Filter::Listening.matches(&established));
    assert!(!Filter::Udp.matches(&established));
}

#[cfg(test)]
#[test]
fn port_window_draws_independently_and_hides_on_close() {
    let context = egui::Context::default();
    context.set_embed_viewports(false);
    let id = ViewportId::from_hash_of("eryflow-port-lookup");
    let mut window = Window::default();
    window.open();
    let output = context.run(egui::RawInput::default(), |ctx| {
        assert!(window.show(ctx).is_none());
    });
    let child = &output.viewport_output[&id];
    assert!(child.class == egui::ViewportClass::Deferred);
    assert!(window.state.lock().unwrap().panel.focus);
    let draw_child = child.viewport_ui_cb.as_ref().unwrap();
    let mut input = egui::RawInput {
        viewport_id: id,
        ..Default::default()
    };
    input
        .viewports
        .entry(id)
        .or_default()
        .events
        .push(egui::ViewportEvent::Close);
    let output = context.run(input, |ctx| draw_child(ctx));
    assert!(
        output.viewport_output[&id]
            .commands
            .contains(&ViewportCommand::Visible(false))
    );
    let output = context.run(egui::RawInput::default(), |ctx| {
        window.show(ctx);
    });
    assert!(output.viewport_output.contains_key(&id));

    window.open();
    let output = context.run(egui::RawInput::default(), |ctx| {
        window.show(ctx);
    });
    assert!(
        output.viewport_output[&id]
            .commands
            .contains(&ViewportCommand::Visible(true))
    );
}

#[cfg(test)]
#[test]
fn narrow_panel_keeps_refresh_and_tcp_state_visible() {
    let context = egui::Context::default();
    context.style_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 7.0);
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style
            .text_styles
            .get_mut(&egui::TextStyle::Body)
            .unwrap()
            .size = 18.0;
    });
    let entry = Entry {
        binding: Binding {
            port: 8080,
            protocol: Protocol::Tcp,
            address: "127.0.0.1:8080".into(),
            pid: 0,
            tcp_state: Some(MIB_TCP_STATE_TIME_WAIT as u32),
            remote: Some("127.0.0.1:52190".parse().unwrap()),
        },
        process: None,
    };
    let mut panel = Panel {
        results: Some((None, vec![entry; 20])),
        ..Panel::default()
    };

    for width in [560.0, 360.0] {
        let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 255.0));
        let frame = context.run(
            egui::RawInput {
                screen_rect: Some(viewport),
                ..Default::default()
            },
            |ctx| {
                panel.show_connections(ctx);
            },
        );

        for label in ["刷新", "状态", "TIME_WAIT"] {
            let (clip, text) = frame
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == label => {
                        Some((shape.clip_rect, text))
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{label} missing at width {width}"));
            let text_right = text.pos.x + text.galley.size().x;
            assert!(
                !text.galley.elided && text_right <= clip.right().min(viewport.right()),
                "{label} clipped at width {width}"
            );
        }
    }
}
