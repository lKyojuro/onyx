//! Criterion benchmarks for the UI-free terminal core.
//!
//! Everything here goes through the crate's public API only, so the numbers measure what the
//! UI actually pays for: [`Parser::advance`] into a [`Screen`], [`Screen::resize`] reflow,
//! reading a row of [`Cell`]s, and the byte encoders of `onyx_terminal::input`.
//!
//! # How to run
//!
//! ```text
//! cargo bench -p onyx-terminal --bench terminal_benchmarks
//! ```
//!
//! The benchmark ids below are a contract: group and function names stay stable so a saved
//! baseline (`--save-baseline before` / `--baseline before`) compares the same work.
//!
//! # What makes the numbers comparable
//!
//! - No shell, no pseudo console, no threads: every byte comes from a builder in this file, so
//!   two runs on the same machine measure the same work.
//! - The parser cases reuse one [`Screen`] and one [`Parser`] across iterations, like the panel
//!   does, instead of allocating a fresh screen per iteration. After the first few iterations the
//!   screen sits at its steady state (scrollback limit reached), which is what the warm-up is for.
//! - Throughput is declared per case (`Bytes` for parsed/encoded input, `Elements` for cells,
//!   resizes and keystrokes), so the report reads in bytes/s, cells/s, resizes/s and keys/s
//!   instead of raw nanoseconds that hide how much work one iteration did.
//! - The one-megabyte cases use a short sample size: ten samples of a ten-millisecond-plus
//!   iteration are enough for a median and keep the whole run inside a few minutes.
//!
//! Numbers are machine-specific and profile-specific: `cargo bench` builds this crate with the
//! `bench` profile inherited from `[profile.release]`, so absolute values do not carry over to
//! another machine, another Rust version or a debug build. Compare runs against each other.

use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use onyx_terminal::{Cell, CellWidth, Color, KeyMods, Parser, Screen, encode_key, encode_paste};

/// Viewport width the panel renders, matching the 200x50 target of the performance plan.
const SCREEN_COLS: u16 = 200;
/// Viewport height the panel renders.
const SCREEN_ROWS: u16 = 50;
/// Payload of the throughput cases: one mebibyte of terminal output.
const ONE_MIB: usize = 1024 * 1024;
/// Scrollback depth the reflow case fills, i.e. the shipping default.
const SCROLLBACK_LINES: usize = 2_000;
/// Width the shell runs at before the user drags the panel narrower.
const WIDE_COLS: u16 = 120;
/// Width after the drag that forces a reflow.
const NARROW_COLS: u16 = 80;
/// Sample size for the one-megabyte cases. Fenced below by criterion's minimum of ten.
const LARGE_SAMPLE_SIZE: usize = 10;
/// Sample size for the reflow case, whose iteration holds two full rewrites of 2000 lines.
const REFLOW_SAMPLE_SIZE: usize = 20;

// ---------------------------------------------------------------------------------------------
// Deterministic input builders. Every payload is generated here; nothing is read from disk.
// ---------------------------------------------------------------------------------------------

/// Appends one coloured PowerShell prompt, including the OSC title a real prompt sets.
fn push_prompt(text: &mut String) {
    text.push_str("\x1b]0;PS D:\\Onyx\x07");
    text.push_str("\x1b[38;2;120;180;255mPS \x1b[38;2;140;200;140mD:\\Onyx\x1b[0m> ");
    text.push_str("\x1b[1;33mcargo build -p onyx-terminal\x1b[0m\r\n");
}

/// Appends compiler output: coloured status words, a warning with a caret line, a summary.
fn push_command_output(text: &mut String) {
    const CRATES: [&str; 6] = [
        "onyx-core",
        "onyx-windows",
        "onyx-fs",
        "onyx-search",
        "onyx-terminal",
        "onyx-ui-gpui",
    ];
    for name in CRATES {
        text.push_str("\x1b[32m   Compiling\x1b[0m ");
        text.push_str(name);
        text.push_str(" v0.3.0 (D:\\Onyx\\crates\\");
        text.push_str(name);
        text.push_str(")\r\n");
    }
    text.push_str("\x1b[1;33mwarning\x1b[0m\x1b[1m: unused variable: `col`\x1b[0m\r\n");
    text.push_str("  --> crates\\onyx-terminal\\src\\grid.rs:120:9\r\n");
    text.push_str("   |\r\n120 |     let col = 7;\r\n");
    text.push_str(
        "   |         ^^^ help: if this is intentional, prefix it with an underscore\r\n",
    );
    text.push_str("\x1b[1;32m    Finished\x1b[0m `dev` profile target(s) in 4.20s\r\n");
}

