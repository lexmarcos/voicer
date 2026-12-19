//! Application state and behaviour. Rendering lives in `ui/`.

use std::cell::Cell;
use std::collections::VecDeque;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use gpui::{App, AppContext, Bounds, Context, FocusHandle, PathPromptOptions, Pixels, Task, Window};
use voicer_core::audio::io::{self, WavFormat};
use voicer_core::audio::{AudioBuffer, SAMPLE_RATE};
use voicer_core::download::Progress;
use voicer_core::edit::history::EditHistory;
use voicer_core::edit::{Splice, ops};
use voicer_core::isolation::components::Paths;
use voicer_core::isolation::worker::{EngineConfig, Event, Job, Worker};
use voicer_core::library::{self, Library, Take, TakeId};
use voicer_core::limits;
use voicer_core::peaks::PeakPyramid;

use crate::engine::{self, DeviceInfo, PlaybackSource, Player, PreviewMode, Recorder};
use crate::settings::Settings;
use crate::tools::{ToolKind, ToolParams, ToolSession};
use crate::*;

const SR: f64 = SAMPLE_RATE as f64;

pub struct Doc {
    pub take: Take,
    pub audio: AudioBuffer,
    pub peaks: Option<Arc<PeakPyramid>>,
    /// Bumped on every content change; guards stale async peak builds and saves.
    pub generation: u64,
    pub history: EditHistory,
    pub dirty_since: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Edit,
    Record,
}

pub enum Iso {
    Idle,
    Installing { progress: Arc<Progress>, region: Range<usize> },
    Running { job: u64, region: Range<usize>, started: Instant, loading: bool, backend: String },
    Preview { region: Range<usize>, voice: AudioBuffer, mode: PreviewMode, keep: f32, backend: String, seconds: f64 },
}

pub enum Modal {
    Export,
    Gain { db: f32 },
    Silence { seconds: f32 },
    Settings,
    InstallAi { region: Range<usize> },
    ConfirmDelete(TakeId),
    ConfirmBigEdit(Splice),
}

#[derive(Clone, Copy, PartialEq)]
pub enum ToastKind {
    Info,
    Success,
    Error,
}

