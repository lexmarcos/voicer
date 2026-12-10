//! Record mode: device, big timecode, live waveform, meter and the record button.

use std::sync::atomic::Ordering;

use gpui::prelude::*;
use gpui::{Animation, AnimationExt, Bounds, FontWeight, Window, canvas, div, fill, point, px, size};
use voicer_core::audio::format_time;
use voicer_core::audio::meter::{self, db_to_unit};

use super::kit::{self, Kind, button, icon};
use crate::app::VoicerApp;
use crate::assets::Icon;
use crate::theme as t;

impl VoicerApp {
    pub fn render_record(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.request_animation_frame(); // meters and live waveform move every frame
        let reduce = self.settings.reduce_motion;

        if let Some(err) = &self.record_error {
            return div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(t::S4))
                .child(icon(Icon::Mic, 32.0, t::text3()))
                .child(
                    div()
                        .text_size(px(t::T_TITLE))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Não foi possível abrir o microfone"),
                )
                .child(div().max_w(px(420.0)).text_center().text_color(t::text2()).child(err.clone()))
                .child(
                    div()
                        .flex()
                        .gap(px(t::S2))
                        .child(button("rec-retry", "Tentar de novo", None, Kind::Secondary, true).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.recorder = None;
                                this.mode = crate::app::Mode::Edit;
                                this.enter_record_mode(cx);
                            }),
                        ))
                        .child(
                            button("rec-settings", "Escolher dispositivo", Some(Icon::Settings), Kind::Ghost, true)
                                .on_click(cx.listener(|this, _, _, cx| this.open_settings(cx))),
                        ),
                )
                .into_any_element();
        }

        let Some(rec) = &self.recorder else { return div().flex_1().into_any_element() };
        let recording = rec.is_recording();
        let st = &rec.status;
        let peak = f32::from_bits(st.peak.load(Ordering::Relaxed));
        let rms = f32::from_bits(st.rms.load(Ordering::Relaxed));
        let clipped = st.clipped.load(Ordering::Relaxed);
        let peak_db = meter::to_dbfs(peak);
        let hold = self.peak_hold.update(peak_db, 1.0 / 60.0);
        let samples = rec.recorded_samples();
        let device = rec.device_name.clone();

        let mut cols = Vec::new();
        rec.live.lock().last(600, &mut cols);
        let live = canvas(
            |_, _, _| (),
            move |b: Bounds<gpui::Pixels>, _, window, _| {
                let (x0, y0): (f32, f32) = (b.origin.x.into(), b.origin.y.into());
                let (w, h): (f32, f32) = (b.size.width.into(), b.size.height.into());
                let mid = y0 + h / 2.0;
                window.paint_quad(fill(Bounds::new(point(px(x0), px(mid)), size(px(w), px(1.0))), t::border()));
                let n = cols.len().max(1);
                let cw = w / n as f32;
                let color = if recording { t::record() } else { t::wave() };
                for (i, (mn, mx)) in cols.iter().enumerate() {
                    let top = mid - mx.max(0.0) * (h / 2.0 - 4.0);
                    let bot = mid - mn.min(0.0) * (h / 2.0 - 4.0);
                    if bot - top < 0.5 {
                        continue;
                    }
                    window.paint_quad(fill(
                        Bounds::new(point(px(x0 + i as f32 * cw), px(top)), size(px(cw.max(1.0)), px(bot - top))),
                        color,
                    ));
                }
            },
        )
        .w_full()
        .h(px(180.0));

        let dot = div().size(px(28.0)).rounded_full().bg(t::record());
        let button_inner = if recording {
            div().size(px(26.0)).rounded(px(6.0)).bg(t::text()).into_any_element()
        } else if reduce {
            dot.into_any_element()
        } else {
            dot.with_animation(
                "breathe",
                Animation::new(std::time::Duration::from_millis(1600))
                    .repeat()
                    .with_easing(gpui::pulsating_between(0.75, 1.0)),
                |d, v| d.opacity(v),
            )
            .into_any_element()
        };
        let big_button = div()
            .id("rec-button")
            .size(px(72.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .border_2()
            .border_color(t::record())
            .when(recording, |d| d.bg(t::record()))
            .when(!recording, |d| d.bg(t::record_muted()))
            .cursor_pointer()
            .hover(|s| s.opacity(0.9))
            .active(|s| s.opacity(0.8))
            .child(button_inner)
            .tooltip(kit::tip(if recording { "Parar e salvar" } else { "Começar a gravar" }, Some("R")))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_record(cx)));

        let scale = div()
            .w_full()
            .relative()
            .h(px(14.0))
            .font_family(t::FONT_MONO)
            .text_size(px(10.0))
            .text_color(t::text3())
            .children([-48.0f32, -36.0, -24.0, -12.0, -6.0, 0.0].into_iter().map(|db| {
                div()
                    .absolute()
                    .left(gpui::relative(db_to_unit(db)))
                    .ml(px(if db == 0.0 { -10.0 } else { -6.0 }))
                    .child(format!("{}", db as i32))
            }));

        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(t::S6))
            .px(px(t::S8 * 2.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(t::S2))
                    .text_color(t::text2())
                    .text_size(px(t::T_BODY))
                    .child(icon(Icon::Mic, 14.0, t::text3()))
                    .child(device)
                    .child(
                        div()
                            .id("change-dev")
                            .text_color(t::accent())
                            .cursor_pointer()
                            .hover(|s| s.text_color(t::accent_hover()))
                            .child("Trocar")
                            .on_click(cx.listener(|this, _, _, cx| this.open_settings(cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(t::S1))
                    .child(
                        div()
                            .font_family(t::FONT_MONO)
                            .text_size(px(48.0))
                            .text_color(if recording { t::text() } else { t::text3() })
                            .child(format_time(samples, true)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(t::T_SMALL))
                            .text_color(if recording { t::record() } else { t::text3() })
                            .when(recording, |d| d.child(div().size(px(6.0)).rounded_full().bg(t::record())))
                            .child(if recording { "Gravando" } else { "Pronto para gravar" }),
                    ),
            )
            .child(div().w_full().max_w(px(880.0)).child(live))
            .child(
                div()
                    .w_full()
                    .max_w(px(560.0))
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(t::S3))
                            .child(div().flex_1().child(kit::meter(
                                db_to_unit(meter::to_dbfs(rms)),
                                db_to_unit(peak_db),
                                db_to_unit(hold),
                                10.0,
                            )))
                            .child(
                                div()
                                    .id("clip")
                                    .px(px(6.0))
                                    .h(px(18.0))
                                    .flex()
                                    .items_center()
                                    .rounded(px(4.0))
                                    .font_family(t::FONT_MONO)
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .when(clipped, |d| d.bg(t::warn()).text_color(t::bg0()))
                                    .when(!clipped, |d| d.bg(t::bg2()).text_color(t::text3()))
                                    .child("CLIP")
                                    .tooltip(kit::tip(
                                        if clipped {
                                            "O sinal saturou. Clique para limpar."
                                        } else {
                                            "Acende se o sinal saturar"
                                        },
                                        None,
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(r) = &this.recorder {
                                            r.status.clipped.store(false, Ordering::Relaxed);
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(div().pr(px(46.0)).child(scale)),
            )
            .child(big_button)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(t::S2))
                    .text_size(px(t::T_SMALL))
                    .text_color(t::text3())
                    .child(kit::kbd("R"))
                    .child(if recording { "para parar e salvar" } else { "para gravar" })
                    .when(!recording, |d| d.child(div().w(px(t::S2))).child(kit::kbd("Esc")).child("para voltar")),
            )
            .into_any_element()
    }
}