/// Appends a progress bar drawn with carriage-return redraws and erase-in-line, the pattern that
/// makes a download or a `cargo` bar cheap to parse but expensive to repaint.
fn push_progress(text: &mut String) {
    for step in 0..=20u8 {
        let filled = usize::from(step) * 2;
        text.push('\r');
        text.push_str("\x1b[K\x1b[36m[");
        for _ in 0..filled {
            text.push('#');
        }
        for _ in 0..(40 - filled) {
            text.push(' ');
        }
        text.push_str("]\x1b[0m ");
        text.push_str(&(u16::from(step) * 5).to_string());
        text.push_str("% downloading onyx-0.3.0-x64.msi");
    }
    text.push_str("\r\n");
}

/// Appends one full 200x50 screenful of `ls`-style output with `ls --color` styling.
fn push_screenful(text: &mut String) {
    for row in 0..SCREEN_ROWS {
        let size = 1_024 + u64::from(row) * 4_096;
        let minute = (u32::from(row) * 7) % 60;
        let hour = 8 + u32::from(row) % 12;
        text.push_str("\x1b[36mdrwxr-xr-x\x1b[0m  onyx  staff  ");
        text.push_str(&format!("{size:>9}  {hour:>2}:{minute:02}  "));
        text.push_str("\x1b[1;34monyx-asset-");
        text.push_str(&format!("{row:02}"));
        text.push_str(".bin\x1b[0m  \x1b[2mrebuilt\x1b[0m\r\n");
    }
}

/// One realistic slice of shell output: prompt, compiler, progress bar, a screenful of listing.
fn push_mixed_cycle(text: &mut String) {
    push_prompt(text);
    push_command_output(text);
    push_progress(text);
    push_screenful(text);
}

/// Appends plain ASCII prose: the baseline that shows how much of the parse cost the escape
/// state machine and the pen handling add on top of writing characters.
fn push_prose(text: &mut String) {
    text.push_str(
        "The grid keeps one cell per column, so a run of text is a run of cells and a repaint \
         costs what the visible rows cost, not what the shell wrote since the last frame. \
         Scrollback lines leave the viewport at the top and are kept verbatim until the \
         scrollback limit drops the oldest one, which is why a long build log stays readable \
         but never grows without bound.\r\n",
    );
}

/// Repeats `build` until `target` bytes exist, then cuts back to the last line break so no case
/// starts an iteration inside a half-written escape sequence.
fn repeated_text(target: usize, build: fn(&mut String)) -> String {
    let mut text = String::with_capacity(target + 8_192);
    while text.len() < target {
        build(&mut text);
    }
    // Cutting on a line feed is cutting on an ASCII byte, so the slice stays valid UTF-8.
    let mut end = target.min(text.len());
    while end > 0 && text.as_bytes().get(end - 1) != Some(&b'\n') {
        end -= 1;
    }
    if end == 0 {
        end = target.min(text.len());
    }
    text.truncate(end);
    text
}

/// The mixed workload of the throughput case: coloured output with redraws, one mebibyte.
fn mixed_workload() -> Vec<u8> {
    repeated_text(ONE_MIB, push_mixed_cycle).into_bytes()
}

/// The plain-ASCII baseline, same size.
fn plain_workload() -> Vec<u8> {
    repeated_text(ONE_MIB, push_prose).into_bytes()
}

/// A style change every two characters plus cursor addressing and erases: the worst case the
/// parser and the grid have to survive, because almost every byte is sequence state rather than
/// a printable character.
fn push_escape_heavy(text: &mut String) {
    for index in 0..32u32 {
        let row = index % u32::from(SCREEN_ROWS) + 1;
        let col = index * 37 % u32::from(SCREEN_COLS) + 1;
        text.push_str("\x1b[1;31mab\x1b[0;32mcd\x1b[45;30mef\x1b[0mgh\x1b[4mij\x1b[0mkl\x1b[m");
        text.push_str(&format!("\x1b[{row};{col}H"));
        text.push_str("\x1b[Kmn\x1b[1Kop\x1b[2K\x1b[Jqr");
        text.push_str(&format!("\x1b[{row};{}H", col + 40));
        text.push_str("\x1b[2;7;33;46mxyz\x1b[0m\x1b[?25l\x1b[?25h\x1b[38;5;208m86m\x1b[0m");
    }
}

