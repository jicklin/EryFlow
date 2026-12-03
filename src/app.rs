use crate::{
    audio,
    clipboard::{self, History, Outcome, Worker},
    config::{self, Peer, Role, Settings},
    deskflow::{self, Engine},
    identity::Identity,
    network::{Event, Media, Network},
    screen::ScreenCapture,
    wire::ClipKind,
};
use anyhow::{Context, Result};
use eframe::egui::{
    self, Color32, Context as Gui, RichText, Vec2, ViewportBuilder, ViewportCommand, ViewportId,
    WindowLevel, pos2, vec2,
};
use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{Code, HotKey, Modifiers},
};
use std::{
    collections::{BTreeSet, VecDeque},
    fs::{self, File, OpenOptions},
    path::PathBuf,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

const SURFACE: Color32 = Color32::from_rgb(20, 29, 44);
const RAISED: Color32 = Color32::from_rgb(29, 42, 61);
const BORDER: Color32 = Color32::from_rgb(54, 71, 94);
const TEXT: Color32 = Color32::from_rgb(231, 238, 248);
const MUTED: Color32 = Color32::from_rgb(164, 181, 202);
const ACCENT: Color32 = Color32::from_rgb(110, 234, 221);
const ACCENT_FILL: Color32 = Color32::from_rgb(14, 106, 114);

pub fn run() -> Result<()> {
    let directory = config::data_dir()?;
    fs::create_dir_all(&directory)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("app.lock"))?;
    fs2::FileExt::try_lock_exclusive(&lock).context("EryFlow 已在运行")?;
    let identity = Identity::load(&directory)?;
    let (settings, settings_error) = match config::load(&directory.join("settings.json")) {
        Ok(settings) => (settings, None),
        Err(error) => (
            Settings::default(),
            Some(format!("读取设置失败，未覆盖原文件：{error:#}")),
        ),
    };
    let (mut history, history_error) =
        match config::load::<History>(&directory.join("clipboard.json")) {
            Ok(history) => (history, None),
            Err(error) => (
                History::default(),
                Some(format!("读取剪贴板历史失败：{error:#}")),
            ),
        };
    history.entries.retain(|entry| entry.clip.valid());
    history.trim();
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("EryFlow")
            .with_inner_size([1060.0, 735.0])
            .with_min_inner_size([770.0, 560.0]),
        ..Default::default()
    };
    eframe::run_native(
        "EryFlow",
        options,
        Box::new(move |creation| {
            configure_ui(&creation.egui_ctx);
            let mut app = App::new(directory, lock, settings, identity, history);
            if let Some(error) = settings_error {
                app.report(error);
            }
            if let Some(error) = history_error {
                app.report(error);
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|error| anyhow::anyhow!("应用无法启动：{error}"))
}

#[derive(PartialEq, Eq)]
enum Page {
    Files,
    Devices,
    Settings,
    Clipboard,
    Logs,
}

struct Active {
    clipboard_session: Arc<()>,
    settings: Settings,
    network: Network,
    engine: Engine,
    _capture: Option<audio::Capture>,
    _screen: Option<ScreenCapture>,
    _playback: Option<cpal::Stream>,
    media: Arc<Media>,
}

struct App {
    radar_selection: Option<String>,
    discovery: Option<crate::discovery::Discovery>,
    review_device: Option<(crate::discovery::Device, std::net::Ipv4Addr)>,
    lan_addresses: std::io::Result<Vec<(String, std::net::Ipv4Addr)>>,
    file_target: String,
    file_source: String,
    file_folder: String,
    folder_offer: Option<(String, u64)>,
    _lock: File,
    directory: PathBuf,
    settings: Settings,
    identity: Identity,
    history: History,
    desktop: Option<Worker>,
    pending_poll: Option<(bool, Option<std::sync::Weak<()>>)>,
    history_save: Option<std::thread::JoinHandle<Result<()>>>,
    active: Option<Active>,
    page: Page,
    connected: BTreeSet<String>,
    input_connected: BTreeSet<String>,
    mirror_target: Option<String>,
    mirror_texture: Option<egui::TextureHandle>,
    mirror_time: Instant,
    mirror_bounds: Option<egui::Rect>,
    query: String,
    logs: VecDeque<String>,
    note: String,
    status_tx: mpsc::Sender<String>,
    status_rx: mpsc::Receiver<String>,
    _hotkeys: Option<GlobalHotKeyManager>,
    clipboard_hotkey: Option<u32>,
    focus_search: bool,
    history_dirty: Option<Instant>,
    last_clip: Instant,
    displays: Vec<Display>,
    selected: usize,
    clear_history: bool,
}

#[derive(Clone)]
struct Display {
    label: String,
    bounds: egui::Rect,
}

impl App {
    fn new(
        directory: PathBuf,
        lock: File,
        settings: Settings,
        identity: Identity,
        history: History,
    ) -> Self {
        let (status_tx, status_rx) = mpsc::channel();
        let mut app = Self {
            radar_selection: None,
            discovery: None,
            review_device: None,
            lan_addresses: lan_addresses(),
            file_target: String::new(),
            file_source: String::new(),
            file_folder: String::new(),
            folder_offer: None,
            _lock: lock,
            directory,
            settings,
            identity,
            history,
            desktop: None,
            pending_poll: None,
            history_save: None,
            active: None,
            page: Page::Devices,
            connected: Default::default(),
            input_connected: Default::default(),
            mirror_target: None,
            mirror_texture: None,
            mirror_time: Instant::now(),
            mirror_bounds: None,
            query: String::new(),
            logs: VecDeque::new(),
            note: String::new(),
            status_tx,
            status_rx,
            _hotkeys: None,
            clipboard_hotkey: None,
            focus_search: false,
            history_dirty: None,
            last_clip: Instant::now(),
            displays: displays(),
            selected: 0,
            clear_history: false,
        };
        app.configure_discovery();
        match Worker::start() {
            Ok(desktop) => app.desktop = Some(desktop),
            Err(error) => app.report(format!("无法打开系统剪贴板：{error:#}")),
        }
        match GlobalHotKeyManager::new() {
            Ok(manager) => {
                let shortcut = HotKey::new(Some(Modifiers::CONTROL | Modifiers::SHIFT), Code::KeyV);
                match manager.register(shortcut) {
                    Ok(()) => {
                        app.clipboard_hotkey = Some(shortcut.id());
                        app._hotkeys = Some(manager);
                    }
                    Err(error) => app.log(format!("无法注册剪贴板快捷键：{error}")),
                }
            }
            Err(error) => app.log(format!("无法使用全局快捷键：{error}")),
        }
        app
    }

    fn report(&mut self, note: impl Into<String>) {
        self.note = note.into();
        self.log(self.note.clone());
    }
    fn log(&mut self, message: String) {
        if self.logs.len() >= 300 {
            self.logs.pop_front();
        }
        self.logs.push_back(message);
    }

    fn start(&mut self) -> Result<()> {
        if self.settings.discovery
            && let Some(discovery) = &mut self.discovery
        {
            discovery.poll();
            discovery.refresh_target(&mut self.settings);
        }
        self.settings.validate()?;
        self.save()?;
        let settings = self.settings.clone();
        let media = Arc::new(Media::default());
        let network = Network::start(settings.clone(), &self.identity, media.clone())?;
        let engine = Engine::start(&settings, &self.directory, &self.identity)?;
        let playback = if settings.audio && settings.role == Role::Server {
            match audio::playback(media.audio.clone(), settings.volume, self.status_tx.clone()) {
                Ok(stream) => Some(stream),
                Err(error) => {
                    self.report(format!("无法播放远程音频：{error:#}"));
                    None
                }
            }
        } else {
            None
        };
        let capture = (settings.audio && settings.role == Role::Client)
            .then(|| audio::Capture::start(network.media_sender(), self.status_tx.clone()));
        let screen = (settings.share_screen && settings.role == Role::Client).then(|| {
            ScreenCapture::start(
                network.media_sender(),
                network.capture.clone(),
                settings.capture_display,
            )
        });
        self.mirror_bounds = self
            .displays
            .get(settings.mirror_display.saturating_sub(1))
            .map(|display| display.bounds);
        self.active = Some(Active {
            clipboard_session: Arc::new(()),
            settings,
            network,
            engine,
            _capture: capture,
            _screen: screen,
            _playback: playback,
            media,
        });
        Ok(())
    }

    fn save(&mut self) -> Result<()> {
        config::save(&self.directory.join("settings.json"), &self.settings)?;
        self.configure_discovery();
        Ok(())
    }

    fn configure_discovery(&mut self) {
        self.radar_selection = None;
        self.review_device = None;
        if !self.settings.discovery {
            self.discovery = None;
            return;
        }
        let result = if let Some(discovery) = &mut self.discovery {
            discovery.announce(&self.settings)
        } else {
            crate::discovery::Discovery::start(&self.settings, &self.identity.pin)
                .map(|service| self.discovery = Some(service))
        };
        if let Err(error) = result {
            self.discovery = None;
            self.report(format!("附近设备发现不可用，可手动连接：{error:#}"));
        }
    }

    fn stop(&mut self) {
        self.active = None;
        self.connected.clear();
        self.input_connected.clear();
        self.mirror_target = None;
        self.mirror_texture = None;
    }

    fn mirror(&mut self, target: Option<String>) {
        if self.mirror_target == target {
            return;
        }
        self.mirror_target = target.clone();
        self.mirror_texture = None;
        self.mirror_time = Instant::now();
        if let Some(active) = &self.active {
            active.network.select_screen(target);
        }
    }

    fn tick(&mut self, ctx: &Gui) {
        if let Some(discovery) = &mut self.discovery {
            discovery.poll();
        }
        let mut pending_logs = Vec::new();
        let mut events = Vec::new();
        let mut exited = false;
        let mut engine_failure = None;
        if let Some(active) = &mut self.active {
            pending_logs.extend(active.engine.logs.try_iter().take(256));
            events.extend(active.network.events.try_iter().take(24));
            exited = active.engine.exited();
        }
        for line in pending_logs {
            if line.contains("failed to create event for windows event loop")
                || line.contains("an instance of deskflow core is already running")
            {
                engine_failure = Some(
                    "键鼠引擎无法启动。请确认没有其他 Deskflow 实例或服务占用 Windows 键鼠事件，再重试。",
                );
            } else if line.contains("cannot listen for clients") {
                engine_failure = Some("键鼠端口无法监听。请检查端口或监听地址，再重试。");
            } else if line.contains("FATAL:") && engine_failure.is_none() {
                engine_failure =
                    Some("键鼠引擎启动失败。详细原因见运行日志，请检查配置与系统权限。");
            }
            if let Some(active) = &self.active {
                if active.settings.role == Role::Server {
                    if let Some(name) = deskflow::switch_target(&line) {
                        let target = (active.settings.mirror
                            && name != active.settings.name
                            && active.settings.peers.iter().any(|peer| peer.name == name))
                        .then(|| name.to_owned());
                        self.mirror(target);
                    } else if let Some((_, detail)) = line.split_once("client \"")
                        && let Some((name, rest)) = detail.split_once('"')
                    {
                        if rest.starts_with(" has connected") {
                            self.input_connected.insert(name.to_owned());
                        } else if rest.contains("disconnect")
                            || line.contains("disconnecting client")
                            || line.contains("disconnection of client")
                        {
                            self.input_connected.remove(name);
                            if self.mirror_target.as_deref() == Some(name) {
                                self.mirror(None);
                            }
                        }
                    }
                } else if line.contains("connected to server") {
                    self.input_connected.insert("server".into());
                } else if line.contains("disconnected from server")
                    || line.contains("failed to connect")
                {
                    self.input_connected.remove("server");
                }
            }
            self.log(line);
        }
        if let Some(failure) = engine_failure {
            self.stop();
            self.report(failure);
        } else if exited {
            self.stop();
            self.report("键鼠引擎已退出。请查看运行日志；检查端口占用和系统权限。");
        }
        for event in events {
            if self.active.is_none() {
                break;
            }
            match event {
                Event::Status(status) => self.report(status),
                Event::Connected(name) => {
                    self.connected.insert(name.clone());
                    self.report(format!("{name} 的数据通道已连接"));
                }
                Event::Disconnected(name) => {
                    self.connected.remove(&name);
                    if self.mirror_target.as_deref() == Some(&name) {
                        self.mirror(None);
                    }
                    self.log(format!("{name} 的数据通道已断开"));
                }
                Event::ScreenError(name, error) => {
                    if self.mirror_target.as_deref() == Some(&name) {
                        self.mirror(None);
                    }
                    self.report(format!("{name}：{error}"));
                }
                Event::Clipboard(origin, clip) => {
                    if self.settings.history {
                        self.history.record(origin, clip.clone());
                        self.history_dirty = Some(Instant::now());
                    }
                    if let Some(active) = &self.active
                        && active.settings.clip.apply_remote
                        && let Some(desktop) = &mut self.desktop
                        && let Err(error) =
                            desktop.copy(clip, Some(Arc::downgrade(&active.clipboard_session)))
                    {
                        self.report(format!("无法写入远端剪贴板：{error:#}"));
                    }
                }
            }
        }
        while let Some(outcome) = self
            .desktop
            .as_ref()
            .and_then(|worker| worker.results.try_recv().ok())
        {
            match outcome {
                Outcome::Notice(message) => self.report(message),
                Outcome::Polled(result) => {
                    let Some((history, session)) = self.pending_poll.take() else {
                        continue;
                    };
                    match result {
                        Ok(Some(clip))
                            if clip.kind != ClipKind::Files || self.settings.clip.files =>
                        {
                            if history && self.settings.history {
                                self.history
                                    .record(self.settings.name.clone(), clip.clone());
                                self.history_dirty = Some(Instant::now());
                            }
                            if let Some(active) = &self.active
                                && session.is_some_and(|token| token.strong_count() != 0)
                                && clip.allowed(&self.settings.clip)
                            {
                                active.network.clipboard(clip);
                            }
                        }
                        Err(error) => self.report(format!("未记录或同步剪贴板：{error:#}")),
                        _ => {}
                    }
                }
            }
        }
        if self.pending_poll.is_none() && self.last_clip.elapsed() >= Duration::from_millis(350) {
            self.last_clip = Instant::now();
            let mut policy = self.settings.clip.clone();
            policy.sync &= self.active.is_some();
            let session = self
                .active
                .as_ref()
                .filter(|_| policy.sync)
                .map(|active| Arc::downgrade(&active.clipboard_session));
            if let Some(worker) = &self.desktop
                && worker.poll(policy, self.settings.history)
            {
                self.pending_poll = Some((self.settings.history, session));
            }
        }
        if self
            .history_save
            .as_ref()
            .is_some_and(|job| job.is_finished())
        {
            self.finish_history_save();
        }
        if self
            .history_dirty
            .is_some_and(|time| time.elapsed() >= Duration::from_millis(600))
        {
            self.flush_history();
        }
        while let Ok(status) = self.status_rx.try_recv() {
            self.report(status);
        }
        for event in GlobalHotKeyEvent::receiver().try_iter() {
            if self.clipboard_hotkey == Some(event.id) && event.state == HotKeyState::Pressed {
                self.page = Page::Clipboard;
                self.focus_search = true;
                ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(ViewportCommand::Focus);
            }
        }
        let screen = self
            .active
            .as_ref()
            .and_then(|active| active.media.screen.lock().unwrap().take());
        if let Some((name, image)) = screen
            && self.mirror_target.as_deref() == Some(&name)
            && let Ok(decoded) = clipboard::decode(&image, image::ImageFormat::Jpeg, 1920)
        {
            let color = egui::ColorImage::from_rgba_unmultiplied(
                [decoded.width() as usize, decoded.height() as usize],
                &decoded,
            );
            if let Some(texture) = &mut self.mirror_texture {
                texture.set(color, egui::TextureOptions::LINEAR);
            } else {
                self.mirror_texture =
                    Some(ctx.load_texture("remote-desktop", color, egui::TextureOptions::LINEAR));
            }
            self.mirror_time = Instant::now();
        }
        if self.mirror_target.is_some() && self.mirror_time.elapsed() > Duration::from_secs(6) {
            self.mirror(None);
            self.report("未收到实时桌面画面，已恢复主机显示。");
        }
    }

    fn files_page(&mut self, ui: &mut egui::Ui) {
        use crate::transfer::Command;
        heading(
            ui,
            "文件发送",
            "文件只发往选定电脑，不写入剪贴板。对方确认后开始传输。",
        );
        let Some(active) = &self.active else {
            ui.label("请先启动连接。");
            return;
        };
        let network = &active.network;
        let view = network.files.view();
        let targets = network.file_targets();
        let mut action = None;
        if !view.active {
            if !targets.contains(&self.file_target) {
                self.file_target.clear();
            }
            egui::ComboBox::from_label("接收电脑")
                .selected_text(if self.file_target.is_empty() {
                    "请选择在线电脑"
                } else {
                    &self.file_target
                })
                .show_ui(ui, |ui| {
                    for peer in &targets {
                        ui.selectable_value(&mut self.file_target, peer.clone(), peer);
                    }
                });
            if let Some(path) = ui.input(|input| {
                input
                    .raw
                    .dropped_files
                    .iter()
                    .find_map(|file| file.path.clone())
            }) {
                self.file_source = path.display().to_string();
            }
            ui.label("将文件拖到此页，或输入文件路径");
            ui.text_edit_singleline(&mut self.file_source);
            if ui
                .add_enabled(
                    !self.file_target.is_empty() && !self.file_source.is_empty(),
                    egui::Button::new("请求发送"),
                )
                .clicked()
            {
                action = Some(Command::Send(
                    self.file_target.clone(),
                    self.file_source.clone().into(),
                ));
            }
        } else {
            ui.label(format!(
                "对端：{}　文件：{}　大小：{} 字节",
                view.peer, view.name, view.size
            ));
            if view.pending {
                if !self
                    .folder_offer
                    .as_ref()
                    .is_some_and(|(peer, id)| peer == &view.peer && *id == view.id)
                {
                    self.file_folder = self.settings.default_receive_folder();
                    self.folder_offer = Some((view.peer.clone(), view.id));
                }
                ui.label("本次保存目录（可临时修改，不覆盖同名文件）");
                ui.text_edit_singleline(&mut self.file_folder);
                if ui.button("接收并保存").clicked() {
                    action = Some(Command::Accept(
                        view.peer.clone(),
                        view.id,
                        self.file_folder.clone().into(),
                    ));
                }
            } else {
                ui.add(
                    egui::ProgressBar::new((view.done as f64 / view.size.max(1) as f64) as f32)
                        .show_percentage(),
                );
            }
            if ui
                .button(if view.pending {
                    "拒绝"
                } else {
                    "取消传输"
                })
                .clicked()
            {
                action = Some(Command::Cancel(view.peer.clone(), view.id));
            }
        }
        ui.label(view.status);
        if let Some(action) = action
            && let Err(error) = network.files.submit(action)
        {
            self.report(error.to_string());
        }
    }

    fn flush_history(&mut self) {
        if self.history_save.is_some() {
            self.history_dirty = Some(Instant::now());
            return;
        }
        self.history_dirty = None;
        let snapshot = self.history.clone();
        let path = self.directory.join("clipboard.json");
        match std::thread::Builder::new()
            .name("clipboard-history".into())
            .spawn(move || config::save(&path, &snapshot))
        {
            Ok(job) => self.history_save = Some(job),
            Err(error) => self.report(format!("无法启动剪贴板保存任务：{error}")),
        }
    }

    fn finish_history_save(&mut self) {
        if let Some(job) = self.history_save.take() {
            match job.join() {
                Ok(Ok(())) => {}
                Ok(Err(error)) => self.report(format!("无法保存剪贴板历史：{error:#}")),
                Err(_) => self.report("剪贴板历史保存线程异常退出"),
            }
        }
    }

    fn fullscreen(&mut self, ctx: &Gui) {
        let id = ViewportId::from_hash_of("eryflow-client-desktop");
        let (Some(texture), Some(target)) = (&self.mirror_texture, &self.mirror_target) else {
            return;
        };
        let mut builder = ViewportBuilder::default()
            .with_title(format!("EryFlow · {target}"))
            .with_decorations(false)
            .with_resizable(false)
            .with_active(false)
            .with_taskbar(false)
            .with_window_level(WindowLevel::AlwaysOnTop)
            .with_mouse_passthrough(true);
        if let Some(bounds) = self.mirror_bounds {
            builder = builder
                .with_position(bounds.min)
                .with_inner_size(bounds.size());
        } else {
            builder = builder.with_fullscreen(true);
        }
        let close = ctx.show_viewport_immediate(id, builder, |ctx, class| {
            if class == egui::ViewportClass::Embedded {
                return true;
            }
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.fill(Color32::BLACK))
                .show(ctx, |ui| {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::None);
                    let bounds = ui.max_rect();
                    let size = texture.size_vec2();
                    let scale = (bounds.width() / size.x).min(bounds.height() / size.y);
                    ui.painter().image(
                        texture.id(),
                        egui::Rect::from_center_size(bounds.center(), size * scale),
                        egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                });
            ctx.input(|input| input.viewport().close_requested())
        });
        if close {
            self.mirror(None);
        }
    }

    fn nearby_devices(&mut self, ui: &mut egui::Ui) {
        ui.group(|ui| {
            ui.strong("附近的 EryFlow 设备");
            let Some(discovery) = &self.discovery else {
                ui.weak("自动发现未启用或不可用，可在设置中启用或手动配对。");
                return;
            };
            if self
                .radar_selection
                .as_ref()
                .is_some_and(|key| !discovery.devices.contains_key(key))
            {
                self.radar_selection = None;
                self.review_device = None;
            }
            let old_selection = self.radar_selection.clone();
            discovery_radar(ui, &discovery.devices, &mut self.radar_selection);
            if !discovery.devices.is_empty() {
                egui::ComboBox::from_label("设备列表")
                    .selected_text(
                        self.radar_selection
                            .as_ref()
                            .and_then(|key| discovery.devices.get(key))
                            .map_or("点击光点或选择设备", |device| device.name.as_str()),
                    )
                    .show_ui(ui, |ui| {
                        for (key, device) in &discovery.devices {
                            ui.selectable_value(
                                &mut self.radar_selection,
                                Some(key.clone()),
                                format!("{} · {}", device.name, device.addresses[0]),
                            );
                        }
                    });
            }
            if self.radar_selection != old_selection {
                self.review_device = None;
            }
            if discovery.devices.is_empty() {
                ui.weak("正在查找同一局域网内的设备… 也可以手动配对。");
            }
            if let Some(device) = self
                .radar_selection
                .as_ref()
                .and_then(|key| discovery.devices.get(key))
            {
                let is_server = device.role == Role::Server;
                ui.label(format!(
                    "{} · {}",
                    device.name,
                    if is_server { "主机" } else { "客户端" }
                ));
                for ip in &device.addresses {
                    ui.horizontal(|ui| {
                        ui.monospace(format!("{ip}:{}", device.data_port));
                        let paired = if is_server {
                            config::normalize_pin(&self.settings.server_fingerprint).as_ref()
                                == Some(&device.pin)
                        } else {
                            self.settings.peers.iter().any(|peer| {
                                config::normalize_pin(&peer.fingerprint).as_ref()
                                    == Some(&device.pin)
                            })
                        };
                        if ui
                            .add_enabled(
                                self.active.is_none()
                                    && device.role != self.settings.role
                                    && (is_server || !paired),
                                egui::Button::new(if paired {
                                    if is_server {
                                        "使用此地址"
                                    } else {
                                        "已添加"
                                    }
                                } else {
                                    "核对指纹"
                                }),
                            )
                            .clicked()
                        {
                            self.review_device = Some((device.clone(), *ip));
                        }
                    });
                }
            }
        });
        let Some((device, addr)) = self.review_device.clone() else {
            return;
        };
        if self.active.is_some() || self.settings.role == device.role {
            self.review_device = None;
            return;
        }
        ui.group(|ui| {
            ui.strong(format!("核对 {} 的 SHA-256 指纹", device.name));
            ui.monospace(&device.pin);
            ui.label("请与对方电脑上复制的完整指纹逐字核对。发现广播本身不能证明设备身份。");
            if device.role == Role::Server
                && !self.settings.server_fingerprint.is_empty()
                && config::normalize_pin(&self.settings.server_fingerprint).as_ref()
                    != Some(&device.pin)
            {
                ui.label("注意：确认将替换原主机指纹。");
            }
            if ui.button("已核对，使用此设备").clicked() {
                if device.role == Role::Server {
                    self.settings.host = addr.to_string();
                    self.settings.input_port = device.input_port;
                    self.settings.data_port = device.data_port;
                    self.settings.server_fingerprint = device.pin;
                    self.settings.follow_discovered_host = true;
                    self.report("主机配置已填入。请在主机添加本机，再启动连接。");
                } else if self.settings.peers.len() < 12
                    && !self.settings.name.eq_ignore_ascii_case(&device.name)
                    && !self.settings.peers.iter().any(|peer| {
                        peer.name.eq_ignore_ascii_case(&device.name)
                            || config::normalize_pin(&peer.fingerprint).as_ref()
                                == Some(&device.pin)
                    })
                {
                    let (x, y) = self.settings.next_position();
                    self.settings.peers.push(Peer {
                        name: device.name,
                        fingerprint: device.pin,
                        x,
                        y,
                    });
                    self.report("已添加客户端。可调整屏幕位置，再启动连接。");
                } else {
                    self.report("无法添加：设备名或指纹重复，或已达到设备数量上限。");
                }
                self.review_device = None;
            }
            if ui.button("取消").clicked() {
                self.review_device = None;
            }
        });
    }

    fn devices(&mut self, ui: &mut egui::Ui) {
        heading(ui, "设备与布局", "排列设备，然后把鼠标移到相邻屏幕边缘。");
        ui.group(|ui| {
            ui.horizontal(|ui| {
                ui.strong("本机局域网 IPv4");
                if ui.small_button("刷新").clicked() {
                    self.lan_addresses = lan_addresses();
                }
            });
            match &self.lan_addresses {
                Ok(addresses) if addresses.is_empty() => {
                    ui.label("未找到可用的 IPv4，请连接 Wi-Fi 或有线网络后刷新。");
                }
                Err(error) => {
                    ui.label(format!("无法读取网卡地址：{error}"));
                }
                Ok(addresses) => {
                    for (interface, ip) in addresses {
                        ui.horizontal(|ui| {
                            ui.monospace(ip.to_string());
                            if ui.small_button("复制").clicked() {
                                ui.ctx().copy_text(ip.to_string());
                            }
                            ui.weak(interface);
                        });
                    }
                    ui.weak("配对时，在客户端填写与它处于同一局域网的主机地址。");
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("本机指纹");
            ui.label(
                RichText::new(format!(
                    "{}…{}",
                    &self.identity.pin[..12],
                    &self.identity.pin[52..]
                ))
                .monospace(),
            );
            if ui.button("复制完整指纹").clicked() {
                ui.ctx().copy_text(self.identity.pin.clone());
                self.note = "已复制本机 SHA-256 指纹".into();
            }
        });
        self.nearby_devices(ui);
        ui.add_space(10.0);
        if self.settings.role == Role::Client {
            ui.label(format!(
                "键鼠：{}　　数据：{}",
                if self.input_connected.is_empty() {
                    "未连接"
                } else {
                    "已连接"
                },
                if self.connected.is_empty() {
                    "未连接"
                } else {
                    "已连接"
                }
            ));
            ui.label("在主机添加此客户端的设备名和指纹；在设置中填写主机地址和指纹。");
            return;
        }
        self.layout_diagram(ui);
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.strong("已配对的客户端");
            if ui
                .add_enabled(
                    self.active.is_none() && self.settings.peers.len() < 12,
                    egui::Button::new("＋ 添加设备"),
                )
                .clicked()
            {
                let (column, row) = self.settings.next_position();
                self.settings.peers.push(Peer {
                    x: column,
                    y: row,
                    ..Default::default()
                });
            }
        });
        if self.settings.peers.is_empty() {
            ui.label("还没有客户端。两台电脑都打开 EryFlow，交换各自的指纹后配对。");
        }
        let mut remove = None;
        for (index, peer) in self.settings.peers.iter_mut().enumerate() {
            ui.group(|ui| {
                ui.horizontal(|ui| {
                    ui.label("设备名");
                    ui.add_enabled(
                        self.active.is_none(),
                        egui::TextEdit::singleline(&mut peer.name).desired_width(125.0),
                    );
                    ui.label("列 / 行");
                    ui.add_enabled(
                        self.active.is_none(),
                        egui::DragValue::new(&mut peer.x).range(-12..=12),
                    );
                    ui.add_enabled(
                        self.active.is_none(),
                        egui::DragValue::new(&mut peer.y).range(-12..=12),
                    );
                    if ui
                        .add_enabled(self.active.is_none(), egui::Button::new("移除"))
                        .clicked()
                    {
                        remove = Some(index);
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("指纹");
                    ui.add_enabled(
                        self.active.is_none(),
                        egui::TextEdit::singleline(&mut peer.fingerprint)
                            .desired_width(370.0)
                            .hint_text("粘贴客户端的 SHA-256 指纹"),
                    );
                });
                let input = self.input_connected.contains(&peer.name);
                let data = self.connected.contains(&peer.name);
                ui.label(format!(
                    "键鼠：{}　　数据：{}",
                    if input { "已连接" } else { "未连接" },
                    if data { "已连接" } else { "未连接" }
                ));
            });
        }
        if let Some(index) = remove {
            self.settings.peers.remove(index);
        }
    }

    fn layout_diagram(&self, ui: &mut egui::Ui) {
        let mut nodes = vec![(self.settings.name.as_str(), 0.0, 0.0, true)];
        nodes.extend(self.settings.peers.iter().map(|peer| {
            (
                if peer.name.is_empty() {
                    "新设备"
                } else {
                    &peer.name
                },
                f32::from(peer.x),
                f32::from(peer.y),
                false,
            )
        }));
        let (rect, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), 172.0), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 12.0, Color32::from_rgb(15, 24, 37));
        let (min_x, max_x, min_y, max_y) = nodes.iter().fold(
            (0.0f32, 0.0f32, 0.0f32, 0.0f32),
            |(min_x, max_x, min_y, max_y), (_, column, row, _)| {
                (
                    min_x.min(*column),
                    max_x.max(*column),
                    min_y.min(*row),
                    max_y.max(*row),
                )
            },
        );
        let width = (rect.width() - 20.0) / (max_x - min_x + 1.0);
        let height = (rect.height() - 20.0) / (max_y - min_y + 1.0);
        let tile = vec2(width.min(125.0), height.min(64.0));
        let middle = rect.center();
        for (name, column, row, host) in nodes {
            let center = middle
                + vec2(
                    (column - (max_x + min_x) * 0.5) * tile.x,
                    (row - (max_y + min_y) * 0.5) * tile.y,
                );
            let screen = egui::Rect::from_center_size(center, tile - vec2(6.0, 6.0));
            painter.rect_filled(
                screen,
                7.0,
                if host {
                    Color32::from_rgb(17, 89, 116)
                } else {
                    Color32::from_rgb(38, 51, 73)
                },
            );
            if tile.x > 42.0 && tile.y > 27.0 {
                let label: String = name.chars().take((tile.x / 10.0) as usize).collect();
                painter.text(
                    center,
                    egui::Align2::CENTER_CENTER,
                    label,
                    egui::FontId::proportional(14.0),
                    Color32::WHITE,
                );
            }
        }
    }

    fn settings_page(&mut self, ui: &mut egui::Ui) {
        heading(ui, "设置", "屏幕、音频和剪贴板权限按本机分别设置。");
        if self.active.is_some() {
            ui.label("运行中。停止连接后可修改设置。");
        }
        ui.add_enabled_ui(self.active.is_none(), |ui| {
            ui.group(|ui| {
                ui.strong("连接模式");
                ui.checkbox(
                    &mut self.settings.discovery,
                    "局域网自动发现（公布本机并查找附近设备）",
                );
                if self.settings.role == Role::Client {
                    ui.checkbox(
                        &mut self.settings.follow_discovered_host,
                        "启动连接时按已配对指纹更新主机地址和端口",
                    );
                }
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.settings.role, Role::Server, "主机 / Server");
                    ui.selectable_value(&mut self.settings.role, Role::Client, "客户端 / Client");
                });
                egui::Grid::new("network-settings")
                    .num_columns(2)
                    .spacing([14.0, 7.0])
                    .show(ui, |ui| {
                        field(ui, "设备名称", &mut self.settings.name, "例如 main-pc");
                        if self.settings.role == Role::Server {
                            field(ui, "监听 IPv4", &mut self.settings.bind, "0.0.0.0");
                        } else {
                            field(ui, "主机地址", &mut self.settings.host, "例如 192.168.1.10");
                            field(
                                ui,
                                "主机指纹",
                                &mut self.settings.server_fingerprint,
                                "粘贴主机的 SHA-256 指纹",
                            );
                        }
                        ui.label("键鼠端口");
                        ui.add(
                            egui::DragValue::new(&mut self.settings.input_port).range(1024..=65535),
                        );
                        ui.end_row();
                        ui.label("数据端口");
                        ui.add(
                            egui::DragValue::new(&mut self.settings.data_port).range(1024..=65535),
                        );
                        ui.end_row();
                    });
            });
            ui.group(|ui| {
                ui.strong("实时桌面与音频");
                if self.settings.role == Role::Server {
                    ui.checkbox(
                        &mut self.settings.mirror,
                        "切到客户端时，在主机显示器全屏显示它的实时桌面",
                    );
                    display_selector(
                        ui,
                        "主机显示器",
                        &mut self.settings.mirror_display,
                        &self.displays,
                    );
                    ui.checkbox(&mut self.settings.audio, "在主机播放客户端系统音频");
                    ui.add(
                        egui::Slider::new(&mut self.settings.volume, 0.0..=1.0)
                            .text("远程音量")
                            .fixed_decimals(2),
                    );
                    ui.label("切回主机恢复本机桌面。可用 Ctrl + Alt + F12 返回主机。");
                } else {
                    ui.checkbox(
                        &mut self.settings.share_screen,
                        "允许主机在切到本机时显示本机桌面",
                    );
                    display_selector(
                        ui,
                        "共享显示器",
                        &mut self.settings.capture_display,
                        &self.displays,
                    );
                    ui.checkbox(&mut self.settings.audio, "将本机系统音频发送给主机");
                    #[cfg(target_os = "macos")]
                    ui.label("在「隐私与安全性」中允许屏幕与系统音频录制后重启应用。");
                }
                if ui.small_button("刷新显示器列表").clicked() {
                    self.displays = displays();
                }
            });
            ui.group(|ui| {
                ui.strong("剪贴板");
                ui.checkbox(&mut self.settings.history, "记录本地与收到的剪贴板历史");
                ui.checkbox(
                    &mut self.settings.clip.files,
                    "允许记录和同步文件（含视频）",
                );
                ui.checkbox(&mut self.settings.clip.sync, "参与局域网剪贴板同步");
                ui.add_enabled_ui(self.settings.clip.sync, |ui| {
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut self.settings.clip.text, "纯文本");
                        ui.checkbox(&mut self.settings.clip.html, "HTML");
                        ui.checkbox(&mut self.settings.clip.image, "图片");
                    });
                    ui.add(
                        egui::DragValue::new(&mut self.settings.clip.max_kib)
                            .range(1..=8192)
                            .prefix("最大 ")
                            .suffix(" KiB / 条"),
                    );
                    ui.checkbox(
                        &mut self.settings.clip.apply_remote,
                        "自动写入系统剪贴板（否则仅加入本地历史）",
                    );
                });
                ui.label(
                    "文件按内容复制，不含文件夹。每条文件记录最多 8 MiB，同步还受各端大小限制。",
                );
            });
            ui.group(|ui| {
                ui.strong("文件接收");
                ui.label("本机默认保存目录（已有文件夹的绝对路径）");
                ui.add(
                    egui::TextEdit::singleline(&mut self.settings.receive_folder)
                        .desired_width(420.0)
                        .hint_text("留空使用系统下载目录"),
                );
            });
            if ui.button("保存设置").clicked() {
                let folder = std::path::Path::new(&self.settings.receive_folder);
                if !self.settings.receive_folder.is_empty()
                    && !(folder.is_absolute() && folder.is_dir())
                {
                    self.report(
                        "默认保存目录无效，请填写已有文件夹的绝对路径，或留空使用系统下载目录。",
                    );
                    return;
                }
                match self.save() {
                    Ok(()) => self.report("设置已保存"),
                    Err(error) => self.report(format!("无法保存设置：{error:#}")),
                }
            }
        });
    }

    fn clipboard_page(&mut self, ui: &mut egui::Ui) {
        heading(
            ui,
            "剪贴板历史",
            "搜索、置顶，或双击条目复制；Ctrl + Shift + V 打开历史。",
        );
        ui.horizontal(|ui| {
            let search = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .desired_width(310.0)
                    .hint_text("搜索内容、类型或设备"),
            );
            if self.focus_search {
                search.request_focus();
                self.focus_search = false;
            }
            if search.changed() {
                self.selected = 0;
            }
            if ui
                .button(if self.clear_history {
                    "确认清空"
                } else {
                    "清空历史"
                })
                .clicked()
            {
                if self.clear_history {
                    self.history.entries.clear();
                    if let Some((history, _)) = &mut self.pending_poll {
                        *history = false;
                    }
                    self.flush_history();
                    self.clear_history = false;
                } else {
                    self.clear_history = true;
                }
            }
            if self.clear_history && ui.small_button("取消").clicked() {
                self.clear_history = false;
            }
        });
        let query = self.query.trim().to_lowercase();
        let mut indices: Vec<_> =
            self.history
                .entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| {
                    query.is_empty()
                        || kind(entry.clip.kind).to_lowercase().contains(&query)
                        || entry.origin.to_lowercase().contains(&query)
                        || match entry.clip.kind {
                            ClipKind::Text | ClipKind::Html => {
                                String::from_utf8_lossy(&entry.clip.data)
                                    .to_lowercase()
                                    .contains(&query)
                            }
                            ClipKind::Files => crate::file_clip::entries(&entry.clip.data)
                                .is_ok_and(|files| {
                                    files
                                        .iter()
                                        .any(|(name, _)| name.to_lowercase().contains(&query))
                                }),
                            ClipKind::Image => false,
                        }
                })
                .map(|(index, _)| index)
                .collect();
        indices.sort_by_key(|index| !self.history.entries[*index].pinned);
        if indices.is_empty() {
            ui.add_space(15.0);
            ui.label("没有匹配的剪贴板记录。");
            return;
        }
        self.selected = self.selected.min(indices.len() - 1);
        if ui.input(|input| input.key_pressed(egui::Key::ArrowDown)) {
            self.selected = (self.selected + 1).min(indices.len() - 1);
        }
        if ui.input(|input| input.key_pressed(egui::Key::ArrowUp)) {
            self.selected = self.selected.saturating_sub(1);
        }
        let mut copy = ui
            .input(|input| input.key_pressed(egui::Key::Enter))
            .then_some(indices[self.selected]);
        let mut remove = None;
        for (row, index) in indices.into_iter().enumerate() {
            let entry = &mut self.history.entries[index];
            let snippet = match entry.clip.kind {
                ClipKind::Image => "图像数据 (PNG)".into(),
                ClipKind::Files => crate::file_clip::entries(&entry.clip.data)
                    .map(|files| {
                        let names = files
                            .iter()
                            .take(3)
                            .map(|(name, _)| *name)
                            .collect::<Vec<_>>()
                            .join("、");
                        format!(
                            "{} 个文件：{}",
                            files.len(),
                            names.chars().take(94).collect::<String>()
                        )
                    })
                    .unwrap_or_else(|_| "无效的文件记录".into()),
                ClipKind::Text | ClipKind::Html => String::from_utf8_lossy(&entry.clip.data)
                    .split_whitespace()
                    .flat_map(|word| word.chars().chain([' ']))
                    .take(94)
                    .collect::<String>(),
            };
            ui.group(|ui| {
                ui.horizontal(|ui| {
                    let row_response =
                        ui.selectable_label(row == self.selected, RichText::new(&snippet).strong());
                    if row_response.clicked() {
                        self.selected = row;
                    }
                    if row_response.double_clicked() || ui.small_button("复制").clicked() {
                        copy = Some(index);
                    }
                    if ui
                        .small_button(if entry.pinned {
                            "取消置顶"
                        } else {
                            "置顶"
                        })
                        .clicked()
                    {
                        entry.pinned = !entry.pinned;
                        self.history_dirty = Some(Instant::now());
                    }
                    if ui.small_button("删除").clicked() {
                        remove = Some(index);
                    }
                });
                ui.label(
                    RichText::new(format!(
                        "{}   ·   {}   ·   {:.1} KiB   ·   {}",
                        kind(entry.clip.kind),
                        entry.origin,
                        entry.clip.data.len() as f64 / 1024.0,
                        age(entry.timestamp)
                    ))
                    .weak(),
                );
            });
        }
        if let Some(index) = copy
            && let Some(desktop) = &mut self.desktop
        {
            match desktop.copy(self.history.entries[index].clip.clone(), None) {
                Ok(()) => self.report("正在复制到系统剪贴板…"),
                Err(error) => self.report(format!("复制失败：{error:#}")),
            }
        }
        if let Some(index) = remove {
            self.history.entries.remove(index);
            self.history_dirty = Some(Instant::now());
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.stop();
        self.finish_history_save();
        if self.history_dirty.is_some() {
            self.flush_history();
            self.finish_history_save();
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &Gui, _: &mut eframe::Frame) {
        self.tick(ctx);
        egui::SidePanel::left("navigation")
            .exact_width(195.0)
            .resizable(false)
            .frame(
                egui::Frame::NONE
                    .fill(Color32::from_rgb(14, 23, 37))
                    .inner_margin(egui::Margin::same(18)),
            )
            .show(ctx, |ui| {
                ui.add_space(12.0);
                ui.label(RichText::new("EryFlow").size(32.0).strong().color(ACCENT));
                ui.label(RichText::new("跨设备桌面").weak());
                ui.add_space(32.0);
                for (page, name) in [
                    (Page::Devices, "设备与布局"),
                    (Page::Settings, "设置"),
                    (Page::Clipboard, "剪贴板历史"),
                    (
                        Page::Files,
                        if self
                            .active
                            .as_ref()
                            .is_some_and(|active| active.network.files.view().pending)
                        {
                            "文件发送 · 待接收"
                        } else {
                            "文件发送"
                        },
                    ),
                    (Page::Logs, "运行日志"),
                ] {
                    if ui
                        .add_sized(
                            [153.0, 35.0],
                            egui::Button::new(name).selected(self.page == page),
                        )
                        .clicked()
                    {
                        self.page = page;
                    }
                    ui.add_space(4.0);
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    ui.label(RichText::new("局域网 · 指纹配对").weak());
                    ui.label(
                        RichText::new(if self.active.is_some() {
                            "●  运行中"
                        } else {
                            "○  已停止"
                        })
                        .color(if self.active.is_some() {
                            Color32::LIGHT_GREEN
                        } else {
                            MUTED
                        }),
                    );
                });
            });
        egui::TopBottomPanel::top("header")
            .frame(
                egui::Frame::NONE
                    .fill(Color32::from_rgb(22, 32, 48))
                    .inner_margin(egui::Margin::symmetric(20, 12)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.strong(if self.settings.role == Role::Server {
                        "当前角色：主机"
                    } else {
                        "当前角色：客户端"
                    });
                    ui.label(&self.settings.name);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.active.is_some() {
                            if ui.button("停止连接").clicked() {
                                self.stop();
                                self.report("已停止连接");
                            }
                        } else if ui
                            .add(
                                egui::Button::new(RichText::new("启动连接").color(Color32::WHITE))
                                    .fill(ACCENT_FILL),
                            )
                            .clicked()
                        {
                            self.note.clear();
                            if let Err(error) = self.start() {
                                self.report(format!("无法启动：{error:#}"));
                            }
                        }
                    });
                });
            });
        if !self.note.is_empty() {
            egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
                ui.add_space(4.0);
                ui.label(&self.note);
                ui.add_space(4.0);
            });
        }
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(SURFACE)
                    .inner_margin(egui::Margin::same(22)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.page {
                        Page::Devices => self.devices(ui),
                        Page::Files => self.files_page(ui),
                        Page::Settings => self.settings_page(ui),
                        Page::Clipboard => self.clipboard_page(ui),
                        Page::Logs => {
                            heading(ui, "运行日志", "查看连接、权限、配对与端口问题。");
                            if ui.button("清空显示").clicked() {
                                self.logs.clear();
                            }
                            for message in self.logs.iter().rev() {
                                ui.label(RichText::new(message).monospace());
                            }
                        }
                    });
            });
        self.fullscreen(ctx);
        ctx.request_repaint_after(if self.mirror_target.is_some() {
            Duration::from_millis(30)
        } else if self.active.is_some() {
            Duration::from_millis(80)
        } else {
            Duration::from_millis(200)
        });
    }
}

