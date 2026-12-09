//! Windows System Tray (`Shell_NotifyIconW`) integration for background-resident mode.
//!
//! Creates a hidden top-level message window on a dedicated `onyx-tray` thread so
//! tray mouse notifications and the modal `TrackPopupMenuEx` context menu never block
//! the GPUI event loop, while automatically recovering if Explorer restarts
//! (`TaskbarCreated`).

use crate::to_wide_null;
use onyx_core::{OnyxError, OnyxResult};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::mem::size_of;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::JoinHandle;
use windows::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    DestroyWindow, DispatchMessageW, EndMenu, GetCursorPos, GetMessageW, GetSystemMetrics, HCURSOR,
    HICON, HMENU, IDI_APPLICATION, IMAGE_ICON, IsWindow, LR_DEFAULTCOLOR, LoadIconW, LoadImageW,
    MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SM_CXSMICON, SM_CYSMICON, SetForegroundWindow, SetMenuDefaultItem,
    TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx, TranslateMessage,
    WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP,
    WM_NCDESTROY, WM_NULL, WM_RBUTTONUP, WNDCLASS_STYLES, WNDCLASSW, WS_OVERLAPPED,
};
use windows::core::{PCWSTR, w};

const TRAY_ICON_ID: u32 = 1;
const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
const EXE_ICON_RESOURCE_ID: usize = 1;

const MENU_ID_OPEN: usize = 1001;
const MENU_ID_NEW_WINDOW: usize = 1002;
const MENU_ID_QUIT: usize = 1003;

/// Actions emitted by the Windows System Tray icon and its context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrayCommand {
    /// Restore/open the resident Onyx window.
    Open,
    /// Open an additional Onyx explorer window.
    NewWindow,
    /// Exit the background-resident Onyx process completely.
    Quit,
}

type TrayCallback = Arc<dyn Fn(TrayCommand) + Send + Sync>;

struct TrayWindowState {
    callback: TrayCallback,
    hicon_raw: isize,
    tip: [u16; 128],
    taskbar_created_msg: u32,
    menu_open: bool,
    shutdown: Arc<AtomicBool>,
    _icon_guard: Option<OwnedTrayIcon>,
}

static TRAY_WINDOWS: LazyLock<Mutex<HashMap<isize, TrayWindowState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static TRAY_WINDOW_CLASS: OnceLock<Result<(), String>> = OnceLock::new();

fn tray_registry() -> MutexGuard<'static, HashMap<isize, TrayWindowState>> {
    TRAY_WINDOWS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// RAII guard for a non-shared `HICON` loaded via `LoadImageW` (stored as `isize` for `Send`).
struct OwnedTrayIcon(isize);

impl Drop for OwnedTrayIcon {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: `self.0` is a non-shared icon handle returned by `LoadImageW`.
            let _ = unsafe { DestroyIcon(HICON(self.0 as _)) };
        }
    }
}

fn build_notify_icon_data(hwnd: HWND, hicon_raw: isize, tip: [u16; 128]) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY_CALLBACK,
        hIcon: HICON(hicon_raw as _),
        szTip: tip,
        ..Default::default()
    }
}

struct MenuGuard(HMENU);

impl Drop for MenuGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an owned popup menu handle created by `CreatePopupMenu`.
            let _ = unsafe { DestroyMenu(self.0) };
        }
    }
}

