//! Ruler, waveform and overview canvases, and the mouse interaction around them.

use std::ops::Range;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    App, Bounds, Hsla, MouseButton, MouseDownEvent, PathBuilder, Pixels, ScrollDelta, ScrollEvent, SharedString,
    TextAlign, TextRun, Window, canvas, div, fill, font, point, px, size,
};
use voicer_core::audio::{AudioBuffer, SAMPLE_RATE};
use voicer_core::peaks::{Column, PeakPyramid, raw_column};

use crate::app::{Drag, Iso, VoicerApp};
use crate::theme as t;

const SR: f64 = SAMPLE_RATE as f64;
pub const RULER_H: f32 = 26.0;
pub const OVERVIEW_H: f32 = 30.0;
/// Above this many samples per frame, raw scanning (no pyramid yet) is skipped.
const RAW_BUDGET: f64 = 4_000_000.0;

#[derive(Clone)]
struct View {
    audio: AudioBuffer,
    peaks: Option<Arc<PeakPyramid>>,
    spp: f64,
    scroll: f64,
    selection: Option<Range<usize>>,
    playhead: f64,
    hover_x: Option<f32>,
    preview: Option<(Range<usize>, AudioBuffer, Option<Arc<PeakPyramid>>)>,
    /// Voice tools: stretches that will be cut (pauses), and repaired spots (mouth noises).
    cuts: Marks,
    repairs: Marks,
}

type Marks = Arc<[Range<usize>]>;

/// Whether sample `s` lies in one of the sorted, disjoint `ranges`.
fn in_ranges(ranges: &[Range<usize>], s: f64) -> bool {
    let i = ranges.partition_point(|r| (r.end as f64) <= s);
    ranges.get(i).is_some_and(|r| s >= r.start as f64)
}

fn column(audio: &[f32], peaks: Option<&PeakPyramid>, s: usize, e: usize) -> Column {
    match peaks {
        Some(p) => p.column(audio, s, e),
        None => raw_column(&audio[s.min(audio.len())..e.min(audio.len())]),
    }
}

/// One drawable column per logical pixel, anchored to absolute bins so scrolling never shimmers.
fn columns(v: &View, width: f32) -> Vec<(f32, Column)> {
    let w = width.max(0.0) as usize + 2;
    let len = v.audio.len();
    if len == 0 || v.spp < 1.0 {
        return Vec::new();
    }
    if v.peaks.is_none() && v.spp * w as f64 > RAW_BUDGET {
        return Vec::new();
    }
    let k0 = (v.scroll / v.spp).floor();
    let shift = (k0 - v.scroll / v.spp) as f32; // in [-1, 0]
    let mut out = Vec::with_capacity(w);
    for i in 0..w {
        let k = k0 + i as f64;
        let s = (k * v.spp) as usize;
        let e = (((k + 1.0) * v.spp) as usize).max(s + 1);
        if s >= len {
            break;
        }
        out.push((i as f32 + shift, column(&v.audio, v.peaks.as_deref(), s, e.min(len))));
    }
    out
}

