//! Audio I/O: playback transport and recording, on top of cpal.
//!
//! Real-time rules (both cpal callbacks): no locks, no allocation, no freeing.
//! * UI → output callback: commands over a 64-slot rtrb ring ([`limits::COMMAND_RING`]).
//! * output callback → UI: replaced sources go back over a 64-slot "garbage" ring
//!   ([`limits::GARBAGE_RING`]) and are dropped on the UI thread.
//! * input callback → `voicer-rec` thread: raw samples over a ring of at most 4 MiB
//!   ([`limits::input_ring_capacity`]); when full, new audio is dropped and counted.
//! * Everything else (position, meters, flags) is atomics.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow};
#[allow(unused_imports)]
use cpal::Sample as _;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use parking_lot::Mutex;
use voicer_core::audio::meter::{self, BlockStats};
use voicer_core::audio::resample::StreamResampler;
use voicer_core::audio::{AudioBuffer, SAMPLE_RATE, io::downmix_into};
use voicer_core::limits;

// ---------------------------------------------------------------------------------------------
// Devices

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
}

fn host() -> cpal::Host {
    cpal::default_host()
}

/// ALSA lists dozens of plugin endpoints. Keep the useful ones, sound servers first.
fn useful(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    ![
        "surround",
        "front:",
        "rear:",
        "center_lfe",
        "side:",
        "iec958",
        "dmix",
        "dsnoop",
        "hdmi",
        "usbstream",
        "null",
        "lavrate",
        "samplerate",
        "speexrate",
        "upmix",
        "vdownmix",
        "speex",
        "jack",
        "oss",
    ]
    .iter()
    .any(|p| id.contains(p))
}

fn rank(id: &str) -> u8 {
    let id = id.to_ascii_lowercase();
    if id.contains("pipewire") {
        0
    } else if id.contains("pulse") {
        1
    } else if id.contains("default") {
        2
    } else {
        3
    }
}

fn list(input: bool) -> Vec<DeviceInfo> {
    let h = host();
    let devices = if input { h.input_devices() } else { h.output_devices() };
    let mut out: Vec<DeviceInfo> = devices
        .map(|it| {
            it.filter_map(|d| {
                let id = d.id().ok()?.to_string();
                let name = d.description().map(|x| x.name().to_string()).unwrap_or_else(|_| id.clone());
                Some(DeviceInfo { id, name })
            })
            .filter(|d| useful(&d.id))
            .collect()
        })
        .unwrap_or_default();
    out.sort_by_key(|d| rank(&d.id));
    let mut seen = std::collections::HashSet::new();
    out.retain(|d| seen.insert(d.name.clone()));
    out
}

pub fn input_devices() -> Vec<DeviceInfo> {
    list(true)
}

pub fn output_devices() -> Vec<DeviceInfo> {
    list(false)
}

fn find(id: Option<&str>, input: bool) -> anyhow::Result<cpal::Device> {
    let h = host();
    if let Some(id) = id {
        let mut it = if input { h.input_devices()? } else { h.output_devices()? };
        if let Some(d) = it.find(|d| d.id().map(|x| x.to_string() == id).unwrap_or(false)) {
            return Ok(d);
        }
    }
    let d = if input { h.default_input_device() } else { h.default_output_device() };
    d.ok_or_else(|| anyhow!(if input { "Nenhum microfone encontrado" } else { "Nenhuma saída de áudio encontrada" }))
}

/// Prefer 48 kHz (no resampling); otherwise the device default.
fn pick_config(dev: &cpal::Device, input: bool) -> anyhow::Result<(cpal::StreamConfig, SampleFormat)> {
    let default = if input { dev.default_input_config()? } else { dev.default_output_config()? };
    let ranges: Vec<cpal::SupportedStreamConfigRange> =
        if input { dev.supported_input_configs()?.collect() } else { dev.supported_output_configs()?.collect() };
    let fmt_ok = |f: SampleFormat| matches!(f, SampleFormat::F32 | SampleFormat::I16 | SampleFormat::I32);
    let best = ranges
        .iter()
        .filter(|r| {
            fmt_ok(r.sample_format()) && r.min_sample_rate() <= SAMPLE_RATE && r.max_sample_rate() >= SAMPLE_RATE
        })
        .min_by_key(|r| (r.channels().abs_diff(default.channels()), r.sample_format() != SampleFormat::F32))
        .map(|r| r.with_sample_rate(SAMPLE_RATE));
    let chosen = best.unwrap_or(default);
    if !fmt_ok(chosen.sample_format()) {
        return Err(anyhow!("formato de áudio não suportado: {:?}", chosen.sample_format()));
    }
    let fmt = chosen.sample_format();
    Ok((chosen.into(), fmt))
}

