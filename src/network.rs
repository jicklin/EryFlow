use crate::{
    config::{ClipPolicy, Role, Settings, normalize_pin},
    identity::{Identity, fingerprint},
    transfer::{Command, Transfers},
    wire::{self, Clip, FileMsg, Packet},
};
use anyhow::{Context, Result, ensure};
use rustls::pki_types::ServerName;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpStream},
    sync::{mpsc as queue, watch},
    task::JoinSet,
    time::{interval, sleep, timeout},
};
use tokio_rustls::{TlsAcceptor, TlsConnector};

const VERSION: u16 = 3;
const DEADLINE: Duration = Duration::from_secs(10);

pub enum Event {
    Status(String),
    Connected(String),
    Disconnected(String),
    Clipboard(String, Arc<Clip>),
    ScreenError(String, String),
}

#[derive(Default)]
pub struct Media {
    pub screen: Mutex<Option<(String, Vec<u8>)>>,
    pub audio: Arc<crate::audio::Mixer>,
}

#[derive(Clone)]
struct Link {
    id: u64,
    out: queue::Sender<Packet>,
    media: queue::Sender<Packet>,
    screen: watch::Sender<Option<Vec<u8>>>,
    screen_requested: watch::Sender<bool>,
    policy: ClipPolicy,
}
type Links = Arc<Mutex<HashMap<String, Link>>>;

struct Session {
    settings: Settings,
    links: Links,
    events: mpsc::SyncSender<Event>,
    media: Arc<Media>,
    capture: watch::Sender<bool>,
    active: Arc<Mutex<Option<String>>>,
    devices: watch::Sender<Vec<String>>,
    file_in: mpsc::SyncSender<Command>,
}

pub struct Network {
    pub files: Transfers,
    session: Arc<Session>,
    pub events: mpsc::Receiver<Event>,
    pub capture: watch::Receiver<bool>,
    stop: watch::Sender<bool>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Network {
    pub fn start(settings: Settings, identity: &Identity, media: Arc<Media>) -> Result<Self> {
        let server = (settings.role == Role::Server)
            .then(|| {
                identity.server(
                    settings
                        .peers
                        .iter()
                        .filter_map(|peer| normalize_pin(&peer.fingerprint))
                        .collect(),
                )
            })
            .transpose()?;
        let client = (settings.role == Role::Client)
            .then(|| {
                identity
                    .client(normalize_pin(&settings.server_fingerprint).context("缺少主机指纹")?)
            })
            .transpose()?;
        let address = format!("{}:{}", settings.bind, settings.data_port);
        let listener = if server.is_some() {
            let listener = std::net::TcpListener::bind(&address)
                .with_context(|| format!("无法监听 {address}"))?;
            listener.set_nonblocking(true)?;
            Some(listener)
        } else {
            None
        };
        let (events_tx, events) = mpsc::sync_channel(24);
        let (stop, cancelled) = watch::channel(false);
        let (capture_tx, capture) = watch::channel(false);
        let (file_in, requests) = mpsc::sync_channel(16);
        let session = Arc::new(Session {
            devices: watch::channel(Vec::new()).0,
            file_in: file_in.clone(),
            settings,
            links: Default::default(),
            events: events_tx,
            media,
            capture: capture_tx,
            active: Default::default(),
        });
        let weak = Arc::downgrade(&session);
        let files = Transfers::start(file_in, requests, move |to, id, msg| {
            let session = weak.upgrade().context("连接已关闭")?;
            session.send_file(&session.settings.name, to, id, msg)
        })?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let worker = std::thread::spawn({
            let session = session.clone();
            move || {
                runtime.block_on(async {
                let service = async {
                    match (server, client, listener) {
                        (Some(config), _, Some(listener)) => session.clone().listen(TlsAcceptor::from(Arc::new(config)), TcpListener::from_std(listener)?).await,
                        (_, Some(config), _) => session.clone().reconnect(TlsConnector::from(Arc::new(config))).await,
                        _ => Ok(()),
                    }
                };
                let mut cancelled = cancelled;
                tokio::select! {
                    result = service => if let Err(error) = result { session.emit(Event::Status(format!("连接服务错误：{error:#}"))); },
                    _ = cancelled.changed() => {},
                }
            });
            }
        });
        Ok(Self {
            files,
            session,
            events,
            capture,
            stop,
            worker: Some(worker),
        })
    }

    pub fn clipboard(&self, clip: Arc<Clip>) {
        if clip.allowed(&self.session.settings.clip) {
            self.session
                .distribute(&self.session.settings.name, clip, None);
        }
    }

    pub fn file_targets(&self) -> Vec<String> {
        self.session
            .devices
            .borrow()
            .iter()
            .filter(|name| *name != &self.session.settings.name)
            .cloned()
            .collect()
    }

    pub fn select_screen(&self, name: Option<String>) {
        let mut active = self.session.active.lock().unwrap();
        if *active == name {
            return;
        }
        *active = name;
        *self.session.media.screen.lock().unwrap() = None;
        for (peer, link) in self.session.links.lock().unwrap().iter() {
            link.screen_requested.send_if_modified(|requested| {
                let previous = *requested;
                *requested = active.as_ref() == Some(peer);
                previous != *requested
            });
        }
    }

    pub fn media_sender(&self) -> MediaSender {
        MediaSender(self.session.clone())
    }
}
impl Drop for Network {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        self.session.capture.send_replace(false);
        self.session.media.audio.clear();
    }
}

