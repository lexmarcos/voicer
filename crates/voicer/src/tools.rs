//! The voice tools — shorten pauses, remove mouth noises, change pitch, change speed — as a
//! session docked above the transport: adjust, listen to the result against the original, then
//! apply (one undo step) or discard.
//!
//! A session works on the selection, or on the whole take when nothing is selected, and follows
//! the selection if it changes. Processing runs in the background; every result carries the job
//! number, take and content generation it was computed for, and is dropped if any of them moved
//! on. Changing a setting cancels the job in flight.
//!
//! Previews never copy the take: pitch and mouth-noise results are played over their region
//! (like the isolation preview), and shortened pauses are heard by having the player jump over
//! them. Speed changes the length, so it is computed when applied.

use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use gpui::{AppContext, Context, Task};
use voicer_core::audio::{AudioBuffer, SAMPLE_RATE};
use voicer_core::dsp::analysis::{self, Levels};
use voicer_core::dsp::declick::{self, DeclickParams, DeclickReport, Strength};
use voicer_core::dsp::silence::{self, SilenceParams, SilencePlan};
use voicer_core::dsp::{self, Cancelled, Progress, pitch, stretch};
use voicer_core::edit::{Splice, ops};
use voicer_core::library::TakeId;
use voicer_core::limits::MAX_TAKE_SAMPLES;

use crate::app::{Iso, Modal, Mode, ToastKind, VoicerApp};
use crate::engine::{PlaybackSource, PreviewMode};
use crate::ui::kit;

/// Processed selections blend into their neighbours over 10 ms.
const SEAM: usize = SAMPLE_RATE as usize / 100;
/// Wait for a slider to settle before recomputing a heavy preview.
const DEBOUNCE: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolKind {
    Silence,
    Mouth,
    Pitch,
    Speed,
}

impl ToolKind {
    pub fn title(self) -> &'static str {
        match self {
            ToolKind::Silence => "Remover silêncios",
            ToolKind::Mouth => "Remover estalos de boca",
            ToolKind::Pitch => "Tom da voz",
            ToolKind::Speed => "Velocidade",
        }
    }

    /// Undo-history label.
    fn edit_label(self) -> &'static str {
        match self {
            ToolKind::Silence => "Remover silêncios",
            ToolKind::Mouth => "Remover estalos",
            ToolKind::Pitch => "Alterar tom",
            ToolKind::Speed => "Alterar velocidade",
        }
    }

    /// Whether the result can be heard against the original before applying.
    pub fn has_preview(self) -> bool {
        !matches!(self, ToolKind::Speed)
    }
}

/// Settings of every tool, kept for the whole run so reopening a tool picks up where it was.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToolParams {
    pub silence: SilenceParams,
    pub mouth: DeclickParams,
    pub semitones: f32,
    pub timbre: bool,
    pub speed: f64,
    pub keep_pitch: bool,
}

impl Default for ToolParams {
    fn default() -> Self {
        ToolParams {
            silence: SilenceParams::NATURAL,
            mouth: DeclickParams { strength: Strength::Medium, lip_noises: true },
            semitones: 0.0,
            timbre: true,
            speed: 1.0,
            keep_pitch: true,
        }
    }
}

pub const SILENCE_PRESETS: [(&str, SilenceParams); 3] =
    [("Suave", SilenceParams::GENTLE), ("Natural", SilenceParams::NATURAL), ("Dinâmico", SilenceParams::TIGHT)];
pub const PITCH_PRESETS: [f32; 5] = [-4.0, -2.0, 0.0, 2.0, 4.0];
pub const SPEED_PRESETS: [f64; 5] = [0.8, 1.0, 1.1, 1.25, 1.5];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Listen {
    Original,
    Result,
    /// Only what the tool takes out (mouth noises).
    Removed,
}

pub enum ToolOutput {
    /// Cuts relative to the region.
    Silence(SilencePlan),
    /// Same-length replacement of the region.
    Replace { new: AudioBuffer, report: Option<DeclickReport> },
}

