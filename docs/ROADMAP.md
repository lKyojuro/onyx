# Onyx Development Roadmap

## Phase 0 — Foundation
- [x] Repository & Cargo workspace initialization
- [x] Architecture & ADR documentation
- [x] CI pipeline configuration
- [x] Native Windows 11 Slint application window with design tokens

## Phase 1 — Functional Explorer
- [x] Asynchronous directory navigation with generation tokens
- [x] Sidebar (Home, Favorites, Known Folders, Drives with free-space indicators)
- [x] Editable address bar with breadcrumb segments
- [x] Virtualized file list with natural sorting and column headers
- [x] File metadata formatting and native Windows file icons
- [x] Onyx Dark Graphite and Light themes + system accent integration

## Phase 2 — Productivity
- [x] Multi-tab navigation & tab switching/closing/reordering
- [x] Back/forward navigation history
- [x] Favorites & pinned directories
- [x] Keyboard shortcuts (`Ctrl+T`, `Ctrl+W`, `Ctrl+L`, `Ctrl+F`, `Ctrl+K`, `F2`, `F5`, `Alt+Left/Right/Up`, `Space`, `Delete`, `Ctrl+C/X/V/Z`)
- [x] Copy, move, rename, new folder, duplicate, Windows Recycle Bin deletion
- [x] Live operation progress and cancellation
- [x] Windows clipboard file list integration & undo journal

## Phase 3 — Advanced Functionality
- [x] Dual-pane split mode
- [x] On-demand file preview pane & Spacebar Quick Look
- [x] Command palette (`Ctrl+K`)
- [x] Windows Terminal integration
- [x] Crash-safe session restoration
- [x] Asynchronous streaming background search with filters

## Phase 4 — Native Integration
- [x] Native Windows Properties dialog (`ShellExecuteExW` "properties")
- [x] Native file associations & Open With
- [x] Native Windows 11 DWM Mica / dark titlebar integration
- [x] Native Windows shell icons & known folders (`SHGetKnownFolderPath`)
- [x] COM STA guards & graceful fallbacks
- [x] System theme & accent color registry detection

## Phase 5 — Performance
- [x] Virtualized Slint `ListView` models for large directories
- [x] Bounded LRU caches for snapshots & icons
- [x] SQLite FTS5 persistent search index & incremental updater
- [x] NTFS USN Journal capability probe & graceful fallback
- [x] Reproducible Criterion benchmarks (`benchmarks/fs_benchmarks.rs`)

## Phase 6 — Production Readiness
- [x] Fault-injection & edge-case tests in isolated temporary directories
- [x] Crash-safe atomic config & session recovery
- [x] Release profile optimization (`LTO = "fat"`, `opt-level = "s"`, symbol stripping)
- [x] Packaging & distribution documentation (Portable ZIP, WiX MSI, MSIX, GitHub Release workflow)

## Phase 7 — v0.2 Power-User & Native Polish
- [x] Native Settings overlay (`Ctrl+,`) with live apply & atomic TOML persistence
- [x] Incremental SQLite FTS5 search index auto-updater (`notify` watcher + debounced reconciliation)
- [x] Safe ZIP archive engine (Create, Extract Here/To Folder, Browse overlay, Zip-Slip & Zip-Bomb guards)
- [x] Native Windows Drag & Drop (inbound `WM_DROPFILES`, outbound OLE `DoDragDrop`, compact internal drag preview)
- [x] Async LRU image thumbnails in Grid view (with OneDrive cloud-placeholder hydration protection)
- [x] Native Windows Shell icons for known folders and drives in the sidebar
- [x] Onyx logo-derived color palette & responsive 960px toolbar / modal mutual-exclusion polish
- [x] Asynchronous folder size calculation with LRU cache and proportional size bars in Details view
- [x] `%ENV%` variable expansion (`%APPDATA%`, `%USERPROFILE%`, `%TEMP%`, …) and live address bar path autocomplete

## Phase 8 — Path to v1.0 (Active)
- [x] Primary UI cutover to GPUI (`onyx-ui-gpui` with `gpui-kit` + `gpui-fast` on DirectX 11, ADR 0004; idle RAM reduced by ~75% to ~67 MB)
- [x] Performance & Feature Sprint — Phase A ("Feel Instant"):
  - [x] Named-pipe single-instance IPC (`onyx-windows/src/single_instance.rs`, `< 40 ms` warm launch, median `14.83 ms`), `--new-window` / `--background` flags, and deferred post-Frame-1 startup (`IndexController`, watchers, clipboard monitor, lazily created hidden `InputState`s, lazy Rayon global pool)
  - [x] SSD-aware high-speed copy/move engine (`CopyFile2` + `COPY_FILE_NO_BUFFERING`, parallel small-file copy on SSD, ReFS `FSCTL_DUPLICATE_EXTENTS_TO_FILE` block cloning)
  - [x] Low-priority `FindFirstFileExW` (`THREAD_MODE_BACKGROUND_BEGIN`) folder size scanner with batched SQLite bottom-up subtree caching (`FolderSizeStore::upsert_batch`)
