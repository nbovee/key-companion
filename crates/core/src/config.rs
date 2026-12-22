//! Validated, human-editable TOML configuration.

use std::collections::HashSet;
use std::fmt;
use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::model::{EndpointTarget, HidDeviceId, KnobId, Volume};

/// Default per-detent volume step (`2%`).
pub const DEFAULT_VOLUME_STEP: f32 = 0.02;

/// Default per-detent device-mix balance step (`5%`).
pub const DEFAULT_MIX_STEP: f32 = 0.05;

/// Default fixed device-mix ceiling percentage (`80%`).
pub const DEFAULT_FIXED_CEILING_PERCENT: u8 = 80;

/// A function key that can be bound to an encoder direction or press.
///
/// Only `F13`..=`F24` are supported because they are rarely present on physical
/// keyboards and can therefore be repurposed without stealing normal shortcuts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FunctionKey {
    /// `F13`
    F13,
    /// `F14`
    F14,
    /// `F15`
    F15,
    /// `F16`
    F16,
    /// `F17`
    F17,
    /// `F18`
    F18,
    /// `F19`
    F19,
    /// `F20`
    F20,
    /// `F21`
    F21,
    /// `F22`
    F22,
    /// `F23`
    F23,
    /// `F24`
    F24,
}

impl FunctionKey {
    /// Every supported function key, in ascending `F13`..=`F24` order.
    pub const ALL: [Self; 12] = [
        Self::F13,
        Self::F14,
        Self::F15,
        Self::F16,
        Self::F17,
        Self::F18,
        Self::F19,
        Self::F20,
        Self::F21,
        Self::F22,
        Self::F23,
        Self::F24,
    ];

    /// Returns the Windows virtual-key code (`VK_F13`..=`VK_F24`, `0x7C`..=`0x87`).
    #[must_use]
    pub const fn vk_code(self) -> u16 {
        match self {
            Self::F13 => 0x7C,
            Self::F14 => 0x7D,
            Self::F15 => 0x7E,
            Self::F16 => 0x7F,
            Self::F17 => 0x80,
            Self::F18 => 0x81,
            Self::F19 => 0x82,
            Self::F20 => 0x83,
            Self::F21 => 0x84,
            Self::F22 => 0x85,
            Self::F23 => 0x86,
            Self::F24 => 0x87,
        }
    }
}

impl fmt::Display for FunctionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

/// Key assignments for a single encoder: counter-clockwise, clockwise, and press.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncoderKeymap {
    /// Key emitted when the encoder turns counter-clockwise.
    pub ccw: FunctionKey,
    /// Key emitted when the encoder turns clockwise.
    pub cw: FunctionKey,
    /// Key emitted when the encoder is pressed.
    pub press: FunctionKey,
}

/// How knob events are captured from the hardware.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "backend", rename_all = "snake_case")]
pub enum InputConfig {
    /// Phase 1: remap encoders to `F13`..=`F24` and intercept them with a
    /// low-level keyboard hook.
    KeyboardHook {
        /// Keymap for the left Q11 encoder.
        q11_left: EncoderKeymap,
        /// Keymap for the right Q11 encoder.
        q11_right: EncoderKeymap,
        /// Keymap for the Q0 encoder.
        q0: EncoderKeymap,
    },
    /// Phase 2: direct 32-byte QMK Raw HID packets (`Usage Page 0xFF60`,
    /// `Usage 0x61`), bypassing Windows keyboard hooks and fullscreen games.
    RawHid,
}

impl InputConfig {
    /// Returns the default `F13`–`F21` keyboard-hook configuration.
    #[must_use]
    pub const fn default_keyboard_hook() -> Self {
        Self::KeyboardHook {
            q11_left: EncoderKeymap {
                ccw: FunctionKey::F13,
                cw: FunctionKey::F14,
                press: FunctionKey::F15,
            },
            q11_right: EncoderKeymap {
                ccw: FunctionKey::F16,
                cw: FunctionKey::F17,
                press: FunctionKey::F18,
            },
            q0: EncoderKeymap {
                ccw: FunctionKey::F19,
                cw: FunctionKey::F20,
                press: FunctionKey::F21,
            },
        }
    }

    /// Returns whether this configuration selects the QMK Raw HID backend.
    #[must_use]
    pub const fn is_raw_hid(&self) -> bool {
        matches!(self, Self::RawHid)
    }

    /// Returns the [`EncoderKeymap`] for `knob` when using `KeyboardHook`.
    #[must_use]
    pub const fn keymap(&self, knob: KnobId) -> Option<EncoderKeymap> {
        let Self::KeyboardHook {
            q11_left,
            q11_right,
            q0,
        } = self
        else {
            return None;
        };
        Some(match knob {
            KnobId::Q11Left => *q11_left,
            KnobId::Q11Right => *q11_right,
            KnobId::Q0 => *q0,
        })
    }

