use crate::config::ClipPolicy;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const MAX_CLIP: usize = 8 * 1024 * 1024;
pub const MAX_SCREEN: usize = 2 * 1024 * 1024;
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
    let bytes = rmp_serde::to_vec(packet)?;
    ensure!(bytes.len() <= MAX_CLIP + 1024, "数据帧过大");
    writer.write_u32(bytes.len() as u32).await?;
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}
