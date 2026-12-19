//! Root layout and action wiring.

pub mod kit;
mod modals;
mod panels;
mod record;
mod tools;
mod wave;

use gpui::prelude::*;
use gpui::{ExternalPaths, FontWeight, MouseButton, Window, div, px};

use self::kit::{Kind, button, icon};
use crate::app::{Iso, Modal, Mode, ToastKind, VoicerApp};
use crate::assets::Icon;
use crate::theme as t;
use crate::*;

impl VoicerApp {
    fn render_empty(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(t::S4))
            .child(
                div()
                    .size(px(64.0))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(t::bg2())
                    .border_1()
                    .border_color(t::border())
                    .child(icon(Icon::Mic, 26.0, t::text2())),
            )
            .child(div().text_size(px(t::T_HEAD)).font_weight(FontWeight::SEMIBOLD).child("Nenhuma gravação ainda"))
            .child(div().max_w(px(380.0)).text_center().text_color(t::text2()).line_height(px(20.0)).child(
                "Grave sua voz ou arraste um arquivo de áudio para cá. Depois, recorte, ajuste e isole a voz com IA.",
            ))
            .child(
                div()
                    .flex()
                    .gap(px(t::S2))
                    .pt(px(t::S2))
                    .child(
                        button("e-rec", "Gravar", Some(Icon::Mic), Kind::Record, true)
                            .child(kit::kbd("R"))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_record(cx))),
                    )
                    .child(
                        button("e-imp", "Importar arquivo", Some(Icon::Import), Kind::Secondary, true)
                            .on_click(cx.listener(|this, _, _, cx| this.import(cx))),
                    ),
            )
            .child(
                div().pt(px(t::S2)).text_size(px(t::T_SMALL)).text_color(t::text3()).child("WAV, MP3, FLAC, OGG, M4A"),
            )
    }

    fn render_record_header(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let recording = self.recorder.as_ref().map(|r| r.is_recording()).unwrap_or(false);
        div()
            .h(px(60.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .px(px(t::S6))
            .border_b_1()
            .border_color(t::border())
            .child(div().text_size(px(t::T_TITLE)).font_weight(FontWeight::SEMIBOLD).child("Nova gravação"))
            .child(
                button("rec-back", "Voltar", None, Kind::Ghost, !recording)
                    .child(kit::kbd("Esc"))
                    .when(!recording, |b| b.on_click(cx.listener(|this, _, _, cx| this.leave_record_mode(cx)))),
            )
    }

    fn render_toasts(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let visible: Vec<_> = self.toasts.iter().rev().take(voicer_core::limits::TOAST_VISIBLE).collect();
        div().absolute().bottom(px(80.0)).right(px(t::S6)).flex().flex_col_reverse().gap(px(t::S2)).children(
            visible.into_iter().map(|toast| {
                let id = toast.id;
                let (ic, color) = match toast.kind {
                    ToastKind::Info => (Icon::Info, t::text2()),
                    ToastKind::Success => (Icon::Check, t::success()),
                    ToastKind::Error => (Icon::Info, t::warn()),
                };
                div()
                    .id(("toast", id))
                    .occlude()
                    .w(px(360.0))
                    .flex()
                    .items_start()
                    .gap(px(t::S3))
                    .p(px(t::S3))
                    .rounded(px(t::R_CARD))
                    .bg(t::bg3())
                    .border_1()
                    .border_color(t::border_strong())
                    .shadow_lg()
                    .child(div().pt(px(2.0)).child(icon(ic, 16.0, color)))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(t::T_BODY))
                            .line_height(px(19.0))
                            .child(toast.text.clone()),
                    )
                    .child(
                        div()
                            .id(("toast-x", id))
                            .cursor_pointer()
                            .rounded(px(4.0))
                            .hover(|s| s.bg(t::bg2()))
                            .child(icon(Icon::X, 14.0, t::text3()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.dismiss_toast(id);
                                cx.notify();
                            })),
                    )
            }),
        )
    }

    fn on_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some() {
            self.modal = None;
        } else if self.effects_open {
            self.effects_open = false;
        } else if self.renaming.is_some() {
            self.renaming = None;
            window.focus(&self.focus, cx);
        } else if matches!(self.iso, Iso::Running { .. } | Iso::Installing { .. }) {
            self.cancel_isolation(cx);
        } else if self.tool.as_ref().is_some_and(|t| t.busy.as_ref().is_some_and(|b| b.applying)) {
            self.cancel_tool_job(cx);
        } else if self.tool.is_some() || matches!(self.iso, Iso::Preview { .. }) {
            self.discard_preview();
        } else if self.mode == Mode::Record {
            self.leave_record_mode(cx);
        } else {
            self.selection = None;
            self.sync_loop();
        }
        cx.notify();
    }
}

