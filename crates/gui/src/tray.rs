//! Live system-tray icons and quick-action menus.
//!
//! One tray icon is shown per active (non-`Unassigned`) knob, in the physical
//! [`KnobId::ALL`] order (`Q11 Left`, `Q0`, `Q11 Right`), or a single fallback
//! icon when every knob is unassigned. Each icon is re-rendered from
//! [`key_companion_core::tray_render::render_knob_icon`] whenever the engine
//! snapshot changes, and its menu reflects the current mute state.
//!
//! Icons are built with [`tray_icon`] (safe Rust only). Each icon receives a
//! distinct Win32 `uID` from `tray-icon`'s internal counter (`1`, `2`, `3`) so
//! Windows treats every knob as a distinct persistent item that can be
//! reordered freely in the tray.
//!
//! Note: we deliberately do **not** call `TrayIconBuilder::with_guid` because
//! `tray-icon 0.27.0`'s Windows `set_tooltip` omits `NIF_GUID` / `guidItem`,
//! which causes `Shell_NotifyIconW(NIM_MODIFY)` tooltip updates to fail
//! whenever a GUID is registered.

use std::sync::Arc;

use key_companion_core::config::{AppConfig, KnobRole};
use key_companion_core::engine::{EngineSnapshot, KnobState};
use key_companion_core::model::{
    AudioDeviceInfo, BalanceSide, DeviceDirection, EndpointTarget, KnobId,
};
use key_companion_core::tray_render::{TRAY_ICON_SIZE, render_knob_icon};
use tray_icon::menu::{CheckMenuItem, IsMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::log::{self, Level};

/// Commands delivered from the native tray (or `Ctrl+C`) to the GPUI loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrayCommand {
    /// Focus (or open) the settings window.
    OpenSettings,
    /// Re-enumerate audio endpoints.
    RefreshDevices,
    /// Toggle mute for one knob.
    ToggleMute(KnobId),
    /// Recenter a device-mix knob.
    ResetMix(KnobId),
    /// Remove every tray icon and exit.
    Quit,
}

/// Which native tray icon a slot represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrayTarget {
    /// A live icon for a specific knob.
    Knob(KnobId),
    /// The single icon shown when no knob is assigned.
    Fallback,
}

/// Returns the lowercase tag used in a knob's menu id.
const fn knob_tag(knob: KnobId) -> &'static str {
    match knob {
        KnobId::Q11Left => "q11_left",
        KnobId::Q0 => "q0",
        KnobId::Q11Right => "q11_right",
    }
}

/// Parses a knob tag back into its [`KnobId`].
fn parse_knob_tag(tag: &str) -> Option<KnobId> {
    match tag {
        "q11_left" => Some(KnobId::Q11Left),
        "q0" => Some(KnobId::Q0),
        "q11_right" => Some(KnobId::Q11Right),
        _ => None,
    }
}

/// Parses a menu-item id into the command it represents.
#[must_use]
pub(crate) fn parse_menu_id(id: &str) -> Option<TrayCommand> {
    match id {
        "open" => Some(TrayCommand::OpenSettings),
        "refresh" => Some(TrayCommand::RefreshDevices),
        "quit" => Some(TrayCommand::Quit),
        other => {
            let (action, tag) = other.split_once(':')?;
            let knob = parse_knob_tag(tag)?;
            match action {
                "mute" => Some(TrayCommand::ToggleMute(knob)),
                "reset" => Some(TrayCommand::ResetMix(knob)),
                _ => None,
            }
        }
    }
}

/// Routes native tray clicks and menu choices into the GPUI command channel.
///
/// Handlers are process-global in `tray-icon`, so this is called once before
/// the GPUI application starts and undone by [`clear_event_handlers`].
pub(crate) fn install_event_handlers(tx: async_channel::Sender<TrayCommand>) {
    let click_tx = tx.clone();
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        let should_open = matches!(
            event,
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            }
        );
        if should_open {
            let _ = click_tx.try_send(TrayCommand::OpenSettings);
        }
    }));

    let menu_tx = tx;
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        if let Some(command) = parse_menu_id(event.id.as_ref()) {
            let _ = menu_tx.try_send(command);
        }
    })));
}

/// Removes both native event handlers, e.g. after the GPUI loop exits.
pub(crate) fn clear_event_handlers() {
    TrayIconEvent::set_event_handler::<fn(TrayIconEvent)>(None);
    MenuEvent::set_event_handler(None);
}

