use crate::{
    config::{ClipPolicy, Role, Settings, normalize_pin},
    identity::{Identity, fingerprint},
    remote_session::{RemoteDesk, RemoteLink, RemoteStatus, RemoteToken},
    transfer::{Command, Transfers},
    wire::{self, Clip, FileMsg, Furniture, Packet, PetStory, RemoteInput, RemoteMessage},
};
use anyhow::{Context, Result, ensure};
use rustls::pki_types::ServerName;
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc as queue, watch},
    task::JoinSet,
    time::{interval, sleep, timeout},
};
use tokio_rustls::{TlsAcceptor, TlsConnector};

const VERSION: u16 = 3;
const PET_ALPN: &[u8] = b"eryflow-pet/1";
const DEADLINE: Duration = Duration::from_secs(10);
const LATENCY_INTERVAL: Duration = Duration::from_secs(3);
const LATENCY_FRESHNESS: Duration = Duration::from_secs(9);

fn trusted_names(settings: &Settings) -> HashMap<String, String> {
    settings
        .peers
        .iter()
        .filter_map(|peer| normalize_pin(&peer.fingerprint).map(|pin| (pin, peer.name.clone())))
        .collect()
}

pub enum Event {
    PairRequest(PairRequest),
    Status(String),
    Connected(String),
    Disconnected(String),
    Clipboard(String, Arc<Clip>),
    ScreenError(String, String),
    PetTheater(PetStory, Instant),
    PetMove(Furniture, bool, Instant),
    PetCinema(Instant),
}

pub struct PairRequest {
    pub name: String,
    pub pin: String,
    pub reply: tokio::sync::oneshot::Sender<bool>,
}

const PAIR_MAGIC: &[u8; 5] = b"EPAI1";

pub fn request_pair(
    settings: &Settings,
    identity: &Identity,
) -> Result<mpsc::Receiver<Result<()>>> {
    ensure!(settings.role == Role::Client, "仅客户端能请求配对");
    settings.validate()?;
    let tls = identity
        .client(normalize_pin(&settings.server_fingerprint).context("请先核对主机指纹")?)?;
    let settings = settings.clone();
    let pin = identity.pin.clone();
    let (sender, result) = mpsc::channel();
    std::thread::Builder::new()
        .name("pair-request".into())
        .spawn(move || {
            let request = || -> Result<()> {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(async {
                        let mut stream = timeout(DEADLINE, async {
                            let mut socket =
                                TcpStream::connect((settings.host.as_str(), settings.data_port))
                                    .await?;
                            socket.write_all(PAIR_MAGIC).await?;
                            socket.write_all(pin.as_bytes()).await?;
                            let mut tls = TlsConnector::from(Arc::new(tls))
                                .connect(ServerName::try_from("eryflow.local")?, socket)
                                .await?;
                            tls.write_u8(settings.name.len() as u8).await?;
                            tls.write_all(settings.name.as_bytes()).await?;
                            tls.flush().await?;
                            Ok::<_, anyhow::Error>(tls)
                        })
                        .await
                        .context("无法连接配对服务，请检查地址、版本和主机是否已启动")??;
                        ensure!(
                            timeout(Duration::from_secs(95), stream.read_u8())
                                .await
                                .context("等待主机审批超时")??
                                == 1,
                            "主机拒绝或未能保存配对"
                        );
                        Ok(())
                    })
            };
            let _ = sender.send(request());
        })?;
    Ok(result)
}

#[derive(Default)]
pub struct Media {
    pub screen: Mutex<Option<(String, Vec<u8>)>>,
    pub audio: Arc<crate::audio::Mixer>,
}

#[derive(Clone)]
struct Link {
    peer_pin: String,
    pet: bool,
    effects: PetEffects,
    address: SocketAddr,
    connected_at: Instant,
    latency: Option<Arc<Mutex<LatencyProbe>>>,
    effect_out: queue::Sender<(Packet, Instant)>,
    lounge: Option<Arc<AtomicU8>>,
    id: u64,
    out: queue::Sender<Packet>,
    media: queue::Sender<Packet>,
    screen: watch::Sender<Option<Vec<u8>>>,
    screen_requested: watch::Sender<bool>,
    remote: Option<RemoteLink>,
    policy: ClipPolicy,
}

#[derive(Clone, Copy)]
struct PetEffects {
    theater: bool,
    movers: bool,
    cinema: bool,
    peer_lounge: Option<u8>,
}