/// RAII handle for the active Windows System Tray icon and its hidden message thread.
///
/// Dropping this handle removes the icon via `Shell_NotifyIconW(NIM_DELETE)` and
/// shuts down the tray message loop cleanly.
#[derive(Debug)]
pub struct TrayIcon {
    hwnd: isize,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl TrayIcon {
    /// Returns the native `HWND` of the hidden tray message window.
    #[must_use]
    pub const fn hwnd(&self) -> isize {
        self.hwnd
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if self.hwnd != 0 {
            let window = HWND(self.hwnd as _);
            // SAFETY: `IsWindow` safely probes handle validity and `PostMessageW` asks the
            // owning tray thread to dismiss any active menu, delete the notify icon, and destroy its window.
            unsafe {
                if IsWindow(Some(window)).as_bool() {
                    let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
        }
        if let Some(thread) = self.thread.take()
            && std::thread::current().id() != thread.thread().id()
        {
            let _ = thread.join();
        }
    }
}

/// Starts the Windows System Tray icon on a dedicated message-loop thread.
///
/// Left-clicking or double-clicking the tray icon triggers [`TrayCommand::Open`].
/// Right-clicking opens a native context menu with **Open Onyx**, **New Window**,
/// and **Quit**.
pub fn start_tray_icon<F>(tooltip: &str, on_command: F) -> OnyxResult<TrayIcon>
where
    F: Fn(TrayCommand) + Send + Sync + 'static,
{
    let callback: TrayCallback = Arc::new(on_command);
    let tooltip = tooltip.to_string();
    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_worker = Arc::clone(&shutdown);
    let (ready_tx, ready_rx) = mpsc::sync_channel::<OnyxResult<isize>>(1);

    let thread = std::thread::Builder::new()
        .name("onyx-tray".to_string())
        .spawn(move || run_tray_thread(&tooltip, callback, shutdown_worker, ready_tx))
        .map_err(|err| OnyxError::Platform {
            message: format!("Could not spawn the system tray thread: {err}"),
        })?;

    match ready_rx.recv() {
        Ok(Ok(hwnd)) => Ok(TrayIcon {
            hwnd,
            shutdown,
            thread: Some(thread),
        }),
        Ok(Err(err)) => {
            let _ = thread.join();
            Err(err)
        }
        Err(_) => {
            let _ = thread.join();
            Err(OnyxError::Platform {
                message: "System tray thread exited before registering the icon".to_string(),
            })
        }
    }
}

/// Encodes `tip` into a null-terminated UTF-16 `[u16; 128]` buffer matching `NOTIFYICONDATAW::szTip`.
pub(crate) fn encode_tray_tip(tip: &str) -> [u16; 128] {
    let mut out = [0u16; 128];
    let mut len = 0usize;
    for ch in tip.chars() {
        let mut buf = [0u16; 2];
        let encoded = ch.encode_utf16(&mut buf);
        // Reserve the final slot for the mandatory NUL terminator.
        if len + encoded.len() >= out.len() {
            break;
        }
        out[len..len + encoded.len()].copy_from_slice(encoded);
        len += encoded.len();
    }
    out[len] = 0;
    out
}

/// Maps a tray callback `lParam` event code onto an immediate restore command,
/// returning `None` for context-menu triggers or unrelated mouse moves.
pub(crate) const fn parse_tray_mouse_event(event: u32) -> Option<TrayCommand> {
    match event {
        WM_LBUTTONUP | WM_LBUTTONDBLCLK => Some(TrayCommand::Open),
        _ => None,
    }
}

/// Maps a tray context menu item ID returned by `TrackPopupMenuEx` to [`TrayCommand`].
pub(crate) const fn tray_command_from_menu_id(id: usize) -> Option<TrayCommand> {
    match id {
        MENU_ID_OPEN => Some(TrayCommand::Open),
        MENU_ID_NEW_WINDOW => Some(TrayCommand::NewWindow),
        MENU_ID_QUIT => Some(TrayCommand::Quit),
        _ => None,
    }
}

fn load_tray_icon_handle() -> (isize, Option<OwnedTrayIcon>) {
    // SAFETY: `GetModuleHandleW(PCWSTR::null())` returns the current executable module handle.
    if let Ok(module) = unsafe { GetModuleHandleW(PCWSTR::null()) } {
        // SAFETY: Queries standard small tray icon dimensions and loads resource ID 1
        // embedded by `onyx-ui-gpui/build.rs`.
        let loaded = unsafe {
            LoadImageW(
                Some(HINSTANCE(module.0)),
                PCWSTR(EXE_ICON_RESOURCE_ID as *const u16),
                IMAGE_ICON,
                GetSystemMetrics(SM_CXSMICON),
                GetSystemMetrics(SM_CYSMICON),
                LR_DEFAULTCOLOR,
            )
        };
        if let Ok(handle) = loaded {
            let raw = handle.0 as isize;
            if raw != 0 {
                return (raw, Some(OwnedTrayIcon(raw)));
            }
        }
    }

    // Fallback for test binaries without embedded resources: shared system application icon.
    // SAFETY: `IDI_APPLICATION` is a valid predefined system icon ID and must not be destroyed.
    let fallback = unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default();
    (fallback.0 as isize, None)
}

fn run_tray_thread(
    tooltip: &str,
    callback: TrayCallback,
    shutdown: Arc<AtomicBool>,
    ready: SyncSender<OnyxResult<isize>>,
) {
    let window = match create_tray_window() {
        Ok(window) => window,
        Err(err) => {
            let _ = ready.send(Err(err));
            return;
        }
    };
    let key = window.0 as isize;
    let (hicon_raw, icon_guard) = load_tray_icon_handle();
    let tip = encode_tray_tip(tooltip);
    let nid = build_notify_icon_data(window, hicon_raw, tip);

    // SAFETY: `TaskbarCreated` is a static wide string literal registered to detect Explorer restarts.
    let taskbar_created_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };

    // SAFETY: `nid` has valid `cbSize` and `hWnd` pointing to our live window on this thread.
    let added = unsafe { Shell_NotifyIconW(NIM_ADD, &raw const nid) }.as_bool();
    if !added {
        // SAFETY: `window` was created on this thread and must be destroyed before returning.
        unsafe {
            let _ = DestroyWindow(window);
        }
        let _ = ready.send(Err(OnyxError::Platform {
            message: "Shell_NotifyIconW(NIM_ADD) failed to register system tray icon".to_string(),
        }));
        return;
    }

    tray_registry().insert(
        key,
        TrayWindowState {
            callback,
            hicon_raw,
            tip,
            taskbar_created_msg,
            menu_open: false,
            shutdown: Arc::clone(&shutdown),
            _icon_guard: icon_guard,
        },
    );

    if ready.send(Ok(key)).is_err() {
        remove_notify_icon_and_state(key);
        // SAFETY: `window` belongs to this thread.
        unsafe {
            let _ = DestroyWindow(window);
        }
        return;
    }

    run_message_loop(&shutdown);

    remove_notify_icon_and_state(key);
    // SAFETY: `window` belongs to this thread; destroying an already-destroyed window is harmless.
    unsafe {
        if IsWindow(Some(window)).as_bool() {
            let _ = DestroyWindow(window);
        }
    }
}

fn remove_notify_icon_and_state(key: isize) {
    if let Some(state) = tray_registry().remove(&key) {
        let nid = build_notify_icon_data(HWND(key as _), state.hicon_raw, state.tip);
        // SAFETY: `nid` identifies the notify icon owned by this window.
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &raw const nid) };
    }
}

