use crate::{
    config::{self, PetHome, PetHomeSide, PetReminders, PetSkin, Role, Settings},
    network::Network,
    wire::{Furniture, PetStory},
};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

unsafe extern "C" {
    fn ery_pet_update(
        slot: i32,
        count: i32,
        elapsed: u64,
        mode: i32,
        skin: i32,
        home: i32,
        home_percent: i32,
        clickable: i32,
    ) -> i32;
    fn ery_pet_stop();
    #[cfg(windows)]
    fn ery_pet_shutdown();
    fn ery_pet_reminders_configure(rest_minutes: u32, water_minutes: u32, skin: i32) -> i32;
    fn ery_pet_theater_play(story: i32, role: i32, skin: i32, left: i32) -> i32;
    fn ery_pet_theater_stop();
    fn ery_pet_lounge_set(stock: i32, left: i32) -> i32;
    fn ery_pet_set_todo_handler(handler: Option<extern "C" fn()>);
    fn ery_pet_todo_sprite(pixels: *mut u32, skin: i32, reaction: i32);
    fn ery_pet_home_sprite(pixels: *mut u32, home: i32, skin: i32);
    fn ery_pet_set_news_badge(unread: i32);
}

static TODO_WAKE: Mutex<Option<eframe::egui::Context>> = Mutex::new(None);
static TODO_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn open_todo() {
    TODO_REQUESTED.store(true, Ordering::Release);
    let ctx = TODO_WAKE.lock().unwrap().clone();
    if let Some(ctx) = ctx {
        ctx.request_repaint_of(eframe::egui::ViewportId::ROOT);
    }
}

pub fn todo_sprite(skin: PetSkin, reaction: i32) -> eframe::egui::ColorImage {
    sprite(|pixels| unsafe { ery_pet_todo_sprite(pixels, skin as i32, reaction) })
}

pub fn home_sprite(home: PetHome, skin: PetSkin) -> eframe::egui::ColorImage {
    sprite(|pixels| unsafe { ery_pet_home_sprite(pixels, home as i32, skin as i32) })
}

pub fn set_news_badge(unread: bool) {
    unsafe { ery_pet_set_news_badge(i32::from(unread)) };
}

fn sprite(paint: impl FnOnce(*mut u32)) -> eframe::egui::ColorImage {
    let mut pixels = vec![0; 72 * 48];
    paint(pixels.as_mut_ptr());
    eframe::egui::ColorImage::new(
        [72, 48],
        pixels
            .into_iter()
            .map(|pixel| {
                eframe::egui::Color32::from_rgba_unmultiplied(
                    (pixel >> 16) as u8,
                    (pixel >> 8) as u8,
                    pixel as u8,
                    (pixel >> 24) as u8,
                )
            })
            .collect(),
    )
}

#[repr(i32)]
enum TheaterRole {
    Solo,
    Lead,
    Guest,
}

const THEATER_DURATION: Duration = Duration::from_millis(11_800);
const FIRST_MOVE: Duration = Duration::from_secs(45);
const NEXT_MOVE: Duration = Duration::from_secs(360);
const CINEMA_SCENE: i32 = 6;
const FIRST_CINEMA: Duration = Duration::from_secs(30);
const NEXT_CINEMA: Duration = Duration::from_secs(480);
const OVERLAY_FIRST_RETRY: Duration = Duration::from_millis(250);
const OVERLAY_MAX_RETRY: Duration = Duration::from_secs(4);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayNotice {
    Retrying,
    Recovered,
}

#[derive(Default)]
struct OverlayRetry(Option<(Instant, Duration)>);

impl OverlayRetry {
    fn ready(&self, now: Instant) -> bool {
        self.0.is_none_or(|(retry_at, _)| now >= retry_at)
    }

    fn record(&mut self, now: Instant, running: bool) -> Option<OverlayNotice> {
        if running {
            return self.0.take().map(|_| OverlayNotice::Recovered);
        }
        let delay = self.0.map_or(OVERLAY_FIRST_RETRY, |(_, delay)| {
            (delay * 2).min(OVERLAY_MAX_RETRY)
        });
        self.0
            .replace((now + delay, delay))
            .is_none()
            .then_some(OverlayNotice::Retrying)
    }
}

