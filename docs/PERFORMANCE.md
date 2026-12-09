# Onyx Performance Methodology & Targets

## Targets

| Metric | Target | Notes |
|---|---|---|
| Cold startup | < 300 ms | Measured from `CreateProcess` to first frame / main window ready on release binary |
| Idle memory usage | < 50 MB | Stretch target; working set after opening default Home/Documents directory. Judged against the **post-trim** figure (`17.36 MB`); the **pre-trim** figure is `91.76 MB` — both conditions in [Idle memory: pre-trim and post-trim working set](#idle-memory-pre-trim-and-post-trim-working-set) |
| UI frame rate | 60–120 FPS | Target only, **unmeasured**: frames are produced by GPUI `gpui-fast` on DirectX 11 (`gpui-kit` `0.11.0`; FemtoVG/Slint is retired, [ADR 0004](decisions/0004-gpui-main-ui.md)), and no script or test in this repository measures the UI's frame rate |
| Directory scalability | 100,000+ entries | Only the visible rows are built each frame (`components/smooth_scroll.rs::visible_rows`: the visible range plus 2 overscan rows, inside a spacer of the full content height), enumeration streams batches (`FsEngine::enumerate_dir_batched`), and sorting is Rayon-parallel (`onyx-fs/src/engine.rs`, `par_sort_by`). Measured on the 5700X3D host of the benchmark table below (optimized column): `118.74 ms` to enumerate and sort 100,000 files, `9.24–10.12 ms` to the first batched rows |
| Executable size | < 20 MB | **Missed** — measured `26.62 MB` (`27,908,608` bytes) on the 2026-12-07 `release` build (`fat` LTO, `opt-level = "s"`, `codegen-units = 1`, stripped; see the size table below). Only the retired Slint build met this target (`16.17 MB`, Legacy Baseline section) |
| Idle CPU usage | Near zero | **Unmeasured** — no instrument: `scripts/measure-perf.ps1` samples executable size, `--smoke-test` latency, startup-to-window-ready, `WorkingSet64` and `PrivateMemorySize64`, but no CPU time, so "near zero" has no measured value. Design intent: event-driven UI plus debounced `notify` directory watchers |

## Idle memory: pre-trim and post-trim working set

"Idle memory" has been quoted two ways in this repository. Both numbers are `WorkingSet64` of
`onyx.exe`, sampled 4 s after the GUI window became ready; they describe two different points of the
idle-memory strategy, not two opinions about the same measurement:

| Condition | `WorkingSet64` (4 s idle) | Where the figure comes from |
|---|---:|---|
| **Pre-trim** — DX11/GPUI/font pages kept resident so a warm tray restore is instant | `91.76 MB` | 2026-12-07 `release` build, "Modularization & Cold-Start / Size Tuning" table below |
| **Post-trim** — after `SetProcessWorkingSetSize` empties the reclaimable working set | `17.36 MB` (`18,206,720` bytes) | 2026-12-02 `release` build, "Phase 8 v1.0 Feature & Working-Set Trim Release" table below |

Each figure is a single measurement from the build named in its row, so the pair is **not** a
before/after pair from one run: do not subtract them, and do not compare them across builds.

Which path produces which number, in the code as it stands:

- `trim_process_working_set` (`onyx-windows/src/window_state.rs`, the `SetProcessWorkingSetSize`
  call) is invoked only from the aggressive branch of `trim_idle_memory`
  (`crates/onyx-ui-gpui/src/explorer/folder_sizes.rs`), and that branch is reachable through the
  palette command **Trim Idle Memory** (`id: "trim-memory"`,
  `crates/onyx-ui-gpui/src/components/command_palette.rs`). That is the path the post-trim figure
  describes.
- The automatic trims — 2 s after startup and when hiding to the tray while
  `keep_running_in_background` is set (`crates/onyx-ui-gpui/src/explorer/mod.rs`) — call
  `trim_idle_memory(false, …)`. That path shrinks the SQLite page caches (`PRAGMA shrink_memory` in
  `onyx-cache` and `onyx-search`) and deliberately keeps thumbnails, icons and GPU/font pages, so
  the pre-trim figure is the one the automatic path leaves behind.

## Onyx vs. RustyFiles Benchmark Suite (100k Files / 10k Copy / 10k ZIP / Search)

Reproduced locally via `.\scripts\bench-rustyfiles.ps1` (`cargo run --release -p onyx-ui-gpui --example onyx_bench`) inside an isolated `tempfile::TempDir` on the host machine below. Note that RustyFiles's published reference numbers come from different hardware (Windows 11, Ryzen 7 9800X3D + NVMe) and are included strictly as external target baselines alongside Windows File Explorer; for an apples-to-apples local run when `rustyfiles.exe` is installed, pass `-RustyFilesPath`.

- **Host OS**: Microsoft Windows 11 (`10.0.26300`)
- **CPU**: AMD Ryzen 7 5700X3D 8-Core Processor (`8C/16T`)
- **RAM**: `31.93 GB`

| Workload | Onyx (baseline `759a777`) | Onyx (optimized, 5700X3D) | RustyFiles (published 9800X3D) | Windows Explorer (ref) | Notes |
|---|---:|---:|---:|---:|---|
| **Open 100,000 files** (`FsEngine`, cold enumerate + sort) | `117.29 ms` | **`118.74 ms`** | ~281 ms | ~2,320 ms | Full sorted 100,000-entry listing |
| **Open 100,000 files** (warm median / batched first rows) | `99.58 ms` / `8.29 ms` | **`124.55–142.81 ms`** / **`9.24–10.12 ms`** | ~281 ms | ~2,320 ms | Streaming batch delivers first usable rows in `~9–10 ms` (`123.9–140.1 ms` settled) |
| **Copy 10,000 × 1 KiB files** (`FileOperationsEngine`, standard) | `10.58 s` | **`4.04 s`** (`-61.8%`) | ~1.80 s | ~25.6 s | ~6.3× faster than Explorer; single-`read_dir` pre-scan, `read_dir` conflict cache, 24-worker SSD pool & zero-redundant-stat tiny copy |
| **Copy 10,000 × 1 KiB files** (byte-for-byte verified) | `10.98 s` | **`4.40 s`** (`-59.9%`) | n/a | n/a | Only **`+0.36 s`** (`+8.9%`) overhead for full read-back verification with reusable buffers |
| **Extract 10,000-file ZIP** (`extract_archive`) | `30.73 s` | **`4.16–4.21 s`** (`-86.3%`) | ~3.6 s | ~32.4 s | ~7.7× faster than Explorer; memory-mapped single-parse ZIP, `by_index_raw` lexical pre-flight, and parallel `flate2::Decompress` + `Crc` |
| **Indexed search** (100,000 items, SQLite FTS5) | `0.16 ms` | **`0.27–0.30 ms`** median (`20` hits) | ~380 ms (global ~3.6M) | — | Index build across 100,000 items: `14.36–16.13 s` |
| **Unindexed live search** (100,000 items, `LiveSearchEngine`) | `7,411.18 ms` | **`122.99–175.34 ms`** (`20` hits) | — | — | Live directory walk reusing OS-provided `DirEntry` metadata |

Key takeaways:
- **Listing & Search:** Onyx's `FsEngine` enumerates and sorts 100,000 files in `~119 ms` (delivering the first batched rows in `~9–10 ms`), indexed FTS5 queries answer in `<= 0.3 ms`, and unindexed live walks finish in `~123–175 ms`.
- **Transfer Safety Overhead:** Turning on byte-for-byte verification (`verify_after_copy`) with reusable worker buffers adds only `0.36 s` across 10,000 small files (`4.04 s` -> `4.40 s`).
- **Small-File Copy & Memory-Mapped ZIP Tuning Applied:**
  - *10k Small-File Copy (`10.58 s` -> `7.30 s` -> `4.88 s` -> `4.04 s`):* Single-pass `prescan_copy_sources` with shared-parent `fs::read_dir` metadata lookup (`PreScannedMeta`), `read_dir`-cached destination conflict checks, `recommended_small_file_workers` (8–24 SSD workers with 16-item chunked work-stealing), reusable per-worker copy/verify buffers, and a `copy_tiny_file` fast path using `FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_SEQUENTIAL_SCAN`, handle-based `reader.metadata()`, and single-read EOF detection.
  - *10k ZIP Extraction (`30.73 s` -> `13.51 s` -> `4.16–4.21 s`):* Win32 `MappedReadOnlyFile` (`CreateFileMappingW` / `MapViewOfFile`) maps the archive once across all threads, `by_index_raw` + lexical `validate_safe_relative_path` replaces per-entry `fs::canonicalize` calls, `read_dir` / freshly-created-dir tracking eliminates redundant `symlink_metadata` conflict probes, and workers decompress `Stored`/`Deflated` slices directly via reusable `flate2::Decompress` + `flate2::Crc` buffers. Remaining wall-clock time on Windows is dominated by NTFS file-creation (`CreateFileW`/`CloseHandle`) and Windows Defender real-time scanning in `AppData\Local\Temp`.

## Modularization & Cold-Start / Size Tuning (`target/release/onyx.exe`)

Measured directly on the 2026-12-07 `release` build (`opt-level = "s"` + `lto = "fat"` + `codegen-units = 1` + `strip = "symbols"`, with targeted `opt-level = 3` overrides on `onyx-core`, `onyx-fs`, `onyx-search`, and `onyx-operations`), two-phase sidebar bootstrap, lazy `IndexController`, and 14-module `explorer/` split:

| Metric | Measured Result | Notes |
|---|---|---|
| Release executable size | **`26.62 MB`** (`27,908,608` bytes) | Down from `44.58 MB` (`opt-level = 3` global, `-40.3%`); `onyx-launch.exe` stub is `0.25 MB` |
| GUI startup (`CreateProcess` -> `MainWindowHandle`, `--new-window D:\Onyx`) | **`251.00 ms`** median | 3 runs (`289.06` / `251.00` / `246.49` ms), 2 ms `.NET` poll; `< 300 ms` target met |
| Idle `WorkingSet64` (4 s idle, warm tray retention) | `91.76 MB` | DX11/GPUI/font pages intentionally kept resident for instant warm restores; aggressive trim drops to `~15–17 MB` |
| Idle `PrivateMemorySize64` (4 s idle) | `85.04 MB` | Down from `99.84 MB` |

## RustyFiles Parity Release (Blocks R1–R3, `target/release/onyx.exe`)

Measured directly on the 2026-12-03 `release` build after completing RustyFiles Parity Blocks R1–R3 (Full Redo & Undo History + `Win+E` intercept/rollback, Archives as Folders + `.rar` read/extract via Windows `bsdtar`, and `ftp://` / `sftp://` virtual client + Sidebar connection manager):

| Metric | Measured Result | Notes |
|---|---|---|
| Release executable size | `27.95 MB` (`29,312,512` bytes) | Standalone single binary (`onyx.exe`) |
| GUI startup (`CreateProcess` -> `MainWindowHandle`, `--new-window D:\Onyx`) | `346.27 ms` | Single cold `.NET` 2 ms poll run |
| Idle `WorkingSet64` (4 s idle, after auto-trim) | **`15.36 MB`** (`16,105,472` bytes) | Well below **`< 50 MB` Working Set target** |
| Idle `PrivateMemorySize64` (4 s idle) | `99.84 MB` (`104,689,664` bytes) | Committed private virtual memory (`ExitedEarly: False`) |

## File Pilot Parity Release (Block 4, `target/release/onyx.exe`)

Measured directly on the 2026-12-02 `release` build (`opt-level = "s"`, `lto = "thin"`, `codegen-units = 1`, stripped) after completing File Pilot Parity Blocks 1–4 (`FolderSizeMode::OnDemand` SQLite hydration, USN/`notify` dedup, flattened recursive mode + extension chips, Batch Rename tokens/regex, custom keybinding sequences, `UiDensity` + `.toml` custom themes, horizontal/vertical workspace layout presets, NTFS MFT enumeration helpers, and non-pinned icon cache trimming):

| Metric | Measured Result | Notes |
|---|---|---|
| Release executable size | `26.91 MB` (`28,214,272` bytes) | Standalone single binary (`onyx.exe`) |
| GUI startup (`CreateProcess` -> `MainWindowHandle`, `--new-window`) | **`295.77 ms`** | 2 ms `.NET` poll; `< 300 ms` target met |
| Idle `WorkingSet64` (4 s idle, after auto-trim) | **`17.68 MB`** (`18,538,496` bytes) | Meets **`< 50 MB` Working Set target** |
| Idle `PrivateMemorySize64` (4 s idle) | `75.51 MB` (`79,179,776` bytes) | Committed private virtual memory (incl. DX11/GPUI shader & GPU heaps) |

## Phase 8 v1.0 Feature & Working-Set Trim Release (`target/release/onyx.exe`)

Measured directly on the 2026-12-02 `release` build (`opt-level = "s"`, `lto = "thin"`, `codegen-units = 1`, stripped) after adding NTFS USN indexing, `.7z` creation, SQLite color tags, drag-reorderable columns, 3-state folder size mode, SQLite `PRAGMA shrink_memory`, tighter LRU defaults, and Win32 `SetProcessWorkingSetSize` idle trimming:

| Metric | Measured Result | Notes |
|---|---|---|
| Release executable size | `26.51 MB` (`27,799,552` bytes) | Includes `sevenz-rust2` LZMA2/AES, SMB/WNet, USN, SQLite FTS5, and DX11 GPUI |
| GUI startup (`CreateProcess` -> `MainWindowHandle`, `--new-window`) | **`193.98 ms`** | 2 ms `.NET` poll; `< 300 ms` target met |
| Idle `WorkingSet64` (4 s idle, after 2 s auto-trim) | **`17.36 MB`** (`18,206,720` bytes) | Down from `77.57 MB`; meets **`< 50 MB` stretch target** |
| Idle `PrivateMemorySize64` (4 s idle) | `75.27 MB` (`78,925,824` bytes) | Committed private memory |

## GPUI Release Baseline vs. Performance & Feature Sprint (`zeron/onyx-performance-feature-sprint-a94df3`)

Measurements taken on 2026-11-26 against the `gpui-kit` + `gpui-fast` GPUI binary. Release profile: `fat` LTO, `opt-level = "s"`, `codegen-units = 1`, stripped. **Before** is commit `3ca58fe` (`D:\Onyx\target\release\onyx.exe`), **After** is the sprint build in `target\release\onyx.exe`.

- **Host OS**: Microsoft Windows 11 Home (`10.0.26300`)
- **CPU**: AMD Ryzen 7 5700X3D 8-Core Processor (`8C/16T`)
- **RAM**: `31.93 GB`

### Binary Size, Startup & Idle Memory

| Metric | Before (`3ca58fe`) | After (sprint build) | Delta |
|---|---|---|---|
| Release executable size | `22.79 MB` (`23,891,968` bytes) | `22.93 MB` (`24,044,032` bytes) | `+0.14 MB` |
| `measure-perf.ps1` `--smoke-test`, 5 runs (`Start-Process -Wait`) | min `1005.18 ms` / median `1009.99 ms` / max `1013.80 ms` | min `1006.73 ms` / median `1019.34 ms` / max `1037.81 ms` | flat (measurement floor, see caveat) |
| Direct `.NET Process.WaitForExit` CLI latency | not captured | `--version` **`18.77 ms`**, `--smoke-test` **`16.08 ms`** | — |
| `measure-perf.ps1` GUI startup (`CreateProcess` -> `MainWindowHandle`) | `208.47 ms` | `210.95 ms` | flat |
| Direct `.NET Process::Start` -> `MainWindowHandle` (3 runs, 2 ms poll) | `204.36` / `178.68` / `194.94` ms, median **`194.94 ms`** | `175.93` / `183.53` / `181.07` ms (`--new-window`), median **`181.07 ms`** | **`-7.1%`** |
| Warm single-instance IPC (`onyx.exe <TEMP>` with a running instance, 3 runs) | not implemented | `17.90` / `14.83` / `14.25` ms, median **`14.83 ms`** | **`< 40 ms` target met** |
| Idle `WorkingSet64` (3 s idle) | `75.99 MB` (`79,683,584` bytes) | `77.57 MB` (`81,338,368` bytes) | `+1.58 MB` |
| Idle `PrivateMemorySize64` (3 s idle) | `73.02 MB` (`76,566,528` bytes) | `74.31 MB` (`77,922,304` bytes) | `+1.29 MB` |

**Measurement caveat:** the `measure-perf.ps1` `--smoke-test` numbers are quantized to roughly one second because PowerShell 5.1 `Start-Process -Wait` polls exit status on ~1 s intervals for non-windowed GUI-subsystem processes. The 5-run spread (`1005`-`1038` ms) is therefore PowerShell's polling floor, not Onyx process time. Use `.NET Process.WaitForExit` for real CLI latency: `--version` `18.77 ms` and `--smoke-test` `16.08 ms` describe the actual process lifetime. For GUI startup, poll `MainWindowHandle` from `.NET Process::Start` at 2 ms instead of using the first `WaitForInputIdle`, which is what makes the before/after comparison meaningful (`194.94 ms` -> `181.07 ms`).

**Warm Named Pipe IPC:** the second launch is a client, not a process. `onyx-windows/src/single_instance.rs` probes `\\.\pipe\onyx-explorer-ipc-v1-<user>` with a single `CreateFileW`, writes an `OPEN:<path>` or `SHOW` line, receives the server's PID, and calls `AllowSetForegroundWindow` so the warm instance raises its own window before the client exits. Median warm hand-off is `14.83 ms` against the `< 40 ms` target. The listener claims the pipe with `FILE_FLAG_FIRST_PIPE_INSTANCE`; a cold launch (no listener) pays one `ERROR_FILE_NOT_FOUND` round trip.

### Criterion Transfer Benchmarks

`cargo bench -p onyx-operations --bench transfer_benchmarks`, 10 samples, isolated `tempfile::TempDir` per iteration:

| Benchmark | Workload | Median | Confidence interval | Throughput |
|---|---|---|---|---|
| `Transfer/SmallFilesBatch` | 100 x 8 KiB files | **`48.61 ms`** | `[46.67 ms .. 50.17 ms]` | `16.07 MiB/s` |
| `Transfer/LargeFile16MiB` | 1 x 16 MiB file | **`115.43 ms`** | `[106.84 ms .. 135.38 ms]` | `138.61 MiB/s` |

The small-file batch is dominated by per-file creation cost, which is why the parallel small-file path exists: `onyx-operations` fans small files out across workers sized by `recommended_transfer_workers` and keeps one sequential `CopyFile2` stream for large ones.

### Subsystems Added or Rewired in This Sprint

- **Deferred post-Frame-1 startup (`onyx-ui-gpui/src/explorer.rs`):** `schedule_deferred_startup` runs after the first frame and starts the `IndexController`, the `notify` directory watchers, the clipboard monitor, the lazily created hidden `InputState`s, and the global Rayon pool (`init_rayon_pool`, off the UI thread). Frame 1 no longer waits on any of them; `deferred_started` makes the callback idempotent so on-demand callers (first search, first watcher request) can race it safely.
- **SSD-aware parallel transfer engine (`onyx-windows/src/transfer.rs`):** `detect_storage_media` reads `StorageDeviceSeekPenaltyProperty` to distinguish SSD from HDD, `recommended_transfer_workers` scales parallelism only for seek-penalty-free media, large files go through `CopyFile2` with `COPY_FILE_NO_BUFFERING`, and same-volume ReFS copies attempt `FSCTL_DUPLICATE_EXTENTS_TO_FILE` block cloning before falling back to a byte copy.
- **Low-priority folder size scanner (`onyx-windows/src/fast_scan.rs`, `onyx-fs/src/folder_size.rs`):** enumeration uses `FindFirstFileExW`/`FindNextFileW` directly under `THREAD_MODE_BACKGROUND_BEGIN` so background scans yield CPU and I/O to the foreground, and the scan returns a bottom-up subtree rollup instead of only a root total.
- **Batched folder size cache (`onyx-cache/src/folder_size_store.rs`):** `FolderSizeStore::upsert_batch` writes the whole subtree rollup in one transaction, so a scan costs one write instead of one per folder; `notify`-driven invalidation marks only the affected folder and its ancestors dirty.
- **Shell thumbnails (`onyx-windows/src/thumbnails.rs`, `onyx-preview/src/thumbnails.rs`):** `IShellItemImageFactory::GetImage` produces native thumbnails for videos, PDFs, Office documents, SVG and RAW images, with `SIIGBF_INCACHEONLY` so cloud placeholders are never hydrated behind the user's back.

## Terminal Core Benchmarks (Criterion)

The UI-free terminal core is measured end to end through its public API, with no shell, no pseudo console and no threads: every byte comes from a builder in the bench file, one `Screen` and one `Parser` are reused across iterations like the panel does, and throughput is declared per case (`Bytes` for parsed/encoded input, `Elements` for cells, resizes and keystrokes) so a case reads in MiB/s, frames/s or keys/s rather than raw nanoseconds.

```text
cargo bench -p onyx-terminal --bench terminal_benchmarks
```

| Benchmark id | Workload | Median | Notes |
|---|---|---:|---|
| `parser_throughput/mixed_colour_redraw_1MiB` | 1 MiB of prompt, compiler output, progress bar and a screenful of `ls --color` output (coloured, with redraws) | **`20.4 MiB/s`** | The realistic case: SGR runs, cursor addressing and erases mixed with text |
| `parser_throughput/plain_ascii_1MiB` | 1 MiB of plain prose | **`26.1 MiB/s`** | Baseline for the state machine, no escapes at all |
| `parser_escape_heavy/sgr_cursor_erase_1MiB` | A style change every two characters plus cursor addressing and erases | **`15.9 MiB/s`** | Worst case: almost every byte is sequence state, not printable |
| `reflow_resize/cycle_120_80_120_cols` | 120 -> 80 -> 120 columns on a 2,000-line history of soft-wrapped rows | **`0.99 ms`** per width change | `Throughput::Elements(2)` for the two resizes per iteration |
| `render_row_grouping/core_style_runs_frame_200x50` | One 200x50 screen into styled runs (10,000 cells) | **`102 µs`** per frame (`~10.2 ns/cell`) | Per-frame cost of the row cache the panel rebuilds when the generation moved |
| `input_encoding/encode_key_plain_char` (`…_ctrl_arrow`, `…_altgr_char`, `…_typed_line_48_keys`) | One keystroke: plain character, Ctrl+arrow, AltGr character, and a 48-key typed line | **`79 ns`** per keystroke | All four cases are in the same range; the 48-key line is the same cost times 48 |
| `input_paste/encode_paste_bracketed_1MiB`, `encode_paste_plain_1MiB` | 1 MiB of prose, with and without the `CSI 200~`/`201~` markers | **`115–124 MiB/s`** | Line-break normalisation plus the marker wrap |

**Measurement caveat:** the medians above were taken on the development host while it was busy with six parallel builds, so the machine was noisy and contended. Treat anything within roughly **±20 %** of these numbers as noise, and compare two runs taken under the same conditions rather than against this table. `cargo bench` builds the crate with the `bench` profile inherited from `[profile.release]`, so absolute values do not carry over to another machine, another Rust version or a debug build.

Reading the numbers: the parser is the throughput ceiling (`~16–26 MiB/s` depending on how escape-dense the stream is, which is far above what a shell produces in practice), a width change on a full 2,000-line history costs about a millisecond — a splitter drag is nowhere near that rate — and one frame of run grouping is `~102 µs` for a 200x50 grid while keystroke and paste encoding are in the tens of nanoseconds and the tens of MiB per second respectively, i.e. not on any interactive path.

## Legacy Baseline — Slint UI (`v0.2` era, Windows 11 x64)

Kept for history. These numbers predate the GPUI cutover (see [ADR 0004](decisions/0004-gpui-main-ui.md)) and describe the Slint `onyx-ui` build, not `onyx.exe` today.

Measured directly on the release binary (`onyx.exe` `0.1.0`, `fat` LTO + `opt-level = "s"` + symbol stripping) via `.\scripts\measure-perf.ps1`:

- **Host OS**: Microsoft Windows 11 Home (`10.0.26300`)
- **CPU**: AMD Ryzen 7 5700X3D 8-Core Processor (`8C/16T`)
- **RAM**: `31.93 GB`

| Metric | Measured Result | Notes |
|---|---|---|
| Release executable size | **16.17 MB** (`16,955,904` bytes) | Down from `23.64 MB` (`24,793,088` bytes) pre-optimization; meets `< 20 MB` target |
| `--smoke-test` latency (5 runs) | **88.98 ms** min / **91.32 ms** median / **94.62 ms** max | Runs: `94.62`, `88.98`, `89.93`, `91.32`, `91.73` ms |
| GUI startup (`CreateProcess` -> `MainWindowHandle`) | **50.5 ms** | Meets `< 300 ms` target |
| Idle working set (`WorkingSet64`, 3 s idle) | **143.98 MB** (`150,974,464` bytes) | Includes Slint FemtoVG/OpenGL GPU context + Tokio runtime (above `< 50 MB` stretch target) |
| Idle private bytes (`PrivateMemorySize64`, 3 s idle) | **248.03 MB** (`260,075,520` bytes) | Committed private memory after 3 s idle |

### Runtime & Build Tuning Notes (`feat/perf-worker-limits`)

- **Worker-Pool Limits:** Tokio async runtime is clamped to `2..=4` worker threads (`max_blocking_threads(32)`) and the global Rayon pool is capped at `4` threads (instead of spawning `num_cpus` threads each on 16-thread CPUs).
- **Bounded SQLite Page Caches:** Long-lived SQLite connections cap `PRAGMA cache_size` (`-512` KiB for `MetadataStore` and `FolderSizeStore`; `-2048` KiB for the FTS5 `SearchIndex`).
- **Zero-Syscall Directory Listing:** `onyx-fs` uses `DirEntry::metadata()` first (reusing `WIN32_FIND_DATA` from `FindNextFileW` without an extra `symlink_metadata()` syscall on Windows) with an extended-length fallback.
- **Why `panic = "unwind"` is kept:** `panic = "abort"` was evaluated and intentionally rejected because `onyx-windows/src/dnd.rs` uses `std::panic::catch_unwind` at COM/OLE FFI boundaries to prevent undefined behavior from unwinding across Win32 callbacks.
- **Fast Dev/Test Release Profile (`release-fast`):** Added `[profile.release-fast]` (`lto = "thin"`, `codegen-units = 16`, cold build ~2m 34s vs. ~10–15 min for `fat` LTO) plus `debug = 0` for dev dependencies. Measured on `target/release-fast/onyx.exe`: `21.23 MB` binary, `142.99 ms` startup-to-window-ready, `269.43 MB` working set / `455.86 MB` private bytes in a live Windows session (dominated by Slint FemtoVG/OpenGL driver & active session state — motivating the upcoming `gpui-kit` + `gpui-fast` DirectX 11 spike).

## Measured Criterion Baseline (Windows 11 x64)

Real Criterion run on Windows 11 `10.0.26300.0`, Rust `1.96.1`, Release profile:

| Benchmark | Result |
|---|---|
| `natural_sort/1000` | 1.02 ms |
| `natural_sort/10000` | 18.53 ms |
| `natural_sort/50000` | 114.45 ms |
| `directory_enumeration_1000` | 41.03 ms |
| `lru_directory_cache_put_get` | 5.32 µs |
| `sqlite_fts5_search_1000` | 707.45 µs |

## Reproducible Benchmarking & Measurement

### Release Binary Startup & Memory (`measure-perf.ps1`)

Measure binary size, `--smoke-test` latency, GUI window-ready startup time, and idle memory usage on a release build:

```powershell
.\scripts\measure-perf.ps1
.\scripts\measure-perf.ps1 -BinaryPath D:\Onyx\target\release\onyx.exe -Runs 5 -IdleSeconds 3
```

Options:

| Flag | Description |
|---|---|
| `-BinaryPath <path>` | Path to `onyx.exe` (defaults to `$env:CARGO_TARGET_DIR\release\onyx.exe` or `target\release\onyx.exe`) |
| `-Runs <n>` | Number of `--smoke-test` iterations for min/median/max calculation (default `5`) |
| `-IdleSeconds <n>` | Seconds to keep the GUI window open before sampling `WorkingSet64` and `PrivateMemorySize64` (default `3`) |

### Criterion Micro-Benchmarks

Run Criterion micro-benchmarks in release mode:

```powershell
cargo bench --workspace
```

Included benchmark suites:
1. **Natural sorting** (`1,000`, `10,000`, and `100,000` synthetic filenames with numeric runs and Unicode).
2. **Directory enumeration** (isolated temp directory traversal and metadata collection).
3. **LRU directory cache** lookup & eviction throughput.
4. **Search query matching** (Phase A matcher and Phase B SQLite FTS5 index query latency).

The transfer engine has its own suite because it exercises Win32 copy paths rather than Rust data structures:

```powershell
cargo bench -p onyx-operations --bench transfer_benchmarks
```

`Transfer/SmallFilesBatch` copies `100 x 8 KiB` files out of an isolated `tempfile::TempDir`, `Transfer/LargeFile16MiB` copies a single 16 MiB file from the same kind of directory. Both report `MiB/s` throughput and must stay inside `TempDir` so no user data is touched.

### Warm single-instance IPC Latency

Start one instance (ideally with `--background` so it keeps running without stealing focus), then time a second launch with `.NET` directly — `Start-Process -Wait` is too coarse for a sub-100 ms hand-off:

```powershell
$exe = "target\release\onyx.exe"
1..3 | ForEach-Object {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $p = [Diagnostics.Process]::Start($exe, "$env:TEMP")
    $p.WaitForExit()
    "{0:N2} ms" -f $sw.Elapsed.TotalMilliseconds
}
```

Compare against the same loop without a running instance to see the cold-start cost of the `CreateFileW` probe.

All reported metrics must be measured directly on release builds (`target/release/onyx.exe`) with hardware, OS build, and workload documented alongside results.
