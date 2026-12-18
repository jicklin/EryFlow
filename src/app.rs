use crate::{
    audio,
    clipboard::{self, History, Outcome, Worker},
    config::{self, Peer, Role, Settings},
    deskflow::{self, Engine},
    dev_clipboard,
    favorites::Favorites,
    identity::Identity,
    network::{Event, Media, Network},
    remote_session::{RemotePhase, RemoteToken},
    remote_view::{self, ShareAction, Viewer},
    screen::ScreenCapture,
    wire::ClipKind,
};
use anyhow::{Context, Result};
use eframe::egui::{
    self, Color32, Context as Gui, RichText, Vec2, ViewportBuilder, ViewportCommand, ViewportId,
    WindowLevel, pos2, vec2,
};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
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

#[cfg(any(windows, target_os = "macos"))]
unsafe extern "C" {
    fn ery_locator_start() -> std::ffi::c_int;
    fn ery_locator_stop();
}

pub fn run() -> Result<()> {
    #[cfg(windows)]
    let selected_file = crate::shell_send::selected_file()?;
    let directory = config::data_dir()?;
    fs::create_dir_all(&directory)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("app.lock"))?;
    if let Err(error) = fs2::FileExt::try_lock_exclusive(&lock) {
        #[cfg(windows)]
        if error.raw_os_error() == fs2::lock_contended_error().raw_os_error()
            && crate::tray::activate_instance(&directory, selected_file.as_deref())?
        {
            return Ok(());
        }
        return Err(error).context("无法锁定数据目录，EryFlow 可能已在运行");
    }
    let identity = Identity::load(&directory)?;
    let (mut settings, settings_error) =
        match config::load_settings(&directory.join("settings.json")) {
            Ok(settings) => (settings, None),
            Err(error) => (
                Settings::default(),
                Some(format!("读取设置失败，未覆盖原文件：{error:#}")),
            ),
        };
    let (mut history, history_error) =
        match config::load_streamed::<History>(&directory.join("clipboard.json")) {
            Ok(history) => (history, None),
            Err(error) => (
                History::default(),
                Some(format!("读取剪贴板历史失败：{error:#}")),
            ),
        };
    history.entries.retain(|entry| entry.clip.valid());
    settings.history_limit = settings.history_limit.clamp(1, config::HISTORY_LIMIT_MAX);
    settings.history_capacity_mib = settings
        .history_capacity_mib
        .clamp(1, config::HISTORY_CAPACITY_MIB_MAX);
    let trimmed = history.trim(settings.history_limit, settings.history_capacity_bytes());
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("EryFlow")
            .with_icon(crate::icon::window())
            .with_inner_size([1060.0, 735.0])
            .with_min_inner_size([770.0, 560.0]),
        ..Default::default()
    };
    #[cfg(not(windows))]
    let run_native = eframe::run_native;
    #[cfg(windows)]
    let run_native = crate::windows_loop::run_native;
    run_native(
        "EryFlow",
        options,
        Box::new(move |creation| {
            configure_ui(&creation.egui_ctx);
            #[cfg(windows)]
            crate::tray::mark_instance(creation, &directory)?;
            let mut app = App::new(
                directory,
                lock,
                settings,
                identity,
                history,
                &creation.egui_ctx,
            );
            #[cfg(any(windows, target_os = "macos"))]
            app.update_pet_overlay();
            #[cfg(any(windows, target_os = "macos"))]
            match crate::tray::Tray::new(creation) {
                Ok(tray) => app.tray = Some(tray),
                Err(error) => app.report(format!("无法显示托盘图标：{error:#}")),
            }
            if trimmed {
                app.history_dirty = Some(Instant::now());
            }
            if let Some(error) = settings_error {
                app.report(error);
            }
            if let Some(error) = history_error {
                app.report(error);
            }
            #[cfg(windows)]
            if let Some(path) = selected_file {
                app.open_file_send(path);
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|error| anyhow::anyhow!("应用无法启动：{error}"))
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Page {
    Files,
    Devices,
    Remote,
    Inbox,
    Settings,
    Clipboard,
    Logs,
}

pub(crate) fn inbox_label(count: usize) -> String {
    if count == 0 {
        "设备收件箱".into()
    } else {
        format!("设备收件箱（{count}）")
    }
}

struct Active {
    clipboard_session: Arc<()>,
    settings: Settings,
    network: Network,
    engine: Option<Engine>,
    _screen: Option<ScreenCapture>,
    playback: Option<audio::PlaybackRecovery>,
    media: Arc<Media>,
}

#[cfg(any(windows, target_os = "macos"))]
struct FilePicker {
    pending: std::pin::Pin<Box<dyn Future<Output = Option<rfd::FileHandle>>>>,
    destination: PickerDestination,
}

#[cfg(any(windows, target_os = "macos"))]
enum PickerDestination {
    Source { peer: String, previous: String },
    Folder { peer: String, id: u64 },
}

struct App {
    clipboard_previews: crate::clip_preview::Previews,
    #[cfg(any(windows, target_os = "macos"))]
    pet: crate::pet::Pet,
    #[cfg(any(windows, target_os = "macos"))]
    pet_todo: crate::pet_todo::Panel,
    #[cfg(any(windows, target_os = "macos"))]
    pet_news: crate::pet_news::Panel,
    #[cfg(any(windows, target_os = "macos"))]
    pet_home_preview: Option<((config::PetHome, config::PetSkin), egui::TextureHandle)>,
    pair_inbox: VecDeque<crate::network::PairRequest>,
    pair_result: Option<(String, String, mpsc::Receiver<Result<()>>)>,
    audio_outputs: Vec<String>,
    audio_capture: Option<audio::Capture>,
    #[cfg(any(windows, target_os = "macos"))]
    tray: Option<crate::tray::Tray>,
    #[cfg(any(windows, target_os = "macos"))]
    port_lookup: crate::port_lookup::Window,
    applied_history_limit: usize,
    applied_history_capacity: Option<usize>,
    file_records: Vec<crate::transfer::Record>,
    file_filter: Option<bool>,
    confirm_clear_files: bool,
    radar_selection: Option<String>,
    discovery: Option<crate::discovery::Discovery>,
    review_device: Option<(crate::discovery::Device, std::net::Ipv4Addr)>,
    lan_addresses: std::io::Result<Vec<(String, std::net::Ipv4Addr)>>,
    file_target: String,
    file_source: String,
    file_folder: String,
    #[cfg(any(windows, target_os = "macos"))]
    file_picker: Option<FilePicker>,
    folder_offer: Option<(String, u64)>,
    _lock: File,
    directory: PathBuf,
    settings: Settings,
    identity: Identity,
    history: History,
    favorites: Option<Favorites>,
    clip_tab: ClipTab,
    dev_clipboard: dev_clipboard::Panel,
    favorite_query: String,
    favorite_draft: Option<FavoriteDraft>,
    delete_favorite: Option<usize>,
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
    remote_viewer: Viewer,
    remote_capture: Option<(RemoteToken, ScreenCapture)>,
    remote_permission_error: Option<(RemoteToken, String)>,
    remote_grant: Option<(String, String)>,
    query: String,
    logs: VecDeque<String>,
    note: String,
    status_tx: mpsc::Sender<String>,
    status_rx: mpsc::Receiver<String>,
    _hotkeys: Option<GlobalHotKeyManager>,
    clipboard_hotkey: Option<HotKey>,
    shortcut_recording: Option<ShortcutRecording>,
    hotkey_events: mpsc::Receiver<GlobalHotKeyEvent>,
    quick: QuickPanel,
    history_dirty: Option<Instant>,
    last_clip: Instant,
    displays: Vec<Display>,
    selected: usize,
    clear_history: bool,
}

#[derive(Clone)]
struct Display {
    id: u32,
    label: String,
    bounds: egui::Rect,
}

#[derive(Default)]
struct QuickPanel {
    open: bool,
    focus: bool,
    initial_size: Option<Vec2>,
    last_size: Option<Vec2>,
    query: String,
    selected: usize,
    generation: u64,
    copying: bool,
    error: String,
    tab: ClipTab,
    developer: dev_clipboard::Panel,
}

impl QuickPanel {
    const DEFAULT_SIZE: Vec2 = vec2(495.0, 395.0);
    const MIN_SIZE: Vec2 = vec2(330.0, 220.0);

    fn toggle(&mut self) {
        *self = Self {
            open: !self.open,
            focus: true,
            initial_size: self.last_size,
            last_size: self.last_size,
            tab: self.tab,
            generation: self.generation.wrapping_add(1),
            ..Default::default()
        };
    }

    fn remember_size(&mut self, viewport: &egui::ViewportInfo) {
        if viewport.maximized != Some(true)
            && viewport.minimized != Some(true)
            && let Some(bounds) = viewport.inner_rect
        {
            let size = bounds.size();
            if size.is_finite() && size.x > 0.0 && size.y > 0.0 {
                self.last_size = Some(size.max(Self::MIN_SIZE));
            }
        }
    }
}

#[cfg(test)]
mod quick_panel_tests {
    use super::*;

    #[test]
    fn reopening_uses_last_normal_window_size() {
        let mut quick = QuickPanel::default();
        quick.toggle();
        assert_eq!(quick.initial_size, None);
        let resized = vec2(720.0, 520.0);
        let bounds = |size| Some(egui::Rect::from_min_size(pos2(0.0, 0.0), size));
        quick.remember_size(&egui::ViewportInfo {
            inner_rect: bounds(resized),
            ..Default::default()
        });
        assert_eq!(quick.initial_size, None);
        quick.remember_size(&egui::ViewportInfo {
            inner_rect: bounds(vec2(1920.0, 1080.0)),
            maximized: Some(true),
            ..Default::default()
        });
        quick.remember_size(&egui::ViewportInfo {
            inner_rect: bounds(Vec2::ZERO),
            ..Default::default()
        });
        quick.toggle();
        quick.toggle();
        assert!(quick.open);
        assert_eq!(quick.initial_size, Some(resized));
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ClipTab {
    #[default]
    History,
    Favorites,
    Developer,
}

#[derive(Default)]
struct FavoriteDraft {
    editing: Option<usize>,
    name: String,
    text: String,
    error: String,
}

#[derive(Default)]
struct ShortcutRecording {
    candidate: Option<String>,
    error: String,
}

impl App {
    fn new(
        directory: PathBuf,
        lock: File,
        settings: Settings,
        identity: Identity,
        history: History,
        ctx: &Gui,
    ) -> Self {
        let (hotkey_tx, hotkey_events) = mpsc::channel();
        let wake = ctx.clone();
        GlobalHotKeyEvent::set_event_handler(Some(move |event| {
            let _ = hotkey_tx.send(event);
            wake.request_repaint_of(ViewportId::ROOT);
        }));
        let (status_tx, status_rx) = mpsc::channel();
        let loaded_records =
            config::load::<Vec<crate::transfer::Record>>(&directory.join("file-transfers.json"));
        let loaded_favorites = Favorites::load(&directory);
        let mut app = Self {
            clipboard_previews: Default::default(),
            #[cfg(any(windows, target_os = "macos"))]
            pet: crate::pet::Pet::new(&settings, &directory, ctx),
            #[cfg(any(windows, target_os = "macos"))]
            pet_todo: crate::pet_todo::Panel::new(&directory),
            #[cfg(any(windows, target_os = "macos"))]
            pet_news: crate::pet_news::Panel::new(&directory),
            #[cfg(any(windows, target_os = "macos"))]
            pet_home_preview: None,
            pair_inbox: VecDeque::new(),
            pair_result: None,
            audio_outputs: Vec::new(),
            audio_capture: None,
            #[cfg(any(windows, target_os = "macos"))]
            tray: None,
            #[cfg(any(windows, target_os = "macos"))]
            port_lookup: crate::port_lookup::Window::default(),
            applied_history_limit: settings.history_limit,
            applied_history_capacity: settings.history_capacity_bytes(),
            file_records: Vec::new(),
            file_filter: None,
            confirm_clear_files: false,
            radar_selection: None,
            discovery: None,
            review_device: None,
            lan_addresses: lan_addresses(),
            file_target: String::new(),
            file_source: String::new(),
            file_folder: String::new(),
            #[cfg(any(windows, target_os = "macos"))]
            file_picker: None,
            folder_offer: None,
            _lock: lock,
            directory,
            settings,
            identity,
            history,
            favorites: None,
            clip_tab: ClipTab::History,
            dev_clipboard: dev_clipboard::Panel::default(),
            favorite_query: String::new(),
            favorite_draft: None,
            delete_favorite: None,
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
            remote_viewer: Viewer::default(),
            remote_capture: None,
            remote_permission_error: None,
            remote_grant: None,
            query: String::new(),
            logs: VecDeque::new(),
            note: String::new(),
            status_tx,
            status_rx,
            _hotkeys: None,
            clipboard_hotkey: None,
            shortcut_recording: None,
            hotkey_events,
            quick: QuickPanel::default(),
            history_dirty: None,
            last_clip: Instant::now(),
            displays: displays(),
            selected: 0,
            clear_history: false,
        };
        match loaded_records {
            Ok(mut records) => {
                records.truncate(100);
                app.file_records = records;
            }
            Err(error) => app.report(format!("无法读取文件传输历史：{error:#}")),
        }
        match loaded_favorites {
            Ok(favorites) => app.favorites = Some(favorites),
            Err(error) => app.report(format!("无法读取剪贴板收藏，未覆盖原文件：{error:#}")),
        }
        app.configure_discovery();
        app.configure_locator();
        #[cfg(any(windows, target_os = "macos"))]
        if !crate::pet::configure_reminders(app.settings.pet_reminders, app.settings.pet_skin) {
            app.report("无法启动宠物提醒，可在设置中重新保存后重试。");
        }
        let wake = ctx.clone();
        match Worker::start(move || wake.request_repaint_of(ViewportId::ROOT)) {
            Ok(desktop) => app.desktop = Some(desktop),
            Err(error) => app.report(format!("无法打开系统剪贴板：{error:#}")),
        }
        match GlobalHotKeyManager::new() {
            Ok(manager) => {
                app._hotkeys = Some(manager);
                if let Err(error) = crate::shortcut::parse(&app.settings.clipboard_shortcut)
                    .and_then(|key| app.register_shortcut(key))
                {
                    app.report(format!("无法注册剪贴板快捷键：{error:#}"));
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

    #[cfg(any(windows, target_os = "macos"))]
    fn update_pet_overlay(&mut self) {
        match self
            .pet
            .update(self.active.as_ref().map(|active| &active.network))
        {
            Some(crate::pet::OverlayNotice::Retrying) => {
                self.log("桌面宠物窗口创建失败，正在自动重试。".into());
            }
            Some(crate::pet::OverlayNotice::Recovered) => {
                self.log("桌面宠物窗口已恢复。".into());
            }
            None => {}
        }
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
        #[cfg(any(windows, target_os = "macos"))]
        let lounge_stock = self.pet.lounge_stock();
        #[cfg(not(any(windows, target_os = "macos")))]
        let lounge_stock = 0;
        let network = Network::start(
            settings.clone(),
            &self.identity,
            media.clone(),
            lounge_stock,
        )?;
        let engine = settings
            .input_sharing
            .then(|| Engine::start(&settings, &self.directory, &self.identity));
        let (engine, engine_error) = match engine {
            Some(Ok(engine)) => (Some(engine), None),
            Some(Err(error)) => (None, Some(error)),
            None => (None, None),
        };
        let playback =
            (settings.audio && settings.role == Role::Server).then(audio::PlaybackRecovery::new);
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
            _screen: screen,
            playback,
            media,
        });
        if let Some(error) = engine_error {
            self.report(format!("无法启动跨屏键鼠，数据连接继续运行：{error:#}"));
        }
        Ok(())
    }

    fn set_input_sharing(&mut self, enabled: bool) -> Result<()> {
        let mut persisted = self
            .active
            .as_ref()
            .map_or_else(|| self.settings.clone(), |active| active.settings.clone());
        persisted.input_sharing = enabled;
        config::save(&self.directory.join("settings.json"), &persisted)?;
        self.settings.input_sharing = enabled;
        self.mirror(None);
        self.input_connected.clear();
        if let Some(active) = &mut self.active {
            active.settings.input_sharing = enabled;
            drop(active.engine.take());
            if enabled {
                active.engine = Some(Engine::start(
                    &active.settings,
                    &self.directory,
                    &self.identity,
                )?);
            }
        }
        Ok(())
    }

    fn input_sharing_control(&mut self, ui: &mut egui::Ui) {
        let mut enabled = self.settings.input_sharing;
        ui.horizontal_wrapped(|ui| {
            if ui.checkbox(&mut enabled, "启用跨屏键鼠共享").changed() {
                match self.set_input_sharing(enabled) {
                    Ok(()) => self.report(if enabled {
                        "已启用跨屏键鼠共享。"
                    } else {
                        "已关闭跨屏键鼠共享。"
                    }),
                    Err(error) => self.report(format!("无法更新跨屏键鼠共享：{error:#}")),
                }
            }
            if enabled
                && self
                    .active
                    .as_ref()
                    .is_some_and(|active| active.engine.is_none())
                && ui.button("重试启动键鼠").clicked()
                && let Err(error) = self.set_input_sharing(true)
            {
                self.report(format!("无法启动跨屏键鼠：{error:#}"));
            }
        });
    }

    fn audio_sharing(&self) -> audio::Sharing {
        if let Some(capture) = &self.audio_capture {
            return capture.sharing();
        }
        if self
            .active
            .as_ref()
            .and_then(|active| active.network.audio_sender())
            .is_some()
        {
            audio::Sharing::Off
        } else {
            audio::Sharing::Unavailable
        }
    }

    fn toggle_audio_sharing(&mut self) {
        if let Some(capture) = &self.audio_capture {
            capture.stop();
        } else if let Some(sender) = self
            .active
            .as_ref()
            .and_then(|active| active.network.audio_sender())
        {
            match audio::Capture::start(sender, self.status_tx.clone()) {
                Ok(capture) => self.audio_capture = Some(capture),
                Err(error) => self.report(format!("无法启动系统音频采集：{error:#}")),
            }
        }
    }

    fn audio_sharing_control(&mut self, ui: &mut egui::Ui) {
        let sharing = self.audio_sharing();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(sharing.can_toggle(), egui::Button::new(sharing.action()))
                .clicked()
            {
                self.toggle_audio_sharing();
            }
            if sharing == audio::Sharing::Unavailable {
                ui.weak("主机的数据通道已连接后可开启");
            }
        });
    }

    fn save(&mut self) -> Result<()> {
        self.settings.prune_remote_access();
        config::save(&self.directory.join("settings.json"), &self.settings)?;
        self.configure_locator();
        #[cfg(any(windows, target_os = "macos"))]
        {
            self.pet.configure(&self.settings);
            if !crate::pet::configure_reminders(self.settings.pet_reminders, self.settings.pet_skin)
            {
                self.log("无法启动宠物提醒，可在设置中重新保存后重试。".into());
            }
        }
        self.applied_history_limit = self.settings.history_limit;
        self.applied_history_capacity = self.settings.history_capacity_bytes();
        if self
            .history
            .trim(self.applied_history_limit, self.applied_history_capacity)
        {
            self.flush_history();
        }
        self.configure_discovery();
        Ok(())
    }

    fn configure_locator(&mut self) {
        #[cfg(any(windows, target_os = "macos"))]
        if self.settings.locate_pointer {
            if unsafe { ery_locator_start() } == 0 {
                self.report("未能启用双击 Ctrl 找鼠标，请检查系统权限并重启 EryFlow。");
            }
        } else {
            unsafe { ery_locator_stop() };
        }
    }

    fn register_shortcut(&mut self, next: Option<HotKey>) -> Result<()> {
        if next == self.clipboard_hotkey {
            return Ok(());
        }
        let manager = self._hotkeys.as_ref().context("系统快捷键服务不可用")?;
        if let Some(key) = next {
            manager
                .register(key)
                .context("无法注册此快捷键，可能已被其他程序占用")?;
        }
        if let Some(old) = self.clipboard_hotkey
            && let Err(error) = manager.unregister(old)
        {
            if let Some(key) = next {
                let _ = manager.unregister(key);
            }
            return Err(error.into());
        }
        self.clipboard_hotkey = next;
        Ok(())
    }

    fn save_shortcut(&mut self, text: &str) -> Result<()> {
        let path = self.directory.join("settings.json");
        let mut saved = config::load_settings(&path)?;
        let next = crate::shortcut::parse(text)?;
        let previous = self.clipboard_hotkey;
        self.register_shortcut(next)?;
        saved.clipboard_shortcut = text.into();
        if let Err(error) = config::save(&path, &saved) {
            self.register_shortcut(previous)
                .context(format!("写入快捷键失败（{error:#}），且无法恢复原热键"))?;
            return Err(error.context("无法写入快捷键设置"));
        }
        self.settings.clipboard_shortcut = saved.clipboard_shortcut;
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
        self.remote_grant = None;
        if let Some(active) = &self.active
            && let Some(status) = active.network.remote_status()
        {
            active.network.end_remote(status.token);
        }
        self.remote_capture = None;
        self.remote_permission_error = None;
        self.remote_viewer = Viewer::default();
        if let Some(capture) = &self.audio_capture {
            capture.stop();
        }
        self.pair_inbox.clear();
        if let Some(active) = &mut self.active {
            active.network.files.shutdown();
        }
        self.collect_file_records();
        self.active = None;
        self.connected.clear();
        self.input_connected.clear();
        self.mirror_target = None;
        self.mirror_texture = None;
    }

    fn apply_layout(&mut self) -> Result<()> {
        self.settings.validate()?;
        config::save(&self.directory.join("settings.json"), &self.settings)?;
        self.mirror(None);
        if let Some(active) = &mut self.active {
            self.input_connected.clear();
            drop(active.engine.take());
            active.settings.peers.clone_from(&self.settings.peers);
            active.network.update_pet_layout(&self.settings);
            if active.settings.input_sharing {
                active.engine = Some(Engine::start(
                    &active.settings,
                    &self.directory,
                    &self.identity,
                )?);
            }
        }
        Ok(())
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
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(picker) = &mut self.file_picker {
            let mut context = std::task::Context::from_waker(std::task::Waker::noop());
            if let std::task::Poll::Ready(result) = picker.pending.as_mut().poll(&mut context) {
                if let Some(file) = result {
                    let path = file.path().display().to_string();
                    match &picker.destination {
                        PickerDestination::Source { peer, previous }
                            if peer == &self.file_target && previous == &self.file_source =>
                        {
                            self.file_source = path
                        }
                        PickerDestination::Folder { peer, id }
                            if self
                                .folder_offer
                                .as_ref()
                                .is_some_and(|(name, offer)| name == peer && offer == id) =>
                        {
                            self.file_folder = path
                        }
                        _ => {}
                    }
                }
                self.file_picker = None;
            }
        }
        if self
            .audio_capture
            .as_ref()
            .is_some_and(audio::Capture::is_finished)
        {
            self.audio_capture = None;
        }
        if let Some(active) = self.active.as_mut()
            && let Some(playback) = active.playback.as_mut()
            && let Some(message) = playback.update(
                &active.media.audio,
                &active.settings.audio_output,
                active.settings.volume,
            )
        {
            self.report(message);
        }
        self.pair_inbox.retain(|request| !request.reply.is_closed());
        if let Some((name, pin, receiver)) = &self.pair_result {
            match receiver.try_recv() {
                Ok(Ok(())) => {
                    let current = self.settings.role == Role::Client
                        && &self.settings.name == name
                        && config::normalize_pin(&self.settings.server_fingerprint).as_ref()
                            == Some(pin);
                    self.pair_result = None;
                    if current && self.active.is_none() {
                        if let Err(error) = self.start() {
                            self.report(format!("配对成功，但连接启动失败：{error:#}"));
                        } else {
                            self.report("主机已接受配对，正在连接。");
                        }
                    } else {
                        self.report("原配对请求已通过；当前配置已变更，未自动连接。");
                    }
                }
                Ok(Err(error)) => {
                    self.pair_result = None;
                    self.report(format!("配对失败：{error:#}"));
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pair_result = None;
                    self.report("配对请求已结束。");
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        self.collect_file_records();
        if let Some(discovery) = &mut self.discovery {
            discovery.poll();
        }
        let mut pending_logs = Vec::new();
        let mut events = Vec::new();
        let mut exited = false;
        let mut engine_failure = None;
        if let Some(active) = &mut self.active {
            if let Some(engine) = &mut active.engine {
                pending_logs.extend(engine.logs.try_iter().take(256));
                exited = engine.exited();
            }
            events.extend(active.network.events.try_iter().take(24));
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
        if engine_failure.is_some() || exited {
            let reason = engine_failure
                .unwrap_or("键鼠引擎已退出。请查看运行日志；检查端口占用和系统权限。");
            if let Some(active) = &mut self.active {
                drop(active.engine.take());
                self.input_connected.clear();
                self.mirror(None);
                self.report(format!(
                    "{reason} 数据连接继续运行，可在「远程桌面」或「设置」重试启动键鼠。"
                ));
            }
        }
        for event in events {
            if self.active.is_none() {
                break;
            }
            match event {
                Event::PairRequest(request) => {
                    if !request.reply.is_closed()
                        && self.pair_inbox.len() < 4
                        && !self
                            .pair_inbox
                            .iter()
                            .any(|pending| pending.pin == request.pin)
                    {
                        self.report(format!(
                            "{} 请求配对，请到设备收件箱核对指纹。",
                            request.name
                        ));
                        self.pair_inbox.push_back(request);
                    } else {
                        let _ = request.reply.send(false);
                    }
                }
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
                Event::PetTheater(story, received) => {
                    #[cfg(any(windows, target_os = "macos"))]
                    if let Err(error) = self.pet.join_theater(story, received) {
                        self.log(format!("宠物短剧串演失败：{error:#}"));
                    }
                    #[cfg(not(any(windows, target_os = "macos")))]
                    let _ = (story, received);
                }
                Event::PetMove(furniture, left, received) => {
                    #[cfg(any(windows, target_os = "macos"))]
                    if let Err(error) = self.pet.join_move(furniture, left, received) {
                        self.log(format!("像素搬家队无法显示：{error:#}"));
                    }
                    #[cfg(not(any(windows, target_os = "macos")))]
                    let _ = (furniture, left, received);
                }
                Event::PetCinema(received) => {
                    #[cfg(any(windows, target_os = "macos"))]
                    if let Err(error) = self.pet.join_cinema(received) {
                        self.log(format!("跨屏放映室无法显示：{error:#}"));
                    }
                    #[cfg(not(any(windows, target_os = "macos")))]
                    let _ = received;
                }
                Event::Clipboard(origin, clip) => {
                    if self.settings.history
                        && self.history.record(
                            origin,
                            clip.clone(),
                            self.applied_history_limit,
                            self.applied_history_capacity,
                        )
                    {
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
                Outcome::QuickCopy(token, result) => {
                    if token == self.quick.generation {
                        self.quick.copying = false;
                        match result {
                            Ok(()) => self.quick.open = false,
                            Err(error) => self.quick.error = format!("复制失败：{error:#}"),
                        }
                    }
                }
                Outcome::Polled(result) => {
                    let Some((history, session)) = self.pending_poll.take() else {
                        continue;
                    };
                    match result {
                        Ok(Some(clip))
                            if clip.kind != ClipKind::Files || self.settings.clip.files =>
                        {
                            if history
                                && self.settings.history
                                && self.history.record(
                                    self.settings.name.clone(),
                                    clip.clone(),
                                    self.applied_history_limit,
                                    self.applied_history_capacity,
                                )
                            {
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
        for event in self.hotkey_events.try_iter() {
            if self
                .clipboard_hotkey
                .is_some_and(|key| key.id() == event.id)
                && event.state == HotKeyState::Pressed
            {
                if let Some(recording) = &mut self.shortcut_recording {
                    recording.candidate = Some(self.settings.clipboard_shortcut.clone());
                    recording.error.clear();
                    continue;
                }
                self.quick.toggle();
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

    fn collect_file_records(&mut self) {
        let Some(active) = &self.active else { return };
        let mut changed = false;
        for record in active.network.files.records.try_iter() {
            self.file_records.insert(0, record);
            self.file_records.truncate(100);
            changed = true;
        }
        if changed
            && let Err(error) = config::save(
                &self.directory.join("file-transfers.json"),
                &self.file_records,
            )
        {
            self.report(format!("无法保存传输历史：{error:#}"));
        }
    }

    fn files_page(&mut self, ui: &mut egui::Ui) {
        heading(
            ui,
            "文件传输",
            "选择一台在线电脑。只有对方确认接收，才会开始发送。",
        );
        if ui.available_width() >= 760.0 {
            ui.columns(2, |columns| {
                columns[0].group(|ui| {
                    self.file_composer(ui);
                });
                columns[1].group(|ui| {
                    self.file_history_panel(ui);
                });
            });
        } else {
            ui.group(|ui| {
                self.file_composer(ui);
            });
            ui.add_space(12.0);
            self.file_history_panel(ui);
        }
    }

    fn file_history_panel(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.strong("传输历史");
            for (label, filter) in [("全部", None), ("发送", Some(false)), ("接收", Some(true))]
            {
                ui.selectable_value(&mut self.file_filter, filter, label);
            }
            if !self.file_records.is_empty()
                && ui
                    .small_button(if self.confirm_clear_files {
                        "确认清空记录"
                    } else {
                        "清空历史"
                    })
                    .clicked()
            {
                if self.confirm_clear_files {
                    match config::save(
                        &self.directory.join("file-transfers.json"),
                        &Vec::<crate::transfer::Record>::new(),
                    ) {
                        Ok(()) => self.file_records.clear(),
                        Err(error) => self.report(format!("清空失败：{error:#}")),
                    }
                }
                self.confirm_clear_files = !self.confirm_clear_files;
            }
            if self.confirm_clear_files && ui.small_button("取消").clicked() {
                self.confirm_clear_files = false;
            }
        });
        let mut visible = self
            .file_records
            .iter()
            .filter(|record| {
                self.file_filter
                    .is_none_or(|received| received == record.received)
            })
            .peekable();
        if visible.peek().is_none() {
            ui.weak("暂无传输记录。历史仅保存在本机，最多 100 条。");
        }
        #[cfg(any(windows, target_os = "macos"))]
        let mut reveal = None;
        for record in visible {
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.strong(&record.name);
                ui.label(match record.outcome {
                    crate::transfer::Outcome::Saved => "已完成",
                    crate::transfer::Outcome::Stopped => "已中止",
                    crate::transfer::Outcome::Failed => "失败",
                });
                #[cfg(any(windows, target_os = "macos"))]
                if record.outcome == crate::transfer::Outcome::Saved {
                    if let Some(path) = &record.local_path {
                        if ui.small_button("在文件管理器中显示").clicked() {
                            reveal = Some(path.clone());
                        }
                    } else {
                        ui.weak("未记录本机路径");
                    }
                }
            });
            ui.weak(format!(
                "{} {}   ·   {}   ·   {}",
                if record.received { "来自" } else { "发往" },
                record.peer,
                file_size(record.bytes),
                age(record.timestamp)
            ));
        }
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(path) = reveal {
            let status = self.status_tx.clone();
            let ctx = ui.ctx().clone();
            if let Err(error) = std::thread::Builder::new()
                .name("reveal-transfer-file".into())
                .spawn(move || {
                    if let Err(error) = crate::file_manager::reveal(&path) {
                        let _ = status.send(format!("无法显示传输文件：{error:#}"));
                        ctx.request_repaint_of(ViewportId::ROOT);
                    }
                })
            {
                self.report(format!("无法启动文件定位任务：{error}"));
            }
        }
    }

    #[cfg(windows)]
    fn open_file_send(&mut self, path: String) {
        self.page = Page::Files;
        self.file_source = path;
        self.file_target.clear();
        let message = if self.active.is_none() {
            "已选中文件，请先启动连接，再选择接收电脑。"
        } else {
            "已选中文件，请选择接收电脑并点击「请求发送」。"
        };
        self.report(message);
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn choose_file(&mut self) {
        if self.file_picker.is_none() {
            let dialog = rfd::AsyncFileDialog::new().set_title("选择要发送的文件");
            self.file_picker = Some(FilePicker {
                pending: Box::pin(dialog.pick_file()),
                destination: PickerDestination::Source {
                    peer: self.file_target.clone(),
                    previous: self.file_source.clone(),
                },
            });
        }
    }

    fn file_composer(&mut self, ui: &mut egui::Ui) {
        use crate::transfer::Command;
        let Some(active) = &self.active else {
            if !self.file_source.is_empty() {
                ui.label(format!("已选文件：{}", self.file_source));
            }
            ui.label("请先启动连接。");
            return;
        };
        let view = active.network.files.view();
        if view.pending {
            self.pending_file(ui, &view);
            return;
        }
        let mut action = None;
        if !view.active {
            let targets = active.network.file_targets();
            ui.strong("发送文件");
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
            ui.horizontal_wrapped(|ui| {
                #[cfg(any(windows, target_os = "macos"))]
                if ui
                    .add_enabled(
                        self.file_picker.is_none(),
                        egui::Button::new(if self.file_source.is_empty() {
                            "选择文件…"
                        } else {
                            "更换文件…"
                        }),
                    )
                    .clicked()
                {
                    self.choose_file();
                }
                if !self.file_source.is_empty() && ui.small_button("移除选择").clicked() {
                    self.file_source.clear();
                }
                ui.weak("也可拖入单个文件或粘贴路径");
            });
            ui.add(
                egui::TextEdit::singleline(&mut self.file_source)
                    .desired_width(f32::INFINITY)
                    .hint_text("待发送文件的路径"),
            );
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
                "{}：{}　文件：{}　大小：{}",
                if view.received { "来自" } else { "发往" },
                view.peer,
                view.name,
                file_size(view.size)
            ));
            ui.label(format!(
                "{} {} / {}",
                if view.received {
                    "已写入"
                } else {
                    "对方已确认"
                },
                file_size(view.done),
                file_size(view.size)
            ));
            if let Some(started) = view.started
                && view.done > 0
            {
                let elapsed = started.elapsed().as_secs_f64();
                if elapsed >= 0.25 {
                    ui.weak(format!(
                        "平均速度：{:.1} MiB/s",
                        view.done as f64 / 1_048_576.0 / elapsed
                    ));
                }
            }
            ui.add(
                egui::ProgressBar::new((view.done as f64 / view.size.max(1) as f64) as f32)
                    .show_percentage(),
            );
            if ui.button("取消传输").clicked() {
                action = Some(Command::Cancel(view.peer.clone(), view.id));
            }
        }
        ui.label(view.status);
        if let Some(action) = action {
            self.submit_file(action);
        }
    }

    fn pending_file(&mut self, ui: &mut egui::Ui, view: &crate::transfer::View) -> bool {
        use crate::transfer::Command;
        if !self
            .folder_offer
            .as_ref()
            .is_some_and(|(peer, id)| peer == &view.peer && *id == view.id)
        {
            self.file_folder = self.settings.default_receive_folder();
            self.folder_offer = Some((view.peer.clone(), view.id));
        }
        ui.strong(&view.name);
        ui.label(format!("来自 {}  ·  {}", view.peer, file_size(view.size)));
        ui.label("本次保存目录（不会覆盖同名文件）");
        ui.horizontal(|ui| {
            ui.text_edit_singleline(&mut self.file_folder);
            #[cfg(any(windows, target_os = "macos"))]
            if ui
                .add_enabled(self.file_picker.is_none(), egui::Button::new("选择目录…"))
                .clicked()
            {
                let dialog = rfd::AsyncFileDialog::new().set_title("选择接收目录");
                self.file_picker = Some(FilePicker {
                    pending: Box::pin(dialog.pick_folder()),
                    destination: PickerDestination::Folder {
                        peer: view.peer.clone(),
                        id: view.id,
                    },
                });
            }
        });
        let mut action = None;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !self.file_folder.trim().is_empty(),
                    egui::Button::new("接收并保存"),
                )
                .clicked()
            {
                action = Some(Command::Accept(
                    view.peer.clone(),
                    view.id,
                    self.file_folder.clone().into(),
                ));
            }
            if ui.button("拒绝").clicked() {
                action = Some(Command::Cancel(view.peer.clone(), view.id));
            }
        });
        ui.weak(&view.status);
        action.is_some_and(|action| {
            let accepting = matches!(action, Command::Accept(..));
            self.submit_file(action) && accepting
        })
    }

    fn submit_file(&mut self, action: crate::transfer::Command) -> bool {
        let Some(active) = &self.active else {
            return false;
        };
        match active.network.files.submit(action) {
            Ok(()) => true,
            Err(error) => {
                self.report(error.to_string());
                false
            }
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

    fn set_remote_access(&mut self, name: &str, pin: &str, allow: bool) -> Result<()> {
        let mut settings = self
            .active
            .as_ref()
            .map_or_else(|| self.settings.clone(), |active| active.settings.clone());
        if allow {
            let active = self.active.as_ref().context("请先启动连接")?;
            anyhow::ensure!(
                active.network.remote_status().is_none(),
                "请先结束当前远程会话"
            );
            anyhow::ensure!(
                settings.paired_remote(name, pin)
                    && active
                        .network
                        .remote_identity(name)
                        .is_some_and(|(_, current)| current == pin),
                "设备已断开或配对信息已变更"
            );
            crate::remote_input::check_permission(false)?;
            settings
                .remote_auto_accept
                .insert(pin.to_owned(), name.to_owned());
        } else {
            settings.remote_auto_accept.remove(pin);
        }
        config::save(&self.directory.join("settings.json"), &settings)?;
        self.settings
            .remote_auto_accept
            .clone_from(&settings.remote_auto_accept);
        if let Some(active) = &mut self.active {
            active.settings.remote_auto_accept = settings.remote_auto_accept;
            if !allow
                && let Some(status) = active.network.remote_status()
                && status.phase == RemotePhase::Sharing
                && status.peer == name
                && active
                    .network
                    .remote_identity(name)
                    .is_some_and(|(id, current)| id == status.token.link && current == pin)
            {
                active.network.end_remote(status.token);
            }
        }
        Ok(())
    }

    fn remote_access_panel(&mut self, ui: &mut egui::Ui) {
        let mut revoke = None;
        ui.group(|ui| {
            ui.strong("自动接受远程控制");
            if self.settings.remote_auto_accept.is_empty() {
                ui.weak("默认逐次确认。可在下方直连设备中授权自己的电脑。");
            }
            for (pin, name) in &self.settings.remote_auto_accept {
                ui.push_id(pin, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!(
                            "{name} · {}",
                            pin.chars().take(12).collect::<String>()
                        ))
                        .on_hover_text(pin);
                        if ui.button("撤销并结束共享").clicked() {
                            revoke = Some((name.clone(), pin.clone()));
                        }
                    })
                });
            }
        });
        if let Some((name, pin)) = revoke
            && let Err(error) = self.set_remote_access(&name, &pin, false)
        {
            self.report(format!("撤销失败：{error:#}"));
        }
        if let Some((name, pin)) = self.remote_grant.clone() {
            let modal = egui::Modal::new(egui::Id::new("remote-grant")).show(ui.ctx(), |ui| {
                ui.set_width(380.0);
                ui.heading(format!("允许 {name} 自动控制本机？"));
                ui.label("以后这台电脑可以直接查看共享显示器并操作本机键鼠。请核对设备指纹，授权持续到你撤销为止。");
                ui.monospace(&pin);
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() { self.remote_grant = None; }
                    if ui.button("确认授权").clicked() {
                        self.remote_grant = None;
                        if let Err(error) = self.set_remote_access(&name, &pin, true) {
                            self.report(format!("无法自动接受远程控制：{error:#}"));
                        }
                    }
                });
            });
            if modal.should_close() {
                self.remote_grant = None;
            }
        }
    }

    fn remote_page(&mut self, ui: &mut egui::Ui) {
        heading(ui, "远程桌面", "选择已配对的在线电脑发起远程控制。");
        ui.group(|ui| self.input_sharing_control(ui));
        ui.group(|ui| {
            let mut display = self.settings.remote_display;
            let mut virtual_screen =
                cfg!(target_os = "macos") && self.settings.remote_virtual_display;
            let mut cover_builtin = cfg!(target_os = "macos") && self.settings.remote_cover_builtin;
            if cfg!(target_os = "macos") {
                ui.checkbox(
                    &mut virtual_screen,
                    "共享独立的 1920 × 1080 虚拟扩展屏（实验）",
                );
                ui.checkbox(&mut cover_builtin, "远程时遮住 Mac 内建屏幕");
                ui.weak("下次共享生效。遮罩保留结束按钮，键鼠仍可操作桌面。扩展屏显示独立桌面。");
            }
            if !virtual_screen {
                display_selector(ui, "本机共享的显示器", &mut display, &self.displays);
            }
            if display != self.settings.remote_display
                || (cfg!(target_os = "macos")
                    && (virtual_screen != self.settings.remote_virtual_display
                        || cover_builtin != self.settings.remote_cover_builtin))
            {
                let mut persisted = self
                    .active
                    .as_ref()
                    .map_or_else(|| self.settings.clone(), |active| active.settings.clone());
                persisted.remote_display = display;
                persisted.remote_virtual_display = virtual_screen;
                persisted.remote_cover_builtin = cover_builtin;
                match config::save(&self.directory.join("settings.json"), &persisted) {
                    Ok(()) => {
                        self.settings.remote_display = display;
                        self.settings.remote_virtual_display = virtual_screen;
                        self.settings.remote_cover_builtin = cover_builtin;
                        if let Some(active) = &mut self.active {
                            active.settings.remote_display = display;
                            active.settings.remote_virtual_display = virtual_screen;
                            active.settings.remote_cover_builtin = cover_builtin;
                        }
                    }
                    Err(error) => self.report(format!("无法保存显示器设置：{error:#}")),
                }
            }
            if ui.button("刷新显示器").clicked() {
                self.displays = displays();
            }
        });
        self.remote_access_panel(ui);
        let Some(active) = &self.active else {
            ui.label("先启动连接，等待已配对设备上线。");
            return;
        };
        let network = &active.network;
        let status = network.remote_status();
        if let Some(status) = &status {
            ui.horizontal_wrapped(|ui| {
                ui.label(match status.phase {
                    RemotePhase::Requested => format!("正在等待 {} 确认…", status.peer),
                    RemotePhase::Incoming => {
                        format!("{} 请求控制本机，请在确认窗口处理。", status.peer)
                    }
                    RemotePhase::Sharing if status.view_only => {
                        format!("{} 正在查看本机。", status.peer)
                    }
                    RemotePhase::Sharing => format!("{} 正在控制本机。", status.peer),
                    RemotePhase::Viewing => format!("已打开 {} 的远程桌面。", status.peer),
                });
                if ui
                    .button(if status.phase == RemotePhase::Requested {
                        "取消请求"
                    } else {
                        "结束会话"
                    })
                    .clicked()
                {
                    network.end_remote(status.token);
                }
            });
        }
        let notice = network.remote_notice();
        if !notice.is_empty() {
            ui.label(notice);
        }
        ui.add_space(12.0);
        ui.heading("直连设备");
        let targets = network.remote_targets();
        if targets.is_empty() {
            ui.weak("没有已连接的设备。");
        }
        let mut request = None;
        for (name, supported) in targets {
            ui.push_id(&name, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(&name);
                    let button = if supported {
                        "请求远程控制"
                    } else {
                        "对方版本不支持"
                    };
                    if ui
                        .add_enabled(supported && status.is_none(), egui::Button::new(button))
                        .clicked()
                    {
                        request = Some(name.clone());
                    }
                    if supported
                        && let Some((_, pin)) = network.remote_identity(&name)
                        && !active.settings.allows_remote(&name, &pin)
                        && ui
                            .add_enabled(status.is_none(), egui::Button::new("自动接受此设备…"))
                            .clicked()
                    {
                        self.remote_grant = Some((name.clone(), pin));
                    }
                });
            });
        }
        if let Some(peer) = request
            && let Err(error) = network.request_remote(&peer)
        {
            self.report(format!("无法请求远程桌面：{error:#}"));
        }
    }

    fn remote_windows(&mut self, ctx: &Gui) {
        let Some(active) = &self.active else { return };
        let network = &active.network;
        let status = network.remote_status();
        if !status.as_ref().is_some_and(|status| {
            status.phase == RemotePhase::Sharing
                && self
                    .remote_capture
                    .as_ref()
                    .is_some_and(|(token, _)| *token == status.token)
        }) {
            self.remote_capture = None;
        }
        if !status
            .as_ref()
            .is_some_and(|status| status.phase == RemotePhase::Viewing)
        {
            self.remote_viewer = Viewer::default();
        }
        let Some(status) = status else {
            self.remote_permission_error = None;
            return;
        };
        #[cfg(target_os = "macos")]
        if let Some((token, capture)) = &self.remote_capture
            && capture.local_stop_requested()
        {
            network.end_remote(*token);
            self.remote_capture = None;
            return;
        }
        let virtual_screen = cfg!(target_os = "macos") && active.settings.remote_virtual_display;
        let cover = cfg!(target_os = "macos") && active.settings.remote_cover_builtin;
        let display = self
            .displays
            .get(active.settings.remote_display.saturating_sub(1));
        let display_label = if virtual_screen {
            Some("EryFlow 虚拟扩展屏 · 1920 × 1080")
        } else {
            display.map(|display| display.label.as_str())
        }
        .map(|label| {
            if cover {
                format!("{label} · 内建屏将显示遮罩")
            } else {
                label.to_owned()
            }
        });
        let permission_error = self
            .remote_permission_error
            .as_ref()
            .filter(|(token, _)| *token == status.token)
            .map(|(_, text)| text.as_str());
        match status.phase {
            RemotePhase::Viewing => {
                if let Some(request) = self.remote_viewer.show(ctx, network, &status) {
                    let choose = matches!(request, remote_view::FileRequest::Choose);
                    self.file_source = match request {
                        remote_view::FileRequest::Choose => String::new(),
                        remote_view::FileRequest::Dropped(path) => path.display().to_string(),
                    };
                    self.file_target.clone_from(&status.peer);
                    self.page = Page::Files;
                    let transfer = network.files.view();
                    #[cfg(any(windows, target_os = "macos"))]
                    if let Some(tray) = &self.tray {
                        tray.show_root(ctx);
                    }
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                    #[cfg(any(windows, target_os = "macos"))]
                    if choose && !transfer.active && !transfer.pending {
                        self.choose_file();
                    }
                }
            }
            RemotePhase::Incoming | RemotePhase::Sharing => {
                let automatic = display_label.is_some()
                    && permission_error.is_none()
                    && network.auto_accepts(&active.settings, &status);
                let action = if automatic {
                    Some(ShareAction::Allow { view_only: false })
                } else {
                    remote_view::share_window(
                        ctx,
                        &status,
                        display_label.as_deref(),
                        permission_error,
                    )
                };
                match action {
                    Some(ShareAction::Allow { view_only })
                        if status.phase == RemotePhase::Incoming =>
                    {
                        if let Err(error) = crate::remote_input::check_permission(view_only) {
                            self.remote_permission_error = Some((status.token, error.to_string()));
                            return;
                        }
                        self.remote_permission_error = None;
                        let result = (|| {
                            let display_id = if virtual_screen {
                                None
                            } else {
                                Some(display.context("找不到所选显示器，请刷新显示器列表")?.id)
                            };
                            anyhow::ensure!(
                                status.clear || !(cover || virtual_screen),
                                "请更新控制端后再使用遮罩或虚拟屏"
                            );
                            if view_only {
                                network
                                    .remote_capture()
                                    .lock()
                                    .unwrap()
                                    .allow_view_only(status.token)?;
                            } else {
                                network.respond_remote(status.token, true)?;
                            }
                            ScreenCapture::start_remote(
                                network.remote_capture(),
                                status.token,
                                display_id,
                                cover,
                                status.clear,
                            )
                        })();
                        match result {
                            Ok(capture) => {
                                self.remote_capture = Some((status.token, capture));
                                if automatic {
                                    self.log(format!("已自动接受 {} 的远程控制", status.peer));
                                    ctx.request_repaint();
                                }
                            }
                            Err(error) => {
                                network
                                    .fail_remote(status.token, format!("无法开始共享：{error:#}"));
                            }
                        }
                    }
                    Some(ShareAction::End) => {
                        if status.phase == RemotePhase::Incoming {
                            let _ = network.respond_remote(status.token, false);
                        } else {
                            network.end_remote(status.token);
                        }
                        self.remote_capture = None;
                    }
                    _ => {}
                }
            }
            RemotePhase::Requested => {}
        }
        ctx.request_repaint_after(Duration::from_millis(
            if status.phase == RemotePhase::Viewing {
                16
            } else {
                80
            },
        ));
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

    fn nearby_devices(&mut self, ui: &mut egui::Ui, drop_position: Option<egui::Pos2>) {
        ui.group(|ui| {
            ui.strong("设备雷达");
            let mut nodes = Vec::new();
            let mut online_pins = BTreeSet::new();
            if let Some(active) = &self.active {
                for name in active.network.file_targets() {
                    let host =
                        active.settings.role == Role::Client && self.connected.contains(&name);
                    let pin = if host {
                        config::normalize_pin(&active.settings.server_fingerprint)
                    } else {
                        active
                            .settings
                            .peers
                            .iter()
                            .find(|peer| active.settings.role == Role::Server && peer.name == name)
                            .and_then(|peer| config::normalize_pin(&peer.fingerprint))
                    };
                    online_pins.extend(pin);
                    nodes.push(RadarNode {
                        key: format!("online:{name}"),
                        name,
                        online: true,
                        host,
                    });
                }
            }
            if let Some(discovery) = &self.discovery {
                for (key, device) in &discovery.devices {
                    if !online_pins.contains(&device.pin) {
                        nodes.push(RadarNode {
                            key: key.clone(),
                            name: device.name.clone(),
                            online: false,
                            host: device.role == Role::Server,
                        });
                    }
                }
            }
            if self
                .radar_selection
                .as_ref()
                .is_some_and(|key| !nodes.iter().any(|node| &node.key == key))
            {
                self.radar_selection = None;
                self.review_device = None;
            }
            let old_selection = self.radar_selection.clone();
            let hover_target =
                discovery_radar(ui, &nodes, &mut self.radar_selection, drop_position);
            let files = ui.input(|input| input.raw.dropped_files.clone());
            if !files.is_empty() {
                let [file] = files.as_slice() else {
                    self.report("一次只能投递一个文件，请重新拖入。");
                    return;
                };
                let Some(path) = file.path.as_ref().filter(|path| path.is_file()) else {
                    self.report("请从文件管理器拖入一个普通文件，不支持文件夹。");
                    return;
                };
                if !nodes.iter().any(|node| node.online) {
                    self.report("没有在线接收电脑。仅在附近发现的设备需要先配对并连接。");
                    return;
                }
                if self
                    .active
                    .as_ref()
                    .is_some_and(|active| active.network.files.view().active)
                {
                    self.report("正在处理其他文件，请在传输结束后再投递。");
                    return;
                }
                self.file_source = path.display().to_string();
                self.file_target = hover_target.unwrap_or_default();
                if self.file_target.is_empty() {
                    self.report("已选中文件，未命中在线设备。请选择接收电脑，再点「请求发送」。");
                } else {
                    self.report(format!(
                        "已选中接收电脑 {}，请核对文件后点「请求发送」。",
                        self.file_target
                    ));
                }
                self.page = Page::Files;
                ui.ctx().request_repaint();
                return;
            }
            if !nodes.is_empty() {
                egui::ComboBox::from_label("设备列表")
                    .selected_text(
                        self.radar_selection
                            .as_ref()
                            .and_then(|key| nodes.iter().find(|node| &node.key == key))
                            .map_or("点击光点或选择设备", |node| node.name.as_str()),
                    )
                    .show_ui(ui, |ui| {
                        for node in &nodes {
                            ui.selectable_value(
                                &mut self.radar_selection,
                                Some(node.key.clone()),
                                node.label(),
                            );
                        }
                    });
            }
            if self.radar_selection != old_selection {
                self.review_device = None;
            }
            if nodes.is_empty() {
                ui.weak(if self.discovery.is_some() {
                    "暂无在线设备，正在查找附近设备。跨网段请先按主机地址配对并连接。"
                } else {
                    "附近发现未启用或不可用。已配对设备建立数据连接后仍会出现在这里。"
                });
            }
            if let Some(node) = nodes
                .iter()
                .find(|node| node.online && self.radar_selection.as_ref() == Some(&node.key))
            {
                ui.label(node.label());
                ui.weak("可把一个文件拖到在线光点，或点下方按钮，再核对目标并请求发送。");
                if ui.button(format!("向 {} 发送文件…", node.name)).clicked() {
                    self.file_target.clone_from(&node.name);
                    self.page = Page::Files;
                }
                if let Some(active) = &self.active
                    && active
                        .network
                        .remote_targets()
                        .iter()
                        .any(|(name, supported)| *supported && name == &node.name)
                    && ui
                        .add_enabled(
                            active.network.remote_status().is_none(),
                            egui::Button::new("请求远程控制"),
                        )
                        .clicked()
                {
                    match active.network.request_remote(&node.name) {
                        Ok(()) => self.page = Page::Remote,
                        Err(error) => self.report(format!("无法请求远程桌面：{error:#}")),
                    }
                }
            }
            if let Some(device) = self
                .radar_selection
                .as_ref()
                .and_then(|key| self.discovery.as_ref()?.devices.get(key))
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
            if ui
                .add_enabled(
                    self.pair_result.is_none(),
                    egui::Button::new(if device.role == Role::Server {
                        "已核对，请求主机配对"
                    } else {
                        "已核对，使用此设备"
                    }),
                )
                .clicked()
            {
                if device.role == Role::Server {
                    self.settings.host = addr.to_string();
                    self.settings.input_port = device.input_port;
                    self.settings.data_port = device.data_port;
                    self.settings.server_fingerprint = device.pin;
                    self.settings.follow_discovered_host = true;
                    self.send_pair_request();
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

    fn local_pairing(&mut self, ui: &mut egui::Ui) {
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
        ui.horizontal_wrapped(|ui| {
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
    }

    fn send_pair_request(&mut self) {
        if self.pair_result.is_some() {
            return;
        }
        match crate::network::request_pair(&self.settings, &self.identity) {
            Ok(receiver) => {
                self.pair_result = Some((
                    self.settings.name.clone(),
                    config::normalize_pin(&self.settings.server_fingerprint).unwrap_or_default(),
                    receiver,
                ));
                self.report("已发起配对，请在主机核对并接受（90 秒内）。");
            }
            Err(error) => self.report(format!("无法请求配对：{error:#}")),
        }
    }

    fn approve_pair(&mut self, name: &str, pin: &str) -> Result<()> {
        let active = self.active.as_ref().context("主机尚未启动")?;
        anyhow::ensure!(active.settings.role == Role::Server, "仅主机能批准请求");
        let mut settings = active.settings.clone();
        let (x, y) = settings.next_position();
        settings.peers.push(Peer {
            name: name.into(),
            fingerprint: pin.into(),
            x,
            y,
        });
        settings.validate()?;
        config::save(&self.directory.join("settings.json"), &settings)?;
        active.network.update_trusted(&settings, &self.identity)?;
        let peer = settings.peers.last().unwrap().clone();
        self.settings.peers.push(peer);
        self.mirror(None);
        self.input_connected.clear();
        let active = self.active.as_mut().unwrap();
        active.settings = settings;
        drop(active.engine.take());
        if !active.settings.input_sharing {
            self.report(format!("已接受 {name} 的配对申请。"));
            return Ok(());
        }
        match Engine::start(&active.settings, &self.directory, &self.identity) {
            Ok(engine) => {
                active.engine = Some(engine);
                self.report(format!("已接受 {name} 的配对申请。"));
            }
            Err(error) => self.report(format!("已配对，但键鼠未启动：{error:#}")),
        }
        Ok(())
    }

    fn inbox_page(&mut self, ui: &mut egui::Ui, file: Option<&crate::transfer::View>) {
        heading(ui, "设备收件箱", "集中处理设备配对申请和待接收文件。");
        ui.heading("待接收文件");
        if let Some(view) = file.filter(|view| view.pending) {
            let accepting = ui
                .push_id((&view.peer, view.id), |ui| {
                    ui.group(|ui| self.pending_file(ui, view)).inner
                })
                .inner;
            if accepting {
                self.page = Page::Files;
            }
        } else {
            ui.weak("没有待接收文件。");
        }
        if ui.link("查看传输进度与历史 →").clicked() {
            self.page = Page::Files;
        }
        ui.add_space(15.0);
        ui.heading("配对申请");
        if self.pair_inbox.is_empty() {
            ui.weak("没有待处理的配对申请。");
        } else {
            ui.label("请在申请方电脑上核对指纹，确认是你正在添加的设备。");
            ui.weak(if self.settings.input_sharing {
                "接受后会保存配对并短暂重连跨屏键鼠。"
            } else {
                "接受后会保存配对，客户端可以连接数据通道。"
            });
        }
        let mut choice = None;
        for (index, request) in self.pair_inbox.iter().enumerate() {
            ui.push_id(&request.pin, |ui| {
                ui.group(|ui| {
                    ui.strong(&request.name);
                    ui.monospace(&request.pin);
                    ui.horizontal(|ui| {
                        if ui.button("已核对，接受配对").clicked() {
                            choice = Some((index, true));
                        }
                        if ui.button("拒绝").clicked() {
                            choice = Some((index, false));
                        }
                    });
                });
            });
        }
        if let Some((index, accept)) = choice
            && let Some(request) = self.pair_inbox.remove(index)
        {
            let mut approved = false;
            if accept && !request.reply.is_closed() {
                match self.approve_pair(&request.name, &request.pin) {
                    Ok(()) => approved = true,
                    Err(error) => self.report(format!("无法接受配对：{error:#}")),
                }
            } else if accept {
                self.report("配对申请已过期，请对方重新发起。");
            } else {
                self.report(format!("已拒绝 {} 的配对申请。", request.name));
            }
            let _ = request.reply.send(approved);
        }
    }

    fn devices(&mut self, ui: &mut egui::Ui, drop_position: Option<egui::Pos2>) {
        heading(
            ui,
            "设备与布局",
            "查看本机配对信息，发现附近电脑，并调整跨屏位置。",
        );
        if ui.available_width() >= 760.0 {
            ui.columns(2, |columns| {
                self.local_pairing(&mut columns[0]);
                self.nearby_devices(&mut columns[1], drop_position);
            });
        } else {
            self.local_pairing(ui);
            self.nearby_devices(ui, drop_position);
        }
        ui.add_space(10.0);
        if self.settings.role == Role::Client {
            ui.label(format!(
                "键鼠：{}　　数据：{}",
                if !self.settings.input_sharing {
                    "已关闭"
                } else if self.input_connected.is_empty() {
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
            self.audio_sharing_control(ui);
            ui.label("新设备：先在设置中填写主机地址和指纹，再发送请求，由主机确认。");
            if ui
                .add_enabled(
                    self.active.is_none() && self.pair_result.is_none(),
                    egui::Button::new(if self.pair_result.is_some() {
                        "等待主机确认…"
                    } else {
                        "向主机请求配对"
                    }),
                )
                .clicked()
            {
                self.send_pair_request();
            }
            return;
        }
        self.layout_diagram(ui);
        ui.label("主机固定在 (0,0)。拖动客户端屏幕，或编辑下方列 / 行，然后应用布局。");
        let changed = self.active.as_ref().is_none_or(|active| {
            (active.settings.input_sharing && active.engine.is_none())
                || active
                    .settings
                    .peers
                    .iter()
                    .zip(&self.settings.peers)
                    .any(|(old, new)| (old.x, old.y) != (new.x, new.y))
        });
        if ui
            .add_enabled(
                changed,
                egui::Button::new(if self.active.is_some() && self.settings.input_sharing {
                    "应用布局（键鼠短暂重连）"
                } else {
                    "保存布局"
                }),
            )
            .clicked()
        {
            match self.apply_layout() {
                Ok(()) => self.report(if self.active.is_some() && self.settings.input_sharing {
                    "已保存布局，键鼠正在重新连接。"
                } else {
                    "布局已保存。"
                }),
                Err(error) => self.report(format!("无法应用布局：{error:#}")),
            }
        }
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
                    ui.add(egui::DragValue::new(&mut peer.x).range(-12..=12));
                    ui.add(egui::DragValue::new(&mut peer.y).range(-12..=12));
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
                let connection = self.active.as_ref()
                    .and_then(|active| active.network.client_connection(&peer.name));
                ui.horizontal_wrapped(|ui| {
                    ui.label(if !self.settings.input_sharing { "键鼠：已关闭" } else if input { "键鼠：已连接" } else { "键鼠：未连接" });
                    ui.label(if connection.is_some() { "数据：已连接" } else { "数据：未连接" });
                    if let Some(connection) = &connection {
                        use crate::network::ClientLatency;
                        let latency = match connection.latency {
                            ClientLatency::Measured(rtt) if rtt < Duration::from_millis(1) => "< 1 ms".into(),
                            ClientLatency::Measured(rtt) => format!("{:.0} ms", rtt.as_secs_f64() * 1000.0),
                            ClientLatency::Unsupported => "客户端版本不支持".into(),
                            ClientLatency::Measuring => "测量中…".into(),
                            ClientLatency::NoRecentReply => "近期无探测响应".into(),
                        };
                        ui.label(format!("数据延迟：{latency}"))
                            .on_hover_text("EryFlow 加密数据通道的往返时间（RTT），不是键鼠、音频或屏幕镜像的端到端延迟。");
                    }
                });
                if let Some(connection) = &connection {
                    ui.horizontal_wrapped(|ui| {
                        let seconds = connection.uptime.as_secs();
                        ui.weak(format!("对端 IP：{}", connection.address.ip()))
                            .on_hover_text(format!("数据连接对端：{}", connection.address));
                        ui.weak(format!("已连接：{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60));
                    });
                }
                if connection.is_some()
                    && let Some(active) = &self.active
                    && active.settings.audio
                {
                    ui.label(format!(
                        "远程音频：{}",
                        active.media.audio.reception(&peer.name)
                    ));
                    if let Some(playback) = &active.playback
                        && let Some(device) = playback.device()
                    {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(format!("主机输出：{device}"));
                            if ui.small_button("试听主机输出").clicked() {
                                playback.test(&active.media.audio);
                            }
                        });
                    } else {
                        ui.label("正在等待主机音频输出，详见运行日志。");
                    }
                }
            });
        }
        if let Some(index) = remove {
            self.settings.peers.remove(index);
        }
    }

    fn layout_diagram(&mut self, ui: &mut egui::Ui) {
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
        let height = (rect.height() - 20.0) / (max_y - min_y + 3.0);
        let tile = vec2(width.min(125.0), height.min(64.0));
        let middle = rect.center();
        let mut moved = None;
        for (index, (name, column, row, host)) in nodes.into_iter().enumerate() {
            let mut center = middle
                + vec2(
                    (column - (max_x + min_x) * 0.5) * tile.x,
                    (row - (max_y + min_y) * 0.5) * tile.y,
                );
            let size = (tile - vec2(6.0, 6.0)).max(vec2(1.0, 1.0));
            if !host {
                let drag = ui
                    .interact(
                        egui::Rect::from_center_size(center, size),
                        ui.id().with(("move-screen", index)),
                        egui::Sense::drag(),
                    )
                    .on_hover_cursor(egui::CursorIcon::Grab);
                if drag.dragged() || drag.drag_stopped() {
                    let offset = drag.ctx.input(|input| {
                        input
                            .pointer
                            .latest_pos()
                            .zip(input.pointer.press_origin())
                            .map(|(point, origin)| point - origin)
                    });
                    let key = drag.id.with("offset");
                    let offset = drag.ctx.data_mut(|data| {
                        if let Some(offset) = offset {
                            data.insert_temp(key, offset);
                        }
                        let current = data.get_temp::<Vec2>(key).unwrap_or_default();
                        if drag.drag_stopped() {
                            data.remove::<Vec2>(key);
                        }
                        current
                    });
                    center += offset;
                    if drag.drag_stopped() {
                        moved = Some((
                            index - 1,
                            (column + offset.x / tile.x).round().clamp(-12.0, 12.0) as i16,
                            (row + offset.y / tile.y).round().clamp(-12.0, 12.0) as i16,
                        ));
                    }
                }
            }
            let screen = egui::Rect::from_center_size(center, size);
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
        if let Some((index, column, row)) = moved {
            self.settings.peers[index].x = column;
            self.settings.peers[index].y = row;
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn pet_home_settings(&mut self, ui: &mut egui::Ui) {
        use config::{PetHome, PetHomeSide};
        ui.group(|ui| {
            ui.strong("宠物小窝");
            ui.horizontal_wrapped(|ui| {
                for (label, home) in [
                    ("不放", PetHome::None),
                    ("纸箱", PetHome::Box),
                    ("木屋", PetHome::Kennel),
                    ("软垫", PetHome::Cushion),
                ] {
                    ui.selectable_value(&mut self.settings.pet_home, home, label);
                }
            });
            let home = self.settings.pet_home;
            if home != PetHome::None {
                ui.horizontal_wrapped(|ui| {
                    ui.label("桌面底边");
                    for (label, side) in [
                        ("靠左", PetHomeSide::Left),
                        ("居中", PetHomeSide::Center),
                        ("靠右", PetHomeSide::Right),
                    ] {
                        ui.selectable_value(&mut self.settings.pet_home_side, side, label);
                    }
                });
                let key = (home, self.settings.pet_skin);
                if self
                    .pet_home_preview
                    .as_ref()
                    .is_none_or(|(previous, _)| *previous != key)
                {
                    self.pet_home_preview = Some((
                        key,
                        ui.ctx().load_texture(
                            "pet-home-preview",
                            crate::pet::home_sprite(key.0, key.1),
                            egui::TextureOptions::NEAREST,
                        ),
                    ));
                }
                if let Some((_, preview)) = &self.pet_home_preview {
                    ui.horizontal_wrapped(|ui| {
                        ui.image((preview.id(), vec2(108.0, 72.0)));
                        ui.weak("休息预览 · 保存后应用到本机");
                    });
                }
            }
        });
    }

    fn settings_page(&mut self, ui: &mut egui::Ui) {
        heading(ui, "设置", "屏幕、音频和剪贴板权限按本机分别设置。");
        ui.group(|ui| self.input_sharing_control(ui));
        if self.settings.role == Role::Client {
            ui.group(|ui| {
                ui.strong("系统音频共享");
                self.audio_sharing_control(ui);
                ui.weak("默认关闭，断开数据连接后不会自动恢复共享。");
            });
        }
        ui.group(|ui| self.shortcut_settings(ui));
        #[cfg(any(windows, target_os = "macos"))]
        ui.group(|ui| self.pet_reminder_settings(ui));
        #[cfg(any(windows, target_os = "macos"))]
        ui.group(|ui| {
            if ui.button("打开宠物待办").clicked() {
                self.pet_todo.open();
            }
            if ui.button("打开宠物小报").clicked() {
                self.pet_news.open();
            }
            ui.weak("也可从托盘打开，或右键点击正在散步的宠物。");
        });
        #[cfg(any(windows, target_os = "macos"))]
        ui.group(|ui| {
            ui.horizontal_wrapped(|ui| {
                ui.strong("宠物短剧");
                if ui.button("摸鱼半分钟").clicked() {
                    self.play_pet_theater();
                }
            });
            ui.weak("点一下播放一段无声短剧，不需要开启散步。");
            ui.add_enabled_ui(self.active.is_none(), |ui| {
                ui.checkbox(&mut self.settings.pet_theater_peer, "与已配对电脑串演")
                    .on_hover_text(
                        "两端开启并保存，重新连接后可一起演；没有可用的搭档就播单机版。",
                    );
                ui.checkbox(&mut self.settings.pet_movers, "像素搬家队（跨屏彩蛋）")
                    .on_hover_text(
                        "两端开启并保存后重新连接。不用点击，搬家队会偶尔在屏幕边缘出现。",
                    );
                if self.settings.role == Role::Client {
                    ui.checkbox(&mut self.settings.pet_lounge, "宠物休息室（保留搬来的家具）")
                        .on_hover_text("和主机一起开启搬家队，家具会在本机逐件留下。关闭休息室只隐藏，不会清空家具。");
                }
                ui.add_enabled_ui(self.settings.role == Role::Server || self.settings.pet_lounge, |ui| {
                    ui.checkbox(&mut self.settings.pet_cinema, "跨屏放映室（无声默片）")
                        .on_hover_text("两端开启并保存后重新连接。客户端休息室有沙发时，会偶尔自动放映。");
                });
            });
        });
        if self.active.is_some() {
            ui.label("运行中。停止连接后可修改下方设置。");
        }
        ui.add_enabled_ui(self.active.is_none(), |ui| {
            ui.group(|ui| {
                ui.strong("连接模式");
                #[cfg(any(windows, target_os = "macos"))]
                ui.checkbox(&mut self.settings.locate_pointer, "双击 Ctrl 找鼠标");
                #[cfg(any(windows, target_os = "macos"))]
                ui.horizontal_wrapped(|ui| {
                    use config::PetSkin;
                    ui.label("宠物外观");
                    ui.selectable_value(&mut self.settings.pet_skin, PetSkin::Cat, "小猫");
                    ui.selectable_value(&mut self.settings.pet_skin, PetSkin::Dog, "小狗");
                    ui.selectable_value(&mut self.settings.pet_skin, PetSkin::Ducks, "鸭子一家")
                        .on_hover_text("大鸭领着三只小鸭散步，偶尔低头啄一啄或蹦跳追队。");
                });
                #[cfg(any(windows, target_os = "macos"))]
                ui.checkbox(&mut self.settings.desktop_pet, "日常散步");
                #[cfg(any(windows, target_os = "macos"))]
                ui.add_enabled_ui(self.settings.desktop_pet, |ui| {
                    ui.checkbox(&mut self.settings.pet_clickable, "宠物可点击（摸摸头）")
                        .on_hover_text("左键摸摸头，右键打开宠物待办。小窝、提醒和送信动画仍可穿透点击。");
                    self.pet_home_settings(ui);
                });
                #[cfg(any(windows, target_os = "macos"))]
                ui.checkbox(&mut self.settings.pet_delivery, "文件传输送信动画");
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
                    ui.horizontal_wrapped(|ui| {
                        ui.label("主机输出设备");
                        if ui.button("列出 / 刷新设备").clicked() {
                            match audio::outputs() {
                                Ok(outputs) => self.audio_outputs = outputs,
                                Err(error) => self.report(format!("读取输出设备失败：{error:#}")),
                            }
                        }
                        egui::ComboBox::from_id_salt("audio-output")
                            .selected_text(if self.settings.audio_output.is_empty() {
                                "系统默认"
                            } else {
                                &self.settings.audio_output
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.settings.audio_output,
                                    String::new(),
                                    "系统默认",
                                );
                                for name in &self.audio_outputs {
                                    ui.selectable_value(
                                        &mut self.settings.audio_output,
                                        name.clone(),
                                        name,
                                    );
                                }
                            });
                    });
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
                ui.horizontal(|ui| {
                    ui.label("历史最多保留");
                    ui.add(
                        egui::DragValue::new(&mut self.settings.history_limit)
                            .range(1..=config::HISTORY_LIMIT_MAX)
                            .suffix(" 条"),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("历史总容量");
                    ui.checkbox(&mut self.settings.history_capacity_unlimited, "不限总容量");
                    ui.add_enabled(
                        !self.settings.history_capacity_unlimited,
                        egui::DragValue::new(&mut self.settings.history_capacity_mib)
                            .range(1..=config::HISTORY_CAPACITY_MIB_MAX)
                            .suffix(" MiB"),
                    );
                });
                ui.weak("不限总容量时仍按条数保留，历史可能占用更多内存和磁盘。设限时按内容大小计算，超出上限优先淘汰未置顶的旧记录。");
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

    #[cfg(any(windows, target_os = "macos"))]
    fn play_pet_theater(&mut self) {
        if let Err(error) = self.pet.play_theater(
            self.active.as_ref().map(|active| &active.network),
            &self.directory,
        ) {
            self.report(format!("{error:#}"));
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn pet_reminder_settings(&mut self, ui: &mut egui::Ui) {
        ui.strong("宠物提醒");
        ui.weak("仅在本机提醒。无需开启散步，主窗口收起后也会继续计时。");
        let reminders = &mut self.settings.pet_reminders;
        for (label, enabled, minutes) in [
            ("休息提醒", &mut reminders.rest, &mut reminders.rest_minutes),
            (
                "喝水提醒",
                &mut reminders.water,
                &mut reminders.water_minutes,
            ),
        ] {
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(enabled, label);
                ui.add_enabled(
                    *enabled,
                    egui::DragValue::new(minutes)
                        .range(1..=config::PET_REMINDER_MINUTES_MAX)
                        .prefix("每隔 ")
                        .suffix(" 分钟"),
                );
            });
        }
        if ui.button("保存提醒设置").clicked() {
            let mut reminders = *reminders;
            reminders.clamp_minutes();
            let path = self.directory.join("settings.json");
            let result = config::load_settings(&path).and_then(|mut saved| {
                saved.pet_reminders = reminders;
                config::save(&path, &saved)?;
                Ok(crate::pet::configure_reminders(reminders, saved.pet_skin))
            });
            match result {
                Ok(true) => self.report("宠物提醒设置已保存"),
                Ok(false) => self.report("提醒设置已保存，但无法启动桌面提醒。"),
                Err(error) => self.report(format!("无法保存宠物提醒：{error:#}")),
            }
        }
    }

    fn shortcut_settings(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.strong("快捷面板热键");
            let configured = &self.settings.clipboard_shortcut;
            if configured.trim().is_empty() {
                ui.weak("已禁用");
            } else {
                ui.monospace(configured);
                if self.clipboard_hotkey.is_none() {
                    ui.weak("未注册成功");
                }
            }
            if ui.button("录入热键…").clicked() {
                self.shortcut_recording = Some(ShortcutRecording::default());
            }
            for (label, value) in [("恢复默认", crate::shortcut::DEFAULT), ("禁用", "")] {
                if ui.small_button(label).clicked() {
                    match self.save_shortcut(value) {
                        Ok(()) => self.report(if value.is_empty() {
                            "已禁用快捷面板热键"
                        } else {
                            "已恢复默认热键"
                        }),
                        Err(error) => self.report(format!("无法更改快捷面板热键：{error:#}")),
                    }
                }
            }
        });
    }

    fn shortcut_dialog(&mut self, ctx: &Gui) {
        let Some(recording) = &mut self.shortcut_recording else {
            return;
        };
        match ctx.input(|input| crate::shortcut::capture(&input.events)) {
            Some(crate::shortcut::Input::Cancel) => {
                self.shortcut_recording = None;
                return;
            }
            Some(crate::shortcut::Input::Chord(Ok(candidate))) => {
                recording.candidate = Some(candidate);
                recording.error.clear();
            }
            Some(crate::shortcut::Input::Chord(Err(error))) => {
                recording.candidate = None;
                recording.error = error.to_string();
            }
            None => {}
        }
        let modal =
            egui::Modal::new(egui::Id::new("clipboard-shortcut-recording")).show(ctx, |ui| {
                ui.heading("录入快捷面板热键");
                ui.label("按下组合键，例如 Ctrl+Alt+V；先松开普通键，再松开修饰键。Esc 取消。");
                ui.monospace(recording.candidate.as_deref().unwrap_or("等待按键…"));
                if !recording.error.is_empty() {
                    ui.colored_label(Color32::LIGHT_RED, &recording.error);
                }
                ui.horizontal(|ui| {
                    let save = ui
                        .add_enabled(recording.candidate.is_some(), egui::Button::new("保存热键"))
                        .clicked();
                    (save, ui.button("取消").clicked())
                })
                .inner
            });
        if modal.inner.1 || modal.backdrop_response.clicked() {
            self.shortcut_recording = None;
        } else if modal.inner.0
            && let Some(candidate) = recording.candidate.clone()
        {
            match self.save_shortcut(&candidate) {
                Ok(()) => {
                    self.shortcut_recording = None;
                    self.report(format!("快捷面板热键已设为 {candidate}"));
                }
                Err(error) => {
                    if let Some(recording) = &mut self.shortcut_recording {
                        recording.error = format!("{error:#}");
                    }
                }
            }
        }
    }

    fn clipboard_page(&mut self, ui: &mut egui::Ui) {
        heading(
            ui,
            "剪贴板",
            "整理历史和常用片段。全局快捷面板的热键可在设置中修改。",
        );
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.clip_tab, ClipTab::History, "历史记录");
            ui.selectable_value(&mut self.clip_tab, ClipTab::Favorites, "收藏夹");
            ui.selectable_value(&mut self.clip_tab, ClipTab::Developer, "开发工具");
        });
        ui.add_space(8.0);
        match self.clip_tab {
            ClipTab::Favorites => return self.favorites_page(ui),
            ClipTab::Developer => {
                if let Some(output) = self.dev_clipboard.show(ui) {
                    self.copy_developer_output(output);
                }
                return;
            }
            ClipTab::History => {}
        }
        ui.horizontal(|ui| {
            let search = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .desired_width(310.0)
                    .hint_text("搜索内容、类型或设备"),
            );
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
        let indices = Self::history_matches(&self.history, &self.query);
        self.history_rows(ui, indices);
    }

    fn favorites_page(&mut self, ui: &mut egui::Ui) {
        let Some(favorites) = &mut self.favorites else {
            ui.label("收藏夹读取失败，原文件未覆盖。请查看运行日志。");
            return;
        };
        ui.weak("纯文本片段仅保存在本机，不受历史容量或清空操作影响。");
        if let Some(draft) = &mut self.favorite_draft {
            ui.group(|ui| {
                ui.strong(if draft.editing.is_some() {
                    "编辑片段"
                } else {
                    "新建片段"
                });
                let name = ui.add(
                    egui::TextEdit::singleline(&mut draft.name)
                        .hint_text("给片段起个名字")
                        .char_limit(80),
                );
                if !name.has_focus() && ui.memory(|memory| memory.focused().is_none()) {
                    name.request_focus();
                }
                ui.add(
                    egui::TextEdit::multiline(&mut draft.text)
                        .hint_text("输入常用命令、SQL 或其他文本")
                        .desired_width(f32::INFINITY)
                        .desired_rows(4)
                        .char_limit(crate::favorites::MAX_TEXT_BYTES),
                );
                if !draft.error.is_empty() {
                    ui.colored_label(Color32::LIGHT_RED, &draft.error);
                }
            });
            let mut close = false;
            let mut saved = false;
            ui.horizontal(|ui| {
                if ui.button("保存片段").clicked() {
                    match favorites.put(&self.directory, draft.editing, &draft.name, &draft.text) {
                        Ok(()) => {
                            close = true;
                            saved = true;
                        }
                        Err(error) => draft.error = format!("{error:#}"),
                    }
                }
                close |= ui.button("取消").clicked();
            });
            if close {
                self.favorite_draft = None;
            }
            if saved {
                self.favorite_query.clear();
                self.report("片段已保存到收藏夹。");
            }
            return;
        }
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.favorite_query)
                    .desired_width(310.0)
                    .hint_text("搜索片段名称或内容"),
            );
            if ui.button("新建片段").clicked() {
                self.favorite_draft = Some(FavoriteDraft::default());
                self.delete_favorite = None;
            }
        });
        let matches = favorites.matches(&self.favorite_query);
        if matches.is_empty() {
            ui.label(if favorites.entries().is_empty() {
                "还没有收藏。可以新建片段，也可以从历史记录收藏文本。"
            } else {
                "没有匹配的收藏。"
            });
        }
        let mut copy = None;
        let mut remove = None;
        for index in matches {
            let favorite = &favorites.entries()[index];
            ui.group(|ui| {
                ui.strong(&favorite.name);
                ui.weak(Self::text_summary(&favorite.text))
                    .on_hover_ui(|ui| Self::favorite_preview(ui, &favorite.text));
                ui.horizontal_wrapped(|ui| {
                    if ui.small_button("复制").clicked() {
                        copy = Some(favorite.clip());
                    }
                    if ui.small_button("编辑").clicked() {
                        self.favorite_draft = Some(FavoriteDraft {
                            editing: Some(index),
                            name: favorite.name.clone(),
                            text: favorite.text.to_string(),
                            ..Default::default()
                        });
                        self.delete_favorite = None;
                    }
                    if self.delete_favorite == Some(index) {
                        if ui.small_button("确认删除").clicked() {
                            remove = Some(index);
                        }
                        if ui.small_button("取消").clicked() {
                            self.delete_favorite = None;
                        }
                    } else if ui.small_button("删除").clicked() {
                        self.delete_favorite = Some(index);
                    }
                });
            });
        }
        if let Some(index) = remove {
            match favorites.remove(&self.directory, index) {
                Ok(()) => {
                    self.delete_favorite = None;
                    self.report("已删除收藏片段。");
                }
                Err(error) => self.report(format!("无法删除收藏：{error:#}")),
            }
        }
        if let Some(clip) = copy {
            self.copy_clip(clip);
        }
    }

    fn favorite_preview(ui: &mut egui::Ui, text: &str) {
        ui.set_max_width(420.0);
        let sample: String = text.chars().take(800).collect();
        ui.label(RichText::new(&sample).monospace());
        if sample.len() < text.len() {
            ui.weak("预览已截断，复制时保留完整内容。");
        }
    }

    fn copy_clip(&mut self, clip: Arc<crate::wire::Clip>) {
        match self
            .desktop
            .as_ref()
            .context("无法打开系统剪贴板")
            .and_then(|worker| worker.copy(clip, None))
        {
            Ok(()) => self.report("正在复制到系统剪贴板…"),
            Err(error) => self.report(format!("复制失败：{error:#}")),
        }
    }

    fn copy_developer_output(&mut self, output: String) {
        if let Err(error) = self
            .desktop
            .as_ref()
            .context("无法打开系统剪贴板")
            .and_then(|worker| worker.copy_developer_text(output))
        {
            self.report(format!("复制失败：{error:#}"));
        }
    }

    fn history_matches(history: &History, search: &str) -> Vec<usize> {
        let query = search.trim().to_lowercase();
        let mut indices: Vec<_> = history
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
                        ClipKind::Files => {
                            crate::file_clip::entries(&entry.clip.data).is_ok_and(|files| {
                                files
                                    .iter()
                                    .any(|(name, _)| name.to_lowercase().contains(&query))
                            })
                        }
                        ClipKind::Image => false,
                    }
            })
            .map(|(index, _)| index)
            .collect();
        indices.sort_by_key(|index| !history.entries[*index].pinned);
        indices
    }

    fn quick_panel(&mut self, ctx: &Gui) {
        if !self.quick.open {
            return;
        }
        let id = ViewportId::from_hash_of("eryflow-quick-clipboard");
        let builder = ViewportBuilder::default()
            .with_title("EryFlow · 快捷剪贴板")
            .with_inner_size(self.quick.initial_size.unwrap_or(QuickPanel::DEFAULT_SIZE))
            .with_min_inner_size(QuickPanel::MIN_SIZE)
            .with_resizable(true)
            .with_taskbar(false)
            .with_window_level(WindowLevel::AlwaysOnTop)
            .with_active(true);
        ctx.show_viewport_immediate(id, builder, |panel, class| {
            if class != egui::ViewportClass::Embedded {
                panel.input(|input| self.quick.remember_size(input.viewport()));
            }
            if panel.input(|input| {
                input.viewport().close_requested() || input.key_pressed(egui::Key::Escape)
            }) {
                self.quick.open = false;
                self.quick.developer = dev_clipboard::Panel::default();
                return;
            }
            egui::TopBottomPanel::top("quick-search").show(panel, |ui| {
                ui.horizontal(|ui| {
                    let previous = self.quick.tab;
                    ui.selectable_value(&mut self.quick.tab, ClipTab::History, "历史");
                    ui.selectable_value(&mut self.quick.tab, ClipTab::Favorites, "收藏夹");
                    ui.selectable_value(&mut self.quick.tab, ClipTab::Developer, "开发工具");
                    if previous != self.quick.tab {
                        self.quick.selected = 0;
                        self.quick.focus = true;
                        self.quick.error.clear();
                    }
                });
                if self.quick.tab == ClipTab::Developer {
                    if self.quick.focus {
                        panel.send_viewport_cmd(ViewportCommand::Focus);
                        self.quick.focus = false;
                    }
                    return;
                }
                let search = ui.add(
                    egui::TextEdit::singleline(&mut self.quick.query)
                        .desired_width(f32::INFINITY)
                        .hint_text(match self.quick.tab {
                            ClipTab::History => "搜索内容、文件名、类型或设备",
                            ClipTab::Favorites => "搜索收藏名称或内容",
                            ClipTab::Developer => unreachable!(),
                        }),
                );
                if self.quick.focus {
                    panel.send_viewport_cmd(ViewportCommand::Focus);
                    search.request_focus();
                    self.quick.focus = false;
                }
                if search.changed() {
                    self.quick.selected = 0;
                }
            });
            if self.quick.tab == ClipTab::Developer {
                egui::CentralPanel::default().show(panel, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        if let Some(output) = self.quick.developer.show(ui) {
                            self.copy_developer_output(output);
                        }
                    });
                });
                return;
            }
            egui::TopBottomPanel::bottom("quick-help").show(panel, |ui| {
                if self.quick.copying {
                    ui.label("正在写入系统剪贴板…");
                } else if !self.quick.error.is_empty() {
                    ui.colored_label(egui::Color32::LIGHT_RED, &self.quick.error);
                } else {
                    ui.weak("↑ ↓ 选择　Enter / 单击复制　Esc 关闭");
                }
            });
            let tab = self.quick.tab;
            let indices = match tab {
                ClipTab::History => Self::history_matches(&self.history, &self.quick.query),
                ClipTab::Favorites => self
                    .favorites
                    .as_ref()
                    .map_or_else(Vec::new, |items| items.matches(&self.quick.query)),
                ClipTab::Developer => unreachable!(),
            };
            let down = panel.input(|input| input.key_pressed(egui::Key::ArrowDown));
            let up = panel.input(|input| input.key_pressed(egui::Key::ArrowUp));
            let last = indices.len().saturating_sub(1);
            self.quick.selected = self.quick.selected.min(last);
            if down {
                self.quick.selected = (self.quick.selected + 1).min(last);
            }
            if up {
                self.quick.selected = self.quick.selected.saturating_sub(1);
            }
            let mut pick = panel
                .input(|input| input.key_pressed(egui::Key::Enter))
                .then(|| indices.get(self.quick.selected).copied())
                .flatten();
            let mut inspect = None;
            egui::CentralPanel::default().show(panel, |ui| {
                if indices.is_empty() {
                    ui.weak(match tab {
                        ClipTab::History if self.history.entries.is_empty() => "还没有历史记录",
                        ClipTab::Favorites if self.favorites.is_none() => "无法读取收藏夹",
                        ClipTab::Favorites
                            if self
                                .favorites
                                .as_ref()
                                .is_some_and(|items| items.entries().is_empty()) =>
                        {
                            "还没有收藏，请在主窗口添加片段"
                        }
                        _ => "没有匹配的结果",
                    });
                    return;
                }
                let row_height = 44.0;
                let mut scroll = egui::ScrollArea::vertical().auto_shrink([false, false]);
                if down || up {
                    let stride = row_height + ui.spacing().item_spacing.y;
                    scroll = scroll.vertical_scroll_offset(
                        (self.quick.selected as f32 * stride - ui.available_height() * 0.5)
                            .max(0.0),
                    );
                }
                scroll.show_rows(ui, row_height, indices.len(), |ui, rows| {
                    for row in rows {
                        let index = indices[row];
                        if tab == ClipTab::Favorites {
                            let Some(favorite) = self
                                .favorites
                                .as_ref()
                                .and_then(|items| items.entries().get(index))
                            else {
                                continue;
                            };
                            if ui
                                .add_sized(
                                    [ui.available_width(), row_height],
                                    egui::Button::new(format!(
                                        "{}  ·  {}",
                                        favorite.name,
                                        Self::text_summary(&favorite.text)
                                    ))
                                    .selected(row == self.quick.selected)
                                    .truncate(),
                                )
                                .on_hover_ui(|ui| Self::favorite_preview(ui, &favorite.text))
                                .clicked()
                            {
                                pick = Some(index);
                            }
                            continue;
                        }
                        let entry = &self.history.entries[index];
                        let pin = if entry.pinned { "★ " } else { "" };
                        let label = if entry.clip.kind == ClipKind::Image {
                            format!("{pin}图片")
                        } else {
                            format!(
                                "{pin}{}  ·  {}",
                                kind(entry.clip.kind),
                                Self::history_preview(entry)
                            )
                        };
                        let button =
                            match self
                                .clipboard_previews
                                .image(ui, &entry.clip, vec2(68.0, 32.0))
                            {
                                Some(image) => egui::Button::new((image, label)),
                                None => egui::Button::new(label),
                            };
                        let response = ui
                            .add_sized(
                                [ui.available_width(), row_height],
                                button.selected(row == self.quick.selected).truncate(),
                            )
                            .on_hover_ui(|ui| self.clipboard_previews.show_hover(ui, &entry.clip));
                        if response.clicked() {
                            pick = Some(index);
                        }
                        if dev_clipboard::Panel::accepts(&entry.clip) {
                            response.context_menu(|ui| {
                                if ui.button("用开发工具打开").clicked() {
                                    inspect = Some(index);
                                    ui.close();
                                }
                            });
                        }
                    }
                });
            });
            if let Some(index) = inspect {
                self.quick.developer.load(&self.history.entries[index].clip);
                self.quick.tab = ClipTab::Developer;
                return;
            }
            if !self.quick.copying
                && let Some(clip) = pick.and_then(|index| match tab {
                    ClipTab::History => self
                        .history
                        .entries
                        .get(index)
                        .map(|entry| entry.clip.clone()),
                    ClipTab::Favorites => self
                        .favorites
                        .as_ref()?
                        .entries()
                        .get(index)
                        .map(|entry| entry.clip()),
                    ClipTab::Developer => unreachable!(),
                })
            {
                match self
                    .desktop
                    .as_ref()
                    .context("无法打开系统剪贴板")
                    .and_then(|worker| worker.quick_copy(clip, self.quick.generation))
                {
                    Ok(()) => self.quick.copying = true,
                    Err(error) => self.quick.error = format!("复制失败：{error:#}"),
                }
            }
        });
    }

    fn history_rows(&mut self, ui: &mut egui::Ui, indices: Vec<usize>) {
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
        let mut favorite = None;
        let mut inspect = None;
        for (row, index) in indices.into_iter().enumerate() {
            let entry = &mut self.history.entries[index];
            let snippet = Self::history_preview(entry);
            ui.group(|ui| {
                let title = RichText::new(snippet).strong();
                let mut button =
                    match self
                        .clipboard_previews
                        .image(ui, &entry.clip, vec2(88.0, 46.0))
                    {
                        Some(image) => egui::Button::new((image, title)),
                        None => egui::Button::new(title),
                    };
                if entry.clip.kind == ClipKind::Image {
                    button = button.min_size(vec2(0.0, 56.0));
                }
                let row_response = ui
                    .add(button.selected(row == self.selected).wrap())
                    .on_hover_ui(|ui| self.clipboard_previews.show_hover(ui, &entry.clip));
                if row_response.clicked() {
                    self.selected = row;
                }
                if row_response.double_clicked() {
                    copy = Some(index);
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.small_button("复制").clicked() {
                        copy = Some(index);
                    }
                    if entry.clip.kind == ClipKind::Text
                        && ui
                            .add_enabled(
                                dev_clipboard::Panel::accepts(&entry.clip),
                                egui::Button::new("开发工具…").small(),
                            )
                            .on_disabled_hover_text("最多 128 KiB 纯文本")
                            .clicked()
                    {
                        inspect = Some(index);
                    }
                    if entry.clip.kind == ClipKind::Text
                        && self.favorites.is_some()
                        && ui
                            .add_enabled(
                                entry.clip.data.len() <= crate::favorites::MAX_TEXT_BYTES,
                                egui::Button::new("收藏…").small(),
                            )
                            .on_disabled_hover_text("每条收藏最多 64 KiB")
                            .clicked()
                    {
                        favorite = Some(index);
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
        if let Some(index) = copy {
            self.copy_clip(self.history.entries[index].clip.clone());
        }
        if let Some(index) = inspect {
            self.dev_clipboard.load(&self.history.entries[index].clip);
            self.clip_tab = ClipTab::Developer;
        }
        if let Some(index) = favorite {
            let text = String::from_utf8_lossy(&self.history.entries[index].clip.data);
            self.favorite_draft = Some(FavoriteDraft {
                name: text
                    .split_whitespace()
                    .flat_map(|word| word.chars().chain([' ']))
                    .take(32)
                    .collect::<String>()
                    .trim_end()
                    .into(),
                text: text.into_owned(),
                ..Default::default()
            });
            self.delete_favorite = None;
            self.clip_tab = ClipTab::Favorites;
        }
        if let Some(index) = remove {
            self.history.entries.remove(index);
            self.history_dirty = Some(Instant::now());
        }
    }
}

impl App {
    fn history_preview(entry: &clipboard::Entry) -> String {
        match entry.clip.kind {
            ClipKind::Image => "图片 · 悬停预览".into(),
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
            ClipKind::Html => crate::html_text::summary(&String::from_utf8_lossy(&entry.clip.data)),
            ClipKind::Text => Self::text_summary(&String::from_utf8_lossy(&entry.clip.data)),
        }
    }

    fn text_summary(text: &str) -> String {
        text.split_whitespace()
            .flat_map(|word| word.chars().chain([' ']))
            .take(94)
            .collect()
    }
}

impl Drop for App {
    fn drop(&mut self) {
        #[cfg(any(windows, target_os = "macos"))]
        unsafe {
            ery_locator_stop()
        };
        #[cfg(any(windows, target_os = "macos"))]
        drop(self.tray.take());
        self.stop();
        self.finish_history_save();
        if self.history_dirty.is_some() {
            self.flush_history();
            self.finish_history_save();
        }
    }
}

#[cfg(target_os = "macos")]
fn refresh_main_surface(ctx: &Gui, frame: &eframe::Frame) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    unsafe extern "C" {
        fn ery_refresh_main_surface(view: *mut std::ffi::c_void) -> bool;
    }

    let Ok(window) = frame.window_handle() else {
        return;
    };
    if let RawWindowHandle::AppKit(handle) = window.as_raw()
        && unsafe { ery_refresh_main_surface(handle.ns_view.as_ptr()) }
    {
        ctx.request_repaint();
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &Gui, frame: &mut eframe::Frame) {
        #[cfg(target_os = "macos")]
        refresh_main_surface(ctx, frame);
        let root_visible = !ctx.input(|input| input.viewport().minimized == Some(true));
        #[cfg(any(windows, target_os = "macos"))]
        let mut root_visible = root_visible;
        #[cfg(windows)]
        let forwarded_file = crate::shell_send::take_file();
        #[cfg(windows)]
        if let Some(path) = forwarded_file.as_ref() {
            self.open_file_send(path.clone());
            ctx.send_viewport_cmd(ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        }
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(tray) = &self.tray {
            root_visible &= !tray.handle_close(ctx) && !tray.root_hidden();
            if tray.take_port_lookup_request() {
                self.port_lookup.open();
            }
            if tray.take_inbox_request() {
                self.page = Page::Inbox;
            }
            if tray.take_pet_todo_request() {
                self.pet_todo.open();
            }
            if tray.take_pet_news_request() {
                self.pet_news.open();
            }
            if tray.take_theater_request() {
                self.play_pet_theater();
            }
        }
        #[cfg(any(windows, target_os = "macos"))]
        if self
            .tray
            .as_ref()
            .is_some_and(crate::tray::Tray::take_audio_request)
        {
            self.toggle_audio_sharing();
        }
        #[cfg(windows)]
        if forwarded_file.is_some() {
            root_visible = true;
        }
        #[cfg(any(windows, target_os = "macos"))]
        if let Err(error) = self
            .pet
            .update_lounge(self.active.as_ref().map(|active| &active.network))
        {
            self.log(format!("宠物休息室：{error:#}"));
        }
        self.tick(ctx);
        #[cfg(any(windows, target_os = "macos"))]
        if let Err(error) = self
            .pet
            .update_movers(self.active.as_ref().map(|active| &active.network))
        {
            self.log(format!("像素搬家队无法显示：{error:#}"));
        }
        #[cfg(any(windows, target_os = "macos"))]
        if let Err(error) = self
            .pet
            .update_cinema(self.active.as_ref().map(|active| &active.network))
        {
            self.log(format!("跨屏放映室无法显示：{error:#}"));
        }
        #[cfg(any(windows, target_os = "macos"))]
        self.update_pet_overlay();
        let file = self
            .active
            .as_ref()
            .map(|active| active.network.files.view());
        let pending_file = file.as_ref().is_some_and(|view| view.pending);
        let inbox_count = self.pair_inbox.len() + usize::from(pending_file);
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(tray) = &mut self.tray {
            tray.update_inbox_count(inbox_count);
        }
        self.clipboard_previews.begin_pass();
        self.clipboard_previews.collect(ctx);
        if root_visible {
            self.draw_root(ctx, frame, file.as_ref(), inbox_count);
            self.shortcut_dialog(ctx);
        }
        #[cfg(any(windows, target_os = "macos"))]
        {
            let sharing = self.audio_sharing();
            if let Some(tray) = &mut self.tray {
                tray.update_audio_sharing(sharing);
            }
        }
        self.fullscreen(ctx);
        self.remote_windows(ctx);
        self.quick_panel(ctx);
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(text) = self.port_lookup.show(ctx) {
            self.copy_clip(Arc::new(crate::wire::Clip {
                kind: ClipKind::Text,
                data: text.into_bytes(),
            }));
        }
        self.clipboard_previews.end_pass(
            (root_visible && self.page == Page::Clipboard && self.clip_tab == ClipTab::History)
                || (self.quick.open && self.quick.tab == ClipTab::History),
        );
        #[cfg(any(windows, target_os = "macos"))]
        {
            if self.pet.take_todo_request() {
                self.pet_todo.open();
            }
            self.pet_news.tick(ctx);
            let unread = self.pet_news.unread();
            crate::pet::set_news_badge(unread > 0);
            if let Some(tray) = &mut self.tray {
                tray.update_pet_news_count(unread);
            }
            if self.pet_todo.show(ctx, self.settings.pet_skin, unread) {
                self.pet_news.open();
            }
            self.pet_news.show(ctx);
        }
        ctx.request_repaint_after(if self.mirror_target.is_some() {
            Duration::from_millis(30)
        } else if !root_visible {
            self.background_refresh_delay()
        } else if self.active.is_some() {
            Duration::from_millis(80)
        } else {
            Duration::from_millis(200)
        });
    }
}

impl App {
    fn background_refresh_delay(&self) -> Duration {
        let interval = Duration::from_millis(350);
        if self.desktop.is_none() || self.pending_poll.is_some() {
            return interval;
        }
        interval
            .saturating_sub(self.last_clip.elapsed())
            .max(Duration::from_millis(20))
    }

    fn draw_root(
        &mut self,
        ctx: &Gui,
        frame: &mut eframe::Frame,
        file: Option<&crate::transfer::View>,
        inbox_count: usize,
    ) {
        let compact = ctx.screen_rect().width() < 940.0;
        let pending_file = file.is_some_and(|view| view.pending);
        let inbox = inbox_label(inbox_count);
        let pages = [
            (Page::Devices, "设备与布局"),
            (Page::Remote, "远程桌面"),
            (Page::Inbox, inbox.as_str()),
            (Page::Clipboard, "剪贴板"),
            (
                Page::Files,
                if pending_file {
                    "文件传输 · 待接收"
                } else {
                    "文件传输"
                },
            ),
            (Page::Settings, "设置"),
            (Page::Logs, "运行日志"),
        ];
        if compact {
            egui::TopBottomPanel::top("compact_navigation").show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("EryFlow").strong().color(ACCENT));
                    for (page, name) in pages {
                        ui.selectable_value(&mut self.page, page, name);
                    }
                });
            });
        } else {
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
                    for (page, name) in pages {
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
        }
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
                    .inner_margin(egui::Margin::same(if compact { 14 } else { 22 })),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt(("page-content", self.page))
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.page {
                        Page::Devices => self.devices(ui, file_drag_position(ctx, frame)),
                        Page::Remote => self.remote_page(ui),
                        Page::Inbox => self.inbox_page(ui, file),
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
    }
}

struct RadarNode {
    key: String,
    name: String,
    online: bool,
    host: bool,
}

impl RadarNode {
    fn label(&self) -> String {
        format!(
            "{} · {}",
            self.name,
            if self.online {
                "在线 · 可投递"
            } else {
                "附近发现"
            }
        )
    }
}

fn file_drag_position(ctx: &Gui, _frame: &eframe::Frame) -> Option<egui::Pos2> {
    if !ctx
        .input(|input| !input.raw.hovered_files.is_empty() || !input.raw.dropped_files.is_empty())
    {
        return None;
    }
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows_sys::Win32::{
            Foundation::POINT, Graphics::Gdi::ScreenToClient, UI::WindowsAndMessaging::GetCursorPos,
        };
        let RawWindowHandle::Win32(handle) = _frame.window_handle().ok()?.as_raw() else {
            return None;
        };
        let mut point = POINT::default();
        if unsafe {
            GetCursorPos(&mut point) != 0 && ScreenToClient(handle.hwnd.get() as _, &mut point) != 0
        } {
            return Some(pos2(point.x as f32, point.y as f32) / ctx.pixels_per_point());
        }
        None
    }
    #[cfg(not(windows))]
    ctx.pointer_hover_pos()
}

fn discovery_radar(
    ui: &mut egui::Ui,
    devices: &[RadarNode],
    selection: &mut Option<String>,
    drop_position: Option<egui::Pos2>,
) -> Option<String> {
    use std::f32::consts::TAU;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 206.0), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return None;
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
        format!(
            "在线 {} 台 · 附近发现 {} 台",
            devices.iter().filter(|node| node.online).count(),
            devices.iter().filter(|node| !node.online).count()
        ),
        egui::FontId::proportional(12.0),
        MUTED,
    );
    let node_point = |index: usize| {
        let angle = index as f32 * 2.39996 - 0.8;
        center + Vec2::angled(angle) * radius * (0.52 + (index % 3) as f32 * 0.16)
    };
    let target = drop_position
        .filter(|pos| rect.intersect(ui.clip_rect()).contains(*pos))
        .and_then(|pos| {
            devices
                .iter()
                .enumerate()
                .map(|(index, node)| (node, pos.distance(node_point(index))))
                .filter(|(_, distance)| *distance <= 23.0)
                .min_by(|left, right| left.1.total_cmp(&right.1))
                .and_then(|(node, _)| node.online.then_some(node))
        });
    for (index, device) in devices.iter().enumerate() {
        let key = &device.key;
        let angle = index as f32 * 2.39996 - 0.8;
        let point = node_point(index);
        let color = if device.online {
            ACCENT
        } else if device.host {
            Color32::from_rgb(191, 169, 245)
        } else {
            Color32::from_rgb(122, 185, 255)
        };
        let response = ui
            .interact(
                egui::Rect::from_center_size(point, vec2(22.0, 22.0)),
                ui.id().with(("radar-node", key)),
                egui::Sense::click(),
            )
            .on_hover_text(device.label());
        if target.is_some_and(|node| &node.key == key) {
            painter.circle_stroke(point, 19.0, (2.0, ACCENT));
            painter.text(
                rect.center_bottom() - vec2(0.0, 5.0),
                egui::Align2::CENTER_BOTTOM,
                format!("松开以选择 {}", device.name),
                egui::FontId::proportional(14.0),
                TEXT,
            );
        }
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
    target.map(|node| node.name.clone())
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
fn file_size(bytes: u64) -> String {
    for (unit, scale) in [("GiB", 1_u64 << 30), ("MiB", 1 << 20), ("KiB", 1 << 10)] {
        if bytes >= scale {
            return format!("{:.1} {unit}", bytes as f64 / scale as f64);
        }
    }
    format!("{bytes} B")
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
                id: monitor.id().ok()?,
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
    if let Some(font) = crate::system_font::cjk() {
        fonts.font_data.insert("system-cjk".into(), Arc::new(font));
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
