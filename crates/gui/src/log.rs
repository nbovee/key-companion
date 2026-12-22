//! Lightweight file logging for GUI release builds.
//!
//! Release builds compile with `windows_subsystem = "windows"`, so `stderr` is
//! discarded when launched from the Start Menu or at Windows login. Writing
//! notable lifecycle events, warnings, and panics to
//! `%APPDATA%\key-companion\key-companion.log` keeps failures diagnosable
//! without adding any runtime dependencies or idle overhead.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum log size before truncating on startup (256 KiB).
const MAX_LOG_BYTES: u64 = 256 * 1024;

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Severity tag for a diagnostics log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Level {
    Info,
    Warn,
    Error,
    Panic,
}

impl Level {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
            Self::Panic => "PANIC",
        }
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Computes the default log path next to `config_path` (e.g.
/// `%APPDATA%\key-companion\key-companion.log`).
#[must_use]
pub(crate) fn log_path_for(config_path: &Path) -> PathBuf {
    match config_path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.join("key-companion.log"),
        _ => PathBuf::from("key-companion.log"),
    }
}

/// Initializes file logging and installs a panic hook so crashes in windowed
/// release builds are captured on disk.
///
/// Only truncates an oversized log file when `allow_truncate` is `true` (i.e.
/// for the primary single-instance owner, so a concurrent instance cannot
/// wipe an active log).
pub(crate) fn init(config_path: &Path, allow_truncate: bool) -> PathBuf {
    let path = log_path_for(config_path);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = fs::create_dir_all(parent);
    }

    // Rotate/truncate on startup if the log grew beyond `MAX_LOG_BYTES`.
    if allow_truncate
        && let Ok(meta) = fs::metadata(&path)
        && meta.len() > MAX_LOG_BYTES
    {
        let _ = fs::write(&path, b"");
    }

    let _ = LOG_PATH.set(path.clone());

    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log_line(Level::Panic, &info.to_string());
        previous_hook(info);
    }));

    log_line(
        Level::Info,
        &format!(
            "starting key-companion-gui v{} (config: {})",
            env!("CARGO_PKG_VERSION"),
            config_path.display()
        ),
    );
    path
}

/// Appends one line to the log file (best-effort; never panics or blocks).
pub(crate) fn log_line(level: Level, message: &str) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let timestamp = format_utc_timestamp(secs);
    let line = format!("[{timestamp}] [{level}] {message}\n");

    #[cfg(debug_assertions)]
    eprint!("{line}");

    let Some(path) = LOG_PATH.get() else {
        return;
    };
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
}

/// Formats seconds since the Unix epoch as an ISO-8601 UTC timestamp
/// (`YYYY-MM-DD HH:MM:SSZ`) without pulling in a date/time crate.
#[must_use]
fn format_utc_timestamp(unix_secs: u64) -> String {
    let days = i64::try_from(unix_secs / 86_400).unwrap_or(0);
    let secs_of_day = unix_secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    // Howard Hinnant's civil-from-days algorithm (proleptic Gregorian calendar).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);

    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{format_utc_timestamp, log_path_for};

    #[test]
    fn places_log_next_to_config_file() {
        let path = log_path_for(Path::new(
            r"C:\Users\nick\AppData\Roaming\key-companion\config.toml",
        ));
        assert_eq!(
            path,
            Path::new(r"C:\Users\nick\AppData\Roaming\key-companion\key-companion.log")
        );
    }

    #[test]
    fn falls_back_to_local_log_when_config_has_no_parent() {
        let path = log_path_for(Path::new("config.toml"));
        assert_eq!(path, Path::new("key-companion.log"));
    }

    #[test]
    fn formats_utc_timestamps_accurately() {
        assert_eq!(format_utc_timestamp(0), "1970-01-01 00:00:00Z");
        // Leap day: 2024-02-29 12:34:56Z
        assert_eq!(format_utc_timestamp(1_709_210_096), "2024-02-29 12:34:56Z");
    }
}
