# Changelog

All notable changes to **Onyx** are documented in this file.

The format is loosely based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added
- **NTFS USN Change Journal Real-Time Indexing** (`onyx-windows::usn`, `onyx-search::usn_monitor`, `onyx-ui-gpui`):
  - Bounds-checked zero-`unsafe` USN v2 binary record parser (`parse_usn_v2_buffer`) and stateful `UsnVolumeReader` (`FSCTL_READ_USN_JOURNAL`, `OpenFileById`, `GetFinalPathNameByHandleW` with bounded 16,384-entry FRN cache).
  - Persistent SQLite `usn_checkpoints` table and `UsnVolumePool` integrated into `IncrementalIndexer` with seamless non-elevated `notify` fallback and `Index ready (USN)` UI status indicator.
- **Full `.7z` Archive Creation, Listing & Extraction** (`onyx-operations::archive`):
  - Multi-format archive engine supporting `.zip`, `.tar.gz`/`.tgz`, and `.7z` creation (`write_7z_to_temp` via `sevenz-rust2`) with Zip-Slip, symlink, bomb, and cancellation guards, exposed in the context menu and Command Palette (`compress-7z`).
- **SQLite-Persisted Color File Tags** (`onyx-core::FileTag`, `onyx-cache::MetadataStore`, `onyx-ui-gpui`):
  - Seven color tags (`Red`, `Orange`, `Yellow`, `Green`, `Blue`, `Purple`, `Gray`) stored in `metadata.sqlite`, with collapsible Sidebar **TAGS** filter (`ListMode::Tagged`), Details/Grid color dots, Context Menu **Tags** strip, and Command Palette commands.
- **Direct Mouse-Drag Column Reordering & Per-Folder Views** (`onyx-config`, `onyx-ui-gpui`):
  - Drag non-`Name` columns directly in the Details header to reorder with live drop indicator and per-folder view persistence, alongside header width dragging and context-menu visibility toggles.
- **Inline Collapsible Tree View** (`onyx-core::tree`, `onyx-ui-gpui`):
  - Expand/collapse subfolders inline in Details view with arrow-key hierarchy navigation and subtree watcher refresh.
- **SMB / UNC Network Share Discovery & Connect Modal** (`onyx-windows::network`, `onyx-ui-gpui`):
  - Safe `WNetAddConnection2W`, `WNetCancelConnection2W`, `WNetOpenEnumW`, and `NetShareEnum` wrappers, Sidebar Network section, bare `\\server` share browsing, and credential prompt modal.
- **Warm System Tray Background Mode & Cold-Start Optimizations** (`onyx-windows::tray`, `startup`, `window_state`):
  - `--background` Win32 system tray mode with `SW_HIDE`/`SW_RESTORE` reopen in `~14.8 ms` via Named-Pipe IPC, HKCU startup registration, preflight `FsEngine::enumerate_dir` before Frame 1, synchronous pre-window theme/bounds load, and persistent `SidebarIconStore`.
- **Three-State Folder Size Calculation** (`Auto` / `On Demand` / `Off` in `onyx-config::FolderSizeMode`):
  - Instant cached size display in `Auto` and `On Demand` modes plus Command Palette on-demand recalculation (`calculate-folder-sizes`).

### Changed
- **Idle Working-Set Optimization (`< 50 MB` Target Met)**:
  - Tuned bounded LRU cache defaults (`DirectoryCache` 64 -> 32, `ThumbnailCache` 128 -> 64), added `PRAGMA shrink_memory` helpers across SQLite stores, and wired Win32 `SetProcessWorkingSetSize` trimming on tray hide and settled startup (measured 4 s idle `WorkingSet64` of `17.36 MB`).
- **Packaging & Release Verification**:
  - Verified `scripts/package-portable.ps1` ZIP creation (`SHA-256` verified) and `scripts/package-wix.ps1` XML manifest validation (`packaging/wix/onyx.wxs`).
