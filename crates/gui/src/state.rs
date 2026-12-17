//! Shared GPUI application state and pure configuration helpers.

use std::path::PathBuf;

use gpui_kit::{Context, WindowHandle};
use key_companion_core::config::{
    AppConfig, EncoderKeymap, FunctionKey, InputConfig, KnobConfig, KnobRole, MixCeiling,
};
use key_companion_core::engine::{EngineSnapshot, KnobState};
use key_companion_core::model::{
    AudioDeviceInfo, DeviceDirection, EndpointTarget, HidDeviceId, HidDeviceInfo, KnobId, Volume,
};

use crate::runtime::{RuntimeEvent, RuntimeHandle};
use crate::tray::{TrayManager, knob_direction};
use crate::window::MainWindow;

/// Which face of a device-mix knob is being configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MixSide {
    /// The endpoint kept at full level when turning left.
    Left,
    /// The endpoint kept at full level when turning right.
    Right,
}

/// Which input backend is active in the settings window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputBackendChoice {
    /// Phase 1: low-level Windows keyboard hook (`F13`–`F24`).
    KeyboardHook,
    /// Phase 2: direct 32-byte QMK Raw HID (`0xFF60:0x61`).
    RawHid,
}

/// The three coarse roles shown as pills on a knob card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RoleChoice {
    /// Control one endpoint's volume.
    Volume,
    /// Crossfade two endpoints.
    DeviceMix,
    /// Do nothing.
    Unassigned,
}

/// One of the three keybindings for an encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeySlot {
    /// Counter-clockwise.
    Ccw,
    /// Clockwise.
    Cw,
    /// Press.
    Press,
}

impl KeySlot {
    /// Human-readable label.
    #[must_use]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Ccw => "CCW",
            Self::Cw => "CW",
            Self::Press => "Press",
        }
    }
}

/// Identifies an inline picker that is currently expanded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PickerKey {
    /// Volume endpoint for a knob.
    VolumeTarget(KnobId),
    /// Left endpoint for a device mix.
    MixLeft(KnobId),
    /// Right endpoint for a device mix.
    MixRight(KnobId),
    /// Mix ceiling.
    Ceiling(KnobId),
    /// A function-key binding.
    Key(KnobId, KeySlot),
}

/// A selectable audio endpoint with a display label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeviceOption {
    /// Label shown in the picker list.
    pub(crate) label: String,
    /// Target written into the configuration.
    pub(crate) target: EndpointTarget,
}

/// All shared application state, owned by one GPUI entity.
pub(crate) struct AppState {
    /// Last configuration the user is editing.
    pub(crate) config: AppConfig,
    /// Most recent `KeyboardHook` keymap, preserved across backend toggles so
    /// switching to Raw HID and back restores any customized F-key bindings.
    last_keyboard_hook: InputConfig,
    /// Live engine snapshot.
    pub(crate) snapshot: EngineSnapshot,
    /// Per-knob mute state, for tray checkmarks.
    pub(crate) muted: Vec<(KnobId, bool)>,
    /// Active Windows audio endpoints.
    pub(crate) devices: Vec<AudioDeviceInfo>,
    /// Connected USB HID devices.
    pub(crate) hid_devices: Vec<HidDeviceInfo>,
    /// Last non-fatal problem, or `None`.
    pub(crate) warning: Option<String>,
    /// Where configuration is loaded from and auto-saved to.
    pub(crate) config_path: PathBuf,
    /// Where runtime diagnostics are logged.
    pub(crate) log_path: PathBuf,
    /// Whether Key Companion is registered to launch at Windows login.
    pub(crate) autostart: bool,
    /// The open settings window, if any.
    pub(crate) window: Option<WindowHandle<MainWindow>>,
    /// Command channel to the audio/input worker.
    pub(crate) runtime: RuntimeHandle,
    /// Expanded inline picker, if any.
    pub(crate) open_picker: Option<PickerKey>,
    /// The 1–3 live tray icons.
    pub(crate) tray_manager: TrayManager,
}

impl AppState {
    /// Builds the initial state before the first runtime event arrives.
    #[must_use]
    pub(crate) fn new(
        config: AppConfig,
        config_path: PathBuf,
        log_path: PathBuf,
        autostart: bool,
        runtime: RuntimeHandle,
        warning: Option<String>,
    ) -> Self {
        let last_keyboard_hook = match &config.input {
            InputConfig::KeyboardHook { .. } => config.input.clone(),
            InputConfig::RawHid => InputConfig::default_keyboard_hook(),
        };
        Self {
            config,
            last_keyboard_hook,
            snapshot: EngineSnapshot { knobs: Vec::new() },
            muted: Vec::new(),
            devices: Vec::new(),
            hid_devices: Vec::new(),
            warning,
            config_path,
            log_path,
            autostart,
            window: None,
            runtime,
            open_picker: None,
            tray_manager: TrayManager::new(),
        }
    }

