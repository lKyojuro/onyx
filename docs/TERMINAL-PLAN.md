# Onyx — Implementierungsplan: Eingebettetes Terminal

Stand: Phase 1–4 erledigt, Mouse-Reporting und Benchmarks vorgezogen (Dock unten/links/rechts, Ordner folgen, AltGr, Paste,
Auswahl/Copy, Kontextmenü), Doku/ADR stehen. Dieser Plan ist die
Abarbeitungsliste für das eingebettete Terminal — von „benutzbar" zu „daily driver".

## 0. Ausgangslage

Bereits vorhanden und verifiziert:

- **`onyx-windows/src/conpty.rs`** — ConPTY-Session: `CreatePseudoConsole`, Pipes als `File`,
  `ResizePseudoConsole`, nicht-blockierender Exit-Poll, RAII für alle Handles.
- **`crates/onyx-terminal`** (UI-frei) — VT-Parser (CSI/SGR/OSC/DECSET, UTF-8 stückweise,
  Alternativscreen), Grid mit Scrollback, Cursor, `encode_key`, Session mit Reader-Thread.
- **`onyx-ui-gpui`** — Panel unten angedockt, Splitter, Run-basiertes Monospace-Rendering mit
  Cache pro Generation, 25-ms-Wake-Loop, Tastenrouting (Ctrl+C geht an die Shell), `Esc` gibt
  den Fokus zurück, Session-Persistenz, Toolbar-Button, Palette-Befehl, DE-Shortcut.

Belegt durch `cargo test --workspace` plus echte ConPTY-Smoke-Tests (`cmd.exe`: Echo erreicht den
Screen, `exit` wird erkannt, Resize kommt an). **Nicht belegt:** der Klickpfad in der GUI — das
Panel wurde nie mit echten Klicks bedient.

Offene Fragen aus dem Bau, die vor Phase 3 zu klären sind:

- [x] Setzt `Screen::resize` den Inhalt fort oder leert es das Grid? Geklärt: der Inhalt bleibt,
      bottom-anchored, ohne Reflow (`resize_pulls_history_back_and_pushes_rows_out`).
- [ ] Blockiert `ClosePseudoConsole` den UI-Thread, wenn conhost noch eine volle Pipe hat?
      (`kill()` wartet begrenzt auf das Kind; im Zweifel auf einen Worker-Thread verschieben.)

## 1. Architekturregeln (gelten für alle Phasen)

1. `onyx-terminal` bleibt UI-frei; nur `onyx-ui-gpui` kennt GPUI.
2. Jedes `unsafe` bleibt in `onyx-windows`, mit `// SAFETY:`-Begründung.
3. Nie auf dem UI-Thread blockieren: Pipes, Prozess-Start, Resize laufen auf Workern; die UI
   liest Snapshots und wird über die Generation geweckt.
4. Ein Repaint pro Änderung, nicht pro Byte. Nach jeder Phase die Frame-Zeit messen.
5. `cargo fmt --check`, `cargo check`, `cargo clippy -D warnings`, `cargo test` grün, bevor eine
   Phase als erledigt gilt. Release-Startzeit und Binary-Größe gegen die Baseline halten
   (`< 300 ms`, `≈ 27,6 MiB`).

## 2. Phase 1 — Andocken und Ordner folgen (erledigt)

Ziel: Das Panel sitzt unten, links oder rechts und ist immer im Ordner, den man gerade ansieht.

- [x] **T1.1** `TerminalDock { Bottom, Left, Right }` in `onyx-config`, inkl. Breiten-Clamps
      (`DEFAULT/MIN/MAX_TERMINAL_WIDTH`) und Session-Feldern `terminal_dock`, `terminal_width`.
- [x] **T1.2** Vertikaler Splitter (`SplitterKind::TerminalSide`) mit Drag-Mathematik und
      Kollaps bei zu schmalem Fenster (Datei-Panes behalten `FILE_PANE_MIN_WIDTH`).