- [x] Performance & Feature Sprint — Phase B.1:
  - [x] Native Windows Shell thumbnails via `IShellItemImageFactory::GetImage` (videos, PDFs, Office docs, SVG/RAW) with `SIIGBF_INCACHEONLY` cloud-placeholder protection
  - [x] Live USB/removable drive hotplug via `WM_DEVICECHANGE` (`onyx-windows/src/hotplug.rs` + `onyx-ui-gpui`) — volume arrival/removal, including network volumes (`DBTF_NET`); browsing/connecting shares is still manual
- [x] Recycle Bin shell namespace view with stock icons and native app icon (`onyx-windows` + `onyx-ui-gpui`)
- [x] Inline filter & "Group By" view mode (`onyx-core` engine + GPUI toolbar, collapsible groups, and keyboard/scroll alignment)
- [x] Inline collapsible Tree View in the file list (`onyx-core::tree` + chevron expand/collapse, arrow-key hierarchy nav, subtree watcher refresh)
- [x] Multi-selection polish (marquee/rubber-band selection, `Ctrl+Click` & `Shift+Click` range selection, inline rename)
- [x] Resizable & reorderable metadata columns with per-folder view inheritance (`ColumnConfig` + `FolderViewOverride` + header mouse drag resize/reorder & context menu)
- [x] Network share discovery & connection UI (`onyx-windows::network` `WNetAddConnection2W`/`WNetCancelConnection2W`/`NetShareEnum` + Sidebar Network section + Connect modal)
- [x] Extended archive formats (`.zip`, `.tar.gz`/`.tgz`, and `.7z` list/extract/create via `sevenz-rust2` with Zip-Slip, symlink, and bomb guards)
- [x] Color File Tags persisted in SQLite (`MetadataStore` `file_tags` + Sidebar Tags filter + Details/Grid dots + Context Menu strip & Palette)
- [x] Asynchronous Git repository status & file status badges in Details/Grid/Status Bar (`onyx-fs::query_git_dir_status`)
- [x] Idle memory footprint optimization (meets `< 50 MB` stretch target with `17.36 MB` 4 s idle `WorkingSet64` **after** the working-set trim; **before** the trim the figure is `91.76 MB`. Both conditions, and which code path produces each, in [PERFORMANCE.md](PERFORMANCE.md#idle-memory-pre-trim-and-post-trim-working-set); tighter LRU cache caps and SQLite `PRAGMA shrink_memory` run on every trim, while the `SetProcessWorkingSetSize` flush itself is the explicit **Trim Idle Memory** command)
- [x] Near-instant startup (preflight `FsEngine::enumerate_dir`, sync pre-Window theme/bounds load, post-Frame-1 deferred init, persistent `SidebarIconStore`, `--background` Win32 system tray mode with `< 40 ms` Named-Pipe IPC)
- [x] Low-overhead fast folder-size scanner (Win32 `FindFirstFileExW`, `THREAD_MODE_BACKGROUND_BEGIN` low CPU/I/O priority, bottom-up SQLite subtree caching, plus 3-state `Auto` / `On Demand` / `Off` mode)
- [x] High-speed file transfer engine (SSD-aware parallel copy for small files, `CopyFile2` + `COPY_FILE_NO_BUFFERING` + pre-allocation for large files, ReFS block cloning & SMB server-side copy)
- [x] Full NTFS USN Journal real-time indexing integration (`onyx-windows::usn` v2 parser & `UsnVolumeReader` + `onyx-search` SQLite `usn_checkpoints` & `UsnVolumePool` with automatic non-elevated `notify` fallback + GPUI `IndexBackendMode` status)
- [ ] Code-signed MSI/MSIX installers and the official GitHub `v1.0.0` release (Portable ZIP script + SHA-256 checksum & WiX `onyx.wxs` XML verified locally; the CI tag workflow builds `.msi`; `v0.2.0` and `v0.3.0` are already tagged in the repository — what is still open is code signing and publishing the release)
