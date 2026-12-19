//! Small component kit. Every control is built from the theme tokens; nothing here knows about
//! the app's state except through the closures callers attach.

use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyView, App, Bounds, Div, ElementId, FontWeight, Hsla, Pixels, SharedString, Stateful, Svg, Window, canvas, div,
    px, relative, svg,
};

use crate::assets::Icon;
use crate::theme as t;

pub fn icon(i: Icon, size: f32, color: Hsla) -> Svg {
    svg().path(i.path()).size(px(size)).flex_none().text_color(color)
}

/// Tooltip body: label plus an optional shortcut.
pub struct Tip {
    label: SharedString,
    kbd: Option<SharedString>,
}

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .font_family(t::FONT_UI)
            .flex()
            .items_center()
            .gap(px(t::S2))
            .px(px(t::S2))
            .py(px(t::S1 + 1.0))
            .rounded(px(t::R_CONTROL))
            .bg(t::bg3())
            .border_1()
            .border_color(t::border_strong())
            .shadow_md()
            .text_size(px(t::T_SMALL))
            .text_color(t::text())
            .child(self.label.clone())
            .when_some(self.kbd.clone(), |d, k| d.child(kbd(k)))
    }
}

pub fn tip(
    label: impl Into<SharedString>,
    shortcut: Option<&'static str>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let label: SharedString = label.into();
    move |_, cx| cx.new(|_| Tip { label: label.clone(), kbd: shortcut.map(SharedString::from) }).into()
}

pub fn kbd(k: impl Into<SharedString>) -> Div {
    div()
        .font_family(t::FONT_MONO)
        .text_size(px(11.0))
        .text_color(t::text2())
        .px(px(5.0))
        .py(px(1.0))
        .rounded(px(4.0))
        .bg(t::bg1())
        .border_1()
        .border_color(t::border())
        .child(k.into())
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Primary,
    Secondary,
    Ghost,
    /// Recording controls only.
    Record,
}

/// A text button (optionally with a leading icon). Attach `.on_click` at the call site; a
/// disabled button gets no handler and is dimmed.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    ic: Option<Icon>,
    kind: Kind,
    enabled: bool,
) -> Stateful<Div> {
    let (bg, fg, hover, bc) = match kind {
        Kind::Primary => (t::accent(), t::on_accent(), t::accent_hover(), t::accent()),
        Kind::Secondary => (t::bg2(), t::text(), t::bg3(), t::border()),
        Kind::Ghost => (gpui::transparent_black(), t::text2(), t::bg2(), gpui::transparent_black()),
        Kind::Record => (t::bg2(), t::text(), t::bg3(), t::border()),
    };
    let icon_color = match kind {
        Kind::Record => t::record(),
        Kind::Primary => t::on_accent(),
        _ => t::text2(),
    };
    div()
        .id(id)
        .h(px(t::CONTROL_H))
        .px(px(t::S3))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(t::S2))
        .rounded(px(t::R_CONTROL))
        .bg(bg)
        .border_1()
        .border_color(bc)
        .text_color(fg)
        .text_size(px(t::T_BODY))
        .font_weight(if kind == Kind::Primary { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
        .when_some(ic, |d, i| d.child(icon(i, 16.0, icon_color)))
        .child(label.into())
        .when(enabled, |d| d.cursor_pointer().hover(move |s| s.bg(hover)).active(|s| s.opacity(0.85)))
        .when(!enabled, |d| d.opacity(0.4))
}

/// 32 × 32 icon button. Always has a tooltip, since the icon alone is not a label.
pub fn icon_button(
    id: impl Into<ElementId>,
    i: Icon,
    label: &'static str,
    shortcut: Option<&'static str>,
    enabled: bool,
    active: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(t::CONTROL_H))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(t::R_CONTROL))
        .when(active, |d| d.bg(t::accent_muted()))
        .child(icon(i, 16.0, if active { t::accent() } else { t::text2() }))
        .tooltip(tip(label, shortcut))
        .when(enabled, |d| d.cursor_pointer().hover(|s| s.bg(t::bg3())).active(|s| s.opacity(0.8)))
        .when(!enabled, |d| d.opacity(0.35))
}

pub fn separator() -> Div {
    div().w(px(1.0)).h(px(20.0)).mx(px(t::S1)).bg(t::border())
}

