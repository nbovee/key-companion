//! Single-instance enforcement and activation signalling for the desktop GUI.
//!
//! Launching `key-companion-gui` a second time (for example from the Start Menu
//! while the app is already running in the system tray) detects the existing
//! process via a per-session named Win32 mutex, signals a named Win32 event to
//! wake the running instance's settings window, and exits cleanly.

use key_companion_core::error::Result;

/// Named Win32 mutex shared by all `key-companion-gui` processes in the
/// current user's session.
const DEFAULT_MUTEX_NAME: &str = "Local\\key-companion-gui-single-instance";

/// Named Win32 auto-reset event signalled by a secondary launch to focus the
/// primary instance's settings window.
const DEFAULT_ACTIVATE_EVENT_NAME: &str = "Local\\key-companion-gui-activate";

/// Result of attempting to become the primary GUI instance.
#[derive(Debug)]
pub enum SingleInstanceOutcome {
    /// This process is the primary instance. Keep the guard alive for the
    /// lifetime of the app so the mutex and activation listener stay active.
    Primary(SingleInstanceGuard),
    /// Another instance is already running and has been signalled to open its
    /// settings window. The caller should exit cleanly.
    SecondarySignaled,
}

/// Keeps the single-instance mutex held and the activation listener thread
/// running until dropped.
#[derive(Debug)]
pub struct SingleInstanceGuard {
    _inner: ffi::GuardInner,
}

impl SingleInstanceGuard {
    /// Explicitly stops the activation listener and releases the mutex.
    pub fn release(self) {
        drop(self);
    }
}

/// Acquires the default per-session single-instance lock.
///
/// If this process is the primary instance, `on_activate` is invoked on a
/// lightweight background waiter thread whenever a second instance is launched.
/// If another instance is already running, that instance is signalled and
/// [`SingleInstanceOutcome::SecondarySignaled`] is returned.
pub fn acquire_single_instance(
    on_activate: impl Fn() + Send + 'static,
) -> Result<SingleInstanceOutcome> {
    acquire_named_single_instance(DEFAULT_MUTEX_NAME, DEFAULT_ACTIVATE_EVENT_NAME, on_activate)
}

/// Acquires a single-instance lock using custom Win32 kernel object names.
///
/// Exposed privately for unit testing with unique per-test object names.
fn acquire_named_single_instance(
    mutex_name: &str,
    event_name: &str,
    on_activate: impl Fn() + Send + 'static,
) -> Result<SingleInstanceOutcome> {
    ffi::acquire(mutex_name, event_name, Box::new(on_activate))
}

#[allow(unsafe_code)]
mod ffi {
    use std::thread::{self, JoinHandle};