// ---------------------------------------------------------------------------------------------
// Playback

/// What the output callback plays: the take, optionally with a preview over a range.
pub struct PlaybackSource {
    pub main: AudioBuffer,
    /// (start, processed audio of the same length) — rendered according to `preview_mode` /
    /// `preview_mix`: the isolated voice, or a voice tool's result.
    pub preview: Option<(usize, AudioBuffer)>,
    /// Ranges jumped over in `Voice` mode: hearing a take with its long pauses shortened, without
    /// building a shortened copy. Sorted and disjoint.
    pub skips: Vec<std::ops::Range<usize>>,
}

impl PlaybackSource {
    pub fn plain(main: AudioBuffer) -> PlaybackSource {
        PlaybackSource { main, preview: None, skips: Vec::new() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PreviewMode {
    Original = 0,
    Voice = 1,
    Background = 2,
}

#[derive(Default)]
pub struct Transport {
    pub playing: AtomicBool,
    /// Current playback position in 48 kHz samples.
    pub position: AtomicU64,
    pub loop_on: AtomicBool,
    pub loop_start: AtomicU64,
    pub loop_end: AtomicU64,
    pub preview_mode: AtomicU8,
    /// f32 bits: how much background to keep in "voice" mode (0..1).
    pub preview_mix: AtomicU32,
    pub underruns: AtomicU64,
    pub device_lost: AtomicBool,
    /// f32 bits, peak of the last callback block (for an output meter).
    pub out_peak: AtomicU32,
}

enum Cmd {
    SetSource(Arc<PlaybackSource>),
    Seek(u64),
}

/// Renders 48 kHz mono from the current source. Called only from the output callback (and
/// tests): never allocates.
struct Renderer {
    source: Option<Arc<PlaybackSource>>,
    retired: Option<Arc<PlaybackSource>>,
}

impl Renderer {
    fn render(&mut self, t: &Transport, out: &mut [f32]) {
        let Some(src) = self.source.as_ref() else {
            out.fill(0.0);
            return;
        };
        if !t.playing.load(Ordering::Relaxed) {
            out.fill(0.0);
            return;
        }
        let len = src.main.len() as u64;
        let mut pos = t.position.load(Ordering::Relaxed);
        let looping = t.loop_on.load(Ordering::Relaxed);
        let (ls, le) = (t.loop_start.load(Ordering::Relaxed), t.loop_end.load(Ordering::Relaxed).min(len));
        let mode = t.preview_mode.load(Ordering::Relaxed);
        let mix = f32::from_bits(t.preview_mix.load(Ordering::Relaxed));
        let skips = if mode == PreviewMode::Voice as u8 { &src.skips[..] } else { &[] };
        let next_skip = |p: u64| skips.partition_point(|r| (r.end as u64) <= p);
        let mut ns = next_skip(pos);
        for o in out.iter_mut() {
            if looping && le > ls && pos >= le {
                pos = ls;
                ns = next_skip(pos);
            }
            while let Some(r) = skips.get(ns)
                && pos >= r.start as u64
            {
                pos = pos.max(r.end as u64);
                ns += 1;
            }
            if pos >= len {
                *o = 0.0;
                t.playing.store(false, Ordering::Relaxed);
                continue;
            }
            let i = pos as usize;
            let x = src.main[i];
            *o = match &src.preview {
                Some((start, v)) if i >= *start && i < start + v.len() => {
                    let v = v[i - start];
                    match mode {
                        1 => v + mix * (x - v),
                        2 => x - v,
                        _ => x,
                    }
                }
                _ => x,
            };
            pos += 1;
        }
        t.position.store(pos.min(len), Ordering::Relaxed);
    }

    fn set_source(&mut self, s: Arc<PlaybackSource>, garbage: &mut rtrb::Producer<Arc<PlaybackSource>>) {
        if let Some(old) = self.source.replace(s) {
            self.retire(old, garbage);
        }
    }

    /// Hand an Arc back to the UI thread instead of dropping (and possibly freeing) it here.
    fn retire(&mut self, old: Arc<PlaybackSource>, garbage: &mut rtrb::Producer<Arc<PlaybackSource>>) {
        if let Some(r) = self.retired.take()
            && let Err(rtrb::PushError::Full(r)) = garbage.push(r)
        {
            self.retired = Some(r);
        }
        match garbage.push(old) {
            Ok(()) => {}
            Err(rtrb::PushError::Full(old)) => {
                // Keep at most one pending; if that slot is taken too, the UI is not draining —
                // hold it in the source slot's place by swapping (never drop here).
                if self.retired.is_none() {
                    self.retired = Some(old);
                } else {
                    std::mem::forget(old); // leak rather than free on the audio thread
                }
            }
        }
    }
}

pub struct Player {
    pub transport: Arc<Transport>,
    cmds: rtrb::Producer<Cmd>,
    garbage: rtrb::Consumer<Arc<PlaybackSource>>,
    pending_seek: Option<u64>,
    pending_source: Option<Arc<PlaybackSource>>,
    _stream: Option<cpal::Stream>,
    #[allow(dead_code)]
    pub device_rate: u32,
    #[allow(dead_code)]
    pub device_name: String,
}

impl Player {
    pub fn new(device: Option<&str>) -> anyhow::Result<Player> {
        let transport = Arc::new(Transport::default());
        transport.preview_mix.store(0f32.to_bits(), Ordering::Relaxed);
        let (cmds, cmd_rx) = rtrb::RingBuffer::<Cmd>::new(limits::COMMAND_RING);
        let (garbage_tx, garbage) = rtrb::RingBuffer::<Arc<PlaybackSource>>::new(limits::GARBAGE_RING);
        let dev = find(device, false)?;
        let device_name = dev.description().map(|d| d.name().to_string()).unwrap_or_default();
        let (config, fmt) = pick_config(&dev, false)?;
        let device_rate = config.sample_rate;
        let stream = match fmt {
            SampleFormat::F32 => build_output::<f32>(&dev, &config, transport.clone(), cmd_rx, garbage_tx)?,
            SampleFormat::I16 => build_output::<i16>(&dev, &config, transport.clone(), cmd_rx, garbage_tx)?,
            SampleFormat::I32 => build_output::<i32>(&dev, &config, transport.clone(), cmd_rx, garbage_tx)?,
            f => return Err(anyhow!("formato de saída não suportado: {f:?}")),
        };
        stream.play().context("iniciar a saída de áudio")?;
        Ok(Player {
            transport,
            cmds,
            garbage,
            pending_seek: None,
            pending_source: None,
            _stream: Some(stream),
            device_rate,
            device_name,
        })
    }

    /// A player with no device, used when audio output is unavailable.
    pub fn silent() -> Player {
        let (cmds, _rx) = rtrb::RingBuffer::<Cmd>::new(limits::COMMAND_RING);
        let (_tx, garbage) = rtrb::RingBuffer::<Arc<PlaybackSource>>::new(limits::GARBAGE_RING);
        Player {
            transport: Arc::new(Transport::default()),
            cmds,
            garbage,
            pending_seek: None,
            pending_source: None,
            _stream: None,
            device_rate: SAMPLE_RATE,
            device_name: String::new(),
        }
    }

    /// Drop retired sources and flush coalesced commands. Call every frame from the UI.
    pub fn pump(&mut self) {
        while let Ok(old) = self.garbage.pop() {
            drop(old);
        }
        if let Some(s) = self.pending_source.take()
            && let Err(rtrb::PushError::Full(Cmd::SetSource(s))) = self.cmds.push(Cmd::SetSource(s))
        {
            self.pending_source = Some(s);
        }
        if let Some(p) = self.pending_seek.take()
            && self.cmds.push(Cmd::Seek(p)).is_err()
        {
            self.pending_seek = Some(p);
        }
    }

    pub fn set_source(&mut self, s: PlaybackSource) {
        self.pending_source = Some(Arc::new(s)); // latest wins
        self.pump();
    }

    pub fn seek(&mut self, pos: u64) {
        // Update the atomic immediately so the UI reflects it, and tell the callback.
        self.transport.position.store(pos, Ordering::Relaxed);
        self.pending_seek = Some(pos);
        self.pump();
    }

    pub fn position(&self) -> u64 {
        self.transport.position.load(Ordering::Relaxed)
    }

    pub fn is_playing(&self) -> bool {
        self.transport.playing.load(Ordering::Relaxed)
    }

    pub fn play(&self) {
        self.transport.playing.store(true, Ordering::Relaxed);
    }

    pub fn pause(&self) {
        self.transport.playing.store(false, Ordering::Relaxed);
    }

    pub fn set_loop(&self, on: bool, range: Option<std::ops::Range<u64>>) {
        if let Some(r) = range {
            self.transport.loop_start.store(r.start, Ordering::Relaxed);
            self.transport.loop_end.store(r.end, Ordering::Relaxed);
        }
        self.transport.loop_on.store(on, Ordering::Relaxed);
    }

    pub fn set_preview(&self, mode: PreviewMode, keep_background: f32) {
        self.transport.preview_mode.store(mode as u8, Ordering::Relaxed);
        self.transport.preview_mix.store(keep_background.to_bits(), Ordering::Relaxed);
    }
}

fn build_output<T>(
    dev: &cpal::Device,
    config: &cpal::StreamConfig,
    t: Arc<Transport>,
    mut cmds: rtrb::Consumer<Cmd>,
    mut garbage: rtrb::Producer<Arc<PlaybackSource>>,
) -> anyhow::Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let ch = config.channels as usize;
    let rate = config.sample_rate;
    let mut r = Renderer { source: None, retired: None };
    // Preallocated: 48 kHz render block, resampler, and a FIFO of device-rate samples.
    const BLOCK: usize = 480;
    let mut block = vec![0.0f32; BLOCK];
    let mut resampler = StreamResampler::new(SAMPLE_RATE, rate, BLOCK);
    let fifo_cap = 16_384;
    let mut fifo = vec![0.0f32; fifo_cap];
    let (mut head, mut len) = (0usize, 0usize);
    let mut mono = vec![0.0f32; 16_384];
    let t2 = t.clone();
    let stream = dev.build_output_stream(
        *config,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            while let Ok(c) = cmds.pop() {
                match c {
                    Cmd::SetSource(s) => r.set_source(s, &mut garbage),
                    Cmd::Seek(p) => {
                        t.position.store(p, Ordering::Relaxed);
                        head = 0;
                        len = 0;
                    }
                }
            }
            let frames = (data.len() / ch).min(mono.len());
            let out = &mut mono[..frames];
            if resampler.is_passthrough() {
                r.render(&t, out);
            } else {
                while len < frames {
                    r.render(&t, &mut block);
                    resampler.push(&block, &mut |s: &[f32]| {
                        for &v in s {
                            if len < fifo_cap {
                                fifo[(head + len) % fifo_cap] = v;
                                len += 1;
                            }
                        }
                    });
                }
                for o in out.iter_mut() {
                    *o = fifo[head];
                    head = (head + 1) % fifo_cap;
                    len -= 1;
                }
            }
            let mut peak = 0.0f32;
            for (f, &v) in data.chunks_mut(ch).zip(out.iter()) {
                peak = peak.max(v.abs());
                let s = T::from_sample(v.clamp(-1.0, 1.0));
                for x in f {
                    *x = s;
                }
            }
            t.out_peak.store(peak.to_bits(), Ordering::Relaxed);
        },
        move |e| {
            log::warn!("output stream: {e}");
            if matches!(e.kind(), cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::DeviceChanged) {
                t2.device_lost.store(true, Ordering::Relaxed);
            } else {
                t2.underruns.fetch_add(1, Ordering::Relaxed);
            }
        },
        None,
    )?;
    Ok(stream)
}

// ---------------------------------------------------------------------------------------------
// Recording

/// Meters and live waveform published by the recorder thread.
#[derive(Default)]
pub struct InputStatus {
    pub peak: AtomicU32, // f32 bits, last ~10 ms
    pub rms: AtomicU32,  // f32 bits
    pub clipped: AtomicBool,
    pub overruns: AtomicU64,
    pub recorded: AtomicU64, // 48 kHz samples captured since Record
    pub cap_reached: AtomicBool,
    pub device_lost: AtomicBool,
}

/// Circular buffer of (min, max) columns, 10 ms each: 8192 × 8 B = 64 KiB.
pub struct LiveColumns {
    cols: Box<[(f32, f32)]>,
    next: usize,
    count: u64,
}

impl Default for LiveColumns {
    fn default() -> Self {
        LiveColumns { cols: vec![(0.0, 0.0); limits::LIVE_COLUMNS].into_boxed_slice(), next: 0, count: 0 }
    }
}

impl LiveColumns {
    pub fn push(&mut self, c: (f32, f32)) {
        self.cols[self.next] = c;
        self.next = (self.next + 1) % self.cols.len();
        self.count += 1;
    }
    pub fn clear(&mut self) {
        self.cols.fill((0.0, 0.0));
        self.next = 0;
        self.count = 0;
    }
    /// The last `n` columns, oldest first (zeros before the first column).
    pub fn last(&self, n: usize, out: &mut Vec<(f32, f32)>) {
        out.clear();
        let cap = self.cols.len();
        let n = n.min(cap);
        for k in 0..n {
            let age = n - k; // 1..=n
            if age as u64 > self.count {
                out.push((0.0, 0.0));
            } else {
                out.push(self.cols[(self.next + cap - age) % cap]);
            }
        }
    }
}

pub struct Recorder {
    pub status: Arc<InputStatus>,
    pub live: Arc<Mutex<LiveColumns>>,
    recording: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<AudioBuffer>>,
    stream: Option<cpal::Stream>,
    pub device_name: String,
    pub started: Option<Instant>,
}

impl Recorder {
    /// Open the input device and start metering (not yet storing). `recovery` is a WAV path
    /// the captured audio is streamed to while recording, for crash recovery.
    pub fn arm(device: Option<&str>, recovery: std::path::PathBuf) -> anyhow::Result<Recorder> {
        let dev = find(device, true)?;
        let device_name = dev.description().map(|d| d.name().to_string()).unwrap_or_default();
        let (config, fmt) = pick_config(&dev, true)?;
        let (rate, ch) = (config.sample_rate, config.channels);
        let cap = limits::input_ring_capacity(rate, ch);
        let (prod, cons) = rtrb::RingBuffer::<f32>::new(cap);
        let status = Arc::new(InputStatus::default());
        let live = Arc::new(Mutex::new(LiveColumns::default()));
        let recording = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));

