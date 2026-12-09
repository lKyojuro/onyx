# Onyx — Fix-Plan aus dem Review (nur verifizierte Befunde)

Grundsatz: **keine erfundenen Punkte.** Jede Aufgabe nennt die Prüfart und den Beleg. Was nur
plausibel klang, steht unten unter „Verworfen".

Prüfarten:
- **Code** — im Quelltext gelesen und nachvollzogen.
- **Repro** — durch Ausführung belegt (Reviewer-Harness bzw. Test).
- **Messung** — Zahlen aus einem Lauf.

## 0. Verworfen (nicht im Plan, weil nicht belegbar)

| Behauptung aus dem Review | Warum sie raus ist |
|---|---|
| „Ein `OSC 7` mit fremdem Host lässt Onyx eine SMB-Verbindung aufbauen (NTLM-Relay)" | **Falsch.** `decode_file_url` verwirft die Authority (`vt.rs:822-832`); `file://attacker.example/share` wird zu `\share`, also einem lokalen Pfad. Es entsteht keine Netzverbindung. Der verbleibende, echte Teil steckt als F2b im Plan. |
| „`ClosePseudoConsole` blockiert den UI-Thread" | **Nicht reproduzierbar.** Mit absichtlich vollem 64-KiB-Pipe dauerte `kill()` 2,7 ms, `drop` 14 µs. Bleibt als strukturelles Risiko in F3c, aber ohne Panik-Messung. |
| „Zed-Terminal-Code als Vorlage genutzt" | Nicht belegbar und urheberrechtlich heikel zu behaupten; der Parser ist eigenständig geschrieben (`grid.rs`/`vt.rs` enthalten keinen Zed-Code). |

## 1. Wellen und Dateibesitz (keine Überschneidung)

| Welle | Agent | Dateien (exklusiv) | Aufgaben |
|---|---|---|---|
| 1 | `pastesafe` | `crates/onyx-terminal/src/input.rs` | F1 |
| 1 | `termgrammar` | `crates/onyx-terminal/src/vt.rs`, `crates/onyx-terminal/src/grid.rs` | F2a–F2d |
| 1 | `runtimeio` | `crates/onyx-terminal/src/session.rs`, `crates/onyx-windows/src/conpty.rs` | F3a–F3d |
| 1 | `doctruth` | `docs/**`, `README.md`, `.github/workflows/ci.yml`, `rust-toolchain.toml` (neu) | F4a–F4f |
| 2 | `panelkeys` | `crates/onyx-ui-gpui/src/components/terminal_panel.rs` | F5a–F5i |
| 2 | `explorergates` | `crates/onyx-ui-gpui/src/explorer/terminal.rs`, `crates/onyx-ui-gpui/src/explorer/mod.rs` | F6a–F6e |
| 3 | `filterasync` | `crates/onyx-ui-gpui/src/explorer/view_state.rs`, `crates/onyx-ui-gpui/src/explorer/search.rs` | F7a–F7c |
| 3 | `previewcache` | `crates/onyx-ui-gpui/src/components/preview_pane.rs`, `crates/onyx-ui-gpui/src/components/markdown.rs` | F8 |

Welle 2 wartet auf Welle 1 (gleiche Crates, teils gleiche Semantik), Welle 3 auf Welle 2
(`mod.rs` gehört in Welle 2). Innerhalb einer Welle laufen alle Agenten parallel.

Regeln für jeden Agenten: nur eigene Dateien, keine Manifeste, kein `Cargo.lock`, **kein git**,
keine Änderung an Tests fremder Crates. Bericht: Befund → Fix, Tests, Gate-Ergebnis, Reste.

---

## Welle 1 — Kern

### F1 — Paste schmuggelt Steuerzeichen ein (High, Sicherheit) · `pastesafe`
- **Prüfart:** Code. `encode_paste` (`input.rs:270-305`) kopiert den Nutztext byteweise
  durch; nur Zeilenumbrüche werden normalisiert. `ESC` bleibt unangetastet und wird mit
  `ESC[200~` … `ESC[201~` umrahmt.
- **Wirkung:** Enthält der eingefügte Text `ESC[201~`, beendet die Shell den Paste vorzeitig;
  der Rest kommt als **getippte Eingabe** an und kann Befehle ausführen. Die Aussage „ein
  Paste führt sich nie selbst aus" (Manual) ist damit nicht allgemein wahr.
- **Fix:** `ESC` im Payload entfernen (oder durch `^[`-Text ersetzen) und die Länge begrenzen;
  Dokumentation der Funktion entsprechend korrigieren.
