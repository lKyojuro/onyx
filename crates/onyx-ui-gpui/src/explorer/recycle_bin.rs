use super::*;

impl OnyxExplorer {
    // ---- Windows Recycle Bin (Shell namespace folder) ----

    /// Shell namespace path of the Recycle Bin.
    ///
    /// The bin has no filesystem path of its own, so the tab carries this identifier
    /// and [`Self::pane_location_label`] shows the plain name for it.
    #[must_use]
    pub fn recycle_bin_path() -> PathBuf {
        PathBuf::from(r"::{645FF040-5081-101B-9F08-00AA002F954E}")
    }

    /// Whether `path` is the Recycle Bin's Shell namespace path.
    #[must_use]
    pub(super) fn is_recycle_bin_path(path: &Path) -> bool {
        is_shell_recycle_bin_path(path) || same_path(path, &Self::recycle_bin_path())
    }

    /// Whether the primary pane — the only pane that can show it — lists the Recycle Bin.
    #[must_use]
    pub fn is_recycle_bin_mode(&self) -> bool {
        self.list_mode == ListMode::RecycleBin
    }

    /// Whether `pane` currently lists the Recycle Bin.
    #[must_use]
    pub fn pane_shows_recycle_bin(&self, pane: PaneId) -> bool {
        self.is_recycle_bin_mode() && pane == PaneId::Primary
    }

    /// Location label of one pane, used by the breadcrumbs, the pane header and the
    /// status bar; the Recycle Bin shows its name instead of the namespace path.
    #[must_use]
    pub fn pane_location_label(&self, pane: PaneId) -> String {
        if self.pane_shows_recycle_bin(pane) {
            "Recycle Bin".to_string()
        } else if pane == PaneId::Primary
            && let ListMode::Tagged(tag) = self.list_mode
        {
            format!("Tag: {}", tag.label())
        } else {
            normalize_display_path(self.pane_path(pane))
        }
    }

    /// Selected Recycle Bin item, when one is selected in Recycle Bin mode.
    #[must_use]
    pub fn selected_recycle_item(&self) -> Option<&RecycleBinItem> {
        if !self.pane_shows_recycle_bin(self.active_pane) {
            return None;
        }
        let entry = self.selected_entry()?;
        self.recycle_items
            .iter()
            .find(|item| item.shell_path == entry.path)
    }

    /// Original location of the selected Recycle Bin item, when one is selected.
    #[must_use]
    pub fn selected_recycle_original(&self) -> Option<&Path> {
        self.selected_recycle_item()?.original_path.as_deref()
    }

    /// Whether the currently selected Recycle Bin item can be restored.
    #[must_use]
    pub fn can_restore_selection(&self) -> bool {
        self.active_operation.is_none()
            && self
                .selected_recycle_item()
                .is_some_and(can_restore_recycle_item)
    }

    /// Whether the Recycle Bin currently has items that can be emptied.
    #[must_use]
    pub fn can_empty_recycle_bin(&self) -> bool {
        self.is_recycle_bin_mode()
            && !self.recycle_items.is_empty()
            && self.active_operation.is_none()
    }

    /// Re-extracts the empty/full Windows Recycle Bin stock icons on a blocking worker
    /// when not already cached from disk, without blocking the UI thread.
    pub(super) fn refresh_recycle_bin_icons(&mut self, cx: &mut Context<Self>) {
        let recycle_work: Vec<(String, PathBuf, bool)> = [":empty", ":full"]
            .iter()
            .filter_map(|state| {
                let key = format!("{RECYCLE_BIN_ICON_PREFIX}{state}");
                if self.icons.needs_fetch(&key) {
                    self.icons.mark_pending(key.clone());
                    Some((key, PathBuf::new(), true))
                } else {
                    None
                }
            })
            .collect();
        if !recycle_work.is_empty() {
            self.spawn_icon_batch(recycle_work, cx);
        }
    }

    /// Restores the currently selected Recycle Bin item back to its original location.
    pub fn restore_selected_recycle_item(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected_recycle_item().cloned() else {
            return;
        };
        self.restore_recycle_item(item, cx);
    }

    /// Restores the Recycle Bin item at visible row `idx` back to its original location.
    pub fn restore_recycle_item_at(&mut self, idx: usize, cx: &mut Context<Self>) {
        if !self.is_recycle_bin_mode() {
            return;
        }
        let Some(entry) = self.entries.get(idx) else {
            return;
        };
        let Some(item) = self
            .recycle_items
            .iter()
            .find(|item| item.shell_path == entry.path)
            .cloned()
        else {
            return;
        };
        self.restore_recycle_item(item, cx);
    }

    pub(super) fn restore_recycle_item(&mut self, item: RecycleBinItem, cx: &mut Context<Self>) {
        if !can_restore_recycle_item(&item) {
            self.status_message = Some(format!(
                "Cannot restore \"{}\": original location is unknown.",
                item.name
            ));
            cx.notify();
            return;
        }
        self.start_operation(FileOperation::RestoreRecycleItems(vec![item]), cx);
    }