/// One knob entry in the tray menu model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MenuKnob {
    /// Knob this entry refers to.
    pub(crate) knob: KnobId,
    /// Whether the knob is a device mixer (offers `Reset Mix`).
    pub(crate) is_mix: bool,
    /// Whether the knob (or both mix endpoints) is currently muted.
    pub(crate) muted: bool,
}

/// Plain, non-GPUI data read by the tray menu builder.
///
/// Keeping this separate from the `AppState` entity means menus can be
/// compared and rebuilt without touching GPUI state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct MenuModel {
    /// Active knobs in stable order.
    pub(crate) active: Vec<MenuKnob>,
}

impl MenuModel {
    /// Builds the menu model from the current configuration and snapshot.
    #[must_use]
    pub(crate) fn from_state(config: &AppConfig, muted: &[(KnobId, bool)]) -> Self {
        let active = KnobId::ALL
            .iter()
            .filter_map(|knob| {
                let entry = config.knob(*knob)?;
                let is_mix = matches!(&entry.role, KnobRole::DeviceMix { .. });
                match &entry.role {
                    KnobRole::Unassigned => None,
                    _ => Some(MenuKnob {
                        knob: *knob,
                        is_mix,
                        muted: muted
                            .iter()
                            .find(|(id, _)| id == knob)
                            .is_some_and(|(_, muted)| *muted),
                    }),
                }
            })
            .collect();
        Self { active }
    }
}

type IconKey = (KnobState, Option<DeviceDirection>);

/// A live tray icon plus the inputs used to render it last.
struct TraySlot {
    target: TrayTarget,
    tray: TrayIcon,
    last_key: IconKey,
    last_tooltip: String,
}

/// Owns the 1–3 native tray icons in physical left-to-right order.
pub(crate) struct TrayManager {
    slots: Vec<TraySlot>,
    model: MenuModel,
}

impl TrayManager {
    /// Creates an empty manager whose menus start with an empty model.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            slots: Vec::new(),
            model: MenuModel::default(),
        }
    }

    /// Whether at least one tray icon is currently installed.
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Synchronizes trays with the current configuration and snapshot.
    ///
    /// Creates icons for newly-assigned knobs, removes icons for knobs that
    /// became unassigned (or for the fallback once a knob is assigned), and
    /// re-renders icons/tooltips/menus in place. Returns a warning when a
    /// native tray operation fails.
    pub(crate) fn sync(
        &mut self,
        config: &AppConfig,
        snapshot: &EngineSnapshot,
        muted: &[(KnobId, bool)],
        devices: &[AudioDeviceInfo],
    ) -> Option<String> {
        let next_model = MenuModel::from_state(config, muted);
        let model_changed = self.model != next_model;
        if model_changed {
            self.model = next_model;
        }

        let desired = desired_targets(config);
        let mut warning = None;
        let mut kept = Vec::with_capacity(desired.len());

        for target in desired {
            let key = icon_key(target, snapshot, config, devices);
            let tooltip = tooltip_for(target, config, snapshot);
            if let Some(index) = self.slots.iter().position(|slot| slot.target == target) {
                let mut slot = self.slots.remove(index);
                if slot.last_key != key {
                    match icon_for(key.0, target, key.1) {
                        Ok(icon) => match slot.tray.set_icon(Some(icon)) {
                            Ok(()) => slot.last_key = key,
                            Err(error) => {
                                warning = Some(format!("Tray icon update failed: {error}"));
                            }
                        },
                        Err(error) => warning = Some(error),
                    }
                }
                if slot.last_tooltip != tooltip {
                    match slot.tray.set_tooltip(Some(&tooltip)) {
                        Ok(()) => slot.last_tooltip = tooltip,
                        Err(error) => {
                            warning = Some(format!("Tray tooltip update failed: {error}"));
                        }
                    }
                }
                if model_changed {
                    slot.tray.set_menu(Some(Box::new(build_menu(&self.model))));
                }
                kept.push(slot);
            } else {
                match self.create_tray(target, key, &tooltip) {
                    Ok(slot) => kept.push(slot),
                    Err(error) => warning = Some(error),
                }
            }
        }

        // Undesired slots are dropped here, which sends `NIM_DELETE`.
        self.slots = kept;
        warning
    }

    /// Creates a native tray icon with the shared quick-action menu.
    fn create_tray(
        &self,
        target: TrayTarget,
        key: IconKey,
        tooltip: &str,
    ) -> Result<TraySlot, String> {
        let icon = icon_for(key.0, target, key.1)?;
        let tray = TrayIconBuilder::new()
            .with_icon(icon)
            .with_tooltip(tooltip)
            .with_menu(Box::new(build_menu(&self.model)))
            .with_menu_on_left_click(false)
            .build()
            .map_err(|error| format!("Tray icon could not be created: {error}"))?;
        Ok(TraySlot {
            target,
            tray,
            last_key: key,
            last_tooltip: tooltip.to_owned(),
        })
    }

    /// Closes every tray icon deterministically.
    ///
    /// Dropping each [`TrayIcon`] immediately calls
    /// `Shell_NotifyIconW(NIM_DELETE)`, so no ghost icons remain.
    pub(crate) fn close_all(&mut self) {
        self.slots.clear();
    }
}