- **Abnahme:** Neuer Test `encode_paste("x\n\x1b[201~calc\r\n", true)` enthält **genau einen**
  `ESC[201~`; zweiter Test mit `ESC` mitten im Text; alle bestehenden Paste-Tests unverändert.

### F2 — OSC-7-Politik und Grid-Zustand (Medium) · `termgrammar`
Vier belegte Einzelpunkte, dieselben zwei Dateien:

- **F2a Länge:** Ein 5.015-Byte-`OSC 7` wird bei 4.096 Byte abgeschnitten und der **gestutzte**
  Pfad akzeptiert (`vt.rs:60`, `:401-405`). Fix: zu lang ⇒ verwerfen, nicht kürzen.
- **F2b Nur lokale, laufwerksqualifizierte Pfade:** Ohne Laufwerk bleibt ein führender
  Backslash stehen (`vt.rs:862-866`), `file://host/share` wird so zu `\share` — relativ zum
  aktuellen Laufwerk. Fix: Pfade ohne Laufwerksbuchstaben verwerfen; Host `localhost`/leer
  akzeptieren, alles andere verwerfen (dann bleibt der bisherige Ordner stehen).
- **F2c Scroll-Region:** `scroll_top == 0` schreibt Zeilen in den Scrollback, auch wenn
  `scroll_bottom < rows-1` (`grid.rs:872-889`, `:919-930`). Fix: History nur, wenn die Region
  bis zur letzten Zeile reicht.
- **F2d Alt-Screen:** Beim Verlassen werden `bracketed_paste`, `mouse_protocol` und
  `mouse_sgr` auf Default gesetzt (`grid.rs:1171-1173`), obwohl die Shell diese Modi **vor**
  dem Vollbildprogramm gesetzt hat. Folge: danach geht ein Paste ungebracketed raus (jede
  Zeile führt sich aus). Fix: diese drei Modi mit dem Primärpuffer sichern und
  wiederherstellen; RIS darf sie weiterhin zurücksetzen.
- **Abnahme:** Je Punkt ein Test; `cargo test -p onyx-terminal` und clippy grün; die
  bestehenden Tests zu `?2004`, OSC 7 und Scrollregion bleiben in ihrer Aussage erhalten oder
  werden bewusst und begründet ersetzt.

### F3 — Prozess-/IO-Schicht (High, Freeze) · `runtimeio`
- **F3a Blockierendes Schreiben:** `TerminalSession::write` hält den Pty-Mutex über
  `WriteFile` (`session.rs:368-375`). Vom UI-Thread aufgerufen (Taste, Paste) friert das
  Fenster ein — gemessen 8,9 s bei 4 MB, 29,8 s bei 16 MB mit nicht lesendem Kind.
  Fix: Writer-Thread mit begrenzter Queue, `write` reiht nur ein; kein Session-Lock über IO.
- **F3b Tote Shell wird nicht abgeräumt:** `poll_exited` setzt nur ein Flag (`session.rs:424-433`),
  der Reader-Thread bleibt in `ReadFile` blockiert (EOF kommt erst bei `ClosePseudoConsole`),
  `conhost.exe` und Handle leben bis `kill`/Drop weiter.
  Fix: bei erkannter Beendigung die Konsole schließen (Reader freigeben, conhost beenden).
- **F3c Teardown aus dem UI-Thread:** `kill`/`Drop` schließen die Konsole synchron
  (`conpty.rs:296-322`). Gemessen unkritisch, aber strukturell falsch. Fix: Schließen auf einen
  Worker, dafür die Handle-Wrapper `Send` machen (begründete `unsafe impl` bzw. Roh-Handle als
  `usize` transportieren) — inklusive kurzer Begründung im Code.
- **F3d Schreiben nach Exit:** `write` liefert `Ok(())`, wenn die Session schon weg ist
  (`session.rs:372-374`), Eingabe verschwindet lautlos. Fix: Fehler zurückgeben; die UI zeigt
  ihn als Statusmeldung.
- **Abnahme:** Ein neuer Test je Punkt (ohne echten Prozess, wo möglich: Fake-Reader, Queue),
  plus der bestehende `#[ignore]`-Smoke-Test als Nachweis, dass `cmd.exe` weiterhin bedienbar
  ist. clippy/fmt grün.

### F4 — Doku sagt etwas anderes als der Code (High, Vertrauen) · `doctruth`
- **F4a** `docs/decisions/0001-tech-stack-and-workspace.md:11,15` beschreibt Slint und
  `onyx-ui`/`onyx-app`, beides existiert nicht; Status steht auf „Accepted", obwohl ADR 0004
  ersetzt. → Status und Stack-Abschnitt korrigieren.