#[derive(Clone)]
pub struct MediaSender(Arc<Session>);
impl MediaSender {
    pub fn send(&self, packet: Packet) {
        if self.0.settings.role != Role::Client {
            return;
        }
        if let Some(link) = self.0.links.lock().unwrap().values().next() {
            match packet {
                Packet::Screen(frame) if *self.0.capture.borrow() => {
                    link.screen.send_replace(Some(frame));
                }
                Packet::Audio(_) => {
                    let _ = link.media.try_send(packet);
                }
                Packet::ScreenError(_) => {
                    let _ = link.out.try_send(packet);
                }
                _ => {}
            }
        }
    }
}

impl Session {
    fn send_file(&self, from: &str, to: &str, id: u64, msg: FileMsg) -> Result<()> {
        let links = self.links.lock().unwrap();
        let link = if self.settings.role == Role::Server {
            links.get(to)
        } else {
            links.values().next()
        }
        .context("目标电脑未连接")?;
        link.out
            .try_send(Packet::File {
                from: from.into(),
                to: to.into(),
                id,
                msg,
            })
            .map_err(|_| anyhow::anyhow!("目标电脑正忙或已断开"))
    }

    fn update_devices(&self, links: &HashMap<String, Link>) {
        if self.settings.role == Role::Server {
            let mut names: Vec<_> = links
                .keys()
                .cloned()
                .chain([self.settings.name.clone()])
                .collect();
            names.sort();
            self.devices.send_replace(names);
        }
    }
    fn emit(&self, event: Event) {
        let _ = self.events.try_send(event);
    }

    async fn listen(self: Arc<Self>, acceptor: TlsAcceptor, listener: TcpListener) -> Result<()> {
        let address = listener.local_addr()?;
        self.emit(Event::Status(format!("数据服务监听 {address}")));
        let mut tasks = JoinSet::new();
        loop {
            tokio::select! {
                result = listener.accept(), if tasks.len() < 20 => {
                    let (socket, _) = result?;
                    let session = self.clone(); let acceptor = acceptor.clone();
                    tasks.spawn(async move {
                        let result = async {
                            socket.set_nodelay(true)?;
                            let mut tls = timeout(DEADLINE, acceptor.accept(socket)).await??;
                            let cert = tls.get_ref().1.peer_certificates().and_then(|list| list.first()).context("缺少设备证书")?;
                            let pin = fingerprint(cert);
                            let peer = session.settings.peers.iter().find(|peer| normalize_pin(&peer.fingerprint).as_ref() == Some(&pin)).context("设备未配对")?;
                            let name = session.hello(&mut tls).await?;
                            ensure!(name == peer.name, "证书对应的设备名应为 {}，而不是 {name}", peer.name);
                            session.link(tls, name).await
                        }.await;
                        if let Err(error) = result { session.emit(Event::Status(format!("客户端连接结束：{error:#}"))); }
                    });
                }
                _ = tasks.join_next(), if !tasks.is_empty() => {},
            }
        }
    }