fn paint_waveform(bounds: Bounds<Pixels>, v: &View, cols: &[(f32, Column)], window: &mut Window) {
    let (x0, y0): (f32, f32) = (bounds.origin.x.into(), bounds.origin.y.into());
    let (w, h): (f32, f32) = (bounds.size.width.into(), bounds.size.height.into());
    let mid = y0 + h / 2.0;
    let half = h / 2.0 - 10.0;
    let sx = |sample: f64| x0 + ((sample - v.scroll) / v.spp) as f32;

    window.paint_quad(fill(bounds, t::bg0()));
    window.paint_quad(fill(Bounds::new(point(px(x0), px(mid)), size(px(w), px(1.0))), t::border()));

    // Selection band.
    if let Some(r) = &v.selection {
        let (a, b) = (sx(r.start as f64).max(x0), sx(r.end as f64).min(x0 + w));
        if b > a {
            window.paint_quad(fill(
                Bounds::new(point(px(a), px(y0)), size(px((b - a).max(1.0)), px(h))),
                t::accent_muted(),
            ));
            for e in [a, b - 1.0] {
                window.paint_quad(fill(Bounds::new(point(px(e), px(y0)), size(px(1.0), px(h))), t::accent_ring()));
            }
        }
    }

    let in_sel = |x: f32| -> bool {
        v.selection.as_ref().map(|r| {
            let s = v.scroll + (x as f64) * v.spp;
            s >= r.start as f64 && s < r.end as f64
        }) == Some(true)
    };
    let in_preview = |x: f32| -> bool {
        v.preview.as_ref().map(|(r, _, _)| {
            let s = v.scroll + (x as f64) * v.spp;
            s >= r.start as f64 && s < r.end as f64
        }) == Some(true)
    };
    let in_cut = |x: f32| -> bool { !v.cuts.is_empty() && in_ranges(&v.cuts, v.scroll + (x as f64 + 0.5) * v.spp) };

    // Pauses that will be cut: a red wash behind the waveform, edges marked.
    for r in v.cuts.iter() {
        let (a, b) = (sx(r.start as f64).max(x0), sx(r.end as f64).min(x0 + w));
        if b > a {
            window.paint_quad(fill(Bounds::new(point(px(a), px(y0)), size(px(b - a), px(h))), t::record_muted()));
            window.paint_quad(fill(Bounds::new(point(px(a), px(y0)), size(px(b - a), px(2.0))), t::record()));
            window.paint_quad(fill(Bounds::new(point(px(a), px(y0 + h - 2.0)), size(px(b - a), px(2.0))), t::record()));
        }
    }

    if v.spp >= 1.0 {
        for (x, c) in cols {
            let dim = in_preview(*x) || in_cut(*x);
            let (outer, inner) =
                if in_sel(*x) { (t::wave_sel(), t::wave_sel_rms()) } else { (t::wave(), t::wave_rms()) };
            let (outer, inner): (Hsla, Hsla) =
                if dim { (outer.opacity(0.35), inner.opacity(0.35)) } else { (outer, inner) };
            let top = mid - c.max.max(0.0) * half;
            let bot = mid - c.min.min(0.0) * half;
            let hh = (bot - top).max(1.0);
            window.paint_quad(fill(Bounds::new(point(px(x0 + x), px(top)), size(px(1.0), px(hh))), outer));
            let r = c.rms.min(c.max.abs().max(c.min.abs())) * half;
            if r >= 1.0 {
                window.paint_quad(fill(Bounds::new(point(px(x0 + x), px(mid - r)), size(px(1.0), px(2.0 * r))), inner));
            }
            if c.max >= 0.999 || c.min <= -0.999 {
                window
                    .paint_quad(fill(Bounds::new(point(px(x0 + x), px(y0 + 2.0)), size(px(1.0), px(4.0))), t::warn()));
                window.paint_quad(fill(
                    Bounds::new(point(px(x0 + x), px(y0 + h - 6.0)), size(px(1.0), px(4.0))),
                    t::warn(),
                ));
            }
        }
    } else {
        // Deep zoom: a line through the samples, with dots when they are far apart.
        let first = v.scroll.floor().max(0.0) as usize;
        let last = ((v.scroll + w as f64 * v.spp).ceil() as usize + 1).min(v.audio.len());
        if last > first + 1 {
            let mut pb = PathBuilder::stroke(px(1.5));
            for (k, i) in (first..last).enumerate() {
                let p = point(px(sx(i as f64)), px(mid - v.audio[i] * half));
                if k == 0 { pb.move_to(p) } else { pb.line_to(p) }
            }
            if let Ok(path) = pb.build() {
                window.paint_path(path, t::wave_rms());
            }
            if 1.0 / v.spp >= 6.0 {
                for i in first..last {
                    let (x, y) = (sx(i as f64), mid - v.audio[i] * half);
                    window.paint_quad(gpui::quad(
                        Bounds::new(point(px(x - 2.0), px(y - 2.0)), size(px(4.0), px(4.0))),
                        px(2.0),
                        t::wave_rms(),
                        px(0.0),
                        t::wave_rms(),
                        Default::default(),
                    ));
                }
            }
        }
    }

    // Isolated voice drawn over its region.
    if let Some((r, voice, vpeaks)) = &v.preview {
        let a = sx(r.start as f64).max(x0);
        let b = sx(r.end as f64).min(x0 + w);
        if b > a {
            window.paint_quad(fill(Bounds::new(point(px(a), px(y0)), size(px(b - a), px(2.0))), t::wave_preview()));
            if v.spp >= 1.0 {
                for (x, _) in cols {
                    let sxs = v.scroll + (*x as f64) * v.spp;
                    if sxs < r.start as f64 || sxs >= r.end as f64 {
                        continue;
                    }
                    let s = (sxs as usize).saturating_sub(r.start);
                    let e = ((sxs + v.spp) as usize).saturating_sub(r.start).max(s + 1).min(voice.len());
                    if s >= voice.len() {
                        continue;
                    }
                    let c = column(voice, vpeaks.as_deref(), s, e);
                    let top = mid - c.max.max(0.0) * half;
                    let bot = mid - c.min.min(0.0) * half;
                    window.paint_quad(fill(
                        Bounds::new(point(px(x0 + x), px(top)), size(px(1.0), px((bot - top).max(1.0)))),
                        t::wave_preview(),
                    ));
                }
            }
        }
    }

    // Repaired mouth noises: a short amber tick above and below, and a faint line through.
    let mut last_x = f32::MIN;
    for r in v.repairs.iter() {
        let c = sx((r.start + r.end) as f64 / 2.0);
        if c < x0 - 2.0 || c > x0 + w + 2.0 || c - last_x < 3.0 {
            continue;
        }
        last_x = c;
        window.paint_quad(fill(Bounds::new(point(px(c - 0.5), px(y0)), size(px(1.0), px(h))), t::warn().opacity(0.18)));
        window.paint_quad(fill(Bounds::new(point(px(c - 1.5), px(y0 + 2.0)), size(px(3.0), px(9.0))), t::warn()));
        window.paint_quad(fill(Bounds::new(point(px(c - 1.5), px(y0 + h - 11.0)), size(px(3.0), px(9.0))), t::warn()));
    }

    if let Some(hx) = v.hover_x {
        window.paint_quad(fill(Bounds::new(point(px(x0 + hx), px(y0)), size(px(1.0), px(h))), t::text3().opacity(0.6)));
    }
    let px_play = sx(v.playhead);
    if px_play >= x0 - 1.0 && px_play <= x0 + w {
        window.paint_quad(fill(Bounds::new(point(px(px_play - 0.5), px(y0)), size(px(2.0), px(h))), t::text()));
    }
}

