//! Per-knob configuration cards, live level meters, and inline pickers.

use gpui_kit::prelude::*;
use gpui_kit::{Div, Entity, FontWeight, div, px, rgb};
use key_companion_core::config::{
    DEFAULT_VOLUME_STEP, FunctionKey, InputConfig, KnobRole, MixCeiling,
};
use key_companion_core::engine::KnobState;
use key_companion_core::model::{
    Balance, BalanceSide, DeviceDirection, EndpointTarget, KnobId, Volume,
};

use super::theme::{ACCENT, AMBER, BORDER, CARD_DEEP, MUTED, RED, VIOLET};
use super::widgets::{
    action_button, badge, card, field_label, meter, option_row, picker_button, pill,
};
use crate::state::{
    AppState, KeySlot, MixSide, PickerKey, RoleChoice, STEP_CHOICES, device_options,
    is_knob_active, key_for, knob_step_from_config, role_choice, step_label, target_label,
    volume_knob_candidates,
};

/// Which configuration edit a device picker performs.
#[derive(Clone, Copy)]
enum DevicePick {
    Volume(KnobId),
    Mix(KnobId, MixSide),
}

/// One knob card.
pub(super) fn knob_card(
    state: &AppState,
    entity: &Entity<AppState>,
    knob: KnobId,
) -> impl IntoElement {
    let entry = state.config.knob(knob);
    let role = entry.map(|entry| role_choice(&entry.role));
    let summary = knob_summary(state, knob);
    let has_controls = matches!(role, Some(RoleChoice::Volume | RoleChoice::DeviceMix));

    card()
        .child(knob_header(knob, summary, role))
        .child(role_pills(entity, knob, role))
        .when_some(entry, |this, entry| {
            this.child(match &entry.role {
                KnobRole::Volume { target, step, .. } => {
                    volume_controls(state, entity, knob, target, *step)
                }
                KnobRole::DeviceMix {
                    left,
                    right,
                    ceiling,
                    ..
                } => mix_controls(state, entity, knob, left, right, *ceiling),
                KnobRole::Unassigned => unassigned_controls(),
            })
        })
        .when(has_controls, |this| {
            this.child(step_row(state, entity, knob))
                .child(keybindings(state, entity, knob))
        })
}

fn knob_header(knob: KnobId, summary: String, role: Option<RoleChoice>) -> Div {
    let subtitle = match knob {
        KnobId::Q11Left => "Keychron Q11 · left encoder",
        KnobId::Q11Right => "Keychron Q11 · right encoder",
        KnobId::Q0 => "Keychron Q0 · single encoder",
    };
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
                .child(div().text_xs().text_color(rgb(MUTED)).child(subtitle)),
        )
        .child(status_badge(summary, role))
}

fn status_badge(summary: String, role: Option<RoleChoice>) -> impl IntoElement {
    let color = match role {
        Some(RoleChoice::Volume) => ACCENT,
        Some(RoleChoice::DeviceMix) => AMBER,
        Some(RoleChoice::Unassigned) | None => MUTED,
    };
    badge(summary, color)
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
fn volume_controls(
    state: &AppState,
    entity: &Entity<AppState>,
    knob: KnobId,
    target: &EndpointTarget,
    step: f32,
) -> Div {
    let (volume, muted) = match state.knob_state(knob) {
        KnobState::Volume { volume, muted } => (volume, muted),
        _ => (Volume::MIN, false),
    };
    let fill = if muted {
        RED
    } else if state.knob_direction(knob) == Some(DeviceDirection::Capture) {
        VIOLET
    } else {
        ACCENT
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
        .child(volume_readout(volume, muted, step))
        .child(meter(volume.as_f32(), fill))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(action_button(format!("vol-minus-{knob:?}"), "−").on_click(
                    move |_, _, cx| {
                        minus.update(cx, |state, _| state.nudge_volume(knob, -1.0));
                    },
                ))
                .child(action_button(format!("vol-plus-{knob:?}"), "+").on_click(
                    move |_, _, cx| {
                        plus.update(cx, |state, _| state.nudge_volume(knob, 1.0));
                    },
                ))
                .child(
                    pill(
                        format!("vol-mute-{knob:?}"),
                        if muted { "Unmute" } else { "Mute" },
                        muted,
                    )
                    .on_click(move |_, _, cx| {
                        mute.update(cx, |state, _| state.toggle_mute(knob));
                    }),
                ),
        )
}

fn volume_readout(volume: Volume, muted: bool, step: f32) -> Div {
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
        .child(
            div()
                .text_xs()
                .text_color(rgb(MUTED))
                .child(step_label(step)),
        )
}

/// Device-mix controls.
fn mix_controls(
    state: &AppState,
    entity: &Entity<AppState>,
    knob: KnobId,
    left: &EndpointTarget,
    right: &EndpointTarget,
    ceiling: MixCeiling,
) -> Div {
    let (balance, left_gain, right_gain) = match state.knob_state(knob) {
        KnobState::DeviceMix {
            balance,
            left_gain,
            right_gain,
        } => (balance, left_gain, right_gain),
        _ => (Balance::CENTER, Volume::MIN, Volume::MIN),
    };

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(mix_endpoint_pickers(state, entity, knob, left, right))
        .child(mix_ceiling_controls(state, entity, knob, ceiling))
        .child(mix_meters(balance, left_gain, right_gain))
        .child(mix_action_row(state, entity, knob))
}

fn mix_endpoint_pickers(
    state: &AppState,
    entity: &Entity<AppState>,
    knob: KnobId,
    left: &EndpointTarget,
    right: &EndpointTarget,
) -> Div {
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
        )
}