    /// Returns a mutable reference to `knob`'s [`EncoderKeymap`] when using `KeyboardHook`.
    #[must_use]
    pub const fn keymap_mut(&mut self, knob: KnobId) -> Option<&mut EncoderKeymap> {
        let Self::KeyboardHook {
            q11_left,
            q11_right,
            q0,
        } = self
        else {
            return None;
        };
        Some(match knob {
            KnobId::Q11Left => q11_left,
            KnobId::Q11Right => q11_right,
            KnobId::Q0 => q0,
        })
    }
}

/// Ceiling volume for a [`KnobRole::DeviceMix`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MixCeiling {
    /// Static maximum volume (e.g. `1.0` for 100%).
    Fixed {
        /// Ceiling scalar in `[0.0, 1.0]`.
        volume: Volume,
    },
    /// Dynamically tracks a volume knob as the master ceiling (and mute).
    Knob {
        /// The volume knob whose level acts as the mix ceiling.
        knob: KnobId,
    },
}

/// What a knob controls.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum KnobRole {
    /// Adjust the volume of a single endpoint.
    Volume {
        /// Endpoint whose volume is controlled.
        target: EndpointTarget,
        /// Volume delta per encoder detent, in `(0.0, 1.0]`.
        #[serde(with = "step_serde")]
        step: f32,
        /// Whether pressing the knob toggles mute.
        press_mutes: bool,
    },
    /// ChatMix-style crossfade between two endpoints.
    DeviceMix {
        /// Endpoint kept at full volume when turning left.
        left: EndpointTarget,
        /// Endpoint kept at full volume when turning right.
        right: EndpointTarget,
        /// Balance delta per encoder detent, in `(0.0, 1.0]`.
        #[serde(with = "step_serde")]
        step: f32,
        /// Maximum volume applied to either endpoint.
        ceiling: MixCeiling,
        /// Whether pressing the knob recenters the mix.
        press_resets: bool,
    },
    /// The knob is deliberately unbound.
    Unassigned,
}

/// Configuration for one knob.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KnobConfig {
    /// Which physical knob this entry describes.
    pub id: KnobId,
    /// What the knob controls.
    pub role: KnobRole,
}

impl KnobConfig {
    fn validate(&self) -> Result<()> {
        match &self.role {
            KnobRole::Volume { target, step, .. } => {
                validate_step(self.id, *step)?;
                validate_target(self.id, target)?;
            }
            KnobRole::DeviceMix {
                left, right, step, ..
            } => {
                validate_step(self.id, *step)?;
                validate_target(self.id, left)?;
                validate_target(self.id, right)?;
                if left == right {
                    return Err(Error::InvalidConfig(format!(
                        "knob `{}` binds both mix sides to the same endpoint",
                        self.id
                    )));
                }
            }
            KnobRole::Unassigned => {}
        }
        Ok(())
    }
}

/// The complete application configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppConfig {
    /// How knob events are captured.
    pub input: InputConfig,
    /// Per-knob roles.
    pub knobs: Vec<KnobConfig>,
    /// HID devices the user has selected for Raw HID input.
    ///
    /// Defaulted so configuration files written before Raw HID selection was
    /// introduced still load unchanged.
    #[serde(default)]
    pub selected_hid_devices: Vec<HidDeviceId>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            input: InputConfig::default_keyboard_hook(),
            knobs: vec![
                KnobConfig {
                    id: KnobId::Q11Left,
                    role: KnobRole::Volume {
                        target: EndpointTarget::DefaultRender,
                        step: DEFAULT_VOLUME_STEP,
                        press_mutes: true,
                    },
                },
                KnobConfig {
                    id: KnobId::Q0,
                    role: KnobRole::Volume {
                        target: EndpointTarget::DefaultCapture,
                        step: DEFAULT_VOLUME_STEP,
                        press_mutes: true,
                    },
                },
                KnobConfig {
                    id: KnobId::Q11Right,
                    role: KnobRole::DeviceMix {
                        left: EndpointTarget::DefaultRender,
                        right: EndpointTarget::DefaultCommunicationsRender,
                        step: DEFAULT_MIX_STEP,
                        ceiling: MixCeiling::Knob {
                            knob: KnobId::Q11Left,
                        },
                        press_resets: true,
                    },
                },
            ],
            selected_hid_devices: Vec::new(),
        }
    }
}

impl AppConfig {
    /// Returns the configuration entry for `id`, if present.
    #[must_use]
    pub fn knob(&self, id: KnobId) -> Option<&KnobConfig> {
        self.knobs.iter().find(|entry| entry.id == id)
    }

    /// Returns a mutable reference to the configuration entry for `id`, if present.
    #[must_use]
    pub fn knob_mut(&mut self, id: KnobId) -> Option<&mut KnobConfig> {
        self.knobs.iter_mut().find(|entry| entry.id == id)
    }