fn discovery_radar(
    ui: &mut egui::Ui,
    devices: &std::collections::BTreeMap<String, crate::discovery::Device>,
    selection: &mut Option<String>,
) {
    use std::f32::consts::TAU;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 206.0), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let painter = ui.painter_at(rect);
    let center = rect.center();
    let radius = (rect.width() * 0.46).min(92.0);
    let sweep = (ui.input(|input| input.time) % 6.0) as f32 * TAU / 6.0;
    let grid = Color32::from_rgb(32, 77, 78);
    painter.rect_filled(rect, 8.0, Color32::from_rgb(9, 25, 33));
    for scale in [0.32, 0.65, 1.0] {
        painter.circle_stroke(center, radius * scale, (1.0, grid));
    }
    for tick in 0..32 {
        let unit = Vec2::angled(TAU * tick as f32 / 32.0);
        let inner = if tick % 8 == 0 { 0.1 } else { 0.97 };
        painter.line_segment(
            [center + unit * radius * inner, center + unit * radius],
            (1.0, grid),
        );
    }
    for step in 0..16 {
        let angle = sweep - step as f32 * 0.035;
        painter.add(egui::Shape::convex_polygon(
            vec![
                center,
                center + Vec2::angled(angle) * radius,
                center + Vec2::angled(angle - 0.035) * radius,
            ],
            Color32::from_rgba_unmultiplied(53, 216, 185, 32 - step * 2),
            egui::Stroke::NONE,
        ));
    }
    painter.line_segment(
        [center, center + Vec2::angled(sweep) * radius],
        (1.5, ACCENT),
    );
    painter.circle_filled(center, 4.0, ACCENT);
    painter.text(
        center + vec2(0.0, 8.0),
        egui::Align2::CENTER_TOP,
        "本机",
        egui::FontId::proportional(12.0),
        ACCENT,
    );
    painter.text(
        rect.left_top() + vec2(10.0, 8.0),
        egui::Align2::LEFT_TOP,
        format!("扫描中 · {} 台", devices.len()),
        egui::FontId::proportional(12.0),
        MUTED,
    );
    for (index, (key, device)) in devices.iter().enumerate() {
        let angle = index as f32 * 2.39996 - 0.8;
        let point = center + Vec2::angled(angle) * radius * (0.52 + (index % 3) as f32 * 0.16);
        let color = if device.role == Role::Server {
            ACCENT
        } else {
            Color32::from_rgb(122, 185, 255)
        };
        let response = ui
            .interact(
                egui::Rect::from_center_size(point, vec2(22.0, 22.0)),
                ui.id().with(("radar-node", key)),
                egui::Sense::click(),
            )
            .on_hover_text(&device.name);
        if response.clicked() {
            *selection = Some(key.clone());
        }
        let selected = selection.as_ref() == Some(key);
        let glow = 1.0 - (sweep - angle).rem_euclid(TAU) / TAU;
        painter.circle_filled(point, 6.0 + glow * 3.0, color.gamma_multiply(0.18));
        painter.circle_filled(point, 3.5, color);
        if selected || response.hovered() || response.has_focus() {
            painter.circle_stroke(point, 10.0, (1.5, color));
        }
    }
    ui.ctx().request_repaint_after(Duration::from_millis(50));
}

