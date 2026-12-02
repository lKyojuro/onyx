//! Safe Win32 wrappers for hiding, restoring, and foreground-activating Onyx windows.

use onyx_core::OnyxResult;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId,
    SetProcessWorkingSetSize,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, IsZoomed, SW_HIDE, SW_RESTORE, SW_SHOW, SetForegroundWindow,
    ShowWindow,
};

/// Hides an Onyx window (`SW_HIDE`) without tearing down the process or GPU device.
pub fn hide_window(hwnd: isize) -> OnyxResult<()> {
    let window = crate::own_window(hwnd)?;
    // SAFETY: `window` was validated by `own_window` to belong to the current process.
    unsafe {
        let _ = ShowWindow(window, SW_HIDE);
    }
    Ok(())
}

/// Restores a hidden or minimized Onyx window (`SW_RESTORE` / `SW_SHOW`) and activates it
/// into the foreground.
pub fn restore_window(hwnd: isize) -> OnyxResult<()> {
    let window = crate::own_window(hwnd)?;
    // SAFETY: `window` was validated by `own_window` to belong to the current process.
    unsafe {
        if IsIconic(window).as_bool() {
            let _ = ShowWindow(window, SW_RESTORE);
        } else if !IsWindowVisible(window).as_bool() {
            // Preserve a previously maximized frame with `SW_SHOW`; otherwise use `SW_RESTORE`.
            if IsZoomed(window).as_bool() {
                let _ = ShowWindow(window, SW_SHOW);
            } else {
                let _ = ShowWindow(window, SW_RESTORE);
            }
        } else {
            let _ = ShowWindow(window, SW_SHOW);
        }

        let _ = AllowSetForegroundWindow(GetCurrentProcessId());
        let _ = BringWindowToTop(window);
        if !SetForegroundWindow(window).as_bool() {
            attach_and_activate_foreground(window);
        }
    }
    Ok(())
}

/// Returns `true` when `hwnd` is currently visible (`IsWindowVisible`).
pub fn is_window_visible(hwnd: isize) -> OnyxResult<bool> {
    let window = crate::own_window(hwnd)?;
    // SAFETY: `window` was validated by `own_window` to belong to the current process.
    Ok(unsafe { IsWindowVisible(window).as_bool() })
}

/// Asks Windows to trim reclaimable pages from the current process's working set.
///
/// Useful after hiding to the system tray or finishing a burst of background scans.
pub fn trim_process_working_set() -> bool {
    // SAFETY: `GetCurrentProcess()` returns the pseudo-handle for this process and passing
    // `(usize::MAX, usize::MAX)` is the documented Win32 sentinel to empty/trim the working set.
    unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX).is_ok() }
}

/// Attaches briefly to the current foreground window's thread queue when Windows'
/// foreground lock resists `SetForegroundWindow`, then detaches immediately.
///
/// # Safety
///
/// `window` must be a valid, live `HWND` belonging to the current process.
unsafe fn attach_and_activate_foreground(window: HWND) {
    // SAFETY: `GetForegroundWindow` returns either a null handle or the current foreground window.
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_invalid() || fg == window {
        return;
    }
    // SAFETY: Reading thread IDs of the foreground window and current thread has no side effects.
    let fg_thread = unsafe { GetWindowThreadProcessId(fg, None) };
    // SAFETY: `GetCurrentThreadId` has no preconditions.
    let cur_thread = unsafe { GetCurrentThreadId() };
    if fg_thread == 0 || fg_thread == cur_thread {
        return;
    }

    // SAFETY: Attaching two valid thread IDs temporarily to share activation state, then detaching.
    let attached = unsafe { AttachThreadInput(cur_thread, fg_thread, true) }.as_bool();
    // SAFETY: `window` is a valid live handle in this process.
    unsafe {
        let _ = BringWindowToTop(window);
        let _ = SetForegroundWindow(window);
    }
    if attached {
        // SAFETY: Matches the successful `AttachThreadInput(..., true)` above.
        unsafe {
            let _ = AttachThreadInput(cur_thread, fg_thread, false);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use onyx_core::OnyxError;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPED,
    };
    use windows::core::PCWSTR;

    struct TestWindowGuard(HWND);

    impl Drop for TestWindowGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` was created on this thread for this test.
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }
    }

    #[test]
    fn rejects_invalid_hwnds() {
        for bad in [0, 0xDEAD_BEEF] {
            assert!(matches!(hide_window(bad), Err(OnyxError::Platform { .. })));
            assert!(matches!(
                restore_window(bad),
                Err(OnyxError::Platform { .. })
            ));
            assert!(matches!(
                is_window_visible(bad),
                Err(OnyxError::Platform { .. })
            ));
        }
    }

    #[test]
    fn hide_and_restore_toggle_window_visibility() {
        let class_name = crate::to_wide_null("STATIC".as_ref());
        // SAFETY: Creating a 0x0 hidden top-level STATIC window owned by this test thread.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_name.as_ptr()),
                PCWSTR::null(),
                WS_OVERLAPPED,
                -32000,
                -32000,
                0,
                0,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let guard = TestWindowGuard(hwnd);
        let raw = guard.0.0 as isize;

        assert!(!is_window_visible(raw).unwrap());

        restore_window(raw).unwrap();
        assert!(is_window_visible(raw).unwrap());

        hide_window(raw).unwrap();
        assert!(!is_window_visible(raw).unwrap());
    }

    #[test]
    fn trim_process_working_set_succeeds_for_current_process() {
        assert!(trim_process_working_set());
    }
}
