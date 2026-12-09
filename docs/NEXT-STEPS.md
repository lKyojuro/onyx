# Onyx — Nächste Schritte (Stand v0.3.0)

Onyx läuft seit dem GPUI-Umstieg ([ADR 0004](decisions/0004-gpui-main-ui.md)) vollständig über `crates/onyx-ui-gpui` (`onyx.exe`, DirectX 11 / DirectWrite). Die bisherigen Meilensteine stehen in der [Roadmap](ROADMAP.md) und im [Changelog](../CHANGELOG.md), die Messwerte in [PERFORMANCE.md](PERFORMANCE.md).

## 1. Alltags-Verifikation (`v0.3.0` Dogfooding)

Vor weiteren Features oder größeren Umbauten im echten Windows-Alltag prüfen:

- [ ] **Start & Fenster:** `onyx.exe` per Doppelklick sowie im `--background`-Tray-Modus testen (App-Name, Icon in Titelleiste/Taskleiste, Warm-Reopen via Named Pipe).
- [ ] **Themes & Layout:** Dunkles/helles Theme, Custom-`.toml`-Themes, Density-Modi (`Compact`/`Cozy`/`Comfortable`), schmales Fenster, vertikaler & horizontaler Dual-Pane-Split sowie Vorschau links/rechts prüfen.
- [ ] **Drag & Drop & Shell-Integration:** Externes Drag-out (mit Drag-Image) in Explorer/Desktop/Mail, Drop von außen ins Fenster, natives Kontextmenü, `Win+E`-Intercept inkl. Rollback.
- [ ] **Archive & Remote:** Virtuelles Browsen, Vorschau und Copy-out bei `.zip`, `.tar.gz`, `.7z`, `.rar` sowie `ftp://`, `sftp://` und SMB/UNC gegen echte Ziele testen.
- [ ] **Suche & Skalierung:** FTS5 + NTFS-USN-Index und Scroll-/Suchverhalten bei großen Verzeichnissen (50k+ Dateien) prüfen.
- [ ] **Barrierefreiheit & Tastatur:** Kompletter Tastaturdurchlauf (inkl. Custom-Keybindings, Fokusfallen in Modals) und Narrator-Prüfung.
- [ ] **Papierkorb:** Auflistung, Wiederherstellen und Leeren mit echtem Inhalt prüfen.
- [ ] **Eingebettetes Terminal — Andocken:** Panel über Toolbar-Knopf, `Ctrl+Shift+´` und den Palette-Befehl öffnen/schließen, unten/links/rechts andocken (Header-Knopf und die drei `Terminal: Dock …`-Befehle), beide Dock-Arten am Splitter ziehen, `Esc` löscht zuerst eine Auswahl und gibt erst dann die Tastatur an die Dateiliste zurück, und beim Wiederöffnen bleibt dieselbe Shell-Session samt Scrollback stehen. Klickpfad: [TERMINAL-MANUAL.md](TERMINAL-MANUAL.md).
- [ ] **Eingebettetes Terminal — Eingabe & Ordner folgen:** Tippen, `Ctrl+C` als Abbruch, `Tab`/`Ctrl+W` gehen an die Shell statt an die Oberfläche, Scrollback mit `Latest`-Chip (Rad nach unten geht zur neuesten Zeile); Ordnerwechsel bei `terminal_follow_folder` an und aus, bei fokussiertem Panel und während eines laufenden `cargo build` — dort ist in PowerShell wie in `cmd.exe` zu erwarten, dass das `cd` erst nach der Ruhephase kommt (der Prompt-Marker allein gibt die Zeile nicht frei), und in keinem Fall mitten in der Ausgabe des laufenden Befehls.
- [ ] **Eingebettetes Terminal — Shell-Integration & Maus:** In PowerShell ein `cd ..` tippen und danach im Explorer in den Zielordner wechseln (Kopfzeile zeigt den Ordner der Shell), dasselbe mit `cmd.exe` (Kopfzeile bleibt beim zuletzt gesetzten Ordner, Folgen läuft über das getippte `cd`); in `vim` (`:set mouse=a`) bzw. `htop` klicken, ziehen und radeln (das Programm reagiert), dasselbe mit gehaltener `Shift` (lokale Auswahl bzw. lokaler Scrollback). Klickpfad: [TERMINAL-MANUAL.md](TERMINAL-MANUAL.md), Abschnitte 6 und 12.
- [ ] **Eingebettetes Terminal — Clipboard & Tastaturlayout:** Mehrzeiliges Paste (`Ctrl+V`, `Ctrl+Shift+V`, `Shift+Insert`) inkl. Bracketed Paste, Auswahl per Ziehen/Doppelklick/Dreifachklick/`Ctrl+A`, Kopieren mit `Ctrl+Shift+C` (ohne `Shift` bleibt `Ctrl+C` Abbruch), Rechtsklick-Menü (Copy, Paste, „Open this folder in the explorer", „Restart shell here", Clear) und die AltGr-Zeichen `@ € { } [ ] \ | ~` auf deutscher Tastatur prüfen.
- [ ] **Eingebettetes Terminal — Seiten-/Größen-Persistenz:** Seite, Höhe bzw. Breite und Sichtbarkeit nach einem echten App-Neustart prüfen (`Ctrl+Q`, neu starten), inklusive geschlossenem Panel, das geschlossen bleiben muss.
- [ ] **Eingebettetes Terminal — Breite, Reflow & Zoom:** Ordner mit CJK-/Emoji-Namen (`ls`/`dir` bleibt spaltentreu, breite Glyphen werden nie halb gezeichnet), Panel schmaler/breiter ziehen (Zeilen brechen um statt abgeschnitten zu werden), `Ctrl+=`/`Ctrl+-`/`Ctrl+0` bei fokussiertem Panel (nur die Terminal-Schrift ändert sich, das Datei-Grid nicht) sowie die Einträge „Terminal font" und „Terminal text size" unter Einstellungen → System. Klickpfad: [TERMINAL-MANUAL.md](TERMINAL-MANUAL.md), Abschnitt 11.
- [ ] **Eingebettetes Terminal — Messwerte gegenprüfen:** `cargo bench -p onyx-terminal --bench terminal_benchmarks` auf einer ruhigen Maschine laufen lassen und die Mediane aus [PERFORMANCE.md](PERFORMANCE.md) bestätigen (die dortigen Zahlen entstanden unter sechs parallelen Builds, ±20 % ist Rauschen).
- [ ] **Eingebettetes Terminal — offene Lücken bestätigen:** Auswahl überlebt kein Scrollen, kein Pre-Exec-Marker (laufender Befehl sieht wie ein Prompt aus), IME-Komposition, keine Scrollback-Suche, keine klickbaren Pfade/URLs, keine Tabs, Kombinationszeichen/ZWJ-Sequenzen — jeweils kurz gegenprüfen und im Manual als bekannte Lücke notieren.