        let stream = match fmt {
            SampleFormat::F32 => build_input::<f32>(&dev, &config, prod, status.clone())?,
            SampleFormat::I16 => build_input::<i16>(&dev, &config, prod, status.clone())?,
            SampleFormat::I32 => build_input::<i32>(&dev, &config, prod, status.clone())?,
            f => return Err(anyhow!("formato de entrada não suportado: {f:?}")),
        };
        let thread = {
            let (status, live, recording, stop) = (status.clone(), live.clone(), recording.clone(), stop.clone());
            std::thread::Builder::new()
                .name("voicer-rec".into())
                .spawn(move || record_loop(cons, rate, ch as usize, status, live, recording, stop, recovery))?
        };
        stream.play().context("iniciar o microfone")?;
        Ok(Recorder {
            status,
            live,
            recording,
            stop,
            thread: Some(thread),
            stream: Some(stream),
            device_name,
            started: None,
        })
    }

    pub fn start(&mut self) {
        self.status.recorded.store(0, Ordering::Relaxed);
        self.status.cap_reached.store(false, Ordering::Relaxed);
        self.live.lock().clear();
        self.started = Some(Instant::now());
        self.recording.store(true, Ordering::Release);
    }

    pub fn is_recording(&self) -> bool {
        self.recording.load(Ordering::Acquire)
    }

    pub fn recorded_samples(&self) -> u64 {
        self.status.recorded.load(Ordering::Relaxed)
    }

    /// Stop the device and return everything recorded since [`Recorder::start`].
    pub fn finish(mut self) -> AudioBuffer {
        drop(self.stream.take());
        self.stop.store(true, Ordering::Release);
        self.thread.take().map(|t| t.join().unwrap_or_default()).unwrap_or_default()
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        drop(self.stream.take());
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn build_input<T>(
    dev: &cpal::Device,
    config: &cpal::StreamConfig,
    mut prod: rtrb::Producer<f32>,
    status: Arc<InputStatus>,
) -> anyhow::Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let s2 = status.clone();
    Ok(dev.build_input_stream(
        *config,
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            let n = data.len().min(prod.slots());
            if n < data.len() {
                status.overruns.fetch_add((data.len() - n) as u64, Ordering::Relaxed);
            }
            if let Ok(chunk) = prod.write_chunk_uninit(n) {
                chunk.fill_from_iter(data[..n].iter().map(|&s| s.to_sample::<f32>()));
            }
        },
        move |e| {
            log::warn!("input stream: {e}");
            if matches!(e.kind(), cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::DeviceChanged) {
                s2.device_lost.store(true, Ordering::Relaxed);
            }
        },
        None,
    )?)
}

