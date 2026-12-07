use super::*;

impl OnyxExplorer {
    // ---- Archive browser & ZIP actions (Stage 3B) ----

    /// Opens the archive browser for `path` and lists its entries asynchronously.
    #[allow(dead_code)]
    pub fn open_archive_browser(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.archive_cancel.cancel();
        let cancel = CancellationToken::new();
        self.archive_cancel = cancel.clone();
        self.archive_generation = self.archive_generation.next();
        let generation = self.archive_generation;

        self.command_palette = None;
        self.settings_open = false;
        self.quick_look_open = false;
        self.context_menu = None;
        self.prompt_state = None;
        self.drag = None;
        self.archive = Some(ArchiveViewState::new(path.clone()));
        a11y::open_modal(self, ModalSurface::Archive, 1, window, cx);
        cx.notify();

        let password = self.archive_passwords.get(&path).cloned();
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();
        runtime.spawn(async move {
            let result = list_archive_entries_with_password(path, password, cancel).await;
            let _ = tx.send(result);
        });

        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                if explorer.archive_generation != generation {
                    return;
                }
                match result {
                    Ok(entries) => {
                        if let Some(archive) = &mut explorer.archive {
                            archive.apply_entries(entries);
                        }
                    }
                    Err(OnyxError::Cancelled) => return,
                    Err(err) => {
                        if let Some(archive) = &mut explorer.archive {
                            archive.apply_error(err.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn close_archive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.archive.take().is_some() {
            self.archive_cancel.cancel();
            a11y::close_modal(self, ModalSurface::Archive, window, cx);
            cx.notify();
        }
    }

    #[must_use]
    pub fn archive_is_open(&self) -> bool {
        self.archive.is_some()
    }

    /// Extracts the open archive into its own folder.
    pub fn extract_archive_here(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.archive.as_ref() else {
            return;
        };
        let archive_path = state.path.clone();
        let Some(parent) = archive_path.parent().map(Path::to_path_buf) else {
            return;
        };
        self.archive = None;
        self.archive_cancel.cancel();
        let password = self.archive_passwords.get(&archive_path).cloned();
        self.start_operation(
            FileOperation::ExtractArchive {
                archive_path,
                dest_dir: parent,
                password,
            },
            cx,
        );
    }

    /// Extracts the open archive into `<parent>/<stem>`.
    pub fn extract_archive_to_folder(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.archive.as_ref() else {
            return;
        };
        let archive_path = state.path.clone();
        let dest_dir = extract_folder_for(&archive_path);
        self.archive = None;
        self.archive_cancel.cancel();
        let password = self.archive_passwords.get(&archive_path).cloned();
        self.start_operation(
            FileOperation::ExtractArchive {
                archive_path,
                dest_dir,
                password,
            },
            cx,
        );
    }

    /// Compresses the selected item(s) into a ZIP next to them.
    pub fn compress_selection_to_zip(&mut self, cx: &mut Context<Self>) {
        self.compress_selection_with_ext("zip", cx);
    }

    /// Compresses the selected item(s) into a 7z archive next to them.
    pub fn compress_selection_to_7z(&mut self, cx: &mut Context<Self>) {
        self.compress_selection_with_ext("7z", cx);
    }

    pub(super) fn compress_selection_with_ext(
        &mut self,
        format_ext: &'static str,
        cx: &mut Context<Self>,
    ) {
        if self.refuse_in_remote("Compressing items", cx) {
            return;
        }
        let selected = self.selected_entries();
        if selected.is_empty() {
            self.status_message = Some("Select a file or folder to compress.".to_string());
            cx.notify();
            return;
        }
        if selected.len() == 1 && entry_is_archive(selected[0]) {
            self.status_message = Some("Archives cannot be compressed again.".to_string());
            cx.notify();
            return;
        }
        let sources: Vec<PathBuf> = selected
            .into_iter()
            .map(|entry| entry.path.clone())
            .collect();
        let current_dir = self.active_directory();
        self.start_operation(
            FileOperation::CreateArchive {
                sources,
                current_dir,
                format_ext,
            },
            cx,
        );
    }

    /// Extracts the selected archive into the active directory.
    pub fn extract_selected_archive(&mut self, cx: &mut Context<Self>) {
        if self.refuse_in_remote("Extracting archives", cx) {
            return;
        }
        let Some(entry) = self.selected_entry() else {
            return;
        };
        if !entry_is_archive(entry) {
            self.status_message =
                Some("Select a .zip, .tar.gz, .tgz or .7z archive first.".to_string());
            cx.notify();
            return;
        }
        let archive_path = entry.path.clone();
        let dest_dir = self.active_directory();
        let password = self.archive_passwords.get(&archive_path).cloned();
        self.start_operation(
            FileOperation::ExtractArchive {
                archive_path,
                dest_dir,
                password,
            },
            cx,
        );
    }

    #[must_use]
    pub fn selection_is_archive(&self) -> bool {
        self.selected_entry().is_some_and(entry_is_archive)
    }

    /// Resets the workspace layout to the defaults (`reset-layout`), mirroring
    /// Slint's `Controller::reset_layout`.
    pub fn reset_layout(&mut self, cx: &mut Context<Self>) {
        self.sidebar_visible = true;
        self.preview_visible = true;
        self.sidebar_width = onyx_config::DEFAULT_SIDEBAR_WIDTH;
        self.preview_width = None;
        self.preview_side = PreviewSide::Right;
        self.pane_split_ratio = onyx_config::DEFAULT_PANE_SPLIT_RATIO;
        self.split_orientation = SplitOrientation::Vertical;
        self.default_columns = ColumnConfig::default();
        if !self.pane_has_folder_override(PaneId::Primary) {
            self.columns = ColumnConfig::default();
        }
        if !self.pane_has_folder_override(PaneId::Secondary) {
            self.secondary.columns = ColumnConfig::default();
        }
        self.collapsed_sidebar_groups.clear();
        // A layout the user picked explicitly wins over a session that is still
        // being restored by the bootstrap task.
        self.layout_touched = true;
        self.persist_session();
        cx.notify();
    }

    pub fn set_split_orientation(&mut self, orientation: SplitOrientation, cx: &mut Context<Self>) {
        let was_off = !self.dual_pane;
        if !self.dual_pane {
            self.toggle_dual_pane(cx);
        }
        if self.split_orientation == orientation && !was_off {
            return;
        }
        self.split_orientation = orientation;
        self.layout_touched = true;
        self.persist_session();
        self.status_message = Some(format!("Split layout: {}", orientation.label()));
        cx.notify();
    }

    pub fn toggle_split_orientation(&mut self, cx: &mut Context<Self>) {
        let next = self.split_orientation.toggled();
        self.set_split_orientation(next, cx);
    }

    pub fn apply_builtin_layout_preset(&mut self, preset: &str, cx: &mut Context<Self>) {
        match preset {
            "focus" => {
                if self.dual_pane {
                    self.toggle_dual_pane(cx);
                }
                self.sidebar_visible = false;
                self.preview_visible = false;
                self.status_message = Some("Layout preset: Focus".to_string());
            }
            "dual-vertical" => {
                self.split_orientation = SplitOrientation::Vertical;
                if !self.dual_pane {
                    self.toggle_dual_pane(cx);
                }
                self.preview_visible = false;
                self.status_message = Some("Layout preset: Dual Vertical".to_string());
            }
            "dual-horizontal" => {
                self.split_orientation = SplitOrientation::Horizontal;
                if !self.dual_pane {
                    self.toggle_dual_pane(cx);
                }
                self.preview_visible = false;
                self.status_message = Some("Layout preset: Dual Horizontal".to_string());
            }
            "inspector" => {
                if self.dual_pane {
                    self.toggle_dual_pane(cx);
                }
                self.sidebar_visible = true;
                self.preview_visible = true;
                self.preview_side = PreviewSide::Right;
                self.status_message = Some("Layout preset: Inspector".to_string());
            }
            _ => return,
        }
        self.layout_touched = true;
        self.persist_session();
        cx.notify();
    }

    pub fn save_current_layout_preset(&mut self, cx: &mut Context<Self>) {
        if self.config.workspace_presets.len() >= 6 {
            self.config.workspace_presets.remove(0);
        }
        let next_num = self.config.workspace_presets.len() + 1;
        let primary_path = self.current_path().to_path_buf();
        let secondary_path = self.dual_pane.then(|| self.secondary.path.clone());
        let name = if let Some(sec) = &secondary_path {
            let left = preset_path_label(&primary_path);
            let right = preset_path_label(sec);
            if left.is_empty() || right.is_empty() {
                format!("Layout {next_num}")
            } else {
                format!("{left} ⇄ {right}")
            }
        } else {
            format!("Layout {next_num}")
        };
        self.config.workspace_presets.push(WorkspacePreset {
            name: name.clone(),
            dual_pane: self.dual_pane,
            split_orientation: self.split_orientation,
            split_ratio: self.pane_split_ratio,
            sidebar_visible: self.sidebar_visible,
            preview_visible: self.preview_visible,
            preview_side: self.preview_side,
            primary_path: Some(primary_path),
            secondary_path,
        });
        self.persist_config();
        self.status_message = Some(format!("Saved workspace preset: {name}"));
        cx.notify();
    }

    pub fn apply_saved_layout_preset(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(preset) = self.config.workspace_presets.get(index).cloned() else {
            return;
        };
        if self.dual_pane != preset.dual_pane {
            self.toggle_dual_pane(cx);
        }
        self.split_orientation = preset.split_orientation;
        self.pane_split_ratio = onyx_config::clamp_pane_split_ratio(preset.split_ratio);
        self.sidebar_visible = preset.sidebar_visible;
        self.preview_visible = preset.preview_visible;
        self.preview_side = preset.preview_side;
        if let Some(primary) = preset.primary_path {
            self.load_directory(primary, true, true, cx);
        }
        if self.dual_pane
            && let Some(secondary) = preset.secondary_path
        {
            self.load_secondary_directory(secondary, true, true, cx);
        }
        self.layout_touched = true;
        self.persist_session();
        self.status_message = Some(format!("Applied preset: {}", preset.name));
        cx.notify();
    }

    pub fn delete_saved_layout_preset(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.config.workspace_presets.len() {
            let removed = self.config.workspace_presets.remove(index);
            self.persist_config();
            self.status_message = Some(format!("Removed preset: {}", removed.name));
            cx.notify();
        }
    }
    pub fn extract_selection_to_folder(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        if !entry_is_archive(entry) {
            self.status_message =
                Some("Select a .zip, .tar.gz, .tgz, .7z, .rar or .iso archive first.".to_string());
            cx.notify();
            return;
        }
        let archive_path = entry.path.clone();
        let dest_dir = extract_folder_for(&archive_path);
        let password = self.archive_passwords.get(&archive_path).cloned();
        self.start_operation(
            FileOperation::ExtractArchive {
                archive_path,
                dest_dir,
                password,
            },
            cx,
        );
    }

    /// Opens the selected archive seamlessly as a virtual folder in the active pane.
    pub fn browse_selected_archive(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.refuse_in_remote("Browsing archives in place", cx) {
            return;
        }
        let Some(entry) = self.selected_entry() else {
            return;
        };
        if !entry_is_archive(entry) {
            self.status_message =
                Some("Select a .zip, .tar.gz, .tgz, .7z, .rar or .iso archive first.".to_string());
            cx.notify();
            return;
        }
        let vroot = ArchiveVirtualPath::root(entry.path.clone()).to_path_buf();
        match self.active_pane {
            PaneId::Primary => self.load_directory(vroot, true, true, cx),
            PaneId::Secondary => self.load_secondary_directory(vroot, true, true, cx),
        }
    }
}

fn preset_path_label(path: &Path) -> String {
    if let Some(remote) = RemoteVirtualPath::parse(path) {
        return remote.host;
    }
    let normalized = normalize_display_path(path);
    let trimmed = normalized.trim_end_matches(['\\', '/']);
    Path::new(trimmed)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .map_or_else(|| trimmed.to_string(), str::to_string)
}
