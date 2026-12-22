//! Validated domain value types: volumes, balances, knobs, and endpoint targets.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// Normalizes IEEE `-0.0` to `+0.0` so formatted values never display `-0.00`.
#[inline]
const fn normalize_zero(value: f32) -> f32 {
    if value == 0.0 { 0.0 } else { value }
}

/// A validated audio volume.
///
/// The inner value is guaranteed to be finite and within `[0.0, 1.0]`. Values
/// produced through [`Volume::new`] or [`Volume::clamped`] can therefore be
/// handed to an audio backend without re-checking.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "f32", into = "f32")]
pub struct Volume(f32);

impl Volume {
    /// The quietest possible volume.
    pub const MIN: Self = Self(0.0);

    /// The loudest possible volume.
    pub const MAX: Self = Self(1.0);

    /// Creates a volume, rejecting non-finite values and values outside `[0.0, 1.0]`.
    pub fn new(value: f32) -> Result<Self> {
        if !value.is_finite() || !(Self::MIN.0..=Self::MAX.0).contains(&value) {
            return Err(Error::InvalidVolume(value));
        }
        Ok(Self(normalize_zero(value)))
    }

    /// Creates a volume by clamping any `f32` into `[0.0, 1.0]`.
    ///
    /// `NaN` maps to [`Volume::MIN`]; infinities saturate to the nearest bound.
    #[must_use]
    pub fn clamped(value: f32) -> Self {
        if value.is_nan() {
            return Self::MIN;
        }
        Self(normalize_zero(value.clamp(Self::MIN.0, Self::MAX.0)))
    }

    /// Creates a volume from a percentage clamped into `0..=100`.
    #[must_use]
    pub fn from_percent(percent: u8) -> Self {
        Self::clamped(f32::from(percent.min(100)) / 100.0)
    }

    /// Returns the underlying scalar.
    #[must_use]
    pub const fn as_f32(self) -> f32 {
        self.0
    }

    /// Returns the volume as a rounded percentage in `0..=100`.
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn percent(self) -> u8 {
        // The invariant guarantees the result is finite and in `0..=100`.
        (self.0 * 100.0).round() as u8
    }

    /// Returns the volume shifted by `delta`, clamped back into range.
    ///
    /// A `NaN` delta is treated as a no-op so invalid arithmetic cannot
    /// unexpectedly silence or blast audio.
    #[must_use]
    pub fn adjust(self, delta: f32) -> Self {
        if delta.is_nan() {
            return self;
        }
        Self::clamped(self.0 + delta)
    }
}

impl TryFrom<f32> for Volume {
    type Error = Error;

    fn try_from(value: f32) -> Result<Self> {
        Self::new(value)
    }
}

impl From<Volume> for f32 {
    fn from(volume: Volume) -> Self {
        volume.0
    }
}

/// Which side of center a [`Balance`] favors for display and icon styling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BalanceSide {
    /// Tilted toward the left endpoint.
    Left,
    /// Effectively centered (within display deadzone).
    Center,
    /// Tilted toward the right endpoint.
    Right,
}

/// A validated stereo balance.
///
/// The inner value is guaranteed to be finite and within `[-1.0, 1.0]`, where
/// `-1.0` is fully left and `1.0` is fully right.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "f32", into = "f32")]
pub struct Balance(f32);

impl Balance {
    /// Fully left.
    pub const LEFT: Self = Self(-1.0);

    /// Centered.
    pub const CENTER: Self = Self(0.0);

    /// Fully right.
    pub const RIGHT: Self = Self(1.0);

    /// Distance from center below which a value is snapped back to [`Balance::CENTER`].
    const SNAP_THRESHOLD: f32 = 1e-4;

    /// Display deadzone around center used by [`Balance::side`].
    const DISPLAY_CENTER_THRESHOLD: f32 = 0.005;