pub struct Toast {
    pub id: u64,
    pub kind: ToastKind,
    pub text: String,
    pub created: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SliderKind {
    Keep = 0,
    Gain,
    Silence,
    /// Voice tools.
    MinPause,
    KeepPause,
    Pitch,
    Speed,
}

impl SliderKind {
    pub const COUNT: usize = 7;
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Drag {
    /// Selecting in the waveform; `anchor` is the sample where the drag began.
    Select {
        anchor: usize,
        moved: bool,
        start_x: f32,
    },
    Overview,
    Slider(SliderKind),
}

/// Bounds of on-screen elements, captured during prepaint for mouse mapping.
#[derive(Default)]
pub struct Hit {
    pub wave: Cell<Bounds<Pixels>>,
    pub overview: Cell<Bounds<Pixels>>,
    /// One per slider: several can be on screen at once (voice tool panels).
    sliders: [Cell<Bounds<Pixels>>; SliderKind::COUNT],
}

impl Hit {
    pub fn slider(&self, kind: SliderKind) -> &Cell<Bounds<Pixels>> {
        &self.sliders[kind as usize]
    }
}

pub struct VoicerApp {
    pub focus: FocusHandle,
    pub rename_focus: FocusHandle,
    pub launch: Launch,
    pub paths: Paths,
    pub library: Library,
    pub settings: Settings,
    pub doc: Option<Doc>,
    pub mode: Mode,
    pub selection: Option<Range<usize>>,
    pub clipboard: Option<AudioBuffer>,
    /// Samples per logical pixel, and the sample at the left edge of the waveform.
    pub spp: f64,
    pub scroll: f64,
    pub follow: bool,
    /// The view tracks "whole take fits the window" until the user zooms or scrolls.
    pub fit: bool,
    pub hover_x: Option<f32>,
    pub drag: Option<Drag>,
    pub hit: Rc<Hit>,
    pub player: Player,
    pub recorder: Option<Recorder>,
    pub record_error: Option<String>,
    pub iso: Iso,
    /// The open voice tool, if any. Exclusive with an isolation preview.
    pub tool: Option<ToolSession>,
    pub tool_params: ToolParams,
    pub worker: Worker,
    next_job: u64,
    pub modal: Option<Modal>,
    pub effects_open: bool,
    pub toasts: VecDeque<Toast>,
    next_toast: u64,
    pub renaming: Option<String>,
    pub devices: (Vec<DeviceInfo>, Vec<DeviceInfo>),
    pub drag_over: bool,
    pub now_unix: i64,
    pub peak_hold: voicer_core::audio::meter::PeakHold,
    pub preview_peaks_cache: Option<(AudioBuffer, Arc<PeakPyramid>)>,
    /// One background save at a time; the lock also orders it against a synchronous flush.
    saving: bool,
    save_lock: Arc<parking_lot::Mutex<()>>,
    _tick: Task<()>,
    _subscriptions: Vec<gpui::Subscription>,
}

impl VoicerApp {
    pub fn new(launch: Launch, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let dir = library::data_dir();
        let library = Library::open(&dir).unwrap_or_else(|e| {
            log::error!("library: {e}");
            Library::open(&std::env::temp_dir().join("voicer")).expect("temp library")
        });
        let settings = Settings::load(&dir);
        let (player, player_err) = match Player::new(settings.output_device.as_deref()) {
            Ok(p) => (p, None),
            Err(e) => (Player::silent(), Some(e.to_string())),
        };
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(50)).await;
                if this.update(cx, |this, cx| this.tick(cx)).is_err() {
                    break;
                }
            }
        });
        let mut app = VoicerApp {
            focus,
            rename_focus: cx.focus_handle(),
            paths: Paths::new(&dir),
            library,
            settings,
            doc: None,
            mode: Mode::Edit,
            selection: None,
            clipboard: None,
            spp: 512.0,
            scroll: 0.0,
            follow: true,
            fit: true,
            hover_x: None,
            drag: None,
            hit: Rc::new(Hit::default()),
            player,
            recorder: None,
            record_error: None,
            iso: Iso::Idle,
            tool: None,
            tool_params: ToolParams::default(),
            worker: Worker::spawn_audiocpp(),
            next_job: 1,
            modal: None,
            effects_open: false,
            toasts: VecDeque::new(),
            next_toast: 1,
            renaming: None,
            devices: (Vec::new(), Vec::new()),
            drag_over: false,
            now_unix: library::now_unix(),
            peak_hold: Default::default(),
            preview_peaks_cache: None,
            saving: false,
            save_lock: Arc::new(parking_lot::Mutex::new(())),
            _tick: tick,
            _subscriptions: vec![
                cx.on_app_quit(|this: &mut Self, _| {
                    this.flush_save();
                    async {}
                }),
                cx.on_release(|this: &mut Self, _| this.flush_save()),
            ],
            launch: launch.clone(),
        };
        if let Some(e) = player_err {
            app.toast(ToastKind::Error, format!("Sem saída de áudio: {e}"));
        }
        app.recover_crashed_recording(cx);
        if launch.demo {
            app.load_demo(cx);
        } else if let Some(t) = app.library.takes.first().map(|t| t.id) {
            app.open_take(t, cx);
        }
        app.apply_launch_state(window, cx);
        if !launch.files.is_empty() {
            app.import_paths(launch.files.clone(), cx);
        }
        app
    }

    // -----------------------------------------------------------------------------------------
    // Periodic work

    fn tick(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        self.player.pump();

        // Isolation worker events.
        while let Ok(ev) = self.worker.events.try_recv() {
            self.on_worker_event(ev, cx);
            changed = true;
        }
        if matches!(self.iso, Iso::Running { .. } | Iso::Installing { .. }) {
            changed = true; // progress bar
        }

        // Recorder flags.
        if let Some(r) = &self.recorder {
            if r.status.cap_reached.load(Ordering::Relaxed) && r.is_recording() {
                self.toast(ToastKind::Info, "Limite de 60 minutos atingido. A gravação foi salva.".into());
                self.stop_recording(cx);
                changed = true;
            } else if r.status.device_lost.load(Ordering::Relaxed) {
                let was = r.is_recording();
                self.toast(ToastKind::Error, "O microfone foi desconectado.".into());
                if was {
                    self.stop_recording(cx);
                } else {
                    self.recorder = None;
                }
                changed = true;
            }
        }
        if self.player.transport.device_lost.swap(false, Ordering::Relaxed) {
            self.toast(ToastKind::Error, "A saída de áudio foi desconectada.".into());
            changed = true;
        }

        // Debounced autosave.
        if let Some(d) = &self.doc
            && d.dirty_since.map(|t| t.elapsed() > Duration::from_secs(1)).unwrap_or(false)
        {
            self.save_doc(cx);
        }

        // Toast expiry (info 4 s, errors 8 s).
        let before = self.toasts.len();
        self.toasts
            .retain(|t| t.created.elapsed() < Duration::from_secs(if t.kind == ToastKind::Error { 8 } else { 4 }));
        changed |= before != self.toasts.len();

        let now = library::now_unix();
        if now / 30 != self.now_unix / 30 {
            self.now_unix = now;
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    pub fn toast(&mut self, kind: ToastKind, text: String) {
        while self.toasts.len() >= limits::TOAST_QUEUE {
            self.toasts.pop_front();
        }
        self.toasts.push_back(Toast { id: self.next_toast, kind, text, created: Instant::now() });
        self.next_toast += 1;
    }

    pub fn dismiss_toast(&mut self, id: u64) {
        self.toasts.retain(|t| t.id != id);
    }

    // -----------------------------------------------------------------------------------------
    // Takes

    pub fn open_take(&mut self, id: TakeId, cx: &mut Context<Self>) {
        if self.doc.as_ref().map(|d| d.take.id) == Some(id) {
            return;
        }
        self.flush_save();
        self.discard_preview();
        let Some(take) = self.library.get(id).cloned() else { return };
        match self.library.load_audio(id) {
            Ok(audio) => self.set_doc(take, audio, cx),
            Err(e) => self.toast(ToastKind::Error, format!("Não foi possível abrir “{}”: {e}", take.name)),
        }
    }

    fn set_doc(&mut self, take: Take, audio: AudioBuffer, cx: &mut Context<Self>) {
        // A preview or an open voice tool belongs to the take being replaced.
        self.discard_preview();
        self.player.pause();
        self.player.set_source(PlaybackSource::plain(audio.clone()));
        self.player.seek(0);
        self.selection = None;
        self.renaming = None;
        self.doc =
            Some(Doc { take, audio, peaks: None, generation: 0, history: EditHistory::default(), dirty_since: None });
        self.zoom_fit();
        self.rebuild_peaks(cx);
        cx.notify();
    }

    fn rebuild_peaks(&mut self, cx: &mut Context<Self>) {
        let Some(d) = &self.doc else { return };
        let (audio, generation, id) = (d.audio.clone(), d.generation, d.take.id);
        let task = cx.background_spawn(async move { Arc::new(PeakPyramid::build(&audio)) });
        cx.spawn(async move |this, cx| {
            let peaks = task.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(d) = this.doc.as_mut()
                    && d.take.id == id
                    && d.generation == generation
                {
                    d.peaks = Some(peaks);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn save_doc(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return; // still dirty: the tick retries once the current save finishes
        }
        let Some(d) = self.doc.as_mut() else { return };
        d.dirty_since = None;
        self.saving = true;
        let (audio, id) = (d.audio.clone(), d.take.id);
        let path = self.library.wav_path(id);
        let lock = self.save_lock.clone();
        let task = cx.background_spawn(async move {
            let _guard = lock.lock();
            let thumb = library::thumb(&audio);
            io::export_wav(&path, &audio, WavFormat::Float32).map(|_| (audio.len() as u64, thumb))
        });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |this, cx| {
                this.saving = false;
                match r {
                    Ok((len, thumb)) => {
                        if let Err(e) = this.library.update_take(id, len, thumb) {
                            this.toast(ToastKind::Error, format!("Falha ao salvar o índice: {e}"));
                        }
                    }
                    Err(e) => this.toast(ToastKind::Error, format!("Falha ao salvar: {e}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Save right away if there are pending changes (switching takes, quitting).
    fn flush_save(&mut self) {
        if let Some(d) = self.doc.as_mut()
            && d.dirty_since.take().is_some()
        {
            // Waits for an in-flight background save, so the newer content is written last.
            let _guard = self.save_lock.lock();
            let thumb = library::thumb(&d.audio);
            match io::export_wav(&self.library.wav_path(d.take.id), &d.audio, WavFormat::Float32) {
                Ok(()) => {
                    let _ = self.library.update_take(d.take.id, d.audio.len() as u64, thumb);
                }
                Err(e) => log::error!("save: {e}"),
            }
        }
    }

    pub fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(d) = &self.doc {
            self.renaming = Some(d.take.name.clone());
            window.focus(&self.rename_focus, cx);
            cx.notify();
        }
    }

    pub fn commit_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let (Some(name), Some(d)) = (self.renaming.take(), self.doc.as_mut()) {
            let name = name.trim().to_string();
            if !name.is_empty() && name != d.take.name {
                d.take.name = name.clone();
                if let Err(e) = self.library.rename(d.take.id, name) {
                    self.toast(ToastKind::Error, format!("Não foi possível renomear: {e}"));
                }
            }
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub fn delete_take(&mut self, id: TakeId, cx: &mut Context<Self>) {
        if self.doc.as_ref().map(|d| d.take.id) == Some(id) {
            self.discard_preview();
            self.player.pause();
            self.player.set_source(PlaybackSource::plain(AudioBuffer::empty()));
            self.doc = None;
            self.selection = None;
        }
        if let Err(e) = self.library.remove(id) {
            self.toast(ToastKind::Error, format!("Não foi possível excluir: {e}"));
        }
        if self.doc.is_none()
            && let Some(t) = self.library.takes.first().map(|t| t.id)
        {
            self.open_take(t, cx);
        }
        cx.notify();
    }

    fn add_take(&mut self, name: String, audio: AudioBuffer, cx: &mut Context<Self>) {
        match self.library.add(name, &audio) {
            Ok(take) => self.set_doc(take, audio, cx),
            Err(e) => self.toast(ToastKind::Error, format!("Não foi possível salvar a gravação: {e}")),
        }
    }

    fn recover_crashed_recording(&mut self, cx: &mut Context<Self>) {
        let p = self.recovery_path();
        if std::fs::metadata(&p).map(|m| m.len() > 1024).unwrap_or(false)
            && let Ok(x) = io::import(&p, limits::MAX_TAKE_SAMPLES)
            && !x.samples.is_empty()
        {
            self.add_take("Gravação recuperada".into(), AudioBuffer::new(x.samples), cx);
            self.toast(ToastKind::Info, "Uma gravação interrompida foi recuperada.".into());
        }
        let _ = std::fs::remove_file(p);
    }

    fn recovery_path(&self) -> PathBuf {
        self.library.dir().join("recording.wav")
    }

    // -----------------------------------------------------------------------------------------
    // Recording

    pub fn enter_record_mode(&mut self, cx: &mut Context<Self>) {
        if self.mode == Mode::Record {
            return;
        }
        self.discard_preview();
        self.player.pause();
        self.mode = Mode::Record;
        self.arm(cx);
        cx.notify();
    }

    fn arm(&mut self, _cx: &mut Context<Self>) {
        self.record_error = None;
        match Recorder::arm(self.settings.input_device.as_deref(), self.recovery_path()) {
            Ok(r) => self.recorder = Some(r),
            Err(e) => {
                self.recorder = None;
                self.record_error = Some(e.to_string());
            }
        }
    }

    pub fn leave_record_mode(&mut self, cx: &mut Context<Self>) {
        if self.recorder.as_ref().map(|r| r.is_recording()).unwrap_or(false) {
            return;
        }
        self.recorder = None;
        self.mode = Mode::Edit;
        cx.notify();
    }

    pub fn toggle_record(&mut self, cx: &mut Context<Self>) {
        if self.mode != Mode::Record {
            self.enter_record_mode(cx);
        }
        match &mut self.recorder {
            Some(r) if r.is_recording() => self.stop_recording(cx),
            Some(r) => {
                r.start();
                cx.notify();
            }
            None => {
                self.arm(cx);
                if let Some(r) = &mut self.recorder {
                    r.start();
                }
                cx.notify();
            }
        }
    }

    pub fn stop_recording(&mut self, cx: &mut Context<Self>) {
        let Some(r) = self.recorder.take() else { return };
        let overruns = r.status.overruns.load(Ordering::Relaxed);
        let audio = r.finish();
        self.mode = Mode::Edit;
        if audio.len() < SAMPLE_RATE as usize / 10 {
            self.toast(ToastKind::Info, "Gravação muito curta, descartada.".into());
        } else {
            let name = self.library.next_name("Gravação");
            self.add_take(name, audio, cx);
            if overruns > 0 {
                self.toast(ToastKind::Error, "Parte do áudio se perdeu: o sistema estava sobrecarregado.".into());
            }
        }
        let _ = std::fs::remove_file(self.recovery_path());
        cx.notify();
    }

    // -----------------------------------------------------------------------------------------
    // Transport and view

    pub fn len(&self) -> usize {
        self.doc.as_ref().map(|d| d.audio.len()).unwrap_or(0)
    }

    pub fn wave_width(&self) -> f64 {
        let w: f32 = self.hit.wave.get().size.width.into();
        if w > 10.0 { w as f64 } else { 1000.0 }
    }

    pub fn max_spp(&self) -> f64 {
        (self.len() as f64 / self.wave_width()).max(1.0 / 16.0)
    }

    pub fn clamp_view(&mut self) {
        self.spp = self.spp.clamp(1.0 / 16.0, self.max_spp().max(1.0 / 16.0));
        let visible = self.spp * self.wave_width();
        self.scroll = self.scroll.clamp(0.0, (self.len() as f64 - visible).max(0.0));
    }

    pub fn zoom_fit(&mut self) {
        self.fit = true;
        self.spp = self.max_spp();
        self.scroll = 0.0;
        self.clamp_view();
    }

    /// Zoom by `factor` keeping the sample under `anchor_x` (relative to the waveform) fixed.
    pub fn zoom_at(&mut self, factor: f64, anchor_x: Option<f64>) {
        let w = self.wave_width();
        let ax = anchor_x.unwrap_or_else(|| {
            let p = self.player.position() as f64;
            let x = (p - self.scroll) / self.spp;
            if (0.0..=w).contains(&x) { x } else { w / 2.0 }
        });
        let at = self.scroll + ax * self.spp;
        self.fit = false;
        self.spp /= factor;
        self.clamp_view();
        self.scroll = at - ax * self.spp;
        self.clamp_view();
    }

    pub fn x_to_sample(&self, x_in_wave: f64) -> usize {
        ((self.scroll + x_in_wave * self.spp).max(0.0) as usize).min(self.len())
    }

    pub fn play_pause(&mut self, cx: &mut Context<Self>) {
        if self.doc.is_none() {
            return;
        }
        if self.player.is_playing() {
            self.player.pause();
        } else {
            let len = self.len() as u64;
            let mut pos = self.player.position();
            if let Some(sel) = &self.selection
                && (self.player.transport.loop_on.load(Ordering::Relaxed)
                    || pos >= sel.end as u64
                    || pos < sel.start as u64)
            {
                pos = sel.start as u64;
            }
            if pos >= len {
                pos = 0;
            }
            self.sync_loop();
            self.player.seek(pos);
            self.follow = true;
            self.player.play();
        }
        cx.notify();
    }

    pub fn sync_loop(&self) {
        let on = self.player.transport.loop_on.load(Ordering::Relaxed);
        let r = self.selection.clone().unwrap_or(0..self.len());
        self.player.set_loop(on, Some(r.start as u64..r.end as u64));
    }

    pub fn toggle_loop(&mut self, cx: &mut Context<Self>) {
        let on = !self.player.transport.loop_on.load(Ordering::Relaxed);
        self.player.transport.loop_on.store(on, Ordering::Relaxed);
        self.sync_loop();
        cx.notify();
    }

    pub fn seek(&mut self, pos: usize, cx: &mut Context<Self>) {
        self.player.seek(pos.min(self.len()) as u64);
        cx.notify();
    }

    pub fn set_selection(&mut self, a: usize, b: usize) {
        let (s, e) = (a.min(b), a.max(b));
        self.selection = if e > s { Some(s..e) } else { None };
        self.sync_loop();
    }

    // -----------------------------------------------------------------------------------------
    // Editing

    fn sel_or_err(&mut self) -> Option<Range<usize>> {
        let s = self.selection.clone().filter(|r| !r.is_empty());
        if s.is_none() {
            self.toast(ToastKind::Info, ops::EditError::NoSelection.to_string());
        }
        s
    }

    pub fn edit(
        &mut self,
        f: impl FnOnce(&AudioBuffer, Option<Range<usize>>, usize) -> Result<Splice, ops::EditError>,
        cx: &mut Context<Self>,
    ) {
        if self.mode != Mode::Edit {
            return;
        }
        let Some(d) = &self.doc else { return };
        let pos = (self.player.position() as usize).min(d.audio.len());
        match f(&d.audio, self.selection.clone(), pos) {
            Ok(s) => {
                if d.history.fits(&s) {
                    self.apply_splice(s, cx);
                } else {
                    self.modal = Some(Modal::ConfirmBigEdit(s));
                }
            }
            Err(e) => self.toast(ToastKind::Info, e.to_string()),
        }
        cx.notify();
    }

    pub fn apply_splice(&mut self, s: Splice, cx: &mut Context<Self>) {
        self.discard_preview();
        let Some(d) = self.doc.as_mut() else { return };
        d.audio = s.apply(&d.audio);
        let new_range = s.new_range();
        let evicted = d.history.push(s);
        if evicted > 0 {
            log::info!("undo history: evicted {evicted} old steps to stay within budget");
        }
        self.after_change(Some(new_range), cx);
    }

    fn after_change(&mut self, select: Option<Range<usize>>, cx: &mut Context<Self>) {
        let Some(d) = self.doc.as_mut() else { return };
        d.generation += 1;
        d.dirty_since = Some(Instant::now());
        d.take.len_samples = d.audio.len() as u64;
        let len = d.audio.len();
        self.player.set_source(PlaybackSource::plain(d.audio.clone()));
        self.selection = select.clone().filter(|r| !r.is_empty() && r.end <= len);
        if self.player.position() as usize > len {
            self.player.seek(len as u64);
        }
        if let Some(r) = &select
            && r.is_empty()
        {
            self.player.seek(r.start.min(len) as u64);
        }
        self.sync_loop();
        self.clamp_view();
        self.rebuild_peaks(cx);
        cx.notify();
    }

    pub fn undo(&mut self, cx: &mut Context<Self>) {
        if self.mode != Mode::Edit {
            return;
        }
        let Some(d) = self.doc.as_mut() else { return };
        if let Some(inv) = d.history.undo() {
            d.audio = inv.apply(&d.audio);
            let r = inv.new_range();
            self.discard_preview();
            self.after_change(Some(r), cx);
        }
    }

    pub fn redo(&mut self, cx: &mut Context<Self>) {
        if self.mode != Mode::Edit {
            return;
        }
        let Some(d) = self.doc.as_mut() else { return };
        if let Some(s) = d.history.redo() {
            d.audio = s.apply(&d.audio);
            let r = s.new_range();
            self.discard_preview();
            self.after_change(Some(r), cx);
        }
    }

    pub fn copy(&mut self, cx: &mut Context<Self>) {
        let Some(r) = self.sel_or_err() else { return };
        if let Some(d) = &self.doc {
            self.clipboard = Some(d.audio.slice(r));
            self.toast(ToastKind::Success, "Trecho copiado".into());
        }
        cx.notify();
    }

    pub fn cut(&mut self, cx: &mut Context<Self>) {
        let Some(r) = self.sel_or_err() else { return };
        if let Some(d) = &self.doc {
            self.clipboard = Some(d.audio.slice(r.clone()));
        }
        self.edit(|b, _, _| ops::delete(b, r), cx);
    }

    pub fn paste(&mut self, cx: &mut Context<Self>) {
        let clip = self.clipboard.clone().unwrap_or_default();
        self.edit(move |b, sel, pos| ops::paste(b, pos, sel.unwrap_or(pos..pos), &clip), cx);
    }

    pub fn delete(&mut self, cx: &mut Context<Self>) {
        self.edit(|b, sel, _| ops::delete(b, sel.unwrap_or(0..0)), cx);
    }

    pub fn trim(&mut self, cx: &mut Context<Self>) {
        self.edit(|b, sel, _| ops::trim_to(b, sel.unwrap_or(0..0)), cx);
        self.selection = None;
        self.zoom_fit();
    }

    pub fn target(&self) -> Range<usize> {
        self.selection.clone().unwrap_or(0..self.len())
    }

    pub fn fade_in(&mut self, cx: &mut Context<Self>) {
        let r = self.target();
        self.edit(|b, _, _| ops::fade_in(b, r), cx);
    }

    pub fn fade_out(&mut self, cx: &mut Context<Self>) {
        let r = self.target();
        self.edit(|b, _, _| ops::fade_out(b, r), cx);
    }

    pub fn normalize(&mut self, cx: &mut Context<Self>) {
        let r = self.target();
        self.edit(|b, _, _| ops::normalize(b, r, -1.0), cx);
    }

    pub fn gain(&mut self, db: f32, cx: &mut Context<Self>) {
        let r = self.target();
        self.edit(|b, _, _| ops::gain(b, r, db), cx);
    }

    pub fn insert_silence(&mut self, seconds: f32, cx: &mut Context<Self>) {
        let n = (seconds as f64 * SR) as usize;
        self.edit(|b, sel, pos| ops::insert_silence(b, sel.map(|s| s.start).unwrap_or(pos), n), cx);
    }

    // -----------------------------------------------------------------------------------------
    // Import / export

    pub fn import(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Importar".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |this, cx| this.import_paths(paths, cx));
            }
        })
        .detach();
    }

    pub fn import_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        for path in paths {
            let p = path.clone();
            let task = cx.background_spawn(async move { io::import(&p, limits::MAX_TAKE_SAMPLES) });
            cx.spawn(async move |this, cx| {
                let r = task.await;
                let _ = this.update(cx, |this, cx| {
                    let name = path
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "Importado".into());
                    match r {
                        Ok(x) if x.samples.is_empty() => {
                            this.toast(ToastKind::Error, format!("“{name}” não tem áudio."))
                        }
                        Ok(x) => {
                            if x.truncated {
                                this.toast(ToastKind::Info, format!("“{name}” foi cortado em 60 minutos."));
                            }
                            this.mode = Mode::Edit;
                            this.recorder = None;
                            this.add_take(name, AudioBuffer::new(x.samples), cx);
                        }
                        Err(e) => this.toast(ToastKind::Error, format!("“{name}”: {e}")),
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    pub fn export(&mut self, format: WavFormat, cx: &mut Context<Self>) {
        let Some(d) = &self.doc else { return };
        self.settings.format_changed(format, self.library.dir());
        let name = format!("{}.wav", sanitize(&d.take.name));
        let dir = dirs_music();
        let rx = cx.prompt_for_new_path(&dir, Some(&name));
        let audio = d.audio.clone();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let p = path.clone();
            let r = cx.background_executor().spawn(async move { io::export_wav(&p, &audio, format) }).await;
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(()) => this.toast(ToastKind::Success, format!("Exportado: {}", path.display())),
                    Err(e) => this.toast(ToastKind::Error, format!("Falha ao exportar: {e}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    // -----------------------------------------------------------------------------------------
    // Voice isolation

    pub fn ai_installed(&self) -> bool {
        self.paths.runtime_installed(self.settings.runtime) && self.paths.model_installed()
    }

    pub fn isolate(&mut self, cx: &mut Context<Self>) {
        if self.mode != Mode::Edit || self.doc.is_none() {
            return;
        }
        if !matches!(self.iso, Iso::Idle | Iso::Preview { .. }) {
            return;
        }
        self.discard_preview();
        let region = self.target();
        if region.is_empty() {
            return;
        }
        if !self.ai_installed() {
            self.modal = Some(Modal::InstallAi { region });
        } else {
            self.submit_isolation(region, cx);
        }
        cx.notify();
    }

    pub fn install_ai(&mut self, region: Range<usize>, cx: &mut Context<Self>) {
        self.modal = None;
        let progress = Arc::new(Progress::default());
        self.iso = Iso::Installing { progress: progress.clone(), region };
        let paths = Paths::new(self.library.dir());
        let flavor = self.settings.runtime;
        let task = cx.background_spawn(async move { paths.install(flavor, &progress) });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |this, cx| {
                let region = match std::mem::replace(&mut this.iso, Iso::Idle) {
                    Iso::Installing { region, .. } => region,
                    _ => return,
                };
                match r {
                    Ok(()) => {
                        this.toast(ToastKind::Success, "Componentes de IA instalados".into());
                        this.submit_isolation(region, cx);
                    }
                    Err(voicer_core::download::DownloadError::Cancelled) => {}
                    Err(e) => this.toast(ToastKind::Error, format!("Falha ao baixar: {e}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn submit_isolation(&mut self, region: Range<usize>, cx: &mut Context<Self>) {
        let Some(d) = &self.doc else { return };
        let id = self.next_job;
        self.next_job += 1;
        let job = Job {
            id,
            input: d.audio.clone(),
            range: region.clone(),
            engine: EngineConfig {
                lib_dir: self.paths.runtime_lib_dir(self.settings.runtime),
                model: self.paths.model(),
                backend: self.settings.backend,
            },
        };
        match self.worker.submit(job) {
            Ok(()) => {
                self.iso =
                    Iso::Running { job: id, region, started: Instant::now(), loading: false, backend: String::new() }
            }
            Err(_) => self.toast(ToastKind::Info, "Já existe um isolamento em andamento.".into()),
        }
        cx.notify();
    }

    pub fn cancel_isolation(&mut self, cx: &mut Context<Self>) {
        match &self.iso {
            Iso::Running { .. } => self.worker.cancel(),
            Iso::Installing { progress, .. } => progress.cancel.store(true, Ordering::Relaxed),
            _ => {}
        }
        cx.notify();
    }

    fn on_worker_event(&mut self, ev: Event, cx: &mut Context<Self>) {
        let current = match &self.iso {
            Iso::Running { job, .. } => Some(*job),
            _ => None,
        };
        match ev {
            Event::Loading { id } if Some(id) == current => {
                if let Iso::Running { loading, .. } = &mut self.iso {
                    *loading = true;
                }
            }
            Event::Started { id, backend: b } if Some(id) == current => {
                if let Iso::Running { loading, backend, started, .. } = &mut self.iso {
                    *loading = false;
                    *backend = b;
                    *started = Instant::now();
                }
            }
            Event::Done { id, voice, seconds, backend } if Some(id) == current => {
                let Iso::Running { region, .. } = std::mem::replace(&mut self.iso, Iso::Idle) else { return };
                if self.doc.as_ref().map(|d| region.end <= d.audio.len()).unwrap_or(false) {
                    self.iso = Iso::Preview {
                        region: region.clone(),
                        voice,
                        mode: PreviewMode::Voice,
                        keep: 0.0,
                        backend,
                        seconds,
                    };
                    self.update_preview_source();
                    self.player.seek(region.start as u64);
                }
            }
            Event::Cancelled { id } if Some(id) == current => {
                self.iso = Iso::Idle;
                self.toast(ToastKind::Info, "Isolamento cancelado".into());
            }
            Event::Failed { id, message } if Some(id) == current => {
                self.iso = Iso::Idle;
                let hint = if self.settings.runtime == voicer_core::isolation::components::RuntimeFlavor::Vulkan {
                    " Se o problema continuar, troque o motor de IA para CPU nas Configurações."
                } else {
                    ""
                };
                self.toast(ToastKind::Error, format!("O isolamento falhou: {message}.{hint}"));
            }
            _ => {}
        }
        cx.notify();
    }

    pub fn update_preview_source(&mut self) {
        let Some(d) = &self.doc else { return };
        match &self.iso {
            Iso::Preview { region, voice, mode, keep, .. } => {
                self.player.set_preview(*mode, *keep);
                self.player.set_source(PlaybackSource {
                    main: d.audio.clone(),
                    preview: Some((region.start, voice.clone())),
                    skips: Vec::new(),
                });
            }
            _ => {
                let (src, mode) = self
                    .tool_source(&d.audio)
                    .unwrap_or_else(|| (PlaybackSource::plain(d.audio.clone()), PreviewMode::Original));
                self.player.set_preview(mode, 0.0);
                self.player.set_source(src);
            }
        }
    }

    pub fn set_preview_mode(&mut self, m: PreviewMode, cx: &mut Context<Self>) {
        if let Iso::Preview { mode, keep, .. } = &mut self.iso {
            *mode = m;
            self.player.set_preview(m, *keep);
        }
        cx.notify();
    }

    pub fn set_preview_keep(&mut self, k: f32, cx: &mut Context<Self>) {
        if let Iso::Preview { keep, mode, .. } = &mut self.iso {
            *keep = k.clamp(0.0, 1.0);
            if *mode != PreviewMode::Voice {
                *mode = PreviewMode::Voice;
            }
            self.player.set_preview(PreviewMode::Voice, *keep);
        }
        cx.notify();
    }

    pub fn apply_preview(&mut self, cx: &mut Context<Self>) {
        let Iso::Preview { region, voice, keep, .. } = std::mem::replace(&mut self.iso, Iso::Idle) else { return };
        let Some(d) = &self.doc else { return };
        let s = ops::apply_isolation(&d.audio, region, &voice, keep);
        if d.history.fits(&s) {
            self.apply_splice(s, cx);
            self.toast(ToastKind::Success, "Voz isolada aplicada".into());
        } else {
            // Too big for the undo budget: same confirmation as any other large edit.
            self.modal = Some(Modal::ConfirmBigEdit(s));
            cx.notify();
        }
    }

    /// Drop any preview: the isolation result or an open voice tool.
    pub fn discard_preview(&mut self) {
        let mut changed = self.close_tool();
        if matches!(self.iso, Iso::Preview { .. }) {
            self.iso = Iso::Idle;
            changed = true;
        }
        if changed {
            self.update_preview_source();
        }
    }

    pub fn remove_ai_components(&mut self, cx: &mut Context<Self>) {
        let _ = std::fs::remove_dir_all(self.paths.root.join("runtime"));
        let _ = std::fs::remove_dir_all(self.paths.root.join("models"));
        self.toast(ToastKind::Info, "Componentes de IA removidos".into());
        cx.notify();
    }

    // -----------------------------------------------------------------------------------------
    // Settings

    pub fn open_settings(&mut self, cx: &mut Context<Self>) {
        self.modal = Some(Modal::Settings);
        let task = cx.background_spawn(async { (engine::input_devices(), engine::output_devices()) });
        cx.spawn(async move |this, cx| {
            let d = task.await;
            let _ = this.update(cx, |this, cx| {
                this.devices = d;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn set_output_device(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.settings.output_device = id;
        self.settings.save(self.library.dir());
        self.player.pause();
        match Player::new(self.settings.output_device.as_deref()) {
            Ok(p) => {
                self.player = p;
                self.update_preview_source();
            }
            Err(e) => self.toast(ToastKind::Error, format!("Saída indisponível: {e}")),
        }
        cx.notify();
    }

    pub fn set_input_device(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.settings.input_device = id;
        self.settings.save(self.library.dir());
        if self.mode == Mode::Record && !self.recorder.as_ref().map(|r| r.is_recording()).unwrap_or(false) {
            self.recorder = None;
            self.arm(cx);
        }
        cx.notify();
    }

    pub fn save_settings(&self) {
        self.settings.save(self.library.dir());
    }

    // -----------------------------------------------------------------------------------------
    // Demo / screenshot states

    fn load_demo(&mut self, cx: &mut Context<Self>) {
        // 12 s of speech-like bursts over a noise floor: shows the editor at its most typical.
        let n = 12 * SAMPLE_RATE as usize;
        let mut s: u32 = 9;
        let mut rnd = move || {
            s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (s >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
        };
        let samples: Vec<f32> = (0..n)
            .map(|i| {
                let t = i as f32 / SR as f32;
                let syll = ((t * 4.3).sin() * 0.5 + 0.5).powf(3.0);
                let word = if (t * 0.7).sin() > -0.35 { 1.0 } else { 0.08 };
                let env = syll * word * (0.55 + 0.35 * (t * 0.31).sin());
                let voice = (t * 2.0 * std::f32::consts::PI * 140.0).sin() * 0.6 + rnd() * 0.4;
                (voice * env * 0.8 + rnd() * 0.02).clamp(-1.0, 1.0)
            })
            .collect();
        let take = Take {
            id: 1,
            name: "Entrevista — trecho 1".into(),
            created_unix: library::now_unix() - 240,
            len_samples: n as u64,
            thumb: library::thumb(&samples),
        };
        if self.library.takes.is_empty() {
            self.library.takes = vec![
                take.clone(),
                Take {
                    id: 2,
                    name: "Narração do episódio".into(),
                    created_unix: library::now_unix() - 7_400,
                    len_samples: 48_000 * 185,
                    thumb: library::thumb(&samples[..n / 2]),
                },
                Take {
                    id: 3,
                    name: "Ideia de abertura".into(),
                    created_unix: library::now_unix() - 95_000,
                    len_samples: 48_000 * 42,
                    thumb: library::thumb(&samples[n / 3..]),
                },
            ];
        }
        self.set_doc(take, AudioBuffer::new(samples), cx);
    }

    fn apply_launch_state(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.launch.state.clone() else { return };
        let len = self.len();
        match state.as_str() {
            "selection" => self.set_selection(len * 3 / 10, len * 55 / 100),
            "record" => {
                self.enter_record_mode(cx);
            }
            "isolate-running" => {
                self.set_selection(len / 5, len * 3 / 5);
                self.iso = Iso::Running {
                    job: 0,
                    region: len / 5..len * 3 / 5,
                    started: Instant::now(),
                    loading: false,
                    backend: "vulkan · Vulkan0".into(),
                };
            }
            "isolate-preview" => {
                let r = len / 5..len * 3 / 5;
                self.set_selection(r.start, r.end);
                if let Some(d) = &self.doc {
                    let voice = AudioBuffer::new(d.audio[r.clone()].iter().map(|x| x * 0.8).collect());
                    self.iso = Iso::Preview {
                        region: r,
                        voice,
                        mode: PreviewMode::Voice,
                        keep: 0.0,
                        backend: "vulkan · Vulkan0".into(),
                        seconds: 1.4,
                    };
                    self.update_preview_source();
                }
            }
            "tool-silence" => self.demo_tool(ToolKind::Silence, cx),
            "tool-mouth" => self.demo_tool(ToolKind::Mouth, cx),
            "tool-pitch" => {
                self.set_selection(len / 6, len * 2 / 3);
                self.demo_tool(ToolKind::Pitch, cx)
            }
            "tool-speed" => self.demo_tool(ToolKind::Speed, cx),
            "export" => self.modal = Some(Modal::Export),
            "settings" => self.open_settings(cx),
            "install" => self.modal = Some(Modal::InstallAi { region: 0..len }),
            "empty" => {
                self.doc = None;
                self.library.takes.clear();
            }
            "toast" => {
                self.toast(ToastKind::Success, "Exportado: ~/Música/Entrevista.wav".into());
                self.toast(
                    ToastKind::Error,
                    "Não foi possível abrir “sem-nome.xyz”: formato de arquivo não suportado".into(),
                );
            }
            _ => {}
        }
        cx.notify();
    }
}

impl Settings {
    fn format_changed(&mut self, f: WavFormat, dir: &std::path::Path) {
        if self.export_format != f {
            self.export_format = f;
            self.save(dir);
        }
    }
}

fn sanitize(name: &str) -> String {
    let s: String = name.chars().map(|c| if c == '/' || c == '\\' || c.is_control() { '-' } else { c }).collect();
    if s.trim().is_empty() { "gravacao".into() } else { s.trim().to_string() }
}

fn dirs_music() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|h| {
            for d in ["Música", "Music"] {
                if h.join(d).is_dir() {
                    return h.join(d);
                }
            }
            h
        })
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Ignore unused-import noise from `App` in some cfgs.
#[allow(dead_code)]
fn _assert_app(_: &App) {}