    /// Applies a worker event and refreshes the tray icons.
    pub(crate) fn handle_runtime_event(&mut self, event: RuntimeEvent, cx: &mut Context<Self>) {
        match event {
            RuntimeEvent::Loaded {
                snapshot,
                muted,
                devices,
                hid,
                warning,
            } => {
                self.snapshot = snapshot;
                self.muted = muted;
                self.devices = devices;
                self.hid_devices = hid;
                self.warning = warning;
            }
            RuntimeEvent::Snapshot { snapshot, muted } => {
                self.snapshot = snapshot;
                self.muted = muted;
            }
            RuntimeEvent::Devices(devices) => self.devices = devices,
            RuntimeEvent::Hid(hid) => self.hid_devices = hid,
            RuntimeEvent::Config {
                config,
                snapshot,
                muted,
                warning,
            } => {
                if matches!(&config.input, InputConfig::KeyboardHook { .. }) {
                    self.last_keyboard_hook = config.input.clone();
                }
                self.config = config;
                self.snapshot = snapshot;
                self.muted = muted;
                self.warning = warning;
            }
            RuntimeEvent::Warning(message) => self.warning = Some(message),
        }

        self.sync_trays();
        cx.notify();
    }

    /// Rebuilds tray icons, tooltips, and menus from current state.
    pub(crate) fn sync_trays(&mut self) {
        let Self {
            tray_manager,
            config,
            snapshot,
            muted,
            devices,
            warning,
            ..
        } = self;
        if let Some(error) = tray_manager.sync(config, snapshot, muted, devices)
            && warning.is_none()
        {
            *warning = Some(error);
        }
    }

    /// Closes the trays and worker, then exits GPUI.
    pub(crate) fn quit(&mut self, cx: &mut Context<Self>) {
        self.tray_manager.close_all();
        self.runtime.shutdown();
        cx.quit();
    }

    /// Toggles an inline picker.
    pub(crate) fn toggle_picker(&mut self, picker: PickerKey, cx: &mut Context<Self>) {
        self.open_picker = if self.open_picker == Some(picker) {
            None
        } else {
            Some(picker)
        };
        cx.notify();
    }

