use crate::wire::{CHUNK, FileMsg};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    hash::BuildHasher,
    io::{Read, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use tempfile::NamedTempFile;

const SEND_WINDOW: u64 = 4 * CHUNK as u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Saved,
    Stopped,
    Failed,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Record {
    pub received: bool,
    pub name: String,
    pub peer: String,
    pub bytes: u64,
    pub outcome: Outcome,
    pub timestamp: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<PathBuf>,
}

impl Record {
    fn new(job: &Task, outcome: Outcome) -> Self {
        let view = &job.view;
        Self {
            received: view.received,
            name: view.name.clone(),
            peer: view.peer.clone(),
            bytes: view.size,
            outcome,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            local_path: if outcome == Outcome::Saved {
                job.local_path.clone()
            } else {
                None
            },
        }
    }
}

pub enum Command {
    Send(String, PathBuf),
    Accept(String, u64, PathBuf),
    Cancel(String, u64),
    Packet(String, u64, FileMsg),
}

#[derive(Clone, Default)]
pub struct View {
    pub received: bool,
    pub peer: String,
    pub id: u64,
    pub name: String,
    pub size: u64,
    pub done: u64,
    pub started: Option<Instant>,
    pub pending: bool,
    pub active: bool,
    pub status: String,
}

enum Phase {
    Offered(File),
    Sending { file: File, sent: u64 },
    Confirm,
    Receiving(NamedTempFile, PathBuf),
    AwaitSaved,
}
struct Task {
    view: View,
    phase: Phase,
    local_path: Option<PathBuf>,
    hash: Sha256,
    touched: Instant,
}

pub struct Transfers {
    pub records: mpsc::Receiver<Record>,
    tx: mpsc::SyncSender<Command>,
    view: Arc<Mutex<View>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Transfers {
    pub fn start(
        tx: mpsc::SyncSender<Command>,
        rx: mpsc::Receiver<Command>,
        send: impl Fn(&str, u64, FileMsg) -> Result<()> + Send + 'static,
    ) -> Result<Self> {
        let view = Arc::new(Mutex::new(View::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let shared = view.clone();
        let (completed, records) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("file-transfer".into())
            .spawn(move || {
                let mut task: Option<Task> = None;
                while !flag.load(Ordering::Acquire) {
                    let command = match rx.recv_timeout(Duration::from_millis(150)) {
                        Ok(command) => Some(command),
                        Err(mpsc::RecvTimeoutError::Timeout) => None,
                        Err(_) => break,
                    };
                    let expired = task
                        .as_ref()
                        .is_some_and(|job| job.touched.elapsed() >= Duration::from_secs(120));
                    if command.is_none() && !expired {
                        continue;
                    }
                    let result = if expired {
                        Err(anyhow::anyhow!("传输超时，请重新发送"))
                    } else {
                        handle(&mut task, command.unwrap(), &send)
                    };
                    match result {
                        Ok(Some((outcome, status))) => {
                            if let Some(job) = task.take() {
                                let _ = completed.send(Record::new(&job, outcome));
                            }
                            *shared.lock().unwrap() = View {
                                status,
                                ..Default::default()
                            };
                        }
                        Err(error) => {
                            if let Some(job) = task.take() {
                                let _ = completed.send(Record::new(&job, Outcome::Failed));
                                let _ = send(
                                    &job.view.peer,
                                    job.view.id,
                                    FileMsg::Stop("文件传输失败".into()),
                                );
                            }
                            *shared.lock().unwrap() = View {
                                status: format!("文件传输失败：{error:#}"),
                                ..Default::default()
                            };
                        }
                        Ok(None) => {
                            if let Some(job) = &task {
                                *shared.lock().unwrap() = job.view.clone();
                            }
                        }
                    }
                }
                if let Some(job) = task.take() {
                    let _ = completed.send(Record::new(&job, Outcome::Stopped));
                }
            })?;
        Ok(Self {
            records,
            tx,
            view,
            stop,
            worker: Some(worker),
        })
    }
    pub fn view(&self) -> View {
        self.view.lock().unwrap().clone()
    }
    pub fn submit(&self, cmd: Command) -> Result<()> {
        self.tx
            .try_send(cmd)
            .map_err(|_| anyhow::anyhow!("文件服务正忙或已关闭"))
    }
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
impl Drop for Transfers {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn handle(
    task: &mut Option<Task>,
    cmd: Command,
    send: &impl Fn(&str, u64, FileMsg) -> Result<()>,
) -> Result<Option<(Outcome, String)>> {
    let (peer, id, msg) = match cmd {
        Command::Send(peer, path) => {
            if task.is_some() {
                return Ok(None);
            }
            let path = std::path::absolute(path)?;
            ensure!(fs::symlink_metadata(&path)?.is_file(), "请选择普通文件");
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| crate::file_clip::valid_name(name))
                .context("文件名无法跨平台使用")?
                .to_owned();
            let file = File::open(&path)?;
            let size = file.metadata()?.len();
            let id = std::hash::RandomState::new().hash_one((&peer, &name, size));
            let offer = FileMsg::Offer {
                name: name.clone(),
                size,
            };
            *task = Some(Task {
                phase: Phase::Offered(file),
                local_path: Some(path),
                hash: Sha256::new(),
                touched: Instant::now(),
                view: View {
                    peer: peer.clone(),
                    id,
                    name,
                    size,
                    active: true,
                    status: "等待对方接收".into(),
                    ..Default::default()
                },
            });
            send(&peer, id, offer)?;
            return Ok(None);
        }
        Command::Packet(peer, id, FileMsg::Offer { name, size }) => {
            if task.is_some() {
                let _ = send(&peer, id, FileMsg::Stop("对方正在处理其他文件".into()));
                return Ok(None);
            }
            ensure!(crate::file_clip::valid_name(&name), "文件名无效");
            *task = Some(Task {
                phase: Phase::Confirm,
                local_path: None,
                hash: Sha256::new(),
                touched: Instant::now(),
                view: View {
                    peer,
                    id,
                    name,
                    size,
                    active: true,
                    pending: true,
                    received: true,
                    status: "收到文件请求".into(),
                    ..Default::default()
                },
            });
            return Ok(None);
        }
        Command::Accept(peer, id, dir) => {
            let Some(job) = task.as_mut().filter(|job| {
                job.view.peer == peer && job.view.id == id && matches!(job.phase, Phase::Confirm)
            }) else {
                return Ok(None);
            };
            ensure!(
                dir.is_absolute() && dir.is_dir(),
                "请输入已有保存目录的绝对路径"
            );
            let dest = dir.join(&job.view.name);
            ensure!(!dest.try_exists()?, "同名文件已存在，请换一个保存目录");
            job.phase = Phase::Receiving(NamedTempFile::new_in(dir)?, dest);
            job.view.pending = false;
            job.view.started = Some(Instant::now());
            job.view.status = "正在接收".into();
            job.touched = Instant::now();
            send(&peer, id, FileMsg::Ready)?;
            return Ok(None);
        }
        Command::Cancel(peer, id) => {
            if task
                .as_ref()
                .is_some_and(|job| job.view.peer == peer && job.view.id == id)
            {
                let _ = send(&peer, id, FileMsg::Stop("对方已拒绝或取消".into()));
                return Ok(Some((Outcome::Stopped, "已取消文件传输".into())));
            }
            return Ok(None);
        }
        Command::Packet(peer, id, msg) => (peer, id, msg),
    };
    let Some(job) = task
        .as_mut()
        .filter(|job| job.view.peer == peer && job.view.id == id)
    else {
        return Ok(None);
    };
    job.touched = Instant::now();
    match (&mut job.phase, msg) {
        (_, FileMsg::Stop(reason)) => {
            return Ok(Some((Outcome::Stopped, format!("传输已停止：{reason}"))));
        }
        (Phase::Offered(_), FileMsg::Ready) => {
            let Phase::Offered(file) = std::mem::replace(&mut job.phase, Phase::AwaitSaved) else {
                unreachable!()
            };
            job.phase = Phase::Sending { file, sent: 0 };
            job.view.started = Some(Instant::now());
            job.view.status = "正在发送".into();
        }
        (Phase::Sending { sent, .. }, FileMsg::Ack(offset)) => {
            ensure!(
                offset
                    == job
                        .view
                        .done
                        .saturating_add(CHUNK as u64)
                        .min(job.view.size)
                    && offset > job.view.done
                    && offset <= *sent,
                "接收端确认位置无效"
            );
            job.view.done = offset;
        }
        (Phase::Receiving(file, _), FileMsg::Chunk { offset, data }) => {
            ensure!(
                offset == job.view.done
                    && !data.is_empty()
                    && data.len() <= CHUNK
                    && data.len() as u64 <= job.view.size - offset,
                "文件块大小或顺序错误"
            );
            file.write_all(&data)?;
            job.hash.update(&data);
            job.view.done += data.len() as u64;
            send(&peer, id, FileMsg::Ack(job.view.done))?;
            return Ok(None);
        }
        (Phase::Receiving(..), FileMsg::End(hash)) => {
            ensure!(
                job.view.done == job.view.size
                    && <[u8; 32]>::from(job.hash.clone().finalize()) == hash,
                "接收文件校验失败"
            );
            let Phase::Receiving(file, dest) = std::mem::replace(&mut job.phase, Phase::AwaitSaved)
            else {
                unreachable!()
            };
            file.as_file().sync_all()?;
            file.persist_noclobber(&dest)?;
            let _ = send(&peer, id, FileMsg::Saved);
            let status = format!("文件已保存：{}", dest.display());
            job.local_path = Some(dest);
            return Ok(Some((Outcome::Saved, status)));
        }
        (Phase::AwaitSaved, FileMsg::Saved) => {
            return Ok(Some((
                Outcome::Saved,
                format!("{} 已保存 {}", peer, job.view.name),
            )));
        }
        _ => bail!("文件传输状态不匹配"),
    }
    if let Phase::Sending { file, sent } = &mut job.phase {
        if job.view.done == job.view.size {
            ensure!(file.read(&mut [0])? == 0, "发送期间文件大小发生变化");
            job.phase = Phase::AwaitSaved;
            job.view.status = "等待对方校验并保存".into();
            send(&peer, id, FileMsg::End(job.hash.clone().finalize().into()))?;
        } else {
            let limit = job.view.done.saturating_add(SEND_WINDOW).min(job.view.size);
            while *sent < limit {
                let mut data = vec![0; (limit - *sent).min(CHUNK as u64) as usize];
                file.read_exact(&mut data)?;
                job.hash.update(&data);
                let offset = *sent;
                *sent += data.len() as u64;
                send(&peer, id, FileMsg::Chunk { offset, data })?;
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn received_history_saves_actual_local_path_and_reads_old_records() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let name = "测试 视频,1.txt";
        let bytes = b"test";
        let mut task = None;
        let send = |_: &str, _: u64, _: FileMsg| Ok(());
        let packet = |msg| Command::Packet("remote".into(), 123, msg);
        handle(
            &mut task,
            packet(FileMsg::Offer {
                name: name.into(),
                size: bytes.len() as u64,
            }),
            &send,
        )?;
        handle(
            &mut task,
            Command::Accept("remote".into(), 123, directory.path().to_owned()),
            &send,
        )?;
        assert!(task.as_ref().unwrap().local_path.is_none());
        handle(
            &mut task,
            packet(FileMsg::Chunk {
                offset: 0,
                data: bytes.to_vec().into(),
            }),
            &send,
        )?;
        let (outcome, _) = handle(
            &mut task,
            packet(FileMsg::End(Sha256::digest(bytes).into())),
            &send,
        )?
        .context("expected completed receive")?;
        assert_eq!(outcome, Outcome::Saved);
        let path = directory.path().join(name);
        assert_eq!(fs::read(&path)?, bytes);

        let record = Record::new(task.as_ref().unwrap(), outcome);
        let mut saved = serde_json::to_value(record)?;
        let loaded: Record = serde_json::from_value(saved.clone())?;
        assert_eq!(loaded.local_path, Some(path));
        saved.as_object_mut().unwrap().remove("local_path");
        let legacy: Record = serde_json::from_value(saved)?;
        assert_eq!(legacy.name, name);
        assert!(legacy.local_path.is_none());
        Ok(())
    }

    #[test]
    fn bounded_window_with_legacy_chunk_acks() -> Result<()> {
        let directory = tempfile::tempdir()?;
        for size in [0, CHUNK, SEND_WINDOW as usize + CHUNK + 17] {
            let path = directory.path().join("sample.bin");
            let bytes: Vec<_> = (0..size).map(|index| (index % 251) as u8).collect();
            fs::write(&path, &bytes)?;
            let mut task = None;
            let messages = RefCell::new(Vec::new());
            let send = |_: &str, _: u64, message: FileMsg| {
                messages.borrow_mut().push(message);
                Ok(())
            };
            handle(
                &mut task,
                Command::Send("remote".into(), path.clone()),
                &send,
            )?;
            assert!(matches!(
                messages.take().as_slice(),
                [FileMsg::Offer { .. }]
            ));
            let id = task.as_ref().unwrap().view.id;
            let packet = |msg| Command::Packet("remote".into(), id, msg);
            handle(&mut task, packet(FileMsg::Ready), &send)?;
            let mut sent = 0;
            let mut confirmed = 0;
            loop {
                let batch = messages.take();
                if sent == 0 && size > 0 {
                    assert_eq!(batch.len(), size.div_ceil(CHUNK).min(4));
                }
                if confirmed == size {
                    assert!(
                        matches!(batch.as_slice(), [FileMsg::End(hash)] if *hash == <[u8; 32]>::from(Sha256::digest(&bytes)))
                    );
                    assert!(matches!(
                        handle(&mut task, packet(FileMsg::Saved), &send)?,
                        Some((Outcome::Saved, _))
                    ));
                    let job = task.as_ref().unwrap();
                    assert_eq!(Record::new(job, Outcome::Saved).local_path, Some(path));
                    assert!(Record::new(job, Outcome::Stopped).local_path.is_none());
                    assert!(Record::new(job, Outcome::Failed).local_path.is_none());
                    break;
                }
                for message in batch {
                    let FileMsg::Chunk { offset, data } = message else {
                        panic!("expected chunk")
                    };
                    assert_eq!(offset as usize, sent);
                    assert_eq!(data, bytes[sent..sent + data.len()]);
                    sent += data.len();
                }
                assert!(sent > confirmed && sent - confirmed <= SEND_WINDOW as usize);
                confirmed = (confirmed + CHUNK).min(sent);
                handle(&mut task, packet(FileMsg::Ack(confirmed as u64)), &send)?;
                assert_eq!(task.as_ref().unwrap().view.done, confirmed as u64);
            }
        }
        Ok(())
    }
}