    /// Checks the configuration for semantic errors that TOML alone cannot catch.
    ///
    /// Rejects duplicate knob entries, invalid step sizes, empty endpoint names,
    /// a mix with identical endpoints, duplicate function keys, and duplicate
    /// HID device selections.
    pub fn validate(&self) -> Result<()> {
        let mut seen_knobs = HashSet::with_capacity(self.knobs.len());
        for knob in &self.knobs {
            if !seen_knobs.insert(knob.id) {
                return Err(Error::InvalidConfig(format!(
                    "knob `{}` is configured more than once",
                    knob.id
                )));
            }
            knob.validate()?;

            if let KnobRole::DeviceMix {
                ceiling: MixCeiling::Knob { knob: master_id },
                ..
            } = &knob.role
            {
                if *master_id == knob.id {
                    return Err(Error::InvalidConfig(format!(
                        "knob `{}` links its mix ceiling to itself",
                        knob.id
                    )));
                }
                let Some(master) = self.knob(*master_id) else {
                    return Err(Error::InvalidConfig(format!(
                        "knob `{}` links its mix ceiling to unconfigured knob `{master_id}`",
                        knob.id
                    )));
                };
                if !matches!(&master.role, KnobRole::Volume { .. }) {
                    return Err(Error::InvalidConfig(format!(
                        "knob `{}` links its mix ceiling to `{master_id}`, which is not a volume knob",
                        knob.id
                    )));
                }
            }
        }

        if let InputConfig::KeyboardHook {
            q11_left,
            q11_right,
            q0,
        } = &self.input
        {
            let bindings = [
                q11_left.ccw,
                q11_left.cw,
                q11_left.press,
                q11_right.ccw,
                q11_right.cw,
                q11_right.press,
                q0.ccw,
                q0.cw,
                q0.press,
            ];
            let mut seen_keys = HashSet::with_capacity(bindings.len());
            for key in bindings {
                if !seen_keys.insert(key) {
                    return Err(Error::InvalidConfig(format!(
                        "function key `{key}` is bound more than once"
                    )));
                }
            }
        }

        let mut seen_hid = HashSet::with_capacity(self.selected_hid_devices.len());
        for device in &self.selected_hid_devices {
            if !seen_hid.insert(*device) {
                return Err(Error::InvalidConfig(format!(
                    "HID device `{device}` is listed more than once in `selected_hid_devices`"
                )));
            }
        }

        Ok(())
    }

    /// Serializes the configuration to pretty TOML.
    pub fn to_toml_string(&self) -> Result<String> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Parses and validates a configuration from a TOML string.
    pub fn from_toml_str(input: &str) -> Result<Self> {
        let config: Self = toml::from_str(input)?;
        config.validate()?;
        Ok(config)
    }

    /// Loads and validates a configuration file from disk.
    pub fn load_from_path(path: &Path) -> Result<Self> {
        let contents = fs::read_to_string(path).map_err(|source| Error::ConfigIo {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_toml_str(&contents)
    }

    /// Loads a configuration file, falling back to the built-in default when the
    /// file does not exist.
    ///
    /// A missing file is not an error: it simply means the user has not written
    /// a configuration yet, so the defaults apply. Other I/O, parse, and
    /// validation failures are still reported.
    pub fn load_or_default(path: &Path) -> Result<Self> {
        match Self::load_from_path(path) {
            Ok(config) => Ok(config),
            Err(Error::ConfigIo { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                Ok(Self::default())
            }
            Err(error) => Err(error),
        }
    }

    /// Validates and writes the configuration to disk atomically as TOML.
    ///
    /// Parent directories are created when missing, so callers can pass
    /// [`default_config_path`] without preparing `%APPDATA%` themselves. The
    /// payload is written and flushed to a sibling temporary file before being
    /// renamed into place so an interrupted write cannot leave `config.toml`
    /// truncated.
    pub fn save_to_path(&self, path: &Path) -> Result<()> {
        self.validate()?;
        let contents = self.to_toml_string()?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|source| Error::ConfigIo {
                path: path.to_path_buf(),
                source,
            })?;
        }
        write_file_atomically(path, contents.as_bytes()).map_err(|source| Error::ConfigIo {
            path: path.to_path_buf(),
            source,
        })
    }
}

/// Writes `bytes` to a unique sibling temporary file, flushes it to disk, and
/// atomically renames it over `path`.
fn write_file_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = path.file_name().map_or_else(
        || "config.toml".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    let temp_name = format!(".{file_name}.tmp.{pid}.{seq}");
    let temp_path = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(temp_name),
        _ => PathBuf::from(temp_name),
    };

    let write_result = (|| -> std::io::Result<()> {
        let mut file = File::create(&temp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }

    if let Err(error) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }

    Ok(())
}

/// Returns the default per-user configuration path:
/// `%APPDATA%\key-companion\config.toml`.
///
/// Resolves `APPDATA` with [`std::env::var_os`], so no extra crate is needed.
/// Returns `None` when `APPDATA` is unset (for example in a bare Windows
/// service environment).
#[must_use]
pub fn default_config_path() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    let mut path = PathBuf::from(appdata);
    path.push("key-companion");
    path.push("config.toml");
    Some(path)
}

