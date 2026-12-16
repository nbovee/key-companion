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
pub mod single_instance;
pub mod wasapi;

pub use autostart::{is_autostart_enabled, set_autostart_enabled};
pub use hid::list_hid_devices;
pub use hook::KeyboardHookSource;
pub use single_instance::{SingleInstanceGuard, SingleInstanceOutcome, acquire_single_instance};
pub use wasapi::{AudioChangeEvent, AudioWatcher, WasapiBackend};
