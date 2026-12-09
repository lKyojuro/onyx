# ADR 0001: Technology Stack and Cargo Workspace Layout

## Status
Superseded in part by [ADR 0004](0004-gpui-main-ui.md). The UI-toolkit and workspace bullets under
"Decision" describe the original Slint front end and are kept verbatim as the record of this
decision; see [Superseded in part by ADR 0004](#superseded-in-part-by-adr-0004) at the end of this
ADR for the two bullets that no longer match the tree.

## Context
Onyx requires a native Windows 11 file explorer with sub-300ms startup, low idle RAM, GPU-accelerated Fluent UI, strong data-integrity guarantees, and clean modularity without WebView/Electron overhead.

## Decision
- **Language**: Rust (2024 edition, stable `x86_64-pc-windows-msvc`).
- **UI Toolkit**: `slint` 1.19 with default FemtoVG GPU renderer (automatic software fallback), AccessKit accessibility support, and `raw-window-handle-06` for native HWND access. *(Superseded — see [below](#superseded-in-part-by-adr-0004).)*
- **Platform APIs**: `windows` 0.62 (`windows-rs`) isolated strictly inside `onyx-windows`.
- **Concurrency**: `tokio` for async task orchestration & cancellation; `rayon` for parallel sorting & CPU-heavy batch operations.
- **Persistence**: `rusqlite` (bundled SQLite with FTS5) for search index & metadata cache; `toml` + `serde` with atomic file writes for user configuration and session recovery.
- **Workspace**: 10 focused crates (`onyx-core`, `onyx-config`, `onyx-cache`, `onyx-windows`, `onyx-fs`, `onyx-operations`, `onyx-search`, `onyx-preview`, `onyx-ui`, `onyx-app`) enforcing a strict acyclic dependency graph. *(Superseded — see [below](#superseded-in-part-by-adr-0004).)*

## Consequences
- Fast incremental compilation via crate separation.
- Core logic and engines can be unit- and integration-tested headlessly without starting a GUI window.
- Release binary stays compact with zero external DLL dependencies beyond standard Windows system DLLs.

## Superseded in part by ADR 0004

ADR 0004 moved the primary UI from Slint to GPUI. The two bullets marked *(Superseded)* above are
kept verbatim so this ADR still records what was decided here; the corrected state of the tree is:

- **UI Toolkit** — no Slint, no FemtoVG. `slint` and `slint-build` appear in no `Cargo.toml` in the
  workspace. The UI is `gpui-kit` `0.11.0` with the `gpui-fast` feature, declared in the root
  `Cargo.toml` under `[workspace.dependencies]` as
  `gpui-kit = { version = "0.11.0", features = ["gpui-fast"] }`, and renders through DirectX 11 /
  DirectWrite. The reasoning and the Slint-vs-GPUI measurements are in
  [ADR 0004](0004-gpui-main-ui.md).
- **Workspace** — 11 members, all listed under `[workspace] members` in the root `Cargo.toml`:
  `onyx-core`, `onyx-config`, `onyx-cache`, `onyx-windows`, `onyx-fs`, `onyx-operations`,
  `onyx-search`, `onyx-terminal`, `onyx-preview`, `onyx-ui-gpui`, `onyx-launch`. The crates
  `onyx-ui` and `onyx-app` named in the original bullet do not exist in the tree, and
  `crates/onyx-terminal` (the UI-free terminal core, see
  [ADR 0005](0005-embedded-conpty-terminal.md)) was added after this ADR. The split into
  UI-free crates plus one UI crate is unchanged: `onyx-core`, `onyx-config`, `onyx-cache`,
  `onyx-windows`, `onyx-fs`, `onyx-operations`, `onyx-search`, `onyx-terminal` and
  `onyx-preview` hold no UI dependency.