fn run_message_loop(shutdown: &AtomicBool) {
    let mut msg = MSG::default();
    while !shutdown.load(Ordering::Acquire) {
        // SAFETY: `msg` is a writable `MSG` buffer for this thread's queue.
        let result = unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.0;
        if result == 0 || result == -1 {
            break;
        }
        // SAFETY: `msg` was populated by `GetMessageW` above.
        unsafe {
            let _ = TranslateMessage(&raw const msg);
            DispatchMessageW(&raw const msg);
        }
    }
}

fn window_class_name() -> PCWSTR {
    w!("OnyxTrayWindow")
}

fn ensure_window_class() -> OnyxResult<()> {
    let outcome = TRAY_WINDOW_CLASS.get_or_init(|| {
        // SAFETY: `GetModuleHandleW(None)` returns the executable module handle for this process.
        let instance = unsafe { GetModuleHandleW(None) }
            .map_err(|err| format!("GetModuleHandleW failed for tray window: {err}"))?;
        let class = WNDCLASSW {
            style: WNDCLASS_STYLES(0),
            lpfnWndProc: Some(tray_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: HINSTANCE(instance.0),
            hIcon: HICON::default(),
            hCursor: HCURSOR::default(),
            hbrBackground: HBRUSH::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: window_class_name(),
        };
        // SAFETY: `class` references `'static` class name and `extern "system"` wndproc.
        let atom = unsafe { RegisterClassW(&raw const class) };
        if atom == 0 {
            // SAFETY: `GetLastError` reads this thread's last error code.
            let last = unsafe { GetLastError() };
            if last != ERROR_CLASS_ALREADY_EXISTS {
                return Err(format!(
                    "RegisterClassW failed for tray window (error {})",
                    last.0
                ));
            }
        }
        Ok(())
    });

    match outcome {
        Ok(()) => Ok(()),
        Err(message) => Err(OnyxError::Platform {
            message: message.clone(),
        }),
    }
}

fn create_tray_window() -> OnyxResult<HWND> {
    ensure_window_class()?;

    // SAFETY: `GetModuleHandleW(None)` returns the executable module handle for this process.
    let instance = unsafe { GetModuleHandleW(None) }.map_err(|err| OnyxError::Platform {
        message: format!("GetModuleHandleW failed while creating tray window: {err}"),
    })?;

    // SAFETY: Class is registered above. Hidden top-level `WS_OVERLAPPED` window receives
    // `"TaskbarCreated"` broadcasts when Explorer restarts.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            window_class_name(),
            window_class_name(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(HINSTANCE(instance.0)),
            None,
        )
    }
    .map_err(|err| OnyxError::Platform {
        message: format!("CreateWindowExW failed for tray window: {err}"),
    })
}