pub struct Busy {
    /// Speed: the job ends by applying the edit.
    pub applying: bool,
    /// The settings the job runs with (the controls may move on meanwhile).
    params: ToolParams,
}

pub struct ToolSession {
    pub kind: ToolKind,
    pub region: Range<usize>,
    at_start: bool,
    at_end: bool,
    pub listen: Listen,
    job: u64,
    pub progress: Arc<Progress>,
    pub busy: Option<Busy>,
    pub output: Option<ToolOutput>,
    /// Pause analysis of the region: re-planning from it is instant, so the silence sliders
    /// update the preview live.
    levels: Option<Arc<Levels>>,
    pub error: Option<String>,
    _debounce: Option<Task<()>>,
}

impl ToolSession {
    pub fn is_busy(&self) -> bool {
        self.busy.is_some()
    }

    /// Marks to draw on the waveform, absolute: cuts (silence) or repaired spans (mouth).
    pub fn marks(&self) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
        let off = self.region.start;
        let shift = |r: &Range<usize>| r.start + off..r.end + off;
        match &self.output {
            Some(ToolOutput::Silence(p)) => (p.cuts.iter().map(shift).collect(), Vec::new()),
            Some(ToolOutput::Replace { report: Some(r), .. }) => {
                (Vec::new(), r.clicks.iter().chain(&r.lip_noises).map(shift).collect())
            }
            _ => (Vec::new(), Vec::new()),
        }
    }
}

enum JobResult {
    Levels(Arc<Levels>),
    Output(ToolOutput),
    Applied(AudioBuffer),
}

fn compute(
    kind: ToolKind,
    audio: &AudioBuffer,
    region: Range<usize>,
    p: ToolParams,
    edges: (bool, bool),
    progress: &Progress,
) -> Result<JobResult, Cancelled> {
    let (at_start, at_end) = edges;
    let x = &audio[region];
    Ok(match kind {
        ToolKind::Silence => JobResult::Levels(Arc::new(analysis::levels(x, progress, 0.0, 1.0)?)),
        ToolKind::Mouth => {
            let (y, report) = declick::declick(x, p.mouth, edges, progress)?;
            JobResult::Output(ToolOutput::Replace { new: AudioBuffer::new(y), report: Some(report) })
        }
        ToolKind::Pitch => {
            let mut y = pitch::shift(x, p.semitones, p.timbre, progress)?;
            dsp::blend_seams(x, &mut y, SEAM, at_start, at_end);
            JobResult::Output(ToolOutput::Replace { new: AudioBuffer::new(y), report: None })
        }
        ToolKind::Speed => {
            let mut y = pitch::change_speed(x, p.speed, p.keep_pitch, progress)?;
            dsp::blend_seams(x, &mut y, SEAM, at_start, at_end);
            JobResult::Applied(AudioBuffer::new(y))
        }
    })
}

fn secs(samples: usize) -> f64 {
    samples as f64 / SAMPLE_RATE as f64
}

impl VoicerApp {
    /// Open `kind` on the selection (or the whole take).
    pub fn open_tool(&mut self, kind: ToolKind, cx: &mut Context<Self>) {
        if self.mode != Mode::Edit || self.doc.is_none() {
            return;
        }
        if matches!(self.iso, Iso::Running { .. } | Iso::Installing { .. }) {
            self.toast(ToastKind::Info, "Espere o isolamento de voz terminar.".into());
            cx.notify();
            return;
        }
        self.effects_open = false;
        self.discard_preview();
        let region = self.target();
        if region.is_empty() {
            return;
        }
        let len = self.len();
        self.tool = Some(ToolSession {
            kind,
            at_start: region.start == 0,
            at_end: region.end == len,
            region,
            listen: Listen::Result,
            job: 0,
            progress: Arc::new(Progress::default()),
            busy: None,
            output: None,
            levels: None,
            error: None,
            _debounce: None,
        });
        self.refresh_tool(true, cx);
        cx.notify();
    }

