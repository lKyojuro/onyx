# Onyx — Übergabe (Stand: nach dem Fix-Plan)

Diese Datei existiert, damit ein neuer Chat ohne den alten Verlauf weiterarbeiten kann.
Sie beschreibt nur, was im Repo belegbar ist.

## Wo der Stand steht

- Branch `main`, Arbeitsbaum sauber. Letzte Commits (chronologisch):
  - `7ac57ea` — Fix-Plan aus dem Review (`docs/FIX-PLAN.md`), nur verifizierte Befunde
  - `2c92cd2` — Welle 1: Paste-Injection, OSC-7-Politik, Scrollregion, Alt-Screen-Modi,
    Writer-Thread, Shell-Reaping, Teardown, Doku/CI
  - `b770ac4` — Welle 2: Esc/Ctrl+C/Ctrl+A wie Windows Terminal, Auswahl + Cursor sichtbar,
    Header bei 240 px, Clear-Gate, kein `is_dir()` pro Frame
  - `73f8970` — Welle 3: Filter/Sortierung aus dem UI-Thread (Tastenpfad),
    Preview-Cache ohne Volltextvergleich, Pending-cd sichtbar
  - `18e84bc` — F7 fertig: alle 13 verbliebenen Refresh-Aufrufe asynchron
- **Alles committet, nichts gepusht.** `git rev-list --count origin/main..HEAD` steht bei 29.
  CI hat keinen dieser Commits gesehen, auch nicht die neuen `--ignored`-Schritte in
  `.github/workflows/ci.yml`.

## Verifikationsstand (ehrlich)

- Grün: `cargo fmt --all -- --check`, `cargo check --workspace`,
  `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`
  (23 Suiten, ~770 Tests), `cargo test -p onyx-terminal -- --ignored` und
  `-p onyx-windows -- --ignored` (5 echte ConPTY-/Shell-Hook-Tests).
- **Nicht** verifiziert: jede GUI-Interaktion. Kein Klickpfad wurde von einem Menschen
  geprüft — weder Panel-Öffnen, Dock-Seiten, Drag-Auswahl, Esc in `vim`, noch der
  240-px-Header. Prüfskript: `docs/TERMINAL-MANUAL.md` (Schritte A–AJ).

## Was als Nächstes ansteht

1. **Push** (`git push`) — braucht die Freigabe des Nutzers; danach läuft CI zum ersten Mal
   über diese Commits und über die ignorierten ConPTY-Tests.
2. **GUI-Durchlauf** nach `docs/TERMINAL-MANUAL.md`, Befunde als Issues/Commits festhalten.
3. Offene Punkte aus `docs/FIX-PLAN.md`, die bewusst nicht angefasst wurden:
   - `docs/TERMINAL-PLAN.md` Phase 5: Scrollback-Suche, Tabs, Links (OSC 8), IME,
     Elevated Shell. Das sind Features, keine Defekte.
   - Reste aus den Agentenberichten: der letzte `Vec<FileEntry>`-Klon pro Refresh-Burst
     (`all_entries` als `Arc`), Preview-Cache unterscheidet nur auf Sekunden,
     `group_entries` klont jeden Eintrag, `sort_entries` läuft bei nicht-vorsortierten
     Quellen (Archiv/Remote/UNC) noch auf dem UI-Thread.
4. Kleinere Ehrlichkeitspunkte: Badge-Tooltip ohne Session, Tooltip-Texte für
   `cmd.exe`, `docs/PERFORMANCE.md`-Zahlen stammen aus einem unruhigen Messlauf
   (sechs parallele Builds) — auf ruhiger Maschine neu messen.

## Wie man hier weiterarbeitet

- Bauen: `cargo build --release` (dauert wegen `lto = "fat"` ~10 min). Die laufende
  `onyx.exe` sperrt `target/release/onyx.exe`; vor dem Linken schließen.
- Gates wie in `AGENTS.md`; zusätzlich die ignorierten Tests:
  `cargo test -p onyx-terminal -- --ignored`.
- Architektur des Terminals: `docs/ARCHITECTURE.md`, Entscheidung: `docs/decisions/0005-*.md`,
  manuelle Prüfung: `docs/TERMINAL-MANUAL.md`, Feature-Plan: `docs/TERMINAL-PLAN.md`,
  Defekt-Plan: `docs/FIX-PLAN.md`.