    async fn reconnect(self: Arc<Self>, connector: TlsConnector) -> Result<()> {
        loop {
            let result = async {
                let socket = timeout(
                    DEADLINE,
                    TcpStream::connect((self.settings.host.as_str(), self.settings.data_port)),
                )
                .await??;
                socket.set_nodelay(true)?;
                let mut tls = timeout(
                    DEADLINE,
                    connector.connect(ServerName::try_from("eryflow.local")?, socket),
                )
                .await??;
                let name = self.hello(&mut tls).await?;
                self.link(tls, name).await
            }
            .await;
            if let Err(error) = result {
                self.emit(Event::Status(format!("正在重连数据服务：{error:#}")));
            }
            sleep(Duration::from_secs(2)).await;
        }
    }

    async fn hello(&self, stream: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> Result<String> {
        timeout(DEADLINE, async {
            wire::write(
                stream,
                &Packet::Hello {
                    version: VERSION,
                    name: self.settings.name.clone(),
                },
            )
            .await?;
            match wire::read(stream).await? {
                Packet::Hello {
                    version: VERSION,
                    name,
                } if !name.is_empty() && name.len() <= 63 => Ok(name),
                _ => anyhow::bail!("协议版本不兼容或数据无效"),
            }
        })
        .await?
    }

    async fn link(&self, stream: impl AsyncRead + AsyncWrite + Unpin, name: String) -> Result<()> {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (out, mut outgoing) = queue::channel(8);
        let (media, mut media_out) = queue::channel(6);
        let (screen, mut screen_out) = watch::channel(None);
        let (screen_requested, mut screen_requests) = watch::channel(false);
        let mut devices = self.devices.subscribe();
        {
            let active = self.active.lock().unwrap();
            let mut links = self.links.lock().unwrap();
            ensure!(!links.contains_key(&name), "设备 {name} 已连接");
            out.try_send(Packet::Policy(self.settings.clip.clone()))?;
            if self.settings.role == Role::Server && active.as_ref() == Some(&name) {
                screen_requested.send_replace(true);
            }
            links.insert(
                name.clone(),
                Link {
                    id,
                    out: out.clone(),
                    media,
                    screen,
                    screen_requested,
                    policy: ClipPolicy::default(),
                },
            );
            self.update_devices(&links);
        }
        self.emit(Event::Connected(name.clone()));
        let (mut reader, mut writer) = tokio::io::split(stream);
        let read = async {
            loop {
                let packet = timeout(DEADLINE, wire::read(&mut reader)).await??;
                self.receive(&name, packet)?;
            }
        };
        let write = async {
            let mut keepalive = interval(Duration::from_secs(2));
            loop {
                let packet = tokio::select! {
                    biased;
                    Ok(()) = screen_requests.changed() => Packet::ScreenRequest(*screen_requests.borrow_and_update()),
                    _ = keepalive.tick() => Packet::Ping,
                    Ok(()) = devices.changed(), if self.settings.role == Role::Server => Packet::Devices(devices.borrow_and_update().clone()),
                    Some(packet) = outgoing.recv() => packet,
                    Some(packet) = media_out.recv() => packet,
                    Ok(()) = screen_out.changed() => match screen_out.borrow_and_update().as_ref() {
                        Some(frame) => Packet::Screen(frame.clone()),
                        None => continue,
                    },
                };
                timeout(DEADLINE, wire::write(&mut writer, &packet)).await??;
            }
        };
        let result: Result<()> =
            tokio::select! { result = read => result, result = write => result };
        let mut links = self.links.lock().unwrap();
        if links.get(&name).is_some_and(|link| link.id == id) {
            links.remove(&name);
            self.update_devices(&links);
        }
        drop(links);
        if self.settings.role == Role::Client {
            self.devices.send_replace(Vec::new());
            self.capture.send_replace(false);
        }
        self.media.audio.remove(&name);
        self.emit(Event::Disconnected(name));
        result
    }

    fn receive(&self, name: &str, packet: Packet) -> Result<()> {
        let server = self.settings.role == Role::Server;
        match packet {
            Packet::Devices(names) if !server => {
                ensure!(
                    names.len() <= 13 && names.iter().all(|name| crate::config::valid_name(name)),
                    "设备列表无效"
                );
                self.devices.send_replace(names);
            }
            Packet::File { from, to, id, msg } => {
                let from = if server { name.to_owned() } else { from };
                ensure!(
                    crate::config::valid_name(&from)
                        && crate::config::valid_name(&to)
                        && from != to
                        && msg.valid(),
                    "文件消息无效"
                );
                let terminal = matches!(msg, FileMsg::Stop(_));
                let result = if to == self.settings.name {
                    self.file_in
                        .try_send(Command::Packet(from.clone(), id, msg))
                        .map_err(|_| anyhow::anyhow!("接收端正忙"))
                } else if server {
                    self.send_file(&from, &to, id, msg)
                } else {
                    anyhow::bail!("文件目标不匹配")
                };
                if let Err(error) = result
                    && !terminal
                {
                    let _ = self.send_file(&to, &from, id, FileMsg::Stop(error.to_string()));
                }
            }
            Packet::Policy(mut policy) => {
                policy.max_kib = policy.max_kib.clamp(1, 8192);
                if let Some(link) = self.links.lock().unwrap().get_mut(name) {
                    link.policy = policy;
                }
            }
            Packet::Clipboard { origin, clip }
                if clip.valid() && clip.allowed(&self.settings.clip) =>
            {
                let origin = if server || origin.is_empty() || origin.len() > 63 {
                    name.to_owned()
                } else {
                    origin
                };
                self.emit(Event::Clipboard(origin.clone(), clip.clone()));
                if server {
                    self.distribute(&origin, clip, Some(name));
                }
            }
            Packet::ScreenRequest(on) if !server => {
                self.capture.send_replace(on && self.settings.share_screen);
                if on
                    && !self.settings.share_screen
                    && let Some(link) = self.links.lock().unwrap().get(name)
                {
                    let _ = link
                        .out
                        .try_send(Packet::ScreenError("客户端没有启用屏幕共享".into()));
                }
            }
            Packet::Screen(frame)
                if server && frame.len() <= wire::MAX_SCREEN && frame.starts_with(b"\xff\xd8") =>
            {
                if self.active.lock().unwrap().as_deref() == Some(name) {
                    *self.media.screen.lock().unwrap() = Some((name.to_owned(), frame));
                }
            }
            Packet::ScreenError(error) if server && error.len() <= 500 => {
                self.emit(Event::ScreenError(name.to_owned(), error))
            }
            Packet::Audio(samples)
                if server && self.settings.audio && samples.len() == wire::AUDIO_BYTES =>
            {
                self.media.audio.push(name, &samples)
            }
            Packet::Ping
            | Packet::Clipboard { .. }
            | Packet::Audio(_)
            | Packet::Screen(_)
            | Packet::ScreenError(_) => {}
            _ => anyhow::bail!("收到当前角色不支持的消息"),
        }
        Ok(())
    }

    fn distribute(&self, origin: &str, clip: Arc<Clip>, except: Option<&str>) {
        for (name, link) in self.links.lock().unwrap().iter() {
            if Some(name.as_str()) != except
                && clip.allowed(&link.policy)
                && link
                    .out
                    .try_send(Packet::Clipboard {
                        origin: origin.to_owned(),
                        clip: clip.clone(),
                    })
                    .is_err()
            {
                self.emit(Event::Status(format!("设备 {name} 忙，未发送这条剪贴板")));
            }
        }
    }
}