/// Segmented control. `on_select` gets the index.
pub fn segmented<V: 'static>(
    id: &'static str,
    options: &[&'static str],
    selected: usize,
    cx: &mut Context<V>,
    on_select: impl Fn(&mut V, usize, &mut Window, &mut Context<V>) + 'static,
) -> Div {
    let on_select = Rc::new(on_select);
    let mut row = div()
        .flex()
        .flex_none()
        .p(px(2.0))
        .gap(px(2.0))
        .rounded(px(t::R_CONTROL))
        .bg(t::bg0())
        .border_1()
        .border_color(t::border());
    for (i, label) in options.iter().enumerate() {
        let f = on_select.clone();
        let sel = i == selected;
        row = row.child(
            div()
                .id((id, i))
                .h(px(26.0))
                .px(px(t::S3))
                .flex()
                .items_center()
                .rounded(px(t::R_CONTROL - 2.0))
                .text_size(px(t::T_SMALL))
                .font_weight(FontWeight::MEDIUM)
                .when(sel, |d| d.bg(t::bg3()).text_color(t::text()))
                .when(!sel, |d| d.text_color(t::text2()).cursor_pointer().hover(|s| s.text_color(t::text())))
                .child(*label)
                .on_click(cx.listener(move |this, _, w, cx| f(this, i, w, cx))),
        );
    }
    row
}

/// Captures an element's bounds during prepaint into `cell` (for mouse → value mapping).
pub fn bounds_probe(cell: impl Fn(Bounds<Pixels>) + 'static) -> impl IntoElement {
    canvas(move |b, _, _| cell(b), |_, _, _, _| {}).absolute().top_0().left_0().size_full()
}

/// Horizontal slider track (value 0..1). Dragging is handled by the app's root mouse handlers;
/// this only draws and reports its bounds.
pub fn slider_track(value: f32, probe: impl Fn(Bounds<Pixels>) + 'static) -> Div {
    let v = value.clamp(0.0, 1.0);
    div()
        .relative()
        .h(px(20.0))
        .w_full()
        .flex()
        .items_center()
        .cursor_pointer()
        .child(bounds_probe(probe))
        .child(
            div()
                .relative()
                .w_full()
                .h(px(4.0))
                .rounded(px(2.0))
                .bg(t::bg3())
                .child(div().absolute().left_0().top_0().h_full().w(relative(v)).rounded(px(2.0)).bg(t::accent())),
        )
        .child(
            div()
                .absolute()
                .left(relative(v))
                .ml(px(-7.0))
                .size(px(14.0))
                .rounded_full()
                .bg(t::text())
                .border_2()
                .border_color(t::accent())
                .shadow_sm(),
        )
}

/// Level meter, horizontal. `rms_unit` and `peak_unit` are 0..1 (already dB-mapped).
pub fn meter(rms_unit: f32, peak_unit: f32, hold_unit: f32, height: f32) -> Div {
    use voicer_core::audio::meter::db_to_unit;
    let color = |u: f32| {
        if u > db_to_unit(-3.0) {
            t::warn()
        } else if u > db_to_unit(-12.0) {
            t::text2()
        } else {
            t::accent()
        }
    };
    div()
        .relative()
        .w_full()
        .h(px(height))
        .rounded(px(3.0))
        .bg(t::bg0())
        .border_1()
        .border_color(t::border())
        .overflow_hidden()
        // peak (thin, translucent) behind RMS (solid)
        .child(
            div()
                .absolute()
                .left_0()
                .top_0()
                .h_full()
                .w(relative(peak_unit.clamp(0.0, 1.0)))
                .bg(color(peak_unit))
                .opacity(0.35),
        )
        .child(div().absolute().left_0().top_0().h_full().w(relative(rms_unit.clamp(0.0, 1.0))).bg(color(rms_unit)))
        .when(hold_unit > 0.01, |d| {
            d.child(
                div().absolute().top_0().h_full().w(px(2.0)).left(relative(hold_unit.clamp(0.0, 1.0))).bg(t::text()),
            )
        })
}

/// On/off switch (draw only; the row it sits in handles the click).
pub fn toggle(on: bool) -> Div {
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

pub fn progress_bar(frac: f32) -> Div {
    div()
        .w_full()
        .h(px(4.0))
        .rounded(px(2.0))
        .bg(t::bg3())
        .overflow_hidden()
        .child(div().h_full().w(relative(frac.clamp(0.0, 1.0))).bg(t::accent()).rounded(px(2.0)))
}

/// "1,5" — Brazilian decimal comma.
pub fn num(v: f64, decimals: usize) -> String {
    format!("{v:.decimals$}").replace('.', ",")
}

pub fn mb(bytes: u64) -> String {
    num(bytes as f64 / 1_000_000.0, 1) + " MB"
}

/// Section label inside panels and modals: sentence case, quiet, no letter-spacing tricks.
pub fn label(s: impl Into<SharedString>) -> Div {
    div().text_size(px(t::T_SMALL)).font_weight(FontWeight::MEDIUM).text_color(t::text3()).child(s.into())
}
