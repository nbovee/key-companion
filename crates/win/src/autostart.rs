//! Launch-at-login registration via the per-user Windows `Run` registry key.
//!
//! Reads and writes `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` under
//! the value name `KeyCompanion`. No administrator privileges are required.

use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;

use key_companion_core::error::{Error, Result};

const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const VALUE_NAME: &str = "KeyCompanion";

/// Returns whether Key Companion is currently registered to launch at Windows
/// login.
pub fn is_autostart_enabled() -> Result<bool> {
    let Some(command) = ffi::read_run_value(RUN_SUBKEY, VALUE_NAME)? else {
        return Ok(false);
    };
    Ok(parse_run_command(&command).is_some())
}

/// Enables or disables launching the current executable at Windows login.
pub fn set_autostart_enabled(enabled: bool) -> Result<()> {
    if enabled {
        let exe = std::env::current_exe().map_err(|error| {
            Error::Platform(format!(
                "could not resolve current executable path for autostart: {error}"
            ))
        })?;
        let command_wide = format_run_command_wide(&exe);
        ffi::write_run_value(RUN_SUBKEY, VALUE_NAME, &command_wide)
    } else {
        ffi::delete_run_value(RUN_SUBKEY, VALUE_NAME)
    }
}

/// Formats an executable path as a NUL-terminated, quoted UTF-16 Windows `Run`
/// registry command without lossy UTF-8 round-tripping.
#[must_use]
pub(crate) fn format_run_command_wide(exe_path: &Path) -> Vec<u16> {
    let quote = u16::from(b'"');
    std::iter::once(quote)
        .chain(exe_path.as_os_str().encode_wide())
        .chain([quote, 0])
        .collect()
}

/// Extracts the executable path from a Windows `Run` registry value, returning
/// `None` if the string is blank.
#[must_use]
pub(crate) fn parse_run_command(command: &str) -> Option<&str> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        let path = rest[..end].trim();
        (!path.is_empty()).then_some(path)
    } else {
        let first = trimmed.split_whitespace().next()?;
        (!first.is_empty()).then_some(first)
    }
}

