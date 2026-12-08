use crate::{
    network::AudioSender,
    wire::{AUDIO_BYTES, AUDIO_RATE},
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

struct Playback {
    _stream: cpal::Stream,
    device: String,
    rate: u32,
    interrupted: mpsc::Receiver<cpal::StreamError>,
    callbacks: Arc<AtomicU32>,
}
impl Playback {
    fn test(&self, mixer: &Mixer) {
        mixer.test_frames.store(self.rate / 2, Ordering::Relaxed);
    }

    fn interruption(&self) -> Option<cpal::StreamError> {
        self.interrupted.try_recv().ok()
    }

    fn default_device_changed(&self) -> bool {
        cpal::default_host()
            .default_output_device()
            .and_then(|device| device.name().ok())
            .is_some_and(|name| name != self.device)
    }
}

pub struct PlaybackRecovery {
    stream: Option<Playback>,
    check_at: Instant,
    retrying: bool,
    progress: PlaybackProgress,
}

impl PlaybackRecovery {
    pub fn new() -> Self {
        Self {
            stream: None,
            check_at: Instant::now(),
            retrying: false,
            progress: PlaybackProgress::default(),
        }
    }

    pub fn device(&self) -> Option<&str> {
        self.stream.as_ref().map(|stream| stream.device.as_str())
    }

    pub fn test(&self, mixer: &Mixer) {
        if let Some(stream) = &self.stream {
            stream.test(mixer);
        }
    }

    pub fn update(&mut self, mixer: &Arc<Mixer>, selected: &str, volume: f32) -> Option<String> {
        let now = Instant::now();
        if now < self.check_at {
            return None;
        }
        self.check_at = now + Duration::from_secs(2);
        if let Some(stream) = &self.stream {
            let failure = stream
                .interruption()
                .map(|error| error.to_string())
                .or_else(|| {
                    self.progress
                        .stalled(stream.callbacks.load(Ordering::Relaxed))
                        .then(|| "音频设备不再请求播放数据".into())
                });
            if let Some(error) = failure {
                self.stream = None;
                self.retrying = true;
                self.check_at = now;
                return Some(format!("主机音频播放中断，正在自动恢复：{error}"));
            }
            if !selected.is_empty() || !stream.default_device_changed() {
                return None;
            }
            self.stream = None;
        }
        match playback(mixer.clone(), selected, volume) {
            Ok(stream) => {
                let recovered = self
                    .retrying
                    .then(|| format!("主机音频播放已恢复：{}", stream.device));
                self.stream = Some(stream);
                self.progress = PlaybackProgress::default();
                self.retrying = false;
                recovered
            }
            Err(error) if !self.retrying => {
                self.retrying = true;
                Some(format!("主机音频输出暂不可用，正在自动恢复：{error:#}"))
            }
            Err(_) => None,
        }
    }
}

#[derive(Default)]
struct PlaybackProgress {
    previous: u32,
    missed: u8,
}

impl PlaybackProgress {
    fn stalled(&mut self, callbacks: u32) -> bool {
        if callbacks == self.previous {
            self.missed = self.missed.saturating_add(1);
        } else {
            self.previous = callbacks;
            self.missed = 0;
        }
        self.missed >= 2
    }
}

fn playback(mixer: Arc<Mixer>, selected: &str, volume: f32) -> Result<Playback> {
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
    let (interrupted_tx, interrupted) = mpsc::sync_channel(1);
    let callbacks = Arc::new(AtomicU32::new(0));
    let progress = callbacks.clone();
    macro_rules! stream {
        ($type:ty) => {
            device.build_output_stream(
                &config,
                move |buffer: &mut [$type], _| {
                    mixer.fill(buffer, channels, rate, &mut phase, volume);
                    progress.fetch_add(1, Ordering::Relaxed);
                },
                move |error| {
                    let _ = interrupted_tx.try_send(error);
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
        interrupted,
        callbacks,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Sharing {
    Unavailable,
    Off,
    On,
    Stopping,
}
impl Sharing {
    pub fn action(self) -> &'static str {
        match self {
            Self::On => "关闭系统音频共享",
            Self::Stopping => "正在关闭系统音频共享…",
            _ => "开启系统音频共享",
        }
    }

    pub fn can_toggle(self) -> bool {
        matches!(self, Self::Off | Self::On)
    }
}

struct CaptureSignal {
    stop: AtomicBool,
    sender: AudioSender,
}
impl CaptureSignal {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire) || self.sender.is_closed()
    }
}

pub struct Capture {
    signal: Arc<CaptureSignal>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Capture {
    pub fn start(sender: AudioSender, status: mpsc::Sender<String>) -> Result<Self> {
        let signal = Arc::new(CaptureSignal {
            stop: AtomicBool::new(false),
            sender,
        });
        let worker = std::thread::Builder::new()
            .name("audio-capture".into())
            .spawn({
                let signal = signal.clone();
                move || {
                    supervise_capture(
                        || signal.stopped(),
                        || capture(&signal),
                        || wait_capture_retry(|| signal.stopped()),
                        |message| {
                            let _ = status.send(message);
                        },
                    );
                }
            })?;
        Ok(Self {
            signal,
            worker: Some(worker),
        })
    }

    pub fn stop(&self) {
        self.signal.stop.store(true, Ordering::Release);
    }

    pub fn sharing(&self) -> Sharing {
        if self.signal.stopped() {
            Sharing::Stopping
        } else {
            Sharing::On
        }
    }

    pub fn is_finished(&self) -> bool {
        self.worker
            .as_ref()
            .is_none_or(|worker| worker.is_finished())
    }
}

fn supervise_capture(
    stopped: impl Fn() -> bool,
    mut capture_once: impl FnMut() -> Result<()>,
    mut wait_retry: impl FnMut(),
    mut report: impl FnMut(String),
) {
    let mut next_report = Instant::now();
    while !stopped() {
        match capture_once() {
            Ok(()) => break,
            Err(error) if !stopped() => {
                if Instant::now() >= next_report {
                    report(format!("系统音频采集暂不可用，正在自动恢复：{error:#}"));
                    next_report = Instant::now() + Duration::from_secs(30);
                }
                wait_retry();
            }
            Err(_) => break,
        }
    }
}

fn wait_capture_retry(stopped: impl Fn() -> bool) {
    for _ in 0..20 {
        if stopped() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        self.stop();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Encoder {
    signal: Arc<CaptureSignal>,
    bytes: Vec<u8>,
}
impl Encoder {
    fn new(signal: Arc<CaptureSignal>) -> Self {
        Self {
            signal,
            bytes: Vec::with_capacity(AUDIO_BYTES),
        }
    }
    fn sample(&mut self, left: f32, right: f32) {
        for sample in [left, right] {
            let value = (sample.clamp(-1.0, 1.0) * 32767.0) as i16;
            self.bytes.extend_from_slice(&value.to_le_bytes());
        }
        if self.bytes.len() == AUDIO_BYTES {
            if self.signal.stopped() {
                self.bytes.clear();
            } else {
                self.signal.sender.send(std::mem::replace(
                    &mut self.bytes,
                    Vec::with_capacity(AUDIO_BYTES),
                ));
            }
        }
    }
}

#[cfg(windows)]
fn capture(signal: &Arc<CaptureSignal>) -> Result<()> {
    use wasapi::{SampleType, WaveFormat};
    use windows::Win32::{
        Media::Audio::{
            AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
            AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, Endpoints::IAudioMeterInformation,
            IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
            eConsole, eRender,
        },
        System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree},
    };

    fn endpoint_id(device: &IMMDevice) -> Result<Vec<u16>> {
        unsafe {
            let id = device.GetId()?;
            let value = id.as_wide().to_vec();
            CoTaskMemFree(Some(id.0.cast()));
            Ok(value)
        }
    }

    wasapi::initialize_mta().ok()?;
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            wasapi::deinitialize();
        }
    }
    let _apartment = Apartment;
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
    let format = WaveFormat::new(32, 32, &SampleType::Float, AUDIO_RATE as usize, 2, None);
    while !signal.stopped() {
        let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole)? };
        let id = endpoint_id(&device)?;
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None)? };
        let meter: Option<IAudioMeterInformation> =
            unsafe { device.Activate(CLSCTX_ALL, None).ok() };
        unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                0,
                0,
                format.as_waveformatex_ref(),
                None,
            )?;
        }
        let capture: IAudioCaptureClient = unsafe { client.GetService()? };
        let mut encoder = Encoder::new(signal.clone());
        let mut check_at = Instant::now();
        let mut health = CaptureHealth::default();
        let mut captured_signal = false;
        if signal.stopped() {
            break;
        }
        unsafe { client.Start()? };
        while !signal.stopped() {
            if Instant::now() >= check_at {
                check_at = Instant::now() + Duration::from_millis(500);
                let current = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole)? };
                let audible = meter
                    .as_ref()
                    .and_then(|meter| unsafe { meter.GetPeakValue().ok() })
                    .is_some_and(|peak| peak > 0.001);
                if endpoint_id(&current)? != id || health.stalled(audible, captured_signal) {
                    break;
                }
                captured_signal = false;
            }
            if unsafe { capture.GetNextPacketSize()? } == 0 {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            let mut data = std::ptr::null_mut();
            let mut frames = 0;
            let mut flags = 0;
            unsafe { capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)? };
            if frames == 0 {
                continue;
            }
            if data.is_null() || flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                for _ in 0..frames {
                    encoder.sample(0.0, 0.0);
                }
            } else {
                let buffer = unsafe { std::slice::from_raw_parts(data, frames as usize * 8) };
                for frame in buffer.as_chunks::<8>().0 {
                    let left = float(&frame[..4]);
                    let right = float(&frame[4..]);
                    captured_signal |= left.abs().max(right.abs()) > 0.001;
                    encoder.sample(left, right);
                }
            }
            unsafe { capture.ReleaseBuffer(frames)? };
        }
        let _ = unsafe { client.Stop() };
    }
    Ok(())
}

