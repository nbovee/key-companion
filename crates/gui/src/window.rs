//! Dark, scrollable GPUI settings window.
//!
//! The view intentionally uses plain GPUI elements (no popover z-index games):
//! every picker expands in place, directly below its trigger, so it stays
//! usable with any number of devices and at any window size.

mod hid;
mod knobs;
mod theme;
mod widgets;

use gpui_kit::prelude::*;
use gpui_kit::{
    App, Entity, FontWeight, Subscription, TitlebarOptions, Window, WindowBounds, WindowOptions,
    div, px, rgb, size,
};
use key_companion_core::model::KnobId;

use crate::state::AppState;

use self::hid::hid_card;
use self::knobs::knob_card;
use self::theme::{
    BG, BORDER, CARD_DEEP, HEADER, MUTED, TEXT, WARNING_BG, WARNING_BORDER, WARNING_TEXT,
};
use self::widgets::{action_button, card, pill};

/// The GPUI root view for the settings window.
pub(crate) struct MainWindow {
    state: Entity<AppState>,
    _subscription: Subscription,
}

impl MainWindow {
    /// Creates the view and subscribes to shared-state changes.
    pub(crate) fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&state, |_, _, cx| cx.notify());
        Self {
            state,
            _subscription: subscription,
        }
    }
}

/// Opens (or focuses) the settings window.
pub(crate) fn open_main_window(state: &Entity<AppState>, cx: &mut App) {
    if let Some(handle) = state.read(cx).window {
        if handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
        {
            cx.activate(true);
            return;
        }
        state.update(cx, |state, _| state.window = None);
    }

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(size(px(860.), px(680.)), cx)),
        titlebar: Some(TitlebarOptions {
            title: Some("Key Companion".into()),
            ..TitlebarOptions::default()
        }),
        window_min_size: Some(size(px(720.), px(520.))),
        focus: true,
        show: true,
        ..WindowOptions::default()
    };

    let view_state = state.clone();
    match cx.open_window(options, |_window, cx| {
        cx.new(|cx| MainWindow::new(view_state.clone(), cx))
    }) {
        Ok(handle) => state.update(cx, |state, _| state.window = Some(handle)),
        Err(error) => state.update(cx, |state, cx| {
            state.warning = Some(format!("The settings window could not open: {error}"));
            cx.notify();
        }),
    }
}

impl Render for MainWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.read(cx);

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .font_family("Segoe UI")
            .text_size(px(13.))
            .child(header(state, &self.state))
            .when_some(state.warning.clone(), |this, warning| {
                this.child(warning_banner(warning))
            })
            .child(
                div()
                    .id("main-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(section_heading(
                        "Knobs",
                        "Assign roles, endpoints, levels and keybindings.",
                    ))
                    .children(
                        KnobId::ALL
                            .iter()
                            .map(|knob| knob_card(state, &self.state, *knob)),
                    )
                    .child(section_heading(
                        "HID & Input Devices",
                        "Select the keyboards key-companion should use.",
                    ))
                    .child(hid_card(state, &self.state))
                    .child(section_heading(
                        "Startup & Diagnostics",
                        "Windows login behavior and runtime logs.",
                    ))
                    .child(startup_card(state, &self.state)),
            )
            .child(footer(state))
    }
}

/// Top app bar with quick actions.
fn header(state: &AppState, entity: &Entity<AppState>) -> impl IntoElement {
    let refresh = entity.clone();
    let quit = entity.clone();
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .px_5()
        .py_3()
        .bg(rgb(HEADER))
        .border_b_1()
        .border_color(rgb(BORDER))
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::BOLD)
                        .child("Key Companion"),
                )
                .child(div().text_sm().text_color(rgb(MUTED)).child(format!(
                    "Running in the system tray · {}",
                    state.config_path.display()
                ))),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(action_button("header-refresh", "Refresh devices").on_click(
                    move |_, _, cx| {
                        refresh.update(cx, |state, _| state.refresh_devices());
                    },
                ))
                .child(
                    action_button("header-quit", "Quit")
                        .on_click(move |_, _, cx| quit.update(cx, AppState::quit)),
                ),
        )
}

/// Amber warning banner shown under the header.
fn warning_banner(message: String) -> impl IntoElement {
    div()
        .mx_5()
        .mt_3()
        .px_4()
        .py_3()
        .rounded_md()
        .bg(rgb(WARNING_BG))
        .border_1()
        .border_color(rgb(WARNING_BORDER))
        .text_sm()
        .text_color(rgb(WARNING_TEXT))
        .child(message)
}

/// Bottom status line.
fn footer(state: &AppState) -> impl IntoElement {
    div()
        .px_5()
        .py_2()
        .bg(rgb(HEADER))
        .border_t_1()
        .border_color(rgb(BORDER))
        .text_xs()
        .text_color(rgb(MUTED))
        .child(format!(
            "v{} · Config: {} · Changes save automatically",
            env!("CARGO_PKG_VERSION"),
            state.config_path.display()
        ))
}

/// Section title plus subtitle.
fn section_heading(title: &str, subtitle: &str) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .pt_1()
        .child(
            div()
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.to_owned()),
        )
        .child(
            div()
                .text_sm()
                .text_color(rgb(MUTED))
                .child(subtitle.to_owned()),
        )
}

/// Startup and diagnostics card (Launch at Windows login + log path).
fn startup_card(state: &AppState, entity: &Entity<AppState>) -> impl IntoElement {
    let toggle = entity.clone();
    let enabled = state.autostart;
    card()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(rgb(CARD_DEEP))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Launch at Windows login"),
                        )
                        .child(div().text_xs().text_color(rgb(MUTED)).child(
                            "Starts silently in the system tray when you sign in (HKCU\\...\\Run).",
                        )),
                )
                .child(
                    pill(
                        "toggle-autostart",
                        if enabled { "Enabled" } else { "Off" },
                        enabled,
                    )
                    .on_click(move |_, _, cx| {
                        toggle.update(cx, AppState::toggle_autostart);
                    }),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(rgb(CARD_DEEP))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Diagnostics log"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child(state.log_path.display().to_string()),
                ),
        )
}
