# Onyx — Nächste Schritte (Stand v0.2.0)

Onyx läuft seit dem GPUI-Umstieg ([ADR 0004](decisions/0004-gpui-main-ui.md)) vollständig über `crates/onyx-ui-gpui` (`onyx.exe`, DirectX 11 / DirectWrite). Die bisherigen Meilensteine stehen in der [Roadmap](ROADMAP.md) und im [Changelog](../CHANGELOG.md), die Messwerte in [PERFORMANCE.md](PERFORMANCE.md).

## 1. Alltags-Verifikation (`v0.2.0` Dogfooding)

Vor weiteren Features oder größeren Umbauten im echten Windows-Alltag prüfen:

- [ ] **Start & Fenster:** `onyx.exe` per Doppelklick sowie im `--background`-Tray-Modus testen (App-Name, Icon in Titelleiste/Taskleiste, Warm-Reopen via Named Pipe).
- [ ] **Themes & Layout:** Dunkles/helles Theme, Custom-`.toml`-Themes, Density-Modi (`Compact`/`Cozy`/`Comfortable`), schmales Fenster, vertikaler & horizontaler Dual-Pane-Split sowie Vorschau links/rechts prüfen.
- [ ] **Drag & Drop & Shell-Integration:** Externes Drag-out (mit Drag-Image) in Explorer/Desktop/Mail, Drop von außen ins Fenster, natives Kontextmenü, `Win+E`-Intercept inkl. Rollback.
- [ ] **Archive & Remote:** Virtuelles Browsen, Vorschau und Copy-out bei `.zip`, `.tar.gz`, `.7z`, `.rar` sowie `ftp://`, `sftp://` und SMB/UNC gegen echte Ziele testen.
- [ ] **Suche & Skalierung:** FTS5 + NTFS-USN-Index und Scroll-/Suchverhalten bei großen Verzeichnissen (50k+ Dateien) prüfen.
- [ ] **Barrierefreiheit & Tastatur:** Kompletter Tastaturdurchlauf (inkl. Custom-Keybindings, Fokusfallen in Modals) und Narrator-Prüfung.
- [ ] **Papierkorb:** Auflistung, Wiederherstellen und Leeren mit echtem Inhalt prüfen.

## 2. Technische Konsolidierung (nach dem Dogfooding)

- [ ] **`explorer/mod.rs` weiter modularisieren:** [crates/onyx-ui-gpui/src/explorer/mod.rs](../crates/onyx-ui-gpui/src/explorer/mod.rs) (~11,9k Zeilen) schrittweise in fokussierte Module aufteilen (z. B. Navigation/Tabs, Search/Filter, Selection/File-Actions, Archives, Render/Layout).
- [ ] **Cold-Start & Binary-Größe zurück unter Zielwerte bringen:**
  - Cold-Start wieder unter `< 300 ms` drücken (Stand `v0.2.0`: `~346 ms`).
  - Release-Binary-Größe (`~28 MB`) und Idle-`PrivateMemorySize64` (`~100 MB`) analysieren und ggf. entschlacken.
- [ ] **Code-Signing & offizielles GitHub-Release:** Signierte MSI/MSIX-Installer und öffentliches Tag-Release (`git tag v0.2.0`) veröffentlichen.