    /// Applies a configuration edit, validates it, and auto-saves through the
    /// worker when valid.
    pub(crate) fn edit_config(
        &mut self,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut AppConfig) -> bool,
    ) {
        let mut candidate = self.config.clone();
        let changed = edit(&mut candidate);
        self.open_picker = None;
        if !changed {
            cx.notify();
            return;
        }

        match candidate.validate() {
            Ok(()) => {
                if matches!(&candidate.input, InputConfig::KeyboardHook { .. }) {
                    self.last_keyboard_hook = candidate.input.clone();
                }
                self.config = candidate.clone();
                self.runtime.apply_config(candidate);
                self.sync_trays();
            }
            Err(error) => {
                self.warning = Some(error.to_string());
            }
        }
        cx.notify();
    }

    /// Switches a knob between Volume / Device Mix / Unassigned.
    pub(crate) fn set_role(&mut self, knob: KnobId, choice: RoleChoice, cx: &mut Context<Self>) {
        self.edit_config(cx, |config| set_role_in_config(config, knob, choice));
    }

    /// Selects a volume endpoint.
    pub(crate) fn choose_volume_target(
        &mut self,
        knob: KnobId,
        target: EndpointTarget,
        cx: &mut Context<Self>,
    ) {
        self.edit_config(cx, |config| {
            set_volume_target_in_config(config, knob, target)
        });
    }

    /// Selects one side of a device mix.
    pub(crate) fn choose_mix_target(
        &mut self,
        knob: KnobId,
        side: MixSide,
        target: EndpointTarget,
        cx: &mut Context<Self>,
    ) {
        self.edit_config(cx, |config| {
            set_mix_target_in_config(config, knob, side, target)
        });
    }

    /// Links a mix ceiling to another volume knob.
    pub(crate) fn choose_ceiling_linked(&mut self, knob: KnobId, cx: &mut Context<Self>) {
        self.edit_config(cx, |config| set_ceiling_linked_in_config(config, knob));
    }

    /// Switches a mix ceiling to a fixed percentage.
    pub(crate) fn choose_ceiling_fixed(&mut self, knob: KnobId, cx: &mut Context<Self>) {
        self.edit_config(cx, |config| set_ceiling_fixed_in_config(config, knob));
    }

    /// Adjusts a fixed mix ceiling by a percentage delta.
    pub(crate) fn adjust_fixed_ceiling(
        &mut self,
        knob: KnobId,
        delta_percent: i8,
        cx: &mut Context<Self>,
    ) {
        self.edit_config(cx, |config| {
            adjust_fixed_ceiling_in_config(config, knob, delta_percent)
        });
    }

    /// Selects a step size.
    pub(crate) fn choose_step(&mut self, knob: KnobId, step: f32, cx: &mut Context<Self>) {
        self.edit_config(cx, |config| set_step_in_config(config, knob, step));
    }

    /// Selects one of the `F13`–`F24` bindings.
    pub(crate) fn choose_key(
        &mut self,
        knob: KnobId,
        slot: KeySlot,
        key: FunctionKey,
        cx: &mut Context<Self>,
    ) {
        self.edit_config(cx, |config| set_key_in_config(config, knob, slot, key));
    }

    /// Toggles a HID device in `selected_hid_devices`.
    pub(crate) fn toggle_hid(&mut self, device: HidDeviceId, cx: &mut Context<Self>) {
        self.edit_config(cx, |config| toggle_hid_in_config(config, device));
    }

    /// Switches between Keyboard Hook (`F13`–`F24`) and QMK Raw HID (`0xFF60:0x61`).
    pub(crate) fn set_input_backend(&mut self, choice: InputBackendChoice, cx: &mut Context<Self>) {
        let fallback_hook = self.last_keyboard_hook.clone();
        self.edit_config(cx, |config| {
            set_input_backend_in_config(config, choice, &fallback_hook)
        });
    }

    /// Nudges a volume knob by one configured step.
    pub(crate) fn nudge_volume(&self, knob: KnobId, direction: f32) {
        if let Some(step) = knob_step_from_config(&self.config, knob) {
            self.runtime.adjust_volume(knob, direction * step);
        }
    }

    /// Nudges a mix balance by one configured step.
    pub(crate) fn nudge_balance(&self, knob: KnobId, direction: f32) {
        if let Some(step) = knob_step_from_config(&self.config, knob) {
            self.runtime.adjust_balance(knob, direction * step);
        }
    }

    /// Recenters a device mix.
    pub(crate) fn reset_mix(&self, knob: KnobId) {
        self.runtime.reset_mix(knob);
    }

    /// Toggles mute for a knob.
    pub(crate) fn toggle_mute(&self, knob: KnobId) {
        self.runtime.toggle_mute(knob);
    }

    /// Refreshes audio and HID device lists.
    pub(crate) fn refresh_devices(&self) {
        self.runtime.refresh_devices();
        self.runtime.refresh_hid();
    }

    /// Toggles launching Key Companion automatically at Windows login.
    pub(crate) fn toggle_autostart(&mut self, cx: &mut Context<Self>) {
        let next = !self.autostart;
        match key_companion_win::set_autostart_enabled(next) {
            Ok(()) => {
                self.autostart = next;
                self.warning = None;
                crate::log::log_line(
                    "INFO",
                    &format!(
                        "launch at Windows login {}",
                        if next { "enabled" } else { "disabled" }
                    ),
                );
            }
            Err(error) => {
                let message = format!("Could not update Windows startup setting: {error}");
                crate::log::log_line("WARN", &message);
                self.warning = Some(message);
            }
        }
        cx.notify();
    }

    /// Returns the live state of a knob.
    #[must_use]
    pub(crate) fn knob_state(&self, knob: KnobId) -> KnobState {
        self.snapshot
            .knob(knob)
            .copied()
            .unwrap_or(KnobState::Unassigned)
    }

    /// Whether a knob is currently muted.
    #[must_use]
    pub(crate) fn is_muted(&self, knob: KnobId) -> bool {
        self.muted
            .iter()
            .find(|(id, _)| *id == knob)
            .is_some_and(|(_, muted)| *muted)
    }

    /// Resolves the icon accent direction for a knob.
    #[must_use]
    pub(crate) fn knob_direction(&self, knob: KnobId) -> Option<DeviceDirection> {
        knob_direction(&self.config, &self.devices, knob)
    }
}