/// Escape-heavy payload, one mebibyte.
fn escape_heavy_workload() -> Vec<u8> {
    repeated_text(ONE_MIB, push_escape_heavy).into_bytes()
}

/// A 120x50 screen whose scrollback is full of wrapped text, i.e. what the reflow case resizes.
///
/// Lines are deliberately longer than the 120 columns, so every row is a soft wrap and a width
/// change has to undo real wrapping rather than move whole lines around.
fn scrolled_screen() -> Screen {
    let mut screen = Screen::new(WIDE_COLS, SCREEN_ROWS);
    let mut parser = Parser::new();
    let mut text = String::new();
    let mut index = 0usize;
    while screen.scrollback_len() < SCROLLBACK_LINES {
        text.clear();
        for _ in 0..64 {
            let colour = 1 + index % 7;
            text.push_str(&format!(
                "\x1b[3{colour}m[{index:06}]\x1b[0m plain output line with enough words on it \
                 that it wraps at 120 columns instead of ending there\r\n"
            ));
            index += 1;
        }
        parser.advance(&mut screen, text.as_bytes());
    }
    screen.scroll_to_bottom();
    screen
}

/// A 200x50 screen filled with one screenful of coloured listing output, no trailing blank row.
fn filled_screen() -> Screen {
    let mut screen = Screen::new(SCREEN_COLS, SCREEN_ROWS);
    let mut parser = Parser::new();
    let mut text = String::new();
    push_screenful(&mut text);
    parser.advance(&mut screen, text.trim_end_matches("\r\n").as_bytes());
    screen
}

// ---------------------------------------------------------------------------------------------
// Render-row grouping, rebuilt from `onyx_terminal` types.
//
// The panel groups every row into runs of equally styled cells before it paints
// (`group_row_runs` in `onyx-ui-gpui`). A bench target of this crate must not depend on the UI
// crate, so the functions below are a *stand-in*: same shape, same style comparison, same
// trailing-blank trim, built only from `onyx_terminal::Cell`. They are not the UI function and
// their numbers are not the UI's numbers; they track a regression in the per-cell work a frame
// pays for. Like the panel, a run accumulates its glyphs into a `String`, so the allocation a
// frame makes is part of the measurement rather than hidden from it.
// ---------------------------------------------------------------------------------------------

/// The style fields a run compares, copied out of a [`Cell`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CoreRunStyle {
    fg: Color,
    bg: Color,
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    inverse: bool,
    strikethrough: bool,
}

impl CoreRunStyle {
    /// Style of one cell.
    fn of(cell: &Cell) -> Self {
        Self {
            fg: cell.fg,
            bg: cell.bg,
            bold: cell.bold,
            dim: cell.dim,
            italic: cell.italic,
            underline: cell.underline,
            inverse: cell.inverse,
            strikethrough: cell.strikethrough,
        }
    }
}

/// A horizontal run of equally styled cells with the text it would paint.
#[derive(Debug)]
struct CoreStyleRun {
    /// Style shared by every cell of the run.
    style: CoreRunStyle,
    /// Glyphs of the run, continuation cells excluded.
    text: String,
    /// Grid columns the run covers, which is not its character count.
    columns: u16,
}

/// Columns one cell occupies: narrow 1, wide 2, continuation 0.
fn cell_columns(cell: &Cell) -> u16 {
    match cell.width {
        CellWidth::Narrow => 1,
        CellWidth::Wide => 2,
        CellWidth::Continuation => 0,
    }
}

