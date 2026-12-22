//! HID device list and input-backend selector card.

use gpui_kit::prelude::*;
use gpui_kit::{Div, Entity, FontWeight, Stateful, div, px, rgb};
use key_companion_core::config::InputConfig;
use key_companion_core::model::HidDeviceInfo;
use key_companion_win::matching_raw_hid_device_count;

use super::theme::{
    ACCENT, ACCENT_DIM, AMBER, BORDER, BORDER_SELECTED, CARD, CARD_DEEP, GREEN, MUTED, RED,
    ROW_HOVER, TEXT, TEXT_ON_ACCENT,
};
use super::widgets::{action_button, badge, card, field_label};
use crate::state::{AppState, InputBackendChoice, is_hid_open, is_hid_selected};

/// HID devices plus toggleable input-backend selector.
pub(super) fn hid_card(state: &AppState, entity: &Entity<AppState>) -> impl IntoElement {
    let raw_hid_active = state.config.input.is_raw_hid();
    let refresh = entity.clone();

    card()
        .child(backend_selector(state, entity))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(field_label("QMK Raw HID keyboards"))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child(hid_device_hint(state, raw_hid_active)),
                        ),
                )
                .child(
                    action_button("hid-refresh", "Refresh").on_click(move |_, _, cx| {
                        refresh.update(cx, |state, _| state.refresh_devices());
                    }),
                ),
        )
        .child(hid_device_list(state, entity, raw_hid_active))
}

fn backend_selector(state: &AppState, entity: &Entity<AppState>) -> Div {
    let keyboard_hook_active = matches!(state.config.input, InputConfig::KeyboardHook { .. });
    let raw_hid_active = state.config.input.is_raw_hid();
    let select_hook = entity.clone();
    let select_raw_hid = entity.clone();

    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(field_label("Input backend"))
        .child(
            backend_row(
                "backend-keyboard-hook",
                "Keyboard Hook F13–F24",
                keyboard_hook_active,
                if keyboard_hook_active {
                    ("Active".to_owned(), GREEN)
                } else {
                    ("Inactive".to_owned(), MUTED)
                },
                "Swallows the bound F13–F24 keys system-wide. Works with stock VIA firmware.",
            )
            .on_click(move |_, _, cx| {
                select_hook.update(cx, |state, cx| {
                    state.set_input_backend(InputBackendChoice::KeyboardHook, cx);
                });
            }),
        )
        .child(
            backend_row(
                "backend-raw-hid",
                "QMK Raw HID",
                raw_hid_active,
                raw_hid_status_badge(state, raw_hid_active),
                "Direct 32-byte Raw HID packets (0xFF60:0x61). Bypasses fullscreen games and keyboard hooks.",
            )
            .on_click(move |_, _, cx| {
                select_raw_hid.update(cx, |state, cx| {
                    state.set_input_backend(InputBackendChoice::RawHid, cx);
                });
            }),
        )
}

fn raw_hid_status_badge(state: &AppState, raw_hid_active: bool) -> (String, u32) {
    let open_count = state.raw_hid_status.open_devices.len();
    let has_open_errors = !state.raw_hid_status.errors.is_empty();
    let ready_matches =
        matching_raw_hid_device_count(&state.config.selected_hid_devices, &state.hid_devices);

    if raw_hid_active {
        if open_count > 0 {
            let color = if has_open_errors { AMBER } else { GREEN };
            (format!("Active · {open_count} open"), color)
        } else if has_open_errors {
            ("Open error".to_owned(), RED)
        } else {
            ("Waiting for device".to_owned(), AMBER)
        }
    } else if ready_matches > 0 {
        let suffix = if ready_matches == 1 { "" } else { "s" };
        (format!("Ready · {ready_matches} device{suffix}"), MUTED)
    } else {
        ("Inactive".to_owned(), MUTED)
    }
}

fn hid_device_hint(state: &AppState, raw_hid_active: bool) -> &'static str {
    if raw_hid_active {
        if state.config.selected_hid_devices.is_empty() {
            "Listening on every connected QMK Raw HID keyboard. Check keyboards below to filter."
        } else {
            "Filtering QMK Raw HID input to the checked keyboards below."
        }
    } else {
        "Check QMK Raw HID keyboards below to filter when using the QMK Raw HID backend."
    }
}