struct PeerHello {
    name: String,
    effects: PetEffects,
    latency_probe: bool,
    remote_desktop: bool,
    remote_clear: bool,
    remote_frame_ack: bool,
    remote_resolution: bool,
    remote_updates: bool,
    remote_macos: bool,
}

pub struct ClientConnection {
    pub address: SocketAddr,
    pub uptime: Duration,
    pub latency: ClientLatency,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ClientLatency {
    Unsupported,
    Measuring,
    NoRecentReply,
    Measured(Duration),
}

#[derive(Default)]
struct LatencyProbe {
    sequence: u64,
    pending: Option<(u64, Instant)>,
    latest: Option<(Duration, Instant)>,
}

impl LatencyProbe {
    fn start(&mut self, now: Instant) -> Option<u64> {
        if self
            .pending
            .is_some_and(|(_, sent_at)| now.saturating_duration_since(sent_at) < LATENCY_FRESHNESS)
        {
            return None;
        }
        self.sequence = self.sequence.wrapping_add(1);
        self.pending = Some((self.sequence, now));
        Some(self.sequence)
    }

    fn reply(&mut self, sequence: u64, now: Instant) {
        if let Some((expected, sent_at)) = self.pending
            && sequence == expected
        {
            self.pending = None;
            let rtt = now.saturating_duration_since(sent_at);
            if rtt < LATENCY_FRESHNESS {
                self.latest = Some((rtt, now));
            }
        }
    }

    fn status(&self, now: Instant, connected_at: Instant) -> ClientLatency {
        match self.latest {
            Some((rtt, sampled_at))
                if now.saturating_duration_since(sampled_at) < LATENCY_FRESHNESS =>
            {
                ClientLatency::Measured(rtt)
            }
            None if now.saturating_duration_since(connected_at) < LATENCY_FRESHNESS => {
                ClientLatency::Measuring
            }
            _ => ClientLatency::NoRecentReply,
        }
    }
}

#[cfg(test)]
mod latency_tests {
    use super::*;

    #[test]
    fn measures_matching_replies_and_expires_stale_samples() {
        let start = Instant::now();
        let mut probe = LatencyProbe::default();
        let first = probe.start(start).unwrap();
        let rtt = Duration::from_millis(25);
        probe.reply(first + 1, start + rtt);
        assert_eq!(probe.status(start + rtt, start), ClientLatency::Measuring);
        assert!(probe.start(start + LATENCY_INTERVAL).is_none());
        probe.reply(first, start + rtt);
        let sample = ClientLatency::Measured(rtt);
        assert_eq!(probe.status(start + rtt, start), sample);

        let second = probe.start(start + LATENCY_INTERVAL).unwrap();
        assert_ne!(first, second);
        probe.reply(first, start + LATENCY_INTERVAL + rtt);
        assert_eq!(probe.status(start + LATENCY_INTERVAL + rtt, start), sample);
        let late = start + LATENCY_INTERVAL + LATENCY_FRESHNESS;
        probe.reply(second, late);
        assert_eq!(probe.status(late, start), ClientLatency::NoRecentReply);
        assert!(probe.start(late).is_some());
    }
}
type Links = Arc<Mutex<HashMap<String, Link>>>;

struct Session {
    remote: Arc<Mutex<RemoteDesk>>,
    lounge_stock: watch::Sender<u8>,
    pet_epoch: std::time::Instant,
    pet_layout: Mutex<Vec<crate::config::Peer>>,
    pet_clock: Mutex<Option<(u8, u8, u64, std::time::Instant)>>,
    trusted: Mutex<Option<(TlsAcceptor, HashMap<String, String>)>>,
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
    pub fn client_connection(&self, name: &str) -> Option<ClientConnection> {
        if self.session.settings.role != Role::Server {
            return None;
        }
        let links = self.session.links.lock().unwrap();
        let link = links.get(name)?;
        let now = Instant::now();
        Some(ClientConnection {
            address: link.address,
            uptime: now.saturating_duration_since(link.connected_at),
            latency: link
                .latency
                .as_ref()
                .map_or(ClientLatency::Unsupported, |probe| {
                    probe.lock().unwrap().status(now, link.connected_at)
                }),
        })
    }

