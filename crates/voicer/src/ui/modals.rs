//! Modal dialogs: export, gain, silence, AI install, settings, confirmations.

use gpui::prelude::*;
use gpui::{AnyElement, FontWeight, MouseButton, SharedString, div, px};
use voicer_core::audio::io::WavFormat;
use voicer_core::isolation::audiocpp::Backend;
use voicer_core::isolation::components::{self, RuntimeFlavor};

use super::kit::{self, Kind, button, icon};
use crate::app::{Drag, Modal, SliderKind, VoicerApp};
use crate::assets::Icon;
use crate::theme as t;

fn card(title: impl Into<SharedString>, width: f32) -> gpui::Div {
    div()
        .occlude()
        .w(px(width))
        .max_h(gpui::relative(0.85))
        .flex()
        .flex_col()
        .gap(px(t::S4))
        .p(px(t::S6))
        .rounded(px(t::R_MODAL))
        .bg(t::bg2())
        .border_1()
        .border_color(t::border_strong())
        .shadow_lg()
        .child(div().text_size(px(t::T_HEAD - 2.0)).font_weight(FontWeight::SEMIBOLD).child(title.into()))
}

fn footer() -> gpui::Div {
    div().flex().justify_end().gap(px(t::S2)).pt(px(t::S2))
}

fn body(s: impl Into<SharedString>) -> gpui::Div {
    div().flex_1().min_w(px(0.0)).text_size(px(t::T_BODY)).text_color(t::text2()).line_height(px(20.0)).child(s.into())
}

impl VoicerApp {
    fn close_modal(&mut self, cx: &mut Context<Self>) {
        self.modal = None;
        cx.notify();
    }