fn hid_device_list(state: &AppState, entity: &Entity<AppState>, raw_hid_active: bool) -> Div {
    let raw_hid_devices: Vec<&HidDeviceInfo> = state
        .hid_devices
        .iter()
        .filter(|device| device.has_raw_hid || is_hid_selected(&state.config, device))
        .collect();
    let other_hid_devices: Vec<&HidDeviceInfo> = state
        .hid_devices
        .iter()
        .filter(|device| !device.has_raw_hid && !is_hid_selected(&state.config, device))
        .collect();

    let mut devices = div().flex().flex_col().gap_2();
    if raw_hid_devices.is_empty() {
        devices = devices.child(
            div()
                .text_sm()
                .text_color(rgb(MUTED))
                .child("No QMK Raw HID keyboards detected. Plug in a QMK keyboard and refresh."),
        );
    } else {
        for (index, device) in raw_hid_devices.into_iter().enumerate() {
            let entity = entity.clone();
            let id = device.id();
            let open = raw_hid_active && is_hid_open(&state.raw_hid_status, device);
            devices = devices.child(
                hid_row(state, device, format!("hid-raw-{index}-{id}"), true, open).on_click(
                    move |_, _, cx| {
                        entity.update(cx, |state, cx| state.toggle_hid(id, cx));
                    },
                ),
            );
        }
    }

    if !other_hid_devices.is_empty() {
        devices = devices.child(
            div()
                .pt_2()
                .child(field_label("Other USB HID devices (read-only)")),
        );
        for (index, device) in other_hid_devices.into_iter().enumerate() {
            let id = device.id();
            devices = devices.child(hid_row(
                state,
                device,
                format!("hid-other-{index}-{id}"),
                false,
                false,
            ));
        }
    }

    devices
}

/// One HID device row, interactive with a selection checkbox for QMK Raw HID
/// keyboards and read-only for other USB HID devices.
fn hid_row(
    state: &AppState,
    device: &HidDeviceInfo,
    element_id: String,
    selectable: bool,
    open: bool,
) -> Stateful<Div> {
    let selected = is_hid_selected(&state.config, device);
    let product = if device.product.is_empty() {
        "(unknown device)"
    } else {
        device.product.as_str()
    };
    let manufacturer = if device.manufacturer.is_empty() {
        String::new()
    } else {
        format!(" · {}", device.manufacturer)
    };
    let id = device.id();

    let mut row = div()
        .id(element_id)
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .px_3()
        .py_2()
        .rounded_md()
        .bg(if selected {
            rgb(ACCENT_DIM)
        } else {
            rgb(CARD_DEEP)
        })
        .border_1()
        .border_color(if selected {
            rgb(BORDER_SELECTED)
        } else {
            rgb(BORDER)
        });

    if selectable {
        row = row.cursor_pointer().hover(|style| style.bg(rgb(ROW_HOVER)));
    }

    let mut content = div().flex().items_center().gap_3();
    if selectable {
        content = content.child(checkbox(selected));
    }

    row.child(
        content.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if selectable { rgb(TEXT) } else { rgb(MUTED) })
                                .child(format!("{product}{manufacturer}")),
                        )
                        .when(device.has_raw_hid, |this| {
                            this.child(badge("QMK Raw HID", AMBER))
                        })
                        .when(open, |this| this.child(badge("Open", GREEN))),
                )
                .child(div().text_xs().text_color(rgb(MUTED)).child(format!(
                    "{id} · {} HID interface{}",
                    device.interface_count,
                    if device.interface_count == 1 { "" } else { "s" }
                ))),
        ),
    )
}

fn checkbox(checked: bool) -> Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .size(px(18.))
        .rounded_sm()
        .border_1()
        .border_color(if checked { rgb(ACCENT) } else { rgb(BORDER) })
        .bg(if checked { rgb(ACCENT) } else { rgb(CARD) })
        .text_xs()
        .font_weight(FontWeight::BOLD)
        .text_color(rgb(TEXT_ON_ACCENT))
        .child(if checked { "✓" } else { "" })
}

/// One clickable input-backend option row.
fn backend_row(
    id: &str,
    name: &str,
    selected: bool,
    badge_text: (String, u32),
    detail: &str,
) -> Stateful<Div> {
    div()
        .id(id.to_owned())
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .px_3()
        .py_2()
        .rounded_md()
        .bg(if selected {
            rgb(ACCENT_DIM)
        } else {
            rgb(CARD_DEEP)
        })
        .border_1()
        .border_color(if selected {
            rgb(BORDER_SELECTED)
        } else {
            rgb(BORDER)
        })
        .cursor_pointer()
        .hover(|style| style.bg(rgb(ROW_HOVER)))
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(name.to_owned()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child(detail.to_owned()),
                ),
        )
        .child(badge(badge_text.0, badge_text.1))
}
