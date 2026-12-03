use crate::{
    network::MediaSender,
    wire::{AUDIO_BYTES, AUDIO_RATE, Packet},
};
use anyhow::{Context, Result, ensure};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct Mixer {
    sources: Mutex<HashMap<String, Source>>,
    test_frames: AtomicU32,
}
#[derive(Default)]
struct Source {
    frames: VecDeque<[f32; 2]>,
    playing: bool,
    packets: u64,
    last_packet: Option<Instant>,
    last_signal: Option<Instant>,
    recent_peak: u16,
    peak_since: Option<Instant>,
    last_mixed: Option<Instant>,
}
impl Mixer {
    pub fn push(&self, name: &str, bytes: &[u8]) {
        let mut sources = self.sources.lock().unwrap();
        let source = sources.entry(name.to_owned()).or_default();
        let now = Instant::now();
        source.packets = source.packets.saturating_add(1);
        source.last_packet = Some(now);
        if source
            .peak_since
            .is_none_or(|start| now.duration_since(start) >= Duration::from_secs(1))
        {
            source.recent_peak = 0;
            source.peak_since = Some(now);
        }
        for frame in bytes.as_chunks::<4>().0 {
            let left = i16::from_le_bytes([frame[0], frame[1]]);
            let right = i16::from_le_bytes([frame[2], frame[3]]);
            if left != 0 || right != 0 {
                source.last_signal = Some(now);
            }
            source.recent_peak = source
                .recent_peak
                .max(left.unsigned_abs())
                .max(right.unsigned_abs());
            source
                .frames
                .push_back([left as f32 / 32768.0, right as f32 / 32768.0]);
        }
        while source.frames.len() > 5_760 {
            source.frames.pop_front();
        }
    }
    pub fn remove(&self, name: &str) {
        self.sources.lock().unwrap().remove(name);
    }

    pub fn reception(&self, name: &str) -> String {
        let sources = self.sources.lock().unwrap();
        let Some(source) = sources.get(name) else {
            return "未收到音频包".into();
        };
        let state = if source
            .last_packet
            .is_some_and(|time| time.elapsed() > Duration::from_secs(2))
        {
            "音频包已中断"
        } else if source
            .last_signal
            .is_some_and(|time| time.elapsed() <= Duration::from_secs(2))
        {
            "收到非静音音频"
        } else {
            "收到音频包，但采样为静音"
        };
        let peak = if source.recent_peak == 0
            || source
                .last_packet
                .is_none_or(|time| time.elapsed() > Duration::from_secs(2))
        {
            "−∞".into()
        } else {
            format!(
                "{:.0}",
                20.0 * (source.recent_peak as f32 / 32768.0).log10()
            )
        };
        let mixed = if source
            .last_mixed
            .is_some_and(|time| time.elapsed() <= Duration::from_secs(2))
        {
            "已送入播放回调"
        } else {
            "暂无有声样本送入播放回调"
        };
        format!(
            "{state}（累计 {} 包，峰值 {peak} dBFS，{mixed}）",
            source.packets
        )
    }
    pub fn clear(&self) {
        self.sources.lock().unwrap().clear();
    }

