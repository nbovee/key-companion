//! Dark, scrollable GPUI settings window.
//!
//! The view intentionally uses plain GPUI elements (no popover z-index games):
//! every picker expands in place, directly below its trigger, so it stays
//! usable with any number of devices and at any window size.

#![allow(
    clippy::too_many_lines,
    clippy::too_many_arguments,
    clippy::unreadable_literal
)]

use gpui_kit::prelude::*;
use gpui_kit::{
    App, Div, ElementId, Entity, FontWeight, Stateful, Subscription, TitlebarOptions, Window,
    WindowBounds, WindowOptions, div, px, relative, rgb, size,
};
use key_companion_core::config::{FunctionKey, InputConfig, KnobRole, MixCeiling};
use key_companion_core::engine::KnobState;
use key_companion_core::model::{EndpointTarget, HidDeviceInfo, KnobId, Volume};
use key_companion_win::matching_raw_hid_device_count;

use crate::state::{
    AppState, InputBackendChoice, KeySlot, MixSide, PickerKey, RoleChoice, STEP_CHOICES,
    all_function_keys, device_options, is_hid_open, is_hid_selected, is_knob_active, key_for,
    knob_config, role_choice, step_label, target_label, volume_knob_candidates,
};

const BG: u32 = 0x14161c;
const HEADER: u32 = 0x181b23;
const CARD: u32 = 0x1e212a;
const CARD_DEEP: u32 = 0x161820;
const BORDER: u32 = 0x323747;
const BUTTON: u32 = 0x2a2f3d;
const BUTTON_HOVER: u32 = 0x353b4c;
const ROW_HOVER: u32 = 0x262b38;
const TEXT: u32 = 0xe8edf5;
const MUTED: u32 = 0x97a0b0;
const ACCENT: u32 = 0x00b7ff;
const ACCENT_DIM: u32 = 0x123342;
const VIOLET: u32 = 0xaa70ff;
const AMBER: u32 = 0xffa826;
const RED: u32 = 0xf04444;
const GREEN: u32 = 0x3ddc84;
const WARNING_BG: u32 = 0x3a231a;
const WARNING_TEXT: u32 = 0xffc48a;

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
                .child(
                    action_button("header-refresh", "Refresh devices", false).on_click(
                        move |_, _, cx| {
                            refresh.update(cx, |state, _| state.refresh_devices());
                        },
                    ),
                )
                .child(
                    action_button("header-quit", "Quit", false)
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
        .border_color(rgb(0x6a4028))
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

/// A section title plus subtitle.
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

/// One knob card.
fn knob_card(state: &AppState, entity: &Entity<AppState>, knob: KnobId) -> impl IntoElement {
    let entry = knob_config(&state.config, knob);
    let role = entry.map(|entry| role_choice(&entry.role));
    let summary = knob_summary(state, knob);

    card()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_lg()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(knob.to_string()),
                        )
                        .child(div().text_xs().text_color(rgb(MUTED)).child(match knob {
                            KnobId::Q11Left => "Keychron Q11 · left encoder",
                            KnobId::Q11Right => "Keychron Q11 · right encoder",
                            KnobId::Q0 => "Keychron Q0 · single encoder",
                        })),
                )
                .child(status_badge(summary, role)),
        )
        .child(role_pills(entity, knob, role))
        .when_some(role, |this, role| {
            this.child(match role {
                RoleChoice::Volume => volume_controls(state, entity, knob),
                RoleChoice::DeviceMix => mix_controls(state, entity, knob),
                RoleChoice::Unassigned => unassigned_controls(),
            })
        })
        .when_some(role, |this, role| {
            if matches!(role, RoleChoice::Volume | RoleChoice::DeviceMix) {
                this.child(step_row(state, entity, knob))
            } else {
                this
            }
        })
        .when_some(role, |this, role| {
            if matches!(role, RoleChoice::Volume | RoleChoice::DeviceMix) {
                this.child(keybindings(state, entity, knob))
            } else {
                this
            }
        })
}