/// Returns the tray targets implied by a configuration.
#[must_use]
pub(crate) fn desired_targets(config: &AppConfig) -> Vec<TrayTarget> {
    let active: Vec<TrayTarget> = KnobId::ALL
        .iter()
        .filter(|knob| {
            config
                .knob(**knob)
                .is_some_and(|entry| !matches!(entry.role, KnobRole::Unassigned))
        })
        .map(|knob| TrayTarget::Knob(*knob))
        .collect();

    if active.is_empty() {
        vec![TrayTarget::Fallback]
    } else {
        active
    }
}

/// The state and accent direction used to render a tray icon.
fn icon_key(
    target: TrayTarget,
    snapshot: &EngineSnapshot,
    config: &AppConfig,
    devices: &[AudioDeviceInfo],
) -> IconKey {
    match target {
        TrayTarget::Knob(knob) => (
            snapshot
                .knob(knob)
                .copied()
                .unwrap_or(KnobState::Unassigned),
            knob_direction(config, devices, knob),
        ),
        TrayTarget::Fallback => (KnobState::Unassigned, None),
    }
}

/// Resolves a knob's endpoint direction for volume icon styling.
#[must_use]
pub(crate) fn knob_direction(
    config: &AppConfig,
    devices: &[AudioDeviceInfo],
    knob: KnobId,
) -> Option<DeviceDirection> {
    let role = &config.knob(knob)?.role;
    let target = match role {
        KnobRole::Volume { target, .. } => target,
        KnobRole::DeviceMix { .. } | KnobRole::Unassigned => return None,
    };

    match target {
        EndpointTarget::DefaultRender | EndpointTarget::DefaultCommunicationsRender => {
            Some(DeviceDirection::Render)
        }
        EndpointTarget::DefaultCapture | EndpointTarget::DefaultCommunicationsCapture => {
            Some(DeviceDirection::Capture)
        }
        EndpointTarget::ById { id } => devices
            .iter()
            .find(|device| device.id == *id)
            .map(|device| device.direction),
        EndpointTarget::ByName { name } => resolve_direction_by_name(devices, name),
    }
}

/// Resolves a `ByName` endpoint's direction using the same trimmed,
/// case-insensitive exact-then-substring matching rules as WASAPI.
fn resolve_direction_by_name(devices: &[AudioDeviceInfo], query: &str) -> Option<DeviceDirection> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return None;
    }

    let mut exact = devices
        .iter()
        .filter(|device| device.name.trim().to_lowercase() == needle);
    if let Some(first) = exact.next() {
        return exact.next().is_none().then_some(first.direction);
    }

    let mut partial = devices
        .iter()
        .filter(|device| device.name.to_lowercase().contains(&needle));
    let first = partial.next()?;
    partial.next().is_none().then_some(first.direction)
}

/// Renders one 32×32 RGBA tray icon.
fn icon_for(
    state: KnobState,
    target: TrayTarget,
    direction: Option<DeviceDirection>,
) -> Result<Icon, String> {
    let knob = match target {
        TrayTarget::Knob(knob) => knob,
        TrayTarget::Fallback => KnobId::Q11Left,
    };
    let rgba = render_knob_icon(knob, state, direction);
    Icon::from_rgba(rgba, TRAY_ICON_SIZE, TRAY_ICON_SIZE)
        .map_err(|error| format!("Tray icon could not be built: {error}"))
}