/// Groups one row into runs of identical style, stand-in for the panel's `group_row_runs`.
///
/// Trailing spaces with the default background are dropped the way the panel drops them: they
/// paint nothing, so a full-width run of them would cost a text element per row for no gain.
fn core_style_runs_for_row(cells: &[Cell]) -> Vec<CoreStyleRun> {
    let mut painted = cells;
    while let Some(last) = painted.last() {
        if last.ch == ' ' && last.bg == Color::Default {
            painted = painted.get(..painted.len() - 1).unwrap_or_default();
        } else {
            break;
        }
    }

    let mut runs: Vec<CoreStyleRun> = Vec::new();
    let mut pending: Option<CoreStyleRun> = None;
    for cell in painted {
        if cell.is_continuation() {
            // The right half of a wide glyph: the wide cell before it already counted both
            // columns, so this one adds neither a column nor a character.
            continue;
        }
        let style = CoreRunStyle::of(cell);
        if pending.as_ref().is_some_and(|run| run.style == style) {
            if let Some(run) = pending.as_mut() {
                run.text.push(cell.ch);
                run.columns = run.columns.saturating_add(cell_columns(cell).max(1));
            }
            continue;
        }
        if let Some(run) = pending.replace(CoreStyleRun {
            style,
            text: String::from(cell.ch),
            columns: cell_columns(cell).max(1),
        }) {
            runs.push(run);
        }
    }
    if let Some(run) = pending {
        runs.push(run);
    }
    runs
}

/// Runs `group` over the whole screen and folds the result into something the optimizer cannot
/// drop: covered columns, glyphs and style switches.
fn group_screen(screen: &Screen) -> (usize, usize, usize) {
    let mut columns = 0usize;
    let mut glyphs = 0usize;
    let mut style_switch = 0usize;
    let mut previous: Option<CoreRunStyle> = None;
    for row in 0..screen.rows() {
        for run in core_style_runs_for_row(screen.row(row)) {
            columns += usize::from(run.columns);
            glyphs += run.text.len();
            style_switch += usize::from(previous != Some(run.style));
            previous = Some(run.style);
        }
    }
    (columns, glyphs, style_switch)
}

// ---------------------------------------------------------------------------------------------
// Groups.
// ---------------------------------------------------------------------------------------------

/// Group 1: parser throughput, mixed realistic output against the plain-ASCII baseline.
fn bench_parser_throughput(c: &mut Criterion) {
    let mixed = mixed_workload();
    let plain = plain_workload();
    // One reusable screen and parser across the whole group, exactly as the panel keeps them.
    let mut screen = Screen::new(SCREEN_COLS, SCREEN_ROWS);
    let mut parser = Parser::new();

    let mut group = c.benchmark_group("parser_throughput");
    group
        .warm_up_time(Duration::from_secs(3))
        .measurement_time(Duration::from_secs(10))
        .sample_size(LARGE_SAMPLE_SIZE);

    group.throughput(Throughput::Bytes(mixed.len() as u64));
    group.bench_function("mixed_colour_redraw_1MiB", |b| {
        b.iter(|| {
            parser.advance(&mut screen, black_box(mixed.as_slice()));
            black_box(screen.scrollback_len());
        });
    });

    group.throughput(Throughput::Bytes(plain.len() as u64));
    group.bench_function("plain_ascii_1MiB", |b| {
        b.iter(|| {
            parser.advance(&mut screen, black_box(plain.as_slice()));
            black_box(screen.scrollback_len());
        });
    });
    group.finish();
}

/// Group 2: the worst case for the state machine, one mebibyte of nearly pure escape sequences.
fn bench_parser_escape_heavy(c: &mut Criterion) {
    let workload = escape_heavy_workload();
    let mut screen = Screen::new(SCREEN_COLS, SCREEN_ROWS);
    let mut parser = Parser::new();

    let mut group = c.benchmark_group("parser_escape_heavy");
    group
        .warm_up_time(Duration::from_secs(3))
        .measurement_time(Duration::from_secs(10))
        .sample_size(LARGE_SAMPLE_SIZE)
        .throughput(Throughput::Bytes(workload.len() as u64));
    group.bench_function("sgr_cursor_erase_1MiB", |b| {
        b.iter(|| {
            parser.advance(&mut screen, black_box(workload.as_slice()));
            black_box(screen.scrollback_len());
        });
    });
    group.finish();
}