/// Three role-switcher pills.
fn role_pills(
    entity: &Entity<AppState>,
    knob: KnobId,
    current: Option<RoleChoice>,
) -> impl IntoElement {
    let mut row = div().flex().flex_wrap().items_center().gap_2();
    for (choice, label) in [
        (RoleChoice::Volume, "Volume"),
        (RoleChoice::DeviceMix, "Device Mix"),
        (RoleChoice::Unassigned, "Unassigned"),
    ] {
        let entity = entity.clone();
        row = row.child(
            pill(
                format!("role-{knob:?}-{label}"),
                label,
                current == Some(choice),
            )
            .on_click(move |_, _, cx| {
                entity.update(cx, |state, cx| state.set_role(knob, choice, cx));
            }),
        );
    }
    row.child(
        div()
            .text_xs()
            .text_color(rgb(MUTED))
            .child(if current.is_some() {
                "Reassigning keeps the other knobs untouched."
            } else {
                "This knob is not configured yet; pick a role to start."
            }),
    )
}

/// Volume-specific controls.
fn volume_controls(state: &AppState, entity: &Entity<AppState>, knob: KnobId) -> Div {
    let Some(entry) = knob_config(&state.config, knob) else {
        return unsupported();
    };
    let KnobRole::Volume { target, .. } = &entry.role else {
        return unsupported();
    };

    let (volume, muted) = match state.knob_state(knob) {
        KnobState::Volume { volume, muted } => (volume, muted),
        _ => (Volume::MIN, false),
    };
    let direction = state.knob_direction(knob);
    let fill = if muted {
        RED
    } else {
        match direction {
            Some(key_companion_core::model::DeviceDirection::Capture) => VIOLET,
            _ => ACCENT,
        }
    };

    let minus = entity.clone();
    let plus = entity.clone();
    let mute = entity.clone();

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(field_label("Audio endpoint"))
        .child(device_picker(
            state,
            entity,
            PickerKey::VolumeTarget(knob),
            target,
            DevicePick::Volume(knob),
        ))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap_2()
                        .child(
                            div()
                                .text_xl()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("{}%", volume.percent())),
                        )
                        .when(muted, |this| {
                            this.child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(RED))
                                    .child("MUTED"),
                            )
                        }),
                )
                .child(div().text_xs().text_color(rgb(MUTED)).child(step_label(
                    crate::state::knob_step_from_config(&state.config, knob).unwrap_or(0.02),
                ))),
        )
        .child(meter(volume.as_f32(), fill))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    action_button(format!("vol-minus-{knob:?}"), "−", false).on_click(
                        move |_, _, cx| {
                            minus.update(cx, |state, _| state.nudge_volume(knob, -1.0));
                        },
                    ),
                )
                .child(
                    action_button(format!("vol-plus-{knob:?}"), "+", false).on_click(
                        move |_, _, cx| {
                            plus.update(cx, |state, _| state.nudge_volume(knob, 1.0));
                        },
                    ),
                )
                .child(
                    pill(
                        format!("vol-mute-{knob:?}"),
                        if muted { "Unmute" } else { "Mute" },
                        muted,
                    )
                    .on_click(move |_, _, cx| {
                        mute.update(cx, |state, cx| {
                            state.toggle_mute(knob);
                            cx.notify();
                        });
                    }),
                ),
        )
}

