use super::*;

impl OnyxExplorer {
    // ---- Selection & Activation ----

    pub fn select_entry_in(&mut self, pane: PaneId, idx: usize, cx: &mut Context<Self>) {
        if idx >= self.pane_entries(pane).len() {
            return;
        }
        self.set_single_selection(pane, idx);
        self.active_pane = pane;
        self.update_preview(cx);
        cx.notify();
    }

    /// Handles left mouse-down on a file row or grid card, supporting plain click,
    /// `Ctrl+Click` toggle, `Shift+Click` range selection, double-click activation,
    /// and internal drag start.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_entry_mouse_down(
        &mut self,
        pane: PaneId,
        idx: usize,
        ev: &MouseDownEvent,
        drag_path: PathBuf,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.inline_rename.is_some() {
            self.cancel_inline_rename(window, cx);
        }
        let len = self.pane_entries(pane).len();
        if idx >= len {
            return;
        }
        self.active_pane = pane;
        window.focus(self.pane_focus_handle(pane), cx);

        if ev.modifiers.shift {
            self.pane_selection_mut(pane)
                .select_range(idx, len, ev.modifiers.control);
            self.sync_pane_selected_index(pane);
            self.pending_collapse_click = None;
        } else if ev.modifiers.control {
            self.pane_selection_mut(pane).toggle(idx, len);
            self.sync_pane_selected_index(pane);
            self.pending_collapse_click = None;
        } else if self.pane_selection(pane).contains(idx)
            && self.pane_selection(pane).len() > 1
            && ev.click_count < 2
        {
            // Keep multi-selection intact while the user may be starting a multi-item drag;
            // if they release without dragging, `finish_drag` collapses to `idx`.
            self.pending_collapse_click = Some((pane, idx));
        } else {
            self.set_single_selection(pane, idx);
            self.pending_collapse_click = None;
        }

        self.update_preview(cx);