- [x] **T1.3** Render-Mount links/rechts im Workspace-Row, unten wie bisher; Breiten- statt
      Höhenbudget in `workspace_frame_layout`.
- [x] **T1.4** Umschaltbar: Palette-Befehle „Terminal: Dock Bottom/Left/Right", Knopf im
      Panel-Header, Persistenz über Neustart.
- [x] **T1.5** Shell folgt dem aktiven Ordner: `cd` nur wenn Panel nicht fokussiert und seit
      ≥ 700 ms kein Output (Heuristik), sonst gemerkt und später nachgezogen.
- [x] **T1.6** Header-Knopf „Shell hier neu starten" (Session verwerfen, im aktiven Ordner neu).
- [x] **T1.7** Setting `terminal_follow_folder` (Default an) in der Settings-Overlay.

**Akzeptanz:** Seitenwechsel ohne Layoutfehler in allen drei Positionen und in Dual-Pane mit
Vorschau links/rechts; Ordnerwechsel im Explorer ändert den Prompt innerhalb ~1 s; während
eines laufenden `cargo build` wird nichts in die Shell getippt.

**Offen aus Phase 1:** die Kollapsgrenze nutzt `FILE_PANE_MIN_WIDTH` ohne Dual-Pane-Faktor,
und ein ~240 px breites Seitenpanel schneidet die Pfad-Anzeige im Header ab, statt Knöpfe zu
droppen. Beides Komfort, nicht Benutzbarkeit — als T1.8/T1.9 vormerken.

## 3. Phase 2 — Eingabe korrekt machen (erledigt außer IME)

Ziel: Tippen verhält sich wie in Windows Terminal — auch auf deutscher Tastatur.

- [x] **T2.1** **AltGr-Fix** (`prefer_character_input` bzw. Ctrl+Alt-Sonderbehandlung):
      `@ € { } [ ] \ | ~` müssen Zeichen sein, keine Steuerzeichen. *Höchste Priorität, das ist
      ein Bug, den jeder deutsche Nutzer sofort trifft.*
- [x] **T2.2** Dead keys und Tastaturlayouts (US, DE, FR) als Testtabelle in
      `onyx-terminal::input` absichern.
- [ ] **T2.3** IME-Komposition (japanisch/chinesisch) — mindestens: Komposition nicht an die
      Shell schicken, sondern gesammelt beim Commit.
- [x] **T2.4** **Paste**: `Ctrl+V`/`Shift+Insert` aus der Zwischenablage, mit Bracketed Paste
      (`CSI 200~`/`201~`), wenn die Shell es per `?2004h` angefordert hat — sonst würde ein
      mehrzeiliger Paste Zeile für Zeile sofort ausgeführt.
- [x] **T2.5** **Copy/Selection**: Zellauswahl (Drag, Doppelklick = Wort, `Ctrl+A`),
      Kopieren in die Zwischenablage, „Kopieren" aus dem Kontextmenü. `Ctrl+C` bleibt SIGINT,
      `Ctrl+Shift+C` kopiert (Windows-Terminal-Konvention).
- [x] **T2.6** Kontextmenü im Panel: Copy, Paste, „Ordner hier öffnen", „Shell neu starten".

**Akzeptanz:** `@` und `€` landen als Zeichen; ein 3-Zeilen-Paste fragt nicht nach; markierter
Text landet in der Zwischenablage; `Ctrl+C` bricht weiterhin den laufenden Befehl ab.

**Offen aus Phase 2:** IME (T2.3) und das Sanitizing von `ESC[201~` in eingefügtem Text.

## 4. Phase 3 — Grid-Qualität (erledigt)

- [x] **T3.1** Wide-Chars/Emoji: Zellbreite aus der Schrift messen (`East Asian Width`),
      Fortsetzungszelle statt Verschiebung.
