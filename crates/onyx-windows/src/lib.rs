//! Isolated Win32, COM, DWM, and Windows Shell integration for Onyx.
//!
//! All `unsafe` Win32/COM/Shell calls in the workspace live strictly inside this crate,
//! wrapped with safe Rust APIs, explicit `// SAFETY:` comments, and RAII resource guards.

pub mod clipboard;
pub mod com;
pub mod conpty;
mod console;
pub mod context_menu;
pub mod default_explorer;
pub mod dnd;
pub mod drives;
pub mod dwm;
mod fast_recycle;
pub mod fast_scan;
pub mod hotplug;
pub mod icons;
pub mod known_folders;
pub mod media;
pub mod media_player;
pub mod mouse_nav;
pub mod network;
pub mod recycle_bin;
pub mod shell;
pub mod single_instance;
pub mod startup;
pub mod theme;
pub mod thumbnails;
pub mod transfer;
pub mod tray;
pub mod usn;
pub mod window_state;

pub use clipboard::{get_clipboard_files, set_clipboard_files};
pub use com::ComGuard;
pub use console::attach_parent_console;
pub use context_menu::show_context_menu;
pub use default_explorer::{
    is_default_file_manager, is_win_e_intercept_enabled, restore_windows_explorer_defaults,
    set_default_file_manager, set_win_e_intercept,
};
pub use dnd::{
    DragImageSource, DragOutcome, DropEvent, DropTargetGuard, decode_cf_hdrop, encode_cf_hdrop,
    register_file_drop_target, start_external_file_drag,
};
pub use drives::{enumerate_drives, free_disk_space};
pub use dwm::{
    apply_titlebar_colors, apply_window_backdrop, has_system_font_family, set_window_icon_from_exe,
};
pub use fast_scan::{
    BackgroundPriorityGuard, FastDirEntry, recommend_scan_workers, scan_dir_entries,
};
pub use hotplug::{
    DriveChangeEvent, DriveChangeKind, VolumeHotplugWatcher, decode_unit_mask,
    start_volume_hotplug_watcher,
};
pub use icons::{
    IconSize, RgbaIcon, extract_drive_icon_rgba, extract_existing_icon_rgba,
    extract_file_icon_rgba, extract_file_icon_rgba_sized, extract_icon_from_location_rgba,
    extract_path_icon_rgba, extract_path_icon_rgba_sized, recycle_bin_icon_rgba,
};
pub use known_folders::enumerate_known_folders;
pub use media::{MediaMetadata, extract_media_metadata};
pub use media_player::{
    InlineMediaPlayer, MediaPlaybackStatus, MediaPlaybackUpdate, VideoFrame, format_media_time,
};
pub use mouse_nav::{
    MouseNavDirection, MouseNavHook, install_mouse_nav_hook, uninstall_mouse_nav_hook,
};
pub use network::{
    ConnectShareRequest, NetworkConnection, NetworkShareKind, RemoteShareInfo,
    connect_network_share, disconnect_network_share, enumerate_network_connections,
    enumerate_server_shares, format_wnet_error, merge_network_connections, normalize_drive_letter,
    validate_unc_path, validate_unc_server,
};
pub use recycle_bin::{
    RecycleBinItem, empty_recycle_bin, enumerate_recycle_bin, restore_recycle_bin_item,
    restore_recycle_bin_items,
};
pub use shell::{
    FolderApp, TerminalProfile, discover_installed_folder_apps, launch_folder_in_app,
    launch_terminal, launch_terminal_with_profile, open_file, open_with_dialog, recycle_paths,
    set_desktop_wallpaper, set_lock_screen_wallpaper, show_properties_dialog,
};
pub use single_instance::{
    IpcCommand, SingleInstanceServer, default_ipc_pipe_name, focus_window,
    is_existing_instance_running, is_pipe_running, start_single_instance_server,
    start_single_instance_server_at, try_send_to_existing_instance, try_send_to_pipe,
};
pub use startup::{
    ONYX_RUN_VALUE_NAME, RUN_SUBKEY, command_matches_startup, format_startup_command,
    is_launch_at_startup, set_launch_at_startup,
};
pub use theme::{detect_system_accent_hex, detect_system_theme};
pub use thumbnails::{ShellThumbnail, extract_shell_thumbnail_rgba};
pub use transfer::{
    CopyFileOptions, MappedReadOnlyFile, StorageMediaKind, copy_file_fast, detect_storage_media,
    is_path_on_ssd, preallocate_file, recommended_small_file_workers, recommended_transfer_workers,
    rename_without_replace, try_clone_file_refs,
};
pub use tray::{TrayCommand, TrayIcon, start_tray_icon};
pub use usn::{
    MftEntry, UsnBatch, UsnCapability, UsnReadError, UsnRecord, UsnVolumeReader,
    build_mft_subtree_counts, enumerate_mft_volume_entries, extract_volume_letter,
    get_file_reference_number, parse_usn_v2_buffer, probe_ntfs_usn_capability,
};
pub use window_state::{hide_window, is_window_visible, restore_window, trim_process_working_set};

use onyx_core::{OnyxError, OnyxResult};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

fn own_window(hwnd: isize) -> OnyxResult<HWND> {
    let window = HWND(hwnd as _);
    let mut process = 0;
    // SAFETY: The query accepts any HWND value and writes to a valid process ID output.
    let (thread, own_process) = unsafe {
        (
            GetWindowThreadProcessId(window, Some(&raw mut process)),
            GetCurrentProcessId(),
        )
    };
    if thread == 0 || process != own_process {
        return Err(OnyxError::Platform {
            message: format!("HWND 0x{hwnd:X} is not a window in the current process"),
        });
    }
    Ok(window)
}

/// Encodes an `OsStr` into a null-terminated UTF-16 buffer suitable for Win32 `*W` APIs.
pub(crate) fn to_wide_null(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

/// Decodes a null-terminated UTF-16 slice into a `String`, stopping at the first `0`.
pub(crate) fn wide_slice_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}