#[allow(unsafe_code)]
mod ffi {
    use key_companion_core::error::{Error, Result};
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_EXPAND_SZ,
        REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW,
        RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    };
    use windows::core::PCWSTR;

    use crate::to_wide_nul;

    /// Owned registry key handle closed on drop.
    struct OwnedHkey(HKEY);

    impl Drop for OwnedHkey {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` was opened by `RegOpenKeyExW` or
                // `RegCreateKeyExW` and is uniquely owned here.
                let _ = unsafe { RegCloseKey(self.0) };
            }
        }
    }

    fn is_string_reg_type(kind: REG_VALUE_TYPE) -> bool {
        kind == REG_SZ || kind == REG_EXPAND_SZ
    }

    pub(super) fn read_run_value(subkey: &str, name: &str) -> Result<Option<String>> {
        let subkey_wide = to_wide_nul(subkey);
        let mut raw_key = HKEY::default();
        // SAFETY: `subkey_wide` is NUL-terminated; opens the per-user `Run` key
        // with read-only `KEY_QUERY_VALUE` rights.
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_wide.as_ptr()),
                Some(0),
                KEY_QUERY_VALUE,
                &raw mut raw_key,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if status != ERROR_SUCCESS {
            return Err(Error::Platform(format!(
                "failed to open Windows startup registry key: {status:?}"
            )));
        }
        let key = OwnedHkey(raw_key);

        let name_wide = to_wide_nul(name);
        let mut kind = REG_VALUE_TYPE::default();
        let mut byte_len = 0u32;
        // SAFETY: Queries required buffer size for `name_wide` from a live key.
        let status = unsafe {
            RegQueryValueExW(
                key.0,
                PCWSTR(name_wide.as_ptr()),
                None,
                Some(&raw mut kind),
                None,
                Some(&raw mut byte_len),
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if status != ERROR_SUCCESS {
            return Err(Error::Platform(format!(
                "failed to query Windows startup registry value: {status:?}"
            )));
        }
        if byte_len == 0 || !is_string_reg_type(kind) {
            return Ok(None);
        }

        let mut buffer = vec![0u8; byte_len as usize];
        // SAFETY: `buffer` has `byte_len` writable bytes matching the queried
        // size; `key.0` and `name_wide` remain valid for the call.
        let status = unsafe {
            RegQueryValueExW(
                key.0,
                PCWSTR(name_wide.as_ptr()),
                None,
                Some(&raw mut kind),
                Some(buffer.as_mut_ptr()),
                Some(&raw mut byte_len),
            )
        };
        if status != ERROR_SUCCESS {
            return Err(Error::Platform(format!(
                "failed to read Windows startup registry value: {status:?}"
            )));
        }
        if !is_string_reg_type(kind) {
            return Ok(None);
        }

        let valid_bytes = &buffer[..(byte_len as usize).min(buffer.len())];
        let wide: Vec<u16> = valid_bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_le_bytes(pair))
            .take_while(|&unit| unit != 0)
            .collect();
        Ok(Some(String::from_utf16_lossy(&wide)))
    }

    pub(super) fn write_run_value(subkey: &str, name: &str, command_wide: &[u16]) -> Result<()> {
        let subkey_wide = to_wide_nul(subkey);
        let mut raw_key = HKEY::default();
        // SAFETY: `subkey_wide` is NUL-terminated; creates or opens the per-user
        // `Run` key with `KEY_SET_VALUE`.
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_wide.as_ptr()),
                Some(0),
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &raw mut raw_key,
                None,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(Error::Platform(format!(
                "failed to open Windows startup registry key for writing: {status:?}"
            )));
        }
        let key = OwnedHkey(raw_key);

        let name_wide = to_wide_nul(name);
        let value_bytes: Vec<u8> = command_wide
            .iter()
            .flat_map(|unit| unit.to_le_bytes())
            .collect();

        // SAFETY: `value_bytes` holds a NUL-terminated UTF-16 `REG_SZ` payload
        // matching `value_bytes.len()`, and `key.0` is live.
        let status = unsafe {
            RegSetValueExW(
                key.0,
                PCWSTR(name_wide.as_ptr()),
                Some(0),
                REG_SZ,
                Some(&value_bytes),
            )
        };
        if status != ERROR_SUCCESS {
            return Err(Error::Platform(format!(
                "failed to write Windows startup registry value: {status:?}"
            )));
        }
        Ok(())
    }

    pub(super) fn delete_run_value(subkey: &str, name: &str) -> Result<()> {
        let subkey_wide = to_wide_nul(subkey);
        let mut raw_key = HKEY::default();
        // SAFETY: `subkey_wide` is NUL-terminated; opens the per-user `Run` key
        // with `KEY_SET_VALUE`.
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_wide.as_ptr()),
                Some(0),
                KEY_SET_VALUE,
                &raw mut raw_key,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if status != ERROR_SUCCESS {
            return Err(Error::Platform(format!(
                "failed to open Windows startup registry key: {status:?}"
            )));
        }
        let key = OwnedHkey(raw_key);

        let name_wide = to_wide_nul(name);
        // SAFETY: `key.0` is live and `name_wide` is NUL-terminated.
        let status = unsafe { RegDeleteValueW(key.0, PCWSTR(name_wide.as_ptr())) };
        if status == ERROR_FILE_NOT_FOUND || status == ERROR_SUCCESS {
            return Ok(());
        }
        Err(Error::Platform(format!(
            "failed to remove Windows startup registry value: {status:?}"
        )))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::path::Path;

    use super::{format_run_command_wide, parse_run_command};

    #[test]
    fn formats_and_parses_quoted_run_commands() {
        let path =
            Path::new(r"C:\Users\nick\AppData\Local\Programs\Key Companion\key-companion-gui.exe");
        let wide = format_run_command_wide(path);
        assert_eq!(wide.last(), Some(&0));
        let formatted = String::from_utf16(&wide[..wide.len() - 1]).unwrap();
        assert_eq!(
            formatted,
            r#""C:\Users\nick\AppData\Local\Programs\Key Companion\key-companion-gui.exe""#
        );
        assert_eq!(
            parse_run_command(&formatted),
            Some(r"C:\Users\nick\AppData\Local\Programs\Key Companion\key-companion-gui.exe")
        );
    }

    #[test]
    fn parses_unquoted_and_rejects_blank_commands() {
        assert_eq!(
            parse_run_command(r"C:\Tools\key-companion-gui.exe --open"),
            Some(r"C:\Tools\key-companion-gui.exe")
        );
        assert_eq!(parse_run_command(""), None);
        assert_eq!(parse_run_command("   "), None);
        assert_eq!(parse_run_command("\"\""), None);
    }
}
