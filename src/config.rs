use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{BufReader, BufWriter, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    #[default]
    Server,
    Client,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Peer {
    pub name: String,
    pub fingerprint: String,
    pub x: i16,
    pub y: i16,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ClipPolicy {
    pub sync: bool,
    pub text: bool,
    pub html: bool,
    pub image: bool,
    pub max_kib: usize,
    pub apply_remote: bool,
    pub files: bool,
}
impl Default for ClipPolicy {
    fn default() -> Self {
        Self {
            sync: false,
            text: true,
            html: false,
            image: false,
            max_kib: 512,
            apply_remote: false,
            files: false,
        }
    }
}

pub const HISTORY_LIMIT_MAX: usize = 1000;
pub const HISTORY_CAPACITY_MIB_MAX: usize = 128;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(i32)]
pub enum PetSkin {
    #[default]
    Cat = 0,
    Dog = 1,
    Ducks = 2,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(i32)]
pub enum PetHome {
    #[default]
    None = 0,
    Box = 1,
    Kennel = 2,
    Cushion = 3,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(i32)]
pub enum PetHomeSide {
    Left = 22,
    Center = 50,
    #[default]
    Right = 78,
}

pub const PET_REMINDER_MINUTES_MAX: u16 = 720;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
pub struct PetReminders {
    pub rest: bool,
    pub rest_minutes: u16,
    pub water: bool,
    pub water_minutes: u16,
}

impl Default for PetReminders {
    fn default() -> Self {
        Self {
            rest: false,
            rest_minutes: 50,
            water: false,
            water_minutes: 60,
        }
    }
}

impl PetReminders {
    pub fn clamp_minutes(&mut self) {
        self.rest_minutes = self.rest_minutes.clamp(1, PET_REMINDER_MINUTES_MAX);
        self.water_minutes = self.water_minutes.clamp(1, PET_REMINDER_MINUTES_MAX);
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub discovery: bool,
    pub follow_discovered_host: bool,
    pub role: Role,
    pub name: String,
    pub host: String,
    pub bind: String,
    pub data_port: u16,
    pub input_sharing: bool,
    pub input_port: u16,
    pub server_fingerprint: String,
    pub peers: Vec<Peer>,
    pub mirror: bool,
    pub share_screen: bool,
    pub capture_display: usize,
    pub remote_display: usize,
    pub remote_virtual_display: bool,
    pub remote_cover_builtin: bool,
    pub remote_auto_accept: BTreeMap<String, String>,
    pub mirror_display: usize,
    pub audio: bool,
    pub volume: f32,
    pub audio_output: String,
    pub clip: ClipPolicy,
    pub history: bool,
    pub history_limit: usize,
    pub history_capacity_mib: usize,
    pub history_capacity_unlimited: bool,
    pub clipboard_shortcut: String,
    pub locate_pointer: bool,
    pub desktop_pet: bool,
    pub pet_delivery: bool,
    pub pet_skin: PetSkin,
    pub pet_clickable: bool,
    pub pet_theater_peer: bool,
    pub pet_movers: bool,
    pub pet_lounge: bool,
    pub pet_cinema: bool,
    pub pet_home: PetHome,
    pub pet_home_side: PetHomeSide,
    pub pet_reminders: PetReminders,
    pub receive_folder: String,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            discovery: true,
            follow_discovered_host: false,
            role: Role::Server,
            name: machine_name(),
            host: String::new(),
            bind: "0.0.0.0".into(),
            data_port: 24801,
            input_sharing: true,
            input_port: 24800,
            server_fingerprint: String::new(),
            peers: vec![],
            mirror: false,
            share_screen: false,
            capture_display: 1,
            remote_display: 1,
            remote_virtual_display: false,
            remote_cover_builtin: false,
            remote_auto_accept: BTreeMap::new(),
            mirror_display: 1,
            audio: false,
            volume: 0.8,
            audio_output: String::new(),
            clip: ClipPolicy::default(),
            history: true,
            history_limit: 150,
            history_capacity_mib: 32,
            history_capacity_unlimited: false,
            clipboard_shortcut: "Ctrl+Shift+V".into(),
            locate_pointer: true,
            desktop_pet: false,
            pet_delivery: false,
            pet_skin: PetSkin::Cat,
            pet_clickable: false,
            pet_theater_peer: false,
            pet_movers: false,
            pet_lounge: false,
            pet_cinema: false,
            pet_home: PetHome::None,
            pet_home_side: PetHomeSide::default(),
            pet_reminders: PetReminders::default(),
            receive_folder: String::new(),
        }
    }
}