/// Device-mix controls.
fn mix_controls(state: &AppState, entity: &Entity<AppState>, knob: KnobId) -> Div {
    let Some(entry) = knob_config(&state.config, knob) else {
        return unsupported();
    };
    let KnobRole::DeviceMix {
        left,
        right,
        ceiling,
        ..
    } = &entry.role
    else {
        return unsupported();
    };

    let (balance, left_gain, right_gain) = match state.knob_state(knob) {
        KnobState::DeviceMix {
            balance,
            left_gain,
            right_gain,
        } => (balance, left_gain, right_gain),
        _ => (
            key_companion_core::model::Balance::CENTER,
            Volume::MIN,
            Volume::MIN,
        ),
    };

    let minus = entity.clone();
    let plus = entity.clone();
    let reset = entity.clone();
    let mute = entity.clone();

    let candidates = volume_knob_candidates(&state.config, knob);
    let mut ceiling_div = div()
        .flex()
        .flex_col()
        .gap_2()
        .child(field_label("Mix ceiling"))
        .child(ceiling_picker(state, entity, knob, *ceiling, &candidates));
    if let MixCeiling::Fixed { volume } = ceiling {
        let dec = entity.clone();
        let inc = entity.clone();
        ceiling_div = ceiling_div.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    action_button(format!("ceiling-minus-{knob:?}"), "−", false).on_click(
                        move |_, _, cx| {
                            dec.update(cx, |state, cx| state.adjust_fixed_ceiling(knob, -5, cx));
                        },
                    ),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(MUTED))
                        .child(format!("Ceiling {}%", volume.percent())),
                )
                .child(
                    action_button(format!("ceiling-plus-{knob:?}"), "+", false).on_click(
                        move |_, _, cx| {
                            inc.update(cx, |state, cx| state.adjust_fixed_ceiling(knob, 5, cx));
                        },
                    ),
                ),
        );
    }

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(field_label("Left endpoint"))
                        .child(device_picker(
                            state,
                            entity,
                            PickerKey::MixLeft(knob),
                            left,
                            DevicePick::Mix(knob, MixSide::Left),
                        )),
                )
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(field_label("Right endpoint"))
                        .child(device_picker(
                            state,
                            entity,
                            PickerKey::MixRight(knob),
                            right,
                            DevicePick::Mix(knob, MixSide::Right),
                        )),
                ),
        )
        .child(ceiling_div)
        .child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(mix_meter_row("Left", left_gain, ACCENT))
                .child(mix_meter_row("Right", right_gain, AMBER))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child("Balance")
                        .child(balance_label(balance.as_f32())),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    action_button(format!("mix-minus-{knob:?}"), "−", false).on_click(
                        move |_, _, cx| {
                            minus.update(cx, |state, _| state.nudge_balance(knob, -1.0));
                        },
                    ),
                )
                .child(
                    action_button(format!("mix-plus-{knob:?}"), "+", false).on_click(
                        move |_, _, cx| {
                            plus.update(cx, |state, _| state.nudge_balance(knob, 1.0));
                        },
                    ),
                )
                .child(
                    pill(format!("mix-reset-{knob:?}"), "Reset Mix", false).on_click(
                        move |_, _, cx| {
                            reset.update(cx, |state, _| state.reset_mix(knob));
                        },
                    ),
                )
                .child(
                    pill(
                        format!("mix-mute-{knob:?}"),
                        if state.is_muted(knob) {
                            "Unmute"
                        } else {
                            "Mute"
                        },
                        state.is_muted(knob),
                    )
                    .on_click(move |_, _, cx| {
                        mute.update(cx, |state, _| state.toggle_mute(knob));
                    }),
                ),
        )
}

/// Placeholder for an unexpectedly missing/old role.
fn unassigned_controls() -> Div {
    div()
        .text_sm()
        .text_color(rgb(MUTED))
        .child("This knob is idle. Assign Volume or Device Mix to control audio.")
}

fn unsupported() -> Div {
    div()
        .text_sm()
        .text_color(rgb(MUTED))
        .child("This knob is not configured for this control.")
}

/// A labelled mix gain row.
fn mix_meter_row(label: &str, gain: Volume, color: u32) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .text_xs()
                .text_color(rgb(MUTED))
                .child(label.to_owned())
                .child(format!("{}%", gain.percent())),
        )
        .child(meter(gain.as_f32(), color))
}

/// Formats the balance value as a percentage-style label.
fn balance_label(balance: f32) -> String {
    if balance.abs() < 0.005 {
        "Center".to_owned()
    } else if balance < 0.0 {
        format!("Left {:.0}%", balance.abs() * 100.0)
    } else {
        format!("Right {:.0}%", balance * 100.0)
    }
}

/// Step-size pills.
fn step_row(state: &AppState, entity: &Entity<AppState>, knob: KnobId) -> Div {
    let current = crate::state::knob_step_from_config(&state.config, knob).unwrap_or(0.02);
    let mut row = div()
        .flex()
        .items_center()
        .flex_wrap()
        .gap_2()
        .child(field_label("Step size"));
    for (step, label) in STEP_CHOICES {
        let entity = entity.clone();
        row = row.child(
            pill(
                format!("step-{knob:?}-{label}"),
                label,
                (current - step).abs() < 1e-6,
            )
            .on_click(move |_, _, cx| {
                entity.update(cx, |state, cx| state.choose_step(knob, step, cx));
            }),
        );
    }
    row
}