#[allow(clippy::too_many_arguments)]
fn record_loop(
    mut cons: rtrb::Consumer<f32>,
    rate: u32,
    ch: usize,
    status: Arc<InputStatus>,
    live: Arc<Mutex<LiveColumns>>,
    recording: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    recovery: std::path::PathBuf,
) -> AudioBuffer {
    // Staging: 1 s chunks, chunk list preallocated for a full take (no regrowth while recording).
    let mut chunks: Vec<Box<[f32]>> = Vec::with_capacity(limits::RECORD_MAX_CHUNKS);
    let mut cur: Vec<f32> = Vec::with_capacity(limits::RECORD_CHUNK_SAMPLES);
    let mut total: usize = 0;
    let mut resampler = StreamResampler::new(rate, SAMPLE_RATE, 1024);
    let mut raw = vec![0.0f32; 8192];
    let mut mono = Vec::with_capacity(8192);
    let mut col_buf: Vec<f32> = Vec::with_capacity(limits::LIVE_COLUMN_SAMPLES);
    let mut meter_buf: Vec<f32> = Vec::with_capacity(limits::LIVE_COLUMN_SAMPLES);
    let mut writer: Option<hound::WavWriter<std::io::BufWriter<std::fs::File>>> = None;
    let mut last_flush = Instant::now();
    let mut was_recording = false;

    loop {
        let avail = cons.slots();
        if avail == 0 {
            if stop.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        let n = (avail / ch * ch).min(raw.len() / ch * ch);
        if n == 0 {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        if let Ok(chunk) = cons.read_chunk(n) {
            let (a, b) = chunk.as_slices();
            raw[..a.len()].copy_from_slice(a);
            raw[a.len()..a.len() + b.len()].copy_from_slice(b);
            chunk.commit_all();
        }
        downmix_into(&raw[..n], ch, &mut mono);

        let rec = recording.load(Ordering::Acquire);
        if rec && !was_recording {
            chunks.clear();
            cur.clear();
            total = 0;
            resampler.reset();
            writer = hound::WavWriter::create(
                &recovery,
                hound::WavSpec {
                    channels: 1,
                    sample_rate: SAMPLE_RATE,
                    bits_per_sample: 32,
                    sample_format: hound::SampleFormat::Float,
                },
            )
            .map_err(|e| log::warn!("recovery file: {e}"))
            .ok();
        }
        was_recording = rec;

        let cap_hit = &status.cap_reached;
        resampler.push(&mono, &mut |s: &[f32]| {
            for &v in s {
                // meters + live columns (also while only armed)
                meter_buf.push(v);
                if meter_buf.len() == limits::LIVE_COLUMN_SAMPLES {
                    let st: BlockStats = meter::block_stats(&meter_buf);
                    status.peak.store(st.peak.to_bits(), Ordering::Relaxed);
                    status.rms.store(st.rms.to_bits(), Ordering::Relaxed);
                    if st.clipped {
                        status.clipped.store(true, Ordering::Relaxed);
                    }
                    meter_buf.clear();
                }
                // Live waveform also while only armed, so levels can be checked before recording.
                col_buf.push(v);
                if col_buf.len() == limits::LIVE_COLUMN_SAMPLES {
                    let (mn, mx) = col_buf.iter().fold((0.0f32, 0.0f32), |(a, b), &x| (a.min(x), b.max(x)));
                    live.lock().push((mn, mx));
                    col_buf.clear();
                }
                if !rec || cap_hit.load(Ordering::Relaxed) {
                    continue;
                }
                if total >= limits::MAX_TAKE_SAMPLES {
                    cap_hit.store(true, Ordering::Relaxed);
                    continue;
                }
                cur.push(v);
                total += 1;
                if cur.len() == limits::RECORD_CHUNK_SAMPLES {
                    if let Some(w) = writer.as_mut() {
                        for &x in &cur {
                            let _ = w.write_sample(x);
                        }
                    }
                    chunks.push(
                        std::mem::replace(&mut cur, Vec::with_capacity(limits::RECORD_CHUNK_SAMPLES))
                            .into_boxed_slice(),
                    );
                }
            }
        });
        if rec {
            status.recorded.store(total as u64, Ordering::Relaxed);
            if last_flush.elapsed() > Duration::from_secs(1) {
                if let Some(w) = writer.as_mut() {
                    let _ = w.flush();
                }
                last_flush = Instant::now();
            }
        }
    }

    if !was_recording {
        return AudioBuffer::empty();
    }
    // Final partial chunk → recovery file, then assemble. Chunks are freed as they are copied,
    // so the peak is `total + 1 s` rather than twice the take.
    if let Some(mut w) = writer.take() {
        for &x in &cur {
            let _ = w.write_sample(x);
        }
        let _ = w.finalize();
    }
    let mut chunks = std::collections::VecDeque::from(chunks);
    AudioBuffer::build(total, |out| {
        let mut at = 0;
        while let Some(c) = chunks.pop_front() {
            out[at..at + c.len()].copy_from_slice(&c);
            at += c.len();
        }
        out[at..at + cur.len()].copy_from_slice(&cur);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renderer_plays_previews_and_stops() {
        let t = Transport::default();
        let mut r = Renderer { source: None, retired: None };
        let (mut g, mut gc) = rtrb::RingBuffer::<Arc<PlaybackSource>>::new(4);
        let main = AudioBuffer::new(vec![1.0; 10]);
        let voice = AudioBuffer::new(vec![0.25; 4]);
        r.set_source(Arc::new(PlaybackSource { main, preview: Some((2, voice)), skips: Vec::new() }), &mut g);
        t.playing.store(true, Ordering::Relaxed);
        t.preview_mode.store(PreviewMode::Voice as u8, Ordering::Relaxed);
        t.preview_mix.store(0.0f32.to_bits(), Ordering::Relaxed);
        let mut out = [9.0f32; 12];
        r.render(&t, &mut out);
        assert_eq!(&out[..8], &[1.0, 1.0, 0.25, 0.25, 0.25, 0.25, 1.0, 1.0]);
        assert_eq!(&out[10..], &[0.0, 0.0]);
        assert!(!t.playing.load(Ordering::Relaxed));
        // background mode = x - v
        t.position.store(2, Ordering::Relaxed);
        t.playing.store(true, Ordering::Relaxed);
        t.preview_mode.store(PreviewMode::Background as u8, Ordering::Relaxed);
        let mut o = [0.0f32; 1];
        r.render(&t, &mut o);
        assert_eq!(o[0], 0.75);
        // replaced sources go to the garbage ring, not dropped
        r.set_source(Arc::new(PlaybackSource::plain(AudioBuffer::new(vec![0.0; 1]))), &mut g);
        assert!(gc.pop().is_ok());
    }

    #[test]
    fn garbage_ring_never_drops_on_audio_thread() {
        let (mut g, mut gc) = rtrb::RingBuffer::<Arc<PlaybackSource>>::new(limits::GARBAGE_RING);
        let mut r = Renderer { source: None, retired: None };
        let keep = Arc::new(PlaybackSource::plain(AudioBuffer::new(vec![0.0; 4])));
        for _ in 0..200 {
            r.set_source(keep.clone(), &mut g);
        }
        // ring full + one held in `retired`; nothing was freed (strong count accounts for all)
        let held = gc.slots() + r.retired.is_some() as usize + r.source.is_some() as usize;
        assert_eq!(Arc::strong_count(&keep), 1 + held + leaked(200, held));
        while gc.pop().is_ok() {}
        fn leaked(total: usize, held: usize) -> usize {
            total - held
        }
    }

    #[test]
    fn looping_wraps() {
        let t = Transport::default();
        let mut r = Renderer { source: None, retired: None };
        let (mut g, _gc) = rtrb::RingBuffer::<Arc<PlaybackSource>>::new(4);
        r.set_source(Arc::new(PlaybackSource::plain(AudioBuffer::new((0..10).map(|i| i as f32).collect()))), &mut g);
        t.playing.store(true, Ordering::Relaxed);
        t.loop_on.store(true, Ordering::Relaxed);
        t.loop_start.store(2, Ordering::Relaxed);
        t.loop_end.store(4, Ordering::Relaxed);
        t.position.store(2, Ordering::Relaxed);
        let mut out = [0.0f32; 6];
        r.render(&t, &mut out);
        assert_eq!(out, [2.0, 3.0, 2.0, 3.0, 2.0, 3.0]);
    }

    #[test]
    fn skips_only_in_result_mode() {
        let t = Transport::default();
        let mut r = Renderer { source: None, retired: None };
        let (mut g, _gc) = rtrb::RingBuffer::<Arc<PlaybackSource>>::new(4);
        let main = AudioBuffer::new((0..10).map(|i| i as f32).collect());
        r.set_source(Arc::new(PlaybackSource { main, preview: None, skips: vec![2..4, 5..7] }), &mut g);
        t.playing.store(true, Ordering::Relaxed);
        t.preview_mode.store(PreviewMode::Voice as u8, Ordering::Relaxed);
        let mut out = [9.0f32; 8];
        r.render(&t, &mut out);
        assert_eq!(out, [0.0, 1.0, 4.0, 7.0, 8.0, 9.0, 0.0, 0.0]);
        // starting inside a skipped range jumps straight past it
        t.position.store(5, Ordering::Relaxed);
        t.playing.store(true, Ordering::Relaxed);
        let mut o = [0.0f32; 1];
        r.render(&t, &mut o);
        assert_eq!(o[0], 7.0);
        // the original plays everything
        t.position.store(1, Ordering::Relaxed);
        t.playing.store(true, Ordering::Relaxed);
        t.preview_mode.store(PreviewMode::Original as u8, Ordering::Relaxed);
        let mut o = [0.0f32; 4];
        r.render(&t, &mut o);
        assert_eq!(o, [1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn live_columns_bounded() {
        let mut l = LiveColumns::default();
        for i in 0..10_000 {
            l.push((-(i as f32), i as f32));
        }
        let mut v = Vec::new();
        l.last(3, &mut v);
        assert_eq!(v, vec![(-9997.0, 9997.0), (-9998.0, 9998.0), (-9999.0, 9999.0)]);
        assert_eq!(l.cols.len(), limits::LIVE_COLUMNS);
        l.last(100_000, &mut v);
        assert_eq!(v.len(), limits::LIVE_COLUMNS);
    }
}