impl Settings {
    pub fn paired_remote(&self, name: &str, pin: &str) -> bool {
        match self.role {
            Role::Server => self.peers.iter().any(|peer| {
                peer.name == name && normalize_pin(&peer.fingerprint).as_deref() == Some(pin)
            }),
            Role::Client => normalize_pin(&self.server_fingerprint).as_deref() == Some(pin),
        }
    }

    pub fn allows_remote(&self, name: &str, pin: &str) -> bool {
        self.remote_auto_accept
            .get(pin)
            .is_some_and(|peer| peer == name)
            && self.paired_remote(name, pin)
    }

    pub fn prune_remote_access(&mut self) {
        let mut grants = std::mem::take(&mut self.remote_auto_accept);
        grants.retain(|pin, name| self.paired_remote(name, pin));
        self.remote_auto_accept = grants;
    }

    pub fn history_capacity_bytes(&self) -> Option<usize> {
        (!self.history_capacity_unlimited)
            .then(|| self.history_capacity_mib.clamp(1, HISTORY_CAPACITY_MIB_MAX) * 1024 * 1024)
    }

    pub fn default_receive_folder(&self) -> String {
        if self.receive_folder.is_empty() {
            directories::UserDirs::new()
                .and_then(|dirs| dirs.download_dir().map(|path| path.display().to_string()))
                .unwrap_or_default()
        } else {
            self.receive_folder.clone()
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            valid_name(&self.name),
            "设备名称只能包含英文字母、数字、点、下划线或连字符（1–63 字符）"
        );
        ensure!(
            self.data_port >= 1024 && self.input_port >= 1024 && self.input_port != self.data_port,
            "两项端口必须不同，且不能小于 1024"
        );
        ensure!(
            (1..=8192).contains(&self.clip.max_kib),
            "剪贴板大小限制为 1–8192 KiB"
        );
        ensure!(
            self.volume.is_finite() && (0.0..=1.0).contains(&self.volume),
            "音量必须为 0–100% "
        );
        match self.role {
            Role::Server => {
                self.bind
                    .parse::<std::net::Ipv4Addr>()
                    .context("监听地址必须是 IPv4 地址")?;
                ensure!(self.peers.len() <= 12, "最多配对 12 台客户端");
                let mut positions = HashSet::from([(0, 0)]);
                let mut names = HashSet::from([self.name.to_ascii_lowercase()]);
                let mut fingerprints = HashSet::new();
                for peer in &self.peers {
                    ensure!(
                        valid_name(&peer.name) && names.insert(peer.name.to_ascii_lowercase()),
                        "设备名称不合法或重复：{}",
                        peer.name
                    );
                    ensure!(
                        normalize_pin(&peer.fingerprint)
                            .is_some_and(|pin| fingerprints.insert(pin)),
                        "证书指纹无效或重复：{}",
                        peer.name
                    );
                    ensure!(
                        positions.insert((peer.x, peer.y)),
                        "屏幕位置重复：{}",
                        peer.name
                    );
                }
                let mut connected = HashSet::from([(0, 0)]);
                loop {
                    let count = connected.len();
                    for &(column, row) in &positions {
                        if connected.iter().any(|&(x, y): &(i16, i16)| {
                            u32::from(x.abs_diff(column)) + u32::from(y.abs_diff(row)) == 1
                        }) {
                            connected.insert((column, row));
                        }
                    }
                    if connected.len() == count {
                        break;
                    }
                }
                ensure!(
                    connected == positions,
                    "每台设备必须通过相邻屏幕连接到主机（0,0）"
                );
            }
            Role::Client => {
                ensure!(valid_name(&self.host), "请输入主机 IPv4 地址或主机名");
                ensure!(
                    normalize_pin(&self.server_fingerprint).is_some(),
                    "请输入主机的 SHA-256 指纹"
                );
            }
        }
        Ok(())
    }

    pub fn next_position(&self) -> (i16, i16) {
        let occupied: HashSet<_> = self
            .peers
            .iter()
            .map(|peer| (peer.x, peer.y))
            .chain([(0, 0)])
            .collect();
        [(0, 0)]
            .into_iter()
            .chain(self.peers.iter().map(|peer| (peer.x, peer.y)))
            .find_map(|(column, row)| {
                [(1, 0), (-1, 0), (0, -1), (0, 1)]
                    .into_iter()
                    .find_map(|(dx, dy)| {
                        let candidate = (column.checked_add(dx)?, row.checked_add(dy)?);
                        (!occupied.contains(&candidate)).then_some(candidate)
                    })
            })
            .unwrap_or((1, 0))
    }
}