- [x] **T3.2** Reflow beim Resize (Zeilen umbrechen statt abschneiden), konsistent mit T1.2/T1.3.
- [x] **T3.3** Cursorformen aus `DECSCUSR` rendern (Block/Balken/Unterstrich, blinken optional).
- [x] **T3.4** Theme-Palette: ANSI 0–15 aus dem Onyx-Theme ableiten statt fester xterm-Farben;
      Lesbarkeit (Kontrast) für beide Themes prüfen.
- [x] **T3.5** Schriftgröße/Zoom (Ctrl+Plus/Minus im Panel), Schriftwahl aus den Settings,
      Ligaturen bewusst aus.

**Akzeptanz:** `ls` in einem Ordner mit Emoji-Dateinamen bleibt spaltentreu; Resize bricht um,
ohne Inhalt zu verlieren; Farben passen in Dark und Light.

**Offen aus Phase 3:** Die Zellbreite kommt ohne Shaping aus — die Box einer Wide-Zelle ist
spaltengenau, der Vorschub innerhalb eines Runs hängt an der Schrift (CJK fällt auf einen
Fallback zurück). Kombinierende Zeichen belegen eine eigene Zelle.

## 5. Phase 4 — Shell-Integration (erledigt, siehe Einschränkung)

Ersetzt die Heuristik aus T1.5 durch belastbare Signale.

- [x] **T4.1** Prompt-Hook beim Spawn injizieren (PowerShell: `-NoExit -Command` mit eigener
      `prompt`-Funktion, die `OSC 133;A` und `OSC 7;file://host/pfad` sendet; `cmd.exe`:
      `PROMPT`-Trick oder Follow für cmd deaktivieren und dokumentieren).
- [x] **T4.2** Parser: `OSC 7` → `Screen::set_reported_cwd`, `OSC 133` → Prompt-Zustand
      (idle/running), damit `cd` **nur an einem echten Prompt** geschrieben wird.
- [x] **T4.3** Header zeigt den vom Shell gemeldeten Ordner, nicht den gemerkten.
- [x] **T4.4** Optionaler Schalter „Ordner folgen" pro Panel, plus „einmalig hier öffnen".
- [x] **T4.5** Session-Wiederherstellung über App-Neustart: Ordner + Shell + Panel-Seite merken,
      Prozess frisch starten (die ConPTY überlebt das Fenster nicht).

**Akzeptanz:** Nach `cd ..` in der Shell zeigt der Explorer-Wechsel in den Ordner den korrekten
Prompt; ein laufendes `npm run dev` wird nie mit einem `cd` unterbrochen.

**Einschränkung:** Der PowerShell-Hook sendet `OSC 133;A` und `OSC 7`, aber kein `133;C` —
`PromptState::Running` entsteht also nie. Ein Prä-Exec-Hook (`PSConsoleHostReadLine`-Wrapper)
fehlt; die Ruhe-Heuristik bleibt deshalb der zweite Gate. `cmd.exe` hat gar keinen Hook.

## 6. Phase 5 — Komfort

- [ ] **T5.1** Tabs bzw. mehrere Sessions pro Panel mit Tab-Leiste und `Ctrl+Shift+T`/`Ctrl+Tab`.
- [ ] **T5.2** Suche im Scrollback (`Ctrl+F` im Panel, Treffer hervorheben, springen).
- [ ] **T5.3** Klickbare Pfade und URLs (`OSC 8` + Regex-Fallback), Öffnen über den Explorer
      bzw. den Standardbrowser.
- [ ] **T5.4** Glocke (`BEL`) als Taskleisten-Hinweis bei unfokussiertem Fenster.
- [ ] **T5.5** Drag & Drop von Dateien/Pfaden ins Panel (Pfad als Text einfügen, gequotet).
- [ ] **T5.6** Elevated Shell (Admin-PowerShell) über `ShellExecuteW` mit `runas`.
- [x] **T5.7** Mouse-Reporting (`?1000h`/`?1006h`), damit `vim`, `htop`, `less` bedienbar sind.
- [ ] **T5.8** Terminal-Splits (zwei Sessions nebeneinander) — optional, nur wenn T5.1 steht.

