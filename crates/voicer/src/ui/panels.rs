//! Sidebar, header, toolbar, transport bar and the isolation panel.

use std::sync::atomic::Ordering;

use gpui::prelude::*;
use gpui::{
    Animation, AnimationExt, Bounds, ClickEvent, FontWeight, KeyDownEvent, MouseButton, SharedString, Transformation,
    Window, anchored, canvas, deferred, div, fill, percentage, point, px, size,
};
use voicer_core::audio::{SAMPLE_RATE, format_time};
use voicer_core::library::{self, Take};

use super::kit::{self, Kind, button, icon, icon_button, separator};
use crate::app::{Iso, Modal, Mode, SliderKind, VoicerApp};
use crate::assets::Icon;
use crate::engine::PreviewMode;
use crate::theme as t;
use crate::tools::ToolKind;

fn secs(samples: u64) -> f64 {
    samples as f64 / SAMPLE_RATE as f64
}

fn thumb(take: &Take, color: gpui::Hsla) -> impl IntoElement {
    let cols = take.thumb.clone();
    canvas(
        |_, _, _| (),
        move |b: Bounds<gpui::Pixels>, _, window, _| {
            let (x0, y0): (f32, f32) = (b.origin.x.into(), b.origin.y.into());
            let (w, h): (f32, f32) = (b.size.width.into(), b.size.height.into());
            if cols.is_empty() {
                return;
            }
            let cw = w / cols.len() as f32;
            let mid = y0 + h / 2.0;
            for (i, (mn, mx)) in cols.iter().enumerate() {
                let top = mid - (*mx as f32 / 127.0).max(0.0) * h / 2.0;
                let bot = mid - (*mn as f32 / 127.0).min(0.0) * h / 2.0;
                window.paint_quad(fill(
                    Bounds::new(
                        point(px(x0 + i as f32 * cw), px(top)),
                        size(px((cw - 1.0).max(1.0)), px((bot - top).max(1.0))),
                    ),
                    color,
                ));
            }
        },
    )
    .w_full()
    .h(px(18.0))
}