pub fn normalize_pin(value: &str) -> Option<String> {
    let value: String = value
        .chars()
        .filter(|character| !character.is_ascii_whitespace() && *character != ':')
        .collect();
    (value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| value.to_ascii_lowercase())
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn machine_name() -> String {
    let name = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default();
    if valid_name(&name) {
        name
    } else {
        "EryFlow".into()
    }
}

pub fn data_dir() -> Result<PathBuf> {
    if let Some(value) = std::env::var_os("ERYFLOW_DATA_DIR") {
        return Ok(value.into());
    }
    Ok(directories::ProjectDirs::from("com", "EryFlow", "EryFlow")
        .context("无法获取应用数据目录")?
        .data_local_dir()
        .to_owned())
}

pub fn load_settings(path: &Path) -> Result<Settings> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Settings::default());
        }
        Err(error) => return Err(error.into()),
    };
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    let legacy = value.get("pet_delivery").is_none();
    let legacy_dog = value.get("pet_skin").is_none()
        && value.get("pet_dog").and_then(serde_json::Value::as_bool) == Some(true);
    let mut settings: Settings = serde_json::from_value(value)?;
    if legacy {
        settings.pet_delivery = settings.desktop_pet;
    }
    if legacy_dog {
        settings.pet_skin = PetSkin::Dog;
    }
    settings.pet_reminders.clamp_minutes();
    settings.prune_remote_access();
    Ok(settings)
}