/// Returns the tooltip for a target given the current config and snapshot.
#[must_use]
pub(crate) fn tooltip_for(
    target: TrayTarget,
    config: &AppConfig,
    snapshot: &EngineSnapshot,
) -> String {
    match target {
        TrayTarget::Fallback => "Key Companion — no knobs assigned".to_owned(),
        TrayTarget::Knob(knob) => match snapshot.knob(knob).copied() {
            Some(KnobState::Volume { volume, muted }) => format!(
                "Key Companion — {knob}: {}%{}",
                volume.percent(),
                if muted { " (muted)" } else { "" }
            ),
            Some(KnobState::DeviceMix {
                balance,
                left_gain,
                right_gain,
            }) => {
                let marker = match balance.side() {
                    BalanceSide::Left => ", left",
                    BalanceSide::Right => ", right",
                    BalanceSide::Center => "",
                };
                format!(
                    "Key Companion — {knob}: L {}% / R {}%{marker}",
                    left_gain.percent(),
                    right_gain.percent()
                )
            }
            Some(KnobState::Unassigned) => format!("Key Companion — {knob}: unassigned"),
            None => {
                let assigned = config
                    .knob(knob)
                    .is_some_and(|entry| !matches!(entry.role, KnobRole::Unassigned));
                if assigned {
                    format!("Key Companion — {knob}: loading...")
                } else {
                    format!("Key Companion — {knob}: unassigned")
                }
            }
        },
    }
}

/// Builds the quick-action context menu shown by every tray icon.
#[must_use]
pub(crate) fn build_menu(model: &MenuModel) -> Menu {
    let menu = Menu::new();
    append_menu_item(
        &menu,
        &MenuItem::with_id("open", "Open Key Companion", true, None),
    );
    append_menu_item(&menu, &PredefinedMenuItem::separator());

    if model.active.is_empty() {
        append_menu_item(
            &menu,
            &MenuItem::with_id("none", "No knobs assigned", false, None),
        );
    }

    for entry in &model.active {
        let label = entry.knob.to_string();
        if entry.is_mix {
            let id = format!("reset:{}", knob_tag(entry.knob));
            append_menu_item(
                &menu,
                &MenuItem::with_id(id, format!("{label}: Reset Mix"), true, None),
            );
        }
        let id = format!("mute:{}", knob_tag(entry.knob));
        append_menu_item(
            &menu,
            &CheckMenuItem::with_id(id, format!("{label}: Mute"), true, entry.muted, None),
        );
    }

    append_menu_item(&menu, &PredefinedMenuItem::separator());
    append_menu_item(
        &menu,
        &MenuItem::with_id("refresh", "Refresh Devices", true, None),
    );
    append_menu_item(&menu, &PredefinedMenuItem::separator());
    append_menu_item(&menu, &MenuItem::with_id("quit", "Quit", true, None));
    menu
}