/// Per-knob F13–F24 bindings.
fn keybindings(state: &AppState, entity: &Entity<AppState>, knob: KnobId) -> Div {
    let mut section = div()
        .flex()
        .flex_col()
        .gap_2()
        .pt_2()
        .border_t_1()
        .border_color(rgb(BORDER))
        .child(field_label("Keybindings (F13–F24)"));

    if !matches!(state.config.input, InputConfig::KeyboardHook { .. }) {
        return section.child(
            div()
                .text_xs()
                .text_color(rgb(AMBER))
                .child("Keybindings are only available with the Keyboard Hook input backend."),
        );
    }

    section = section.child(div().flex().gap_3().children(
        [KeySlot::Ccw, KeySlot::Cw, KeySlot::Press].map(|slot| {
            let current = key_for(&state.config, knob, slot).unwrap_or(FunctionKey::F13);
            div()
                .flex_1()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_xs().text_color(rgb(MUTED)).child(slot.label()))
                .child(key_picker(state, entity, knob, slot, current))
        }),
    ));
    section
}

/// A dropdown-style audio endpoint picker.
fn device_picker(
    state: &AppState,
    entity: &Entity<AppState>,
    picker: PickerKey,
    current: &EndpointTarget,
    pick: DevicePick,
) -> Div {
    let open = state.open_picker == Some(picker);
    let toggle_entity = entity.clone();
    let label = target_label(current, &state.devices);
    let mut container = div().flex().flex_col().gap_1().child(
        picker_button(format!("picker-{picker:?}"), label, open).on_click(move |_, _, cx| {
            toggle_entity.update(cx, |state, cx| state.toggle_picker(picker, cx));
        }),
    );

    if open {
        let rows: Vec<_> = device_options(&state.devices)
            .into_iter()
            .enumerate()
            .map(|(index, option)| {
                let selected = option.target == *current;
                let entity = entity.clone();
                let target = option.target.clone();
                option_row(format!("picker-{picker:?}-{index}"), option.label, selected).on_click(
                    move |_, _, cx| {
                        let target = target.clone();
                        entity.update(cx, |state, cx| match pick {
                            DevicePick::Volume(knob) => {
                                state.choose_volume_target(knob, target, cx);
                            }
                            DevicePick::Mix(knob, side) => {
                                state.choose_mix_target(knob, side, target, cx);
                            }
                        });
                    },
                )
            })
            .collect();

        container = container.child(
            div()
                .id(format!("list-{picker:?}"))
                .flex()
                .flex_col()
                .gap_1()
                .max_h(px(210.))
                .overflow_y_scroll()
                .p_1()
                .rounded_md()
                .bg(rgb(CARD_DEEP))
                .border_1()
                .border_color(rgb(BORDER))
                .children(rows),
        );
    }

    container
}

/// Which configuration edit a device picker performs.
#[derive(Clone, Copy)]
enum DevicePick {
    Volume(KnobId),
    Mix(KnobId, MixSide),
}

/// The mix ceiling picker.
fn ceiling_picker(
    state: &AppState,
    entity: &Entity<AppState>,
    knob: KnobId,
    ceiling: MixCeiling,
    candidates: &[KnobId],
) -> Div {
    let picker = PickerKey::Ceiling(knob);
    let open = state.open_picker == Some(picker);
    let label = match ceiling {
        MixCeiling::Fixed { volume } => format!("Fixed {}%", volume.percent()),
        MixCeiling::Knob { knob: master } => format!("Linked Knob ({master})"),
    };
    let toggle_entity = entity.clone();
    let mut container = div().flex().flex_col().gap_1().child(
        picker_button(format!("picker-{picker:?}"), label, open).on_click(move |_, _, cx| {
            toggle_entity.update(cx, |state, cx| state.toggle_picker(picker, cx));
        }),
    );

    if open {
        let fixed_entity = entity.clone();
        let fixed_row = option_row(
            format!("picker-{picker:?}-fixed"),
            "Fixed percentage",
            matches!(ceiling, MixCeiling::Fixed { .. }),
        )
        .on_click(move |_, _, cx| {
            fixed_entity.update(cx, |state, cx| state.choose_ceiling_fixed(knob, cx));
        });

        let mut list = div()
            .flex()
            .flex_col()
            .gap_1()
            .p_1()
            .rounded_md()
            .bg(rgb(CARD_DEEP))
            .border_1()
            .border_color(rgb(BORDER))
            .child(fixed_row);

        for &candidate in candidates {
            let linked_entity = entity.clone();
            list = list.child(
                option_row(
                    format!("picker-{picker:?}-linked-{candidate:?}"),
                    format!("Linked Knob ({candidate})"),
                    matches!(ceiling, MixCeiling::Knob { knob: master } if master == candidate),
                )
                .on_click(move |_, _, cx| {
                    linked_entity.update(cx, |state, cx| {
                        state.choose_ceiling_linked_knob(knob, candidate, cx);
                    });
                }),
            );
        }

        container = container.child(list);
    }

    container
}

