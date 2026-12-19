//! The voice-tool panel, docked above the transport like the isolation preview.

use gpui::prelude::*;
use gpui::{AnyElement, FontWeight, MouseButton, SharedString, Window, div, px};
use voicer_core::audio::{SAMPLE_RATE, format_time};
use voicer_core::dsp::declick::Strength;
use voicer_core::dsp::{pitch, stretch};

use super::kit::{self, Kind, button, icon};
use super::panels::{KEEP_PAUSE, MIN_PAUSE};
use crate::app::{Drag, SliderKind, VoicerApp};
use crate::assets::Icon;
use crate::theme as t;
use crate::tools::{Listen, PITCH_PRESETS, SILENCE_PRESETS, SPEED_PRESETS, ToolKind, ToolOutput, plural, signed};

fn secs(samples: usize) -> f64 {
    samples as f64 / SAMPLE_RATE as f64
}

/// "3:12" for whole minutes and up, "47,4 s" below a minute.
fn dur(samples: usize) -> String {
    if samples >= 60 * SAMPLE_RATE as usize {
        format_time(samples as u64, false)
    } else {
        format!("{} s", kit::num(secs(samples), 1))
    }
}

fn tool_icon(k: ToolKind) -> Icon {
    match k {
        ToolKind::Silence => Icon::FoldHorizontal,
        ToolKind::Mouth => Icon::Eraser,
        ToolKind::Pitch => Icon::ArrowDownUp,
        ToolKind::Speed => Icon::Gauge,
    }
}

/// What the status line says, and whether it is a warning.
struct Status {
    text: String,
    warn: bool,
}

impl VoicerApp {
    fn tool_status(&self) -> Status {
        let Some(tl) = &self.tool else { return Status { text: String::new(), warn: false } };
        let p = self.tool_params;
        let pct = |s: &str| format!("{s}… {}%", (tl.progress.get() * 100.0).round() as u32);
        let ok = |text: String| Status { text, warn: false };
        if let Some(e) = &tl.error {
            return Status { text: e.clone(), warn: true };
        }
        match tl.kind {
            ToolKind::Silence => match &tl.output {
                _ if tl.is_busy() => ok("Analisando as pausas…".into()),
                Some(ToolOutput::Silence(plan)) if !plan.separable() => Status {
                    text: "O ruído de fundo está alto demais para separar a fala das pausas. Isole a voz antes \
                           e tente de novo."
                        .into(),
                    warn: true,
                },
                Some(ToolOutput::Silence(plan)) if plan.cuts.is_empty() => ok(format!(
                    "Nenhuma pausa com mais de {} s.",
                    kit::num(p.silence.min_pause as f64, 2).trim_end_matches('0').trim_end_matches(',')
                )),
                Some(ToolOutput::Silence(plan)) => ok(format!(
                    "{} {} · {} → {} (−{} s)",
                    plan.cuts.len(),
                    plural(plan.cuts.len(), "pausa encurtada", "pausas encurtadas"),
                    dur(plan.len),
                    dur(plan.out_len()),
                    kit::num(secs(plan.removed), 1)
                )),
                _ => ok(String::new()),
            },
            ToolKind::Mouth => match &tl.output {
                _ if tl.is_busy() => ok(pct("Procurando estalos")),
                Some(ToolOutput::Replace { report: Some(r), .. }) => {
                    let (c, l) = (r.clicks.len(), r.lip_noises.len());
                    if c + l == 0 {
                        ok("Nenhum estalo encontrado nesta intensidade.".into())
                    } else if l == 0 {
                        ok(format!(
                            "{c} {} encontrado{}",
                            plural(c, "estalo", "estalos"),
                            if c == 1 { "" } else { "s" }
                        ))
                    } else {
                        ok(format!(
                            "{c} {} e {l} {} nas pausas",
                            plural(c, "estalo", "estalos"),
                            plural(l, "ruído de lábio", "ruídos de lábio")
                        ))
                    }
                }
                _ => ok(String::new()),
            },
            ToolKind::Pitch => {
                if p.semitones.abs() < 1e-3 {
                    ok("Escolha quantos semitons descer (voz mais grossa) ou subir (voz mais fina).".into())
                } else if tl.is_busy() {
                    ok(pct("Calculando a prévia"))
                } else {
                    ok(format!(
                        "{} {} · voz mais {}{}",
                        signed(p.semitones as f64),
                        plural(p.semitones.abs().round() as usize, "semitom", "semitons"),
                        if p.semitones < 0.0 { "grave" } else { "aguda" },
                        if p.timbre { " · timbre preservado" } else { "" }
                    ))
                }
            }
            ToolKind::Speed => {
                if tl.is_busy() {
                    ok(pct("Aplicando"))
                } else if (p.speed - 1.0).abs() < 1e-3 {
                    ok("Escolha a nova velocidade.".into())
                } else {
                    let n = tl.region.len();
                    let m = stretch::out_len(n, p.speed);
                    let d = secs(m) - secs(n);
                    ok(format!(
                        "{} → {} ({}{} s){}",
                        dur(n),
                        dur(m),
                        if d < 0.0 { "−" } else { "+" },
                        kit::num(d.abs(), 1),
                        if p.keep_pitch { "" } else { " · o tom acompanha a velocidade" }
                    ))
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn tool_slider(
        &self,
        id: &'static str,
        label: &'static str,
        value: String,
        v: f32,
        kind: SliderKind,
        width: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hit = self.hit.clone();
        div()
            .w(px(width))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_size(px(t::T_SMALL))
                    .text_color(t::text2())
                    .child(label)
                    .child(div().font_family(t::FONT_MONO).text_color(t::text()).child(value)),
            )
            .child(div().id(id).child(kit::slider_track(v, move |b| hit.slider(kind).set(b))).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                    this.drag = Some(Drag::Slider(kind));
                    this.slider_to(kind, e.position.x, cx);
                }),
            ))
    }