    pub fn start(
        settings: Settings,
        identity: &Identity,
        media: Arc<Media>,
        lounge_stock: u8,
    ) -> Result<Self> {
        let mut server = (settings.role == Role::Server)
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
        if let Some(tls) = &mut server {
            tls.alpn_protocols = vec![PET_ALPN.to_vec()];
        }
        let mut client = (settings.role == Role::Client)
            .then(|| {
                identity
                    .client(normalize_pin(&settings.server_fingerprint).context("缺少主机指纹")?)
            })
            .transpose()?;
        if settings.desktop_pet
            && let Some(tls) = &mut client
        {
            tls.alpn_protocols = vec![PET_ALPN.to_vec()];
        }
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
        let trusted = server.as_ref().map(|config| {
            (
                TlsAcceptor::from(Arc::new(config.clone())),
                trusted_names(&settings),
            )
        });
        let session = Arc::new(Session {
            remote: Default::default(),
            lounge_stock: watch::channel(lounge_stock).0,
            pet_epoch: std::time::Instant::now(),
            pet_layout: Mutex::new(settings.peers.clone()),
            pet_clock: Mutex::new(None),
            trusted: Mutex::new(trusted),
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
        let pair_identity = Arc::new(identity.for_listener());
        let worker = std::thread::spawn({
            let session = session.clone();
            move || {
                runtime.block_on(async {
                let service = async {
                    match (server, client, listener) {
                        (Some(_), _, Some(listener)) => session.clone().listen(pair_identity, TcpListener::from_std(listener)?).await,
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

    pub fn update_trusted(&self, settings: &Settings, identity: &Identity) -> Result<()> {
        let names = trusted_names(settings);
        let mut tls = identity.server(names.keys().cloned().collect())?;
        tls.alpn_protocols = vec![PET_ALPN.to_vec()];
        self.update_pet_layout(settings);
        *self.session.trusted.lock().unwrap() = Some((TlsAcceptor::from(Arc::new(tls)), names));
        Ok(())
    }

    pub fn update_pet_layout(&self, settings: &Settings) {
        self.session
            .pet_layout
            .lock()
            .unwrap()
            .clone_from(&settings.peers);
    }

    pub fn pet_route(&self) -> Option<(u8, u8, u64)> {
        if !self.session.settings.desktop_pet {
            return None;
        }
        if self.session.settings.role == Role::Server {
            self.session.pet_route(&self.session.settings.name)
        } else {
            self.session
                .pet_clock
                .lock()
                .unwrap()
                .and_then(|(slot, count, time, stamp)| {
                    (stamp.elapsed() < DEADLINE).then(|| {
                        (
                            slot,
                            count,
                            time.saturating_add(stamp.elapsed().as_millis() as u64),
                        )
                    })
                })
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

    pub fn remote_targets(&self) -> Vec<(String, bool)> {
        let mut targets: Vec<_> = self
            .session
            .links
            .lock()
            .unwrap()
            .iter()
            .map(|(name, link)| (name.clone(), link.remote.is_some()))
            .collect();
        targets.sort_unstable();
        targets
    }

    pub fn remote_identity(&self, name: &str) -> Option<(u64, String)> {
        let links = self.session.links.lock().unwrap();
        let link = links.get(name)?;
        link.remote.as_ref()?;
        Some((link.id, link.peer_pin.clone()))
    }

    pub fn auto_accepts(&self, settings: &Settings, status: &RemoteStatus) -> bool {
        status.phase == crate::remote_session::RemotePhase::Incoming
            && self.remote_identity(&status.peer).is_some_and(|(id, pin)| {
                id == status.token.link && settings.allows_remote(&status.peer, &pin)
            })
    }

    pub fn request_remote(&self, peer: &str) -> Result<()> {
        let links = self.session.links.lock().unwrap();
        let (id, link) = links
            .get(peer)
            .and_then(|link| Some((link.id, link.remote.as_ref()?)))
            .context("设备已断开或版本不支持远程桌面")?;
        self.session.remote.lock().unwrap().request(
            peer,
            id,
            self.session.settings.role == Role::Server,
            link,
        )
    }

    pub fn remote_status(&self) -> Option<RemoteStatus> {
        self.session.remote.lock().unwrap().status()
    }

    pub fn remote_notice(&self) -> String {
        self.session.remote.lock().unwrap().notice.clone()
    }

    pub fn respond_remote(&self, token: RemoteToken, allow: bool) -> Result<()> {
        self.session.remote.lock().unwrap().respond(token, allow)
    }

    pub fn end_remote(&self, token: RemoteToken) {
        self.session
            .remote
            .lock()
            .unwrap()
            .end(token, "远程桌面已结束。", true);
    }

    pub fn fail_remote(&self, token: RemoteToken, notice: String) {
        self.session
            .remote
            .lock()
            .unwrap()
            .end(token, &notice, true);
    }

    pub fn remote_input(&self, token: RemoteToken, inputs: Vec<RemoteInput>) -> Result<()> {
        self.session
            .remote
            .lock()
            .unwrap()
            .send_input(token, inputs)
    }

    pub(crate) fn remote_capture(&self) -> Arc<Mutex<RemoteDesk>> {
        self.session.remote.clone()
    }

    pub fn audio_sender(&self) -> Option<AudioSender> {
        if self.session.settings.role != Role::Client {
            return None;
        }
        let links = self.session.links.lock().unwrap();
        let link = links
            .values()
            .next()
            .filter(|link| !link.media.is_closed())?;
        Some(AudioSender(link.media.clone()))
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub fn send_pet_theater(&self, story: PetStory) -> bool {
        let links = self.session.links.lock().unwrap();
        links
            .iter()
            .filter(|(_, link)| link.effects.theater)
            .min_by_key(|(name, _)| *name)
            .is_some_and(|(_, link)| {
                link.effect_out
                    .try_send((Packet::PetTheater(story), Instant::now()))
                    .is_ok()
            })
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub fn pet_movers_ready(&self) -> bool {
        self.with_pet_peer(Link::can_receive_furniture, |_, _| ())
            .is_some()
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub fn pet_cinema_ready(&self) -> bool {
        self.with_pet_peer(Link::can_show_cinema, |_, _| ())
            .is_some()
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub fn send_pet_cinema(&self) -> Option<bool> {
        self.with_pet_peer(Link::can_show_cinema, |peer, link| {
            link.effect_out
                .try_send((Packet::PetCinema, Instant::now()))
                .ok()?;
            Some(peer.x < 0)
        })
        .flatten()
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub fn set_lounge_stock(&self, stock: u8) {
        self.session.lounge_stock.send_if_modified(|current| {
            if *current == stock {
                return false;
            }
            *current = stock;
            true
        });
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub fn send_pet_move(&self, preferred: Furniture) -> Option<(Furniture, bool)> {
        self.with_pet_peer(Link::can_receive_furniture, |peer, link| {
            let furniture = match &link.lounge {
                Some(stock) => preferred.missing_from(stock.load(Ordering::Relaxed))?,
                None => preferred,
            };
            let left = peer.x < 0;
            link.effect_out
                .try_send((Packet::PetMove { furniture, left }, Instant::now()))
                .ok()?;
            Some((furniture, left))
        })
        .flatten()
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn with_pet_peer<T>(
        &self,
        eligible: impl Fn(&Link) -> bool,
        action: impl FnOnce(&crate::config::Peer, &Link) -> T,
    ) -> Option<T> {
        if self.session.settings.role != Role::Server {
            return None;
        }
        let layout = self.session.pet_layout.lock().unwrap();
        let links = self.session.links.lock().unwrap();
        layout
            .iter()
            .filter_map(|peer| {
                let link = links.get(&peer.name)?;
                eligible(link).then_some((peer, link))
            })
            .min_by_key(|(peer, _)| {
                (
                    i32::from(peer.x).abs() + i32::from(peer.y).abs(),
                    peer.y,
                    peer.x,
                    &peer.name,
                )
            })
            .map(|(peer, link)| action(peer, link))
    }
}

#[cfg(any(windows, target_os = "macos"))]
impl Link {
    fn can_receive_furniture(&self) -> bool {
        self.effects.movers
            && self
                .lounge
                .as_ref()
                .is_none_or(|stock| stock.load(Ordering::Relaxed) != Furniture::STOCK_MASK)
    }

    fn can_show_cinema(&self) -> bool {
        self.effects.cinema
            && self
                .lounge
                .as_ref()
                .is_some_and(|stock| stock.load(Ordering::Relaxed) & Furniture::Sofa.bit() != 0)
    }
}

impl Drop for Network {
    fn drop(&mut self) {
        if let Some(status) = self.remote_status() {
            self.end_remote(status.token);
        }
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
                Packet::ScreenError(_) => {
                    let _ = link.out.try_send(packet);
                }
                _ => {}
            }
        }
    }
}

pub struct AudioSender(queue::Sender<Packet>);
impl AudioSender {
    pub fn is_closed(&self) -> bool {
        self.0.is_closed()
    }

    pub fn send(&self, samples: Vec<u8>) {
        let _ = self.0.try_send(Packet::Audio(samples));
    }
}

#[cfg(test)]
#[test]
fn audio_sender_stays_closed_when_its_data_link_ends() {
    let (sender, mut receiver) = queue::channel(1);
    let sender = AudioSender(sender);
    assert!(!sender.is_closed());
    sender.send(vec![1, 2]);
    assert!(matches!(receiver.try_recv(), Ok(Packet::Audio(samples)) if samples == [1, 2]));

    drop(receiver);
    let (_new_sender, mut new_receiver) = queue::channel::<Packet>(1);
    assert!(sender.is_closed());
    sender.send(vec![3, 4]);
    assert!(matches!(
        new_receiver.try_recv(),
        Err(queue::error::TryRecvError::Empty)
    ));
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

    fn pet_route(&self, target: &str) -> Option<(u8, u8, u64)> {
        let layout = self.pet_layout.lock().unwrap();
        let links = self.links.lock().unwrap();
        let mut route: Vec<_> = layout
            .iter()
            .filter(|peer| links.get(&peer.name).is_some_and(|link| link.pet))
            .map(|peer| (peer.y, peer.x, peer.name.as_str()))
            .collect();
        if self.settings.desktop_pet {
            route.push((0, 0, &self.settings.name));
        }
        route.sort_unstable();
        route
            .iter()
            .position(|(_, _, name)| *name == target)
            .map(|slot| {
                (
                    slot as u8,
                    route.len() as u8,
                    self.pet_epoch.elapsed().as_millis() as u64,
                )
            })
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

    async fn listen(self: Arc<Self>, identity: Arc<Identity>, listener: TcpListener) -> Result<()> {
        let address = listener.local_addr()?;
        self.emit(Event::Status(format!("数据服务监听 {address}")));
        let mut tasks = JoinSet::new();
        loop {
            tokio::select! {
                result = listener.accept(), if tasks.len() < 20 => {
                    let (socket, address) = result?;
                    let session = self.clone(); let identity = identity.clone();
                    tasks.spawn(async move {
                        let result = async {
                            socket.set_nodelay(true)?;
                            let mut first = [0u8;1];
                            ensure!(timeout(DEADLINE, socket.peek(&mut first)).await?? == 1,"客户端已离开");
                            if first[0] == PAIR_MAGIC[0] { return session.pairing(socket, &identity).await; }
                            let (acceptor, names) = session.trusted.lock().unwrap().as_ref().context("配对配置不存在")?.clone();
                            let mut tls = timeout(DEADLINE, acceptor.accept(socket)).await??;
                            let cert = tls.get_ref().1.peer_certificates().and_then(|list| list.first()).context("缺少设备证书")?;
                            let pin = fingerprint(cert);
                            let expected = names.get(&pin).context("设备未配对")?;
                            let hello = session.hello(&mut tls).await?;
                            ensure!(&hello.name == expected, "证书对应的设备名应为 {expected}，而不是 {}", hello.name);
                            let pet = tls.get_ref().1.alpn_protocol() == Some(PET_ALPN);
                            session.link(tls, hello, address, pet, pin).await
                        }.await;
                        if let Err(error) = result { session.emit(Event::Status(format!("客户端连接结束：{error:#}"))); }
                    });
                }
                _ = tasks.join_next(), if !tasks.is_empty() => {},
            }
        }
    }

    async fn pairing(&self, mut socket: TcpStream, identity: &Identity) -> Result<()> {
        let (mut stream, name, pin) = timeout(DEADLINE, async {
            let mut magic = [0; 5];
            socket.read_exact(&mut magic).await?;
            ensure!(&magic == PAIR_MAGIC, "无效配对请求");
            let mut bytes = [0; 64];
            socket.read_exact(&mut bytes).await?;
            let pin = normalize_pin(std::str::from_utf8(&bytes)?).context("请求指纹无效")?;
            ensure!(pin != identity.pin, "不能与本机配对");
            let acceptor = TlsAcceptor::from(Arc::new(
                identity.server([pin.clone()].into_iter().collect())?,
            ));
            let mut stream = acceptor.accept(socket).await?;
            let len = stream.read_u8().await? as usize;
            ensure!((1..=63).contains(&len), "设备名称长度无效");
            let mut bytes = vec![0; len];
            stream.read_exact(&mut bytes).await?;
            let name = String::from_utf8(bytes)?;
            ensure!(crate::config::valid_name(&name), "设备名称无效");
            Ok::<_, anyhow::Error>((stream, name, pin))
        })
        .await??;
        let (reply, decision) = tokio::sync::oneshot::channel();
        let known = self
            .trusted
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|(_, names)| names.get(&pin).cloned());
        let accepted = if let Some(existing) = known {
            existing == name
        } else if self
            .events
            .try_send(Event::PairRequest(PairRequest { name, pin, reply }))
            .is_ok()
        {
            tokio::select! { result = timeout(Duration::from_secs(90),decision) => matches!(result, Ok(Ok(true))), _ = stream.read_u8() => false }
        } else {
            false
        };
        stream.write_u8(u8::from(accepted)).await?;
        stream.shutdown().await?;
        Ok(())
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
                let address = socket.peer_addr()?;
                let mut tls = timeout(
                    DEADLINE,
                    connector.connect(ServerName::try_from("eryflow.local")?, socket),
                )
                .await??;
                let hello = self.hello(&mut tls).await?;
                let pet = tls.get_ref().1.alpn_protocol() == Some(PET_ALPN);
                let cert = tls
                    .get_ref()
                    .1
                    .peer_certificates()
                    .and_then(|list| list.first())
                    .context("缺少主机证书")?;
                let pin = fingerprint(cert);
                self.link(tls, hello, address, pet, pin).await
            }
            .await;
            if let Err(error) = result {
                self.emit(Event::Status(format!("正在重连数据服务：{error:#}")));
            }
            sleep(Duration::from_secs(2)).await;
        }
    }

    async fn hello(&self, stream: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> Result<PeerHello> {
        let supported = cfg!(any(windows, target_os = "macos"));
        let local_theater = supported && self.settings.pet_theater_peer;
        let local_movers = supported && self.settings.pet_movers;
        let local_lounge = self.lounge_enabled();
        let local_cinema = supported
            && self.settings.pet_cinema
            && (self.settings.role == Role::Server || local_lounge);
        let lounge_stock = *self.lounge_stock.borrow();
        timeout(DEADLINE, async {
            wire::write(
                stream,
                &Packet::Hello {
                    version: VERSION,
                    name: self.settings.name.clone(),
                    pet_theater: local_theater,
                    pet_movers: local_movers,
                    pet_lounge: if local_lounge {
                        Some(lounge_stock)
                    } else if (local_movers || local_cinema) && self.settings.role == Role::Server {
                        Some(0)
                    } else {
                        None
                    },
                    pet_cinema: local_cinema,
                    latency_probe: true,
                    remote_desktop: cfg!(any(windows, target_os = "macos")),
                    remote_clear: supported,
                    remote_frame_ack: supported,
                    remote_resolution: supported,
                    remote_updates: supported,
                    remote_macos: cfg!(target_os = "macos"),
                },
            )
            .await?;
            match wire::read(stream).await? {
                Packet::Hello {
                    version: VERSION,
                    name,
                    pet_theater,
                    pet_movers,
                    pet_lounge,
                    pet_cinema,
                    latency_probe,
                    remote_desktop,
                    remote_clear,
                    remote_frame_ack,
                    remote_resolution,
                    remote_updates,
                    remote_macos,
                } if !name.is_empty() && name.len() <= 63 => Ok(PeerHello {
                    name,
                    latency_probe,
                    remote_desktop: supported && remote_desktop,
                    remote_clear: supported && remote_clear,
                    remote_frame_ack: supported && remote_clear && remote_frame_ack,
                    remote_updates: supported && remote_clear && remote_frame_ack && remote_updates,
                    remote_macos,
                    remote_resolution: supported
                        && remote_clear
                        && remote_frame_ack
                        && remote_resolution,
                    effects: PetEffects {
                        theater: local_theater && pet_theater,
                        movers: local_movers && pet_movers,
                        cinema: local_cinema && pet_cinema,
                        peer_lounge: pet_lounge.filter(|stock| *stock <= Furniture::STOCK_MASK),
                    },
                }),
                _ => anyhow::bail!("协议版本不兼容或数据无效"),
            }
        })
        .await?
    }

    fn lounge_enabled(&self) -> bool {
        cfg!(any(windows, target_os = "macos"))
            && self.settings.role == Role::Client
            && (self.settings.pet_movers || self.settings.pet_cinema)
            && self.settings.pet_lounge
    }

    async fn link(
        &self,
        stream: impl AsyncRead + AsyncWrite + Unpin,
        hello: PeerHello,
        address: SocketAddr,
        pet: bool,
        peer_pin: String,
    ) -> Result<()> {
        let PeerHello {
            name,
            effects,
            latency_probe,
            remote_desktop,
            remote_clear,
            remote_frame_ack,
            remote_resolution,
            remote_updates,
            remote_macos,
        } = hello;
        let host = self.settings.role == Role::Server;
        let connected_at = Instant::now();
        let latency =
            (host && latency_probe).then(|| Arc::new(Mutex::new(LatencyProbe::default())));
        let (reply_tx, mut replies) = queue::channel(1);
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (out, mut outgoing) = queue::channel(8);
        let (effect_out, mut effect_in) = queue::channel::<(Packet, Instant)>(1);
        let track_lounge = self.settings.role == Role::Server && (effects.movers || effects.cinema);
        let lounge = effects
            .peer_lounge
            .filter(|_| track_lounge)
            .map(|stock| Arc::new(AtomicU8::new(stock)));
        let announce_lounge = (effects.movers || effects.cinema)
            && effects.peer_lounge.is_some()
            && self.lounge_enabled();
        let mut lounge_stock = self.lounge_stock.subscribe();
        lounge_stock.mark_changed();
        let (media, mut media_out) = queue::channel(6);
        let (screen, mut screen_out) = watch::channel(None);
        let (screen_requested, mut screen_requests) = watch::channel(false);
        let (remote_commands, mut remote_command_in) = queue::channel(8);
        let (remote_input, mut remote_input_in) = queue::channel(4);
        let (remote_screen, mut remote_screen_out) = watch::channel(None);
        let (remote_ack, mut remote_ack_out) = watch::channel(None);
        let (remote_cursor, mut remote_cursor_out) = watch::channel(None);
        let remote = remote_desktop.then_some(RemoteLink {
            commands: remote_commands,
            input: remote_input,
            screen: remote_screen,
            clear: remote_clear,
            frame_ack: remote_frame_ack,
            resolution: remote_resolution,
            updates: remote_updates,
            macos: remote_macos,
            ack: remote_ack,
            cursor: remote_cursor,
        });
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
                    peer_pin,
                    pet,
                    effects,
                    address,
                    connected_at,
                    latency: latency.clone(),
                    effect_out,
                    lounge: lounge.clone(),
                    id,
                    out: out.clone(),
                    media,
                    screen,
                    screen_requested,
                    remote: remote.clone(),
                    policy: ClipPolicy::default(),
                },
            );
            self.update_devices(&links);
        }
        self.emit(Event::Connected(name.clone()));
        let (mut reader, mut writer) = tokio::io::split(stream);
        let read = async {
            let mut last_theater: Option<Instant> = None;
            let mut last_move: Option<Instant> = None;
            let mut last_cinema: Option<Instant> = None;
            let mut last_probe: Option<Instant> = None;
            let mut last_remote_request: Option<Instant> = None;
            let mut last_remote_id = 0;
            loop {
                let packet = timeout(DEADLINE, wire::read(&mut reader)).await??;
                match packet {
                    Packet::Remote(remote_id, message) => {
                        if let Some(link) = &remote {
                            if matches!(message, RemoteMessage::Request) {
                                if remote_id <= last_remote_id {
                                    continue;
                                }
                                last_remote_id = remote_id;
                                let now = Instant::now();
                                if last_remote_request
                                    .is_some_and(|last| now - last < Duration::from_secs(2))
                                {
                                    let _ = link
                                        .commands
                                        .try_send(Packet::Remote(remote_id, RemoteMessage::End));
                                    continue;
                                }
                                last_remote_request = Some(now);
                            }
                            self.remote.lock().unwrap().receive(
                                &name,
                                RemoteToken {
                                    link: id,
                                    id: remote_id,
                                },
                                host,
                                link,
                                message,
                            );
                        }
                    }
                    Packet::LatencyProbe(sequence) if !host && latency_probe => {
                        let now = Instant::now();
                        if last_probe.is_none_or(|last| now - last >= Duration::from_secs(1)) {
                            last_probe = Some(now);
                            let _ = reply_tx.try_send(sequence);
                        }
                    }
                    Packet::LatencyReply(sequence) if let Some(probe) = &latency => {
                        probe.lock().unwrap().reply(sequence, Instant::now());
                    }
                    Packet::LatencyProbe(_) | Packet::LatencyReply(_) => {}
                    Packet::PetTheater(story) => {
                        let now = Instant::now();
                        if effects.theater
                            && last_theater.is_none_or(|last| now - last >= Duration::from_secs(10))
                        {
                            last_theater = Some(now);
                            self.emit(Event::PetTheater(story, now));
                        }
                    }
                    Packet::PetMove { furniture, left } => {
                        let now = Instant::now();
                        if self.settings.role == Role::Client
                            && effects.movers
                            && last_move.is_none_or(|last| now - last >= Duration::from_secs(30))
                        {
                            last_move = Some(now);
                            self.emit(Event::PetMove(furniture, left, now));
                        }
                    }
                    Packet::PetLounge(stock) => {
                        if let Some(lounge) = &lounge
                            && stock <= Furniture::STOCK_MASK
                        {
                            lounge.store(stock, Ordering::Relaxed);
                        }
                    }
                    Packet::PetCinema => {
                        let now = Instant::now();
                        if self.settings.role == Role::Client
                            && effects.cinema
                            && *self.lounge_stock.borrow() & Furniture::Sofa.bit() != 0
                            && last_cinema.is_none_or(|last| now - last >= Duration::from_secs(30))
                        {
                            last_cinema = Some(now);
                            self.emit(Event::PetCinema(now));
                        }
                    }
                    packet => self.receive(&name, packet)?,
                }
            }
        };
        let write = async {
            let mut keepalive = interval(Duration::from_secs(2));
            let mut probe_tick = interval(LATENCY_INTERVAL);
            probe_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                let packet = tokio::select! {
                    biased;
                    Some(packet) = remote_command_in.recv(), if remote_desktop => packet,
                    Some(packet) = remote_input_in.recv(), if remote_desktop => {
                        if let Packet::Remote(remote_id, _) = &packet
                            && self.remote.lock().unwrap().can_send_input(RemoteToken { link: id, id: *remote_id })
                        {
                            packet
                        } else {
                            continue;
                        }
                    },
                    Ok(()) = remote_ack_out.changed(), if remote_frame_ack => match remote_ack_out.borrow_and_update().as_ref() {
                        Some(packet) => packet.clone(),
                        None => continue,
                    },
                    Ok(()) = screen_requests.changed() => Packet::ScreenRequest(*screen_requests.borrow_and_update()),
                    Ok(()) = lounge_stock.changed(), if announce_lounge => Packet::PetLounge(*lounge_stock.borrow_and_update()),
                    Some((packet, queued)) = effect_in.recv() => {
                        if queued.elapsed() > Duration::from_secs(1) { continue; }
                        packet
                    },
                    _ = keepalive.tick() => if pet && self.settings.role == Role::Server && let Some((slot,count,elapsed_ms)) = self.pet_route(&name) {
                        Packet::PetRoute { slot, count, elapsed_ms }
                    } else { Packet::Ping },
                    _ = probe_tick.tick(), if latency.is_some() => {
                        let Some(sequence) = latency.as_ref().and_then(|probe| probe.lock().unwrap().start(Instant::now())) else {
                            continue;
                        };
                        Packet::LatencyProbe(sequence)
                    },
                    Some(sequence) = replies.recv(), if !host && latency_probe => Packet::LatencyReply(sequence),
                    Ok(()) = devices.changed(), if self.settings.role == Role::Server => Packet::Devices(devices.borrow_and_update().clone()),
                    Some(packet) = outgoing.recv() => packet,
                    Some(packet) = media_out.recv() => packet,
                    Ok(()) = remote_cursor_out.changed(), if remote_desktop && remote_clear => match remote_cursor_out.borrow_and_update().as_ref() {
                        Some(packet) => packet.clone(),
                        None => continue,
                    },
                    Ok(()) = remote_screen_out.changed(), if remote_desktop => match remote_screen_out.borrow_and_update().as_ref() {
                        Some(packet) => packet.clone(),
                        None => continue,
                    },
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
        self.remote.lock().unwrap().disconnected(id);
        drop(links);
        if self.settings.role == Role::Client {
            *self.pet_clock.lock().unwrap() = None;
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
            Packet::PetRoute {
                slot,
                count,
                elapsed_ms,
            } if !server && self.settings.desktop_pet && count <= 13 && slot < count => {
                *self.pet_clock.lock().unwrap() =
                    Some((slot, count, elapsed_ms, std::time::Instant::now()));
            }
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