impl VoicerApp {
    pub fn render_sidebar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.doc.as_ref().map(|d| d.take.id);
        let recording_mode = self.mode == Mode::Record;
        let now = self.now_unix;
        let mut list = div().id("takes").flex().flex_col().gap(px(2.0)).px(px(t::S2)).flex_1().overflow_y_scroll();
        for take in &self.library.takes {
            let id = take.id;
            let selected = Some(id) == current && !recording_mode;
            let meta = format!(
                "{} · {}",
                format_time(take.len_samples, false),
                library::relative_time(take.created_unix, now)
            );
            list = list.child(
                div()
                    .id(("take", id))
                    .group("take")
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .px(px(t::S3))
                    .py(px(10.0))
                    .rounded(px(t::R_CARD))
                    .cursor_pointer()
                    .when(selected, |d| d.bg(t::bg3()))
                    .when(!selected, |d| d.hover(|s| s.bg(t::bg2())))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(t::S2))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(px(t::T_BODY))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if selected { t::text() } else { t::text2() })
                                    .child(take.name.clone()),
                            )
                            .child(
                                div()
                                    .id(("del", id))
                                    .invisible()
                                    .group_hover("take", |s| s.visible())
                                    .size(px(22.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(4.0))
                                    .hover(|s| s.bg(t::bg1()))
                                    .child(icon(Icon::Trash, 13.0, t::text3()))
                                    .tooltip(kit::tip("Excluir gravação", None))
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.modal = Some(Modal::ConfirmDelete(id));
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(thumb(take, if selected { t::wave_sel() } else { t::wave() }))
                    .child(div().text_size(px(t::T_SMALL)).text_color(t::text3()).child(meta))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if this.mode == Mode::Record {
                            this.leave_record_mode(cx);
                        }
                        this.open_take(id, cx);
                    })),
            );
        }

        let ai_ready = self.ai_installed();
        div()
            .w(px(t::SIDEBAR_W))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(t::bg1())
            .border_r_1()
            .border_color(t::border())
            .child(
                div()
                    .h(px(52.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(t::S2))
                    .px(px(t::S4))
                    .child(icon(Icon::AudioLines, 18.0, t::accent()))
                    .child(div().text_size(px(t::T_TITLE)).font_weight(FontWeight::SEMIBOLD).child("Voicer")),
            )
            .child(
                div().px(px(t::S3)).pb(px(t::S3)).flex_none().child(
                    button("new-rec", "Nova gravação", Some(Icon::Mic), Kind::Record, !recording_mode)
                        .w_full()
                        .tooltip(kit::tip("Gravar", Some("R")))
                        .when(!recording_mode, |b| {
                            b.on_click(cx.listener(|this, _, _, cx| this.enter_record_mode(cx)))
                        }),
                ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(t::S4))
                    .pb(px(t::S2))
                    .child(kit::label("Gravações"))
                    .child(kit::label(self.library.takes.len().to_string())),
            )
            .child(list)
            .child(
                div()
                    .flex_none()
                    .h(px(48.0))
                    .px(px(t::S3))
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_t_1()
                    .border_color(t::border())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(t::T_SMALL))
                            .text_color(t::text3())
                            .child(div().size(px(6.0)).rounded_full().bg(if ai_ready {
                                t::success()
                            } else {
                                t::text3()
                            }))
                            .child(if ai_ready { "IA pronta" } else { "IA não instalada" }),
                    )
                    .child(
                        icon_button("settings", Icon::Settings, "Configurações", Some("Ctrl ,"), true, false)
                            .on_click(cx.listener(|this, _, _, cx| this.open_settings(cx))),
                    ),
            )
    }

    pub fn render_header(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(doc) = &self.doc else { return div().into_any_element() };
        let meta = format!(
            "{} · 48 kHz · mono · {}",
            format_time(doc.audio.len() as u64, true),
            library::relative_time(doc.take.created_unix, self.now_unix)
        );
        let title: gpui::AnyElement = match &self.renaming {
            Some(text) => div()
                .id("rename")
                .key_context("TextField")
                .track_focus(&self.rename_focus)
                .h(px(30.0))
                .min_w(px(240.0))
                .px(px(t::S2))
                .flex()
                .items_center()
                .rounded(px(t::R_CONTROL))
                .bg(t::bg0())
                .border_1()
                .border_color(t::accent_ring())
                .text_size(px(t::T_TITLE))
                .font_weight(FontWeight::SEMIBOLD)
                .child(text.clone())
                .child(div().w(px(1.5)).h(px(18.0)).ml(px(1.0)).bg(t::accent()))
                .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                    let k = &e.keystroke;
                    match k.key.as_str() {
                        "enter" => this.commit_rename(window, cx),
                        "backspace" => {
                            if let Some(s) = &mut this.renaming {
                                s.pop();
                            }
                        }
                        _ => {
                            if let Some(ch) = &k.key_char
                                && !k.modifiers.control
                                && !k.modifiers.platform
                                && let Some(s) = &mut this.renaming
                                && s.chars().count() < 80
                            {
                                s.push_str(ch);
                            }
                        }
                    }
                    cx.stop_propagation();
                    cx.notify();
                }))
                .on_mouse_down_out(cx.listener(|this, _, window, cx| this.commit_rename(window, cx)))
                .into_any_element(),
            None => div()
                .id("title")
                .group("title")
                .flex()
                .items_center()
                .gap(px(t::S2))
                .cursor_pointer()
                .child(div().text_size(px(t::T_TITLE)).font_weight(FontWeight::SEMIBOLD).child(doc.take.name.clone()))
                .child(div().invisible().group_hover("title", |s| s.visible()).child(icon(
                    Icon::Pencil,
                    13.0,
                    t::text3(),
                )))
                .tooltip(kit::tip("Renomear", None))
                .on_click(cx.listener(|this, _, window, cx| this.start_rename(window, cx)))
                .into_any_element(),
        };
        div()
            .h(px(60.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .px(px(t::S6))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(title)
                    .child(div().text_size(px(t::T_SMALL)).text_color(t::text3()).font_family(t::FONT_UI).child(meta)),
            )
            .child(
                div()
                    .flex()
                    .gap(px(t::S2))
                    .child(
                        button("import", "Importar", Some(Icon::Import), Kind::Secondary, true)
                            .tooltip(kit::tip("Importar arquivo de áudio", Some("Ctrl O")))
                            .on_click(cx.listener(|this, _, _, cx| this.import(cx))),
                    )
                    .child(
                        button("export", "Exportar", Some(Icon::Export), Kind::Secondary, true)
                            .tooltip(kit::tip("Exportar WAV", Some("Ctrl E")))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.modal = Some(Modal::Export);
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }

    pub fn render_toolbar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(doc) = &self.doc else { return div().into_any_element() };
        // Below this width the voice tools show icons only (their tooltips carry the names).
        let compact = window.viewport_size().width < px(1240.0);
        let open_tool = self.tool.as_ref().map(|t| t.kind);
        let has_sel = self.selection.is_some();
        let can_undo = doc.history.can_undo();
        let can_redo = doc.history.can_redo();
        let has_clip = self.clipboard.is_some();
        let undo_tip: &'static str = doc.history.undo_label().map(|_| "Desfazer").unwrap_or("Nada para desfazer");
        let iso_busy = matches!(self.iso, Iso::Running { .. } | Iso::Installing { .. });
        let iso_label = if has_sel && !compact { "Isolar voz na seleção" } else { "Isolar voz" };

        let effects = div()
            .relative()
            .child(
                button("effects", "Efeitos", None, Kind::Ghost, true)
                    .child(icon(Icon::ChevronDown, 14.0, t::text3()))
                    .when(self.effects_open, |b| b.bg(t::bg3()))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.effects_open = !this.effects_open;
                        cx.notify();
                    })),
            )
            .when(self.effects_open, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(36.0))
                        .left_0()
                        .child(deferred(anchored().child(self.effects_menu(cx))).with_priority(1)),
                )
            });

        div()
            .h(px(48.0))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(2.0))
            .px(px(t::S4))
            .border_b_1()
            .border_color(t::border())
            .child(
                icon_button("undo", Icon::Undo, undo_tip, Some("Ctrl Z"), can_undo, false)
                    .when(can_undo, |b| b.on_click(cx.listener(|this, _, _, cx| this.undo(cx)))),
            )
            .child(
                icon_button("redo", Icon::Redo, "Refazer", Some("Ctrl ⇧ Z"), can_redo, false)
                    .when(can_redo, |b| b.on_click(cx.listener(|this, _, _, cx| this.redo(cx)))),
            )
            .child(separator())
            .child(
                icon_button("cut", Icon::Scissors, "Recortar", Some("Ctrl X"), has_sel, false)
                    .when(has_sel, |b| b.on_click(cx.listener(|this, _, _, cx| this.cut(cx)))),
            )
            .child(
                icon_button("copy", Icon::Copy, "Copiar", Some("Ctrl C"), has_sel, false)
                    .when(has_sel, |b| b.on_click(cx.listener(|this, _, _, cx| this.copy(cx)))),
            )
            .child(
                icon_button("paste", Icon::Paste, "Colar", Some("Ctrl V"), has_clip, false)
                    .when(has_clip, |b| b.on_click(cx.listener(|this, _, _, cx| this.paste(cx)))),
            )
            .child(
                icon_button("delete", Icon::Trash, "Excluir seleção", Some("Del"), has_sel, false)
                    .when(has_sel, |b| b.on_click(cx.listener(|this, _, _, cx| this.delete(cx)))),
            )
            .child(
                icon_button("trim", Icon::Crop, "Cortar para a seleção", Some("Ctrl T"), has_sel, false)
                    .when(has_sel, |b| b.on_click(cx.listener(|this, _, _, cx| this.trim(cx)))),
            )
            .child(separator())
            .child(effects)
            .child(separator())
            .child(self.tool_button(
                ToolKind::Silence,
                Icon::FoldHorizontal,
                "Silêncios",
                "Encurtar as pausas longas",
                open_tool,
                compact,
                cx,
            ))
            .child(self.tool_button(
                ToolKind::Mouth,
                Icon::Eraser,
                "Estalos",
                "Remover estalos e ruídos de boca",
                open_tool,
                compact,
                cx,
            ))
            .child(self.tool_button(
                ToolKind::Pitch,
                Icon::ArrowDownUp,
                "Tom",
                "Voz mais grave ou mais aguda",
                open_tool,
                compact,
                cx,
            ))
            .child(self.tool_button(
                ToolKind::Speed,
                Icon::Gauge,
                "Velocidade",
                "Acelerar ou desacelerar a fala",
                open_tool,
                compact,
                cx,
            ))
            .child(div().flex_1())
            .child(
                button("isolate", iso_label, Some(Icon::Sparkles), Kind::Primary, !iso_busy)
                    .when(!compact, |b| {
                        b.child(
                            div()
                                .ml(px(2.0))
                                .text_size(px(11.0))
                                .font_family(t::FONT_MONO)
                                .opacity(0.7)
                                .child("Ctrl I"),
                        )
                    })
                    .tooltip(kit::tip(
                        if has_sel {
                            "Remove ruído, música e eco da seleção, mantendo a voz"
                        } else {
                            "Remove ruído, música e eco, mantendo a voz"
                        },
                        Some("Ctrl I"),
                    ))
                    .when(!iso_busy, |b| b.on_click(cx.listener(|this, _, _, cx| this.isolate(cx)))),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn tool_button(
        &self,
        kind: ToolKind,
        ic: Icon,
        label: &'static str,
        tip: &'static str,
        open: Option<ToolKind>,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = open == Some(kind);
        let id: SharedString = format!("tool-{label}").into();
        div()
            .id(id)
            .h(px(t::CONTROL_H))
            .px(px(if compact { 8.0 } else { t::S2 + 2.0 }))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.0))
            .rounded(px(t::R_CONTROL))
            .text_size(px(t::T_BODY))
            .font_weight(gpui::FontWeight::MEDIUM)
            .cursor_pointer()
            .when(active, |d| d.bg(t::accent_muted()).text_color(t::accent()))
            .when(!active, |d| d.text_color(t::text2()).hover(|s| s.bg(t::bg3()).text_color(t::text())))
            .child(icon(ic, 16.0, if active { t::accent() } else { t::text2() }))
            .when(!compact, |d| d.child(label))
            .tooltip(kit::tip(if compact { format!("{label}: {tip}") } else { tip.to_string() }, None))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_tool(kind, cx)))
    }

    fn effects_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let scope = if self.selection.is_some() { "na seleção" } else { "no take inteiro" };
        let item = |id: &'static str, label: &'static str, f: fn(&mut VoicerApp, &mut Context<VoicerApp>)| {
            div()
                .id(id)
                .h(px(30.0))
                .px(px(t::S3))
                .flex()
                .items_center()
                .rounded(px(t::R_CONTROL - 2.0))
                .text_size(px(t::T_BODY))
                .text_color(t::text())
                .cursor_pointer()
                .hover(|s| s.bg(t::bg3()))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.effects_open = false;
                    f(this, cx);
                }))
        };
        div()
            .occlude()
            .w(px(220.0))
            .p(px(t::S1))
            .flex()
            .flex_col()
            .rounded(px(t::R_CARD))
            .bg(t::bg2())
            .border_1()
            .border_color(t::border_strong())
            .shadow_lg()
            .font_family(t::FONT_UI)
            .child(div().px(px(t::S3)).py(px(6.0)).child(kit::label(format!("Aplicar {scope}"))))
            .child(item("fx-fade-in", "Fade de entrada", |a, cx| a.fade_in(cx)))
            .child(item("fx-fade-out", "Fade de saída", |a, cx| a.fade_out(cx)))
            .child(item("fx-normalize", "Normalizar (−1 dB)", |a, cx| a.normalize(cx)))
            .child(item("fx-gain", "Ganho…", |a, cx| {
                a.modal = Some(Modal::Gain { db: 0.0 });
                cx.notify();
            }))
            .child(div().h(px(1.0)).my(px(t::S1)).bg(t::border()))
            .child(item("fx-silence", "Inserir silêncio…", |a, cx| {
                a.modal = Some(Modal::Silence { seconds: 1.0 });
                cx.notify();
            }))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.effects_open = false;
                cx.notify();
            }))
    }

    pub fn render_transport(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let playing = self.player.is_playing();
        let looping = self.player.transport.loop_on.load(Ordering::Relaxed);
        let pos = self.player.position();
        let len = self.len() as u64;
        let has_doc = self.doc.is_some();
        let sel = self.selection.clone().map(|r| {
            format!(
                "{} – {}  ({} s)",
                format_time(r.start as u64, true),
                format_time(r.end as u64, true),
                kit::num(secs((r.end - r.start) as u64), 2)
            )
        });

        let play = div()
            .id("play")
            .size(px(40.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(t::text())
            .cursor_pointer()
            .hover(|s| s.opacity(0.9))
            .active(|s| s.opacity(0.8))
            .child(icon(if playing { Icon::Pause } else { Icon::Play }, 18.0, t::bg0()))
            .tooltip(kit::tip(if playing { "Pausar" } else { "Reproduzir" }, Some("Espaço")))
            .on_click(cx.listener(|this, _, _, cx| this.play_pause(cx)));

        div()
            .h(px(64.0))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(t::S4))
            .px(px(t::S6))
            .bg(t::bg1())
            .border_t_1()
            .border_color(t::border())
            .when(!has_doc, |d| d.opacity(0.4))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(t::S1))
                    .child(
                        icon_button("start", Icon::SkipBack, "Ir para o início", Some("Home"), has_doc, false)
                            .on_click(cx.listener(|this, _, _, cx| this.seek(0, cx))),
                    )
                    .child(play)
                    .child(
                        icon_button("end", Icon::SkipForward, "Ir para o fim", Some("End"), has_doc, false).on_click(
                            cx.listener(|this, _, _, cx| {
                                let l = this.len();
                                this.seek(l, cx)
                            }),
                        ),
                    )
                    .child(
                        icon_button("loop", Icon::Repeat, "Repetir seleção", Some("L"), has_doc, looping)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_loop(cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(px(6.0))
                    .font_family(t::FONT_MONO)
                    .child(div().text_size(px(t::T_TITLE + 2.0)).text_color(t::text()).child(format_time(pos, true)))
                    .child(
                        div()
                            .text_size(px(t::T_BODY))
                            .text_color(t::text3())
                            .child(format!("/ {}", format_time(len, true))),
                    ),
            )
            .child(div().flex_1().flex().justify_center().when_some(sel, |d, s| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(t::S2))
                        .px(px(t::S3))
                        .h(px(26.0))
                        .rounded(px(t::R_CONTROL))
                        .bg(t::accent_muted())
                        .text_size(px(t::T_SMALL))
                        .text_color(t::accent())
                        .font_family(t::FONT_MONO)
                        .child(s),
                )
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(t::S1))
                    .child(icon_button("zoom-out", Icon::ZoomOut, "Diminuir zoom", Some("−"), has_doc, false).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.zoom_at(1.0 / 1.6, None);
                            cx.notify();
                        }),
                    ))
                    .child(
                        icon_button("zoom-fit", Icon::ZoomFit, "Ajustar à janela", Some("0"), has_doc, false).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.zoom_fit();
                                cx.notify();
                            }),
                        ),
                    )
                    .child(icon_button("zoom-in", Icon::ZoomIn, "Aumentar zoom", Some("+"), has_doc, false).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.zoom_at(1.6, None);
                            cx.notify();
                        }),
                    )),
            )
    }

    pub fn render_iso_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let reduce = self.settings.reduce_motion;
        let spinner = || {
            let s = icon(Icon::Loader, 16.0, t::accent());
            if reduce {
                s.into_any_element()
            } else {
                s.with_animation("spin", Animation::new(std::time::Duration::from_millis(900)).repeat(), |s, d| {
                    s.with_transformation(Transformation::rotate(percentage(d)))
                })
                .into_any_element()
            }
        };
        let shell = || {
            div()
                .flex_none()
                .min_h(px(64.0))
                .flex()
                .items_center()
                .gap(px(t::S4))
                .px(px(t::S6))
                .py(px(t::S3))
                .bg(t::bg1())
                .border_t_1()
                .border_color(t::border())
        };
        let el = match &self.iso {
            Iso::Idle => return None,
            Iso::Installing { progress, .. } => {
                let done = progress.done.load(Ordering::Relaxed);
                let total = progress.total.load(Ordering::Relaxed).max(1);
                let f = done as f32 / total as f32;
                window.request_animation_frame();
                shell()
                    .child(spinner())
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap(px(t::S2))
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .text_size(px(t::T_BODY))
                                    .child("Baixando componentes de IA…")
                                    .child(
                                        div()
                                            .text_color(t::text3())
                                            .font_family(t::FONT_MONO)
                                            .text_size(px(t::T_SMALL))
                                            .child(format!("{} / {}", kit::mb(done), kit::mb(total))),
                                    ),
                            )
                            .child(kit::progress_bar(f)),
                    )
                    .child(
                        button("cancel-dl", "Cancelar", None, Kind::Ghost, true)
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_isolation(cx))),
                    )
                    .into_any_element()
            }
            Iso::Running { started, loading, backend, region, .. } => {
                let p = self.worker.progress.load(Ordering::Relaxed) as f32 / 1000.0;
                let el = started.elapsed().as_secs_f32();
                let eta = if p > 0.02 { Some(el * (1.0 - p) / p) } else { None };
                let status = if *loading {
                    "Carregando o modelo…".to_string()
                } else {
                    format!("Isolando a voz… {}%", (p * 100.0).round() as u32)
                };
                let sub = match eta {
                    Some(e) if !*loading => format!("~{} restantes · {}", fmt_eta(e), short_backend(backend)),
                    _ => format!("{} de áudio", format_time((region.end - region.start) as u64, false)),
                };
                window.request_animation_frame();
                shell()
                    .child(spinner())
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap(px(t::S2))
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .text_size(px(t::T_BODY))
                                    .child(status)
                                    .child(div().text_color(t::text3()).text_size(px(t::T_SMALL)).child(sub)),
                            )
                            .child(kit::progress_bar(if *loading { 0.0 } else { p })),
                    )
                    .child(
                        button("cancel-iso", "Cancelar", None, Kind::Ghost, true)
                            .child(div().ml(px(2.0)).child(kit::kbd("Esc")))
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_isolation(cx))),
                    )
                    .into_any_element()
            }
            Iso::Preview { mode, keep, seconds, backend, region, .. } => {
                let sel = match mode {
                    PreviewMode::Original => 0,
                    PreviewMode::Voice => 1,
                    PreviewMode::Background => 2,
                };
                let keep = *keep;
                let info = format!(
                    "{} processados em {} s · {}",
                    format_time((region.end - region.start) as u64, false),
                    kit::num(*seconds, 1),
                    short_backend(backend)
                );
                let hit = self.hit.clone();
                shell()
                    .child(
                        div()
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
                                    .child(icon(Icon::Sparkles, 14.0, t::wave_preview()))
                                    .child("Prévia do isolamento"),
                            )
                            .child(div().text_size(px(t::T_SMALL)).text_color(t::text3()).child(info)),
                    )
                    .child(div().flex_1())
                    .child(kit::segmented(
                        "pv-mode",
                        &["Original", "Voz isolada", "Fundo"],
                        sel,
                        cx,
                        |this, i, _, cx| {
                            let m = [PreviewMode::Original, PreviewMode::Voice, PreviewMode::Background][i];
                            this.set_preview_mode(m, cx);
                        },
                    ))
                    .child(
                        div()
                            .w(px(200.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .text_size(px(t::T_SMALL))
                                    .text_color(t::text2())
                                    .child("Manter fundo")
                                    .child(
                                        div()
                                            .font_family(t::FONT_MONO)
                                            .child(format!("{}%", (keep * 100.0).round() as u32)),
                                    ),
                            )
                            .child(
                                div()
                                    .id("keep-slider")
                                    .child(kit::slider_track(keep, move |b| hit.slider(SliderKind::Keep).set(b)))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                                            this.drag = Some(crate::app::Drag::Slider(SliderKind::Keep));
                                            this.slider_to(SliderKind::Keep, e.position.x, cx);
                                        }),
                                    ),
                            ),
                    )
                    .child(button("discard", "Descartar", None, Kind::Ghost, true).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.discard_preview();
                            cx.notify();
                        },
                    )))
                    .child(
                        button("apply", "Aplicar", Some(Icon::Check), Kind::Primary, true)
                            .on_click(cx.listener(|this, _, _, cx| this.apply_preview(cx))),
                    )
                    .into_any_element()
            }
        };
        Some(el)
    }

    /// Map a mouse x to the value of the slider being dragged.
    pub fn slider_to(&mut self, kind: SliderKind, x: gpui::Pixels, cx: &mut Context<Self>) {
        let b = self.hit.slider(kind).get();
        let w: f32 = b.size.width.into();
        if w < 2.0 {
            return;
        }
        let rel: f32 = (x - b.origin.x).into();
        let v = (rel / w).clamp(0.0, 1.0);
        match kind {
            SliderKind::Keep => self.set_preview_keep((v * 100.0).round() / 100.0, cx),
            SliderKind::Gain => {
                if let Some(Modal::Gain { db }) = &mut self.modal {
                    *db = ((v * 48.0 - 24.0) * 2.0).round() / 2.0;
                }
            }
            SliderKind::Silence => {
                if let Some(Modal::Silence { seconds }) = &mut self.modal {
                    *seconds = ((0.1 + v * 9.9) * 10.0).round() / 10.0;
                }
            }
            SliderKind::MinPause | SliderKind::KeepPause | SliderKind::Pitch | SliderKind::Speed => {
                let p = &mut self.tool_params;
                let before = *p;
                match kind {
                    SliderKind::MinPause => {
                        p.silence.min_pause = snap(MIN_PAUSE.0 + v * (MIN_PAUSE.1 - MIN_PAUSE.0), 0.05)
                    }
                    SliderKind::KeepPause => {
                        p.silence.keep_pause = snap(KEEP_PAUSE.0 + v * (KEEP_PAUSE.1 - KEEP_PAUSE.0), 0.05)
                    }
                    SliderKind::Pitch => p.semitones = snap(-12.0 + v * 24.0, 0.5),
                    _ => p.speed = snap(0.5 + v * 1.5, 0.05) as f64,
                }
                if *p != before {
                    self.tool_params_changed(cx);
                }
            }
        }
        cx.notify();
    }
}

/// Slider ranges of the voice tools (seconds).
pub const MIN_PAUSE: (f32, f32) = (0.2, 2.0);
pub const KEEP_PAUSE: (f32, f32) = (0.05, 1.0);

fn snap(v: f32, step: f32) -> f32 {
    ((v / step).round() * step * 1000.0).round() / 1000.0
}

fn fmt_eta(s: f32) -> String {
    let s = s.round() as u64;
    if s < 60 { format!("{s} s") } else { format!("{}:{:02}", s / 60, s % 60) }
}

fn short_backend(b: &str) -> SharedString {
    let b = b.to_ascii_lowercase();
    if b.is_empty() {
        "".into()
    } else if b.contains("vulkan") {
        "GPU (Vulkan)".into()
    } else if b.contains("cuda") {
        "GPU (CUDA)".into()
    } else {
        "CPU".into()
    }
}