#[cfg(test)]
#[test]
fn remote_display_options_are_opt_in_and_independent() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("settings.json");
    fs::write(&path, br#"{"remote_display":2}"#)?;
    let mut settings = load_settings(&path)?;
    assert!(!settings.remote_virtual_display && !settings.remote_cover_builtin);
    for (cover, extended) in [(true, false), (false, true), (true, true)] {
        settings.remote_cover_builtin = cover;
        settings.remote_virtual_display = extended;
        save(&path, &settings)?;
        let restored = load_settings(&path)?;
        assert_eq!(restored.remote_display, 2);
        assert_eq!(restored.remote_cover_builtin, cover);
        assert_eq!(restored.remote_virtual_display, extended);
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn independent_pet_settings() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("settings.json");
    let fresh = load_settings(&path)?;
    assert_eq!((fresh.desktop_pet, fresh.pet_delivery), (false, false));
    assert!(!fresh.pet_clickable);
    for walk in [true, false] {
        fs::write(&path, serde_json::json!({"desktop_pet": walk}).to_string())?;
        let mut settings = load_settings(&path)?;
        assert_eq!((settings.desktop_pet, settings.pet_delivery), (walk, walk));
        assert!(!settings.pet_clickable);
        for delivery in [true, false] {
            settings.pet_delivery = delivery;
            settings.pet_clickable = delivery;
            save(&path, &settings)?;
            let loaded = load_settings(&path)?;
            assert_eq!((loaded.desktop_pet, loaded.pet_delivery), (walk, delivery));
            assert_eq!(loaded.pet_clickable, delivery);
        }
    }
    Ok(())
}

#[test]
fn pet_skin_upgrades_legacy_dog_and_saves_ducks() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("settings.json");
    fs::write(&path, r#"{"pet_dog":true}"#)?;
    let mut settings = load_settings(&path)?;
    assert_eq!(settings.pet_skin, PetSkin::Dog);
    fs::write(&path, r#"{"pet_dog":true,"pet_skin":"cat"}"#)?;
    assert_eq!(load_settings(&path)?.pet_skin, PetSkin::Cat);
    settings.pet_skin = PetSkin::Ducks;
    save(&path, &settings)?;
    assert_eq!(load_settings(&path)?.pet_skin, PetSkin::Ducks);
    Ok(())
}

#[test]
fn pet_home_keeps_previous_location_and_saves_new_choices() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("settings.json");
    fs::write(&path, r#"{"desktop_pet":true,"pet_home":"kennel"}"#)?;
    let mut settings = load_settings(&path)?;
    assert!(settings.pet_home == PetHome::Kennel);
    assert!(settings.pet_home_side == PetHomeSide::Right);

    settings.pet_home = PetHome::Cushion;
    settings.pet_home_side = PetHomeSide::Left;
    save(&path, &settings)?;
    let loaded = load_settings(&path)?;
    assert!(loaded.pet_home == PetHome::Cushion);
    assert!(loaded.pet_home_side == PetHomeSide::Left);
    Ok(())
}

#[test]
fn pet_reminders_use_independent_defaults_and_intervals() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("settings.json");
    for legacy in ["{}", r#"{"desktop_pet":true}"#] {
        fs::write(&path, legacy)?;
        let reminders = load_settings(&path)?.pet_reminders;
        assert!(!reminders.rest && !reminders.water);
        assert_eq!((reminders.rest_minutes, reminders.water_minutes), (50, 60));
    }
    fs::write(
        &path,
        r#"{"pet_reminders":{"water":true,"water_minutes":900}}"#,
    )?;
    let mut settings = load_settings(&path)?;
    assert!(!settings.pet_reminders.rest && settings.pet_reminders.water);
    assert_eq!(
        settings.pet_reminders.water_minutes,
        PET_REMINDER_MINUTES_MAX
    );
    settings.pet_reminders.rest = true;
    settings.pet_reminders.rest_minutes = 25;
    settings.pet_reminders.water_minutes = 40;
    save(&path, &settings)?;
    let reminders = load_settings(&path)?.pet_reminders;
    assert!(reminders.rest && reminders.water);
    assert_eq!((reminders.rest_minutes, reminders.water_minutes), (25, 40));
    Ok(())
}

pub fn load<T: serde::de::DeserializeOwned + Default>(path: &Path) -> Result<T> {
    match fs::read(path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("无法读取 {}", path.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error.into()),
    }
}

pub fn load_streamed<T: serde::de::DeserializeOwned + Default>(path: &Path) -> Result<T> {
    match fs::File::open(path) {
        Ok(file) => serde_json::from_reader(BufReader::with_capacity(64 * 1024, file))
            .with_context(|| format!("无法读取 {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error.into()),
    }
}

pub fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    atomic_write_with(path, |file| file.write_all(data).map_err(Into::into))
}

fn atomic_write_with(path: &Path, write: impl FnOnce(&mut fs::File) -> Result<()>) -> Result<()> {
    let directory = path.parent().context("文件没有父目录")?;
    fs::create_dir_all(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    write(file.as_file_mut())?;
    file.persist(path)?;
    Ok(())
}

pub fn save<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    atomic_write_with(path, |file| {
        let mut writer = BufWriter::new(file);
        serde_json::to_writer(&mut writer, value)?;
        writer.flush()?;
        Ok(())
    })
}

#[cfg(test)]
mod save_tests {
    use super::*;
    use serde::ser::SerializeSeq;

    #[test]
    fn streaming_load_keeps_existing_history_and_rejects_invalid_json() -> Result<()> {
        use crate::{
            clipboard::History,
            wire::{Clip, ClipKind},
        };

        let directory = tempfile::tempdir()?;
        let path = directory.path().join("clipboard.json");
        assert!(load_streamed::<History>(&path)?.entries.is_empty());
        let mut history = History::default();
        history.record(
            "本机".into(),
            Clip {
                kind: ClipKind::Image,
                data: (0..=255).cycle().take(128 * 1024).collect(),
            }
            .into(),
            10,
            None,
        );
        history.entries[0].pinned = true;
        let bytes = serde_json::to_vec(&history)?;
        fs::write(&path, &bytes)?;
        assert_eq!(
            serde_json::to_vec(&load_streamed::<History>(&path)?)?,
            bytes
        );
        fs::write(&path, &bytes[..bytes.len() - 1])?;
        assert!(load_streamed::<History>(&path).is_err());
        assert_eq!(fs::metadata(&path)?.len() as usize, bytes.len() - 1);
        Ok(())
    }

    #[test]
    fn streaming_save_matches_previous_json_format() -> Result<()> {
        use crate::wire::{Clip, ClipKind};

        let directory = tempfile::tempdir()?;
        let path = directory.path().join("clipboard.json");
        let clip = Clip {
            kind: ClipKind::Image,
            data: (0..=255).cycle().take(32 * 1024).collect(),
        };
        save(&path, &clip)?;
        assert_eq!(fs::read(&path)?, serde_json::to_vec(&clip)?);
        Ok(())
    }

    #[test]
    fn failed_streaming_save_preserves_existing_file() -> Result<()> {
        struct Interrupted;

        impl Serialize for Interrupted {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut sequence = serializer.serialize_seq(None)?;
                sequence.serialize_element(&"x".repeat(32 * 1024))?;
                Err(serde::ser::Error::custom("interrupted serialization"))
            }
        }

        let directory = tempfile::tempdir()?;
        let path = directory.path().join("clipboard.json");
        save(&path, &"old")?;
        assert!(save(&path, &Interrupted).is_err());
        assert_eq!(fs::read(&path)?, br#""old""#);
        assert_eq!(fs::read_dir(directory.path())?.count(), 1);
        Ok(())
    }
}