- **F4b** Idle-Speicher widersprüchlich: `docs/ROADMAP.md:84` „17,36 MB", `docs/PERFORMANCE.md:47`
  „91,76 MB" für denselben Begriff. → Eine Zahl, eine Messbedingung, beide Dokumente gleich.
- **F4c** `docs/PERFORMANCE.md:9-12`: FemtoVG, `ListView`, Ziel `< 20 MB` (Ist: 26,62 MB),
  „Near zero"-CPU ohne Messgröße. → Ziele auf den heutigen Stand ziehen, verfehlte Ziele als
  verfehlt markieren.
- **F4d** `.github/workflows/ci.yml` ruft `cargo test` ohne `--ignored`; damit laufen **kein**
  ConPTY-, Shell-Hook- oder Recycle-Bin-Test je in CI, obwohl die Doku sie als Beleg nennt.
  → Schritt `cargo test -p onyx-terminal -- --ignored` (und `-p onyx-windows`) ergänzen.
- **F4e** `docs/decisions/0004-gpui-main-ui.md:20` sagt „31-command palette", real 86.
  `docs/NEXT-STEPS.md:27` sagt „4.080 Zeilen / 14 Submodule", real 4.386 / 21.
  `docs/ROADMAP.md:89` sagt Release-Tags ausstehend, `v0.2.0`/`v0.3.0` existieren. → korrigieren.
- **F4f** `README.md:12` nennt „Windows Terminal integration", nicht das eingebettete Terminal.
  Neue Datei `rust-toolchain.toml`, damit CI und Entwickler denselben Compiler nutzen
  (`rust-version = "1.95"` steht im Manifest, CI nimmt `stable`).
- **Abnahme:** Jede geänderte Aussage ist im Code oder in einer Messung belegt; keine neuen
  Zahlen ohne Messbedingung. Die Abschnitte, die schon stimmen, bleiben unangetastet.

---

## Welle 2 — UI

### F5 — Panel-Tastatur und Darstellung (High/Medium) · `panelkeys`
- **F5a `Esc` erreicht die Shell nie:** `classify_terminal_key` (`terminal_panel.rs:1039-1041`)
  gibt `Escape` immer `ClearSelection`, danach gibt der Handler den Fokus ab. Folge: `vim`
  verlässt den Insert-Modus nicht, `less` schließt die Hilfe nicht. Fix: ohne Auswahl `Esc`
  an die Shell; mit Auswahl erst Auswahl löschen; Fokusabgabe auf `Ctrl+Shift+Escape`.
- **F5b `Ctrl+C` kopiert nicht bei Auswahl:** `:1047-1050` verlangt `Ctrl+Shift+C`, `Ctrl+C`
  geht immer als `^C` an die Shell. Fix: bei vorhandener Auswahl kopieren (Windows-Terminal-
  Verhalten), sonst `^C`.
- **F5c `Ctrl+A` ist der Shell gestohlen:** `:1050` belegt `Ctrl+A` mit „alles markieren".
  Fix: `Ctrl+Shift+A` für alles markieren, `^A` zurück an die Shell.
- **F5d Auswahl liegt unter Programm-Hintergründen:** Auswahlrechteck vor den Runs gepainted
  (`:1705` vs. `:1734`), dadurch unsichtbar auf farbigem `git diff`/`bat`-Output. Fix: über
  Hintergrund, unter Text.
- **F5e Cursor übermalt das Zeichen:** Block mit 30 % Deckkraft über dem Glyph (`:1758-1787`).
  Fix: Zelle invertieren (fg/bg tauschen) statt übermalen.
- **F5f Auswahlfarbe ist kein Theme-Token:** `accent_color().opacity(0.3)` (`:1705`) statt
  `theme.bg_selected()`, das überall sonst benutzt wird.
- **F5g Kein I-Beam über dem Grid:** `cursor_text()` fehlt im File.
- **F5h Header bricht bei 240 px:** Label `flex_shrink_0` ohne Ellipsis, Badge ist das einzige
  schrumpfbare Kind, Panel `overflow_hidden` → bei `MIN_TERMINAL_WIDTH` verschwinden Knöpfe
  (`:1337-1388`, `:1290`). Fix: Pfad kopfkürzen mit Tooltip, unter ~320 px Label auf Glyph
  reduzieren, Clear/Restart in ein Overflow-Menü.