    /// Creates a balance, rejecting non-finite values and values outside `[-1.0, 1.0]`.
    pub fn new(value: f32) -> Result<Self> {
        if !value.is_finite() || !(Self::LEFT.0..=Self::RIGHT.0).contains(&value) {
            return Err(Error::InvalidBalance(value));
        }
        Ok(Self(normalize_zero(value)))
    }

    /// Creates a balance by clamping any `f32` into `[-1.0, 1.0]`.
    ///
    /// `NaN` maps to [`Balance::CENTER`]; infinities saturate to the nearest bound.
    #[must_use]
    pub fn clamped(value: f32) -> Self {
        if value.is_nan() {
            return Self::CENTER;
        }
        Self(normalize_zero(value.clamp(Self::LEFT.0, Self::RIGHT.0)))
    }

    /// Returns the underlying scalar.
    #[must_use]
    pub const fn as_f32(self) -> f32 {
        self.0
    }

    /// Classifies whether this balance favors the left, center, or right side.
    #[must_use]
    pub fn side(self) -> BalanceSide {
        if self.0 < -Self::DISPLAY_CENTER_THRESHOLD {
            BalanceSide::Left
        } else if self.0 > Self::DISPLAY_CENTER_THRESHOLD {
            BalanceSide::Right
        } else {
            BalanceSide::Center
        }
    }

    /// Returns the balance shifted by `delta`, clamped and snapped to center.
    ///
    /// Float drift from repeated increments/decrements can leave the balance at
    /// values such as `-2.98e-8`; such values are snapped to exact center so the
    /// UI and audio path agree that the mix is centered. A `NaN` delta is
    /// treated as a no-op.
    #[must_use]
    pub fn adjust(self, delta: f32) -> Self {
        if delta.is_nan() {
            return self;
        }
        let adjusted = Self::clamped(self.0 + delta);
        if adjusted.0.abs() < Self::SNAP_THRESHOLD {
            Self::CENTER
        } else {
            adjusted
        }
    }
}

impl TryFrom<f32> for Balance {
    type Error = Error;

    fn try_from(value: f32) -> Result<Self> {
        Self::new(value)
    }
}

impl From<Balance> for f32 {
    fn from(balance: Balance) -> Self {
        balance.0
    }
}

/// Stable identifier for one of the three physical knobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnobId {
    /// The left encoder on the Keychron Q11.
    Q11Left,
    /// The right encoder on the Keychron Q11.
    Q11Right,
    /// The single encoder on the Keychron Q0.
    Q0,
}

impl KnobId {
    /// Every knob, in physical left-to-right desk order.
    ///
    /// The split Q11 halves flank the Q0 numpad, so the left Q11 encoder comes
    /// first, then the Q0 encoder, then the right Q11 encoder.
    pub const ALL: [Self; 3] = [Self::Q11Left, Self::Q0, Self::Q11Right];
}

impl fmt::Display for KnobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Q11Left => "Q11 Left",
            Self::Q11Right => "Q11 Right",
            Self::Q0 => "Q0",
        };
        f.write_str(label)
    }
}

/// A single physical interaction with a knob.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnobAction {
    /// A rotation: positive is clockwise, negative is counter-clockwise, `0` is a no-op.
    Turn(i8),
    /// A press.
    Press,
}

/// A knob event emitted by an [`crate::input::InputSource`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KnobEvent {
    /// The knob that produced the event.
    pub knob: KnobId,
    /// What happened to the knob.
    pub action: KnobAction,
}

/// A validated, non-empty audio device identifier.
///
/// Surrounding whitespace is trimmed on construction, so equal identifiers are
/// comparable regardless of padding.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DeviceId(String);

impl DeviceId {
    /// Creates a device id, trimming surrounding whitespace and rejecting empties.
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = value.into();
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(Error::EmptyDeviceId);
        }
        Ok(Self(trimmed.to_owned()))
    }

    /// Returns the identifier as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for DeviceId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for DeviceId {
    type Error = Error;

    fn try_from(value: String) -> Result<Self> {
        Self::new(value)
    }
}

impl From<DeviceId> for String {
    fn from(id: DeviceId) -> Self {
        id.0
    }
}