    fn fill<T: cpal::SizedSample + cpal::FromSample<f32>>(
        &self,
        output: &mut [T],
        channels: usize,
        rate: u32,
        phase: &mut u64,
        volume: f32,
    ) {
        let mut sources = self.sources.lock().unwrap();
        let now = Instant::now();
        let mut tone = self.test_frames.swap(0, Ordering::Relaxed);
        for frame in output.chunks_mut(channels) {
            let mut mixed = [0.0f32; 2];
            *phase += u64::from(AUDIO_RATE);
            let advance = *phase / u64::from(rate);
            *phase %= u64::from(rate);
            for source in sources.values_mut() {
                if !source.playing {
                    source.playing = source.frames.len() >= 1_440;
                }
                if source.playing {
                    if let Some(sample) = source.frames.front() {
                        mixed[0] += sample[0];
                        mixed[1] += sample[1];
                        if sample[0] != 0.0 || sample[1] != 0.0 {
                            source.last_mixed = Some(now);
                        }
                    }
                    for _ in 0..advance {
                        if source.frames.pop_front().is_none() {
                            break;
                        }
                    }
                    if source.frames.is_empty() {
                        source.playing = false;
                    }
                }
            }
            if tone > 0 {
                let value =
                    0.12 * (tone as f32 * std::f32::consts::TAU * 440.0 / rate as f32).sin();
                mixed[0] += value;
                mixed[1] += value;
                tone -= 1;
            }
            for (index, sample) in frame.iter_mut().enumerate() {
                let value = if channels == 1 {
                    (mixed[0] + mixed[1]) * 0.5
                } else {
                    mixed.get(index).copied().unwrap_or_default()
                };
                *sample = T::from_sample((value * volume).clamp(-1.0, 1.0));
            }
        }
        self.test_frames.fetch_max(tone, Ordering::Relaxed);
    }
}

pub fn outputs() -> Result<Vec<String>> {
    Ok(cpal::default_host()
        .output_devices()?
        .filter_map(|device| device.name().ok())
        .collect())
}

pub struct Playback {
    _stream: cpal::Stream,
    pub device: String,
    rate: u32,
}
impl Playback {
    pub fn test(&self, mixer: &Mixer) {
        mixer.test_frames.store(self.rate / 2, Ordering::Relaxed);
    }
}

pub fn playback(
    mixer: Arc<Mixer>,
    selected: &str,
    volume: f32,
    status: mpsc::Sender<String>,
) -> Result<Playback> {
    let host = cpal::default_host();
    let device = if selected.is_empty() {
        host.default_output_device()
            .context("主机没有默认音频输出设备")?
    } else {
        host.output_devices()?
            .find(|device| device.name().ok().as_deref() == Some(selected))
            .context("所选输出设备不可用，请重新选择")?
    };
    let device_name = device.name().unwrap_or_else(|_| "未知设备".into());
    let supported = device.default_output_config()?;
    let config = supported.config();
    let channels = usize::from(config.channels);
    let rate = config.sample_rate.0;
    ensure!(channels > 0 && rate > 0, "输出声卡格式无效");
    let mut phase = 0;
    macro_rules! stream {
        ($type:ty) => {
            device.build_output_stream(
                &config,
                move |buffer: &mut [$type], _| {
                    mixer.fill(buffer, channels, rate, &mut phase, volume)
                },
                move |error| {
                    let _ = status.send(format!("音频播放中断：{error}"));
                },
                None,
            )?
        };
    }
    let stream = match supported.sample_format() {
        cpal::SampleFormat::F32 => stream!(f32),
        cpal::SampleFormat::F64 => stream!(f64),
        cpal::SampleFormat::I16 => stream!(i16),
        cpal::SampleFormat::I32 => stream!(i32),
        cpal::SampleFormat::U16 => stream!(u16),
        format => anyhow::bail!("不支持的输出格式：{format}"),
    };
    stream.play()?;
    Ok(Playback {
        _stream: stream,
        device: device_name,
        rate,
    })
}