## 7. Phase 6 — Robustheit und Performance

- [ ] **T6.1** Frame-Zeit mit `cargo build`-Spam messen; Ziel: keine verlorenen Frames,
      Repaint-Kosten proportional zur Zellzahl, nicht zur Bytezahl.
- [ ] **T6.2** Große Pastes (10 MB) dürfen `write` nicht blockieren → Writer-Thread mit Queue.
- [ ] **T6.3** `ClosePseudoConsole` aus dem UI-Thread verbannen, falls T0-Messung es verlangt.
- [ ] **T6.4** Scrollback-Limit konfigurierbar, Speicher messen (Ziel: < 8 MB pro Session bei
      Standard-Limit).
- [ ] **T6.5** Exit-Pfade: Shell-Crash, sofortiger Exit, Fenster schließen mit laufendem Befehl,
      Absturz des Reader-Threads (Log + lesbare Meldung).
- [x] **T6.6** Benchmarks: Bytes → Screen (Parser-Durchsatz), Render-Zeit pro Frame für 200×50.

## 8. Phase 7 — Tests, Doku, Release

- [x] **T7.1** Eine dokumentierte Klick-Anleitung für die manuelle GUI-Prüfung
      (`docs/TERMINAL-MANUAL.md`), damit „nicht verifiziert" nicht dauerhaft offen bleibt.
- [ ] **T7.2** Unit-Tests ausbauen: Layout-Mathematik der drei Dock-Positionen, `cd`-Quoting,
      Auswahl-Logik, Bracketed-Paste-Erkennung.
- [x] **T7.3** `docs/ARCHITECTURE.md` um die Terminal-Schichten ergänzen.
- [x] **T7.4** `CHANGELOG.md` und `docs/NEXT-STEPS.md` fortschreiben.
- [x] **T7.5** ADR: „ConPTY statt externem Terminal" (warum `wt.exe` nicht einbettbar ist,
      warum handgeschriebener VT-Parser statt `alacritty_terminal`, Lizenzlage zu Zed).

## 9. Reihenfolge und Aufwand

| Phase | Inhalt | Aufwand |
|---|---|---|
| 1 | Dock-Seiten + Ordner folgen | erledigt |
| 2 | AltGr, Paste, Copy, Kontextmenü (IME offen) | erledigt |
| 3 | Wide-Chars, Reflow, Palette, Zoom | erledigt |
| 4 | Shell-Integration, Session-Restore | erledigt |
| 5 | Tabs, Suche, Links, Mouse, Elevated | 4–6 Tage |
| 6 | Robustheit, Performance, Benchmarks | 2 Tage |
| 7 | Tests, Doku, ADR | Doku/ADR erledigt |

**Empfehlung:** T2.1 (AltGr) sofort nach Phase 1 einziehen — es ist der einzige Fehler in dieser
Liste, der die Bedienung aktiv falsch macht. Danach strikt 1 → 2 → 3, weil Phase 3 (Zellbreiten)
die Grundlage für Auswahl in Phase 2 und Suche in Phase 5 ist.

## 10. Definition of Done für „Terminal v1"

- Tippen verhält sich auf DE/US identisch zu Windows Terminal, inkl. `@ € { } [ ] \ | ~`.
- Copy/Paste inkl. Bracketed Paste funktioniert in beide Richtungen.
- Panel sitzt unten, links oder rechts, übersteht Neustart, und der Prompt folgt dem Explorer.
- `ls` mit Emoji/CJK bleibt spaltentreu, Resize bricht um.
- Kein Frame-Drop bei 10 Sekunden `cargo build`-Ausgabe; Idle kostet nichts.
- Kein `unwrap`/`expect` in Nicht-Test-Code, `clippy -D warnings` grün, Startzeit und
  Binary-Größe innerhalb der Baseline.