/// Whether an audio endpoint plays sound or captures it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceDirection {
    /// A playback endpoint (speakers, headphones, virtual devices).
    Render,
    /// A recording endpoint (microphones, capture devices).
    Capture,
}

/// A snapshot of one audio endpoint as reported by an [`crate::audio::AudioBackend`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDeviceInfo {
    /// Stable endpoint identifier.
    pub id: DeviceId,
    /// Human-readable endpoint name.
    pub name: String,
    /// Playback or recording.
    pub direction: DeviceDirection,
    /// Whether this endpoint is the system default for its direction.
    pub is_default: bool,
    /// Whether this endpoint is the system default communications device for its
    /// direction (`eCommunications`).
    pub is_default_communications: bool,
}

/// A stable identifier for a physical USB HID device, independent of the
/// individual interfaces it exposes.
///
/// A single keyboard commonly enumerates as several HID interfaces (boot
/// keyboard, consumer control, `NKRO`, and QMK Raw HID); the vendor/product
/// pair is what groups them back into one logical device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HidDeviceId {
    /// USB vendor identifier.
    pub vendor_id: u16,
    /// USB product identifier.
    pub product_id: u16,
}

impl fmt::Display for HidDeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04X}:{:04X}", self.vendor_id, self.product_id)
    }
}

/// A connected USB HID device, aggregated across all of its interfaces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HidDeviceInfo {
    /// USB vendor identifier.
    pub vendor_id: u16,
    /// USB product identifier.
    pub product_id: u16,
    /// Manufacturer string reported by the device.
    pub manufacturer: String,
    /// Product string reported by the device.
    pub product: String,
    /// Whether any interface exposes QMK Raw HID (`usage_page == 0xFF60` and
    /// `usage == 0x61`).
    pub has_raw_hid: bool,
    /// Number of HID interfaces the device exposes.
    pub interface_count: u16,
}

impl HidDeviceInfo {
    /// Returns the vendor/product pair identifying this device.
    #[must_use]
    pub const fn id(&self) -> HidDeviceId {
        HidDeviceId {
            vendor_id: self.vendor_id,
            product_id: self.product_id,
        }
    }
}

