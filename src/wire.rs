use crate::config::ClipPolicy;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const MAX_CLIP: usize = 8 * 1024 * 1024;
pub const MAX_SCREEN: usize = 2 * 1024 * 1024;
pub const MAX_REMOTE_JPEG: usize = 4 * 1024 * 1024;
pub const MAX_REMOTE_DIMENSION: u32 = 3840;
pub const MAX_REGION_BYTES: usize = 128 * 1024;
pub const MAX_REGION_PIXELS: u32 = 256 * 1024;
pub const AUDIO_RATE: u32 = 48_000;
pub const AUDIO_BYTES: usize = 480 * 2 * 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipKind {
    Text,
    Html,
    Image,
    Files,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Clip {
    pub kind: ClipKind,
    #[serde(with = "serde_bytes")]
    pub data: Vec<u8>,
}
impl Clip {
    pub fn valid(&self) -> bool {
        !self.data.is_empty()
            && self.data.len() <= MAX_CLIP
            && match self.kind {
                ClipKind::Text | ClipKind::Html => std::str::from_utf8(&self.data).is_ok(),
                ClipKind::Image => self.data.starts_with(b"\x89PNG\r\n\x1a\n"),
                ClipKind::Files => crate::file_clip::entries(&self.data).is_ok(),
            }
    }
    pub fn allowed(&self, policy: &ClipPolicy) -> bool {
        policy.sync
            && self.data.len() <= policy.max_kib.saturating_mul(1024)
            && match self.kind {
                ClipKind::Text => policy.text,
                ClipKind::Html => policy.html,
                ClipKind::Image => policy.image,
                ClipKind::Files => policy.files,
            }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub enum Packet {
    Hello {
        version: u16,
        name: String,
        #[serde(default)]
        pet_theater: bool,
        #[serde(default)]
        pet_movers: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pet_lounge: Option<u8>,
        #[serde(default)]
        pet_cinema: bool,
        #[serde(default)]
        latency_probe: bool,
        #[serde(default)]
        remote_desktop: bool,
        #[serde(default)]
        remote_clear: bool,
        #[serde(default)]
        remote_frame_ack: bool,
        #[serde(default)]
        remote_resolution: bool,
        #[serde(default)]
        remote_updates: bool,
        #[serde(default)]
        remote_macos: bool,
    },
    Policy(ClipPolicy),
    Clipboard {
        origin: String,
        clip: Arc<Clip>,
    },
    ScreenRequest(bool),
    Screen(#[serde(with = "serde_bytes")] Vec<u8>),
    ScreenError(String),
    Audio(#[serde(with = "serde_bytes")] Vec<u8>),
    Ping,
    Devices(Vec<String>),
    File {
        from: String,
        to: String,
        id: u64,
        msg: FileMsg,
    },
    PetRoute {
        slot: u8,
        count: u8,
        elapsed_ms: u64,
    },
    PetTheater(PetStory),
    PetMove {
        furniture: Furniture,
        left: bool,
    },
    PetLounge(u8),
    PetCinema,
    LatencyProbe(u64),
    LatencyReply(u64),
    Remote(u64, RemoteMessage),
}

#[derive(Clone, Serialize, Deserialize)]
pub enum RemoteMessage {
    Request,
    Accept,
    End,
    Frame(#[serde(with = "serde_bytes")] Vec<u8>),
    Input(Vec<RemoteInput>),
    ClearFrame(Arc<ClearFrame>),
    Cursor(Option<ScreenPoint>),
    PacedFrame(u64, Arc<ClearFrame>),
    FrameAck(u64),
    SetResolution(RemoteResolution),
    ViewOnly,
    Region(u64, [u16; 2], #[serde(with = "serde_bytes")] Vec<u8>),
    Unchanged(u64),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemoteResolution {
    Smooth,
    #[default]
    Balanced,
    Sharp,
}

#[derive(Serialize, Deserialize)]
pub struct ClearFrame {
    #[serde(with = "serde_bytes")]
    pub jpeg: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum RemoteInput {
    Move(ScreenPoint),
    Button(ScreenPoint, MouseButton, bool),
    Wheel(ScreenPoint, i16, i16),
    Key(RemoteKey, bool),
    Modifiers(u8),
    Release,
}

pub type ScreenPoint = [u16; 2];
pub const MOD_CTRL: u8 = 1;
pub const MOD_SHIFT: u8 = 2;
pub const MOD_ALT: u8 = 4;
pub const MOD_SUPER: u8 = 8;
pub const MOD_MASK: u8 = MOD_CTRL | MOD_SHIFT | MOD_ALT | MOD_SUPER;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum RemoteKey {
    A,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
    L,
    M,
    N,
    O,
    P,
    Q,
    R,
    S,
    T,
    U,
    V,
    W,
    X,
    Y,
    Z,
    Num0,
    Num1,
    Num2,
    Num3,
    Num4,
    Num5,
    Num6,
    Num7,
    Num8,
    Num9,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    Escape,
    Tab,
    Backspace,
    Enter,
    Space,
    Insert,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    Comma,
    Backslash,
    Slash,
    OpenBracket,
    CloseBracket,
    Backtick,
    Minus,
    Period,
    Equals,
    Semicolon,
    Quote,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i32)]
pub enum Furniture {
    Sofa = 3,
    Chair,
    Lamp,
}

impl Furniture {
    pub const ALL: [Self; 3] = [Self::Sofa, Self::Chair, Self::Lamp];
    pub const STOCK_MASK: u8 = 0b111;

    pub fn bit(self) -> u8 {
        1 << (self as u8 - Self::Sofa as u8)
    }

    pub fn missing_from(self, stock: u8) -> Option<Self> {
        let start = (self as usize) - (Self::Sofa as usize);
        (0..Self::ALL.len())
            .map(|offset| Self::ALL[(start + offset) % Self::ALL.len()])
            .find(|item| stock & item.bit() == 0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i32)]
pub enum PetStory {
    Vending,
    Fishing,
    DeskShift,
}

impl PetStory {
    pub const ALL: [Self; 3] = [Self::Vending, Self::Fishing, Self::DeskShift];
}

pub const CHUNK: usize = 256 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub enum FileMsg {
    Offer {
        name: String,
        size: u64,
    },
    Ready,
    Chunk {
        offset: u64,
        #[serde(with = "serde_bytes")]
        data: Vec<u8>,
    },
    Ack(u64),
    End([u8; 32]),
    Saved,
    Stop(String),
}

impl FileMsg {
    pub fn valid(&self) -> bool {
        match self {
            Self::Offer { name, .. } => crate::file_clip::valid_name(name),
            Self::Chunk { data, .. } => !data.is_empty() && data.len() <= CHUNK,
            Self::Stop(reason) => reason.len() <= 512,
            _ => true,
        }
    }
}

pub async fn read(reader: &mut (impl AsyncRead + Unpin)) -> Result<Packet> {
    let length = reader.read_u32().await? as usize;
    ensure!((1..=MAX_CLIP + 1024).contains(&length), "数据帧过大或为空");
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes).await?;
    Ok(rmp_serde::from_slice(&bytes)?)
}

pub async fn write(writer: &mut (impl AsyncWrite + Unpin), packet: &Packet) -> Result<()> {
    let bytes = if matches!(packet, Packet::Hello { .. }) {
        rmp_serde::to_vec_named(packet)?
    } else {
        rmp_serde::to_vec(packet)?
    };
    ensure!(bytes.len() <= MAX_CLIP + 1024, "数据帧过大");
    writer.write_u32(bytes.len() as u32).await?;
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Serialize, Deserialize)]
    enum Legacy {
        Hello { version: u16, name: String },
    }

    #[tokio::test]
    async fn theater_handshake_remains_compatible_with_older_peers() -> Result<()> {
        let greeting = Legacy::Hello {
            version: 3,
            name: "mac".into(),
        };
        let bytes = rmp_serde::to_vec(&greeting)?;
        assert!(matches!(
            rmp_serde::from_slice::<Packet>(&bytes)?,
            Packet::Hello {
                pet_theater: false,
                pet_movers: false,
                pet_lounge: None,
                pet_cinema: false,
                latency_probe: false,
                remote_updates: false,
                remote_macos: false,
                ..
            }
        ));

        let mut frame = Vec::new();
        write(
            &mut frame,
            &Packet::Hello {
                version: 3,
                name: "mac".into(),
                pet_theater: true,
                pet_movers: true,
                pet_lounge: Some(Furniture::Sofa.bit()),
                pet_cinema: true,
                latency_probe: true,
                remote_desktop: true,
                remote_clear: true,
                remote_frame_ack: true,
                remote_resolution: true,
                remote_updates: true,
                remote_macos: true,
            },
        )
        .await?;
        let Legacy::Hello { version, name } = rmp_serde::from_slice(&frame[4..])?;
        assert_eq!((version, name.as_str()), (3, "mac"));
        #[derive(Deserialize)]
        enum MoversOnly {
            Hello {
                version: u16,
                name: String,
                pet_theater: bool,
                pet_movers: bool,
            },
        }
        let MoversOnly::Hello {
            version,
            name,
            pet_theater,
            pet_movers,
        } = rmp_serde::from_slice(&frame[4..])?;
        assert_eq!(
            (version, name.as_str(), pet_theater, pet_movers),
            (3, "mac", true, true)
        );
        assert!(matches!(
            read(&mut frame.as_slice()).await?,
            Packet::Hello {
                pet_theater: true,
                pet_movers: true,
                pet_lounge: Some(1),
                pet_cinema: true,
                latency_probe: true,
                remote_desktop: true,
                remote_clear: true,
                remote_frame_ack: true,
                remote_resolution: true,
                remote_updates: true,
                remote_macos: true,
                ..
            }
        ));
        for story in PetStory::ALL {
            let bytes = rmp_serde::to_vec(&Packet::PetTheater(story))?;
            assert!(
                matches!(rmp_serde::from_slice::<Packet>(&bytes)?, Packet::PetTheater(decoded) if decoded == story)
            );
        }
        for furniture in Furniture::ALL {
            let bytes = rmp_serde::to_vec(&Packet::PetMove {
                furniture,
                left: true,
            })?;
            assert!(
                matches!(rmp_serde::from_slice::<Packet>(&bytes)?, Packet::PetMove { furniture: decoded, left: true } if decoded == furniture)
            );
        }
        let bytes = rmp_serde::to_vec(&Packet::PetCinema)?;
        assert!(matches!(
            rmp_serde::from_slice::<Packet>(&bytes)?,
            Packet::PetCinema
        ));
        let mut frame = Vec::new();
        write(&mut frame, &Packet::LatencyProbe(42)).await?;
        write(&mut frame, &Packet::LatencyReply(42)).await?;
        let mut reader = frame.as_slice();
        assert!(matches!(read(&mut reader).await?, Packet::LatencyProbe(42)));
        assert!(matches!(read(&mut reader).await?, Packet::LatencyReply(42)));
        assert!(reader.is_empty());
        Ok(())
    }

    #[test]
    fn theater_only_peer_does_not_opt_in_to_movers() -> Result<()> {
        #[derive(Serialize, Deserialize)]
        enum TheaterOnly {
            Hello {
                version: u16,
                name: String,
                pet_theater: bool,
            },
        }
        let bytes = rmp_serde::to_vec_named(&TheaterOnly::Hello {
            version: 3,
            name: "mac".into(),
            pet_theater: true,
        })?;
        assert!(matches!(
            rmp_serde::from_slice::<Packet>(&bytes)?,
            Packet::Hello {
                pet_theater: true,
                pet_movers: false,
                pet_lounge: None,
                pet_cinema: false,
                remote_desktop: false,
                ..
            }
        ));
        Ok(())
    }
}