#[cfg(windows)]
#[derive(Default)]
struct CaptureHealth {
    missing_signal_checks: u8,
}

#[cfg(windows)]
impl CaptureHealth {
    fn stalled(&mut self, output_audible: bool, capture_audible: bool) -> bool {
        if output_audible && !capture_audible {
            self.missing_signal_checks = self.missing_signal_checks.saturating_add(1);
        } else {
            self.missing_signal_checks = 0;
        }
        self.missing_signal_checks >= 4
    }
}

#[cfg(target_os = "macos")]
fn capture(signal: &Arc<CaptureSignal>) -> Result<()> {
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
    let (interrupted_tx, interrupted) = mpsc::sync_channel(1);
    let handler = ErrorHandler::new(move |error| {
        let _ = interrupted_tx.try_send(error.to_string());
    });
    let mut stream = SCStream::new_with_delegate(&filter, &config, handler);
    let encoder = Mutex::new(Encoder::new(signal.clone()));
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
                    } else if left.number_channels == 1 {
                        for sample in left.data().as_chunks::<4>().0 {
                            let value = float(sample);
                            encoder.sample(value, value);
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
    if signal.stopped() {
        return Ok(());
    }
    stream.start_capture()?;
    while !signal.stopped() {
        if let Ok(error) = interrupted.recv_timeout(Duration::from_millis(100)) {
            let _ = stream.stop_capture();
            anyhow::bail!(error);
        }
    }
    stream.stop_capture()?;
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn capture(_: &Arc<CaptureSignal>) -> Result<()> {
    anyhow::bail!("系统音频采集仅支持 Windows 和 macOS")
}

fn float(bytes: &[u8]) -> f32 {
    f32::from_le_bytes(bytes.try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_capture_errors_without_restarting_the_connection() {
        let stop = AtomicBool::new(false);
        let mut attempts = 0;
        let mut waits = 0;
        let mut reports = Vec::new();
        supervise_capture(
            || stop.load(Ordering::Acquire),
            || {
                attempts += 1;
                if attempts < 3 {
                    anyhow::bail!("device unavailable");
                }
                Ok(())
            },
            || waits += 1,
            |message| reports.push(message),
        );
        assert_eq!((attempts, waits, reports.len()), (3, 2, 1));
    }

    #[test]
    fn does_not_restart_capture_after_stopping_during_retry() {
        let stop = AtomicBool::new(false);
        let mut attempts = 0;
        supervise_capture(
            || stop.load(Ordering::Acquire),
            || {
                attempts += 1;
                anyhow::bail!("device unavailable");
            },
            || stop.store(true, Ordering::Release),
            |_| {},
        );
        assert_eq!(attempts, 1);
    }

    #[test]
    fn playback_detects_a_frozen_callback_and_tolerates_a_single_delay() {
        let mut progress = PlaybackProgress::default();
        assert!(!progress.stalled(1));
        assert!(!progress.stalled(1));
        assert!(!progress.stalled(2));
        assert!(!progress.stalled(2));
        assert!(progress.stalled(2));
    }

    #[test]
    fn playback_can_start_after_silence_and_resume_after_underrun() {
        let mixer = Mixer::default();
        let mut output = [0.0; 2 * 480];
        let mut phase = 0;
        let audio = [0x00, 0x20, 0x00, 0x20].repeat(480);
        for _ in 0..2 {
            mixer.fill(&mut output, 2, AUDIO_RATE, &mut phase, 1.0);
            assert!(output.iter().all(|&sample| sample == 0.0));
            for _ in 0..3 {
                mixer.push("client", &audio);
            }
            for _ in 0..3 {
                mixer.fill(&mut output, 2, AUDIO_RATE, &mut phase, 1.0);
                assert!(output.iter().all(|&sample| sample == 0.25));
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_restarts_stalled_capture_only_when_the_endpoint_has_sound() {
        let mut health = CaptureHealth::default();
        for _ in 0..10 {
            assert!(!health.stalled(false, false));
        }
        for _ in 0..3 {
            assert!(!health.stalled(true, false));
        }
        assert!(!health.stalled(true, true));
        for _ in 0..3 {
            assert!(!health.stalled(true, false));
        }
        assert!(health.stalled(true, false));
    }
}