/// Pick a tick step (1-2-5 sequence, in seconds) so labels are at least ~90 px apart.
fn tick_step(spp: f64) -> f64 {
    let px_per_s = SR / spp;
    let steps = [
        0.001, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0,
        600.0,
    ];
    *steps.iter().find(|s| *s * px_per_s >= 90.0).unwrap_or(&600.0)
}

fn tick_label(secs: f64, step: f64) -> String {
    let m = (secs / 60.0).floor() as u64;
    let s = secs - m as f64 * 60.0;
    if step >= 1.0 {
        format!("{m}:{:02}", s.round() as u64)
    } else if step >= 0.1 {
        format!("{m}:{:04.1}", s).replace('.', ",")
    } else {
        format!("{m}:{:06.3}", s).replace('.', ",")
    }
}

fn paint_ruler(
    bounds: Bounds<Pixels>,
    spp: f64,
    scroll: f64,
    len: usize,
    playhead: f64,
    window: &mut Window,
    cx: &mut App,
) {
    let (x0, y0): (f32, f32) = (bounds.origin.x.into(), bounds.origin.y.into());
    let (w, h): (f32, f32) = (bounds.size.width.into(), bounds.size.height.into());
    window.paint_quad(fill(bounds, t::bg1()));
    window.paint_quad(fill(Bounds::new(point(px(x0), px(y0 + h - 1.0)), size(px(w), px(1.0))), t::border()));
    if len == 0 {
        return;
    }
    let step = tick_step(spp);
    let minor = step / 5.0;
    let start_s = scroll / SR;
    let end_s = ((scroll + w as f64 * spp) / SR).min(len as f64 / SR);
    let mut k = (start_s / minor).floor() as i64;
    let mono = font(t::FONT_MONO);
    loop {
        let secs = k as f64 * minor;
        if secs > end_s + minor {
            break;
        }
        let x = x0 + ((secs * SR - scroll) / spp) as f32;
        let major = (k % 5) == 0;
        if x >= x0 && secs >= 0.0 {
            let th = if major { 8.0 } else { 4.0 };
            window.paint_quad(fill(
                Bounds::new(point(px(x), px(y0 + h - th)), size(px(1.0), px(th))),
                if major { t::text3() } else { t::border_strong() },
            ));
            if major {
                let text: SharedString = tick_label(secs, step).into();
                let run = TextRun {
                    len: text.len(),
                    font: mono.clone(),
                    color: t::text3(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let line = window.text_system().shape_line(text, px(11.0), &[run], None);
                let _ = line.paint(point(px(x + 4.0), px(y0 + 4.0)), px(14.0), TextAlign::Left, None, window, cx);
            }
        }
        k += 1;
    }
    // Playhead marker.
    let px_play = x0 + ((playhead - scroll) / spp) as f32;
    if px_play >= x0 && px_play <= x0 + w {
        let mut pb = PathBuilder::fill();
        pb.move_to(point(px(px_play - 5.0), px(y0 + h - 8.0)));
        pb.line_to(point(px(px_play + 5.0), px(y0 + h - 8.0)));
        pb.line_to(point(px(px_play), px(y0 + h)));
        pb.close();
        if let Ok(p) = pb.build() {
            window.paint_path(p, t::text());
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_overview(
    bounds: Bounds<Pixels>,
    audio: &AudioBuffer,
    peaks: Option<&PeakPyramid>,
    spp: f64,
    scroll: f64,
    wave_w: f32,
    playhead: f64,
    cuts: &[Range<usize>],
    window: &mut Window,
) {
    let (x0, y0): (f32, f32) = (bounds.origin.x.into(), bounds.origin.y.into());
    let (w, h): (f32, f32) = (bounds.size.width.into(), bounds.size.height.into());
    window.paint_quad(fill(bounds, t::bg1()));
    let len = audio.len();
    if len == 0 || w < 2.0 {
        return;
    }
    let per = len as f64 / w as f64;
    let mid = y0 + h / 2.0;
    let half = h / 2.0 - 4.0;
    if peaks.is_some() || len as f64 <= RAW_BUDGET {
        for i in 0..w as usize {
            let s = (i as f64 * per) as usize;
            let e = (((i + 1) as f64 * per) as usize).max(s + 1).min(len);
            let c = column(audio, peaks, s, e);
            let top = mid - c.max.max(0.0) * half;
            let bot = mid - c.min.min(0.0) * half;
            window.paint_quad(fill(
                Bounds::new(point(px(x0 + i as f32), px(top)), size(px(1.0), px((bot - top).max(1.0)))),
                t::wave().opacity(0.7),
            ));
        }
    }
    for r in cuts {
        let (a, b) = (x0 + (r.start as f64 / per) as f32, x0 + (r.end as f64 / per) as f32);
        window.paint_quad(fill(
            Bounds::new(point(px(a), px(y0 + h - 3.0)), size(px((b - a).max(1.0)), px(3.0))),
            t::record(),
        ));
    }
    // Viewport.
    let a = x0 + (scroll / per) as f32;
    let b = x0 + ((scroll + wave_w as f64 * spp) / per) as f32;
    let vb = Bounds::new(point(px(a), px(y0 + 1.0)), size(px((b - a).max(4.0).min(w)), px(h - 2.0)));
    window.paint_quad(gpui::quad(
        vb,
        px(3.0),
        t::accent().opacity(0.08),
        px(1.0),
        t::accent_ring(),
        Default::default(),
    ));
    let pp = x0 + (playhead / per) as f32;
    window.paint_quad(fill(Bounds::new(point(px(pp), px(y0)), size(px(1.0), px(h))), t::text2()));
}

impl VoicerApp {
    pub fn render_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some((doc_audio, doc_peaks)) = self.doc.as_ref().map(|d| (d.audio.clone(), d.peaks.clone())) else {
            return div().into_any_element();
        };
        let playhead = self.player.position() as f64;

        // Follow the playhead while playing.
        if self.player.is_playing() && self.follow {
            let visible = self.spp * self.wave_width();
            if playhead > self.scroll + visible * 0.92 || playhead < self.scroll {
                self.scroll = (playhead - visible * 0.08).max(0.0);
                self.clamp_view();
            }
        }

        if self.fit {
            self.spp = self.max_spp();
            self.scroll = 0.0;
        }
        let used_width = self.wave_width() as f32;

        let preview = match &self.iso {
            Iso::Preview { region, voice, .. } => Some((region.clone(), voice.clone())),
            _ => None,
        }
        .map(|(r, v)| {
            let p = self.preview_peaks(&v);
            (r, v, p)
        });
        let (cuts, repairs) = self.tool.as_ref().map(|t| t.marks()).unwrap_or_default();
        let (cuts, repairs): (Marks, Marks) = (cuts.into(), repairs.into());
        let view = View {
            audio: doc_audio.clone(),
            peaks: doc_peaks.clone(),
            spp: self.spp,
            scroll: self.scroll,
            selection: self.selection.clone(),
            playhead,
            hover_x: self.hover_x,
            preview,
            cuts: cuts.clone(),
            repairs,
        };
        let (spp, scroll, len) = (self.spp, self.scroll, doc_audio.len());
        let hit = self.hit.clone();
        let hit2 = self.hit.clone();
        let hit3 = self.hit.clone();
        let v2 = view.clone();
        let wave_w = self.wave_width() as f32;

        let ruler = div()
            .id("ruler")
            .h(px(RULER_H))
            .w_full()
            .flex_none()
            .cursor_pointer()
            .child(
                canvas(|_, _, _| (), move |b, _, window, cx| paint_ruler(b, spp, scroll, len, playhead, window, cx))
                    .size_full(),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    let b = this.hit.wave.get();
                    let x: f32 = (e.position.x - b.origin.x).into();
                    let s = this.x_to_sample(x as f64);
                    this.seek(s, cx);
                }),
            );

        let wave = div()
            .id("wave")
            .relative()
            .flex_1()
            .w_full()
            .min_h(px(120.0))
            .cursor(gpui::CursorStyle::IBeam)
            .child(
                canvas(
                    move |b, window, _| {
                        hit.wave.set(b);
                        let w: f32 = b.size.width.into();
                        if (w - used_width).abs() > 0.5 {
                            window.refresh(); // laid out at a new width: redo the mapping
                        }
                        columns(&view, w)
                    },
                    move |b, cols, window, _| paint_waveform(b, &v2, &cols, window),
                )
                .size_full(),
            )
            .on_mouse_down(MouseButton::Left, cx.listener(Self::wave_mouse_down))
            .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                if this.drag.is_none() {
                    let b = this.hit.wave.get();
                    let x: f32 = (e.position.x - b.origin.x).into();
                    let inside = b.contains(&e.position);
                    let nx = if inside { Some(x) } else { None };
                    if nx != this.hover_x {
                        this.hover_x = nx;
                        cx.notify();
                    }
                }
            }))
            .on_hover(cx.listener(|this, h: &bool, _, cx| {
                if !*h {
                    this.hover_x = None;
                    cx.notify();
                }
            }))
            .on_scroll(cx.listener(Self::wave_scroll));

        let peaks = doc_peaks;
        let audio = doc_audio;
        let overview = div()
            .id("overview")
            .h(px(OVERVIEW_H))
            .w_full()
            .flex_none()
            .border_t_1()
            .border_color(t::border())
            .cursor_pointer()
            .child(
                canvas(
                    move |b, _, _| hit2.overview.set(b),
                    move |b, _, window, _| {
                        paint_overview(b, &audio, peaks.as_deref(), spp, scroll, wave_w, playhead, &cuts, window)
                    },
                )
                .size_full(),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    this.drag = Some(Drag::Overview);
                    this.overview_to(e.position.x, cx);
                }),
            );
        let _ = hit3;
        let _ = window;

        div().flex().flex_col().flex_1().min_h(px(0.0)).child(ruler).child(wave).child(overview).into_any_element()
    }

    /// Pyramid of the isolated voice, built once per preview.
    fn preview_peaks(&mut self, voice: &AudioBuffer) -> Option<Arc<PeakPyramid>> {
        match &self.preview_peaks_cache {
            Some((v, p)) if v.ptr_eq(voice) => Some(p.clone()),
            _ => {
                let p = Arc::new(PeakPyramid::build(voice));
                self.preview_peaks_cache = Some((voice.clone(), p.clone()));
                Some(p)
            }
        }
    }

    fn wave_mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.effects_open = false;
        let b = self.hit.wave.get();
        let x: f32 = (e.position.x - b.origin.x).into();
        let s = self.x_to_sample(x as f64);
        if e.modifiers.shift {
            let anchor = match &self.selection {
                Some(r) => {
                    if s.abs_diff(r.start) > s.abs_diff(r.end) {
                        r.start
                    } else {
                        r.end
                    }
                }
                None => self.player.position() as usize,
            };
            self.set_selection(anchor, s);
            self.drag = Some(Drag::Select { anchor, moved: true, start_x: x });
        } else if e.click_count >= 2 {
            self.set_selection(0, self.len());
            self.tool_follow_selection(cx);
        } else {
            self.drag = Some(Drag::Select { anchor: s, moved: false, start_x: x });
            if !self.player.is_playing() {
                self.player.seek(s as u64);
            }
        }
        cx.notify();
    }

    fn wave_scroll(&mut self, e: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let d = e.delta.pixel_delta(px(20.0));
        let (dx, dy): (f32, f32) = (d.x.into(), d.y.into());
        if e.modifiers.control || e.modifiers.platform {
            let b = self.hit.wave.get();
            let x: f32 = (e.position.x - b.origin.x).into();
            let steps = match e.delta {
                ScrollDelta::Lines(l) => l.y as f64,
                ScrollDelta::Pixels(_) => dy as f64 / 40.0,
            };
            self.zoom_at(1.25f64.powf(steps), Some(x as f64));
        } else {
            let delta = if dx.abs() > dy.abs() { dx } else { dy };
            self.scroll -= delta as f64 * self.spp;
            self.clamp_view();
            self.follow = false;
            if delta.abs() > 0.0 && self.spp < self.max_spp() {
                self.fit = false;
            }
        }
        cx.notify();
    }

    pub fn overview_to(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let b = self.hit.overview.get();
        let w: f32 = b.size.width.into();
        if w < 2.0 {
            return;
        }
        let rel: f32 = (x - b.origin.x).into();
        let at = (rel / w).clamp(0.0, 1.0) as f64 * self.len() as f64;
        self.scroll = at - self.spp * self.wave_width() / 2.0;
        self.clamp_view();
        self.follow = false;
        cx.notify();
    }

    /// Root-level mouse move while a drag is active (so drags keep working outside the element).
    pub fn drag_move(&mut self, pos: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        match self.drag {
            Some(Drag::Select { anchor, moved, start_x }) => {
                let b = self.hit.wave.get();
                let x: f32 = (pos.x - b.origin.x).into();
                let w: f32 = b.size.width.into();
                // Auto-scroll near the edges, faster the further out.
                if x < 24.0 {
                    self.scroll -= ((24.0 - x) as f64 * 0.5).min(40.0) * self.spp;
                    self.follow = false;
                } else if x > w - 24.0 {
                    self.scroll += ((x - (w - 24.0)) as f64 * 0.5).min(40.0) * self.spp;
                    self.follow = false;
                }
                self.clamp_view();
                let s = self.x_to_sample(x.clamp(0.0, w) as f64);
                let moved = moved || (x - start_x).abs() > 3.0;
                self.drag = Some(Drag::Select { anchor, moved, start_x });
                if moved {
                    self.set_selection(anchor, s);
                }
                self.hover_x = Some(x.clamp(0.0, w));
                cx.notify();
            }
            Some(Drag::Overview) => self.overview_to(pos.x, cx),
            Some(Drag::Slider(kind)) => self.slider_to(kind, pos.x, cx),
            None => {}
        }
    }

    pub fn drag_end(&mut self, cx: &mut Context<Self>) {
        match self.drag {
            // A plain click seeks. It clears the selection, except under an open voice tool,
            // where it is how you jump around the preview.
            Some(Drag::Select { moved: false, .. }) if self.tool.is_none() => {
                self.selection = None;
                self.sync_loop();
            }
            Some(Drag::Select { moved: true, .. }) => self.tool_follow_selection(cx),
            _ => {}
        }
        if self.drag.is_some() {
            self.drag = None;
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_are_readable() {
        // fit 12 s into 1000 px → spp 576: 1 s ticks are 83 px → choose 2 s
        assert_eq!(tick_step(576.0), 2.0);
        assert_eq!(tick_label(65.0, 1.0), "1:05");
        assert_eq!(tick_label(1.5, 0.5), "0:01,5");
        assert_eq!(tick_label(0.125, 0.005), "0:00,125");
    }

    #[test]
    fn range_lookup() {
        let r = [2..4, 10..12];
        assert!(!in_ranges(&r, 1.0));
        assert!(in_ranges(&r, 2.0));
        assert!(in_ranges(&r, 3.9));
        assert!(!in_ranges(&r, 4.0));
        assert!(in_ranges(&r, 11.0));
        assert!(!in_ranges(&r, 12.0));
        assert!(!in_ranges(&[], 0.0));
    }

    #[test]
    fn columns_are_anchored_to_absolute_bins() {
        let audio = AudioBuffer::new((0..10_000).map(|i| (i as f32 * 0.01).sin()).collect());
        let mk = |scroll: f64| View {
            audio: audio.clone(),
            peaks: None,
            spp: 10.0,
            scroll,
            selection: None,
            playhead: 0.0,
            hover_x: None,
            preview: None,
            cuts: Arc::from([]),
            repairs: Arc::from([]),
        };
        let a = columns(&mk(1000.0), 50.0);
        let b = columns(&mk(1004.0), 50.0);
        // same absolute bin → same column content, shifted by 0.4 px
        assert_eq!(a[3].1, b[3].1);
        assert!((a[3].0 - b[3].0 - 0.4).abs() < 1e-4);
    }
}
