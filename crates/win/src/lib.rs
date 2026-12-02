//! Windows-specific backends for `key-companion`.
//!
//! All OS FFI/COM code lives in this crate so that `key-companion-core` and the
//! `key-companion` CLI remain 100% safe Rust. The only `unsafe` code is
//! confined to the low-level helpers inside [`wasapi`] and [`hook`], each with
//! its own `// SAFETY:` justification per `unsafe` block. [`hid`] uses the safe
//! `windows-native` backend of `hidapi` and contains no `unsafe` code.

pub mod hid;
pub mod hook;
pub mod wasapi;

pub use hid::list_hid_devices;
pub use hook::KeyboardHookSource;
pub use wasapi::WasapiBackend;