fn dispatch_tray_command(hwnd: HWND, command: TrayCommand) {
    let callback = tray_registry()
        .get(&(hwnd.0 as isize))
        .map(|state| Arc::clone(&state.callback));
    let Some(callback) = callback else {
        return;
    };
    let _ = std::panic::catch_unwind(AssertUnwindSafe(|| callback(command)));
}

fn show_tray_context_menu(hwnd: HWND) {
    let key = hwnd.0 as isize;
    {
        let mut reg = tray_registry();
        let Some(state) = reg.get_mut(&key) else {
            return;
        };
        if state.menu_open {
            return;
        }
        state.menu_open = true;
    }

    let selected = run_popup_menu(hwnd);

    if let Some(state) = tray_registry().get_mut(&key) {
        state.menu_open = false;
    }

    if let Some(command) = selected {
        dispatch_tray_command(hwnd, command);
    }
}

fn run_popup_menu(hwnd: HWND) -> Option<TrayCommand> {
    // SAFETY: Creates a popup menu immediately wrapped in `MenuGuard`.
    let menu = unsafe { CreatePopupMenu() }.ok()?;
    let guard = MenuGuard(menu);

    let open_label = to_wide_null(OsStr::new("Open Onyx"));
    let new_win_label = to_wide_null(OsStr::new("New Window"));
    let quit_label = to_wide_null(OsStr::new("Quit"));

    // SAFETY: `guard.0` is a valid `HMENU` and all string pointers are NUL-terminated UTF-16.
    unsafe {
        let _ = AppendMenuW(
            guard.0,
            MF_STRING,
            MENU_ID_OPEN,
            PCWSTR(open_label.as_ptr()),
        );
        let _ = AppendMenuW(
            guard.0,
            MF_STRING,
            MENU_ID_NEW_WINDOW,
            PCWSTR(new_win_label.as_ptr()),
        );
        let _ = AppendMenuW(guard.0, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            guard.0,
            MF_STRING,
            MENU_ID_QUIT,
            PCWSTR(quit_label.as_ptr()),
        );
        let _ = SetMenuDefaultItem(guard.0, 0, 1);
    }

    let mut pt = POINT::default();
    // SAFETY: `pt` is a stack-allocated `POINT`.
    if unsafe { GetCursorPos(&raw mut pt) }.is_err() {
        return None;
    }

    // SAFETY: Per MSDN Q135788, `SetForegroundWindow` before `TrackPopupMenuEx` and a trailing
    // `WM_NULL` post ensure clicking outside the popup menu dismisses it cleanly.
    let chosen = unsafe {
        let _ = SetForegroundWindow(hwnd);
        let res = TrackPopupMenuEx(
            guard.0,
            (TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY).0,
            pt.x,
            pt.y,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        res.0
    };

    if chosen <= 0 {
        None
    } else {
        tray_command_from_menu_id(chosen as usize)
    }
}

unsafe extern "system" fn tray_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let key = hwnd.0 as isize;
    match msg {
        WM_TRAY_CALLBACK => {
            let event = (lparam.0 as u32) & 0xFFFF;
            if let Some(cmd) = parse_tray_mouse_event(event) {
                dispatch_tray_command(hwnd, cmd);
            } else if matches!(event, WM_RBUTTONUP | WM_CONTEXTMENU) {
                show_tray_context_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if let Some(state) = tray_registry().get(&key) {
                state.shutdown.store(true, Ordering::Release);
            }
            // SAFETY: Dismiss any active modal popup menu on this thread before destroying
            // the window so `TrackPopupMenuEx` exits cleanly without blocking shutdown.
            let _ = unsafe { EndMenu() };
            remove_notify_icon_and_state(key);
            // SAFETY: `hwnd` belongs to this window procedure's thread.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Some(state) = tray_registry().get(&key) {
                state.shutdown.store(true, Ordering::Release);
            }
            // SAFETY: `PostQuitMessage` stops the dedicated tray message loop.
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            remove_notify_icon_and_state(key);
            // SAFETY: Forwarding `WM_NCDESTROY` to the default window procedure.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        _ => {
            let readd = {
                let reg = tray_registry();
                reg.get(&key).and_then(|state| {
                    (state.taskbar_created_msg != 0 && msg == state.taskbar_created_msg)
                        .then_some((state.hicon_raw, state.tip))
                })
            };
            if let Some((hicon_raw, tip)) = readd {
                let nid = build_notify_icon_data(hwnd, hicon_raw, tip);
                // SAFETY: Explorer restarted; re-register the notify icon.
                let _ = unsafe { Shell_NotifyIconW(NIM_ADD, &raw const nid) };
                return LRESULT(0);
            }
            // SAFETY: Forwarding unrelated messages to the default window procedure.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::WM_MOUSEMOVE;

    #[test]
    fn encodes_tray_tip_with_null_termination_and_utf16_safety() {
        let short = encode_tray_tip("Onyx");
        assert_eq!(crate::wide_slice_to_string(&short), "Onyx");

        // Ensure long strings (including multi-UTF-16 emoji) stay <= 127 code units + trailing NUL.
        let long = "🦀".repeat(100);
        let encoded = encode_tray_tip(&long);
        assert_eq!(encoded[127], 0);
        let decoded = crate::wide_slice_to_string(&encoded);
        assert!(decoded.chars().all(|c| c == '🦀'));
        assert_eq!(decoded.chars().count(), 63);
    }

    #[test]
    fn maps_tray_mouse_events_and_menu_ids() {
        assert_eq!(
            parse_tray_mouse_event(WM_LBUTTONUP),
            Some(TrayCommand::Open)
        );
        assert_eq!(
            parse_tray_mouse_event(WM_LBUTTONDBLCLK),
            Some(TrayCommand::Open)
        );
        assert_eq!(parse_tray_mouse_event(WM_RBUTTONUP), None);
        assert_eq!(parse_tray_mouse_event(WM_MOUSEMOVE), None);

        assert_eq!(
            tray_command_from_menu_id(MENU_ID_OPEN),
            Some(TrayCommand::Open)
        );
        assert_eq!(
            tray_command_from_menu_id(MENU_ID_NEW_WINDOW),
            Some(TrayCommand::NewWindow)
        );
        assert_eq!(
            tray_command_from_menu_id(MENU_ID_QUIT),
            Some(TrayCommand::Quit)
        );
        assert_eq!(tray_command_from_menu_id(0), None);
        assert_eq!(tray_command_from_menu_id(9999), None);
    }

    #[test]
    fn tray_icon_starts_and_cleans_up_when_shell_is_available() {
        // In an interactive Windows session this exercises real `Shell_NotifyIconW(NIM_ADD/DELETE)`.
        // If run in a headless/session-0 environment without an explorer taskbar, `NIM_ADD` may
        // legitimately return `Err(OnyxError::Platform { .. })`.
        if let Ok(tray) = start_tray_icon("Onyx Test Tray", |_| {}) {
            assert_ne!(tray.hwnd(), 0);
            drop(tray);
        }
    }

    #[test]
    fn tray_icon_drop_on_own_thread_does_not_self_join() {
        let (handle_tx, handle_rx) = mpsc::channel::<JoinHandle<()>>();
        let (done_tx, done_rx) = mpsc::channel::<()>();

        let join = std::thread::spawn(move || {
            let my_handle = handle_rx.recv().unwrap();
            let tray = TrayIcon {
                hwnd: 0,
                shutdown: Arc::new(AtomicBool::new(false)),
                thread: Some(my_handle),
            };
            drop(tray);
            let _ = done_tx.send(());
        });

        handle_tx.send(join).unwrap();
        done_rx.recv().unwrap();
    }

    #[test]
    fn tray_window_wm_close_sets_shutdown_and_exits_message_loop() {
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_worker = Arc::clone(&shutdown);
        let (hwnd_tx, hwnd_rx) = mpsc::sync_channel::<isize>(1);

        let thread = std::thread::spawn(move || {
            let window = create_tray_window().unwrap();
            let key = window.0 as isize;
            tray_registry().insert(
                key,
                TrayWindowState {
                    callback: Arc::new(|_| {}),
                    hicon_raw: 0,
                    tip: [0; 128],
                    taskbar_created_msg: 0,
                    menu_open: false,
                    shutdown: Arc::clone(&shutdown_worker),
                    _icon_guard: None,
                },
            );
            hwnd_tx.send(key).unwrap();
            run_message_loop(&shutdown_worker);
            remove_notify_icon_and_state(key);
            // SAFETY: Cleanup if the window survived loop termination.
            unsafe {
                if IsWindow(Some(window)).as_bool() {
                    let _ = DestroyWindow(window);
                }
            }
        });

        let hwnd = hwnd_rx.recv().unwrap();
        let tray = TrayIcon {
            hwnd,
            shutdown: Arc::clone(&shutdown),
            thread: Some(thread),
        };
        drop(tray);
        assert!(shutdown.load(Ordering::Acquire));
    }
}