fn lan_addresses() -> std::io::Result<Vec<(String, std::net::Ipv4Addr)>> {
    let mut addresses: Vec<_> = if_addrs::get_if_addrs()?
        .into_iter()
        .filter_map(|interface| {
            let std::net::IpAddr::V4(ip) = interface.ip() else {
                return None;
            };
            (!ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast())
                .then_some((interface.name, ip))
        })
        .collect();
    addresses.sort_by_key(|(_, ip)| (!ip.is_private(), ip.is_link_local(), *ip));
    addresses.dedup_by_key(|(_, ip)| *ip);
    Ok(addresses)
}

fn heading(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.heading(RichText::new(title).size(26.0));
    ui.label(RichText::new(subtitle).weak());
    ui.add_space(14.0);
}
fn field(ui: &mut egui::Ui, title: &str, value: &mut String, hint: &str) {
    ui.label(title);
    ui.add(
        egui::TextEdit::singleline(value)
            .desired_width(360.0)
            .hint_text(hint),
    );
    ui.end_row();
}
fn kind(kind: ClipKind) -> &'static str {
    match kind {
        ClipKind::Text => "文本",
        ClipKind::Html => "HTML",
        ClipKind::Image => "图片",
        ClipKind::Files => "文件（含视频）",
    }
}
fn age(timestamp: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let seconds = now.saturating_sub(timestamp);
    match seconds {
        0..=59 => "刚刚".into(),
        60..=3599 => format!("{} 分钟前", seconds / 60),
        3600..=86399 => format!("{} 小时前", seconds / 3600),
        _ => format!("{} 天前", seconds / 86400),
    }
}
fn display_selector(ui: &mut egui::Ui, label: &str, selected: &mut usize, displays: &[Display]) {
    ui.horizontal(|ui| {
        ui.label(label);
        egui::ComboBox::from_id_salt(label)
            .selected_text(
                displays
                    .get(selected.saturating_sub(1))
                    .map_or("默认显示器", |display| &display.label),
            )
            .show_ui(ui, |ui| {
                for (index, display) in displays.iter().enumerate() {
                    ui.selectable_value(selected, index + 1, &display.label);
                }
            });
    });
}
fn displays() -> Vec<Display> {
    xcap::Monitor::all()
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        .filter_map(|(index, monitor)| {
            #[cfg(target_os = "macos")]
            let scale = 1.0;
            #[cfg(not(target_os = "macos"))]
            let scale = monitor.scale_factor().ok()?.max(1.0);
            let width = monitor.width().ok()?;
            let height = monitor.height().ok()?;
            let position = pos2(
                monitor.x().ok()? as f32 / scale,
                monitor.y().ok()? as f32 / scale,
            );
            Some(Display {
                label: format!(
                    "{} · {} · {}×{}",
                    index + 1,
                    monitor.name().unwrap_or_default(),
                    width,
                    height
                ),
                bounds: egui::Rect::from_min_size(
                    position,
                    Vec2::new(width as f32 / scale, height as f32 / scale),
                ),
            })
        })
        .collect()
}
fn configure_ui(ctx: &Gui) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.send_viewport_cmd(ViewportCommand::SetTheme(egui::SystemTheme::Dark));

    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = SURFACE;
    visuals.window_fill = SURFACE;
    visuals.window_stroke.color = BORDER;
    visuals.text_edit_bg_color = Some(Color32::from_rgb(15, 24, 37));
    visuals.weak_text_color = Some(MUTED);
    visuals.hyperlink_color = ACCENT;
    visuals.selection.bg_fill = Color32::from_rgb(23, 79, 90);
    visuals.selection.stroke.color = Color32::from_rgb(181, 243, 235);

    let widgets = &mut visuals.widgets;
    widgets.noninteractive.bg_fill = SURFACE;
    widgets.noninteractive.weak_bg_fill = SURFACE;
    widgets.noninteractive.bg_stroke.color = BORDER;
    widgets.noninteractive.fg_stroke.color = TEXT;
    for (widget, fill, border) in [
        (&mut widgets.inactive, RAISED, BORDER),
        (&mut widgets.hovered, Color32::from_rgb(42, 59, 82), MUTED),
        (&mut widgets.active, ACCENT_FILL, ACCENT),
        (&mut widgets.open, RAISED, BORDER),
    ] {
        widget.bg_fill = fill;
        widget.weak_bg_fill = fill;
        widget.bg_stroke = egui::Stroke::new(1.0_f32, border);
        widget.fg_stroke.color = TEXT;
        widget.corner_radius = egui::CornerRadius::same(6);
    }
    ctx.set_visuals_of(egui::Theme::Dark, visuals);
    ctx.style_mut(|style| {
        style.spacing.item_spacing = vec2(8.0, 7.0);
        style.spacing.button_padding = vec2(10.0, 5.0);
    });
    let mut fonts = egui::FontDefinitions::default();
    #[cfg(windows)]
    let paths = [
        PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:/Windows".into()))
            .join("Fonts/msyh.ttc"),
        PathBuf::from("C:/Windows/Fonts/simhei.ttf"),
    ];
    #[cfg(not(windows))]
    let paths = [
        PathBuf::from("/System/Library/Fonts/PingFang.ttc"),
        PathBuf::from("/System/Library/Fonts/Supplemental/Songti.ttc"),
    ];
    if let Some(font) = paths.iter().find_map(|path| fs::read(path).ok()) {
        fonts.font_data.insert(
            "system-cjk".into(),
            Arc::new(egui::FontData::from_owned(font)),
        );
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts
                .families
                .entry(family)
                .or_default()
                .push("system-cjk".into());
        }
        ctx.set_fonts(fonts);
    }
}
