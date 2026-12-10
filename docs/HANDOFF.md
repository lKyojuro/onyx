# Onyx — Übergabe (Stand: nach Push, CI und Review-Resten)

Diese Datei existiert, damit ein neuer Chat ohne den alten Verlauf weiterarbeiten kann.
Sie beschreibt nur, was im Repo belegbar ist.

## Wo der Stand steht

- Branch `main`, Arbeitsbaum sauber (kein Force).
- Zwei Pushes in dieser Sitzung:
  - `27fe4a6..26c7536` — die 30 übernommenen Commits aus dem Fix-Plan, die CI nie gesehen hatte.
  - `26c7536..c60b158` — die vier Commits dieser Sitzung (siehe unten).
- **Zwei Fix-Commits liegen lokal und sind noch nicht gepusht** (`c60b158..HEAD`, Stand
  `efe501e`). Die CI hat sie nicht gesehen; sie ist weiterhin rot auf `c60b158`.
- Commits dieser Sitzung, chronologisch:
  - `d281656` — `all_entries` (und `secondary.all_entries`) ist `Arc<[FileEntry]>`; der Refresh-Job
    teilt die Liste, statt pro Burst jeden Eintrag zu klonen. Schreiber über `Arc::from`,
    Mutationen pro Treffer über `Arc::make_mut`.
  - `7b70087` — Archiv-, Remote- und Share-Listings bringen ihren `SortSpec` in den Task mit, der
    sie erzeugt; die Completion sortiert nicht mehr auf dem UI-Thread.
  - `3e17c64` — `group_indices`/`group_indices_at` in `onyx-core`: Gruppen als Positionen statt
    Eintragskopien, `group_entries_at` darauf neu aufgebaut. Die Pane ordnet ihre eigene Liste
    durch Verschieben um, der gruppierte Zeilenbau klont keinen Ordner mehr pro Frame. Neuer
    Vertragstest `index_groups_describe_the_same_sections_as_entry_groups`.
  - `c60b158` — Wartefrist des Watcher-Tests `incremental_indexer_detects_create_rename_delete_and_concurrent_queries`
    von 4 s auf 15 s (Details unter „CI").
- Die beiden Fix-Commits nach dem zweiten roten Lauf, noch ungepusht:
  - `c1a59bb` — `sync_notify_watcher` hängt den `notify`-Watcher nicht mehr ab, während der
    USN-Journal die Volume abdeckt. Beide Quellen füttern dieselbe `pending_paths`-Map, die
    zusammenfasst; der Journal bleibt Sicherheitsnetz. Hypothese dahinter: unter CI-Bedingungen
    hing der beobachtete Root nur am pollenden Journal. Zusammen mit dieser Änderung wurde diese
    Datei committet.
  - `efe501e` — `forward_notify_event` reicht ein pfadloses `need_rescan()`-Signal als
    `IndexerCommand::ReconcileWatchedRoots` an den Worker weiter, der die registrierten Roots
    abgleicht (vorher wurde ein Event ohne Pfade verworfen). Dazu der Regressionstest
    `pathless_notify_rescan_recovers_missed_rename` in `updater.rs`. Der ursprüngliche
    Rename-Test und seine 15-s-Frist blieben unverändert.
- Frühere Commits dieser Kette (`7ac57ea` … `18e84bc`) stehen in der Vorgängerfassung dieser Datei.

## CI

- `48437249271` (Push der 30 Commits) — **rot** an genau einer Stelle:
  `cargo test --workspace` scheiterte an
  `onyx-search::tests::incremental_indexer_detects_create_rename_delete_and_concurrent_queries`
  mit `IncrementalIndexer did not index sentinel file` (Panik in `crates/onyx-search/src/lib.rs:609`).
  Formatierung, Clippy und alle anderen Suiten waren grün; die ignorierten ConPTY-Schritte und der
  Release-Build wurden wegen des Fehlers gar nicht mehr gestartet.
- Erste Deutung (in `c60b158` umgesetzt): der Test pollte 4 s auf einen Sentinel, die 4 s hätten den
  Runner gemessen. **Diese Deutung ist widerlegt** — siehe den zweiten Lauf.
- `48441127240` (Push von `c60b158`) — **wieder rot an derselben Stelle, aber an einer anderen
  Zusicherung**: `IncrementalIndexer did not index renamed file` (Panik in `lib.rs:634`), nach dem
  vollen 15-Sekunden-Fenster (Suite 15,17 s, 29 passed / 1 failed). Formatierung und Clippy grün,
  ConPTY-Schritte, Release-Build und Smoke-Test wurden übersprungen. Hätte nur die Frist gefehlt,
  wäre dieselbe Zusicherung später erneut gescheitert; so erreicht der Test den Rename-Schritt und
  sieht dort dauerhaft keinen Treffer. Es geht also ein Rename-Event verloren — die Frist zu
  erhöhen ist keine Lösung.
- `main` (Stand `c60b158`) ist damit **rot**. Die beiden Fix-Commits darüber sind ungeprüft.
- Offen bleibt, ob einer der beiden Fixes den CI-Ausfall behebt. Die zwei roten Läufe scheiterten an
  unterschiedlichen Zusicherungen, ein zweiter, noch unbekannter Mechanismus ist nicht
  ausgeschlossen. Belegbar ist nur: ein Event ohne Pfade wurde verworfen (`efe501e`), und der
  `notify`-Watcher konnte durch den Journal ersetzt werden (`c1a59bb`).

## Verifikationsstand (lokal, nach dem letzten Commit)

- Grün auf `efe501e`: `cargo fmt --all -- --check`,
  `cargo clippy --workspace --all-targets -- -D warnings` und `cargo test --workspace` — alle Suiten
  0 fehlgeschlagen, `onyx-search` lib 31/31 inklusive des neuen Regressionstests. Zusätzlich waren
  `cargo test -p onyx-terminal -- --ignored` (4 Tests) und
  `cargo test -p onyx-windows -- --ignored` (1 Test) grün, also die 5 echten
  ConPTY-/Shell-Hook-Tests.
- Die beiden Fix-Commits sind **nicht** von der CI gesehen worden; dieser Stand ist rein lokal belegt.
- `cargo build --release` ist **am Linken gescheitert**: `error: failed to remove
  D:\Onyx\target\release\onyx.exe — Zugriff verweigert (os error 5)`, weil die laufende `onyx.exe`
  (PID 6300, `D:\Onyx\target\release\onyx.exe`) die Datei sperrt. Die App wurde nicht beendet. Statt
  dessen liegt eine aktuelle Debug-Binary: `target/debug/onyx.exe`, `--version` meldet `onyx 0.3.0`.
  `target/release/onyx.exe` ist damit **älter als der Stand dieses Commits**.
- **Nicht** verifiziert: jede GUI-Interaktion. Kein Klickpfad wurde von einem Menschen geprüft —
  weder Panel-Öffnen, Dock-Seiten, Drag-Auswahl, Esc in `vim`, noch der 240-px-Header. Prüfskript:
  `docs/TERMINAL-MANUAL.md` (Schritte A–AJ).

## Review-Reste: was erledigt ist und was nicht

Erledigt (in `d281656`, `7b70087`, `3e17c64`):

- Der letzte vollständige `Vec<FileEntry>`-Klon pro Refresh-Burst ist weg (`all_entries` als `Arc`).
  Der Kommentar an `start_view_refresh_job` sagt jetzt, was tatsächlich noch auf dem UI-Thread
  läuft: der Folder-Size-Snapshot.
- `sort_entries` läuft für Archiv, Remote und UNC-Shares im jeweiligen Worker. Die lokale
  Enumeration (`FsEngine::enumerate_dir`), der Flatten-Pfad und der Preflight sortieren schon im
  Worker; ihre Sortieraufrufe in den Completions sind entfallen.
- `group_entries` klont keine Einträge mehr für die beiden Aufrufer, die nur Kopfzeilen bzw. eine
  Umsortierung brauchen (Indizes statt Einträge).

Bewusst offen:

- `tags.rs` sortiert die Tag-Liste weiterhin in der Completion auf dem UI-Thread. Das war im
  Handoff nicht als Rest benannt, die Tag-Liste ist meist klein, und der Weg dorthin ist derselbe
  wie bei den drei erledigten Quellen.
- Preview-Cache: die Sekundenauflösung der mtime ist bereits an der Sache dokumentiert
  (`CachedCodePreview::matches_identity` und `cached_code_preview` in
  `crates/onyx-ui-gpui/src/components/preview_pane.rs`) — es wurde nichts geändert. Ein
  Revisionstoken wäre nicht billig: er müsste aus dem Watcher kommen, und `FileEntry.modified`
  trägt im ganzen Repo nur Sekunden.

## Was als Nächstes ansteht

0. **Zuerst den CI-Lauf des ausstehenden Push auswerten** (`push origin main` von `c60b158` auf
   `efe501e`). Rot an `onyx-search`: dann ist eine der beiden Hypothesen falsch, und der Rename-Pfad
   braucht eine dritte Untersuchung — `notify`-Events auf einem überlasteten Windows-Runner direkt
   mitschneiden (Pfad + `EventKind` + Flags), statt weiter zu raten. Grün: die Frist-Erhöhung aus
   `c60b158` auf 15 s wieder auf einen knappen Wert zurücknehmen, damit ein echter Hänger schnell
   auffällt.
1. **GUI-Durchlauf** nach `docs/TERMINAL-MANUAL.md`, Befunde als Commits/Issues festhalten.
2. Features aus `docs/TERMINAL-PLAN.md` Phase 5: Tabs (T5.1), Scrollback-Suche (T5.2), klickbare
   Pfade/URLs (T5.3), BEL-Hinweis (T5.4), Drag & Drop in das Panel (T5.5), Elevated Shell (T5.6),
   Splits (T5.8). Erledigt ist dort nur T5.7 (Mouse-Reporting). Das sind Features, keine Defekte.
3. Kleinere Ehrlichkeitspunkte: Badge-Tooltip ohne Session, Tooltip-Texte für `cmd.exe`,
   `docs/PERFORMANCE.md`-Zahlen stammen aus einem unruhigen Messlauf (sechs parallele Builds) —
   auf ruhiger Maschine neu messen.

## Wie man hier weiterarbeitet

- Bauen: `cargo build --release` (dauert wegen `lto = "fat"` ~10 min). Die laufende
  `onyx.exe` sperrt `target/release/onyx.exe`; vor dem Linken schließen.
- Gates wie in `AGENTS.md`; zusätzlich die ignorierten Tests:
  `cargo test -p onyx-terminal -- --ignored` und `cargo test -p onyx-windows -- --ignored`.
- Architektur des Terminals: `docs/ARCHITECTURE.md`, Entscheidung: `docs/decisions/0005-*.md`,
  manuelle Prüfung: `docs/TERMINAL-MANUAL.md`, Feature-Plan: `docs/TERMINAL-PLAN.md`,
  Defekt-Plan: `docs/FIX-PLAN.md`.
