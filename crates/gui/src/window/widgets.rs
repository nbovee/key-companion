//! Reusable GPUI primitives shared across settings cards.

use gpui_kit::prelude::*;
use gpui_kit::{Div, ElementId, FontWeight, Stateful, div, px, relative, rgb};

use super::theme::{
    ACCENT, ACCENT_DIM, BORDER, BORDER_SELECTED, BUTTON, BUTTON_HOVER, CARD, CARD_DEEP,
    METER_TRACK, MUTED, ROW_HOVER, TEXT, TEXT_ON_ACCENT,
};

/// A compact outlined pill badge.
pub(super) fn badge(text: impl Into<String>, color: u32) -> Div {
    div()
        .px_2()
        .py_1()
        .rounded_full()
        .border_1()
        .border_color(rgb(color))
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(color))
        .child(text.into())
}

/// Muted small-caps style field label.
pub(super) fn field_label(text: &str) -> Div {
    div()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(MUTED))
        .child(text.to_owned())
}

/// Base card container.
pub(super) fn card() -> Div {
    div()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .rounded_lg()
        .bg(rgb(CARD))
        .border_1()
        .border_color(rgb(BORDER))
}

/// Neutral action button.
pub(super) fn action_button(id: impl Into<ElementId>, label: &str) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .px_3()
        .py_1()
        .rounded_md()
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .bg(rgb(BUTTON))
        .text_color(rgb(TEXT))
        .hover(|style| style.bg(rgb(BUTTON_HOVER)))
        .child(label.to_owned())
}

/// Selectable pill (role, step, mute, reset, autostart).
pub(super) fn pill(id: impl Into<ElementId>, label: &str, active: bool) -> Stateful<Div> {
    let mut element = div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .px_3()
        .py_1()
        .rounded_full()
        .text_sm()
        .cursor_pointer();
    element = if active {
        element
            .bg(rgb(ACCENT))
            .text_color(rgb(TEXT_ON_ACCENT))
            .font_weight(FontWeight::SEMIBOLD)
    } else {
        element
            .bg(rgb(BUTTON))
            .text_color(rgb(TEXT))
            .hover(|style| style.bg(rgb(BUTTON_HOVER)))
    };
    element.child(label.to_owned())
}

/// Picker trigger styled like an inline dropdown field.
pub(super) fn picker_button(id: impl Into<ElementId>, label: String, open: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .px_3()
        .py_2()
        .rounded_md()
        .bg(if open {
            rgb(ACCENT_DIM)
        } else {
            rgb(CARD_DEEP)
        })
        .border_1()
        .border_color(if open {
            rgb(BORDER_SELECTED)
        } else {
            rgb(BORDER)
        })
        .text_sm()
        .cursor_pointer()
        .hover(|style| style.bg(rgb(ROW_HOVER)))
        .child(div().flex_1().truncate().child(label))
        .child(
            div()
                .text_xs()
                .text_color(rgb(MUTED))
                .child(if open { "▴" } else { "▾" }),
        )
}

/// One row inside an expanded inline picker.
pub(super) fn option_row(
    id: impl Into<ElementId>,
    label: impl Into<String>,
    selected: bool,
) -> Stateful<Div> {
    let mut row = div()
        .id(id)
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .w_full()
        .px_3()
        .py_2()
        .rounded_sm()
        .text_sm()
        .cursor_pointer();
    row = if selected {
        row.bg(rgb(ACCENT_DIM)).text_color(rgb(ACCENT))
    } else {
        row.text_color(rgb(TEXT))
            .hover(|style| style.bg(rgb(ROW_HOVER)))
    };
    row.child(div().flex_1().truncate().child(label.into()))
        .when(selected, |this| this.child(div().text_xs().child("✓")))
}

/// Horizontal level meter bar.
pub(super) fn meter(fraction: f32, color: u32) -> Div {
    let fraction = fraction.clamp(0.0, 1.0);
    div()
        .h(px(10.))
        .w_full()
        .rounded_full()
        .bg(rgb(METER_TRACK))
        .overflow_hidden()
        .child(
            div()
                .h_full()
                .w(relative(fraction))
                .rounded_full()
                .bg(rgb(color)),
        )
}