    /// Toolbar button: open, or close if it is the open one.
    pub fn toggle_tool(&mut self, kind: ToolKind, cx: &mut Context<Self>) {
        if self.tool.as_ref().map(|t| t.kind) == Some(kind) {
            self.discard_preview();
            cx.notify();
        } else {
            self.open_tool(kind, cx);
        }
    }

    /// Drop the session (and cancel its job). Returns whether there was one.
    pub(crate) fn close_tool(&mut self) -> bool {
        match self.tool.take() {
            Some(t) => {
                t.progress.cancel();
                true
            }
            None => false,
        }
    }

    /// The selection changed under an open tool: move the tool to it, keeping the settings.
    pub fn tool_follow_selection(&mut self, cx: &mut Context<Self>) {
        let Some(t) = &self.tool else { return };
        if t.region == self.target() || t.busy.as_ref().is_some_and(|b| b.applying) {
            return;
        }
        let kind = t.kind;
        self.open_tool(kind, cx);
    }

    pub fn tool_params_changed(&mut self, cx: &mut Context<Self>) {
        self.refresh_tool(false, cx);
        cx.notify();
    }

    fn refresh_tool(&mut self, immediate: bool, cx: &mut Context<Self>) {
        let params = self.tool_params;
        let Some(t) = self.tool.as_mut() else { return };
        t.error = None;
        match t.kind {
            ToolKind::Speed => {
                t.output = None;
                return;
            }
            ToolKind::Silence => {
                if let Some(lv) = t.levels.clone() {
                    let plan = silence::plan(&lv, t.region.len(), params.silence, t.at_start, t.at_end);
                    t.output = Some(ToolOutput::Silence(plan));
                    self.update_preview_source();
                    return;
                }
            }
            ToolKind::Pitch if params.semitones.abs() < 1e-3 => {
                // Nothing to hear yet: stop any job and play the original.
                t.progress.cancel();
                t.busy = None;
                t.output = None;
                t._debounce = None;
                self.update_preview_source();
                return;
            }
            ToolKind::Mouth | ToolKind::Pitch => {}
        }
        t.job += 1;
        let job = t.job;
        t.progress.cancel();
        t.progress = Arc::new(Progress::default());
        if immediate {
            t._debounce = None;
            self.spawn_tool_job(job, false, cx);
        } else {
            // Pending from now on: "Aplicar" must not take the previous result meanwhile.
            t.busy = Some(Busy { applying: false, params });
            t._debounce = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(DEBOUNCE).await;
                let _ = this.update(cx, |this, cx| this.spawn_tool_job(job, false, cx));
            }));
        }
    }

    fn spawn_tool_job(&mut self, job: u64, applying: bool, cx: &mut Context<Self>) {
        let params = self.tool_params;
        let (Some(d), Some(t)) = (self.doc.as_ref(), self.tool.as_mut()) else { return };
        if t.job != job {
            return;
        }
        t.busy = Some(Busy { applying, params });
        let (audio, region, kind, progress) = (d.audio.clone(), t.region.clone(), t.kind, t.progress.clone());
        let edges = (t.at_start, t.at_end);
        let (take, generation) = (d.take.id, d.generation);
        let task = cx.background_spawn(async move { compute(kind, &audio, region, params, edges, &progress) });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |this, cx| this.on_tool_result(job, take, generation, r, cx));
        })
        .detach();
        cx.notify();
    }

    fn on_tool_result(
        &mut self,
        job: u64,
        take: TakeId,
        generation: u64,
        r: Result<JobResult, Cancelled>,
        cx: &mut Context<Self>,
    ) {
        let current = self.doc.as_ref().map(|d| (d.take.id, d.generation)) == Some((take, generation));
        let Some(t) = self.tool.as_mut() else { return };
        if t.job != job {
            return; // superseded
        }
        let ran_with = t.busy.take().map(|b| b.params).unwrap_or(self.tool_params);
        if !current {
            self.close_tool();
            self.update_preview_source();
            cx.notify();
            return;
        }
        match r {
            Err(Cancelled) => {}
            Ok(JobResult::Levels(lv)) => {
                t.levels = Some(lv);
                self.refresh_tool(true, cx);
            }
            Ok(JobResult::Output(o)) => {
                t.output = Some(o);
                self.update_preview_source();
            }
            Ok(JobResult::Applied(new)) => {
                let Some(t) = self.tool.take() else { return };
                let Some(d) = &self.doc else { return };
                let p = ran_with;
                let msg = format!(
                    "Velocidade {}: {} s → {} s",
                    kit::num(p.speed, 2) + "×",
                    kit::num(secs(t.region.len()), 1),
                    kit::num(secs(new.len()), 1)
                );
                match ops::replace_region(&d.audio, t.region.clone(), new, t.kind.edit_label()) {
                    Ok(s) => self.commit_tool(s, msg, cx),
                    Err(e) => self.toast(ToastKind::Error, e.to_string()),
                }
                self.update_preview_source();
            }
        }
        cx.notify();
    }

    pub fn cancel_tool_job(&mut self, cx: &mut Context<Self>) {
        if let Some(t) = self.tool.as_mut() {
            t.progress.cancel();
            t.job += 1; // the late result is ignored
            t.busy = None;
            t._debounce = None;
        }
        cx.notify();
    }

    pub fn set_listen(&mut self, l: Listen, cx: &mut Context<Self>) {
        if let Some(t) = self.tool.as_mut() {
            t.listen = l;
            self.player.set_preview(listen_mode(l), 0.0);
        }
        cx.notify();
    }

    /// Whether "Aplicar" would change anything right now.
    pub fn tool_can_apply(&self) -> bool {
        let Some(t) = &self.tool else { return false };
        if t.is_busy() {
            return false;
        }
        match (t.kind, &t.output) {
            (ToolKind::Speed, _) => (self.tool_params.speed - 1.0).abs() > 1e-3,
            (ToolKind::Silence, Some(ToolOutput::Silence(p))) => !p.cuts.is_empty(),
            (ToolKind::Mouth, Some(ToolOutput::Replace { report: Some(r), .. })) => {
                !r.clicks.is_empty() || !r.lip_noises.is_empty()
            }
            (ToolKind::Pitch, Some(ToolOutput::Replace { .. })) => true,
            _ => false,
        }
    }

    pub fn apply_tool(&mut self, cx: &mut Context<Self>) {
        if !self.tool_can_apply() {
            return;
        }
        let p = self.tool_params;
        if self.tool.as_ref().map(|t| t.kind) == Some(ToolKind::Speed) {
            let (Some(d), Some(t)) = (self.doc.as_ref(), self.tool.as_mut()) else { return };
            let new_len = stretch::out_len(t.region.len(), p.speed.clamp(pitch::MIN_SPEED, pitch::MAX_SPEED));
            if d.audio.len() - t.region.len() + new_len > MAX_TAKE_SAMPLES {
                self.toast(ToastKind::Info, ops::EditError::TooLong.to_string());
                cx.notify();
                return;
            }
            t.job += 1;
            let job = t.job;
            t.progress = Arc::new(Progress::default());
            self.spawn_tool_job(job, true, cx);
            return;
        }
        let Some(d) = &self.doc else { return };
        let Some(t) = self.tool.take() else { return };
        let region = t.region.clone();
        let label = t.kind.edit_label();
        let (new, msg) = match (t.kind, t.output) {
            (ToolKind::Silence, Some(ToolOutput::Silence(plan))) => {
                let y = silence::render(&d.audio[region.clone()], &plan);
                let msg = format!(
                    "{} {} encurtada{}: −{} s",
                    plan.cuts.len(),
                    if plan.cuts.len() == 1 { "pausa" } else { "pausas" },
                    if plan.cuts.len() == 1 { "" } else { "s" },
                    kit::num(secs(plan.removed), 1)
                );
                (AudioBuffer::new(y), msg)
            }
            (ToolKind::Mouth, Some(ToolOutput::Replace { new, report })) => {
                let r = report.unwrap_or_default();
                let mut msg = format!(
                    "{} {} removido{}",
                    r.clicks.len(),
                    plural(r.clicks.len(), "estalo", "estalos"),
                    s_if(r.clicks.len())
                );
                if !r.lip_noises.is_empty() {
                    msg += &format!(
                        " e {} {} suavizado{}",
                        r.lip_noises.len(),
                        plural(r.lip_noises.len(), "ruído de lábio", "ruídos de lábio"),
                        s_if(r.lip_noises.len())
                    );
                }
                (new, msg)
            }
            (ToolKind::Pitch, Some(ToolOutput::Replace { new, .. })) => {
                (new, format!("Tom alterado em {} semitons", signed(p.semitones as f64)))
            }
            _ => return,
        };
        match ops::replace_region(&d.audio, region, new, label) {
            Ok(s) => self.commit_tool(s, msg, cx),
            Err(e) => self.toast(ToastKind::Error, e.to_string()),
        }
        self.update_preview_source();
        cx.notify();
    }

    fn commit_tool(&mut self, s: Splice, msg: String, cx: &mut Context<Self>) {
        let Some(d) = &self.doc else { return };
        if d.history.fits(&s) {
            self.apply_splice(s, cx);
            self.toast(ToastKind::Success, msg);
        } else {
            self.modal = Some(Modal::ConfirmBigEdit(s));
        }
    }

    /// Player source for an open tool (called from `update_preview_source`).
    pub(crate) fn tool_source(&self, main: &AudioBuffer) -> Option<(PlaybackSource, PreviewMode)> {
        let t = self.tool.as_ref()?;
        let mode = listen_mode(t.listen);
        Some(match &t.output {
            Some(ToolOutput::Silence(plan)) => {
                let off = t.region.start;
                let skips = plan.cuts.iter().map(|c| c.start + off..c.end + off).collect();
                (PlaybackSource { main: main.clone(), preview: None, skips }, mode)
            }
            Some(ToolOutput::Replace { new, .. }) => (
                PlaybackSource { main: main.clone(), preview: Some((t.region.start, new.clone())), skips: Vec::new() },
                mode,
            ),
            None => (PlaybackSource::plain(main.clone()), PreviewMode::Original),
        })
    }

    /// Open a tool with a finished result, for screenshots (`--state tool-…`).
    pub(crate) fn demo_tool(&mut self, kind: ToolKind, cx: &mut Context<Self>) {
        match kind {
            ToolKind::Pitch => self.tool_params.semitones = -3.0,
            ToolKind::Speed => self.tool_params.speed = 1.25,
            _ => {}
        }
        self.open_tool(kind, cx);
        let params = self.tool_params;
        let (Some(d), Some(t)) = (self.doc.as_ref(), self.tool.as_mut()) else { return };
        let r = compute(kind, &d.audio, t.region.clone(), params, (t.at_start, t.at_end), &Progress::default());
        t.busy = None;
        t.job += 1;
        match r {
            Ok(JobResult::Levels(lv)) => {
                t.levels = Some(lv);
                self.refresh_tool(true, cx);
            }
            Ok(JobResult::Output(o)) => {
                t.output = Some(o);
                self.update_preview_source();
            }
            _ => {}
        }
    }
}

fn listen_mode(l: Listen) -> PreviewMode {
    match l {
        Listen::Original => PreviewMode::Original,
        Listen::Result => PreviewMode::Voice,
        Listen::Removed => PreviewMode::Background,
    }
}

pub fn plural(n: usize, one: &'static str, many: &'static str) -> &'static str {
    if n == 1 { one } else { many }
}

fn s_if(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// "+3" / "−2,5" / "0".
pub fn signed(v: f64) -> String {
    let body = kit::num(v.abs(), if v.fract().abs() > 1e-6 { 1 } else { 0 });
    if v > 1e-6 {
        format!("+{body}")
    } else if v < -1e-6 {
        format!("−{body}")
    } else {
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_numbers_read_well() {
        assert_eq!(signed(3.0), "+3");
        assert_eq!(signed(-2.5), "−2,5");
        assert_eq!(signed(0.0), "0");
    }
}