/// Returns a knob's configuration entry.
#[must_use]
pub(crate) fn knob_config(config: &AppConfig, knob: KnobId) -> Option<&KnobConfig> {
    config.knobs.iter().find(|entry| entry.id == knob)
}

/// Returns whether a knob is assigned to something.
#[must_use]
pub(crate) fn is_knob_active(config: &AppConfig, knob: KnobId) -> bool {
    knob_config(config, knob).is_some_and(|entry| !matches!(&entry.role, KnobRole::Unassigned))
}

/// Maps a role to its pill choice.
#[must_use]
pub(crate) fn role_choice(role: &KnobRole) -> RoleChoice {
    match role {
        KnobRole::Volume { .. } => RoleChoice::Volume,
        KnobRole::DeviceMix { .. } => RoleChoice::DeviceMix,
        KnobRole::Unassigned => RoleChoice::Unassigned,
    }
}

/// Applies a role choice, preserving settings when the role is unchanged.
pub(crate) fn set_role_in_config(config: &mut AppConfig, knob: KnobId, choice: RoleChoice) -> bool {
    let current = knob_config(config, knob).map(|entry| entry.role.clone());
    if current
        .as_ref()
        .is_some_and(|role| role_choice(role) == choice)
    {
        return false;
    }
    if current.is_none() && choice == RoleChoice::Unassigned {
        return false;
    }

    let role = match (choice, current) {
        (RoleChoice::Volume, Some(KnobRole::Volume { .. }))
        | (RoleChoice::DeviceMix, Some(KnobRole::DeviceMix { .. })) => return false,
        (RoleChoice::Volume, _) => KnobRole::Volume {
            target: EndpointTarget::DefaultRender,
            step: 0.02,
            press_mutes: true,
        },
        (RoleChoice::DeviceMix, _) => KnobRole::DeviceMix {
            left: EndpointTarget::DefaultRender,
            right: EndpointTarget::DefaultCommunicationsRender,
            step: 0.05,
            ceiling: default_mix_ceiling(config, knob),
            press_resets: true,
        },
        (RoleChoice::Unassigned, _) => KnobRole::Unassigned,
    };

    upsert_knob(config, knob, role)
}

/// Returns the default ceiling for a new device-mix knob.
#[must_use]
pub(crate) fn default_mix_ceiling(config: &AppConfig, knob: KnobId) -> MixCeiling {
    config
        .knobs
        .iter()
        .find(|entry| entry.id != knob && matches!(&entry.role, KnobRole::Volume { .. }))
        .map_or(
            MixCeiling::Fixed {
                volume: Volume::clamped(0.8),
            },
            |entry| MixCeiling::Knob { knob: entry.id },
        )
}

/// Inserts or replaces a knob entry.
fn upsert_knob(config: &mut AppConfig, knob: KnobId, role: KnobRole) -> bool {
    if let Some(entry) = config.knobs.iter_mut().find(|entry| entry.id == knob) {
        if entry.role == role {
            return false;
        }
        entry.role = role;
    } else {
        config.knobs.push(KnobConfig { id: knob, role });
    }
    true
}

/// Sets the volume endpoint for a volume knob.
pub(crate) fn set_volume_target_in_config(
    config: &mut AppConfig,
    knob: KnobId,
    target: EndpointTarget,
) -> bool {
    let Some(entry) = config.knobs.iter_mut().find(|entry| entry.id == knob) else {
        return false;
    };
    let KnobRole::Volume {
        target: current, ..
    } = &mut entry.role
    else {
        return false;
    };
    if *current == target {
        return false;
    }
    *current = target;
    true
}

/// Sets one endpoint of a device mix.
pub(crate) fn set_mix_target_in_config(
    config: &mut AppConfig,
    knob: KnobId,
    side: MixSide,
    target: EndpointTarget,
) -> bool {
    let Some(entry) = config.knobs.iter_mut().find(|entry| entry.id == knob) else {
        return false;
    };
    let KnobRole::DeviceMix { left, right, .. } = &mut entry.role else {
        return false;
    };
    let slot = match side {
        MixSide::Left => left,
        MixSide::Right => right,
    };
    if *slot == target {
        return false;
    }
    *slot = target;
    true
}