fn mix_ceiling_controls(
    state: &AppState,
    entity: &Entity<AppState>,
    knob: KnobId,
    ceiling: MixCeiling,
) -> Div {
    let candidates = volume_knob_candidates(&state.config, knob);
    let mut section = div()
        .flex()
        .flex_col()
        .gap_2()
        .child(field_label("Mix ceiling"))
        .child(ceiling_picker(state, entity, knob, ceiling, &candidates));

    if let MixCeiling::Fixed { volume } = ceiling {
        let dec = entity.clone();
        let inc = entity.clone();
        section = section.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    action_button(format!("ceiling-minus-{knob:?}"), "−").on_click(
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
                    action_button(format!("ceiling-plus-{knob:?}"), "+").on_click(
                        move |_, _, cx| {
                            inc.update(cx, |state, cx| state.adjust_fixed_ceiling(knob, 5, cx));
                        },
                    ),
                ),
        );
    }

    section
}

fn mix_meters(balance: Balance, left_gain: Volume, right_gain: Volume) -> Div {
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
                .child(balance_label(balance)),
        )
}

fn mix_action_row(state: &AppState, entity: &Entity<AppState>, knob: KnobId) -> Div {
    let minus = entity.clone();
    let plus = entity.clone();
    let reset = entity.clone();
    let mute = entity.clone();
    let muted = state.is_muted(knob);

    div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            action_button(format!("mix-minus-{knob:?}"), "−").on_click(move |_, _, cx| {
                minus.update(cx, |state, _| state.nudge_balance(knob, -1.0));
            }),
        )
        .child(
            action_button(format!("mix-plus-{knob:?}"), "+").on_click(move |_, _, cx| {
                plus.update(cx, |state, _| state.nudge_balance(knob, 1.0));
            }),
        )
        .child(
            pill(format!("mix-reset-{knob:?}"), "Reset Mix", false).on_click(move |_, _, cx| {
                reset.update(cx, |state, _| state.reset_mix(knob));
            }),
        )
        .child(
            pill(
                format!("mix-mute-{knob:?}"),
                if muted { "Unmute" } else { "Mute" },
                muted,
            )
            .on_click(move |_, _, cx| {
                mute.update(cx, |state, _| state.toggle_mute(knob));
            }),
        )
}

fn unassigned_controls() -> Div {
    div()
        .text_sm()
        .text_color(rgb(MUTED))
        .child("This knob is idle. Assign Volume or Device Mix to control audio.")
}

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

/// Formats a [`Balance`] as a percentage-style label.
fn balance_label(balance: Balance) -> String {
    match balance.side() {
        BalanceSide::Center => "Center".to_owned(),
        BalanceSide::Left => format!("Left {:.0}%", balance.as_f32().abs() * 100.0),
        BalanceSide::Right => format!("Right {:.0}%", balance.as_f32() * 100.0),
    }
}

/// Step-size pills.
fn step_row(state: &AppState, entity: &Entity<AppState>, knob: KnobId) -> Div {
    let current = knob_step_from_config(&state.config, knob).unwrap_or(DEFAULT_VOLUME_STEP);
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
    let section = div()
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

    section.child(
        div()
            .flex()
            .gap_3()
            .children([KeySlot::Ccw, KeySlot::Cw, KeySlot::Press].map(|slot| {
                let current = key_for(&state.config, knob, slot).unwrap_or(FunctionKey::F13);
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().text_color(rgb(MUTED)).child(slot.label()))
                    .child(key_picker(state, entity, knob, slot, current))
            })),
    )
}

/// Dropdown-style audio endpoint picker.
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
                let target = option.target;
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

/// Mix ceiling picker.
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

/// Dropdown-style F13–F24 picker.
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
        picker_button(format!("picker-{picker:?}"), current.to_string(), open).on_click(
            move |_, _, cx| {
                toggle_entity.update(cx, |state, cx| state.toggle_picker(picker, cx));
            },
        ),
    );

    if open {
        let rows: Vec<_> = FunctionKey::ALL
            .into_iter()
            .map(|key| {
                let selected = key == current;
                let entity = entity.clone();
                option_row(
                    format!("picker-{picker:?}-{key}"),
                    key.to_string(),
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

/// Live one-line summary shown in a knob card header.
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
            balance_label(balance)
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
    use key_companion_core::model::Balance;

    use super::balance_label;

    #[test]
    fn balance_labels_center_and_sides() {
        assert_eq!(balance_label(Balance::CENTER), "Center");
        assert_eq!(balance_label(Balance::clamped(-0.5)), "Left 50%");
        assert_eq!(balance_label(Balance::clamped(0.25)), "Right 25%");
    }
}
