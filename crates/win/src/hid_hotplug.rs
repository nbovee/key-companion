//! Windowless, event-driven USB HID hotplug notifications via `cfgmgr32`.
//!
//! Uses Windows' modern `CM_Register_Notification` API (Windows 8+,
//! `cfgmgr32.dll`) filtered to `GUID_DEVINTERFACE_HID` instead of creating a
//! hidden Win32 window and message pump. Windows invokes the callback directly
//! on a system thread-pool thread only when a HID interface arrives or is
//! removed, keeping idle CPU and thread count at zero.
//!
//! All `unsafe` FFI is confined to the private [`ffi`] submodule with explicit
//! `// SAFETY:` justifications.

use std::fmt;
use std::sync::Arc;

use key_companion_core::error::Result;

/// Callback invoked whenever any USB HID device interface arrives or is removed.
pub(crate) type HotplugCallback = Arc<dyn Fn() + Send + Sync + 'static>;

/// RAII subscription to Windows `CM_Register_Notification` HID interface events.
///
/// Intentionally `!Send` and `!Sync` (owned and dropped on the Raw HID
/// supervisor thread). Dropping this handle calls `CM_Unregister_Notification`
/// (which synchronously waits for any in-flight callback to finish) before
/// freeing the boxed callback context.
pub(crate) struct HidHotplugWatcher {
    _inner: ffi::WatcherInner,
}

impl fmt::Debug for HidHotplugWatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HidHotplugWatcher").finish_non_exhaustive()
    }
}

impl HidHotplugWatcher {
    /// Registers for `GUID_DEVINTERFACE_HID` arrival and removal notifications.
    pub(crate) fn register(on_change: HotplugCallback) -> Result<Self> {
        Ok(Self {
            _inner: ffi::WatcherInner::register(on_change)?,
        })
    }
}

#[allow(unsafe_code)]
mod ffi {
    use std::ffi::c_void;

    use key_companion_core::error::{Error, Result};
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        CM_NOTIFY_ACTION, CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL,
        CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL, CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER,
        CM_NOTIFY_FILTER_0, CM_NOTIFY_FILTER_0_0, CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
        CM_Register_Notification, CM_Unregister_Notification, CR_SUCCESS, HCMNOTIFICATION,
    };
    use windows::core::GUID;

    use super::HotplugCallback;

    /// Microsoft `GUID_DEVINTERFACE_HID` (`{4D1E55B2-F16F-11CF-88CB-001111000030}`).
    const GUID_DEVINTERFACE_HID: GUID = GUID::from_u128(0x4d1e_55b2_f16f_11cf_88cb_0011_1100_0030);

    /// Owns the raw `HCMNOTIFICATION` handle and leaked callback context pointer.
    ///
    /// Contains a raw pointer so the watcher is intentionally `!Send`/`!Sync`.
    pub(super) struct WatcherInner {
        handle: HCMNOTIFICATION,
        context: *mut HotplugCallback,
    }

    impl WatcherInner {
        pub(super) fn register(on_change: HotplugCallback) -> Result<Self> {
            #[allow(clippy::cast_possible_truncation)]
            let filter = CM_NOTIFY_FILTER {
                cbSize: std::mem::size_of::<CM_NOTIFY_FILTER>() as u32,
                Flags: 0,
                FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
                Reserved: 0,
                u: CM_NOTIFY_FILTER_0 {
                    DeviceInterface: CM_NOTIFY_FILTER_0_0 {
                        ClassGuid: GUID_DEVINTERFACE_HID,
                    },
                },
            };

            let context = Box::into_raw(Box::new(on_change));
            let mut handle = HCMNOTIFICATION::default();

            // SAFETY: `filter` is properly sized and initialized for
            // `CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE`, `context` points to a live
            // heap-allocated `HotplugCallback` kept alive until after
            // `CM_Unregister_Notification` returns in `Drop`, `notify_callback` is
            // a valid `extern "system"` callback, and `handle` is a valid out-param.
            let status = unsafe {
                CM_Register_Notification(
                    &raw const filter,
                    Some(context.cast::<c_void>()),
                    Some(notify_callback),
                    &raw mut handle,
                )
            };

            if status != CR_SUCCESS {
                // SAFETY: registration failed, so Windows will never invoke
                // `notify_callback` with `context`; reclaim the allocation now.
                unsafe {
                    drop(Box::from_raw(context));
                }
                return Err(Error::Platform(format!(
                    "CM_Register_Notification failed (CONFIGRET 0x{:08X})",
                    status.0
                )));
            }

            Ok(Self { handle, context })
        }
    }

    impl Drop for WatcherInner {
        fn drop(&mut self) {
            // SAFETY: `self.handle` was returned by a successful
            // `CM_Register_Notification` call and is unregistered exactly once
            // here. `CM_Unregister_Notification` is documented to wait for any
            // currently-executing callback to complete before returning, so it is
            // safe to free `self.context` immediately afterwards.
            unsafe {
                let _ = CM_Unregister_Notification(self.handle);
                drop(Box::from_raw(self.context));
            }
        }
    }

    /// System thread-pool callback invoked by `cfgmgr32` on HID arrival/removal.
    ///
    /// Wraps the body in `catch_unwind` so a panic can never unwind across Win32 FFI.
    unsafe extern "system" fn notify_callback(
        _hnotify: HCMNOTIFICATION,
        context: *const c_void,
        action: CM_NOTIFY_ACTION,
        _eventdata: *const CM_NOTIFY_EVENT_DATA,
        _eventdatasize: u32,
    ) -> u32 {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if context.is_null() {
                return;
            }
            if action != CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL
                && action != CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL
            {
                return;
            }
            // SAFETY: `context` was created with `Box::into_raw(Box::new(callback))`
            // in `WatcherInner::register` and remains valid for the entire
            // duration of this callback because `CM_Unregister_Notification` waits
            // for in-flight callbacks before `Drop` frees `context`.
            let callback = unsafe { &*context.cast::<HotplugCallback>() };
            callback();
        }));
        // `ERROR_SUCCESS` (`0`).
        0
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::Arc;

    use super::HidHotplugWatcher;

    #[test]
    fn registers_and_unregisters_cleanly() {
        let watcher = HidHotplugWatcher::register(Arc::new(|| {})).unwrap();
        drop(watcher);
    }
}
