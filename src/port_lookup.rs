use anyhow::{Context, Result, ensure};
use eframe::egui;
#[cfg(target_os = "macos")]
use eframe::egui::{ViewportBuilder, ViewportCommand, ViewportId, WindowLevel};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
};

#[cfg(windows)]
#[path = "port_lookup_connections.rs"]
mod connections;
#[cfg(target_os = "macos")]
#[path = "port_lookup_macos.rs"]
mod platform;
#[cfg(windows)]
#[path = "port_lookup_windows.rs"]
mod platform;

#[cfg(windows)]
pub use connections::Window;
#[cfg(target_os = "macos")]
pub type Window = Panel;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Protocol {
    Tcp,
    Udp,
}

impl Protocol {
    fn label(self) -> &'static str {
        match self {
            Self::Tcp => "TCP",
            Self::Udp => "UDP",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Binding {
    port: u16,
    protocol: Protocol,
    address: String,
    pid: u32,
    #[cfg(windows)]
    tcp_state: Option<u32>,
    #[cfg(windows)]
    remote: Option<std::net::SocketAddr>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Process {
    path: PathBuf,
    started: u128,
    protected: bool,
}

impl Process {
    fn name(&self) -> &str {
        self.path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("未知进程")
    }

    fn can_end(&self, pid: u32) -> bool {
        is_user_pid(pid)
            && !self.protected
            && ![
                "eryflow",
                "eryflow.exe",
                "deskflow-core",
                "deskflow-core.exe",
            ]
            .iter()
            .any(|name| self.name().eq_ignore_ascii_case(name))
    }
}

fn is_user_pid(pid: u32) -> bool {
    pid > 4 && pid != std::process::id()
}

#[derive(Clone)]
struct Entry {
    binding: Binding,
    process: Option<Process>,
}

fn parse_port(input: &str) -> Result<u16> {
    let input = input.trim();
    let port = if input.bytes().all(|byte| byte.is_ascii_digit()) {
        input.parse::<u16>().ok()
    } else {
        url::Url::parse(input)
            .ok()
            .and_then(|url| match url.scheme() {
                "http" | "https" if url.host().is_some() => url.port_or_known_default(),
                _ => None,
            })
    };
    port.filter(|port| *port > 0)
        .context("请输入 1–65535 的端口号或 HTTP(S) URL")
}

fn lookup(port: Option<u16>) -> Result<Vec<Entry>> {
    let mut bindings = platform::bindings(port)?;
    bindings.sort_unstable();
    bindings.dedup();
    let mut processes = HashMap::new();
    Ok(bindings
        .into_iter()
        .map(|binding| {
            let process = processes
                .entry(binding.pid)
                .or_insert_with(|| platform::process(binding.pid).ok())
                .clone();
            Entry { binding, process }
        })
        .collect())
}

fn require_same_process(expected: &Process, current: &Process, pid: u32) -> Result<()> {
    ensure!(current == expected, "进程已变化，请重新查询");
    ensure!(current.can_end(pid), "该进程受保护，不能结束");
    Ok(())
}

enum Action {
    End(Entry),
    #[cfg(windows)]
    Disconnect(Entry),
}

impl Action {
    fn perform(self) -> (String, bool) {
        match self {
            Self::End(entry) => {
                let pid = entry.binding.pid;
                match platform::end(entry.binding.port, &entry) {
                    Ok(()) => (format!("已结束 PID {pid}"), false),
                    Err(error) => (format!("未能结束 PID {pid}：{error:#}"), true),
                }
            }
            #[cfg(windows)]
            Self::Disconnect(entry) => match platform::disconnect(&entry) {
                Ok(()) => ("已断开 TCP 连接".into(), false),
                Err(error) => (format!("未能断开连接：{error:#}"), true),
            },
        }
    }
}

#[derive(Default)]
pub struct Panel {
    open: bool,
    focus: bool,
    input: String,
    results: Option<(Option<u16>, Vec<Entry>)>,
    confirmation: Option<(Option<u16>, Action)>,
    pending: Option<Receiver<Reply>>,
    notice: Option<(String, bool)>,
    #[cfg(windows)]
    filter: connections::Filter,
    #[cfg(windows)]
    visible_rows: Option<Vec<usize>>,
}

struct Reply {
    port: Option<u16>,
    notice: Option<(String, bool)>,
    entries: Result<Vec<Entry>>,
}

impl Panel {
    pub fn open(&mut self) {
        self.open = true;
        self.focus = true;
    }

    fn start(&mut self, ctx: &egui::Context, port: Option<u16>, action: Option<Action>) {
        let (send, receive) = mpsc::channel();
        #[cfg(windows)]
        let viewport = ctx.viewport_id();
        #[cfg(target_os = "macos")]
        let viewport = ViewportId::ROOT;
        let ctx = ctx.clone();
        let worker = std::thread::Builder::new()
            .name("port-lookup".into())
            .spawn(move || {
                let notice = action.map(Action::perform);
                let entries = lookup(port);
                let _ = send.send(Reply {
                    port,
                    notice,
                    entries,
                });
                ctx.request_repaint_of(viewport);
            });
        self.notice = None;
        if cfg!(target_os = "macos") {
            self.results = None;
        }
        match worker {
            Ok(_) => self.pending = Some(receive),
            Err(error) => self.notice = Some((format!("无法启动查询：{error}"), true)),
        }
    }

    fn collect(&mut self) {
        let Some(worker) = &self.pending else {
            return;
        };
        let reply = match worker.try_recv() {
            Ok(reply) => reply,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.pending = None;
                self.results = None;
                #[cfg(windows)]
                {
                    self.visible_rows = None;
                }
                self.notice = Some(("端口操作意外中断，请重新查询".into(), true));
                return;
            }
        };
        self.pending = None;
        #[cfg(windows)]
        {
            self.visible_rows = None;
        }
        self.notice = reply.notice;
        match reply.entries {
            Ok(entries) => self.results = Some((reply.port, entries)),
            Err(error) => {
                self.results = None;
                let (previous, _) = self.notice.take().unwrap_or_default();
                let separator = if previous.is_empty() { "" } else { "。" };
                self.notice = Some((
                    format!("{previous}{separator}查询端口失败：{error:#}"),
                    true,
                ));
            }
        }
    }

    #[cfg(target_os = "macos")]
    pub fn show(&mut self, ctx: &egui::Context) -> Option<String> {
        self.collect();
        if !self.open {
            return None;
        }
        let builder = ViewportBuilder::default()
            .with_title("EryFlow · 本机端口查询")
            .with_inner_size([500.0, 370.0])
            .with_min_inner_size([440.0, 250.0])
            .with_taskbar(false)
            .with_window_level(WindowLevel::AlwaysOnTop);
        ctx.show_viewport_immediate(
            ViewportId::from_hash_of("eryflow-port-lookup"),
            builder,
            |panel, _| self.draw(panel),
        )
    }

    fn draw(&mut self, panel: &egui::Context) -> Option<String> {
        if panel.input(|input| input.viewport().close_requested())
            || (self.confirmation.is_none()
                && panel.input(|input| input.key_pressed(egui::Key::Escape)))
        {
            self.open = false;
            self.confirmation = None;
            return None;
        }
        #[cfg(windows)]
        let copy = self.show_connections(panel);
        #[cfg(target_os = "macos")]
        let copy = self.show_bindings(panel);
        if let Some((port, action)) = self.confirmation.take() {
            let dialog = egui::Modal::new(egui::Id::new("confirm-port-action")).show(panel, |ui| {
                let confirm = match &action {
                    Action::End(entry) => {
                        ui.heading("确认结束进程？");
                        let name = entry.process.as_ref().map_or("未知进程", Process::name);
                        ui.label(format!(
                            "{name}（PID {}）· {}",
                            entry.binding.pid, entry.binding.address
                        ));
                        ui.label("这会结束整个进程，未保存的数据可能丢失。");
                        "确认结束"
                    }
                    #[cfg(windows)]
                    Action::Disconnect(entry) => {
                        ui.heading("确认断开 TCP 连接？");
                        let binding = &entry.binding;
                        let name = entry.process.as_ref().map_or("未知进程", Process::name);
                        let remote = binding
                            .remote
                            .map(|address| address.to_string())
                            .unwrap_or_default();
                        ui.label(format!("{name}（PID {}）", binding.pid));
                        ui.label(format!("{} → {remote}", binding.address));
                        "确认断开"
                    }
                };
                ui.horizontal(|ui| {
                    let cancelled = ui.button("取消").clicked();
                    let confirmed = ui.button(confirm).clicked();
                    (confirmed, cancelled)
                })
                .inner
            });
            if dialog.inner.0 {
                self.start(panel, port, Some(action));
            } else if !dialog.inner.1 && !dialog.should_close() {
                self.confirmation = Some((port, action));
            }
        }
        copy
    }

    fn show_notice(&self, ui: &mut egui::Ui) {
        if let Some((notice, error)) = &self.notice {
            if *error {
                ui.colored_label(ui.visuals().error_fg_color, notice);
            } else {
                ui.label(notice);
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn show_bindings(&mut self, panel: &egui::Context) -> Option<String> {
        let mut copy = None;
        egui::CentralPanel::default().show(panel, |ui| {
            ui.heading("本机端口查询");
            ui.weak("查 TCP 监听和 UDP 绑定，不连接目标地址。");
            let busy = self.pending.is_some();
            ui.horizontal(|ui| {
                let input = ui.add_enabled(
                    !busy,
                    egui::TextEdit::singleline(&mut self.input)
                        .hint_text("8080 或 http://localhost:8080/")
                        .desired_width(210.0)
                        .char_limit(2048),
                );
                if self.focus {
                    panel.send_viewport_cmd(ViewportCommand::Focus);
                    input.request_focus();
                    self.focus = false;
                }
                if input.changed() {
                    self.results = None;
                    self.notice = None;
                }
                let enter =
                    input.lost_focus() && ui.input(|keys| keys.key_pressed(egui::Key::Enter));
                if ui
                    .add_enabled(!busy, egui::Button::new("查询端口"))
                    .clicked()
                    || (!busy && enter)
                {
                    match parse_port(&self.input) {
                        Ok(port) => self.start(panel, Some(port), None),
                        Err(error) => self.notice = Some((error.to_string(), true)),
                    }
                }
                let label = if matches!(self.results, Some((None, _))) {
                    "刷新列表"
                } else {
                    "列出全部"
                };
                if ui.add_enabled(!busy, egui::Button::new(label)).clicked() {
                    self.start(panel, None, None);
                }
            });
            if self.pending.is_some() {
                ui.spinner();
            }
            self.show_notice(ui);
            let Some((port, entries)) = &self.results else {
                return;
            };
            ui.separator();
            if entries.is_empty() {
                if let Some(port) = port {
                    ui.label(format!(
                        "未发现端口 {port} 的监听或绑定项；不保证该端口可绑定。"
                    ));
                } else {
                    ui.label("未发现可见的 TCP 监听或 UDP 绑定项。");
                }
                return;
            }
            if port.is_none() {
                ui.weak(format!(
                    "{} 条监听或绑定记录，按端口号排序。",
                    entries.len()
                ));
            }
            egui::ScrollArea::vertical().show(ui, |ui| {
                for entry in entries {
                    ui.group(|ui| {
                        let binding = &entry.binding;
                        let name = entry.process.as_ref().map_or("未知进程", Process::name);
                        ui.strong(format!("{}  {}", binding.protocol.label(), binding.address));
                        ui.label(format!("{name} · PID {}", binding.pid));
                        ui.horizontal_wrapped(|ui| {
                            if ui.small_button("复制 PID").clicked() {
                                copy = Some(binding.pid.to_string());
                            }
                            if ui.small_button("复制地址").clicked() {
                                copy = Some(binding.address.clone());
                            }
                            let allowed = entry
                                .process
                                .as_ref()
                                .is_some_and(|process| process.can_end(binding.pid));
                            if ui
                                .add_enabled(allowed, egui::Button::new("结束进程…").small())
                                .on_disabled_hover_text("进程受保护，或无法确认其身份")
                                .clicked()
                            {
                                self.confirmation = Some((*port, Action::End(entry.clone())));
                            }
                        });
                    });
                }
            });
        });
        copy
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_port_or_http_url_without_resolving_host() {
        assert_eq!(parse_port(" 8080 ").unwrap(), 8080);
        assert_eq!(parse_port("http://[::1]:65535/test").unwrap(), 65535);
        assert_eq!(parse_port("https://example.invalid/api").unwrap(), 443);
        for input in [
            "",
            "0",
            "65536",
            "https://localhost:0/",
            "ftp://localhost:21",
            "-42",
        ] {
            assert!(parse_port(input).is_err(), "{input}");
        }
    }

    #[test]
    fn rejects_changed_or_protected_process() {
        let process = Process {
            path: "server".into(),
            started: 100,
            protected: false,
        };
        let replacement = Process {
            started: 101,
            ..process.clone()
        };
        let engine = Process {
            path: "deskflow-core.exe".into(),
            ..process.clone()
        };
        let other = if std::process::id() == 1234 {
            1235
        } else {
            1234
        };
        assert!(require_same_process(&process, &replacement, other).is_err());
        assert!(require_same_process(&engine, &engine, other).is_err());
        assert!(require_same_process(&process, &process, std::process::id()).is_err());
        assert!(require_same_process(&process, &process, other).is_ok());
    }
}