    fn tool_switch(
        &self,
        id: &'static str,
        on: bool,
        label: &'static str,
        cx: &mut Context<Self>,
        flip: impl Fn(&mut VoicerApp) + 'static,
    ) -> impl IntoElement {
        div()
            .id(id)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(t::S2))
            .h(px(30.0))
            .cursor_pointer()
            .text_size(px(t::T_SMALL))
            .text_color(t::text2())
            .hover(|s| s.text_color(t::text()))
            .child(kit::toggle(on))
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                flip(this);
                this.tool_params_changed(cx);
            }))
    }

    fn labeled(label: &'static str, child: impl IntoElement) -> gpui::Div {
        div().flex().flex_col().flex_none().gap(px(6.0)).child(kit::label(label)).child(child)
    }

    fn tool_controls(&self, kind: ToolKind, cx: &mut Context<Self>) -> AnyElement {
        let p = self.tool_params;
        let row = div().flex().flex_wrap().items_end().gap_x(px(t::S6)).gap_y(px(t::S3));
        match kind {
            ToolKind::Silence => {
                let preset = SILENCE_PRESETS.iter().position(|(_, sp)| *sp == p.silence).unwrap_or(usize::MAX);
                let names: Vec<&'static str> = SILENCE_PRESETS.iter().map(|(n, _)| *n).collect();
                let mp = (p.silence.min_pause - MIN_PAUSE.0) / (MIN_PAUSE.1 - MIN_PAUSE.0);
                let kp = (p.silence.keep_pause - KEEP_PAUSE.0) / (KEEP_PAUSE.1 - KEEP_PAUSE.0);
                row.child(Self::labeled(
                    "Estilo",
                    kit::segmented("sil-preset", &names, preset, cx, |this, i, _, cx| {
                        this.tool_params.silence = SILENCE_PRESETS[i].1;
                        this.tool_params_changed(cx);
                    }),
                ))
                .child(self.tool_slider(
                    "sil-min",
                    "Encurtar pausas a partir de",
                    format!("{} s", kit::num(p.silence.min_pause as f64, 2)),
                    mp,
                    SliderKind::MinPause,
                    230.0,
                    cx,
                ))
                .child(self.tool_slider(
                    "sil-keep",
                    "Deixar cada pausa com",
                    format!("{} s", kit::num(p.silence.keep_pause as f64, 2)),
                    kp,
                    SliderKind::KeepPause,
                    230.0,
                    cx,
                ))
                .into_any_element()
            }
            ToolKind::Mouth => {
                let idx = match p.mouth.strength {
                    Strength::Light => 0,
                    Strength::Medium => 1,
                    Strength::Strong => 2,
                };
                row.child(Self::labeled(
                    "Intensidade",
                    kit::segmented("mouth-str", &["Leve", "Média", "Forte"], idx, cx, |this, i, _, cx| {
                        this.tool_params.mouth.strength = [Strength::Light, Strength::Medium, Strength::Strong][i];
                        this.tool_params_changed(cx);
                    }),
                ))
                .child(self.tool_switch(
                    "mouth-lips",
                    p.mouth.lip_noises,
                    "Suavizar ruídos de lábio nas pausas",
                    cx,
                    |a| a.tool_params.mouth.lip_noises = !a.tool_params.mouth.lip_noises,
                ))
                .into_any_element()
            }
            ToolKind::Pitch => {
                let preset = PITCH_PRESETS.iter().position(|v| (*v - p.semitones).abs() < 1e-3).unwrap_or(usize::MAX);
                row.child(Self::labeled(
                    "Atalhos",
                    kit::segmented("pitch-preset", &["−4", "−2", "0", "+2", "+4"], preset, cx, |this, i, _, cx| {
                        this.tool_params.semitones = PITCH_PRESETS[i];
                        this.tool_params_changed(cx);
                    }),
                ))
                .child(self.tool_slider(
                    "pitch",
                    "Semitons (grave ← → aguda)",
                    signed(p.semitones as f64),
                    (p.semitones + pitch::MAX_SEMITONES) / (2.0 * pitch::MAX_SEMITONES),
                    SliderKind::Pitch,
                    280.0,
                    cx,
                ))
                .child(self.tool_switch("pitch-timbre", p.timbre, "Preservar o timbre", cx, |a| {
                    a.tool_params.timbre = !a.tool_params.timbre
                }))
                .into_any_element()
            }
            ToolKind::Speed => {
                let preset = SPEED_PRESETS.iter().position(|v| (*v - p.speed).abs() < 1e-3).unwrap_or(usize::MAX);
                row.child(Self::labeled(
                    "Atalhos",
                    kit::segmented(
                        "speed-preset",
                        &["0,8×", "1×", "1,1×", "1,25×", "1,5×"],
                        preset,
                        cx,
                        |this, i, _, cx| {
                            this.tool_params.speed = SPEED_PRESETS[i];
                            this.tool_params_changed(cx);
                        },
                    ),
                ))
                .child(self.tool_slider(
                    "speed",
                    "Velocidade",
                    format!("{}×", kit::num(p.speed, 2)),
                    ((p.speed - pitch::MIN_SPEED) / (pitch::MAX_SPEED - pitch::MIN_SPEED)) as f32,
                    SliderKind::Speed,
                    280.0,
                    cx,
                ))
                .child(self.tool_switch("speed-pitch", p.keep_pitch, "Manter o tom da voz", cx, |a| {
                    a.tool_params.keep_pitch = !a.tool_params.keep_pitch
                }))
                .into_any_element()
            }
        }
    }

    pub fn render_tool_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tl = self.tool.as_ref()?;
        let kind = tl.kind;
        let busy = tl.is_busy();
        let applying = tl.busy.as_ref().is_some_and(|b| b.applying);
        let progress = tl.progress.get();
        let whole = tl.region.start == 0 && tl.region.end == self.len();
        let scope: SharedString =
            if whole { "No take inteiro".into() } else { format!("Na seleção · {}", dur(tl.region.len())).into() };
        let listen = tl.listen;
        let status = self.tool_status();
        let can_apply = self.tool_can_apply();
        // Something to compare: a result that changes the audio (kept while a newer one computes).
        let has_result = kind.has_preview() && tl.output.is_some() && (can_apply || busy);
        if busy {
            window.request_animation_frame();
        }

        let mut listen_ctl = None;
        if has_result {
            let (opts, sel): (&[&'static str], usize) = match (kind, listen) {
                (ToolKind::Mouth, l) => (
                    &["Original", "Resultado", "Só o removido"],
                    match l {
                        Listen::Original => 0,
                        Listen::Result => 1,
                        Listen::Removed => 2,
                    },
                ),
                (_, l) => (&["Original", "Resultado"], if l == Listen::Original { 0 } else { 1 }),
            };
            listen_ctl = Some(kit::segmented("listen", opts, sel, cx, |this, i, _, cx| {
                this.set_listen([Listen::Original, Listen::Result, Listen::Removed][i], cx);
            }));
        }

        let header = div()
            .flex()
            .items_center()
            .gap(px(t::S4))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(t::T_BODY))
                            .font_weight(FontWeight::MEDIUM)
                            .child(icon(tool_icon(kind), 14.0, t::accent()))
                            .child(kind.title())
                            .child(
                                div()
                                    .ml(px(t::S1))
                                    .text_size(px(t::T_SMALL))
                                    .font_weight(FontWeight::NORMAL)
                                    .text_color(t::text3())
                                    .child(scope),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(t::T_SMALL))
                            .text_color(if status.warn { t::warn() } else { t::text2() })
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(status.text),
                    ),
            )
            .children(listen_ctl.map(|l| div().flex_none().child(l)))
            .child(if applying {
                button("tool-stop", "Cancelar", None, Kind::Ghost, true)
                    .child(div().ml(px(2.0)).child(kit::kbd("Esc")))
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_tool_job(cx)))
                    .into_any_element()
            } else {
                button("tool-discard", "Descartar", None, Kind::Ghost, true)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.discard_preview();
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .child(
                button("tool-apply", "Aplicar", Some(Icon::Check), Kind::Primary, can_apply)
                    .tooltip(kit::tip("Aplicar ao áudio (dá para desfazer)", Some("Ctrl Z desfaz")))
                    .when(can_apply, |b| b.on_click(cx.listener(|this, _, _, cx| this.apply_tool(cx)))),
            );

        // While an edit is being applied its settings are locked: an overlay takes the clicks.
        let controls = div()
            .relative()
            .when(applying, |d| d.opacity(0.5))
            .child(self.tool_controls(kind, cx))
            .when(applying, |d| d.child(div().id("tool-lock").absolute().top_0().left_0().size_full().occlude()));

        Some(
            div()
                .id("tool-panel")
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(t::S3))
                .px(px(t::S6))
                .pt(px(t::S3))
                .pb(px(t::S4))
                .bg(t::bg1())
                .border_t_1()
                .border_color(t::border())
                .child(header)
                .child(div().h(px(4.0)).w_full().when(busy, |d| d.child(kit::progress_bar(progress))))
                .child(controls)
                .into_any_element(),
        )
    }
}