fn validate_step(knob: KnobId, step: f32) -> Result<()> {
    if !step.is_finite() || step <= 0.0 || step > 1.0 {
        return Err(Error::InvalidConfig(format!(
            "knob `{knob}` has invalid step {step}: must be finite and within (0.0, 1.0]"
        )));
    }
    Ok(())
}

fn validate_target(knob: KnobId, target: &EndpointTarget) -> Result<()> {
    if let EndpointTarget::ByName { name } = target
        && name.trim().is_empty()
    {
        return Err(Error::InvalidConfig(format!(
            "knob `{knob}` references an endpoint with an empty name"
        )));
    }
    Ok(())
}

/// Serde helper that keeps `f32` step sizes readable in TOML.
///
/// TOML stores floats as `f64`, so a naive `f32` round trip writes the full
/// binary expansion (`0.019999999552965164`). `f32`'s `Display` produces the
/// shortest decimal that round-trips, so re-parsing it as `f64` yields
/// `step = 0.02` while deserializing back to the identical `f32` bits.
mod step_serde {
    use serde::{Deserialize, Deserializer, Serializer};

    // `serde(with = "...")` requires this exact by-reference signature even
    // though `f32` is `Copy`.
    #[allow(clippy::trivially_copy_pass_by_ref)]
    pub(super) fn serialize<S>(value: &f32, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let shortest = value
            .to_string()
            .parse::<f64>()
            .map_err(serde::ser::Error::custom)?;
        serializer.serialize_f64(shortest)
    }