/// Group 3: reflow cost of a width change on a screen with a full scrollback.
///
/// One iteration is a full there-and-back cycle (120 -> 80 -> 120 columns) with
/// [`Throughput::Elements`] set to two, because a single resize per iteration would be a no-op
/// on the second iteration. Reported time per element is therefore the time per resize.
fn bench_reflow_resize(c: &mut Criterion) {
    let mut screen = scrolled_screen();
    let lines = screen.scrollback_len();
    // A fixture that failed to fill would make this case measure almost nothing, so it fails
    // loudly instead of reporting a fast number.
    assert!(
        lines >= SCROLLBACK_LINES,
        "reflow fixture reached only {lines} scrollback lines"
    );

    let mut group = c.benchmark_group("reflow_resize");
    group
        .warm_up_time(Duration::from_secs(2))
        .measurement_time(Duration::from_secs(8))
        .sample_size(REFLOW_SAMPLE_SIZE)
        .throughput(Throughput::Elements(2));
    group.bench_function("cycle_120_80_120_cols", |b| {
        b.iter(|| {
            screen.resize(NARROW_COLS, SCREEN_ROWS);
            screen.resize(WIDE_COLS, SCREEN_ROWS);
            black_box(screen.scrollback_len());
        });
    });
    group.finish();
}

/// Group 4: per-frame cost of turning one 200x50 screen into styled runs.
fn bench_render_row_grouping(c: &mut Criterion) {
    let screen = filled_screen();
    let cells = u64::from(SCREEN_COLS) * u64::from(SCREEN_ROWS);

    let mut group = c.benchmark_group("render_row_grouping");
    group
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(5))
        .throughput(Throughput::Elements(cells));
    group.bench_function("core_style_runs_frame_200x50", |b| {
        b.iter(|| black_box(group_screen(black_box(&screen))));
    });
    group.finish();
}

/// Group 5: keystroke and paste encoding, the input side of a frame.
fn bench_input_encoding(c: &mut Criterion) {
    let plain_mods = KeyMods::none();
    let ctrl_mods = KeyMods {
        ctrl: true,
        ..KeyMods::none()
    };
    let altgr_mods = KeyMods {
        ctrl: true,
        alt: true,
        character_input: true,
        ..KeyMods::none()
    };
    // One typed line of 48 keystrokes: letters, a chord, a function key, AltGr and the tail of
    // the line. Mixed on purpose, so a regression in any single branch shows up.
    let line: [(&str, Option<char>, KeyMods); 8] = [
        ("a", Some('a'), plain_mods),
        ("z", Some('z'), plain_mods),
        ("left", None, ctrl_mods),
        ("f5", None, plain_mods),
        ("q", Some('@'), altgr_mods),
        ("enter", None, plain_mods),
        ("backspace", None, plain_mods),
        ("space", Some(' '), plain_mods),
    ];

    let mut group = c.benchmark_group("input_encoding");
    group
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(5));

    group.throughput(Throughput::Elements(1));
    group.bench_function("encode_key_plain_char", |b| {
        b.iter(|| black_box(encode_key("a", Some('a'), plain_mods)));
    });
    group.bench_function("encode_key_ctrl_arrow", |b| {
        b.iter(|| black_box(encode_key("left", None, ctrl_mods)));
    });
    group.bench_function("encode_key_altgr_char", |b| {
        b.iter(|| black_box(encode_key("q", Some('@'), altgr_mods)));
    });

    group.throughput(Throughput::Elements(48));
    group.bench_function("encode_key_typed_line_48_keys", |b| {
        b.iter(|| {
            let mut bytes = 0usize;
            for _ in 0..6 {
                for &(key, key_char, mods) in &line {
                    bytes += encode_key(key, key_char, mods).map_or(0, |encoded| encoded.len());
                }
            }
            black_box(bytes);
        });
    });

    let paste_text = repeated_text(ONE_MIB, push_prose);
    group.finish();

    let mut paste_group = c.benchmark_group("input_paste");
    paste_group
        .warm_up_time(Duration::from_secs(2))
        .measurement_time(Duration::from_secs(5))
        .sample_size(LARGE_SAMPLE_SIZE)
        .throughput(Throughput::Bytes(paste_text.len() as u64));
    paste_group.bench_function("encode_paste_bracketed_1MiB", |b| {
        b.iter(|| black_box(encode_paste(black_box(&paste_text), true)));
    });
    paste_group.bench_function("encode_paste_plain_1MiB", |b| {
        b.iter(|| black_box(encode_paste(black_box(&paste_text), false)));
    });
    paste_group.finish();
}

criterion_group!(
    benches,
    bench_parser_throughput,
    bench_parser_escape_heavy,
    bench_reflow_resize,
    bench_render_row_grouping,
    bench_input_encoding,
);
criterion_main!(benches);