fn append_menu_item(menu: &Menu, item: &dyn IsMenuItem) {
    if let Err(error) = menu.append(item) {
        log::log_line(
            Level::Warn,
            &format!("failed to append tray menu item: {error}"),
        );
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use key_companion_core::config::{AppConfig, KnobRole};
    use key_companion_core::engine::{EngineSnapshot, KnobState};
    use key_companion_core::model::{
        AudioDeviceInfo, Balance, DeviceDirection, DeviceId, EndpointTarget, KnobId, Volume,
    };

    use super::{
        MenuModel, TrayCommand, TrayTarget, desired_targets, knob_direction, parse_menu_id,
        tooltip_for,
    };

    fn unassigned_config() -> AppConfig {
        let mut config = AppConfig::default();
        for knob in &mut config.knobs {
            knob.role = KnobRole::Unassigned;
        }
        config
    }

    fn snapshot_with(knob: KnobId, state: KnobState) -> EngineSnapshot {
        EngineSnapshot {
            knobs: vec![(knob, state)],
        }
    }

    #[test]
    fn desired_targets_lists_active_knobs_in_physical_order() {
        let config = AppConfig::default();
        assert_eq!(
            desired_targets(&config),
            vec![
                TrayTarget::Knob(KnobId::Q11Left),
                TrayTarget::Knob(KnobId::Q0),
                TrayTarget::Knob(KnobId::Q11Right),
            ]
        );
    }

    #[test]
    fn desired_targets_uses_one_fallback_when_everything_is_unassigned() {
        assert_eq!(
            desired_targets(&unassigned_config()),
            vec![TrayTarget::Fallback]
        );
    }

    #[test]
    fn desired_targets_skips_only_unassigned_knobs() {
        let mut config = AppConfig::default();
        config.knobs[0].role = KnobRole::Unassigned;
        assert_eq!(
            desired_targets(&config),
            vec![
                TrayTarget::Knob(KnobId::Q0),
                TrayTarget::Knob(KnobId::Q11Right),
            ]
        );
    }

    #[test]
    fn parses_every_menu_id_back_to_its_command() {
        for knob in KnobId::ALL {
            let tag = match knob {
                KnobId::Q11Left => "q11_left",
                KnobId::Q0 => "q0",
                KnobId::Q11Right => "q11_right",
            };
            assert_eq!(
                parse_menu_id(&format!("mute:{tag}")),
                Some(TrayCommand::ToggleMute(knob))
            );
            assert_eq!(
                parse_menu_id(&format!("reset:{tag}")),
                Some(TrayCommand::ResetMix(knob))
            );
        }
        assert_eq!(parse_menu_id("open"), Some(TrayCommand::OpenSettings));
        assert_eq!(parse_menu_id("refresh"), Some(TrayCommand::RefreshDevices));
        assert_eq!(parse_menu_id("quit"), Some(TrayCommand::Quit));
        assert_eq!(parse_menu_id("mute:nope"), None);
        assert_eq!(parse_menu_id("bogus"), None);
    }

    #[test]
    fn tooltips_describe_volume_mix_and_empty_states() {
        let config = AppConfig::default();
        let volume = snapshot_with(
            KnobId::Q11Left,
            KnobState::Volume {
                volume: Volume::clamped(0.72),
                muted: false,
            },
        );
        assert_eq!(
            tooltip_for(TrayTarget::Knob(KnobId::Q11Left), &config, &volume),
            "Key Companion — Q11 Left: 72%"
        );

        let muted = snapshot_with(
            KnobId::Q11Left,
            KnobState::Volume {
                volume: Volume::clamped(0.1),
                muted: true,
            },
        );
        assert!(
            tooltip_for(TrayTarget::Knob(KnobId::Q11Left), &config, &muted).contains("(muted)")
        );

        let mix = snapshot_with(
            KnobId::Q11Right,
            KnobState::DeviceMix {
                balance: Balance::clamped(-0.5),
                left_gain: Volume::clamped(1.0),
                right_gain: Volume::clamped(0.5),
            },
        );
        let text = tooltip_for(TrayTarget::Knob(KnobId::Q11Right), &config, &mix);
        assert!(text.contains("L 100% / R 50%"), "{text}");
        assert!(text.contains(", left"), "{text}");

        assert_eq!(
            tooltip_for(
                TrayTarget::Knob(KnobId::Q11Left),
                &config,
                &EngineSnapshot { knobs: Vec::new() }
            ),
            "Key Companion — Q11 Left: loading..."
        );

        assert_eq!(
            tooltip_for(
                TrayTarget::Fallback,
                &config,
                &EngineSnapshot { knobs: Vec::new() }
            ),
            "Key Companion — no knobs assigned"
        );
    }

    #[test]
    fn menu_model_includes_only_active_knobs_and_mute_flags() {
        let config = AppConfig::default();
        let model = MenuModel::from_state(&config, &[(KnobId::Q11Left, true)]);

        assert_eq!(model.active.len(), 3);
        assert_eq!(model.active[0].knob, KnobId::Q11Left);
        assert!(model.active[0].muted);
        assert_eq!(model.active[1].knob, KnobId::Q0);
        assert!(!model.active[1].is_mix);
        assert_eq!(model.active[2].knob, KnobId::Q11Right);
        assert!(model.active[2].is_mix);
    }

    #[test]
    fn knob_direction_resolves_by_name_case_insensitively_and_partially() {
        let devices = [
            AudioDeviceInfo {
                id: DeviceId::new("mic-1").unwrap(),
                name: "Microphone (USB Audio)".to_owned(),
                direction: DeviceDirection::Capture,
                is_default: true,
                is_default_communications: false,
            },
            AudioDeviceInfo {
                id: DeviceId::new("spk-1").unwrap(),
                name: "Speakers (Realtek)".to_owned(),
                direction: DeviceDirection::Render,
                is_default: true,
                is_default_communications: false,
            },
        ];

        let mut config = AppConfig::default();
        if let Some(knob) = config.knob_mut(KnobId::Q0) {
            knob.role = KnobRole::Volume {
                target: EndpointTarget::ByName {
                    name: "  microphone ".to_owned(),
                },
                step: 0.02,
                press_mutes: true,
            };
        }
        assert_eq!(
            knob_direction(&config, &devices, KnobId::Q0),
            Some(DeviceDirection::Capture)
        );
    }
}
