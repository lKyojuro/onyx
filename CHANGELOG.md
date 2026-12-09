# Changelog

All notable changes to **Onyx** are documented in this file.

The format is loosely based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added
- **Embedded ConPTY Terminal Panel** (`onyx-terminal`, `onyx-windows::conpty`, `onyx-ui-gpui`, `onyx-config`):
  - New UI-free `onyx-terminal` crate: incremental VT parser (CSI/SGR/OSC/DECSET, UTF-8 split across reads, alternate screen, bracketed-paste state), styled grid with `2,000`-line scrollback and cursor shapes, and `encode_key` / `encode_paste` for keystroke and clipboard -> byte encoding.
  - `onyx-windows::conpty` wraps `CreatePseudoConsole` with RAII handles, `64 KiB` non-inheritable pipes, `ResizePseudoConsole`, and a non-blocking `try_wait` exit poll.
  - Dockable panel (`Bottom`/`Left`/`Right`) with shell label, folder badge, `Clear`, `Restart shell here`, dock-cycle and close buttons, cell-accurate grid rendering with one repaint per output batch (`25 ms` generation poll), and splitter resize (`96–800 px` tall, `240–720 px` wide).
  - Reachable from the toolbar, `Ctrl+Shift+´` and the palette (`Open Terminal Panel`, `Terminal: Dock …`, `Terminal: Restart Shell in This Folder`); `Esc` clears a selection first and then hands the keyboard back to the file pane.
  - The shell follows the active folder by typing `Set-Location -LiteralPath '…'` / `cd /d "…"` while it is unfocused and idle for `700 ms` (setting `terminal_follow_folder`, on by default).
  - Clipboard: `Ctrl+V`, `Ctrl+Shift+V` and `Shift+Insert` paste through `onyx_terminal::encode_paste` — every line break becomes the one `\r` a terminal sends, one trailing break is dropped so a paste never runs itself, and `CSI 200~`/`CSI 201~` are added only when the shell asked for bracketed paste with `?2004` (`Screen::bracketed_paste_enabled`).
  - Selection and copy: left-drag selects cells, double-click a word, triple-click a row, `Ctrl+A` the visible screen; one rect per selected row, `Ctrl+Shift+C` copies `\r\n`-joined text with trailing blanks trimmed, and `Ctrl+C` without `Shift` still sends SIGINT.
  - Panel context menu (right-click): `Copy`, `Paste`, `Open this folder in the explorer`, `Restart shell here`, `Clear` — the panel's own menu on top of `onyx-terminal`, not the file-pane context menu component.
  - `AltGr` input: `KeyDownEvent::prefer_character_input` is forwarded as `KeyMods::character_input`, so `@ € { } [ ] \ | ~` type as characters on a German layout instead of encoding as control bytes.
  - Width-correct cells: `CellWidth::{Narrow, Wide, Continuation}` plus `char_width`'s East-Asian/emoji range table, so a CJK glyph or emoji occupies two columns and a row of emoji file names stays column-aligned; selection and copy snap to glyph boundaries, so half a glyph is never highlighted or copied.
  - Reflow: a width change rewraps the scrollback and the viewport at the new margin instead of truncating (a per-row soft-wrap flag keeps a real line break), so narrowing and widening the panel restores the original lines.
  - Theme palette: ANSI `0–15` are derived from the Onyx theme (`TerminalPalette::for_theme`, grey ramp plus the hue wheel leaned towards the theme's semantic colours), while `16–255` keep the xterm cube.
  - Zoom and font: `Ctrl+=` / `Ctrl+-` / `Ctrl+0` resize only the terminal grid while the panel holds the keyboard, with `terminal_font_size` (`8–28 px`, default `12.5`), `terminal_font_family` (`Cascadia Mono` / `Consolas`) and matching rows in Settings → System; the cursor follows `DECSCUSR` shapes and blinks only in the focused, live panel.
  - Shell integration (PowerShell): a `-Command` prompt hook wraps the profile's own `prompt` and emits `OSC 133;A` plus `OSC 7` (a `file:` URL of the working directory), which the parser turns into `Screen::prompt_state`/`Screen::reported_cwd` (`TerminalSession::prompt_state`/`reported_cwd`); the explorer adopts the reported folder for the header badge and the follow logic, so a `cd` typed into the shell, a script or `git checkout` no longer leaves the panel stale, and a queued follow-`cd` waits for quiet output as before, because the hook emits no pre-exec marker and a busy shell still looks ready. `cmd.exe` has no hook and keeps the quiet-output heuristic.
  - Mouse reporting: `MouseProtocol` (`?9`, `?1000`, `?1002`, `?1003`) plus SGR coordinates (`?1006`), encoded by `onyx_terminal::mouse::encode_mouse` for presses, releases, motion and wheel notches, so `vim`, `htop` and `less` are clickable and scrollable — holding `Shift` keeps the pointer and the wheel local for text selection, as in Windows Terminal.
  - Scroll direction fixed: a wheel notch down now walks towards the newest line, up into history.
  - Criterion bench suite for the terminal core (`crates/onyx-terminal/benches/terminal_benchmarks.rs`, `cargo bench -p onyx-terminal --bench terminal_benchmarks`): parser throughput (mixed/plain/escape-heavy MiB), reflow on a 2,000-line history, per-frame row grouping, keystroke and paste encoding.
  - Dock side, panel size and visibility persist in the session file; the shell process is started per window and never outlives it.
  - Documented in `docs/ARCHITECTURE.md`, `docs/decisions/0005-embedded-conpty-terminal.md`, and a manual click-through script in `docs/TERMINAL-MANUAL.md` (the GUI path is still unverified by hand).
- **Switchable Custom Vector Folder Styles** (`onyx-core::FolderIconStyle`, `onyx-config::AppConfig`, `onyx-ui-gpui`):
  - Added `Warm` (gold-amber, default), `Obsidian` (monochrome dark), and `Classic` folder SVG styles with a **Folder icon style** selector in Settings.
- **Calm Obsidian Glass Design Reference** (`docs/design-inspo/02-obsidian-glass-ui.html`, `docs/design-inspo/README.md`):
  - Added the Calm Obsidian Glass HTML reference and phased design spec.

### Changed
- **Calm Obsidian Glass UI Redesign & Motion Polish** (`onyx-ui-gpui`):
  - Updated dark theme tokens (`#0a0a0c` base, `#101013` surface, subtle hairline borders) and added glass-pill surface, border, and selection-indicator helpers (`theme.rs`).
  - Redesigned tab bar, address bar (`Home` & `Edit path` buttons, pill geometry), sidebar navigation pills, `2px` drive capacity bars, status bar pills, and floating operation progress/transfer card styling.
  - Added wall-clock-eased `ease_plasma` / `ease_in_out_quad` motion curves and entrance/transition animations for inline tree disclosure chevrons, tree child slides, newly landed rows, drop-target absorb pulses, sidebar collapse/expand, and drag/drop-tuck feedback.

### Fixed
- **Archive Preview, Launcher & Single-Instance Robustness** (`onyx-operations`, `onyx-launch`, `onyx-windows`, `onyx-ui-gpui`):
  - The archive-preview cache in `%TEMP%\onyx-archive-preview` is wiped on startup, shutdown, and `--uninstall-cleanup` instead of growing forever; the shared root comes from `archive_preview_temp_root`.
  - `onyx-launch.exe` now exits non-zero and reports the reason when it cannot spawn `onyx.exe`, instead of reporting success.
  - The single-instance listener bounds every request read with a timeout and no longer blocks on `FlushFileBuffers`, so a silent IPC client cannot stall the listener.
  - RAR/ISO extractions of more than 64 selected members no longer stage the whole archive: the bsdtar member patterns are batched across runs, so staging stays limited to the selection.

## [0.3.0] - 2026-12-08

### Added
- **Native Inline Audio & Video Playback** (`onyx-windows::media_player`, `onyx-ui-gpui`):
  - Media Foundation hardware-accelerated playback (`InlineMediaPlayer`) embedded directly inside the Onyx preview pane with seekbar, volume, play/pause, and transport controls for audio and video files.
- **Reliable Transfer Engine, Pause/Resume & Per-File Failure Recovery** (`onyx-operations`, `onyx-ui-gpui`):
  - Cooperative `PauseGate` pause/resume, atomic `.onyx.part` staging, optional byte-for-byte post-copy verification (`verify_after_copy`), multi-transfer queue panel displaying source -> destination routes, per-file failure reporting, 1-click **Retry Failed**, and **Restart Transfer** for cancelled operations.
  - Opt-in real Windows Recycle Bin delete/restore reliability test (`tests/reliability_tests.rs`).
- **Dual-Pane SFTP/SMB Workflow Presets & Diagnostics** (`onyx-fs`, `onyx-config`, `onyx-ui-gpui`):
  - Saved Local <-> SFTP/SMB split workspace presets, actionable OpenSSH/SFTP error diagnostics, and per-file SFTP queue/retry handling.
- **Everyday Archives: `.iso` Support, ZIP In-Place Editing & Password-Protected `.7z`** (`onyx-operations`, `onyx-ui-gpui`):
  - Read/extract browsing for `.iso` images (`ArchiveFormat::Iso`), atomic ZIP in-place `add_to_zip` / `rename_in_zip` / `remove_from_zip` wired to `Ctrl+V` / `F2` / `Del`, and in-memory password prompting (`PromptKind::ArchivePassword`) for encrypted `.7z` archives.
- **Clean Windows Release & Reversible `Win+E` Integration** (`onyx-windows::default_explorer`, `packaging/wix/onyx.wxs`, `scripts/package-wix.ps1`, `.github/workflows/release.yml`):
  - Prior-handler registry snapshot under `HKCU\Software\Onyx\ExplorerBackup` for exact restoration via UI toggle, `--restore-explorer-defaults`, or `--uninstall-cleanup`.
  - Complete WiX v4/v5 MSI installer including `onyx-launch.exe` and built-in themes, upgrade-safe `UPGRADINGPRODUCTCODE` uninstall guard, Authenticode signing support, and combined `SHA256SUMS.txt`.
- **Preview & Thumbnail Handler Isolation** (`onyx-preview::thumbnails`):
  - Dedicated Shell COM semaphore pool, metadata/raster/shell timeouts, immediate permit release on cancellation/timeout, and per-extension `ShellCircuitBreaker`.

### Changed
- **Performance & Benchmarks** (`onyx-search`, `onyx-operations`, `onyx-windows`, `docs/PERFORMANCE.md`):
  - Unindexed live directory search reduced from `8.42 s` to `118 ms` (100k files) by reusing OS-provided directory metadata (`onyx-search::live`).
  - Parallel SSD ZIP extraction without redundant per-member `sync_all()` (`30.73 s` -> `13.51 s` on 10k ZIP), cached per-drive volume clone probing, and fast tiny-file copy (`10.58 s` -> `7.30 s` on 10k files).
  - Reproducible 100k-file RustyFiles comparison benchmark (`crates/onyx-ui-gpui/examples/onyx_bench.rs` and `scripts/bench-rustyfiles.ps1`).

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