/// Links the mix ceiling to another volume knob.
pub(crate) fn set_ceiling_linked_in_config(config: &mut AppConfig, knob: KnobId) -> bool {
    if let Some(KnobRole::DeviceMix {
        ceiling: MixCeiling::Knob { knob: master },
        ..
    }) = knob_config(config, knob).map(|entry| &entry.role)
        && *master != knob
        && config
            .knobs
            .iter()
            .any(|entry| entry.id == *master && matches!(&entry.role, KnobRole::Volume { .. }))
    {
        return false;
    }

    let Some(master) = config
        .knobs
        .iter()
        .find(|entry| entry.id != knob && matches!(&entry.role, KnobRole::Volume { .. }))
        .map(|entry| entry.id)
    else {
        return false;
    };
    set_ceiling_in_config(config, knob, MixCeiling::Knob { knob: master })
}

/// Switches the mix ceiling to a fixed percentage.
pub(crate) fn set_ceiling_fixed_in_config(config: &mut AppConfig, knob: KnobId) -> bool {
    let volume = match knob_config(config, knob).map(|entry| &entry.role) {
        Some(KnobRole::DeviceMix {
            ceiling: MixCeiling::Fixed { volume },
            ..
        }) => *volume,
        _ => Volume::clamped(0.8),
    };
    set_ceiling_in_config(config, knob, MixCeiling::Fixed { volume })
}

/// Applies a [`MixCeiling`] to a device-mix knob.
fn set_ceiling_in_config(config: &mut AppConfig, knob: KnobId, ceiling: MixCeiling) -> bool {
    let Some(entry) = config.knobs.iter_mut().find(|entry| entry.id == knob) else {
        return false;
    };
    let KnobRole::DeviceMix {
        ceiling: current, ..
    } = &mut entry.role
    else {
        return false;
    };
    if *current == ceiling {
        return false;
    }
    *current = ceiling;
    true
}

/// Adjusts a fixed mix ceiling by a percentage delta.
pub(crate) fn adjust_fixed_ceiling_in_config(
    config: &mut AppConfig,
    knob: KnobId,
    delta_percent: i8,
) -> bool {
    let Some(entry) = config.knobs.iter_mut().find(|entry| entry.id == knob) else {
        return false;
    };
    let KnobRole::DeviceMix {
        ceiling: MixCeiling::Fixed { volume },
        ..
    } = &mut entry.role
    else {
        return false;
    };
    let next = Volume::clamped(volume.as_f32() + f32::from(delta_percent) / 100.0);
    if next == *volume {
        return false;
    }
    *volume = next;
    true
}

/// Returns the linked master knob for a device mix, if any.
#[must_use]
pub(crate) fn linked_master(config: &AppConfig, knob: KnobId) -> Option<KnobId> {
    match knob_config(config, knob).map(|entry| &entry.role) {
        Some(KnobRole::DeviceMix {
            ceiling: MixCeiling::Knob { knob: master },
            ..
        }) => Some(*master),
        _ => None,
    }
}

/// Sets the step size for a knob.
pub(crate) fn set_step_in_config(config: &mut AppConfig, knob: KnobId, step: f32) -> bool {
    let Some(entry) = config.knobs.iter_mut().find(|entry| entry.id == knob) else {
        return false;
    };
    let current = match &mut entry.role {
        KnobRole::Volume { step: current, .. } | KnobRole::DeviceMix { step: current, .. } => {
            current
        }
        KnobRole::Unassigned => return false,
    };
    if (*current - step).abs() < f32::EPSILON {
        return false;
    }
    *current = step;
    true
}

/// Returns a knob's configured step, if it has one.
#[must_use]
pub(crate) fn knob_step_from_config(config: &AppConfig, knob: KnobId) -> Option<f32> {
    match knob_config(config, knob).map(|entry| &entry.role) {
        Some(KnobRole::Volume { step, .. } | KnobRole::DeviceMix { step, .. }) => Some(*step),
        Some(KnobRole::Unassigned) | None => None,
    }
}

/// Every selectable function key.
#[must_use]
pub(crate) fn all_function_keys() -> [FunctionKey; 12] {
    [
        FunctionKey::F13,
        FunctionKey::F14,
        FunctionKey::F15,
        FunctionKey::F16,
        FunctionKey::F17,
        FunctionKey::F18,
        FunctionKey::F19,
        FunctionKey::F20,
        FunctionKey::F21,
        FunctionKey::F22,
        FunctionKey::F23,
        FunctionKey::F24,
    ]
}

