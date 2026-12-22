//! Pure-Rust core for `key-companion`.
//!
//! This crate contains the platform-independent half of the application:
//!
//! - [`model`] — validated domain values ([`model::Volume`], [`model::Balance`],
//!   [`model::KnobId`], [`model::EndpointTarget`], ...).
//! - [`mixer`] — the pure `ChatMix` gain calculation.
//! - [`config`] — TOML configuration schema, defaults, and validation.
//! - [`audio`] — the [`audio::AudioBackend`] trait boundary.
//! - [`input`] — the [`input::InputSource`] trait boundary.
//! - [`hid_protocol`] — QMK Raw HID wire protocol (`0xFF60:0x61`) encoder/decoder.
//! - [`engine`] — the synchronous [`engine::Engine`] that glues events to
//!   backend calls.
//! - [`tray_render`] — pure-Rust 32×32 RGBA tray icon rendering.
//!
//! The crate forbids `unsafe` code and performs no OS-specific work; the
//! Windows backends live in the separate `key-companion-win` crate.

#![forbid(unsafe_code)]

pub mod audio;
pub mod config;
pub mod engine;
pub mod error;
pub mod hid_protocol;
pub mod input;
pub mod mixer;
pub mod model;
pub mod tray_render;

pub use config::AppConfig;
pub use error::{Error, Result};

/// Shared floating-point tolerance assertion for unit tests across `core`.
#[cfg(test)]
#[track_caller]
pub(crate) fn assert_close(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 1e-6,
        "expected {expected}, got {actual}"
    );
}