    use key_companion_core::error::{Error, Result};
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, CreateMutexW, INFINITE, SetEvent, WaitForMultipleObjects,
    };
    use windows::core::PCWSTR;

    use super::{SingleInstanceGuard, SingleInstanceOutcome};
    use crate::to_wide_nul;

    /// Owned Win32 `HANDLE` that closes unconditionally on drop.
    #[derive(Debug)]
    struct OwnedHandle(HANDLE);

    // SAFETY: Win32 mutex and event handles are kernel objects valid across
    // threads within the same process. `OwnedHandle` is the sole owner and
    // closes the handle once on drop.
    unsafe impl Send for OwnedHandle {}

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` was returned by `CreateMutexW` or
                // `CreateEventW`, is non-invalid, and is uniquely owned here.
                let _ = unsafe { CloseHandle(self.0) };
            }
        }
    }

    /// Borrowed Win32 `HANDLE` sent to the listener thread while `GuardInner`
    /// guarantees the owning [`OwnedHandle`]s outlive the joined thread.
    #[derive(Clone, Copy)]
    struct SendHandle(HANDLE);

    impl SendHandle {
        const fn raw(self) -> HANDLE {
            self.0
        }
    }

    // SAFETY: Win32 event handles are process-wide kernel objects that may be
    // waited on from any thread; `GuardInner::drop` signals and joins the
    // listener thread before closing either handle.
    unsafe impl Send for SendHandle {}

    #[derive(Debug)]
    pub(super) struct GuardInner {
        shutdown_event: OwnedHandle,
        listener: Option<JoinHandle<()>>,
        _activate_event: OwnedHandle,
        _mutex: OwnedHandle,
    }

    impl Drop for GuardInner {
        fn drop(&mut self) {
            // Wake the listener thread first, then join it before dropping the
            // event handles it waits on.
            // SAFETY: `shutdown_event.0` is a valid live event handle owned by
            // `self`.
            let _ = unsafe { SetEvent(self.shutdown_event.0) };
            if let Some(handle) = self.listener.take() {
                let _ = handle.join();
            }
        }
    }

    pub(super) fn acquire(
        mutex_name: &str,
        event_name: &str,
        on_activate: Box<dyn Fn() + Send + 'static>,
    ) -> Result<SingleInstanceOutcome> {
        let mutex_wide = to_wide_nul(mutex_name);
        // SAFETY: `mutex_wide` is NUL-terminated and outlives the call; `None`
        // uses default security attributes.
        let mutex_raw =
            unsafe { CreateMutexW(None, false, PCWSTR(mutex_wide.as_ptr())) }.map_err(|error| {
                Error::Platform(format!("failed to create instance mutex: {error}"))
            })?;
        // SAFETY: `GetLastError` reads the thread-local error immediately after
        // `CreateMutexW` to distinguish a newly created mutex from an existing one.
        let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        let mutex = OwnedHandle(mutex_raw);

        let event_wide = to_wide_nul(event_name);
        // SAFETY: `event_wide` is NUL-terminated and outlives the call; creates
        // or opens the named auto-reset activation event.
        let activate_raw = unsafe { CreateEventW(None, false, false, PCWSTR(event_wide.as_ptr())) }
            .map_err(|error| {
                Error::Platform(format!("failed to create activation event: {error}"))
            })?;
        let activate_event = OwnedHandle(activate_raw);

        if already_exists {
            // SAFETY: `activate_event.0` is a valid handle to the primary
            // instance's activation event.
            let _ = unsafe { SetEvent(activate_event.0) };
            return Ok(SingleInstanceOutcome::SecondarySignaled);
        }

        // Unnamed manual-reset event used to wake and join the listener thread
        // cleanly on drop.
        // SAFETY: Passing `None` for attributes and name creates a valid
        // unnamed manual-reset event.
        let shutdown_raw =
            unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(|error| {
                Error::Platform(format!("failed to create shutdown event: {error}"))
            })?;
        let shutdown_event = OwnedHandle(shutdown_raw);

        let shutdown_handle = SendHandle(shutdown_event.0);
        let activate_handle = SendHandle(activate_event.0);

        let listener = thread::Builder::new()
            .name("key-companion-activate-listener".to_owned())
            .spawn(move || {
                let handles = [shutdown_handle.raw(), activate_handle.raw()];
                loop {
                    // SAFETY: Both handles remain alive until `GuardInner::drop`
                    // signals `shutdown` and joins this thread.
                    let waited = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                    if waited == WAIT_OBJECT_0 {
                        // Shutdown requested.
                        break;
                    }
                    if waited.0 == WAIT_OBJECT_0.0 + 1 {
                        on_activate();
                    } else {
                        // Unexpected wait failure; avoid spinning.
                        break;
                    }
                }
            })
            .map_err(|error| {
                Error::Platform(format!("failed to spawn activation listener: {error}"))
            })?;

        Ok(SingleInstanceOutcome::Primary(SingleInstanceGuard {
            _inner: GuardInner {
                shutdown_event,
                listener: Some(listener),
                _activate_event: activate_event,
                _mutex: mutex,
            },
        }))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    use super::{SingleInstanceOutcome, acquire_named_single_instance};

    #[test]
    fn secondary_instance_signals_primary_and_releases_cleanly() {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let pid = std::process::id();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let mutex = format!("Local\\key-companion-test-mutex-{pid}-{seq}");
        let event = format!("Local\\key-companion-test-event-{pid}-{seq}");

        let (tx, rx) = mpsc::channel();
        let primary = match acquire_named_single_instance(&mutex, &event, move || {
            let _ = tx.send(());
        })
        .unwrap()
        {
            SingleInstanceOutcome::Primary(guard) => guard,
            SingleInstanceOutcome::SecondarySignaled => panic!("expected primary instance"),
        };

        let second = acquire_named_single_instance(&mutex, &event, || {}).unwrap();
        assert!(matches!(second, SingleInstanceOutcome::SecondarySignaled));

        // Primary listener should receive the activation signal promptly.
        rx.recv_timeout(Duration::from_secs(2))
            .expect("primary instance should be signalled");

        primary.release();

        // After releasing the primary guard, acquiring again succeeds as primary.
        let third = acquire_named_single_instance(&mutex, &event, || {}).unwrap();
        assert!(matches!(third, SingleInstanceOutcome::Primary(_)));
    }
}