/// Returns the keymap for a knob, if the input backend has one.
pub(crate) fn keymap_for(config: &AppConfig, knob: KnobId) -> Option<EncoderKeymap> {
    let InputConfig::KeyboardHook {
        q11_left,
        q11_right,
        q0,
    } = &config.input
    else {
        return None;
    };
    Some(match knob {
        KnobId::Q11Left => *q11_left,
        KnobId::Q11Right => *q11_right,
        KnobId::Q0 => *q0,
    })
}

/// Returns one keybinding for a knob.
#[must_use]
pub(crate) fn key_for(config: &AppConfig, knob: KnobId, slot: KeySlot) -> Option<FunctionKey> {
    let map = keymap_for(config, knob)?;
    Some(match slot {
        KeySlot::Ccw => map.ccw,
        KeySlot::Cw => map.cw,
        KeySlot::Press => map.press,
    })
}

/// Sets one keybinding for a knob.
pub(crate) fn set_key_in_config(
    config: &mut AppConfig,
    knob: KnobId,
    slot: KeySlot,
    key: FunctionKey,
) -> bool {
    let InputConfig::KeyboardHook {
        q11_left,
        q11_right,
        q0,
    } = &mut config.input
    else {
        return false;
    };
    let map = match knob {
        KnobId::Q11Left => q11_left,
        KnobId::Q11Right => q11_right,
        KnobId::Q0 => q0,
    };
    let current = match slot {
        KeySlot::Ccw => &mut map.ccw,
        KeySlot::Cw => &mut map.cw,
        KeySlot::Press => &mut map.press,
    };
    if *current == key {
        return false;
    }
    *current = key;
    true
}

/// Toggles a HID device in the persisted selection.
pub(crate) fn toggle_hid_in_config(config: &mut AppConfig, device: HidDeviceId) -> bool {
    if let Some(index) = config
        .selected_hid_devices
        .iter()
        .position(|selected| *selected == device)
    {
        config.selected_hid_devices.remove(index);
    } else {
        config.selected_hid_devices.push(device);
    }
    true
}

/// Switches `config.input` between `KeyboardHook` and `RawHid`.
///
/// When switching back to `KeyboardHook`, restores `fallback_hook` (if it is a
/// `KeyboardHook` variant) or falls back to [`InputConfig::default_keyboard_hook`].
pub(crate) fn set_input_backend_in_config(
    config: &mut AppConfig,
    choice: InputBackendChoice,
    fallback_hook: &InputConfig,
) -> bool {
    match (choice, &config.input) {
        (InputBackendChoice::KeyboardHook, InputConfig::KeyboardHook { .. })
        | (InputBackendChoice::RawHid, InputConfig::RawHid) => false,
        (InputBackendChoice::RawHid, InputConfig::KeyboardHook { .. }) => {
            config.input = InputConfig::RawHid;
            true
        }
        (InputBackendChoice::KeyboardHook, InputConfig::RawHid) => {
            config.input = match fallback_hook {
                InputConfig::KeyboardHook { .. } => fallback_hook.clone(),
                InputConfig::RawHid => InputConfig::default_keyboard_hook(),
            };
            true
        }
    }
}

/// Returns whether a HID device is selected.
#[must_use]
pub(crate) fn is_hid_selected(config: &AppConfig, device: &HidDeviceInfo) -> bool {
    config.selected_hid_devices.contains(&device.id())
}

/// The four well-known Windows endpoint roles, in display order.
#[must_use]
pub(crate) fn default_device_options() -> Vec<DeviceOption> {
    vec![
        DeviceOption {
            label: "Default Audio (Playback)".to_owned(),
            target: EndpointTarget::DefaultRender,
        },
        DeviceOption {
            label: "Default Comms (Playback)".to_owned(),
            target: EndpointTarget::DefaultCommunicationsRender,
        },
        DeviceOption {
            label: "Default Mic (Recording)".to_owned(),
            target: EndpointTarget::DefaultCapture,
        },
        DeviceOption {
            label: "Default Comms Mic (Recording)".to_owned(),
            target: EndpointTarget::DefaultCommunicationsCapture,
        },
    ]
}

/// Builds the full picker list: role defaults followed by live endpoints.
#[must_use]
pub(crate) fn device_options(devices: &[AudioDeviceInfo]) -> Vec<DeviceOption> {
    let mut options = default_device_options();
    options.extend(devices.iter().map(|device| DeviceOption {
        label: format!("{} — {}", device.name, direction_label(device.direction)),
        target: EndpointTarget::ById {
            id: device.id.clone(),
        },
    }));
    options
}

/// Human-readable label for a direction.
#[must_use]
pub(crate) const fn direction_label(direction: DeviceDirection) -> &'static str {
    match direction {
        DeviceDirection::Render => "Playback",
        DeviceDirection::Capture => "Recording",
    }
}