    /// Opens the explicit danger confirmation modal before emptying the Recycle Bin.
    pub fn prompt_empty_recycle_bin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_recycle_bin_mode() {
            return;
        }
        if self.recycle_items.is_empty() {
            self.status_message = Some("Recycle Bin is already empty.".to_string());
            cx.notify();
            return;
        }
        let message = empty_recycle_bin_prompt_message(self.recycle_items.len());
        self.open_prompt(
            PromptKind::EmptyRecycleBin,
            "Empty Recycle Bin?",
            &message,
            "",
            "Empty Recycle Bin",
            window,
            cx,
        );
    }

    /// Opens the Windows Recycle Bin in the primary pane.
    pub fn open_recycle_bin(&mut self, cx: &mut Context<Self>) {
        self.active_pane = PaneId::Primary;
        let record_history = !self.is_recycle_bin_mode();
        self.load_recycle_bin(record_history, cx);
    }

    /// Fills the primary pane with the Recycle Bin listing.
    ///
    /// The Shell enumeration runs on the blocking pool; its result is dropped when the
    /// pane moved on, so a fast navigation never shows a stale bin.
    pub(super) fn load_recycle_bin(&mut self, record_history: bool, cx: &mut Context<Self>) {
        if !self.is_recycle_bin_mode() {
            self.context_menu = None;
            self.reset_list_scroll(PaneId::Primary);
        }
        self.address_editing = false;
        self.address_suggestions.clear();
        self.suggestion_index = None;

        self.cancel_token.cancel();
        self.folder_size_cancel.cancel();
        self.thumbnail_cancel.cancel();
        self.cancel_all_tree_loads(PaneId::Primary);
        self.tree_state
            .set_root(Self::recycle_bin_path(), Vec::new());
        self.tree_rows.clear();
        let cancel = CancellationToken::new();
        self.cancel_token = cancel.clone();
        self.folder_size_cancel = cancel.child_token();
        self.thumbnail_cancel = cancel.child_token();
        self.active_folder_size_tasks = 0;
        if self.thumbnails.len() > 256 {
            self.thumbnails.clear();
        }

        self.generation = self.generation.next();
        let generation = self.generation;

        let path = Self::recycle_bin_path();
        if let Some(tab) = self.tabs.active_tab_mut() {
            let navigated = !same_path(&tab.path, &path);
            tab.navigate(path.clone(), record_history);
            if navigated {
                self.sync_terminal_cwd(PaneId::Primary, &path, cx);
            }
        }
        self.apply_resolved_view_for(PaneId::Primary, &Self::recycle_bin_path());
        // The bin is a list source of its own: neither a search result nor the browse
        // list of a folder on disk.
        self.cancel_list_search();
        self.list_mode = ListMode::RecycleBin;
        self.search_hits.clear();
        self.recycle_items.clear();
        self.all_entries = Arc::default();
        self.entries.clear();
        self.clear_pane_selection(PaneId::Primary);
        self.inline_rename = None;
        self.error_message = None;
        self.is_loading = true;
        self.git_status = None;
        // Shell namespace items are not watched; the previous folder keeps its watcher
        // and its events no longer match the open location.
        self.watched_path = None;
        cx.notify();

        let (tx, rx) = oneshot::channel();
        self.runtime.spawn_blocking(move || {
            let _ = tx.send(enumerate_recycle_bin());
        });

        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                explorer.finish_recycle_load(generation, result, cx);
            });
        })
        .detach();
    }

    /// Applies the enumeration of `generation`; superseded results are dropped.
    pub(super) fn finish_recycle_load(
        &mut self,
        generation: GenerationId,
        result: OnyxResult<Vec<RecycleBinItem>>,
        cx: &mut Context<Self>,
    ) {
        if self.generation != generation || !self.is_recycle_bin_mode() {
            return;
        }
        self.is_loading = false;
        match result {
            Ok(items) => {
                self.recycle_items = items;
                self.recycle_bin_has_items = !self.recycle_items.is_empty();
                self.all_entries = self
                    .recycle_items
                    .iter()
                    .map(recycle_bin_row)
                    .collect::<Vec<_>>()
                    .into();
                self.error_message = None;
                // The rows are built on a worker; the Shell's own row icons, the first-row
                // selection and the preview follow once they are installed.
                self.request_view_refresh_now_with(
                    view_state::ViewRefreshFollow::recycle_bin(),
                    cx,
                );
            }
            Err(err) => {
                self.recycle_items.clear();
                self.all_entries = Arc::default();
                self.entries.clear();
                self.clear_pane_selection(PaneId::Primary);
                self.error_message = Some(err.to_string());
            }
        }
        cx.notify();
    }

    /// Refuses a filesystem action while the Recycle Bin is on screen.
    ///
    /// Recycled items have no live path to act on, so the refusal explains itself in
    /// the status bar instead of failing deep inside an operation.
    pub(super) fn refuse_in_recycle_bin(&mut self, action: &str, cx: &mut Context<Self>) -> bool {
        if !self.pane_shows_recycle_bin(self.active_pane) {
            return false;
        }
        self.status_message = Some(format!("{action} is not available in the Recycle Bin yet."));
        cx.notify();
        true
    }

    pub(super) fn is_virtual_archive_pane(&self, pane: PaneId) -> bool {
        ArchiveVirtualPath::parse(self.pane_path(pane)).is_some()
    }

    pub(super) fn refuse_in_virtual_archive(
        &mut self,
        action: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_virtual_archive_pane(self.active_pane) {
            return false;
        }
        self.status_message = Some(format!(
            "{action} is read-only inside archives — copy items out to modify them."
        ));
        cx.notify();
        true
    }

    pub(super) fn cache_archive_listing(
        &mut self,
        archive_path: PathBuf,
        len: u64,
        mtime: u64,
        entries: Vec<ArchiveEntry>,
    ) {
        if self.archive_listing_cache.len() >= 8
            && !self.archive_listing_cache.contains_key(&archive_path)
            && let Some(evict_key) = self.archive_listing_cache.keys().next().cloned()
        {
            self.archive_listing_cache.remove(&evict_key);
        }
        self.archive_listing_cache
            .insert(archive_path, (len, mtime, entries));
    }
}
