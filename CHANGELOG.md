# Changelog

All notable changes to **Onyx** are documented in this file.

The format is loosely based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

## [0.2.0] - 2026-12-03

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
  - Instant cached size display in `Auto` and `On Demand` modes plus Command Palette on-demand recalculation (`calculate-folder-sizes`), with `notify` watcher deduplication when NTFS USN monitoring covers a volume.
- **Flattened Subtree Mode & Extension Filter Chips** (`onyx-fs`, `onyx-ui-gpui`):
  - Recursive directory flattening (`Ctrl+Shift+F`, bounded depth/entry caps) with top-extension filter chips, relative subfolder badges, and flattened fuzzy matching.
- **Batch Rename Tokens & Regex Mode** (`onyx-ui-gpui::explorer::batch_rename`):
  - Dynamic tokens (`{name}`, `{ext}`, `{parent}`, `{date}`, `{time}`, `{mtime}`, `{seq}`, `{seq:N}`, `{uuid}`), interactive token/regex chips, and regex search/replace with capture groups.
- **Custom Hotkeys & 2-Key Sequences** (`onyx-config::keybindings`, `onyx-ui-gpui::explorer::keybindings`):
  - User-configurable `KeyChord` / `KeySequence` bindings in `config.toml` (including Vi-style `G H`, `G D`, `G K`, `G O`, `G G`, `Shift+G`), live Settings rebinding UI, and dynamic Command Palette shortcut badges.
- **Configurable UI Density & Custom `.toml` Themes** (`onyx-config::custom_theme`, `onyx-ui-gpui::theme`):
  - `Compact` (26 px) / `Cozy` (33 px) / `Comfortable` (40 px) density modes and user `.toml` theme loading with sample theme generator (`create-sample-theme`).
- **Horizontal/Vertical Split Presets & NTFS MFT Fast Enumeration** (`onyx-config`, `onyx-windows::usn`, `onyx-ui-gpui`):
  - Switchable `Vertical` / `Horizontal` dual-pane splits, built-in & user-saved `WorkspacePreset`s (`Focus`, `Dual V`, `Dual H`, `Inspector`), and `FSCTL_ENUM_USN_DATA` MFT volume enumeration helpers (`enumerate_mft_volume_entries`, `build_mft_subtree_counts`).
- **Full `Redo`, Multi-Step Undo History & `Win+E` Intercept** (`onyx-operations`, `onyx-windows::default_explorer`, `onyx-config::keybindings`, `onyx-ui-gpui`):
  - Dual Undo/Redo journal (`redo_last`, `undo_history_snapshot`), Undo History modal (`Ctrl+Shift+H`), toolbar `Redo`/`History` buttons, and HKCU `Win+E` Explorer intercept toggle + 1-click Windows Explorer defaults rollback in Settings.
- **Archives as Virtual Folders & `.rar` Support** (`onyx-core`, `onyx-operations::archive`, `onyx-ui-gpui`):
  - Seamless in-pane browsing of `.zip`, `.tar.gz`/`.tgz`, `.7z`, and `.rar` containers via `<archive>::<inner>` virtual paths, bounded archive listing cache, direct preview/Quick Look & file open, copy-out (`Ctrl+C`/`Ctrl+V` + drag-out), and read/extract for RAR4/RAR5 via Windows `bsdtar` (`CREATE_NO_WINDOW`).
- **Direct FTP (`ftp://`) & SFTP (`sftp://`) Client and Sidebar Manager** (`onyx-core`, `onyx-config`, `onyx-fs::remote`, `onyx-ui-gpui`):
  - Pure-Rust async RFC 959 FTP client and Windows OpenSSH `sftp.exe` batch backend, `RemoteVirtualPath` address-bar navigation & breadcrumbs, in-memory-only credentials (never written to `config.toml`), Sidebar **REMOTE** connection profiles (`RemoteConnectionProfile`), remote preview/open, copy/drag upload & download, mkdir, rename, and delete.

### Changed
- **Explorer Module Split & Non-Pinned Icon Cache Trimming** (`crates/onyx-ui-gpui/src/explorer/`, `icons.rs`):
  - Refactored `explorer.rs` into focused submodules (`mod.rs`, `folder_sizes.rs`, `batch_rename.rs`, `tags.rs`, `keybindings.rs`) and added `ShellIconStore::trim_non_pinned` to drop transient decoded icons/raw RGBA buffers on aggressive idle trim (`17.68 MB` 4 s idle `WorkingSet64`).
- **Idle Working-Set Optimization (`< 50 MB` Target Met)**:
  - Tuned bounded LRU cache defaults (`DirectoryCache` 64 -> 32, `ThumbnailCache` 128 -> 64), added `PRAGMA shrink_memory` helpers across SQLite stores, and wired Win32 `SetProcessWorkingSetSize` trimming on tray hide and settled startup (measured 4 s idle `WorkingSet64` of `17.36 MB`).
- **Packaging & Release Verification**:
  - Verified `scripts/package-portable.ps1` ZIP creation (`SHA-256` verified) and `scripts/package-wix.ps1` XML manifest validation (`packaging/wix/onyx.wxs`).