pub struct Capture {
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Capture {
    pub fn start(sender: MediaSender, status: mpsc::Sender<String>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let worker = std::thread::spawn({
            let stop = stop.clone();
            move || {
                if let Err(error) = capture(sender, &stop) {
                    let _ = status.send(format!("无法采集系统音频：{error:#}"));
                }
            }
        });
        Self {
            stop,
            worker: Some(worker),
        }
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Encoder {
    sender: MediaSender,
    bytes: Vec<u8>,
}
impl Encoder {
    fn new(sender: MediaSender) -> Self {
        Self {
            sender,
            bytes: Vec::with_capacity(AUDIO_BYTES),
        }
    }
    fn sample(&mut self, left: f32, right: f32) {
        for sample in [left, right] {
            let value = (sample.clamp(-1.0, 1.0) * 32767.0) as i16;
            self.bytes.extend_from_slice(&value.to_le_bytes());
        }
        if self.bytes.len() == AUDIO_BYTES {
            self.sender.send(Packet::Audio(std::mem::replace(
                &mut self.bytes,
                Vec::with_capacity(AUDIO_BYTES),
            )));
        }
    }
}

#[cfg(windows)]
fn capture(sender: MediaSender, stop: &AtomicBool) -> Result<()> {
    use wasapi::{Direction, SampleType, ShareMode, WaveFormat};
    wasapi::initialize_mta().ok()?;
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            wasapi::deinitialize();
        }
    }
    let _apartment = Apartment;
    let device = wasapi::get_default_device(&Direction::Render)?;
    let mut client = device.get_iaudioclient()?;
    let format = WaveFormat::new(32, 32, &SampleType::Float, AUDIO_RATE as usize, 2, None);
    let (_, minimum) = client.get_periods()?;
    client.initialize_client(
        &format,
        minimum,
        &Direction::Capture,
        &ShareMode::Shared,
        true,
    )?;
    let _event = client.set_get_eventhandle()?;
    let capture = client.get_audiocaptureclient()?;
    let mut buffer = VecDeque::new();
    let mut encoder = Encoder::new(sender);
    client.start_stream()?;
    while !stop.load(Ordering::Acquire) {
        if capture.get_next_nbr_frames()?.unwrap_or_default() != 0 {
            capture.read_from_device_to_deque(&mut buffer)?;
            while buffer.len() >= 8 {
                let mut data = [0; 8];
                for value in &mut data {
                    *value = buffer.pop_front().unwrap();
                }
                encoder.sample(float(&data[..4]), float(&data[4..]));
            }
        } else {
            std::thread::sleep(Duration::from_millis(4));
        }
    }
    client.stop_stream()?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn capture(sender: MediaSender, stop: &AtomicBool) -> Result<()> {
    use screencapturekit::prelude::*;
    let content = SCShareableContent::get()?;
    let display = content
        .displays()
        .into_iter()
        .next()
        .context("未找到可采集的显示器；请检查屏幕与系统音频录制权限")?;
    let filter = SCContentFilter::create()
        .with_display(&display)
        .with_excluding_windows(&[])
        .build();
    let config = SCStreamConfiguration::new()
        .with_width(16)
        .with_height(16)
        .with_captures_audio(true)
        .with_excludes_current_process_audio(true)
        .with_sample_rate(AUDIO_RATE as i32)
        .with_channel_count(2);
    let mut stream = SCStream::new(&filter, &config);
    let encoder = Mutex::new(Encoder::new(sender));
    ensure!(
        stream
            .add_output_handler(
                move |sample: CMSampleBuffer, _kind: SCStreamOutputType| {
                    let Some(buffers) = sample.audio_buffer_list() else {
                        return;
                    };
                    let Some(left) = buffers.get(0) else {
                        return;
                    };
                    let mut encoder = encoder.lock().unwrap();
                    if let Some(right) = buffers.get(1) {
                        for (left, right) in left
                            .data()
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .zip(right.data().as_chunks::<4>().0)
                        {
                            encoder.sample(float(left), float(right));
                        }
                    } else {
                        for frame in left.data().as_chunks::<8>().0 {
                            encoder.sample(float(&frame[..4]), float(&frame[4..]));
                        }
                    }
                },
                SCStreamOutputType::Audio
            )
            .is_some(),
        "无法注册系统音频输出"
    );
    stream.start_capture()?;
    while !stop.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(50));
    }
    stream.stop_capture()?;
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn capture(_: MediaSender, _: &AtomicBool) -> Result<()> {
    anyhow::bail!("系统音频采集仅支持 Windows 和 macOS")
}

fn float(bytes: &[u8]) -> f32 {
    f32::from_le_bytes(bytes.try_into().unwrap())
}