impl Render for VoicerApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.player.pump();
        if self.player.is_playing() {
            window.request_animation_frame();
        }

        let main: gpui::AnyElement = match (self.mode, self.doc.is_some()) {
            (Mode::Record, _) => div()
                .flex_1()
                .flex()
                .flex_col()
                .min_w(px(0.0))
                .child(self.render_record_header(cx))
                .child(self.render_record(window, cx))
                .into_any_element(),
            (Mode::Edit, true) => {
                let iso = match self.render_iso_panel(window, cx) {
                    Some(p) => Some(p),
                    None => self.render_tool_panel(window, cx),
                };
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .min_w(px(0.0))
                    .child(self.render_header(cx))
                    .child(self.render_toolbar(window, cx))
                    .child(self.render_editor(window, cx))
                    .children(iso)
                    .child(self.render_transport(cx))
                    .into_any_element()
            }
            (Mode::Edit, false) => div().flex_1().flex().flex_col().child(self.render_empty(cx)).into_any_element(),
        };
        let modal = self.render_modal(cx);

        div()
            .id("root")
            .key_context("Voicer")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .bg(t::bg0())
            .font_family(t::FONT_UI)
            .text_size(px(t::T_BODY))
            .text_color(t::text())
            .on_action(cx.listener(|this, _: &PlayPause, _, cx| {
                if this.mode == Mode::Edit {
                    this.play_pause(cx)
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleRecord, _, cx| {
                if this.modal.is_none() {
                    this.toggle_record(cx)
                }
            }))
            .on_action(cx.listener(|this, _: &Undo, _, cx| this.undo(cx)))
            .on_action(cx.listener(|this, _: &Redo, _, cx| this.redo(cx)))
            .on_action(cx.listener(|this, _: &Cut, _, cx| this.cut(cx)))
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.copy(cx)))
            .on_action(cx.listener(|this, _: &Paste, _, cx| this.paste(cx)))
            .on_action(cx.listener(|this, _: &Delete, _, cx| {
                if this.selection.is_some() {
                    this.delete(cx)
                }
            }))
            .on_action(cx.listener(|this, _: &TrimToSelection, _, cx| this.trim(cx)))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                let l = this.len();
                this.set_selection(0, l);
                this.tool_follow_selection(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Escape, window, cx| this.on_escape(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleLoop, _, cx| this.toggle_loop(cx)))
            .on_action(cx.listener(|this, _: &IsolateVoice, _, cx| this.isolate(cx)))
            .on_action(cx.listener(|this, _: &Export, _, cx| {
                if this.doc.is_some() {
                    this.modal = Some(Modal::Export);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &Import, _, cx| this.import(cx)))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| {
                this.zoom_at(1.6, None);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| {
                this.zoom_at(1.0 / 1.6, None);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ZoomFit, _, cx| {
                this.zoom_fit();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &GoStart, _, cx| this.seek(0, cx)))
            .on_action(cx.listener(|this, _: &GoEnd, _, cx| {
                let l = this.len();
                this.seek(l, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, _, cx| this.open_settings(cx)))
            .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                if this.drag.is_some() {
                    if e.pressed_button == Some(MouseButton::Left) {
                        this.drag_move(e.position, cx);
                    } else {
                        this.drag_end(cx);
                    }
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| this.drag_end(cx)))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.drag_over = false;
                if this.mode == Mode::Record && this.recorder.as_ref().map(|r| r.is_recording()).unwrap_or(false) {
                    return;
                }
                this.import_paths(paths.paths().to_vec(), cx);
            }))
            .drag_over::<ExternalPaths>(|s, _, _, _| s.bg(t::bg1()))
            .child(self.render_sidebar(cx))
            .child(main)
            .child(self.render_toasts(cx))
            .children(modal)
    }
}