#[derive(Default)]
struct CinemaSchedule(Option<Instant>);

impl CinemaSchedule {
    fn check(&mut self, now: Instant, ready: bool, busy: bool) -> bool {
        if !ready {
            self.0 = None;
            return false;
        }
        let due = *self.0.get_or_insert(now + FIRST_CINEMA);
        if !busy && now >= due {
            self.0 = Some(now + NEXT_CINEMA);
            true
        } else {
            false
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Lounge {
    stock: u8,
    left: bool,
}

impl Lounge {
    fn load(path: &Path) -> Self {
        let mut state = config::load::<Self>(path).unwrap_or_default();
        state.stock &= Furniture::STOCK_MASK;
        state
    }

    fn place(&mut self, path: &Path, furniture: Furniture, left: bool) -> anyhow::Result<()> {
        if self.stock & furniture.bit() == 0 {
            let next = Self {
                stock: self.stock | furniture.bit(),
                left,
            };
            config::save(path, &next)?;
            *self = next;
        }
        Ok(())
    }
}

#[derive(Default)]
struct MovingSchedule {
    due: Option<Instant>,
    next: usize,
}

impl MovingSchedule {
    fn check(&mut self, now: Instant, ready: bool, busy: bool) -> Option<Furniture> {
        if !ready {
            self.due = None;
            return None;
        }
        let due = *self.due.get_or_insert(now + FIRST_MOVE);
        if !busy && now >= due {
            self.due = Some(now + NEXT_MOVE);
            Some(Furniture::ALL[self.next])
        } else {
            None
        }
    }

    fn dispatched(&mut self) {
        self.next = (self.next + 1) % Furniture::ALL.len();
    }
}

pub struct Pet {
    skin: PetSkin,
    walk: bool,
    delivery: bool,
    clickable: bool,
    home: PetHome,
    home_side: PetHomeSide,
    overlay_requested: bool,
    overlay_retry: OverlayRetry,
    local_epoch: Instant,
    theater_until: Option<Instant>,
    next_story: usize,
    movers: bool,
    moving_schedule: MovingSchedule,
    lounge_enabled: bool,
    lounge_path: PathBuf,
    lounge: Lounge,
    lounge_shown: Option<Lounge>,
    pending_furniture: Option<(Furniture, bool, Instant)>,
    cinema: bool,
    cinema_schedule: CinemaSchedule,
}

impl Pet {
    pub fn new(settings: &Settings, directory: &Path, ctx: &eframe::egui::Context) -> Self {
        let lounge_path = directory.join("pet-lounge.json");
        *TODO_WAKE.lock().unwrap() = Some(ctx.clone());
        unsafe { ery_pet_set_todo_handler(Some(open_todo)) };
        Self {
            skin: settings.pet_skin,
            walk: settings.desktop_pet,
            delivery: settings.pet_delivery,
            clickable: settings.pet_clickable,
            home: settings.pet_home,
            home_side: settings.pet_home_side,
            overlay_requested: false,
            overlay_retry: OverlayRetry::default(),
            local_epoch: Instant::now(),
            theater_until: None,
            movers: settings.pet_movers,
            moving_schedule: MovingSchedule::default(),
            lounge_enabled: settings.role == Role::Client && settings.pet_lounge,
            lounge: Lounge::load(&lounge_path),
            lounge_path,
            lounge_shown: None,
            pending_furniture: None,
            cinema: settings.pet_cinema,
            cinema_schedule: CinemaSchedule::default(),
            next_story: crate::config::load::<usize>(&directory.join("pet-theater.json"))
                .unwrap_or_default()
                % PetStory::ALL.len(),
        }
    }

    pub fn take_todo_request(&self) -> bool {
        TODO_REQUESTED.swap(false, Ordering::AcqRel)
    }

    fn theater_busy(&self) -> bool {
        self.theater_until
            .is_some_and(|until| Instant::now() < until)
    }

    fn play_scene(&mut self, scene: i32, role: TheaterRole, left: bool) -> anyhow::Result<()> {
        anyhow::ensure!(
            unsafe { ery_pet_theater_play(scene, role as i32, self.skin as i32, i32::from(left)) }
                != 0,
            "无法显示宠物短剧"
        );
        self.theater_until = Some(Instant::now() + THEATER_DURATION);
        Ok(())
    }

    pub fn play_theater(
        &mut self,
        network: Option<&Network>,
        directory: &Path,
    ) -> anyhow::Result<()> {
        if self.theater_busy() {
            return Ok(());
        }
        let story = PetStory::ALL[self.next_story];
        let role = if network.is_some_and(|network| network.send_pet_theater(story)) {
            TheaterRole::Lead
        } else {
            TheaterRole::Solo
        };
        self.play_scene(story as i32, role, false)?;
        self.next_story = (self.next_story + 1) % PetStory::ALL.len();
        crate::config::save(&directory.join("pet-theater.json"), &self.next_story)
            .map_err(|error| error.context("无法保存短剧轮播进度"))
    }

    pub fn join_theater(&mut self, story: PetStory, received: Instant) -> anyhow::Result<()> {
        if self.theater_busy() || received.elapsed() > Duration::from_secs(1) {
            return Ok(());
        }
        self.play_scene(story as i32, TheaterRole::Guest, false)
    }

    pub fn join_move(
        &mut self,
        furniture: Furniture,
        left: bool,
        received: Instant,
    ) -> anyhow::Result<()> {
        if !self.movers || self.theater_busy() || received.elapsed() > Duration::from_secs(1) {
            return Ok(());
        }
        if self.lounge_enabled && self.lounge.stock & furniture.bit() != 0 {
            return Ok(());
        }
        self.play_scene(furniture as i32, TheaterRole::Guest, left)?;
        if self.lounge_enabled
            && let Some(until) = self.theater_until
        {
            self.pending_furniture = Some((furniture, left, until));
        }
        Ok(())
    }

    pub fn lounge_stock(&self) -> u8 {
        self.lounge.stock
    }

    pub fn join_cinema(&mut self, received: Instant) -> anyhow::Result<()> {
        if !self.cinema
            || !self.lounge_enabled
            || self.lounge.stock & Furniture::Sofa.bit() == 0
            || self.theater_busy()
            || received.elapsed() > Duration::from_secs(1)
        {
            return Ok(());
        }
        self.play_scene(CINEMA_SCENE, TheaterRole::Guest, self.lounge.left)
    }

    pub fn update_cinema(&mut self, network: Option<&Network>) -> anyhow::Result<()> {
        let ready = self.cinema && network.is_some_and(Network::pet_cinema_ready);
        let busy = self.theater_busy();
        if self.cinema_schedule.check(Instant::now(), ready, busy)
            && let Some(left) = network.and_then(Network::send_pet_cinema)
        {
            self.play_scene(CINEMA_SCENE, TheaterRole::Lead, left)?;
        }
        Ok(())
    }

    pub fn update_lounge(&mut self, network: Option<&Network>) -> anyhow::Result<()> {
        if let Some((furniture, left, until)) = self.pending_furniture
            && Instant::now() >= until
        {
            self.pending_furniture = None;
            self.lounge.place(&self.lounge_path, furniture, left)?;
            if let Some(network) = network {
                network.set_lounge_stock(self.lounge.stock);
            }
        }
        let visible = if self.lounge_enabled {
            self.lounge
        } else {
            Lounge::default()
        };
        if self.lounge_shown != Some(visible) {
            self.lounge_shown = Some(visible);
            anyhow::ensure!(
                unsafe { ery_pet_lounge_set(i32::from(visible.stock), i32::from(visible.left)) }
                    != 0,
                "无法显示宠物休息室"
            );
        }
        Ok(())
    }

    pub fn update_movers(&mut self, network: Option<&Network>) -> anyhow::Result<()> {
        let ready = self.movers && network.is_some_and(Network::pet_movers_ready);
        let busy = self.theater_busy();
        if let Some(preferred) = self.moving_schedule.check(Instant::now(), ready, busy)
            && let Some((furniture, left)) =
                network.and_then(|network| network.send_pet_move(preferred))
        {
            self.moving_schedule.dispatched();
            self.play_scene(furniture as i32, TheaterRole::Lead, left)?;
        }
        Ok(())
    }

    pub fn configure(&mut self, settings: &Settings) {
        self.skin = settings.pet_skin;
        self.walk = settings.desktop_pet;
        self.delivery = settings.pet_delivery;
        self.clickable = settings.pet_clickable;
        self.movers = settings.pet_movers;
        self.cinema = settings.pet_cinema;
        self.lounge_enabled = settings.role == Role::Client && settings.pet_lounge;
        if !self.lounge_enabled {
            self.pending_furniture = None;
        }
        self.lounge_shown = None;
        self.home = settings.pet_home;
        self.home_side = settings.pet_home_side;
    }

    fn hide(&mut self) {
        self.overlay_retry = OverlayRetry::default();
        if std::mem::take(&mut self.overlay_requested) {
            unsafe { ery_pet_stop() };
        }
    }

    pub fn update(&mut self, network: Option<&Network>) -> Option<OverlayNotice> {
        let mode = network.filter(|_| self.delivery).map_or(0, |net| {
            let file = net.files.view();
            match (
                file.active,
                file.received,
                file.pending,
                file.started.is_some(),
            ) {
                (true, true, true, _) => 2,
                (true, false, _, false) => 1,
                (true, false, _, true) => 3,
                _ => 0,
            }
        });
        if !self.walk && mode == 0 {
            self.hide();
            return None;
        }
        if !self.overlay_retry.ready(Instant::now()) {
            return None;
        }
        let (slot, count, elapsed) = if self.walk {
            network.and_then(Network::pet_route).unwrap_or((
                0,
                1,
                self.local_epoch.elapsed().as_millis() as u64,
            ))
        } else {
            (0, 0, 0)
        };
        self.overlay_requested = true;
        let running = unsafe {
            ery_pet_update(
                i32::from(slot),
                i32::from(count),
                elapsed,
                mode,
                self.skin as i32,
                if self.walk { self.home } else { PetHome::None } as i32,
                self.home_side as i32,
                i32::from(self.clickable),
            )
        } != 0;
        self.overlay_retry.record(Instant::now(), running)
    }
}

pub fn configure_reminders(mut reminders: PetReminders, skin: PetSkin) -> bool {
    reminders.clamp_minutes();
    let rest = if reminders.rest {
        reminders.rest_minutes
    } else {
        0
    };
    let water = if reminders.water {
        reminders.water_minutes
    } else {
        0
    };
    unsafe { ery_pet_reminders_configure(u32::from(rest), u32::from(water), skin as i32) != 0 }
}

impl Drop for Pet {
    fn drop(&mut self) {
        *TODO_WAKE.lock().unwrap() = None;
        unsafe {
            ery_pet_set_todo_handler(None);
            ery_pet_lounge_set(0, 0);
            ery_pet_theater_stop();
            ery_pet_reminders_configure(0, 0, 0);
            #[cfg(windows)]
            ery_pet_shutdown();
            #[cfg(target_os = "macos")]
            ery_pet_stop();
        };
        TODO_REQUESTED.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn overlay_retries_after_startup_failure_and_reports_recovery_once() {
        let mut retry = OverlayRetry::default();
        let start = Instant::now();
        assert!(retry.ready(start));
        assert_eq!(retry.record(start, false), Some(OverlayNotice::Retrying));
        assert!(!retry.ready(start + Duration::from_millis(249)));

        let mut attempt = start + OVERLAY_FIRST_RETRY;
        for delay in [500, 1000, 2000, 4000, 4000] {
            assert!(retry.ready(attempt));
            assert_eq!(retry.record(attempt, false), None);
            assert!(!retry.ready(attempt + Duration::from_millis(delay - 1)));
            attempt += Duration::from_millis(delay);
        }
        assert!(retry.ready(attempt));
        assert_eq!(retry.record(attempt, true), Some(OverlayNotice::Recovered));
        assert_eq!(retry.record(attempt, true), None);
        assert!(retry.ready(attempt));
        assert_eq!(retry.record(attempt, false), Some(OverlayNotice::Retrying));
        assert!(retry.ready(attempt + OVERLAY_FIRST_RETRY));
    }

    #[test]
    fn home_previews_match_the_selected_style_and_pet() {
        use crate::config::{PetHome, PetSkin};
        use eframe::egui::Color32;
        let empty = super::home_sprite(PetHome::None, PetSkin::Cat);
        assert!(
            empty
                .pixels
                .iter()
                .all(|pixel| *pixel == Color32::TRANSPARENT)
        );
        let dog_house = super::home_sprite(PetHome::Kennel, PetSkin::Dog);
        let cat_house = super::home_sprite(PetHome::Kennel, PetSkin::Cat);
        let cat_cushion = super::home_sprite(PetHome::Cushion, PetSkin::Cat);
        let cat_box = super::home_sprite(PetHome::Box, PetSkin::Cat);
        let duck_house = super::home_sprite(PetHome::Kennel, PetSkin::Ducks);
        assert_eq!(cat_house.size, [72, 48]);
        assert_ne!(dog_house.pixels, cat_house.pixels);
        assert_ne!(duck_house.pixels, cat_house.pixels);
        assert_ne!(cat_house.pixels, cat_cushion.pixels);
        assert_ne!(cat_cushion.pixels, cat_box.pixels);
    }

    use super::*;

    #[test]
    fn cinema_waits_for_ready_lounge_and_does_not_interrupt_other_scenes() {
        let start = Instant::now();
        let mut schedule = CinemaSchedule::default();
        assert!(!schedule.check(start, false, false));
        assert!(!schedule.check(start, true, false));
        let first = start + FIRST_CINEMA;
        assert!(!schedule.check(first, true, true));
        assert!(schedule.check(first, true, false));
        assert!(!schedule.check(first, true, false));
        let later = first + NEXT_CINEMA * 3;
        assert!(schedule.check(later, true, false));
        assert!(!schedule.check(later, true, false));
        assert!(!schedule.check(later, false, false));
        assert!(!schedule.check(later + NEXT_CINEMA, true, false));
    }

    #[test]
    fn lounge_restores_after_restart_and_ignores_duplicate_delivery() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("pet-lounge.json");
        let mut lounge = Lounge::load(&path);
        assert_eq!(lounge.stock, 0);
        lounge.place(&path, Furniture::Sofa, true)?;
        let mut restored = Lounge::load(&path);
        assert_eq!(restored.stock, Furniture::Sofa.bit());
        assert!(restored.left);
        restored.place(&path, Furniture::Sofa, false)?;
        assert!(restored.left);
        assert_eq!(
            Furniture::Sofa.missing_from(restored.stock),
            Some(Furniture::Chair)
        );
        restored.place(&path, Furniture::Chair, true)?;
        restored.place(&path, Furniture::Lamp, true)?;
        assert_eq!(Lounge::load(&path).stock, Furniture::STOCK_MASK);
        assert_eq!(Furniture::Lamp.missing_from(restored.stock), None);
        Ok(())
    }

    #[test]
    fn lounge_does_not_claim_furniture_when_save_fails() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let mut lounge = Lounge::default();
        assert!(
            lounge
                .place(directory.path(), Furniture::Lamp, true)
                .is_err()
        );
        assert_eq!(lounge.stock, 0);
        Ok(())
    }

    #[test]
    fn movers_wait_for_peer_and_cycle_without_catching_up() {
        let start = Instant::now();
        let mut schedule = MovingSchedule::default();
        assert_eq!(schedule.check(start, false, false), None);
        assert_eq!(schedule.check(start, true, false), None);
        let first = start + FIRST_MOVE;
        assert_eq!(schedule.check(first, true, true), None);
        assert_eq!(schedule.check(first, true, false), Some(Furniture::Sofa));
        schedule.dispatched();

        let late = first + NEXT_MOVE * 5;
        assert_eq!(schedule.check(late, true, false), Some(Furniture::Chair));
        schedule.dispatched();
        assert_eq!(schedule.check(late, true, false), None);
        assert_eq!(schedule.check(late, false, false), None);
        assert_eq!(schedule.check(late, true, false), None);
        let reconnected = late + FIRST_MOVE;
        assert_eq!(
            schedule.check(reconnected, true, false),
            Some(Furniture::Lamp)
        );
        schedule.dispatched();
        assert_eq!(
            schedule.check(reconnected + NEXT_MOVE, true, false),
            Some(Furniture::Sofa)
        );
    }
}