## 2. Technische Konsolidierung (nach dem Dogfooding)

- [x] **`explorer/mod.rs` weiter modularisieren:** Von `12.971` auf `4.386` Zeilen reduziert (`wc -l crates/onyx-ui-gpui/src/explorer/mod.rs`) und in 20 fokussierte Submodule aufgeteilt, in dieser Reihenfolge in `mod.rs` deklariert: `archives`, `batch_rename`, `dnd`, `folder_sizes`, `keybindings`, `layout`, `menus`, `navigation`, `network`, `operations`, `preview`, `recycle_bin`, `remote`, `render`, `search`, `selection_ops`, `settings`, `tags`, `terminal`, `view_state`.
- [x] **Cold-Start & Binary-Größe zurück unter Zielwerte bringen:**
  - Cold-Start wieder unter `< 300 ms` gedrückt (`251,00 ms` Median bei `--new-window D:\Onyx`).
  - Release-Binary-Größe von `44,58 MB` auf `26,62 MB` reduziert (`opt-level = "s"` global + `opt-level = 3` für Core-/FS-/Search-/Operations-Crates) und Idle-`PrivateMemorySize64` auf `85,04 MB` gesenkt.
- [x] **Transfer-Engine Upgrade:** Pause/Resume für laufende Kopier-/Verschiebevorgänge, Transfer-Queue und optionale Byte-für-Byte-/Hash-Verifizierung.
- [ ] **Code-Signing & offizielles GitHub-Release:** Signierte MSI/MSIX-Installer und öffentliches Tag-Release (`git tag v0.3.0` / `v1.0.0`) veröffentlichen.
