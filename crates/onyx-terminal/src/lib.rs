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
//! - [`grid::Screen`]: cells, cursor, scrollback; the UI reads this. Cell widths come from
//!   [`grid::char_width`], so a wide glyph or an emoji occupies a [`grid::CellWidth::Wide`]
//!   cell plus a [`grid::CellWidth::Continuation`] cell, and a width change reflows instead
//!   of truncating.
//! - [`input::encode_key`]: maps a keystroke to the bytes a VT expects on stdin.
//! - [`input::encode_paste`]: frames clipboard text, with bracketed-paste markers when the
//!   shell asked for them through [`grid::Screen::bracketed_paste_enabled`].
//! - [`mouse::encode_mouse`]: maps a pointer event to the bytes a VT program expects, in the
//!   protocol it asked for through [`grid::MouseProtocol`] and the encoding
//!   [`grid::Screen::mouse_sgr`] selects. `None` means the program does not want that event, so
//!   the UI keeps it for selection or scrollback.

pub mod grid;
pub mod input;
pub mod mouse;
mod session;
pub mod vt;

pub use grid::{
    Cell, CellWidth, Color, Cursor, CursorShape, DEFAULT_SCROLLBACK_LINES, Screen, char_width,
    palette_color,
};
pub use input::{KeyMods, encode_key, encode_paste};
pub use mouse::{MouseAction, MouseButtonKind, MouseInput, encode_mouse};
pub use session::{ShellKind, TerminalSession, TerminalSize};
pub use vt::Parser;
