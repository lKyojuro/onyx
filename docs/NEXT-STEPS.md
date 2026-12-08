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

## 2. Technische Konsolidierung (nach dem Dogfooding)

- [x] **`explorer/mod.rs` weiter modularisieren:** Von `12.971` auf `4.080` Zeilen reduziert und in 14 fokussierte Submodule (`operations`, `navigation`, `layout`, `settings`, `view_state`, `network`, `menus`, `dnd`, `preview`, `search`, `selection_ops`, `archives`, `recycle_bin`, `render`) aufgeteilt.
- [x] **Cold-Start & Binary-Größe zurück unter Zielwerte bringen:**
  - Cold-Start wieder unter `< 300 ms` gedrückt (`251,00 ms` Median bei `--new-window D:\Onyx`).
  - Release-Binary-Größe von `44,58 MB` auf `26,62 MB` reduziert (`opt-level = "s"` global + `opt-level = 3` für Core-/FS-/Search-/Operations-Crates) und Idle-`PrivateMemorySize64` auf `85,04 MB` gesenkt.
- [x] **Transfer-Engine Upgrade:** Pause/Resume für laufende Kopier-/Verschiebevorgänge, Transfer-Queue und optionale Byte-für-Byte-/Hash-Verifizierung.
- [ ] **Code-Signing & offizielles GitHub-Release:** Signierte MSI/MSIX-Installer und öffentliches Tag-Release (`git tag v0.3.0` / `v1.0.0`) veröffentlichen.