/// A dropdown-style F13–F24 picker.
fn key_picker(
    state: &AppState,
    entity: &Entity<AppState>,
    knob: KnobId,
    slot: KeySlot,
    current: FunctionKey,
) -> Div {
    let picker = PickerKey::Key(knob, slot);
    let open = state.open_picker == Some(picker);
    let toggle_entity = entity.clone();
    let mut container = div().flex().flex_col().gap_1().child(
        picker_button(format!("picker-{picker:?}"), format!("{current:?}"), open).on_click(
            move |_, _, cx| {
                toggle_entity.update(cx, |state, cx| state.toggle_picker(picker, cx));
            },
        ),
    );

    if open {
        let rows: Vec<_> = all_function_keys()
            .into_iter()
            .map(|key| {
                let selected = key == current;
                let entity = entity.clone();
                option_row(
                    format!("picker-{picker:?}-{key:?}"),
                    format!("{key:?}"),
                    selected,
                )
                .on_click(move |_, _, cx| {
                    entity.update(cx, |state, cx| state.choose_key(knob, slot, key, cx));
                })
            })
            .collect();
        container = container.child(
            div()
                .id(format!("list-{picker:?}"))
                .flex()
                .flex_col()
                .gap_1()
                .max_h(px(190.))
                .overflow_y_scroll()
                .p_1()
                .rounded_md()
                .bg(rgb(CARD_DEEP))
                .border_1()
                .border_color(rgb(BORDER))
                .children(rows),
        );
    }

    container
}

/// HID devices plus toggleable input-backend selector.
fn hid_card(state: &AppState, entity: &Entity<AppState>) -> impl IntoElement {
    let keyboard_hook_active = matches!(state.config.input, InputConfig::KeyboardHook { .. });
    let raw_hid_active = state.config.input.is_raw_hid();
    let open_count = state.raw_hid_status.open_devices.len();
    let has_open_errors = !state.raw_hid_status.errors.is_empty();
    let ready_matches =
        matching_raw_hid_device_count(&state.config.selected_hid_devices, &state.hid_devices);
    let select_hook = entity.clone();
    let select_raw_hid = entity.clone();
    let refresh = entity.clone();

    let raw_hid_badge = if raw_hid_active {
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
    };

    let device_hint = if raw_hid_active {
        if state.config.selected_hid_devices.is_empty() {
            "Listening on every connected QMK Raw HID keyboard. Check keyboards below to filter."
        } else {
            "Filtering QMK Raw HID input to the checked keyboards below."
        }
    } else {
        "Check QMK Raw HID keyboards below to filter when using the QMK Raw HID backend."
    };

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
                        entity.update(cx, |state, cx| state.toggle_hid(id.clone(), cx));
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

    card()
        .child(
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
                        raw_hid_badge,
                        "Direct 32-byte Raw HID packets (0xFF60:0x61). Bypasses fullscreen games and keyboard hooks.",
                    )
                    .on_click(move |_, _, cx| {
                        select_raw_hid.update(cx, |state, cx| {
                            state.set_input_backend(InputBackendChoice::RawHid, cx);
                        });
                    }),
                ),
        )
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
                        .child(div().text_xs().text_color(rgb(MUTED)).child(device_hint)),
                )
                .child(
                    action_button("hid-refresh", "Refresh", false).on_click(move |_, _, cx| {
                        refresh.update(cx, |state, _| state.refresh_devices());
                    }),
                ),
        )
        .child(devices)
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
        .border_color(if selected { rgb(0x1d6a82) } else { rgb(BORDER) });

    if selectable {
        row = row.cursor_pointer().hover(|style| style.bg(rgb(ROW_HOVER)));
    }

    let mut content = div().flex().items_center().gap_3();
    if selectable {
        content = content.child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(18.))
                .rounded_sm()
                .border_1()
                .border_color(if selected { rgb(ACCENT) } else { rgb(BORDER) })
                .bg(if selected { rgb(ACCENT) } else { rgb(CARD) })
                .text_xs()
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(0x0b0d12))
                .child(if selected { "✓" } else { "" }),
        );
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
        .border_color(if selected { rgb(0x1d6a82) } else { rgb(BORDER) })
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

