//! Windows-specific backends for `key-companion`.
//!
//! All OS FFI/COM code lives in this crate so that `key-companion-core`,
//! `key-companion`, and `key-companion-gui` remain 100% safe Rust. Every
//! `unsafe` block is isolated in private `ffi` modules with explicit
//! `// SAFETY:` contracts. [`hid`] uses the safe `windows-native` backend of
//! `hidapi` and contains no `unsafe` code.

pub mod autostart;
pub mod hid;
pub mod hook;
pub mod raw_hid;
pub mod single_instance;
pub mod wasapi;

use key_companion_core::config::{AppConfig, InputConfig};
use key_companion_core::error::Result;
use key_companion_core::input::InputSource;

pub use autostart::{is_autostart_enabled, set_autostart_enabled};
pub use hid::list_hid_devices;
pub use hook::KeyboardHookSource;
pub use raw_hid::{
    RawHidHandle, RawHidPacket, RawHidSource, matching_raw_hid_device_count, start_raw_hid_monitor,
};
pub use single_instance::{SingleInstanceGuard, SingleInstanceOutcome, acquire_single_instance};
pub use wasapi::{AudioChangeEvent, AudioWatcher, WasapiBackend};

/// Constructs the configured [`InputSource`] backend (`KeyboardHook` or `RawHid`).
pub fn create_input_source(config: &AppConfig) -> Result<Box<dyn InputSource>> {
    match &config.input {
        InputConfig::KeyboardHook { .. } => Ok(Box::new(KeyboardHookSource::from_input_config(
            &config.input,
        )?)),
        InputConfig::RawHid => Ok(Box::new(RawHidSource::new(
            config.selected_hid_devices.clone(),
        ))),
    }
}
