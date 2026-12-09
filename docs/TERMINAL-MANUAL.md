# Onyx Terminal — Manual Verification Script

This is the click-through script for the embedded terminal panel. Use it before calling the
terminal done: `cargo test --workspace` and the ignored `cmd.exe` round-trip test only cover the
parts below the UI (parser, grid, key encoding, pseudo-console plumbing). **Nothing in this list
has been verified by a human yet** — every step is a checkbox precisely because it is unverified.

Prerequisites:

- Windows 10 1809 (build 17763) or newer, x64 — `ConPTY` does not exist before that.
- A build of `onyx.exe` (`cargo run --release` or `cargo build --release`), started normally.
- A folder with a few files and subfolders, so steps F and N have somewhere to go.
- For step V: a **German** keyboard layout.

For every step, tick the box when the *Expected* behaviour is what you saw, and write the step
letter plus what happened when it is not. Keep the notes with this file.

Every step below is expected to **pass**: paste, selection, copy, the panel's own right-click menu,
German `AltGr` input, two-column wide glyphs, reflow on resize, the theme palette, the zoom / font
settings, PowerShell shell integration and mouse reporting inside full-screen programs are
implemented. What is still missing cannot be reached through a step at all — see
[Known gaps](#known-gaps) for that list before filing a bug. The phases the gaps refer to are
tracked in [TERMINAL-PLAN.md](TERMINAL-PLAN.md).

## 1. Opening the panel

- [ ] **A — Toolbar button.** Click the terminal glyph in the right-hand toolbar group (tooltip
      "Terminal", shortcut hint `Ctrl+Shift+´`). Click it again.
      *Expected:* the panel appears at the dock it was last on (bottom by default) and the button
      renders as active; the second click hides the panel and the button goes inactive.
      *Failure:* nothing happens (the click did not land on the button, or the panel is mounted
      outside the visible row), or the panel appears but paints nothing.

- [ ] **B — Keyboard toggle.** Press ``Ctrl+Shift+` `` (``Ctrl+Shift+´`` on a German layout — the
      key next to Backspace), once with the file list focused and once with the panel itself
      focused. Press ``Ctrl+Alt+` `` as a control.
      *Expected:* both presses toggle the panel, from the file list and from inside the panel.
      ``Ctrl+Alt+` `` does nothing (the chord explicitly refuses `Alt`, so it cannot collide with
      `AltGr`).
      *Failure:* the panel flickers twice (a double toggle), toggles only from one focus owner, or
      the font-size shortcut fires instead.

- [ ] **C — Command palette.** With the file list focused press `Ctrl+K`, type `Terminal`, choose
      "Open Terminal Panel".
      *Expected:* the palette closes and the panel toggles.
      *Failure:* the palette does not open while the panel has focus — this is by design, the panel
      sends every keystroke to the shell; press `Esc` first and note whether that was the cause.

- [ ] **D — What the panel shows on open.** Read the header of a freshly opened panel.
      *Expected:* the shell name (`PowerShell` for the default "Windows Terminal" profile, which
      falls back to PowerShell; `Command Prompt` when Settings → System → Default terminal is
      "Command Prompt"), a folder badge with the active folder, a `Clear` chip, a restart button, a
      dock button showing the current side, a close button, a static cursor block, and a
      prompt within about a second.
      *Failure:* "Starting shell…" stays forever (spawn never completed), or a warning row reads
      "Could not start … in …: …" — copy that message verbatim, it names the shell and the folder.

## 2. Typing and running commands

- [ ] **E — Typing.** Type `echo hallo` without pressing Enter.
      *Expected:* the characters appear one per keystroke at the prompt, in order, no duplicates,
      no visible lag. Clicking into the panel first also gives it the keyboard if it lost it.
      *Failure:* doubled characters (a keystroke routed twice), a missing character (the encoder
      dropped it), or nothing at all (the panel lost focus — click it and retry).

- [ ] **F — A command with output.** Press Enter, then run something with a lot of output, for
      example `dir` (cmd) or `Get-ChildItem` (PowerShell), and afterwards `Get-ChildItem
      C:\Windows\System32` in PowerShell.
      *Expected:* output arrives while it is produced, wraps at the right margin at the panel width,
      and the view stays pinned to the newest line while it streams.
      *Failure:* missing lines at the start (output dropped), text running past the right edge
      instead of wrapping, a frozen view, or the cursor drawn in the wrong cell.

- [ ] **G — Keystrokes that Onyx would otherwise claim.** Run `ping -t 127.0.0.1`, press `Ctrl+C`.
      Then press `Tab` at the prompt, `Ctrl+W` on a typed word, and `Ctrl+A`.
      *Expected:* `Ctrl+C` interrupts the command (the shell prints `^C` and a fresh prompt), `Tab`
      completes in the shell rather than moving focus, `Ctrl+W` reaches the shell as its control byte
      instead of closing a window or a tab (in PowerShell it deletes the word before the caret), and
      `Ctrl+A` selects the visible screen (that is the panel's own chord now — step T checks what
      gets copied; `Ctrl+Shift+A` still reaches the shell as `0x01`).
      *Failure:* `Ctrl+C` closes the panel or copies instead of interrupting, `Tab` jumps to a
      button, `Ctrl+W` closes the window or a tab, or `Ctrl+A` selects the file list.

## 3. Scrollback

- [ ] **H — Scrolling the scrollback.** With more output on screen than fits (step F), scroll the
      wheel up over the panel, then down, then run another command.
      *Expected:* wheel up walks back through history, the cursor disappears and a `Latest` chip
      appears in the header; the chip and wheel-down return to the live bottom and the cursor comes
      back; new output pins the view back to the bottom on its own. A selection, if you had one, is
      dropped as soon as the viewport moves — selection corners are visible rows, so a scroll would
      otherwise point the range at different text (see [Known gaps](#known-gaps)).
      *Failure:* the *file list* behind the panel scrolls instead (the wheel event escaped the
      panel), the `Latest` chip never appears, or the view does not follow new output.

## 4. Dock side

- [ ] **I — Header dock button.** Click the dock button three times.
      *Expected:* it cycles Bottom → Left → Right → Bottom (tooltip reads "Dock: Left (click to
      cycle)" and so on), a status message confirms "Terminal docked left.", the panel keeps the
      same session and scrollback — only its shape and column count change — and the file panes
      keep at least 240 px.
      *Failure:* the panel jumps to the wrong edge, the grid is blank after the switch, the
      scrollback is lost (a new process was spawned), or the file panes are squeezed below usable
      width.

- [ ] **J — Palette dock commands.** Press `Esc` (so the panel gives up the keyboard), `Ctrl+K`,
      run "Terminal: Dock Left", then "Terminal: Dock Right", then "Terminal: Dock Bottom".
      *Expected:* each command docks the panel to that side, and the panel takes the keyboard
      afterwards. Running one of them while the panel is closed should *open* it on that side, not
      leave it hidden.
      *Failure:* the dock does not change, the panel stays hidden, or the wrong side is reported in
      the status bar.

- [ ] **K — Narrow window.** With a side dock, drag the window narrower until the panel disappears,
      then widen it again.
      *Expected:* a side-docked panel collapses (unmounts, taking no column width) once the file
      panes could no longer keep 240 px; widening brings it back. This is the designed response, not
      a bug — the bottom dock instead refuses to mount when the window is too short for its 96 px
      minimum.
      *Failure:* the collapse squeezes the file panes to a sliver instead, or the panel reappears
      blank/detached from its session.

## 5. Resizing with the splitter

- [ ] **L — Bottom dock height.** Docked at the bottom, hover the 6 px strip above the panel (the
      pointer becomes a row-resize cursor), drag it up and down, and keep dragging far past both
      ends.
      *Expected:* the panel grows when the splitter moves up and shrinks when it moves down; the
      height stops at 96 px and 800 px and never takes more than about 55 % of the workspace height;
      the grid re-measures and the shell is told the new column count (already painted lines are
      truncated or padded, not rewrapped — see [Known gaps](#known-gaps)).
      *Failure:* the drag moves the file panes instead, the panel jumps to a different size, the
      clamps are ignored, or the shell keeps printing at the old column count after the resize.

- [ ] **M — Side dock width.** Docked left, drag the vertical splitter between panel and file panes
      to the right; docked right, drag it to the left (and both ways past the ends).
      *Expected:* the panel widens when the splitter moves away from the dock edge and narrows when
      it moves towards it, the width stays within 240–720 px, and the file panes keep their 240 px
      minimum.
      *Failure:* the drag goes the wrong way for one of the two sides, the panel width changes but
      the grid inside does not, or the file pane collapses instead of the panel clamping.

## 6. Following the active folder

Set up: open the panel, then press `Esc` or click into a file pane so the shell does **not** hold
the keyboard. Settings (`Ctrl+,`) → Browsing → "Terminal follows the folder" is on by default.

- [ ] **N — Follow on, idle shell.** Navigate the explorer into another folder.
      *Expected:* within about a second a command is *typed into the shell* — `Set-Location
      -LiteralPath '<folder>'` for PowerShell, `cd /d "<folder>"` for `cmd.exe` — the shell echoes
      it, the prompt moves, and the header badge shows the new folder.
      *Failure:* nothing is typed (the wake loop or the idle gate never let the write through), the
      prompt does not move, or the header badge changes while the shell stays put.

- [ ] **O — Follow on, panel focused.** Click into the panel (so it has the keyboard), then navigate
      the explorer to a third folder without touching the panel.
      *Expected:* **nothing** is typed while the panel has focus; the folder is remembered and the
      `cd` is written only after you press `Esc` (or click into a file pane) *and* the shell has
      been quiet for about 700 ms.
      *Failure:* a `cd` is spliced into a half-typed command line, or the queued folder is
      forgotten for good after you release focus.

- [ ] **P — Follow on, busy shell.** Run a long, chatty command (for example `cargo build`, or
      `Get-ChildItem C:\ -Recurse` in PowerShell), and navigate folders while it prints.
      *Expected in both shells:* no `cd` appears inside the output. The folder change is remembered
      and typed only once the output has been quiet for about 700 ms **and** the panel does not hold
      the keyboard — with PowerShell the prompt marker does not shorten that wait, because the hook
      never announces that a command started, so a busy shell still looks ready. Press `Esc` (or
      click into a file pane) if the panel has the keyboard, then wait for the command to go silent:
      the `cd` arrives at the first prompt after that.
      *Failure:* a `cd` spliced into the output of the running command, or a queued folder that never
      lands after the shell has fallen silent. The report follows this step: a change that is
      visibly delayed is the known cost listed as the "Prompt marker" row under
      [Known gaps](#known-gaps); a change that arrives mid-command is a bug.

- [ ] **Q — Follow off.** Turn "Terminal follows the folder" off and navigate again.
      *Expected:* nothing is typed, the shell stays where it was, and the header badge keeps showing
      that folder. A folder queued before the switch is dropped.
      *Failure:* a queued `cd` still lands after the switch, or the shell moves anyway.

- [ ] **R — The shell moves itself.** In the panel type `cd ..` (or `Set-Location C:\Windows`) and
      press Enter, then navigate the explorer *into* the folder the shell just moved to. Repeat the
      whole step once with Settings → System → Default terminal set to "Command Prompt" (restart the
      shell from the header afterwards).
      *Expected in PowerShell:* the header badge follows the shell's own report — a fraction of a
      second after the prompt comes back it shows the folder you `cd`-ed to, not the one Onyx last
      sent. Navigating into that same folder writes nothing (the shell is already there); navigating
      anywhere else types the `Set-Location` line as in step N.
      *Expected in `cmd.exe`:* the shell reports nothing, so the badge keeps showing the folder Onyx
      last sent, the UI believes the shell never moved and writes no `cd` when you browse back into
      the folder the shell left, and following keeps working through the typed `cd` for every
      *other* folder. "Restart shell here" is the way to re-establish a known folder; it must start
      in the active folder with a cleared screen.
      *Failure:* the badge stays on the old folder in PowerShell, a redundant `cd` is typed for a
      folder the shell already sits in, the badge names a folder that no longer exists, or the
      restart keeps the old scrollback / starts in the wrong folder.

## 7. Clipboard, selection and the panel menu

- [ ] **S — Paste.** Copy three lines of text in another application (Notepad is fine), focus the
      shell, press `Ctrl+V`. Repeat once with `Ctrl+Shift+V` and once with `Shift+Insert`.
      *Expected:* all three chords paste. Every line break becomes the one Enter byte a terminal
      sends, exactly one trailing line break is dropped, so a pasted block never runs itself — the
      command line waits for your own Enter. When the shell has asked for bracketed paste
      (`CSI ? 2004 h`), the whole block arrives as one edit and the status bar says
      "Pasted 3 lines."; otherwise the payload goes out without the `ESC [ 200 ~` … `ESC [ 201 ~`
      markers, which is what a shell that never asked for the mode needs. Only a multi-line paste
      reports in the status bar (a single line pastes silently), so that message is also the
      tell-tale for which of the two happened. With an exited shell the paste is swallowed without a
      message (step AA).
      *Failure:* a paste runs itself (each line executes before you press Enter), `200~`/`201~`
      appear on the command line, nothing is pasted while the clipboard does hold text, or the
      status bar reports "The clipboard holds no text to paste." for real text.

- [ ] **T — Selection and copy.** Drag across one line of output, double-click a word inside a path,
      triple-click a row, and press `Ctrl+A`. With a selection, press `Ctrl+Shift+C`, then paste
      into Notepad. Afterwards run `ping -t 127.0.0.1` and press `Ctrl+C`.
      *Expected:* a drag tints exactly the cells it spans and keeps tinting while you drag past the
      edge of the grid (it clamps to the last column/row); a double-click selects the whole
      non-blank token — punctuation included, so a path or URL comes out in one piece — and a
      triple-click selects the entire row; `Ctrl+A` tints the whole visible screen (the viewport
      only, not the scrollback). A plain click clears the selection, and `Escape` clears it too
      (see step X). A running command does not drop the selection; a scroll does (step H).
      `Ctrl+Shift+C` puts the selected cells on the clipboard as text — one line per selected row,
      trailing blanks trimmed, lines separated by `\r\n`, no trailing line break — and the status
      bar says "Copied N lines to the clipboard." (or "Copied the selected text to the clipboard."
      for a single line); selecting nothing but blank rows instead reports "Nothing to copy in the
      selection." and leaves the clipboard as it was. `Ctrl+C` without `Shift` is still SIGINT: it
      interrupts the running command instead of copying.
      *Failure:* no tint at all, a tint that lands on the wrong cells (the cell origin is off, which
      also breaks the drag and the word selection), a double-click that selects a single character,
      a selection that survives a wheel scroll and then copies text you never marked, an empty
      clipboard or text without its line breaks after `Ctrl+Shift+C`, an extra trailing newline or
      blank trailing rows in the copied text, `Ctrl+Shift+C` reaching the shell as `0x03`, or
      `Ctrl+C` copying instead of interrupting.

- [ ] **U — The panel's own right-click menu.** Right-click inside the grid, with and without a
      selection, and once while a command is running.
      *Expected:* a five-row menu appears at the pointer: `Copy` (greyed out until a selection
      exists, hint `Ctrl+Shift+C`), `Paste` (hint `Ctrl+V`), a hairline, then "Open this folder in
      the explorer", "Restart shell here" and "Clear". Clicking a row runs it and closes the menu;
      a click outside closes it; `Up`/`Down` walk the enabled rows and `Enter` runs the highlighted
      one; typing a letter closes the menu and that letter reaches the shell. "Open this folder in
      the explorer" navigates the active pane to the folder the shell is known to run in, and it
      stays enabled even after the shell exited (Paste, Restart and Clear are disabled then).
      *Failure:* the menu does not open or opens at the wrong place, rows are enabled that cannot
      work, a keystroke is swallowed instead of reaching the shell, or a row runs the wrong action.
      *Note (design, not a bug):* this is the terminal's **own** menu, not the shared file-pane
      context menu component — same look and rows, but no file-pane entries, tags or "open with"
      actions. See [Known gaps](#known-gaps).

## 8. Keyboard layouts

- [ ] **V — German AltGr characters.** On a German layout, type `@` (`AltGr+Q`), `€` (`AltGr+E`),
      `{`, `}`, `[`, `]`, `\`, `|`, `~` into the shell. Then press `AltGr+A` and `AltGr+V`.
      *Expected:* every one of those nine characters arrives as a character, exactly as in Windows
      Terminal. Windows reports Right Alt as `Ctrl+Alt`, but the platform marks those keystrokes as
      character input, the panel passes that flag through, and the encoder then sends the character
      as UTF-8 — no control code, no `ESC` prefix. `AltGr+A` types nothing and must not select the
      screen, `AltGr+V` types nothing and must not paste: a character keystroke is never read as a
      shortcut.
      *Failure (record which of the nine):* a character that does not appear at all, a character
      that arrives as a control byte instead of the glyph (typing `@` shows nothing at the prompt),
      a doubled character, `AltGr+A` selecting the screen, or `AltGr+V` pasting the clipboard.

- [ ] **W — Characters without AltGr.** Type `äöüßÄÖÜ` — with a German layout these need no
      `AltGr`.
      *Expected:* all of them appear (the encoder passes them through as UTF-8).
      *Failure:* mojibake (`Ã¤`), a missing character, or the panel dropping the second byte of a
      multi-byte character.

## 9. Focus, closing and restart

- [ ] **X — Escape, in two stages.** Select a few cells, press `Escape` once, then `Escape` again,
      then type `abc` immediately.
      *Expected:* the first `Escape` only clears the selection — the panel keeps the keyboard and the
      cursor block stays visible, so a stray `Escape` never loses a selection you were about to
      copy. The second `Escape` hands the keyboard to the active file pane: the cursor block
      disappears, arrow keys move the file selection again, and `abc` does **not** reach the shell.
      The panel stays open with its session either way. (`Esc` is never sent to the shell, so a
      full-screen program inside the panel cannot receive it; that is a current limit, not part of
      the selection rule.)
      *Failure:* the panel closes, the first `Escape` already gives up the keyboard (a selection is
      lost before it can be copied), or the shell echoes `^[` because `Esc` was forwarded.

- [ ] **Y — Clear.** Run some commands, scroll back a little, and click the `Clear` chip twice.
      *Expected:* the first click jumps back to the live bottom without clearing (a scrolled-back
      view is never cleared behind your back); the second click runs the shell's own clear command
      (`Clear-Host` / `cls`) instead of wiping the grid behind its back, so shell and panel agree
      and a fresh prompt appears. What the shell does to its own history in that case is up to the
      shell — note it, do not judge it.
      *Failure:* the chip does nothing, the grid is emptied while the prompt stays where it was (the
      two disagree), or the panel clears while you are scrolled back.

- [ ] **Z — Close and reopen.** Note a distinctive line in the output, close the panel with the
      header ✕ (or `Ctrl+Shift+´`), watch the CPU in Task Manager, then reopen it.
      *Expected:* the panel disappears and polling stops (idle CPU drops); reopening shows the same
      session with the marked line still in the scrollback and no new prompt banner — the shell was
      never restarted.
      *Failure:* the scrollback starts empty (a new process was spawned on reopen), CPU stays busy
      while the panel is closed, or the panel refuses to reopen.

- [ ] **AA — Shell exit.** Type `exit`.
      *Expected:* a footer appears reading "(process exited) · reopen the panel (Ctrl+`) to start a
      new shell", the cursor stops being drawn, the last output stays visible, and reopening the
      panel starts a fresh shell in the active folder. Right-clicking the dead grid shows only "Open
      this folder in the explorer" enabled (step U).
      *Failure:* the panel looks alive and swallows input, the footer never appears although the
      shell is gone (remember: output EOF is *not* the exit signal, so this would mean the exit poll
      is broken), the context menu offers Paste/Restart/Clear on a dead shell, or reopening types
      into the dead console.

## 10. Restarting Onyx

- [ ] **AB — Layout persistence.** Dock the panel to the left, drag its width to something clearly
      different from 380 px, leave it open, click into the file list and quit Onyx (`Ctrl+Q`), start
      it again.
      *Expected:* the panel reopens docked left at the width you dragged, with a *new* shell
      (a `ConPTY` does not survive the window) and an empty scrollback. Repeat once with the right
      dock and a bottom height, and once after closing the panel before quitting — a closed panel
      must stay closed.
      *Failure:* the dock resets to bottom, the size resets to the 240 px / 380 px defaults, the
      panel opens when it was closed, or it opens with a stale "(process exited)" footer.

## 11. Grid, reflow and zoom

- [ ] **AC — Wide characters keep their columns.** In the folder the shell runs in, create a few
      names that are wide: in PowerShell
      `New-Item '😀 emoji.txt', '日本語.txt', 'ümlaut.txt', 'plain.txt'`, then run `dir`
      (`Get-ChildItem` prints more columns, which is a better test). Also make a name long enough
      to reach the right edge, for example `New-Item ('あ' * 40 + '.txt')`, and `dir` again.
      *Expected:* the name column stays aligned — every row's file name starts at the same cell
      whatever is in the row before it — and a wide glyph that would land on the last column moves
      whole to the next line instead of being split or clipped. Selecting across an emoji (step T)
      takes the whole glyph, never half of it.
      *Failure:* a name shifted one column, one column too many after each emoji, a half glyph or a
      stray blank at the right edge, or a selection that copies half a character.

- [ ] **AD — Narrowing reflows instead of truncating.** Produce output that wraps at the panel
      width (for example `Get-ChildItem C:\Windows\System32` in PowerShell, or any long line), then
      drag the splitter to make the panel narrower and wider again.
      *Expected:* the lines are rewrapped at the new width — no text is cut off at the right edge
      and nothing is duplicated — and widening the panel restores the original line breaks, because
      only a wrap at the margin is undone and a real line break is kept. Trailing spaces may be
      trimmed (documented), a tab stays a jump, and while a full-screen program is running the
      visible buffer is only re-gridded until it repaints itself.
      *Failure:* columns cut off at the right edge, the same text drawn twice, history lines lost
      that were there before the resize, or a prompt that sits at the wrong column afterwards.

- [ ] **AE — Zoom with the keyboard.** With the panel focused, press `Ctrl+=` (also `Ctrl++` and
      the numeric keypad `+`), then `Ctrl+-`, then `Ctrl+0`. Watch the file pane behind the panel
      while you do it.
      *Expected:* each step changes the grid's text size by one pixel and the status bar reports
      "Terminal font size: N px."; the range stops at 8 px and 28 px; `Ctrl+0` returns to 12.5 px
      and says so if it was already there. The panel's column count follows the new size — the
      shell reprints its prompt at the new width — and the file pane's rows, text and icon size do
      **not** change. Outside the panel the same chords keep their old meaning (in Grid view
      `Ctrl+=` steps the *file grid's* icon size), which is the comparison to make after clicking
      into the file list.
      *Failure:* no size change, the shell still printing at the old column count, the panel's text
      clipped in its rows, the file grid changing too, or the value not surviving a restart.

- [ ] **AF — The Settings rows.** Settings (`Ctrl+,`) → System: the "Terminal font" row offers the
      two monospace faces as chips (Cascadia Mono / Consolas) and "Terminal text size" offers `−`,
      the current value in px, `+` and `Reset`. Switch the face, then step the size, then quit and
      restart.
      *Expected:* switching the face re-measures the cell, so the column count changes and the grid
      stays aligned with the new advance; the size buttons do exactly what `Ctrl+-`/`Ctrl+=` do and
      `Reset` is only enabled away from 12.5 px; both values are still there after a restart.
      *Failure:* a face change that keeps the old cells (text clipped or drifting), a size that
      jumps by more than one pixel, `Reset` enabled at the default, or a value lost on restart.

- [ ] **AG — Cursor shape and blink (partly optional).** With the panel focused, make the shell emit
      a cursor-shape request: in PowerShell run
      `Write-Host -NoNewline "$([char]27)[5 q"` (bar), then `...[3 q` (underline), then `...[2 q`
      (block). Optionally open a program that does this on its own (`vim`/`nvim` may switch to a bar
      in insert mode) — that part is optional, because it depends on the program's own terminfo.
      *Expected:* the cursor takes the requested shape in the cell the shell writes in: a 2 px bar on
      the cell's left edge, a 2 px underline along its bottom, or a translucent block filling it.
      `5` and `6` both paint a bar, `3` and `4` both an underline, everything else a block (the
      blink bit is not modelled). The cursor blinks only while the panel holds the keyboard, the
      shell is alive and reduced motion is off; it disappears when you press `Escape` back into the
      file list, while you are scrolled back, and once the shell exited.
      *Failure:* the shape never changes, the bar or underline painted outside the cell or at a
      fixed pixel offset after a zoom, or a cursor still blinking in the unfocused panel.

## 12. Mouse reporting

- [ ] **AH — A full-screen program gets the pointer.** In the panel start `vim` (or `nvim`), run
      `:set mouse=a`, then click somewhere in the text, drag across a few lines and scroll the
      wheel. `htop` (if installed) works without setup and is the quicker check.
      *Expected:* the program reacts, not the panel — a click moves vim's cursor to that cell, a
      drag starts a visual selection, and a wheel notch scrolls the buffer by a line. Onyx paints no
      selection tint and does not move its own scrollback while the program has the pointer. The
      report format follows what the program asked for: `vim` with `mouse=a` enables button-event
      tracking (`?1002`, and `?1003` on some builds) plus SGR coordinates (`?1006`), so releases and
      motion are reported too.
      *Failure:* the click only focuses the panel, the program looks frozen, the panel's tint appears
      while the program should own the pointer, one click producing several reports, or motion that
      stops being reported after a release (the drag ended inside the program).

- [ ] **AI — Shift keeps the pointer and the wheel local.** With the same program running, hold
      `Shift` and drag across its text, then `Shift`+wheel, then release `Shift` and click again.
      *Expected:* `Shift`+drag selects text the way step T does — Onyx's tint, copied with
      `Ctrl+Shift+C` — and `Shift`+wheel scrolls Onyx's scrollback (down towards the newest line, up
      into history) instead of the program's buffer. The program's own view does not move. A plain
      click afterwards reaches the program again, and a gesture that started with `Shift` stays local
      for its whole drag, even if `Shift` is released halfway.
      *Failure:* the program reacts to a `Shift` gesture and the panel does not, releasing `Shift`
      mid-drag splits the drag between both, or the wheel keeps scrolling the buffer with `Shift`
      held.

- [ ] **AJ — A program that never asked gets nothing.** Quit `vim` (or press `Ctrl+C`), so the plain
      shell prompt is back, then click, drag and wheel over the grid.
      *Expected:* the panel behaves exactly as in steps T and H — click anchors, drag tints, wheel
      scrolls the scrollback — because the shell never enabled a mouse mode. `vim` without
      `:set mouse=a` behaves the same way once it is running.
      *Failure:* the panel sending reports into a program that never asked (text appears as escape
      garbage on the command line), or a selection that stops working after a full-screen program
      quit (a mode bit that was never cleared).

## Known gaps

These are implementation gaps and deliberate design choices, not regressions. Do not file them as
bugs; record them so the status stays honest. The phases refer to
[TERMINAL-PLAN.md](TERMINAL-PLAN.md), the source of truth for the next phases.

| Area | Gap | Reference |
|---|---|---|
| Prompt marker | The PowerShell hook emits `133;A` only — there is no pre-exec marker, so a *running* command still looks like a prompt. The panel therefore cannot trust the marker on its own and keeps the 700 ms quiet window for PowerShell too: the follow-`cd` waits for silence rather than for the prompt, and a command that never stops printing never gets one (step P). | phase 4 follow-up (pre-exec `133;C`) |
| IME | No composition path in the panel: Japanese/Chinese input is not composed before it reaches the shell (`AltGr`/dead keys are fine, they arrive as finished characters). | phase 2 (IME composition) |
| Selection | A selection is dropped as soon as the viewport scrolls: the corners are *visible* rows, and keeping them would copy text nobody marked. Anchoring to absolute scrollback lines needs a `Screen` mapping the core crate does not expose yet. | documented limitation |
| Combining marks | A combining mark (`e` + U+0301), a zero-width character or an emoji ZWJ sequence each get cells of their own instead of fusing, so they only *look* right in a monospace face; columns stay exact either way. | phase 3 follow-up (grapheme clustering) |
| Run internals | A run's box is column-exact, but the glyphs inside it are laid out by the font's own advances, so a face whose advance differs from the measured `M` can drift within a long run. Short runs and column boundaries stay exact. | documented limitation |
| Scrollback search | No find-in-scrollback: `Ctrl+F` reaches the shell as a control byte, no find bar opens. | phase 5 (scrollback search) |
| Links | Paths and URLs are plain text — no `OSC 8` hyperlinks, no click-to-open. | phase 5 (clickable paths) |
| Tabs | One session per panel, no tab strip and no terminal splits. | phase 5 (tabs, splits) |
| Folder badge | A `cmd.exe` session reports nothing, so its badge shows the folder Onyx last sent the shell to; a PowerShell session shows its own report from the moment it prints its first prompt. | phase 4 (no hook for `cmd.exe`) |
| Context menu | The right-click menu is the panel's own (`terminal_menu_items`), not `components/context_menu.rs`: same look and rows, but no file-pane entries, tags or "open with" actions. | documented limitation |
