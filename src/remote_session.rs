use crate::wire::{
    self, ClearFrame, Packet, RemoteInput, RemoteMessage, RemoteResolution, ScreenPoint,
};
use anyhow::{Result, ensure};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread::Thread,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, watch};

const APPROVAL_TIME: Duration = Duration::from_secs(30);
const FRAME_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_INPUTS: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemotePhase {
    Requested,
    Incoming,
    Viewing,
    Sharing,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub struct RemoteToken {
    pub link: u64,
    pub id: u64,
}

#[derive(Clone)]
pub struct RemoteStatus {
    pub peer: String,
    pub token: RemoteToken,
    pub phase: RemotePhase,
    pub clear: bool,
    pub cursor: Option<ScreenPoint>,
    pub resolution: Option<RemoteResolution>,
    pub updates: bool,
    pub macos: bool,
    pub view_only: bool,
    pub frame_timing: Option<[Duration; 3]>,
}

#[derive(Clone)]
pub(super) struct RemoteLink {
    pub commands: mpsc::Sender<Packet>,
    pub input: mpsc::Sender<Packet>,
    pub screen: watch::Sender<Option<Packet>>,
    pub clear: bool,
    pub frame_ack: bool,
    pub resolution: bool,
    pub updates: bool,
    pub macos: bool,
    pub ack: watch::Sender<Option<Packet>>,
    pub cursor: watch::Sender<Option<Packet>>,
}

pub enum FrameData {
    Full(Arc<ClearFrame>),
    Region([u16; 2], Vec<u8>),
}

pub struct RemoteFrame {
    pub image: FrameData,
    pub sequence: Option<u64>,
}

impl AsRef<[u8]> for RemoteFrame {
    fn as_ref(&self) -> &[u8] {
        match &self.image {
            FrameData::Full(frame) => &frame.jpeg,
            FrameData::Region(_, png) => png,
        }
    }
}

struct Session {
    status: RemoteStatus,
    link: RemoteLink,
    deadline: Instant,
    last_input: Instant,
    frame: Option<RemoteFrame>,
    has_frame: bool,
    input_paused: bool,
    resume_after: Option<u64>,
    inputs: Vec<RemoteInput>,
    input_worker: Option<Thread>,
    decoder: Option<Thread>,
    next_frame: u64,
    awaiting_ack: Option<u64>,
    capture_worker: Option<Thread>,
    sent_at: Option<Instant>,
    ack_time: Duration,
}

#[derive(Default)]
pub(super) struct RemoteDesk {
    current: Option<Session>,
    pub notice: String,
}

impl RemoteDesk {
    pub fn status(&mut self) -> Option<RemoteStatus> {
        self.expire();
        Some(self.current.as_ref()?.status.clone())
    }

    fn expire(&mut self) {
        if let Some(session) = &self.current
            && (Instant::now() >= session.deadline
                || (session.status.phase == RemotePhase::Sharing
                    && session.last_input.elapsed() >= FRAME_TIMEOUT))
        {
            self.end(
                session.status.token,
                match session.status.phase {
                    RemotePhase::Incoming | RemotePhase::Requested => "远程桌面请求已超时。",
                    _ => "远程桌面会话已超时。",
                },
                true,
            );
        }
    }

    fn begin(&mut self, peer: &str, token: RemoteToken, phase: RemotePhase, link: &RemoteLink) {
        self.notice.clear();
        self.current = Some(Session {
            status: RemoteStatus {
                peer: peer.into(),
                token,
                phase,
                clear: link.clear,
                cursor: None,
                resolution: link.resolution.then(RemoteResolution::default),
                updates: link.updates,
                macos: link.macos,
                view_only: false,
                frame_timing: None,
            },
            link: link.clone(),
            deadline: Instant::now() + APPROVAL_TIME,
            last_input: Instant::now(),
            frame: None,
            has_frame: false,
            input_paused: false,
            resume_after: None,
            inputs: Vec::new(),
            input_worker: None,
            decoder: None,
            next_frame: 1,
            awaiting_ack: None,
            capture_worker: None,
            sent_at: None,
            ack_time: Duration::ZERO,
        });
    }

    pub fn request(
        &mut self,
        peer: &str,
        link_id: u64,
        host: bool,
        link: &RemoteLink,
    ) -> Result<()> {
        self.expire();
        ensure!(self.current.is_none(), "请先结束当前远程桌面请求或会话");
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = (NEXT.fetch_add(1, Ordering::Relaxed) << 1) | u64::from(!host);
        link.commands
            .try_send(Packet::Remote(id, RemoteMessage::Request))?;
        self.begin(
            peer,
            RemoteToken { link: link_id, id },
            RemotePhase::Requested,
            link,
        );
        Ok(())
    }

    pub fn respond(&mut self, token: RemoteToken, allow: bool) -> Result<()> {
        self.answer(token, allow, false)
    }

    pub fn allow_view_only(&mut self, token: RemoteToken) -> Result<()> {
        self.answer(token, true, true)
    }

    fn answer(&mut self, token: RemoteToken, allow: bool, view_only: bool) -> Result<()> {
        self.expire();
        let session = self.current.as_mut().filter(|session| {
            session.status.token == token && session.status.phase == RemotePhase::Incoming
        });
        let Some(session) = session else {
            anyhow::bail!("远程桌面请求已结束")
        };
        if allow {
            ensure!(!view_only || session.link.updates, "对方版本不支持仅查看");
            let reply = if view_only {
                RemoteMessage::ViewOnly
            } else {
                RemoteMessage::Accept
            };
            session
                .link
                .commands
                .try_send(Packet::Remote(token.id, reply))?;
            session.status.view_only = view_only;
            session.status.phase = RemotePhase::Sharing;
            session.deadline = Instant::now() + FRAME_TIMEOUT;
            session.last_input = Instant::now();
        } else {
            self.end(token, "已拒绝远程桌面请求。", true);
        }
        Ok(())
    }

    pub fn end(&mut self, token: RemoteToken, notice: &str, notify: bool) {
        if self
            .current
            .as_ref()
            .is_some_and(|session| session.status.token == token)
        {
            let session = self.current.take().unwrap();
            session.link.screen.send_replace(None);
            session.link.cursor.send_replace(None);
            session.link.ack.send_replace(None);
            if let Some(worker) = session.input_worker {
                worker.unpark();
            }
            if let Some(decoder) = session.decoder {
                decoder.unpark();
            }
            if let Some(worker) = session.capture_worker {
                worker.unpark();
            }
            if notify {
                let _ = session
                    .link
                    .commands
                    .try_send(Packet::Remote(token.id, RemoteMessage::End));
            }
            self.notice = notice.into();
        }
    }

    pub fn disconnected(&mut self, link: u64) {
        if let Some(session) = &self.current
            && session.status.token.link == link
        {
            self.end(
                session.status.token,
                "设备数据连接已断开，远程桌面已结束。",
                false,
            );
        }
    }

    pub fn receive(
        &mut self,
        peer: &str,
        token: RemoteToken,
        host: bool,
        link: &RemoteLink,
        message: RemoteMessage,
    ) {
        self.expire();
        if matches!(message, RemoteMessage::Request) {
            // Assign opposite halves of the session ID space to the two connection roles.
            if token.id <= 1 || token.id & 1 != u64::from(host) {
                return;
            }
            if self.current.is_none() {
                self.begin(peer, token, RemotePhase::Incoming, link);
            } else if self
                .current
                .as_ref()
                .is_some_and(|session| session.status.token != token)
            {
                let _ = link
                    .commands
                    .try_send(Packet::Remote(token.id, RemoteMessage::End));
            }
            return;
        }
        let Some(session) = self
            .current
            .as_mut()
            .filter(|session| session.status.token == token)
        else {
            return;
        };
        match message {
            RemoteMessage::Accept | RemoteMessage::ViewOnly
                if session.status.phase == RemotePhase::Requested =>
            {
                let view_only = matches!(message, RemoteMessage::ViewOnly);
                if view_only && !session.link.updates {
                    return;
                }
                session.status.view_only = view_only;
                session.status.phase = RemotePhase::Viewing;
                session.deadline = Instant::now() + FRAME_TIMEOUT;
            }
            RemoteMessage::End => self.end(token, "对方结束或拒绝了远程桌面请求。", false),
            RemoteMessage::Frame(frame)
                if session.status.phase == RemotePhase::Viewing
                    && !session.link.clear
                    && frame.len() <= wire::MAX_SCREEN
                    && frame.starts_with(b"\xff\xd8") =>
            {
                session.queue_frame(FrameData::Full(Arc::new(ClearFrame { jpeg: frame })), None);
            }
            RemoteMessage::ClearFrame(frame)
                if session.status.phase == RemotePhase::Viewing
                    && session.link.clear
                    && !session.link.frame_ack
                    && frame.jpeg.len() <= wire::MAX_REMOTE_JPEG
                    && frame.jpeg.starts_with(b"\xff\xd8") =>
            {
                session.queue_frame(FrameData::Full(frame), None);
            }
            RemoteMessage::PacedFrame(sequence, frame)
                if session.status.phase == RemotePhase::Viewing
                    && session.link.frame_ack
                    && session.awaiting_ack.is_none()
                    && sequence == session.next_frame
                    && frame.jpeg.len() <= wire::MAX_REMOTE_JPEG
                    && frame.jpeg.starts_with(b"\xff\xd8") =>
            {
                session.next_frame += 1;
                session.queue_frame(FrameData::Full(frame), Some(sequence));
            }
            RemoteMessage::Region(sequence, origin, png)
                if session.accepts_update(sequence)
                    && png.len() <= wire::MAX_REGION_BYTES
                    && png.starts_with(b"\x89PNG\r\n\x1a\n") =>
            {
                session.next_frame += 1;
                session.queue_frame(FrameData::Region(origin, png), Some(sequence));
            }
            RemoteMessage::Unchanged(sequence) if session.accepts_update(sequence) => {
                session.next_frame += 1;
                session.awaiting_ack = Some(sequence);
                self.frame_displayed(token, Some(sequence));
            }
            RemoteMessage::FrameAck(sequence)
                if session.status.phase == RemotePhase::Sharing
                    && session.link.frame_ack
                    && session.awaiting_ack == Some(sequence) =>
            {
                session.awaiting_ack = None;
                if session.resume_after == Some(sequence) {
                    session.input_paused = false;
                    session.resume_after = None;
                }
                if let Some(sent) = session.sent_at.take() {
                    session.ack_time = sent.elapsed();
                }
                if let Some(worker) = &session.capture_worker {
                    worker.unpark();
                }
            }
            RemoteMessage::SetResolution(resolution)
                if session.status.phase == RemotePhase::Sharing && session.link.resolution =>
            {
                session.status.resolution = Some(resolution);
            }
            RemoteMessage::Cursor(cursor)
                if session.status.phase == RemotePhase::Viewing && session.link.clear =>
            {
                session.status.cursor = cursor;
            }
            RemoteMessage::Input(inputs)
                if session.status.phase == RemotePhase::Sharing && session.has_frame =>
            {
                if session.status.view_only && !inputs.is_empty() {
                    return;
                }
                if session.input_paused {
                    session.last_input = Instant::now();
                    return;
                }
                if inputs.len() > MAX_INPUTS.saturating_sub(session.inputs.len()) {
                    self.end(token, "远程输入过多，会话已结束。", true);
                } else {
                    session.last_input = Instant::now();
                    // Pointer movement can be superseded between clicks, never across them.
                    for input in inputs {
                        if let (RemoteInput::Move(_), Some(last @ RemoteInput::Move(_))) =
                            (input, session.inputs.last_mut())
                        {
                            *last = input;
                        } else {
                            session.inputs.push(input);
                        }
                    }
                    if !session.inputs.is_empty()
                        && let Some(worker) = &session.input_worker
                    {
                        worker.unpark();
                    }
                }
            }
            _ => {}
        }
    }

    pub fn frame(&mut self, token: RemoteToken) -> Option<RemoteFrame> {
        self.expire();
        self.current
            .as_mut()
            .filter(|session| session.status.token == token)?
            .frame
            .take()
    }

    pub fn register_decoder(&mut self, token: RemoteToken, worker: Thread) {
        if let Some(session) = self.current.as_mut().filter(|session| {
            session.status.token == token && session.status.phase == RemotePhase::Viewing
        }) {
            session.decoder = Some(worker);
        }
    }

    pub fn frame_displayed(&mut self, token: RemoteToken, sequence: Option<u64>) {
        self.expire();
        if let Some(session) = self.current.as_mut().filter(|session| {
            session.status.token == token
                && session.status.phase == RemotePhase::Viewing
                && session.link.frame_ack == sequence.is_some()
                && session.awaiting_ack == sequence
        }) {
            session.awaiting_ack = None;
            session.has_frame = true;
            session.deadline = Instant::now() + FRAME_TIMEOUT;
            if let Some(sequence) = sequence {
                session.link.ack.send_replace(Some(Packet::Remote(
                    token.id,
                    RemoteMessage::FrameAck(sequence),
                )));
            }
        }
    }

    pub fn capture(&mut self) -> Option<RemoteToken> {
        self.expire();
        self.current
            .as_ref()
            .filter(|session| session.status.phase == RemotePhase::Sharing)
            .map(|session| session.status.token)
    }

    pub fn send_frame(&mut self, token: RemoteToken, frame: Vec<u8>) {
        self.publish_frame(token, RemoteMessage::Frame(frame));
    }

    pub fn send_clear_frame(&mut self, token: RemoteToken, frame: Arc<ClearFrame>) {
        self.publish_frame(token, RemoteMessage::ClearFrame(frame));
    }

    #[cfg(any(target_os = "macos", test))]
    pub fn pause_input(&mut self, token: RemoteToken) {
        if self.capture() != Some(token) {
            return;
        }
        let session = self.current.as_mut().unwrap();
        session.resume_after = None;
        if !session.input_paused {
            session.input_paused = true;
            session.inputs.clear();
            if !session.status.view_only {
                session.inputs.push(RemoteInput::Release);
            }
            if let Some(worker) = &session.input_worker {
                worker.unpark();
            }
        }
    }

    #[cfg(any(target_os = "macos", test))]
    pub fn resume_with_frame(&mut self, token: RemoteToken, frame: Arc<ClearFrame>) {
        if !self.ready_for_frame(token) {
            return;
        }
        self.send_clear_frame(token, frame);
        if let Some(session) = &mut self.current {
            session.resume_after = session.awaiting_ack;
            session.input_paused = session.resume_after.is_some();
        }
    }

    pub fn send_region(&mut self, token: RemoteToken, origin: [u16; 2], png: Vec<u8>) {
        if let Some(session) = &self.current
            && session.link.updates
            && session.has_frame
        {
            self.publish_frame(
                token,
                RemoteMessage::Region(session.next_frame, origin, png),
            );
        }
    }

    pub fn send_unchanged(&mut self, token: RemoteToken) {
        if let Some(session) = &self.current
            && session.link.updates
            && session.has_frame
        {
            self.publish_frame(token, RemoteMessage::Unchanged(session.next_frame));
        }
    }

    pub fn ready_for_frame(&mut self, token: RemoteToken) -> bool {
        self.capture() == Some(token) && self.current.as_ref().unwrap().awaiting_ack.is_none()
    }

    pub fn prepare_resolution(&mut self, token: RemoteToken) -> Option<RemoteResolution> {
        if self.capture() != Some(token) {
            return None;
        }
        let session = self.current.as_mut()?;
        session
            .capture_worker
            .get_or_insert_with(std::thread::current);
        Some(session.status.resolution.unwrap_or_default())
    }

    pub fn record_timing(&mut self, token: RemoteToken, capture: Duration, encode: Duration) {
        if let Some(session) = self
            .current
            .as_mut()
            .filter(|session| session.status.token == token)
        {
            session.status.frame_timing = Some([capture, encode, session.ack_time]);
        }
    }

    pub fn capture_resolution(&mut self, token: RemoteToken) -> Option<RemoteResolution> {
        self.ready_for_frame(token).then(|| {
            self.current
                .as_ref()
                .unwrap()
                .status
                .resolution
                .unwrap_or_default()
        })
    }

    pub fn set_resolution(
        &mut self,
        token: RemoteToken,
        resolution: RemoteResolution,
    ) -> Result<()> {
        self.expire();
        let session = self
            .current
            .as_mut()
            .filter(|session| {
                session.status.token == token
                    && session.status.phase == RemotePhase::Viewing
                    && session.link.resolution
            })
            .ok_or_else(|| anyhow::anyhow!("当前会话无法切换分辨率"))?;
        if session.status.resolution != Some(resolution) {
            session.link.commands.try_send(Packet::Remote(
                token.id,
                RemoteMessage::SetResolution(resolution),
            ))?;
            session.status.resolution = Some(resolution);
        }
        Ok(())
    }

    fn publish_frame(&mut self, token: RemoteToken, frame: RemoteMessage) {
        if self.ready_for_frame(token) {
            let session = self.current.as_mut().unwrap();
            let frame = if session.link.frame_ack {
                let sequence = session.next_frame;
                session.next_frame += 1;
                session.awaiting_ack = Some(sequence);
                session.sent_at =
                    (!matches!(frame, RemoteMessage::Unchanged(_))).then(Instant::now);
                match frame {
                    RemoteMessage::ClearFrame(frame) => RemoteMessage::PacedFrame(sequence, frame),
                    frame => frame,
                }
            } else {
                frame
            };
            session
                .link
                .screen
                .send_replace(Some(Packet::Remote(token.id, frame)));
            session.has_frame = true;
            session.deadline = Instant::now() + FRAME_TIMEOUT;
        }
    }

    pub fn send_cursor(&mut self, token: RemoteToken, cursor: Option<ScreenPoint>) {
        if self.capture() == Some(token) {
            let session = self.current.as_mut().unwrap();
            if session.link.clear && session.status.cursor != cursor {
                session.status.cursor = cursor;
                session.link.cursor.send_replace(Some(Packet::Remote(
                    token.id,
                    RemoteMessage::Cursor(cursor),
                )));
            }
        }
    }

    pub fn register_input_worker(&mut self, token: RemoteToken, worker: Thread) {
        if self.capture() == Some(token) {
            self.current.as_mut().unwrap().input_worker = Some(worker);
        }
    }

    pub fn apply_input(
        &mut self,
        token: RemoteToken,
        apply: impl FnMut(RemoteInput) -> Result<()>,
    ) -> bool {
        if self.capture() != Some(token) {
            return false;
        }
        let session = self.current.as_mut().unwrap();
        let result = session.inputs.drain(..).try_for_each(apply);
        if let Err(error) = result {
            self.end(token, &format!("远程输入失败：{error:#}"), true);
            return false;
        }
        true
    }

    pub fn can_send_input(&mut self, token: RemoteToken) -> bool {
        self.expire();
        self.current.as_ref().is_some_and(|session| {
            session.status.token == token
                && session.status.phase == RemotePhase::Viewing
                && session.has_frame
        })
    }

    pub fn send_input(&mut self, token: RemoteToken, inputs: Vec<RemoteInput>) -> Result<()> {
        self.expire();
        let Some(session) = self.current.as_ref().filter(|session| {
            session.status.token == token
                && session.status.phase == RemotePhase::Viewing
                && session.has_frame
        }) else {
            anyhow::bail!("远程桌面未就绪")
        };
        ensure!(
            !session.status.view_only || inputs.is_empty(),
            "对方仅允许查看"
        );
        if inputs.len() > MAX_INPUTS
            || session
                .link
                .input
                .try_send(Packet::Remote(token.id, RemoteMessage::Input(inputs)))
                .is_err()
        {
            self.end(token, "数据连接繁忙，已结束远程控制。", true);
            anyhow::bail!("数据连接繁忙");
        }
        Ok(())
    }
}

impl Session {
    fn accepts_update(&self, sequence: u64) -> bool {
        self.status.phase == RemotePhase::Viewing
            && self.link.updates
            && self.has_frame
            && self.awaiting_ack.is_none()
            && sequence == self.next_frame
    }

    fn queue_frame(&mut self, image: FrameData, sequence: Option<u64>) {
        self.awaiting_ack = sequence;
        self.frame = Some(RemoteFrame { image, sequence });
        if let Some(decoder) = &self.decoder {
            decoder.unpark();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_only_blocks_input_on_both_ends_and_updates_require_display_ack() -> Result<()> {
        let (commands, _command_in) = mpsc::channel(8);
        let (input, mut input_in) = mpsc::channel(4);
        let link = RemoteLink {
            commands,
            input,
            screen: watch::channel(None).0,
            clear: true,
            frame_ack: true,
            resolution: true,
            updates: true,
            macos: false,
            ack: watch::channel(None).0,
            cursor: watch::channel(None).0,
        };
        let mut sharing = RemoteDesk::default();
        let mut viewing = RemoteDesk::default();
        viewing.request("sharer", 7, false, &link)?;
        let token = viewing.status().unwrap().token;
        sharing.receive("viewer", token, true, &link, RemoteMessage::Request);
        assert!(
            sharing
                .allow_view_only(RemoteToken { link: 8, ..token })
                .is_err()
        );
        sharing.allow_view_only(token)?;
        viewing.receive("sharer", token, false, &link, RemoteMessage::ViewOnly);
        let full = Arc::new(ClearFrame {
            jpeg: vec![255, 216],
        });
        sharing.send_clear_frame(token, full.clone());
        sharing.receive(
            "viewer",
            token,
            true,
            &link,
            RemoteMessage::Input(vec![RemoteInput::Release]),
        );
        assert!(sharing.apply_input(token, |_| panic!("read-only input was applied")));
        let patch =
            |sequence| RemoteMessage::Region(sequence, [1, 1], b"\x89PNG\r\n\x1a\n".to_vec());
        viewing.receive("sharer", token, false, &link, patch(1));
        assert!(viewing.frame(token).is_none());
        viewing.receive(
            "sharer",
            token,
            false,
            &link,
            RemoteMessage::PacedFrame(1, full),
        );
        assert_eq!(viewing.frame(token).unwrap().sequence, Some(1));
        viewing.frame_displayed(token, Some(2));
        viewing.receive("sharer", token, false, &link, patch(2));
        assert!(viewing.frame(token).is_none());
        viewing.frame_displayed(token, Some(1));
        assert!(
            viewing
                .send_input(token, vec![RemoteInput::Release])
                .is_err()
        );
        viewing.send_input(token, vec![])?;
        assert!(
            matches!(input_in.try_recv()?, Packet::Remote(_, RemoteMessage::Input(inputs)) if inputs.is_empty())
        );
        viewing.receive("sharer", token, false, &link, patch(2));
        viewing.receive("sharer", token, false, &link, patch(3));
        assert_eq!(viewing.frame(token).unwrap().sequence, Some(2));
        viewing.frame_displayed(token, Some(2));
        viewing.receive("sharer", token, false, &link, RemoteMessage::Unchanged(3));
        assert!(matches!(
            &*link.ack.borrow(),
            Some(Packet::Remote(_, RemoteMessage::FrameAck(3)))
        ));
        Ok(())
    }

    #[test]
    fn suspended_capture_releases_input_and_waits_for_resumed_frame_ack() -> Result<()> {
        let (commands, _receiver) = mpsc::channel(4);
        let link = RemoteLink {
            commands,
            input: mpsc::channel(4).0,
            screen: watch::channel(None).0,
            clear: true,
            frame_ack: true,
            resolution: true,
            updates: true,
            macos: false,
            ack: watch::channel(None).0,
            cursor: watch::channel(None).0,
        };
        let mut desk = RemoteDesk::default();
        let token = RemoteToken { link: 7, id: 3 };
        let frame = Arc::new(ClearFrame {
            jpeg: vec![255, 216],
        });
        let movement = || RemoteMessage::Input(vec![RemoteInput::Move([10, 20])]);
        desk.receive("viewer", token, true, &link, RemoteMessage::Request);
        desk.respond(token, true)?;
        desk.send_clear_frame(token, frame.clone());
        desk.receive("viewer", token, true, &link, movement());
        desk.pause_input(token);
        desk.receive("viewer", token, true, &link, RemoteMessage::FrameAck(1));
        desk.receive("viewer", token, true, &link, movement());
        assert!(matches!(
            desk.current.as_ref().unwrap().inputs.as_slice(),
            [RemoteInput::Release]
        ));
        desk.apply_input(token, |_| Ok(()));
        desk.resume_with_frame(token, frame);
        desk.receive("viewer", token, true, &link, movement());
        assert!(desk.current.as_ref().unwrap().inputs.is_empty());
        desk.receive("viewer", token, true, &link, RemoteMessage::FrameAck(2));
        desk.receive("viewer", token, true, &link, movement());
        assert!(matches!(
            desk.current.as_ref().unwrap().inputs.as_slice(),
            [RemoteInput::Move([10, 20])]
        ));
        Ok(())
    }

    #[test]
    fn input_requires_local_approval_a_frame_and_the_same_connection() -> Result<()> {
        let (commands, mut command_in) = mpsc::channel(8);
        let (input, _) = mpsc::channel(4);
        let (screen, frames) = watch::channel(None);
        let link = RemoteLink {
            commands,
            input,
            screen,
            clear: false,
            frame_ack: false,
            resolution: false,
            updates: false,
            macos: false,
            ack: watch::channel(None).0,
            cursor: watch::channel(None).0,
        };
        let mut desk = RemoteDesk::default();
        let token = RemoteToken { link: 7, id: 3 };
        let other = RemoteToken { link: 9, ..token };
        let input = || RemoteMessage::Input(vec![RemoteInput::Release]);

        desk.receive("viewer", token, true, &link, RemoteMessage::Request);
        desk.receive("viewer", token, true, &link, RemoteMessage::Accept);
        desk.receive("viewer", token, true, &link, input());
        desk.send_frame(token, vec![255, 216]);
        assert!(frames.borrow().is_none());
        assert_eq!(desk.status().unwrap().phase, RemotePhase::Incoming);
        assert!(desk.respond(other, true).is_err());

        desk.respond(token, true)?;
        assert!(matches!(
            command_in.try_recv()?,
            Packet::Remote(3, RemoteMessage::Accept)
        ));
        desk.receive("viewer", token, true, &link, input());
        desk.send_frame(token, vec![255, 216]);
        assert!(frames.borrow().is_some());
        desk.receive("other", other, true, &link, input());
        desk.apply_input(token, |_| {
            panic!("input queued before consent or from another link")
        });
        desk.receive("viewer", token, true, &link, input());
        let mut applied = 0;
        desk.apply_input(token, |_| {
            applied += 1;
            Ok(())
        });
        assert_eq!(applied, 1);

        let button = RemoteInput::Button([3, 4], wire::MouseButton::Left, true);
        for batch in [
            vec![RemoteInput::Move([1, 2])],
            vec![
                RemoteInput::Move([3, 4]),
                button,
                RemoteInput::Move([5, 6]),
                RemoteInput::Move([7, 8]),
            ],
        ] {
            desk.receive("viewer", token, true, &link, RemoteMessage::Input(batch));
        }
        let mut applied = Vec::new();
        desk.apply_input(token, |event| {
            applied.push(event);
            Ok(())
        });
        assert!(matches!(
            applied.as_slice(),
            [
                RemoteInput::Move([3, 4]),
                RemoteInput::Button([3, 4], wire::MouseButton::Left, true),
                RemoteInput::Move([7, 8])
            ]
        ));

        desk.receive("viewer", token, true, &link, input());
        desk.disconnected(token.link);
        desk.apply_input(token, |_| panic!("input applied after disconnect"));
        assert!(frames.borrow().is_none());
        assert!(desk.status().is_none());
        Ok(())
    }

    #[test]
    fn viewing_requires_acceptance_and_a_decoded_frame() -> Result<()> {
        let (commands, mut command_in) = mpsc::channel(8);
        let (input, mut input_in) = mpsc::channel(4);
        let link = RemoteLink {
            commands,
            input,
            screen: watch::channel(None).0,
            clear: false,
            frame_ack: false,
            resolution: false,
            updates: false,
            macos: false,
            ack: watch::channel(None).0,
            cursor: watch::channel(None).0,
        };
        let mut desk = RemoteDesk::default();
        desk.request("sharer", 7, false, &link)?;
        let token = desk.status().unwrap().token;
        assert!(matches!(
            command_in.try_recv()?,
            Packet::Remote(_, RemoteMessage::Request)
        ));
        desk.receive(
            "sharer",
            token,
            false,
            &link,
            RemoteMessage::Frame(vec![255, 216]),
        );
        assert!(desk.frame(token).is_none());
        desk.receive("sharer", token, false, &link, RemoteMessage::Accept);
        assert!(desk.send_input(token, vec![]).is_err());
        desk.receive(
            "sharer",
            token,
            false,
            &link,
            RemoteMessage::Frame(vec![255, 216]),
        );
        assert!(desk.frame(token).is_some());
        desk.frame_displayed(token, None);
        desk.send_input(token, vec![RemoteInput::Release])?;
        assert!(matches!(
            input_in.try_recv()?,
            Packet::Remote(_, RemoteMessage::Input(_))
        ));
        desk.receive("sharer", token, false, &link, RemoteMessage::End);
        assert!(!desk.can_send_input(token));
        Ok(())
    }
}