/// Resolves a target into a display label.
#[must_use]
pub(crate) fn target_label(target: &EndpointTarget, devices: &[AudioDeviceInfo]) -> String {
    match target {
        EndpointTarget::DefaultRender => "Default Audio".to_owned(),
        EndpointTarget::DefaultCommunicationsRender => "Default Comms".to_owned(),
        EndpointTarget::DefaultCapture => "Default Mic".to_owned(),
        EndpointTarget::DefaultCommunicationsCapture => "Default Comms Mic".to_owned(),
        EndpointTarget::ById { id } => devices.iter().find(|device| device.id == *id).map_or_else(
            || format!("Device {}", id.as_str()),
            |device| device.name.clone(),
        ),
        EndpointTarget::ByName { name } => name.clone(),
    }
}

/// Human-readable label for a step size.
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn step_label(step: f32) -> String {
    format!("{}%", (step * 100.0).round() as i32)
}

/// The selectable step sizes.
pub(crate) const STEP_CHOICES: [(f32, &str); 4] =
    [(0.01, "1%"), (0.02, "2%"), (0.05, "5%"), (0.10, "10%")];

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use key_companion_core::config::{AppConfig, FunctionKey, KnobRole, MixCeiling};
    use key_companion_core::model::{DeviceId, EndpointTarget, HidDeviceId, KnobId};

    use super::{
        DeviceOption, InputBackendChoice, KeySlot, MixSide, RoleChoice, device_options,
        is_hid_selected, linked_master, role_choice, set_input_backend_in_config,
        set_key_in_config, set_mix_target_in_config, set_role_in_config, set_step_in_config,
        target_label, toggle_hid_in_config,
    };

    #[test]
    fn role_choice_maps_every_role() {
        let config = AppConfig::default();
        assert_eq!(role_choice(&config.knobs[0].role), RoleChoice::Volume);
        assert_eq!(role_choice(&config.knobs[1].role), RoleChoice::Volume);
        assert_eq!(role_choice(&config.knobs[2].role), RoleChoice::DeviceMix);
        assert_eq!(role_choice(&KnobRole::Unassigned), RoleChoice::Unassigned);
    }

    #[test]
    fn switching_role_preserves_defaults_and_adds_missing_knobs() {
        let mut config = AppConfig {
            knobs: Vec::new(),
            ..AppConfig::default()
        };

        assert!(set_role_in_config(
            &mut config,
            KnobId::Q0,
            RoleChoice::Volume
        ));
        assert_eq!(config.knobs.len(), 1);
        match &config.knobs[0].role {
            KnobRole::Volume { step, .. } => assert!((*step - 0.02).abs() < 1e-6),
            other => panic!("unexpected role: {other:?}"),
        }

        assert!(!set_role_in_config(
            &mut config,
            KnobId::Q0,
            RoleChoice::Volume
        ));
    }

    #[test]
    fn new_mix_links_to_an_existing_volume_knob() {
        let mut config = AppConfig::default();
        config.knobs.clear();
        set_role_in_config(&mut config, KnobId::Q11Left, RoleChoice::Volume);
        set_role_in_config(&mut config, KnobId::Q11Right, RoleChoice::DeviceMix);

        assert_eq!(
            linked_master(&config, KnobId::Q11Right),
            Some(KnobId::Q11Left)
        );
    }

    #[test]
    fn new_mix_uses_a_fixed_ceiling_without_a_volume_knob() {
        let mut config = AppConfig::default();
        config.knobs.clear();
        set_role_in_config(&mut config, KnobId::Q11Right, RoleChoice::DeviceMix);
        let entry = config
            .knobs
            .iter()
            .find(|entry| entry.id == KnobId::Q11Right)
            .unwrap();
        assert!(matches!(
            entry.role,
            KnobRole::DeviceMix {
                ceiling: MixCeiling::Fixed { .. },
                ..
            }
        ));
    }

    #[test]
    fn mix_targets_and_steps_update() {
        let mut config = AppConfig::default();
        assert!(set_mix_target_in_config(
            &mut config,
            KnobId::Q11Right,
            MixSide::Left,
            EndpointTarget::ByName {
                name: "Speakers".to_owned()
            }
        ));
        assert!(set_step_in_config(&mut config, KnobId::Q11Right, 0.1));
        assert!(!set_step_in_config(&mut config, KnobId::Q11Right, 0.1));
    }

    #[test]
    fn keybindings_update_only_for_keyboard_hook_configs() {
        let mut config = AppConfig::default();
        assert!(set_key_in_config(
            &mut config,
            KnobId::Q0,
            KeySlot::Press,
            FunctionKey::F24
        ));
        assert!(!set_key_in_config(
            &mut config,
            KnobId::Q0,
            KeySlot::Press,
            FunctionKey::F24
        ));

        config.input = key_companion_core::config::InputConfig::RawHid;
        assert!(!set_key_in_config(
            &mut config,
            KnobId::Q0,
            KeySlot::Press,
            FunctionKey::F23
        ));
    }

    #[test]
    fn hid_selection_toggles_and_is_visible() {
        let mut config = AppConfig::default();
        let device = key_companion_core::model::HidDeviceInfo {
            vendor_id: 0x3434,
            product_id: 0x0A11,
            manufacturer: "Keychron".to_owned(),
            product: "Keychron Q11".to_owned(),
            has_raw_hid: true,
            interface_count: 3,
        };
        assert!(!is_hid_selected(&config, &device));
        assert!(toggle_hid_in_config(&mut config, device.id()));
        assert!(is_hid_selected(&config, &device));
        assert!(toggle_hid_in_config(&mut config, device.id()));
        assert!(!is_hid_selected(&config, &device));
    }

    #[test]
    fn device_options_start_with_defaults_and_append_live_devices() {
        let devices = vec![key_companion_core::model::AudioDeviceInfo {
            id: DeviceId::new("render-1").unwrap(),
            name: "Speakers".to_owned(),
            direction: key_companion_core::model::DeviceDirection::Render,
            is_default: true,
            is_default_communications: false,
        }];
        let options: Vec<DeviceOption> = device_options(&devices);
        assert_eq!(options.len(), 5);
        assert_eq!(options[0].target, EndpointTarget::DefaultRender);
        assert_eq!(
            options[3].target,
            EndpointTarget::DefaultCommunicationsCapture
        );
        assert_eq!(options[4].label, "Speakers — Playback");
    }

    #[test]
    fn target_labels_resolve_defaults_and_live_devices() {
        let devices = vec![key_companion_core::model::AudioDeviceInfo {
            id: DeviceId::new("render-1").unwrap(),
            name: "Speakers".to_owned(),
            direction: key_companion_core::model::DeviceDirection::Render,
            is_default: true,
            is_default_communications: false,
        }];
        assert_eq!(
            target_label(&EndpointTarget::DefaultRender, &devices),
            "Default Audio"
        );
        assert_eq!(
            target_label(
                &EndpointTarget::ById {
                    id: DeviceId::new("render-1").unwrap()
                },
                &devices
            ),
            "Speakers"
        );
        assert_eq!(
            target_label(
                &EndpointTarget::ByName {
                    name: "Mic".to_owned()
                },
                &devices
            ),
            "Mic"
        );
    }

    #[test]
    fn hid_device_id_order_matches_selection_order() {
        let config = AppConfig {
            selected_hid_devices: vec![HidDeviceId {
                vendor_id: 1,
                product_id: 2,
            }],
            ..AppConfig::default()
        };
        assert_eq!(config.selected_hid_devices.len(), 1);
    }

    #[test]
    fn switching_input_backend_toggles_cleanly_and_restores_keymaps() {
        let mut config = AppConfig::default();
        assert!(set_key_in_config(
            &mut config,
            KnobId::Q0,
            KeySlot::Press,
            FunctionKey::F24
        ));
        let saved_hook = config.input.clone();

        // Choosing the already-active backend is a no-op.
        assert!(!set_input_backend_in_config(
            &mut config,
            InputBackendChoice::KeyboardHook,
            &saved_hook
        ));

        // Toggle to Raw HID.
        assert!(set_input_backend_in_config(
            &mut config,
            InputBackendChoice::RawHid,
            &saved_hook
        ));
        assert_eq!(
            config.input,
            key_companion_core::config::InputConfig::RawHid
        );

        // Choosing Raw HID again is a no-op.
        assert!(!set_input_backend_in_config(
            &mut config,
            InputBackendChoice::RawHid,
            &saved_hook
        ));

        // Toggle back to Keyboard Hook and verify custom F24 keymap was restored.
        assert!(set_input_backend_in_config(
            &mut config,
            InputBackendChoice::KeyboardHook,
            &saved_hook
        ));
        assert_eq!(config.input, saved_hook);
    }
}
