//! Safe audio backend boundary.
//!
//! The core never talks to the Windows Core Audio APIs directly. Milestone 1B
//! supplies an implementation of [`AudioBackend`]; the engine and its tests use
//! the same trait.

#[cfg(any(test, feature = "test-support"))]
use std::cell::RefCell;
#[cfg(any(test, feature = "test-support"))]
use std::collections::HashMap;

use crate::error::Result;
use crate::model::{AudioDeviceInfo, DeviceId, EndpointTarget, Volume};

/// Control surface for audio endpoints.
///
/// Implementations must be safe Rust: no `unsafe` code is allowed anywhere in
/// Milestone 1A, and the eventual Windows backend is expected to wrap the
/// `windows` crate's safe helpers or isolate any unavoidable calls in a
/// dedicated, documented module.
pub trait AudioBackend {
    /// Lists every endpoint the backend can address.
    fn list_devices(&self) -> Result<Vec<AudioDeviceInfo>>;

    /// Reads the current volume of an endpoint.
    fn get_volume(&self, target: &EndpointTarget) -> Result<Volume>;

    /// Writes the volume of an endpoint.
    fn set_volume(&self, target: &EndpointTarget, volume: Volume) -> Result<()>;

    /// Reads the mute state of an endpoint.
    fn get_mute(&self, target: &EndpointTarget) -> Result<bool>;

    /// Writes the mute state of an endpoint.
    fn set_mute(&self, target: &EndpointTarget, muted: bool) -> Result<()>;

    /// Resolves a target to its physical endpoint id, when available.
    fn resolve_id(&self, target: &EndpointTarget) -> Result<Option<DeviceId>> {
        let _ = target;
        Ok(None)
    }
}

/// Deterministic in-memory [`AudioBackend`] for tests and examples.
///
/// Endpoints are keyed by [`EndpointTarget`], so tests can exercise the engine
/// without touching real hardware. Unknown endpoints start at [`Volume::MAX`]
/// and unmuted.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Default)]
pub struct MockAudioBackend {
    devices: Vec<AudioDeviceInfo>,
    volumes: RefCell<HashMap<String, Volume>>,
    mutes: RefCell<HashMap<String, bool>>,
}

#[cfg(any(test, feature = "test-support"))]
impl MockAudioBackend {
    /// Creates an empty mock with no known devices.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a mock that reports the given devices from [`AudioBackend::list_devices`].
    #[must_use]
    pub fn with_devices(devices: Vec<AudioDeviceInfo>) -> Self {
        Self {
            devices,
            ..Self::default()
        }
    }

    /// Seeds the initial volume for a target.
    pub fn set_initial_volume(&self, target: &EndpointTarget, volume: Volume) {
        self.volumes
            .borrow_mut()
            .insert(self.storage_key(target), volume);
    }

    /// Seeds the initial mute state for a target.
    pub fn set_initial_mute(&self, target: &EndpointTarget, muted: bool) {
        self.mutes
            .borrow_mut()
            .insert(self.storage_key(target), muted);
    }

    fn resolve_device_id(&self, target: &EndpointTarget) -> Option<DeviceId> {
        use crate::model::DeviceDirection;

        if self.devices.is_empty() {
            return None;
        }
        match target {
            EndpointTarget::DefaultRender => self
                .devices
                .iter()
                .find(|d| d.direction == DeviceDirection::Render && d.is_default)
                .map(|d| d.id.clone()),
            EndpointTarget::DefaultCapture => self
                .devices
                .iter()
                .find(|d| d.direction == DeviceDirection::Capture && d.is_default)
                .map(|d| d.id.clone()),
            EndpointTarget::DefaultCommunicationsRender => self
                .devices
                .iter()
                .find(|d| d.direction == DeviceDirection::Render && d.is_default_communications)
                .map(|d| d.id.clone()),
            EndpointTarget::DefaultCommunicationsCapture => self
                .devices
                .iter()
                .find(|d| d.direction == DeviceDirection::Capture && d.is_default_communications)
                .map(|d| d.id.clone()),
            EndpointTarget::ById { id } => Some(id.clone()),
            EndpointTarget::ByName { name } => self
                .devices
                .iter()
                .find(|d| d.name.eq_ignore_ascii_case(name.trim()))
                .map(|d| d.id.clone()),
        }
    }

    fn storage_key(&self, target: &EndpointTarget) -> String {
        self.resolve_device_id(target)
            .map_or_else(|| target_key(target), |id| format!("id:{}", id.as_str()))
    }
}

#[cfg(any(test, feature = "test-support"))]
impl AudioBackend for MockAudioBackend {
    fn list_devices(&self) -> Result<Vec<AudioDeviceInfo>> {
        Ok(self.devices.clone())
    }

    fn get_volume(&self, target: &EndpointTarget) -> Result<Volume> {
        Ok(self
            .volumes
            .borrow()
            .get(&self.storage_key(target))
            .copied()
            .unwrap_or(Volume::MAX))
    }

    fn set_volume(&self, target: &EndpointTarget, volume: Volume) -> Result<()> {
        self.volumes
            .borrow_mut()
            .insert(self.storage_key(target), volume);
        Ok(())
    }

    fn get_mute(&self, target: &EndpointTarget) -> Result<bool> {
        Ok(self
            .mutes
            .borrow()
            .get(&self.storage_key(target))
            .copied()
            .unwrap_or(false))
    }

    fn set_mute(&self, target: &EndpointTarget, muted: bool) -> Result<()> {
        self.mutes
            .borrow_mut()
            .insert(self.storage_key(target), muted);
        Ok(())
    }

    fn resolve_id(&self, target: &EndpointTarget) -> Result<Option<DeviceId>> {
        Ok(self.resolve_device_id(target))
    }
}

#[cfg(any(test, feature = "test-support"))]
fn target_key(target: &EndpointTarget) -> String {
    match target {
        EndpointTarget::DefaultRender => "default_render".to_owned(),
        EndpointTarget::DefaultCapture => "default_capture".to_owned(),
        EndpointTarget::DefaultCommunicationsRender => "default_communications_render".to_owned(),
        EndpointTarget::DefaultCommunicationsCapture => "default_communications_capture".to_owned(),
        EndpointTarget::ById { id } => format!("by_id:{}", id.as_str()),
        EndpointTarget::ByName { name } => format!("by_name:{name}"),
    }
}
