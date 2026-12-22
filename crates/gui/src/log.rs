//! Lightweight file logging for GUI release builds.
//!
//! Release builds compile with `windows_subsystem = "windows"`, so `stderr` is
//! discarded when launched from the Start Menu or at Windows login. Writing
//! notable lifecycle events, warnings, and panics to
//! `%APPDATA%\key-companion\key-companion.log` keeps failures diagnosable
//! without adding any runtime dependencies or idle overhead.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum log size before truncating on startup (256 KiB).
const MAX_LOG_BYTES: u64 = 256 * 1024;

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();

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
        log_line("PANIC", &info.to_string());
        previous_hook(info);
    }));

    log_line(
        "INFO",
        &format!(
            "starting key-companion-gui v{} (config: {})",
            env!("CARGO_PKG_VERSION"),
            config_path.display()
        ),
    );
    path
}

/// Appends one line to the log file (best-effort; never panics or blocks).
pub(crate) fn log_line(level: &str, message: &str) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let line = format!("[{secs}] [{level}] {message}\n");

    #[cfg(debug_assertions)]
    eprint!("{line}");

    let Some(path) = LOG_PATH.get() else {
        return;
    };
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::log_path_for;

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
}
