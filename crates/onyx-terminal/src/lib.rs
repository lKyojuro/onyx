//! PTY-backed terminal core for Onyx.
//!
//! This crate owns everything an embedded terminal needs below the UI: the ConPTY
//! pseudoconsole plumbing (through `onyx-windows`), the VT escape parser, the screen
//! grid with scrollback, and keystroke-to-byte encoding. It deliberately has no UI
//! dependency, so the explorer renders the grid itself.
//!
//! Layering:
//! - [`conpty`](onyx_windows::conpty): Win32 pseudoconsole, handles only.
//! - [`session::TerminalSession`]: shell process, reader thread, parser wiring.
//! - [`grid::Screen`]: cells, cursor, scrollback; the UI reads this.
//! - [`input::encode_key`]: maps a keystroke to the bytes a VT expects on stdin.

pub mod grid;
pub mod input;
mod session;
pub mod vt;

pub use grid::{Cell, Color, Cursor, CursorShape, DEFAULT_SCROLLBACK_LINES, Screen, palette_color};
pub use input::{KeyMods, encode_key};
pub use session::{ShellKind, TerminalSession, TerminalSize};
pub use vt::Parser;