/// A compact status badge.
fn status_badge(summary: String, role: Option<RoleChoice>) -> impl IntoElement {
    let color = match role {
        Some(RoleChoice::Volume) => ACCENT,
        Some(RoleChoice::DeviceMix) => AMBER,
        Some(RoleChoice::Unassigned) | None => MUTED,
    };
    badge(summary, color)
}

fn badge(text: impl Into<String>, color: u32) -> Div {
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

fn field_label(text: &str) -> Div {
    div()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(MUTED))
        .child(text.to_owned())
}

/// The base card container.
fn card() -> Div {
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

/// A neutral action button.
fn action_button(id: impl Into<ElementId>, label: &str, accent: bool) -> Stateful<Div> {
    let mut button = div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .px_3()
        .py_1()
        .rounded_md()
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer();
    button = if accent {
        button.bg(rgb(ACCENT)).text_color(rgb(0x0b0d12))
    } else {
        button
            .bg(rgb(BUTTON))
            .text_color(rgb(TEXT))
            .hover(|style| style.bg(rgb(BUTTON_HOVER)))
    };
    button.child(label.to_owned())
}

/// A selectable pill (role, step, mute, reset).
fn pill(id: impl Into<ElementId>, label: &str, active: bool) -> Stateful<Div> {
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
            .text_color(rgb(0x0b0d12))
            .font_weight(FontWeight::SEMIBOLD)
    } else {
        element
            .bg(rgb(BUTTON))
            .text_color(rgb(TEXT))
            .hover(|style| style.bg(rgb(BUTTON_HOVER)))
    };
    element.child(label.to_owned())
}

/// A picker trigger styled like a field.
fn picker_button(id: impl Into<ElementId>, label: String, open: bool) -> Stateful<Div> {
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
        .border_color(if open { rgb(0x1d6a82) } else { rgb(BORDER) })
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

/// One row inside an expanded picker.
fn option_row(id: impl Into<ElementId>, label: impl Into<String>, selected: bool) -> Stateful<Div> {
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

/// A horizontal level meter.
fn meter(fraction: f32, color: u32) -> Div {
    let fraction = fraction.clamp(0.0, 1.0);
    div()
        .h(px(10.))
        .w_full()
        .rounded_full()
        .bg(rgb(0x2e323c))
        .overflow_hidden()
        .child(
            div()
                .h_full()
                .w(relative(fraction))
                .rounded_full()
                .bg(rgb(color)),
        )
}

/// The live one-line summary shown in a knob card header.
fn knob_summary(state: &AppState, knob: KnobId) -> String {
    match state.knob_state(knob) {
        KnobState::Volume { volume, muted } => format!(
            "{}%{}",
            volume.percent(),
            if muted { " · muted" } else { "" }
        ),
        KnobState::DeviceMix {
            balance,
            left_gain,
            right_gain,
        } => format!(
            "L {}% / R {}% · {}",
            left_gain.percent(),
            right_gain.percent(),
            balance_label(balance.as_f32())
        ),
        KnobState::Unassigned => {
            if is_knob_active(&state.config, knob) {
                "Waiting for audio".to_owned()
            } else {
                "Unassigned".to_owned()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::balance_label;

    #[test]
    fn balance_labels_center_and_sides() {
        assert_eq!(balance_label(0.0), "Center");
        assert_eq!(balance_label(-0.5), "Left 50%");
        assert_eq!(balance_label(0.25), "Right 25%");
    }
}