- **F5i Kleinigkeiten:** Chips werden als Toggles angesagt (`aria_toggled`), sollten Buttons
  sein; Kürzel `Ctrl+Shift+´` vs. `Ctrl+`` steht an vier Stellen im Code — eine Konstante.
- **Abnahme:** Ein Test je geänderter Klassifikation; `cargo test -p onyx-ui-gpui`, clippy, fmt
  grün. Keine Verhaltensänderung an Dock, Follow, Zoom, Maus-Routing.

### F6 — Explorer-Gates und Ehrlichkeit (High/Medium) · `explorergates`
- **F6a `Clear` tippt ohne Gate in laufende Befehle:** `clear_terminal_screen`
  (`explorer/terminal.rs:1556-1576`) schreibt `cls\r`/`Clear-Host\r` ohne Prompt-/Ruhe-Prüfung —
  genau der Fehler, den `cd` hinter `terminal_cd_is_safe` schon vermeidet. Fix: gleiche
  Bedingung, sonst lokales Grid leeren bzw. `Ctrl+L` an die Shell.
- **F6b `is_dir()` pro Frame:** `adopt_terminal_reported_cwd` (`:965-971`) macht
  `reported.is_dir()`; der Aufruf hängt an `sync_terminal_for_render`, also an jedem Frame. Auf
  einem getrennten UNC-Pfad ist das eine SMB-Zeitüberschreitung im UI-Thread. Fix: Prüfung
  cachen (pro Generation) oder weglassen.
- **F6c Falsche Doku-Behauptung:** `ARCHITECTURE.md:62` sagt „höchstens ein `notify` pro Tick",
  `:596/:602/:609` können drei auslösen. Fix: einen `dirty`-Flag, oder die Aussage korrigieren.
- **F6d Gemerkter `cd` ist unsichtbar:** `terminal_pending_cwd` wird nirgends gezeigt; bei
  follow + gesprächiger Shell bleibt die Shell stehen, ohne Hinweis. Fix: Header-Chip
  „wartet auf Ruhe".
- **F6e `cmd.exe`-Badge behauptet einen Ordner:** Badge zeigt `terminal_cwd`, das bei cmd nur
  „wohin Onyx zuletzt geschickt hat" ist. Fix: Tooltip „zuletzt gesetzt", bei PowerShell den
  gemeldeten Ordner.
- **Abnahme:** Tests für die Gate-Entscheidung; `cargo test -p onyx-ui-gpui`, clippy, fmt grün.

---

## Welle 3 — Projektweite Performance

### F7 — Filter blockiert die UI (High) · `filterasync`
- **Prüfart:** Code. `apply_filter_and_sort` (`view_state.rs:37`) ruft `build_view_entries`
  (`explorer/mod.rs:3061-3093`: `all_entries.iter()…cloned().collect()`), danach
  `sort_entries` (`onyx-core/src/sort.rs:158-160`, serielles `sort_by`) — synchron aus dem
  `InputEvent::Change`-Pfad.
- **Wirkung:** Bei 100k Einträgen pro Tastenanschlag ein voller Klon aller `FileEntry` plus
  serielle Sortierung im UI-Thread. `onyx-fs` hat bereits `sort_entries_smart` mit Rayon.
- **Fix:** Filter/Sortierung auf einen Worker mit Generation-Token und Debounce, Platzhalter
  solange; Rayon-Sortierung nutzen.
- **Abnahme:** Kein UI-Thread-Klon mehr im Pfad; Test für die Generation (veraltetes Ergebnis
  wird verworfen); Messung vorher/nachher für 100k im Bericht.

### F8 — Vorschau-Cache vergleicht Volltexte pro Frame (Medium) · `previewcache`
- **Prüfart:** Code. `cached_code_preview` (`preview_pane.rs:49-90`) und
  `get_or_parse_markdown` (`markdown.rs:148-190`) vergleichen bei jedem Render den kompletten
  Text gegen den Cache (`entry.text.as_ref() == text`) unter einem globalen Mutex.
- **Fix:** Schlüssel auf `(Pfad, Länge, mtime)` bzw. Hash + Länge umstellen.
- **Abnahme:** Test, dass ein Treffer ohne Volltextvergleich entsteht (Zähler oder
  Instrumentierung), Renderpfad unverändert im Verhalten.

---

## 2. Nicht Teil dieses Plans

Features aus `docs/TERMINAL-PLAN.md` (Scrollback-Suche, Tabs, Links, IME, OSC 8, Elevated
Shell) bleiben dort. Dieser Plan enthält ausschließlich belegte Defekte und Doku-Korrekturen.

## 3. Gates pro Welle (Orchestrator)

1. `cargo fmt --all -- --check`
2. `cargo check --workspace`
3. `cargo clippy --workspace --all-targets -- -D warnings`
4. `cargo test --workspace`
5. `cargo test -p onyx-terminal -- --ignored` (echte ConPTY-/Shell-Hook-Tests)

Erst wenn alle fünf grün sind, wird eine Welle committet — ein Commit pro Welle, ein Anliegen
pro Commit. Kein Agent committet selbst.