/// A way of resolving a configuration entry to a concrete audio endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EndpointTarget {
    /// The current default playback device.
    DefaultRender,
    /// The current default recording device.
    DefaultCapture,
    /// The current default communications playback device.
    ///
    /// Windows keeps a separate `eCommunications` role for voice chat and
    /// conferencing, which commonly points at a different endpoint than the
    /// `eConsole` default audio device.
    DefaultCommunicationsRender,
    /// The current default communications recording device.
    DefaultCommunicationsCapture,
    /// A specific endpoint by stable identifier.
    ById {
        /// Endpoint identifier.
        id: DeviceId,
    },
    /// A specific endpoint by human-readable name.
    ///
    /// Useful for hand-written configuration files; the backend resolves the
    /// name to an endpoint at startup.
    ByName {
        /// Endpoint name to match.
        name: String,
    },
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use serde::{Deserialize, Serialize};

    use super::{
        Balance, BalanceSide, DeviceDirection, DeviceId, EndpointTarget, HidDeviceId,
        HidDeviceInfo, KnobAction, KnobEvent, KnobId, Volume,
    };
    use crate::assert_close;
    use crate::error::Error;

    #[derive(Debug, Serialize, Deserialize)]
    struct VolumeHolder {
        value: Volume,
    }

    #[derive(Debug, Serialize, Deserialize)]
    struct BalanceHolder {
        value: Balance,
    }

    #[derive(Debug, Serialize, Deserialize)]
    struct DeviceIdHolder {
        id: DeviceId,
    }

    #[test]
    fn volume_new_accepts_bounds_and_interior_values() {
        for value in [0.0, 0.25, 0.5, 1.0] {
            let volume = Volume::new(value).unwrap();
            assert_close(volume.as_f32(), value);
        }
    }

    #[test]
    fn volume_new_rejects_out_of_range_and_non_finite_values() {
        for value in [-0.001, 1.001, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(matches!(Volume::new(value), Err(Error::InvalidVolume(_))));
        }
    }

    #[test]
    fn volume_clamped_saturates_and_maps_nan_to_min() {
        assert_eq!(Volume::clamped(-0.5), Volume::MIN);
        assert_eq!(Volume::clamped(1.5), Volume::MAX);
        assert_eq!(Volume::clamped(f32::NAN), Volume::MIN);
        assert_eq!(Volume::clamped(f32::INFINITY), Volume::MAX);
        assert_close(Volume::clamped(0.42).as_f32(), 0.42);
    }

    #[test]
    fn volume_percent_rounds_to_nearest_percent() {
        assert_eq!(Volume::MIN.percent(), 0);
        assert_eq!(Volume::clamped(0.004).percent(), 0);
        assert_eq!(Volume::clamped(0.006).percent(), 1);
        assert_eq!(Volume::clamped(0.5).percent(), 50);
        assert_eq!(Volume::clamped(0.999).percent(), 100);
        assert_eq!(Volume::MAX.percent(), 100);
    }

    #[test]
    fn volume_adjust_clamps_and_handles_nan() {
        let base = Volume::clamped(0.5);
        assert_close(base.adjust(0.1).as_f32(), 0.6);
        assert_close(base.adjust(-0.2).as_f32(), 0.3);
        assert_eq!(base.adjust(5.0), Volume::MAX);
        assert_eq!(base.adjust(-5.0), Volume::MIN);
        assert_eq!(base.adjust(f32::NAN), base);
    }

    #[test]
    fn volume_normalizes_negative_zero_and_supports_from_percent() {
        assert!(Volume::new(-0.0).unwrap().as_f32().is_sign_positive());
        assert!(Volume::clamped(-0.0).as_f32().is_sign_positive());
        assert_eq!(Volume::from_percent(80).percent(), 80);
        assert_eq!(Volume::from_percent(150), Volume::MAX);
    }

    #[test]
    fn volume_serde_round_trips() {
        let holder = VolumeHolder {
            value: Volume::clamped(0.25),
        };
        let text = toml::to_string(&holder).unwrap();
        let parsed: VolumeHolder = toml::from_str(&text).unwrap();
        assert_eq!(parsed.value, holder.value);
    }

    #[test]
    fn volume_deserialize_rejects_invalid_values() {
        for text in ["value = 1.5", "value = -0.1", "value = nan", "value = inf"] {
            let error = toml::from_str::<VolumeHolder>(text).unwrap_err();
            assert!(
                error.to_string().contains("volume"),
                "unexpected error for `{text}`: {error}"
            );
        }
    }

    #[test]
    fn balance_new_accepts_bounds_and_interior_values() {
        for value in [-1.0, -0.5, 0.0, 0.5, 1.0] {
            assert_close(Balance::new(value).unwrap().as_f32(), value);
        }
    }

    #[test]
    fn balance_new_rejects_out_of_range_and_non_finite_values() {
        for value in [1.01, -1.01, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(matches!(Balance::new(value), Err(Error::InvalidBalance(_))));
        }
    }

    #[test]
    fn balance_clamped_saturates_and_maps_nan_to_center() {
        assert_eq!(Balance::clamped(-2.0), Balance::LEFT);
        assert_eq!(Balance::clamped(2.0), Balance::RIGHT);
        assert_eq!(Balance::clamped(f32::NAN), Balance::CENTER);
        assert_eq!(Balance::clamped(f32::NEG_INFINITY), Balance::LEFT);
        assert_close(Balance::clamped(0.25).as_f32(), 0.25);
    }

    #[test]
    fn balance_adjust_clamps() {
        assert_eq!(Balance::CENTER.adjust(-10.0), Balance::LEFT);
        assert_eq!(Balance::CENTER.adjust(10.0), Balance::RIGHT);
        assert_close(Balance::CENTER.adjust(0.5).as_f32(), 0.5);
        let tilted = Balance::clamped(-0.4);
        assert_eq!(tilted.adjust(f32::NAN), tilted);
    }

    #[test]
    fn balance_normalizes_negative_zero_and_classifies_sides() {
        assert!(Balance::new(-0.0).unwrap().as_f32().is_sign_positive());
        assert!(Balance::clamped(-0.0).as_f32().is_sign_positive());
        assert_eq!(Balance::clamped(-0.01).side(), BalanceSide::Left);
        assert_eq!(Balance::clamped(-0.004).side(), BalanceSide::Center);
        assert_eq!(Balance::CENTER.side(), BalanceSide::Center);
        assert_eq!(Balance::clamped(0.004).side(), BalanceSide::Center);
        assert_eq!(Balance::clamped(0.01).side(), BalanceSide::Right);
    }

    #[test]
    fn balance_adjust_snaps_accumulated_drift_to_center() {
        // `0.3 + 0.1 - 0.4` leaves a tiny non-zero residue in `f32`; the engine
        // must still observe exactly center.
        let drifted = Balance::CENTER.adjust(0.3).adjust(0.1).adjust(-0.4);
        assert_eq!(drifted, Balance::CENTER);

        // Directly constructed sub-threshold values also snap on the next
        // adjustment.
        let near_center = Balance::new(0.000_05).unwrap();
        assert_eq!(near_center.adjust(0.0), Balance::CENTER);
    }

    #[test]
    fn balance_serde_round_trips_and_validates() {
        let holder = BalanceHolder {
            value: Balance::clamped(-0.75),
        };
        let text = toml::to_string(&holder).unwrap();
        let parsed: BalanceHolder = toml::from_str(&text).unwrap();
        assert_eq!(parsed.value, holder.value);

        assert!(toml::from_str::<BalanceHolder>("value = 1.5").is_err());
    }

    #[test]
    fn knob_id_all_and_display() {
        assert_eq!(KnobId::ALL, [KnobId::Q11Left, KnobId::Q0, KnobId::Q11Right]);
        assert_eq!(KnobId::Q11Left.to_string(), "Q11 Left");
        assert_eq!(KnobId::Q11Right.to_string(), "Q11 Right");
        assert_eq!(KnobId::Q0.to_string(), "Q0");
    }

    #[test]
    fn knob_id_serializes_as_snake_case() {
        let value = toml::Value::try_from(KnobId::Q11Right).unwrap();
        assert_eq!(value.as_str(), Some("q11_right"));

        let parsed: KnobId = toml::Value::try_into(toml::Value::String("q0".to_owned())).unwrap();
        assert_eq!(parsed, KnobId::Q0);
    }

    #[test]
    fn knob_event_is_copy_and_comparable() {
        let event = KnobEvent {
            knob: KnobId::Q0,
            action: KnobAction::Turn(-2),
        };
        let duplicate = event;
        assert_eq!(duplicate, event);
        assert_eq!(duplicate.action, KnobAction::Turn(-2));
        assert_ne!(KnobAction::Turn(0), KnobAction::Press);
    }

    #[test]
    fn device_id_trims_and_rejects_empty_values() {
        let id = DeviceId::new("  speakers  ").unwrap();
        assert_eq!(id.as_str(), "speakers");
        assert_eq!(id.as_ref(), "speakers");
        assert_eq!(id.to_string(), "speakers");

        assert!(matches!(DeviceId::new(""), Err(Error::EmptyDeviceId)));
        assert!(matches!(DeviceId::new("   "), Err(Error::EmptyDeviceId)));
        assert_eq!(
            DeviceId::try_from(String::from("mic")).unwrap().as_str(),
            "mic"
        );
    }

    #[test]
    fn device_id_serde_trims_and_validates() {
        let holder: DeviceIdHolder = toml::from_str("id = \" speakers \"").unwrap();
        assert_eq!(holder.id.as_str(), "speakers");
        assert!(toml::from_str::<DeviceIdHolder>("id = \"   \"").is_err());
    }

    #[test]
    fn device_direction_serializes_as_snake_case() {
        assert_eq!(
            toml::Value::try_from(DeviceDirection::Capture)
                .unwrap()
                .as_str(),
            Some("capture")
        );
        assert_eq!(
            toml::Value::try_from(DeviceDirection::Render)
                .unwrap()
                .as_str(),
            Some("render")
        );
    }

    #[test]
    fn endpoint_target_serializes_with_kind_tag() {
        let default = toml::Value::try_from(EndpointTarget::DefaultRender).unwrap();
        assert_eq!(
            default.get("kind").and_then(toml::Value::as_str),
            Some("default_render")
        );

        let capture = toml::Value::try_from(EndpointTarget::DefaultCapture).unwrap();
        assert_eq!(
            capture.get("kind").and_then(toml::Value::as_str),
            Some("default_capture")
        );

        let comms_render =
            toml::Value::try_from(EndpointTarget::DefaultCommunicationsRender).unwrap();
        assert_eq!(
            comms_render.get("kind").and_then(toml::Value::as_str),
            Some("default_communications_render")
        );

        let comms_capture =
            toml::Value::try_from(EndpointTarget::DefaultCommunicationsCapture).unwrap();
        assert_eq!(
            comms_capture.get("kind").and_then(toml::Value::as_str),
            Some("default_communications_capture")
        );

        let by_name = toml::Value::try_from(EndpointTarget::ByName {
            name: "Speakers".to_owned(),
        })
        .unwrap();
        assert_eq!(
            by_name.get("kind").and_then(toml::Value::as_str),
            Some("by_name")
        );
        assert_eq!(
            by_name.get("name").and_then(toml::Value::as_str),
            Some("Speakers")
        );
    }

    #[test]
    fn endpoint_target_round_trips() {
        let by_id = EndpointTarget::ById {
            id: DeviceId::new("device-1").unwrap(),
        };
        let value = toml::Value::try_from(by_id.clone()).unwrap();
        let parsed: EndpointTarget = toml::Value::try_into(value).unwrap();
        assert_eq!(parsed, by_id);

        let by_name = EndpointTarget::ByName {
            name: "Secondary Device".to_owned(),
        };
        let value = toml::Value::try_from(by_name.clone()).unwrap();
        let parsed: EndpointTarget = toml::Value::try_into(value).unwrap();
        assert_eq!(parsed, by_name);
    }

    #[test]
    fn hid_device_id_displays_as_uppercase_hex_vid_pid() {
        let id = HidDeviceId {
            vendor_id: 0x3434,
            product_id: 0x0A11,
        };
        assert_eq!(id.to_string(), "3434:0A11");
    }

    #[test]
    fn hid_device_info_exposes_its_id_and_round_trips_through_toml() {
        let info = HidDeviceInfo {
            vendor_id: 0x3434,
            product_id: 0x0A11,
            manufacturer: "Keychron".to_owned(),
            product: "Keychron Q11".to_owned(),
            has_raw_hid: true,
            interface_count: 4,
        };

        assert_eq!(
            info.id(),
            HidDeviceId {
                vendor_id: 0x3434,
                product_id: 0x0A11,
            }
        );

        let value = toml::Value::try_from(info.clone()).unwrap();
        let parsed: HidDeviceInfo = toml::Value::try_into(value).unwrap();
        assert_eq!(parsed, info);
    }

    #[test]
    fn hid_device_id_serializes_as_a_table_with_numeric_fields() {
        let value = toml::Value::try_from(HidDeviceId {
            vendor_id: 0x3434,
            product_id: 0x0A11,
        })
        .unwrap();
        let table = value.as_table().unwrap();
        assert_eq!(
            table.get("vendor_id").and_then(toml::Value::as_integer),
            Some(13364)
        );
        assert_eq!(
            table.get("product_id").and_then(toml::Value::as_integer),
            Some(2577)
        );
    }
}