        if !ev.modifiers.shift && !ev.modifiers.control && ev.click_count < 2 {
            self.begin_drag(
                drag_path,
                is_dir,
                (f32::from(ev.position.x), f32::from(ev.position.y)),
                cx,
            );
        }
        if ev.click_count >= 2 {
            self.pending_collapse_click = None;
            self.activate_entry_in(pane, idx, window, cx);
        }
        cx.notify();
    }

    /// Selects every entry in the active pane (`Ctrl+A`).
    pub fn select_all_in_active_pane(&mut self, cx: &mut Context<Self>) {
        let pane = self.active_pane;
        let len = self.pane_entries(pane).len();
        self.pane_selection_mut(pane).select_all(len);
        self.sync_pane_selected_index(pane);
        self.update_preview(cx);
        cx.notify();
    }

    /// Returns the window-space bounding rectangle of `pane`'s scrollable file list area.
    #[must_use]
    pub fn pane_content_bounds(&self, pane: PaneId) -> Option<RectF32> {
        if self.pane_view_mode(pane) != ViewMode::Grid {
            let bounds = self.pane_list_scroll(pane).bounds();
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            if w > 0.0 && h > 0.0 {
                return Some(RectF32::from_origin_size(
                    f32::from(bounds.origin.x),
                    f32::from(bounds.origin.y),
                    w,
                    h,
                ));
            }
        }
        let (frame_pad_left, _, frame_pad_bottom, _) = self.workspace_frame_layout();
        let (pane_left, pane_w) = self.pane_horizontal_bounds(pane);
        let _ = frame_pad_left;
        // Top chrome: tab bar + nav bar + toolbar (~112px), dual-pane header (62px), bottom: status bar (30px).
        let top = 112.0 + if self.dual_pane { 62.0 } else { 0.0 };
        let bottom = (self.viewport_size.1 - 30.0 - frame_pad_bottom).max(top + 1.0);
        Some(RectF32 {
            left: pane_left,
            top,
            right: pane_left + pane_w.max(1.0),
            bottom,
        })
    }

    /// Starts a potential marquee (rubber-band) selection drag on the empty pane area.
    pub fn begin_marquee(
        &mut self,
        pane: PaneId,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.inline_rename.is_some() {
            self.cancel_inline_rename(window, cx);
        }
        self.set_active_pane(pane, window, cx);
        window.focus(self.pane_focus_handle(pane), cx);
        let additive = ev.modifiers.control;
        let base = if additive {
            self.pane_selection(pane).indices().clone()
        } else {
            BTreeSet::new()
        };
        if !additive {
            self.clear_pane_selection(pane);
            self.update_preview(cx);
        }
        let origin = (f32::from(ev.position.x), f32::from(ev.position.y));
        self.marquee = Some(MarqueeState::new(pane, origin, additive, base));
        cx.notify();
    }

    /// Updates an active marquee drag and refreshes the pane's selection live.
    pub fn update_marquee(&mut self, pointer: (f32, f32), cx: &mut Context<Self>) {
        let Some(marquee) = &mut self.marquee else {
            return;
        };
        if !marquee.update(pointer) {
            return;
        }
        let pane = marquee.pane;
        let rect = marquee.rect();
        let additive = marquee.additive;
        let base = marquee.base_selection.clone();

        let Some(bounds) = self.pane_content_bounds(pane) else {
            cx.notify();
            return;
        };
        let entry_count = self.pane_entries(pane).len();
        let pane_view = self.pane_view_mode(pane);
        let pane_grid = self.pane_grid_size(pane);
        let hits = if pane_view == ViewMode::Grid {
            let cols = file_pane::compute_grid_columns_for(bounds.width(), pane_grid);
            marquee_hit_test_grid(
                rect,
                bounds,
                0.0,
                cols,
                pane_grid.row_height(),
                10.0,
                8.0,
                entry_count,
            )
        } else {
            let scroll_offset = self.pane_list_offset(pane);
            marquee_hit_test_details(rect, bounds, scroll_offset, self.row_height(), entry_count)
        };
        self.pane_selection_mut(pane)
            .apply_marquee(hits, &base, additive);
        self.sync_pane_selected_index(pane);
        cx.notify();
    }

    /// Ends any active marquee drag.
    pub fn end_marquee(&mut self, cx: &mut Context<Self>) {
        if let Some(marquee) = self.marquee.take() {
            if marquee.active {
                self.update_preview(cx);
            }
            cx.notify();
        }
    }

    pub fn activate_entry(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_entry_in(self.active_pane, idx, window, cx);
    }

    pub fn activate_entry_in(
        &mut self,
        pane: PaneId,
        idx: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.pane_entries(pane).get(idx).cloned() else {
            return;
        };
        // Activating a recycled item (Enter / double-click) restores it to its original location.
        if self.pane_shows_recycle_bin(pane) {
            self.restore_recycle_item_at(idx, cx);
            return;
        }
        match classify_entry_activation(&entry) {
            ActivationTarget::Directory(path) => match pane {
                PaneId::Primary => self.load_directory(path, true, true, cx),
                PaneId::Secondary => self.load_secondary_directory(path, true, true, cx),
            },
            ActivationTarget::ArchiveMember(vpath) => {
                let runtime = Arc::clone(&self.runtime);
                let cancel = CancellationToken::new();
                let (tx, rx) = oneshot::channel::<OnyxResult<()>>();
                runtime.spawn(async move {
                    let temp_root = std::env::temp_dir().join("onyx-archive-preview");
                    let res = match extract_archive_member_to_temp(
                        vpath.archive_path,
                        vpath.inner_path,
                        temp_root,
                        64 * 1024 * 1024,
                        cancel,
                    )
                    .await
                    {
                        Ok(temp_path) => tokio::task::spawn_blocking(move || open_file(&temp_path))
                            .await
                            .map_err(|err| OnyxError::OperationFailed {
                                message: format!("Open archive member task failed: {err}"),
                            })
                            .and_then(|inner| inner),
                        Err(err) => Err(err),
                    };
                    let _ = tx.send(res);
                });
                cx.spawn(async move |this, cx| {
                    if let Ok(Err(err)) = rx.await {
                        let _ = this.update(cx, |explorer, cx| {
                            explorer.status_message = Some(err.to_string());
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
            ActivationTarget::RemoteFile(vpath) => {
                let creds = self.credentials_for_remote(&vpath);
                let runtime = Arc::clone(&self.runtime);
                let cancel = CancellationToken::new();
                let (tx, rx) = oneshot::channel::<OnyxResult<()>>();
                runtime.spawn(async move {
                    let res = match remote::download_remote_to_temp_async(vpath, creds, cancel)
                        .await
                    {
                        Ok(temp_path) => tokio::task::spawn_blocking(move || open_file(&temp_path))
                            .await
                            .map_err(|err| OnyxError::OperationFailed {
                                message: format!("Open remote file task failed: {err}"),
                            })
                            .and_then(|inner| inner),
                        Err(err) => Err(err),
                    };
                    let _ = tx.send(res);
                });
                cx.spawn(async move |this, cx| {
                    if let Ok(Err(err)) = rx.await {
                        let _ = this.update(cx, |explorer, cx| {
                            explorer.status_message = Some(err.to_string());
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
            ActivationTarget::LocalArchive(path) => {
                let root_vpath = ArchiveVirtualPath::root(path).to_path_buf();
                match pane {
                    PaneId::Primary => self.load_directory(root_vpath, true, true, cx),
                    PaneId::Secondary => self.load_secondary_directory(root_vpath, true, true, cx),
                }
            }
            ActivationTarget::LocalFile(path) => {
                self.runtime.spawn_blocking(move || {
                    let _ = open_file(&path);
                });
            }
        }
    }

    /// Opens a search hit: folders are entered, files reveal their parent
    /// folder with the hit selected.
    pub(super) fn reveal_entry(
        &mut self,
        entry: FileEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target_pane = if self.dual_pane {
            self.active_pane
        } else {
            PaneId::Primary
        };
        if entry.is_dir() {
            self.navigate_to(entry.path, cx);
        } else {
            let parent = entry
                .path
                .parent()
                .map_or_else(|| entry.path.clone(), Path::to_path_buf);
            match target_pane {
                PaneId::Primary => {
                    self.pending_selection = Some(entry.path.clone());
                    if same_path(&parent, self.pane_path(PaneId::Primary))
                        && !self.is_loading
                        && self.list_mode == ListMode::Browse
                    {
                        self.apply_pending_selection(cx);
                        cx.notify();
                    } else {
                        self.navigate_to(parent, cx);
                    }
                }
                PaneId::Secondary => {
                    self.secondary.pending_selection = Some(entry.path.clone());
                    if same_path(&parent, self.pane_path(PaneId::Secondary))
                        && !self.secondary.is_loading
                    {
                        self.apply_secondary_pending_selection(cx);
                        cx.notify();
                    } else {
                        self.navigate_to(parent, cx);
                    }
                }
            }
        }
        window.focus(&self.focus_handle, cx);
    }

    /// Selects and reveals the hit the palette asked for once `entries` holds it.
    pub(super) fn apply_pending_selection(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.pending_selection.clone() else {
            return;
        };
        let Some(index) = self
            .entries
            .iter()
            .position(|entry| same_path(&entry.path, &path))
        else {
            return;
        };
        self.pending_selection = None;
        self.set_single_selection(PaneId::Primary, index);
        if let Some(tab) = self.tabs.active_tab_mut() {
            tab.selected_paths = vec![path];
        }
        if self.view_mode != ViewMode::Grid {
            self.reveal_list_row(PaneId::Primary, index, cx);
        }
        self.update_preview(cx);
    }

    /// Selects and reveals the carried-over secondary selection once entries load.
    pub(super) fn apply_secondary_pending_selection(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.secondary.pending_selection.clone() else {
            return;
        };
        let Some(index) = self
            .secondary
            .entries
            .iter()
            .position(|entry| same_path(&entry.path, &path))
        else {
            return;
        };
        self.secondary.pending_selection = None;
        self.set_single_selection(PaneId::Secondary, index);
        if self.pane_view_mode(PaneId::Secondary) != ViewMode::Grid {
            self.reveal_list_row(PaneId::Secondary, index, cx);
        }
        self.update_preview(cx);
    }

    pub(super) fn move_selection(&mut self, offset: isize, cx: &mut Context<Self>) {
        let pane = self.active_pane;
        let count = self.pane_entries(pane).len();
        if count == 0 {
            return;
        }
        let next = match self.pane_selected_index(pane) {
            Some(idx) => idx.saturating_add_signed(offset).min(count - 1),
            None => {
                if offset < 0 {
                    count - 1
                } else {
                    0
                }
            }
        };
        self.set_single_selection(pane, next);
        if self.pane_view_mode(pane) != ViewMode::Grid {
            self.reveal_list_row(pane, next, cx);
        }
        self.update_preview(cx);
        cx.notify();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ActivationTarget {
    Directory(PathBuf),
    ArchiveMember(ArchiveVirtualPath),
    RemoteFile(RemoteVirtualPath),
    LocalArchive(PathBuf),
    LocalFile(PathBuf),
}

pub(super) fn classify_entry_activation(entry: &FileEntry) -> ActivationTarget {
    if entry.is_dir() {
        ActivationTarget::Directory(entry.path.clone())
    } else if let Some(vpath) = ArchiveVirtualPath::parse(&entry.path) {
        ActivationTarget::ArchiveMember(vpath)
    } else if let Some(vpath) = RemoteVirtualPath::parse(&entry.path) {
        ActivationTarget::RemoteFile(vpath)
    } else if entry_is_archive(entry) {
        ActivationTarget::LocalArchive(entry.path.clone())
    } else {
        ActivationTarget::LocalFile(entry.path.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_file(path: PathBuf, ext: &str) -> FileEntry {
        let name = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        FileEntry {
            path,
            name,
            extension: Some(ext.to_string()),
            kind: FileKind::File,
            size: 128,
            modified: None,
            created: None,
            attributes: FileAttributes::default(),
            is_symlink: false,
            symlink_target: None,
            type_label: "Archive".to_string(),
        }
    }

    #[allow(clippy::expect_used)]
    #[test]
    fn activation_routes_remote_and_nested_archives_before_local_archive_browse() {
        let remote_zip = RemoteVirtualPath::new(
            onyx_core::RemoteProtocol::Sftp,
            Some("deploy".to_string()),
            "example.com",
            None,
            "/backups/site.zip",
        )
        .expect("valid remote zip");
        let remote_entry = test_file(remote_zip.to_path_buf(), "zip");
        assert_eq!(
            classify_entry_activation(&remote_entry),
            ActivationTarget::RemoteFile(remote_zip)
        );

        let nested_vpath =
            ArchiveVirtualPath::new(PathBuf::from(r"C:\Outer.zip"), "inner/payload.7z");
        let nested_entry = test_file(nested_vpath.to_path_buf(), "7z");
        assert_eq!(
            classify_entry_activation(&nested_entry),
            ActivationTarget::ArchiveMember(nested_vpath)
        );

        let local_zip = test_file(PathBuf::from(r"C:\Local\bundle.zip"), "zip");
        assert_eq!(
            classify_entry_activation(&local_zip),
            ActivationTarget::LocalArchive(PathBuf::from(r"C:\Local\bundle.zip"))
        );
    }
}