    pub fn render_modal(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let modal = self.modal.as_ref()?;
        let cancel = |cx: &mut Context<Self>| {
            button("m-cancel", "Cancelar", None, Kind::Ghost, true)
                .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx)))
        };
        let scope = if self.selection.is_some() { "à seleção" } else { "ao take inteiro" };
        let hit = self.hit.clone();
        let content: AnyElement = match modal {
            Modal::Export => {
                let f = self.settings.export_format;
                let idx = match f {
                    WavFormat::Pcm16 => 0,
                    WavFormat::Pcm24 => 1,
                    WavFormat::Float32 => 2,
                };
                card("Exportar WAV", 420.0)
                    .child(body("Escolha a resolução. O arquivo sai em 48 kHz, mono."))
                    .child(kit::segmented("fmt", &["16 bits", "24 bits", "32 bits float"], idx, cx, |this, i, _, cx| {
                        this.settings.export_format = [WavFormat::Pcm16, WavFormat::Pcm24, WavFormat::Float32][i];
                        cx.notify();
                    }))
                    .child(div().text_size(px(t::T_SMALL)).text_color(t::text3()).child(match f {
                        WavFormat::Pcm16 => "Compatível com tudo. Ideal para publicar.",
                        WavFormat::Pcm24 => "Padrão de estúdio. Boa margem para editar depois.",
                        WavFormat::Float32 => "Sem perdas. Arquivos maiores.",
                    }))
                    .child(footer().child(cancel(cx)).child(
                        button("m-export", "Escolher local…", Some(Icon::FolderOpen), Kind::Primary, true).on_click(cx.listener(|this, _, _, cx| {
                            let f = this.settings.export_format;
                            this.modal = None;
                            this.export(f, cx);
                        })),
                    ))
                    .into_any_element()
            }
            Modal::Gain { db } => {
                let v = (*db + 24.0) / 48.0;
                card("Ganho", 400.0)
                    .child(body(format!("Aplica {scope}. Picos acima de 0 dB são limitados.")))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(t::S2))
                            .child(div().flex().justify_between().text_size(px(t::T_BODY))
                                .child("Ganho")
                                .child(div().font_family(t::FONT_MONO).child(format!("{}{} dB", if *db > 0.0 { "+" } else { "" }, kit::num(*db as f64, 1)))))
                            .child(div().id("gain-slider").child(kit::slider_track(v, move |b| hit.slider.set(b)))
                                .on_mouse_down(MouseButton::Left, cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                                    this.drag = Some(Drag::Slider(SliderKind::Gain));
                                    this.slider_to(SliderKind::Gain, e.position.x, cx);
                                }))),
                    )
                    .child(footer().child(cancel(cx)).child(button("m-apply", "Aplicar", None, Kind::Primary, true).on_click(cx.listener(|this, _, _, cx| {
                        if let Some(Modal::Gain { db }) = this.modal.take() {
                            this.gain(db, cx);
                        }
                    }))))
                    .into_any_element()
            }
            Modal::Silence { seconds } => {
                let v = (*seconds - 0.1) / 9.9;
                card("Inserir silêncio", 400.0)
                    .child(body("Insere silêncio na posição do cursor (ou no início da seleção)."))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(t::S2))
                            .child(div().flex().justify_between().text_size(px(t::T_BODY))
                                .child("Duração")
                                .child(div().font_family(t::FONT_MONO).child(format!("{} s", kit::num(*seconds as f64, 1)))))
                            .child(div().id("sil-slider").child(kit::slider_track(v, move |b| hit.slider.set(b)))
                                .on_mouse_down(MouseButton::Left, cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                                    this.drag = Some(Drag::Slider(SliderKind::Silence));
                                    this.slider_to(SliderKind::Silence, e.position.x, cx);
                                }))),
                    )
                    .child(footer().child(cancel(cx)).child(button("m-insert", "Inserir", None, Kind::Primary, true).on_click(cx.listener(|this, _, _, cx| {
                        if let Some(Modal::Silence { seconds }) = this.modal.take() {
                            this.insert_silence(seconds, cx);
                        }
                    }))))
                    .into_any_element()
            }
            Modal::InstallAi { region } => {
                let region = region.clone();
                let rt = self.settings.runtime.component();
                let row = |name: &'static str, size: u64| {
                    div()
                        .flex()
                        .justify_between()
                        .py(px(t::S2))
                        .border_b_1()
                        .border_color(t::border())
                        .text_size(px(t::T_BODY))
                        .child(name)
                        .child(div().font_family(t::FONT_MONO).text_color(t::text2()).child(kit::mb(size)))
                };
                let need_rt = !self.paths.runtime_installed(self.settings.runtime);
                let need_model = !self.paths.model_installed();
                let total = if need_rt { rt.size } else { 0 } + if need_model { components::MODEL_OFFLINE.size } else { 0 };
                card("Isolar voz com IA", 460.0)
                    .child(div().flex().items_start().gap(px(t::S3)).child(icon(Icon::Sparkles, 20.0, t::accent())).child(body(
                        "O Voicer usa o Voice Isolator da Inworld para separar a voz de ruído, música e eco. \
                         Tudo roda no seu computador: o áudio nunca sai daqui.",
                    )))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(kit::label("Será baixado uma única vez"))
                            .when(need_rt, |d| d.child(row(rt.label, rt.size)))
                            .when(need_model, |d| d.child(row(components::MODEL_OFFLINE.label, components::MODEL_OFFLINE.size)))
                            .child(div().flex().justify_between().pt(px(t::S2)).text_size(px(t::T_BODY)).font_weight(FontWeight::MEDIUM)
                                .child("Total")
                                .child(div().font_family(t::FONT_MONO).child(kit::mb(total)))),
                    )
                    .child(div().text_size(px(t::T_SMALL)).text_color(t::text3()).child(
                        "Modelo e código: Apache-2.0 (Inworld AI, audio.cpp). Troque entre GPU e CPU nas Configurações.",
                    ))
                    .child(footer().child(cancel(cx)).child(
                        button("m-install", "Baixar e isolar", Some(Icon::Download), Kind::Primary, true)
                            .on_click(cx.listener(move |this, _, _, cx| this.install_ai(region.clone(), cx))),
                    ))
                    .into_any_element()
            }
            Modal::ConfirmDelete(id) => {
                let id = *id;
                let name = self.library.get(id).map(|t| t.name.clone()).unwrap_or_default();
                card(format!("Excluir “{name}”?"), 420.0)
                    .child(body("O arquivo será apagado do disco. Isso não pode ser desfeito."))
                    .child(footer().child(cancel(cx)).child(
                        button("m-del", "Excluir", Some(Icon::Trash), Kind::Secondary, true)
                            .text_color(t::warn())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.modal = None;
                                this.delete_take(id, cx);
                            })),
                    ))
                    .into_any_element()
            }
            Modal::ConfirmBigEdit(_) => card("Esta edição não poderá ser desfeita", 440.0)
                .child(body(
                    "Ela é grande demais para caber no histórico de desfazer (256 MB). Se continuar, o histórico atual também será limpo.",
                ))
                .child(footer().child(cancel(cx)).child(button("m-go", "Continuar", None, Kind::Primary, true).on_click(cx.listener(|this, _, _, cx| {
                    if let Some(Modal::ConfirmBigEdit(s)) = this.modal.take() {
                        this.apply_splice(s, cx);
                    }
                }))))
                .into_any_element(),
            Modal::Settings => self.render_settings(cx),
        };
        Some(
            div()
                .id("scrim")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(t::scrim())
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_modal(cx)))
                .child(content)
                .into_any_element(),
        )
    }

    fn render_settings(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let device_list = |id: &'static str,
                           devices: &[crate::engine::DeviceInfo],
                           current: Option<String>,
                           input: bool,
                           cx: &mut Context<Self>| {
            let mut col = div().id(id).flex().flex_col().flex_none().gap(px(2.0)).max_h(px(132.0)).overflow_y_scroll();
            let mut rows: Vec<(Option<String>, String)> = vec![(None, "Padrão do sistema".into())];
            rows.extend(devices.iter().map(|d| (Some(d.id.clone()), d.name.clone())));
            for (i, (dev_id, name)) in rows.into_iter().enumerate() {
                let sel = dev_id == current;
                col = col.child(
                    div()
                        .id((id, i))
                        .h(px(30.0))
                        .px(px(t::S3))
                        .flex()
                        .items_center()
                        .gap(px(t::S2))
                        .rounded(px(t::R_CONTROL))
                        .cursor_pointer()
                        .text_size(px(t::T_BODY))
                        .when(sel, |d| d.bg(t::bg3()))
                        .when(!sel, |d| d.text_color(t::text2()).hover(|s| s.bg(t::bg1())))
                        .child(div().w(px(16.0)).when(sel, |d| d.child(icon(Icon::Check, 14.0, t::accent()))))
                        .child(div().overflow_hidden().whitespace_nowrap().text_ellipsis().child(name))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if input {
                                this.set_input_device(dev_id.clone(), cx)
                            } else {
                                this.set_output_device(dev_id.clone(), cx)
                            }
                        })),
                );
            }
            col
        };
        let (ins, outs) = self.devices.clone();
        let loading = ins.is_empty() && outs.is_empty();
        let rt_idx = match self.settings.runtime {
            RuntimeFlavor::Vulkan => 0,
            RuntimeFlavor::Cpu => 1,
        };
        let reduce = self.settings.reduce_motion;
        let installed = self.ai_installed();
        let data_dir = self.library.dir().display().to_string();
        card("Configurações", 520.0)
            .child(
                div()
                    .id("settings-body")
                    .flex_1()
                    .min_h(px(0.0))
                    .pr(px(t::S2))
                    .flex()
                    .flex_col()
                    .gap(px(t::S6))
                    .overflow_y_scroll()
                    .child(div().flex().flex_col().gap(px(t::S2)).child(kit::label("Microfone")).child(if loading {
                        body("Procurando dispositivos…").into_any_element()
                    } else {
                        device_list("in-dev", &ins, self.settings.input_device.clone(), true, cx).into_any_element()
                    }))
                    .child(div().flex().flex_col().gap(px(t::S2)).child(kit::label("Saída")).child(if loading {
                        body("Procurando dispositivos…").into_any_element()
                    } else {
                        device_list("out-dev", &outs, self.settings.output_device.clone(), false, cx).into_any_element()
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(t::S2))
                            .child(kit::label("Motor de IA"))
                            .child(kit::segmented("rt", &["GPU (Vulkan)", "CPU"], rt_idx, cx, |this, i, _, cx| {
                                this.settings.runtime = [RuntimeFlavor::Vulkan, RuntimeFlavor::Cpu][i];
                                this.settings.backend = [Backend::Best, Backend::Cpu][i];
                                this.save_settings();
                                cx.notify();
                            }))
                            .child(
                                div().text_size(px(t::T_SMALL)).text_color(t::text3()).child(
                                    "A GPU é muito mais rápida. Use CPU se a placa de vídeo não for compatível.",
                                ),
                            )
                            .when(installed, |d| {
                                d.child(
                                    div().pt(px(t::S1)).child(
                                        button(
                                            "rm-ai",
                                            "Remover componentes de IA",
                                            Some(Icon::Trash),
                                            Kind::Ghost,
                                            true,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| this.remove_ai_components(cx))),
                                    ),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("reduce")
                            .flex()
                            .items_center()
                            .justify_between()
                            .cursor_pointer()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(div().text_size(px(t::T_BODY)).child("Reduzir movimento"))
                                    .child(
                                        div()
                                            .text_size(px(t::T_SMALL))
                                            .text_color(t::text3())
                                            .child("Desliga animações decorativas."),
                                    ),
                            )
                            .child(div().flex_none().child(toggle(reduce)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.settings.reduce_motion = !this.settings.reduce_motion;
                                this.save_settings();
                                cx.notify();
                            })),
                    )
                    .child(
                        div().flex().flex_col().gap(px(t::S1)).child(kit::label("Armazenamento")).child(
                            div()
                                .font_family(t::FONT_MONO)
                                .text_size(px(t::T_SMALL))
                                .text_color(t::text2())
                                .child(data_dir),
                        ),
                    ),
            )
            .child(
                footer().child(
                    button("m-close", "Fechar", None, Kind::Secondary, true)
                        .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                ),
            )
            .into_any_element()
    }
}

fn toggle(on: bool) -> gpui::Div {
    div()
        .w(px(36.0))
        .h(px(20.0))
        .flex_none()
        .rounded_full()
        .p(px(2.0))
        .flex()
        .when(on, |d| d.bg(t::accent()).justify_end())
        .when(!on, |d| d.bg(t::bg3()).justify_start())
        .child(div().size(px(16.0)).rounded_full().bg(if on { t::on_accent() } else { t::text2() }))
}
