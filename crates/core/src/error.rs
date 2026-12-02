//! Typed errors shared by the core domain, configuration, and backend layers.

use std::path::PathBuf;

use thiserror::Error;

/// Every fallible operation in the core crate returns [`Result`] with this error.
#[derive(Debug, Error)]
pub enum Error {
    /// A [`crate::model::Volume`] was constructed from a non-finite or out-of-range value.
    #[error("volume {0} is invalid: must be finite and within [0.0, 1.0]")]
    InvalidVolume(f32),

    /// A [`crate::model::Balance`] was constructed from a non-finite or out-of-range value.
    #[error("balance {0} is invalid: must be finite and within [-1.0, 1.0]")]
    InvalidBalance(f32),

    /// A [`crate::model::DeviceId`] was constructed from an empty or whitespace-only string.
    #[error("device id must not be empty")]
    EmptyDeviceId,

    /// The configuration failed semantic validation.
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    /// Reading or writing a configuration file failed.
    #[error("failed to access config file `{path}`: {source}", path = path.display())]
    ConfigIo {
        /// Path of the configuration file that could not be accessed.
        path: PathBuf,
        /// Underlying I/O error.
        source: std::io::Error,
    },

    /// The configuration file was not valid TOML or did not match the schema.
    #[error("failed to parse config: {0}")]
    ConfigParse(#[from] toml::de::Error),

    /// The configuration could not be serialized to TOML.
    #[error("failed to serialize config: {0}")]
    ConfigSerialize(#[from] toml::ser::Error),

    /// An endpoint target could not be resolved to a real audio device.
    #[error("audio device not found: {0}")]
    DeviceNotFound(String),

    /// The audio backend reported a failure.
    #[error("audio backend error: {0}")]
    AudioBackend(String),

    /// The input backend reported a failure.
    #[error("input backend error: {0}")]
    InputBackend(String),
}

/// Convenient alias for results produced by the core crate.
pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::io;
    use std::path::PathBuf;

    use super::Error;

    #[test]
    fn invalid_volume_message_describes_the_requirement() {
        let message = Error::InvalidVolume(1.5).to_string();
        assert!(message.contains("1.5"));
        assert!(message.contains("[0.0, 1.0]"));
    }

    #[test]
    fn invalid_balance_message_describes_the_requirement() {
        let message = Error::InvalidBalance(-2.0).to_string();
        assert!(message.contains("-2"));
        assert!(message.contains("[-1.0, 1.0]"));
    }

    #[test]
    fn empty_device_id_message_is_actionable() {
        assert_eq!(
            Error::EmptyDeviceId.to_string(),
            "device id must not be empty"
        );
    }

    #[test]
    fn config_io_message_includes_path_and_source() {
        let error = Error::ConfigIo {
            path: PathBuf::from("missing.toml"),
            source: io::Error::new(io::ErrorKind::NotFound, "boom"),
        };
        let message = error.to_string();
        assert!(message.contains("missing.toml"));
        assert!(message.contains("boom"));
    }

    #[test]
    fn domain_errors_are_distinct_values() {
        assert_ne!(
            Error::DeviceNotFound("a".to_owned()).to_string(),
            Error::DeviceNotFound("b".to_owned()).to_string()
        );
    }
}