    pub(super) fn deserialize<'de, D>(deserializer: D) -> Result<f32, D::Error>
    where
        D: Deserializer<'de>,
    {
        f32::deserialize(deserializer)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::float_cmp)]

    use std::path::PathBuf;

    use super::{
        AppConfig, EncoderKeymap, FunctionKey, InputConfig, KnobConfig, KnobRole, MixCeiling,
        default_config_path,
    };
    use crate::error::Error;
    use crate::model::{EndpointTarget, HidDeviceId, KnobId, Volume};

    fn config_with_role(role: KnobRole) -> AppConfig {
        AppConfig {
            input: InputConfig::RawHid,
            knobs: vec![KnobConfig {
                id: KnobId::Q0,
                role,
            }],
            selected_hid_devices: Vec::new(),
        }
    }

    fn volume_role(target: EndpointTarget, step: f32, press_mutes: bool) -> KnobRole {
        KnobRole::Volume {
            target,
            step,
            press_mutes,
        }
    }

    fn mix_role(left: EndpointTarget, right: EndpointTarget) -> KnobRole {
        KnobRole::DeviceMix {
            left,
            right,
            step: 0.05,
            ceiling: MixCeiling::Fixed {
                volume: Volume::MAX,
            },
            press_resets: true,
        }
    }

    fn multi_knob_config(knobs: Vec<KnobConfig>) -> AppConfig {
        AppConfig {
            input: InputConfig::RawHid,
            knobs,
            selected_hid_devices: Vec::new(),
        }
    }

    fn linked_mix_role(master: KnobId) -> KnobRole {
        KnobRole::DeviceMix {
            left: EndpointTarget::DefaultRender,
            right: EndpointTarget::DefaultCommunicationsRender,
            step: 0.05,
            ceiling: MixCeiling::Knob { knob: master },
            press_resets: true,
        }
    }

    fn single_knob_linked_mix(id: KnobId, master: KnobId) -> AppConfig {
        AppConfig {
            input: InputConfig::RawHid,
            knobs: vec![KnobConfig {
                id,
                role: linked_mix_role(master),
            }],
            selected_hid_devices: Vec::new(),
        }
    }

    fn temp_path(name: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!("key-companion-{}-{name}.toml", std::process::id()));
        path
    }

    #[test]
    fn default_config_is_valid() {
        assert!(AppConfig::default().validate().is_ok());
    }

    #[test]
    fn default_config_matches_the_agreed_bindings() {
        let config = AppConfig::default();

        let InputConfig::KeyboardHook {
            q11_left,
            q11_right,
            q0,
        } = &config.input
        else {
            panic!("expected keyboard_hook input");
        };
        assert_eq!(
            *q11_left,
            EncoderKeymap {
                ccw: FunctionKey::F13,
                cw: FunctionKey::F14,
                press: FunctionKey::F15,
            }
        );
        assert_eq!(
            *q11_right,
            EncoderKeymap {
                ccw: FunctionKey::F16,
                cw: FunctionKey::F17,
                press: FunctionKey::F18,
            }
        );
        assert_eq!(
            *q0,
            EncoderKeymap {
                ccw: FunctionKey::F19,
                cw: FunctionKey::F20,
                press: FunctionKey::F21,
            }
        );

        assert_eq!(config.knobs.len(), 3);
        assert_eq!(config.knobs[0].id, KnobId::Q11Left);
        match &config.knobs[0].role {
            KnobRole::Volume {
                target,
                step,
                press_mutes,
            } => {
                assert_eq!(*target, EndpointTarget::DefaultRender);
                assert_eq!(*step, 0.02);
                assert!(*press_mutes);
            }
            other => panic!("unexpected role: {other:?}"),
        }

        assert_eq!(config.knobs[1].id, KnobId::Q0);
        match &config.knobs[1].role {
            KnobRole::Volume {
                target,
                step,
                press_mutes,
            } => {
                assert_eq!(*target, EndpointTarget::DefaultCapture);
                assert_eq!(*step, 0.02);
                assert!(*press_mutes);
            }
            other => panic!("unexpected role: {other:?}"),
        }

        assert_eq!(config.knobs[2].id, KnobId::Q11Right);
        match &config.knobs[2].role {
            KnobRole::DeviceMix {
                left,
                right,
                step,
                ceiling,
                press_resets,
            } => {
                assert_eq!(*left, EndpointTarget::DefaultRender);
                assert_eq!(*right, EndpointTarget::DefaultCommunicationsRender);
                assert_eq!(*step, 0.05);
                assert_eq!(
                    *ceiling,
                    MixCeiling::Knob {
                        knob: KnobId::Q11Left
                    }
                );
                assert!(*press_resets);
            }
            other => panic!("unexpected role: {other:?}"),
        }
    }

    #[test]
    fn rejects_duplicate_knob_entries() {
        let mut config = AppConfig::default();
        let duplicate = config.knobs[0].clone();
        config.knobs.push(duplicate);

        assert!(matches!(
            config.validate(),
            Err(Error::InvalidConfig(message)) if message.contains("more than once")
        ));
    }

    #[test]
    fn rejects_invalid_step_sizes() {
        for step in [0.0, -0.1, 1.01, f32::NAN, f32::INFINITY] {
            let config = config_with_role(volume_role(EndpointTarget::DefaultRender, step, true));
            assert!(
                matches!(config.validate(), Err(Error::InvalidConfig(_))),
                "step {step} should be rejected"
            );
        }
    }

    #[test]
    fn accepts_step_of_exactly_one_and_small_steps() {
        for step in [0.001, 0.02, 1.0] {
            let config = config_with_role(volume_role(EndpointTarget::DefaultRender, step, true));
            assert!(config.validate().is_ok(), "step {step} should be accepted");
        }
    }

    #[test]
    fn rejects_device_mix_with_identical_endpoints() {
        let config = config_with_role(mix_role(
            EndpointTarget::DefaultRender,
            EndpointTarget::DefaultRender,
        ));
        assert!(matches!(
            config.validate(),
            Err(Error::InvalidConfig(message)) if message.contains("same endpoint")
        ));
    }

    #[test]
    fn allows_device_mix_with_identical_names_of_different_target_kinds() {
        // `DefaultRender` and `ByName` are different targets even if the name
        // happens to describe the default device.
        let config = config_with_role(mix_role(
            EndpointTarget::DefaultRender,
            EndpointTarget::ByName {
                name: "Speakers".to_owned(),
            },
        ));
        assert!(config.validate().is_ok());
    }

    #[test]
    fn allows_device_mix_between_console_and_communications_defaults() {
        let config = config_with_role(mix_role(
            EndpointTarget::DefaultRender,
            EndpointTarget::DefaultCommunicationsRender,
        ));
        assert!(config.validate().is_ok());
    }

    #[test]
    fn default_config_links_the_mix_ceiling_to_the_master_volume() {
        let config = AppConfig::default();
        let mix = config
            .knobs
            .iter()
            .find(|knob| knob.id == KnobId::Q11Right)
            .expect("default config should define Q11 Right");

        let KnobRole::DeviceMix { ceiling, .. } = &mix.role else {
            panic!("expected Q11 Right to be a device mix");
        };
        assert_eq!(
            *ceiling,
            MixCeiling::Knob {
                knob: KnobId::Q11Left
            }
        );
    }

    #[test]
    fn fixed_mix_ceiling_round_trips_through_toml() {
        let config = config_with_role(KnobRole::DeviceMix {
            left: EndpointTarget::DefaultRender,
            right: EndpointTarget::DefaultCommunicationsRender,
            step: 0.05,
            ceiling: MixCeiling::Fixed {
                volume: Volume::clamped(0.8),
            },
            press_resets: true,
        });

        let text = config.to_toml_string().unwrap();
        assert!(text.contains("kind = \"fixed\""), "toml was:\n{text}");
        assert!(text.contains("volume = 0.8"), "toml was:\n{text}");
        assert_eq!(AppConfig::from_toml_str(&text).unwrap(), config);
    }

    #[test]
    fn knob_mix_ceiling_round_trips_through_toml() {
        let config = multi_knob_config(vec![
            KnobConfig {
                id: KnobId::Q11Left,
                role: volume_role(EndpointTarget::DefaultRender, 0.02, true),
            },
            KnobConfig {
                id: KnobId::Q11Right,
                role: linked_mix_role(KnobId::Q11Left),
            },
        ]);

        let text = config.to_toml_string().unwrap();
        assert!(text.contains("kind = \"knob\""), "toml was:\n{text}");
        assert!(text.contains("knob = \"q11_left\""), "toml was:\n{text}");
        assert_eq!(AppConfig::from_toml_str(&text).unwrap(), config);
    }

    #[test]
    fn rejects_mix_ceiling_linking_to_itself() {
        let config = single_knob_linked_mix(KnobId::Q0, KnobId::Q0);
        assert!(matches!(
            config.validate(),
            Err(Error::InvalidConfig(message)) if message.contains("itself")
        ));
    }

    #[test]
    fn rejects_mix_ceiling_linking_to_a_missing_knob() {
        let config = single_knob_linked_mix(KnobId::Q0, KnobId::Q11Left);
        assert!(matches!(
            config.validate(),
            Err(Error::InvalidConfig(message)) if message.contains("unconfigured")
        ));
    }

    #[test]
    fn rejects_mix_ceiling_linking_to_an_unassigned_knob() {
        let config = multi_knob_config(vec![
            KnobConfig {
                id: KnobId::Q11Left,
                role: KnobRole::Unassigned,
            },
            KnobConfig {
                id: KnobId::Q0,
                role: linked_mix_role(KnobId::Q11Left),
            },
        ]);
        assert!(matches!(
            config.validate(),
            Err(Error::InvalidConfig(message)) if message.contains("not a volume knob")
        ));
    }

    #[test]
    fn rejects_mix_ceiling_linking_to_another_mix_knob() {
        let config = multi_knob_config(vec![
            KnobConfig {
                id: KnobId::Q11Left,
                role: mix_role(
                    EndpointTarget::DefaultRender,
                    EndpointTarget::DefaultCommunicationsRender,
                ),
            },
            KnobConfig {
                id: KnobId::Q0,
                role: linked_mix_role(KnobId::Q11Left),
            },
        ]);
        assert!(matches!(
            config.validate(),
            Err(Error::InvalidConfig(message)) if message.contains("not a volume knob")
        ));
    }

    #[test]
    fn accepts_default_communications_targets_for_volume_knobs() {
        for target in [
            EndpointTarget::DefaultCommunicationsRender,
            EndpointTarget::DefaultCommunicationsCapture,
        ] {
            let config = config_with_role(volume_role(target, 0.02, true));
            assert!(config.validate().is_ok());
        }
    }

    #[test]
    fn default_communications_targets_round_trip_through_toml() {
        for target in [
            EndpointTarget::DefaultCommunicationsRender,
            EndpointTarget::DefaultCommunicationsCapture,
        ] {
            let config = config_with_role(volume_role(target.clone(), 0.02, true));
            let text = config.to_toml_string().unwrap();
            assert_eq!(AppConfig::from_toml_str(&text).unwrap(), config);
        }
    }

    #[test]
    fn rejects_empty_endpoint_names() {
        let config = config_with_role(volume_role(
            EndpointTarget::ByName {
                name: "   ".to_owned(),
            },
            0.02,
            true,
        ));
        assert!(matches!(
            config.validate(),
            Err(Error::InvalidConfig(message)) if message.contains("empty name")
        ));

        let config = config_with_role(mix_role(
            EndpointTarget::ByName {
                name: String::new(),
            },
            EndpointTarget::DefaultRender,
        ));
        assert!(matches!(config.validate(), Err(Error::InvalidConfig(_))));
    }

    #[test]
    fn rejects_duplicate_function_keys_across_all_bindings() {
        let mut config = AppConfig::default();
        let InputConfig::KeyboardHook { q0, .. } = &mut config.input else {
            panic!("expected keyboard_hook input");
        };
        q0.ccw = FunctionKey::F13;

        assert!(matches!(
            config.validate(),
            Err(Error::InvalidConfig(message)) if message.contains("bound more than once")
        ));
    }

    #[test]
    fn raw_hid_input_skips_keymap_validation_but_still_validates_knobs() {
        let config = config_with_role(KnobRole::Unassigned);
        assert!(config.validate().is_ok());

        let config = config_with_role(volume_role(EndpointTarget::DefaultRender, 0.0, true));
        assert!(config.validate().is_err());
    }

    #[test]
    fn unassigned_role_is_valid() {
        let config = config_with_role(KnobRole::Unassigned);
        assert!(config.validate().is_ok());
    }

    #[test]
    fn toml_round_trip_preserves_the_default_config() {
        let config = AppConfig::default();
        let text = config.to_toml_string().unwrap();
        let parsed = AppConfig::from_toml_str(&text).unwrap();
        assert_eq!(parsed, config);
    }

    #[test]
    fn serialized_toml_keeps_steps_human_readable() {
        let text = AppConfig::default().to_toml_string().unwrap();
        assert!(text.contains("step = 0.02"), "toml was:\n{text}");
        assert!(text.contains("step = 0.05"), "toml was:\n{text}");
        assert!(!text.contains("0.0199999"), "toml was:\n{text}");
        assert!(text.contains("backend = \"keyboard_hook\""));
        assert!(text.contains("mode = \"device_mix\""));
        assert!(
            text.contains("kind = \"default_communications_render\""),
            "toml was:\n{text}"
        );
    }

    #[test]
    fn from_toml_str_rejects_malformed_toml() {
        assert!(matches!(
            AppConfig::from_toml_str("[input"),
            Err(Error::ConfigParse(_))
        ));
    }

    #[test]
    fn from_toml_str_validates_semantics() {
        let invalid_step = r#"
[input]
backend = "raw_hid"

[[knobs]]
id = "q0"
role = { mode = "volume", target = { kind = "default_render" }, step = 0.0, press_mutes = true }
"#;
        assert!(matches!(
            AppConfig::from_toml_str(invalid_step),
            Err(Error::InvalidConfig(_))
        ));
    }

    #[test]
    fn raw_hid_config_round_trips() {
        let config = config_with_role(KnobRole::Unassigned);
        let text = config.to_toml_string().unwrap();
        assert!(text.contains("backend = \"raw_hid\""));
        assert!(!text.contains("q11_left"), "toml was:\n{text}");
        assert_eq!(AppConfig::from_toml_str(&text).unwrap(), config);
    }

    #[test]
    fn save_and_load_round_trip() {
        let path = temp_path("round-trip");
        let _ = std::fs::remove_file(&path);

        let config = AppConfig::default();
        config.save_to_path(&path).unwrap();
        let loaded = AppConfig::load_from_path(&path).unwrap();
        assert_eq!(loaded, config);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn save_does_not_write_an_invalid_config() {
        let path = temp_path("invalid");
        let _ = std::fs::remove_file(&path);

        let mut config = AppConfig::default();
        let duplicate = config.knobs[0].clone();
        config.knobs.push(duplicate);

        assert!(config.save_to_path(&path).is_err());
        assert!(!path.exists());

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn load_missing_file_reports_io_error() {
        let path = temp_path("missing");
        let _ = std::fs::remove_file(&path);

        let error = AppConfig::load_from_path(&path).unwrap_err();
        assert!(matches!(error, Error::ConfigIo { .. }));
    }

    #[test]
    fn accepts_a_single_knob_configuration() {
        let config = config_with_role(volume_role(EndpointTarget::DefaultRender, 0.02, true));
        assert_eq!(config.knobs.len(), 1);
        assert!(config.validate().is_ok());
    }

    #[test]
    fn accepts_a_two_knob_configuration_with_the_third_omitted() {
        let config = multi_knob_config(vec![
            KnobConfig {
                id: KnobId::Q11Left,
                role: volume_role(EndpointTarget::DefaultRender, 0.02, true),
            },
            KnobConfig {
                id: KnobId::Q0,
                role: volume_role(EndpointTarget::DefaultCapture, 0.02, true),
            },
        ]);
        assert_eq!(config.knobs.len(), 2);
        assert!(config.validate().is_ok());
    }

    #[test]
    fn accepts_a_two_knob_configuration_with_the_third_unassigned() {
        let config = multi_knob_config(vec![
            KnobConfig {
                id: KnobId::Q11Left,
                role: volume_role(EndpointTarget::DefaultRender, 0.02, true),
            },
            KnobConfig {
                id: KnobId::Q11Right,
                role: KnobRole::Unassigned,
            },
        ]);
        assert!(config.validate().is_ok());
    }

    #[test]
    fn old_config_files_without_selected_hid_devices_still_load() {
        let text = r#"
[input]
backend = "raw_hid"

[[knobs]]
id = "q0"
role = { mode = "unassigned" }
"#;
        let config = AppConfig::from_toml_str(text).unwrap();
        assert_eq!(config.selected_hid_devices, Vec::new());
    }

    #[test]
    fn selected_hid_devices_round_trip_through_toml() {
        let config = AppConfig {
            selected_hid_devices: vec![
                HidDeviceId {
                    vendor_id: 0x3434,
                    product_id: 0x0A11,
                },
                HidDeviceId {
                    vendor_id: 0x3434,
                    product_id: 0x0A0A,
                },
            ],
            ..AppConfig::default()
        };

        let text = config.to_toml_string().unwrap();
        let parsed = AppConfig::from_toml_str(&text).unwrap();
        assert_eq!(parsed, config);
        assert_eq!(parsed.selected_hid_devices.len(), 2);
    }

    #[test]
    fn load_or_default_returns_the_default_when_the_file_is_missing() {
        let path = temp_path("missing-default");
        let _ = std::fs::remove_file(&path);

        let config = AppConfig::load_or_default(&path).unwrap();
        assert_eq!(config, AppConfig::default());
    }

    #[test]
    fn load_or_default_loads_an_existing_file() {
        let path = temp_path("existing");
        let _ = std::fs::remove_file(&path);

        let expected = AppConfig {
            selected_hid_devices: vec![HidDeviceId {
                vendor_id: 0x3434,
                product_id: 0x0A11,
            }],
            ..AppConfig::default()
        };
        expected.save_to_path(&path).unwrap();

        assert_eq!(AppConfig::load_or_default(&path).unwrap(), expected);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn load_or_default_propagates_parse_errors() {
        let path = temp_path("broken");
        std::fs::write(&path, "[input").unwrap();

        assert!(matches!(
            AppConfig::load_or_default(&path),
            Err(Error::ConfigParse(_))
        ));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn save_creates_missing_parent_directories() {
        let mut dir = std::env::temp_dir();
        dir.push(format!("key-companion-nested-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("nested").join("config.toml");

        AppConfig::default().save_to_path(&path).unwrap();
        assert!(path.exists());
        assert_eq!(
            AppConfig::load_from_path(&path).unwrap(),
            AppConfig::default()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_overwrites_existing_file_without_leaving_temp_files() {
        let mut dir = std::env::temp_dir();
        dir.push(format!("key-companion-atomic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("config.toml");

        let first = AppConfig::default();
        first.save_to_path(&path).unwrap();

        let second = AppConfig {
            input: InputConfig::RawHid,
            ..AppConfig::default()
        };
        second.save_to_path(&path).unwrap();

        assert_eq!(AppConfig::load_from_path(&path).unwrap(), second);
        let entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("config.toml")]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_config_path_ends_with_key_companion_config_toml() {
        let Some(path) = default_config_path() else {
            // `APPDATA` is unset in this environment; nothing to assert.
            return;
        };
        assert!(
            path.ends_with(std::path::Path::new("key-companion").join("config.toml")),
            "unexpected default config path: {}",
            path.display()
        );
    }

    #[test]
    fn function_key_vk_codes_match_windows() {
        assert_eq!(FunctionKey::F13.vk_code(), 0x7C);
        assert_eq!(FunctionKey::F15.vk_code(), 0x7E);
        assert_eq!(FunctionKey::F24.vk_code(), 0x87);
        assert_eq!(FunctionKey::F13.to_string(), "F13");
        assert_eq!(FunctionKey::F24.to_string(), "F24");

        let codes: Vec<u16> = FunctionKey::ALL.iter().map(|key| key.vk_code()).collect();
        assert_eq!(codes.len(), 12);
        assert!(codes.windows(2).all(|pair| pair[1] == pair[0] + 1));
    }

    #[test]
    fn rejects_duplicate_selected_hid_devices() {
        let device = HidDeviceId {
            vendor_id: 0x3434,
            product_id: 0x0A11,
        };
        let config = AppConfig {
            selected_hid_devices: vec![device, device],
            ..AppConfig::default()
        };
        assert!(matches!(
            config.validate(),
            Err(Error::InvalidConfig(message)) if message.contains("selected_hid_devices")
        ));
    }

    #[test]
    fn input_config_keymap_and_app_config_knob_accessors_work() {
        let mut config = AppConfig::default();
        assert_eq!(config.knob(KnobId::Q0).map(|k| k.id), Some(KnobId::Q0));
        if let Some(knob) = config.knob_mut(KnobId::Q0) {
            knob.role = KnobRole::Unassigned;
        }
        assert!(matches!(
            config.knob(KnobId::Q0).map(|k| &k.role),
            Some(KnobRole::Unassigned)
        ));

        let q11_left = config.input.keymap(KnobId::Q11Left).unwrap();
        assert_eq!(q11_left.ccw, FunctionKey::F13);
        if let Some(map) = config.input.keymap_mut(KnobId::Q11Left) {
            map.ccw = FunctionKey::F22;
        }
        assert_eq!(
            config.input.keymap(KnobId::Q11Left).unwrap().ccw,
            FunctionKey::F22
        );

        config.input = InputConfig::RawHid;
        assert_eq!(config.input.keymap(KnobId::Q11Left), None);
        assert!(config.input.keymap_mut(KnobId::Q11Left).is_none());
    }

    #[test]
    fn function_key_serializes_as_its_name() {
        assert_eq!(
            toml::Value::try_from(FunctionKey::F13).unwrap().as_str(),
            Some("F13")
        );
        let key: FunctionKey =
            toml::Value::try_into(toml::Value::String("F24".to_owned())).unwrap();
        assert_eq!(key, FunctionKey::F24);
    }
}
