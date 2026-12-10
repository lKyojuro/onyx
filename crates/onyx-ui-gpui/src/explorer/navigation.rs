use super::*;

impl OnyxExplorer {
    // ---- Tab operations ----

    pub fn new_tab(&mut self, cx: &mut Context<Self>) {
        let path = self.current_path().to_path_buf();
        self.tabs.new_tab(path.clone());
        if let Some(tab) = self.tabs.active_tab() {
            self.ui_anim.start_tab_open(tab.id);
        }
        self.sort_spec = self
            .tabs
            .active_tab()
            .map_or_else(SortSpec::default, |t| t.sort);
        self.load_directory(path, false, true, cx);
    }

    pub fn switch_tab(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        let Some(index) = self.tabs.tabs().iter().position(|t| t.id == tab_id) else {
            return;
        };
        if index == self.tabs.active_index() {
            return;
        }
        if self.tabs.switch_tab(index)
            && let Some(tab) = self.tabs.active_tab().cloned()
        {
            self.sort_spec = tab.sort;
            self.address_editing = false;
            self.load_directory(tab.path, false, true, cx);
        }
    }

    pub fn close_tab(&mut self, tab_id: Option<u64>, cx: &mut Context<Self>) {
        let index = match tab_id {
            Some(id) => self.tabs.tabs().iter().position(|t| t.id == id),
            None => Some(self.tabs.active_index()),
        };
        let Some(index) = index else {
            return;
        };
        let closing_info = self.tabs.tabs().get(index).map(|t| (t.id, t.title.clone()));
        let closing_active = index == self.tabs.active_index();
        let prev_active = self.tabs.active_tab().map(|t| t.id);
        if !self.tabs.close_tab(index) {
            return;
        }
        if let Some((closing_id, title)) = closing_info {
            self.detach_terminal_tab((PaneId::Primary, closing_id));
            let label = if title.is_empty() {
                "Tab".to_string()
            } else {
                title
            };
            self.ui_anim
                .start_tab_close(closing_id, index, label, closing_active);
        }
        if prev_active != self.tabs.active_tab().map(|t| t.id)
            && let Some(tab) = self.tabs.active_tab().cloned()
        {
            self.sort_spec = tab.sort;
            self.load_directory(tab.path, false, true, cx);
        } else {
            cx.notify();
        }
    }

    pub fn reorder_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if self.tabs.reorder_tab(from, to) {
            cx.notify();
        }
    }

    pub fn reorder_pane_tab(
        &mut self,
        pane: PaneId,
        from: usize,
        to: usize,
        cx: &mut Context<Self>,
    ) {
        let reordered = match pane {
            PaneId::Primary => self.tabs.reorder_tab(from, to),
            PaneId::Secondary => self.secondary.tabs.reorder_tab(from, to),
        };
        if reordered {
            cx.notify();
        }
    }

    pub fn switch_pane_tab(&mut self, pane: PaneId, tab_id: u64, cx: &mut Context<Self>) {
        self.active_pane = pane;
        match pane {
            PaneId::Primary => {
                let Some(index) = self.tabs.tabs().iter().position(|t| t.id == tab_id) else {
                    cx.notify();
                    return;
                };
                if index == self.tabs.active_index() {
                    self.update_preview(cx);
                    cx.notify();
                    return;
                }
                if self.tabs.switch_tab(index)
                    && let Some(tab) = self.tabs.active_tab().cloned()
                {
                    self.sort_spec = tab.sort;
                    self.address_editing = false;
                    self.load_directory(tab.path, false, true, cx);
                }
            }
            PaneId::Secondary => {
                let Some(index) = self
                    .secondary
                    .tabs
                    .tabs()
                    .iter()
                    .position(|t| t.id == tab_id)
                else {
                    cx.notify();
                    return;
                };
                if index == self.secondary.tabs.active_index() {
                    self.update_preview(cx);
                    cx.notify();
                    return;
                }
                let current_hist = self.secondary.history.clone();
                let current_sort = self.secondary.sort_spec;
                if let Some(prev) = self.secondary.tabs.active_tab_mut() {
                    prev.history = current_hist;
                    prev.sort = current_sort;
                }
                if self.secondary.tabs.switch_tab(index)
                    && let Some(tab) = self.secondary.tabs.active_tab().cloned()
                {
                    self.secondary.history = tab.history;
                    self.secondary.sort_spec = tab.sort;
                    self.address_editing = false;
                    self.load_secondary_directory(tab.path, false, true, cx);
                }
            }
        }
    }

    pub fn new_pane_tab(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        self.active_pane = pane;
        match pane {
            PaneId::Primary => self.new_tab(cx),
            PaneId::Secondary => {
                let current_hist = self.secondary.history.clone();
                let current_sort = self.secondary.sort_spec;
                if let Some(prev) = self.secondary.tabs.active_tab_mut() {
                    prev.history = current_hist;
                    prev.sort = current_sort;
                }
                let path = self.secondary.path.clone();
                self.secondary.tabs.new_tab(path.clone());
                self.secondary.history = NavHistory::with_initial(path.clone());
                self.load_secondary_directory(path, false, true, cx);
            }
        }
    }

    pub fn close_pane_tab(&mut self, pane: PaneId, tab_id: u64, cx: &mut Context<Self>) {
        match pane {
            PaneId::Primary => self.close_tab(Some(tab_id), cx),
            PaneId::Secondary => {
                if self.secondary.tabs.tabs().len() <= 1 {
                    self.toggle_dual_pane(cx);
                    return;
                }
                let Some(index) = self
                    .secondary
                    .tabs
                    .tabs()
                    .iter()
                    .position(|t| t.id == tab_id)
                else {
                    return;
                };
                let prev_active = self.secondary.tabs.active_tab().map(|t| t.id);
                if !self.secondary.tabs.close_tab(index) {
                    return;
                }
                self.detach_terminal_tab((PaneId::Secondary, tab_id));
                if prev_active != self.secondary.tabs.active_tab().map(|t| t.id)
                    && let Some(tab) = self.secondary.tabs.active_tab().cloned()
                {
                    self.secondary.history = tab.history;
                    self.secondary.sort_spec = tab.sort;
                    self.load_secondary_directory(tab.path, false, true, cx);
                } else {
                    cx.notify();
                }
            }
        }
    }

    /// Moves a specific tab from `from_pane` directly into `to_pane` (used by cross-pane drag-drop).
    pub fn move_tab_to_pane(
        &mut self,
        from_pane: PaneId,
        tab_id: u64,
        to_pane: PaneId,
        cx: &mut Context<Self>,
    ) {
        if !self.dual_pane || from_pane == to_pane {
            return;
        }
        if self.pane_tabs(from_pane).len() <= 1 {
            self.swap_panes(cx);
            self.active_pane = to_pane;
            cx.notify();
            return;
        }

        // Persist live history/sort back onto the currently active tabs first.
        if let Some(tab) = self.tabs.active_tab_mut() {
            tab.sort = self.sort_spec;
        }
        let sec_hist = self.secondary.history.clone();
        let sec_sort = self.secondary.sort_spec;
        if let Some(tab) = self.secondary.tabs.active_tab_mut() {
            tab.history = sec_hist;
            tab.sort = sec_sort;
        }

        let moved_tab = self
            .pane_tabs(from_pane)
            .iter()
            .find(|t| t.id == tab_id)
            .cloned();
        let Some(moved) = moved_tab else {
            return;
        };
        if to_pane == PaneId::Secondary && Self::is_recycle_bin_path(&moved.path) {
            self.status_message =
                Some("Recycle Bin is only supported in the primary pane.".to_string());
            cx.notify();
            return;
        }

        // Remove from source pane.
        let src_active_before = match from_pane {
            PaneId::Primary => self.tabs.active_tab().map(|t| t.id),
            PaneId::Secondary => self.secondary.tabs.active_tab().map(|t| t.id),
        };
        let src_index = self
            .pane_tabs(from_pane)
            .iter()
            .position(|t| t.id == tab_id);
        let Some(idx) = src_index else {
            return;
        };
        match from_pane {
            PaneId::Primary => {
                if !self.tabs.close_tab(idx) {
                    return;
                }
                if src_active_before == Some(tab_id)
                    && let Some(new_active) = self.tabs.active_tab().cloned()
                {
                    self.sort_spec = new_active.sort;
                    self.load_directory(new_active.path, false, true, cx);
                }
            }
            PaneId::Secondary => {
                if !self.secondary.tabs.close_tab(idx) {
                    return;
                }
                if src_active_before == Some(tab_id)
                    && let Some(new_active) = self.secondary.tabs.active_tab().cloned()
                {
                    self.secondary.history = new_active.history;
                    self.secondary.sort_spec = new_active.sort;
                    self.load_secondary_directory(new_active.path, false, true, cx);
                }
            }
        }

        // Open and activate in destination pane.
        self.active_pane = to_pane;
        match to_pane {
            PaneId::Primary => {
                self.tabs.new_tab(moved.path.clone());
                if let Some(dest) = self.tabs.active_tab_mut() {
                    dest.history = moved.history;
                    dest.sort = moved.sort;
                }
                self.sort_spec = moved.sort;
                self.load_directory(moved.path, false, true, cx);
            }
            PaneId::Secondary => {
                self.secondary.tabs.new_tab(moved.path.clone());
                if let Some(dest) = self.secondary.tabs.active_tab_mut() {
                    dest.history = moved.history.clone();
                    dest.sort = moved.sort;
                }
                self.secondary.history = moved.history;
                self.secondary.sort_spec = moved.sort;
                self.load_secondary_directory(moved.path, false, true, cx);
            }
        }
        if self.terminal_tab == Some((from_pane, tab_id)) {
            self.terminal_tab = self.terminal_tab_in_pane(to_pane);
        }
        self.persist_session();
        cx.notify();
    }

    /// Moves a tab between Primary and Secondary panes in Dual-Pane mode,
    /// preserving path, `NavHistory`, `SortSpec`, and selection.
    ///
    /// - `tab_id = Some(id)` moves that specific primary tab to the secondary pane.
    /// - `tab_id = None` moves whichever pane is currently `self.active_pane`.
    /// - No-ops gracefully when Dual-Pane mode is off.
    pub fn move_tab_to_other_pane(&mut self, tab_id: Option<u64>, cx: &mut Context<Self>) {
        if !self.dual_pane {
            return;
        }
        let primary_tab_index = match tab_id {
            Some(id) => {
                let Some(idx) = self.tabs.tabs().iter().position(|t| t.id == id) else {
                    return;
                };
                Some(idx)
            }
            None => None,
        };
        let moving_primary_recycle = match primary_tab_index {
            Some(idx) => self
                .tabs
                .tabs()
                .get(idx)
                .is_some_and(|t| Self::is_recycle_bin_path(&t.path)),
            None => {
                self.active_pane == PaneId::Primary
                    && Self::is_recycle_bin_path(self.current_path())
            }
        };
        if moving_primary_recycle {
            self.status_message =
                Some("Recycle Bin is only supported in the primary pane.".to_string());
            cx.notify();
            return;
        }

        let primary_selected = self
            .selected_index
            .and_then(|idx| self.entries.get(idx))
            .map(|entry| entry.path.clone())
            .or_else(|| self.pending_selection.clone());
        if let Some(tab) = self.tabs.active_tab_mut() {
            tab.sort = self.sort_spec;
            tab.selected_paths = primary_selected.into_iter().collect();
        }

        let secondary_selected = self
            .secondary
            .selected_index
            .and_then(|idx| self.secondary.entries.get(idx))
            .map(|entry| entry.path.clone())
            .or_else(|| self.secondary.pending_selection.clone());
        let mut secondary_tab = TabState::new(0, self.secondary.path.clone());
        secondary_tab.history = self.secondary.history.clone();
        secondary_tab.sort = self.secondary.sort_spec;
        secondary_tab.selected_paths = secondary_selected.into_iter().collect();

        let primary_source = primary_tab_index
            .or_else(|| (self.active_pane == PaneId::Primary).then(|| self.tabs.active_index()))
            .and_then(|index| self.tabs.tabs().get(index))
            .map(|tab| (PaneId::Primary, tab.id));
        let secondary_source = self.terminal_tab_in_pane(PaneId::Secondary);
        let swaps_tabs = primary_source.is_some() && self.tabs.tabs().len() == 1;
        if !transfer_tab_between_panes(
            &mut self.tabs,
            &mut secondary_tab,
            &mut self.active_pane,
            primary_tab_index,
        ) {
            return;
        }

        if self.terminal_tab.is_some() {
            if self.terminal_tab == primary_source {
                self.terminal_tab = secondary_source;
            } else if self.terminal_tab == secondary_source {
                if swaps_tabs || primary_source.is_none() {
                    self.terminal_tab = self.terminal_tab_in_pane(PaneId::Primary);
                } else if let Some(tab) = secondary_source {
                    self.detach_terminal_tab(tab);
                }
            }
        }

        let secondary_path = secondary_tab.path.clone();
        let secondary_sel = secondary_tab.selected_paths.first().cloned();
        self.secondary.path = secondary_path.clone();
        self.secondary.history = secondary_tab.history.clone();
        self.secondary.sort_spec = secondary_tab.sort;
        self.secondary.pending_selection = secondary_sel;
        if let Some(tab) = self.secondary.tabs.active_tab_mut() {
            tab.path = secondary_path.clone();
            tab.title = onyx_core::navigation::derive_tab_title(&secondary_path);
            tab.history = secondary_tab.history;
            tab.sort = secondary_tab.sort;
        }

        let primary_tab = self.tabs.active_tab().cloned();
        let (primary_path, primary_sel) = if let Some(tab) = primary_tab {
            self.sort_spec = tab.sort;
            (tab.path, tab.selected_paths.first().cloned())
        } else {
            (self.home_path.clone(), None)
        };
        self.pending_selection = primary_sel.clone();
        self.address_editing = false;
        self.load_directory(primary_path, false, true, cx);
        if let Some(sel) = primary_sel
            && let Some(tab) = self.tabs.active_tab_mut()
        {
            tab.selected_paths = vec![sel];
        }
        self.load_secondary_directory(secondary_path, false, true, cx);
        self.persist_session();
        cx.notify();
    }

    // ---- Navigation & Directory Loading ----

    pub fn navigate_to(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let target_pane = if self.dual_pane {
            self.active_pane
        } else {
            PaneId::Primary
        };
        if same_path(&path, self.pane_path(target_pane)) && !self.pane_is_loading(target_pane) {
            return;
        }
        self.address_editing = false;
        self.address_suggestions.clear();
        match target_pane {
            PaneId::Primary => self.load_directory(path, true, true, cx),
            PaneId::Secondary => self.load_secondary_directory(path, true, true, cx),
        }
    }

    pub fn navigate_pane(&mut self, pane: PaneId, path: PathBuf, cx: &mut Context<Self>) {
        let pane_changed = self.active_pane != pane;
        self.active_pane = pane;
        self.address_editing = false;
        self.address_suggestions.clear();
        if same_path(&path, self.pane_path(pane)) && !self.pane_is_loading(pane) {
            if pane_changed {
                self.update_preview(cx);
                cx.notify();
            }
            return;
        }
        match pane {
            PaneId::Primary => self.load_directory(path, true, true, cx),
            PaneId::Secondary => self.load_secondary_directory(path, true, true, cx),
        }
    }

    pub fn go_back_pane(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        self.active_pane = pane;
        self.go_back(cx);
    }

    pub fn go_forward_pane(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        self.active_pane = pane;
        self.go_forward(cx);
    }

    pub fn go_up_pane(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        self.active_pane = pane;
        self.go_up(cx);
    }

    pub fn go_back(&mut self, cx: &mut Context<Self>) {
        match self.active_pane {
            PaneId::Primary => {
                let target = self
                    .tabs
                    .active_tab_mut()
                    .and_then(|tab| tab.history.go_back().cloned());
                if let Some(target) = target {
                    self.load_directory(target, false, true, cx);
                }
            }
            PaneId::Secondary => {
                if let Some(target) = self.secondary.history.go_back().cloned() {
                    self.load_secondary_directory(target, false, true, cx);
                }
            }
        }
    }

    pub fn go_forward(&mut self, cx: &mut Context<Self>) {
        match self.active_pane {
            PaneId::Primary => {
                let target = self
                    .tabs
                    .active_tab_mut()
                    .and_then(|tab| tab.history.go_forward().cloned());
                if let Some(target) = target {
                    self.load_directory(target, false, true, cx);
                }
            }
            PaneId::Secondary => {
                if let Some(target) = self.secondary.history.go_forward().cloned() {
                    self.load_secondary_directory(target, false, true, cx);
                }
            }
        }
    }

    pub fn go_up(&mut self, cx: &mut Context<Self>) {
        let Some(parent) = parent_path_for(self.pane_path(self.active_pane)) else {
            return;
        };
        match self.active_pane {
            PaneId::Primary => self.load_directory(parent, true, true, cx),
            PaneId::Secondary => self.load_secondary_directory(parent, true, true, cx),
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        match self.active_pane {
            PaneId::Primary => {
                let path = self.current_path().to_path_buf();
                self.invalidate_path_caches(&path);
                self.load_directory(path, false, false, cx);
            }
            PaneId::Secondary => {
                let path = self.secondary.path.clone();
                self.invalidate_path_caches(&path);
                self.load_secondary_directory(path, false, false, cx);
            }
        }
    }

    pub(super) fn invalidate_path_caches(&mut self, path: &Path) {
        self.directories.invalidate(path);
        self.folder_sizes.invalidate_prefix(path);
        self.folder_sizes.invalidate_ancestors(path);
        if let Some(store) = self.folder_size_store.clone() {
            let path_for_db = path.to_path_buf();
            self.runtime.spawn_blocking(move || {
                let _ = store.invalidate_with_ancestors(&path_for_db);
            });
        }
    }

    pub(super) fn load_directory(
        &mut self,
        path: PathBuf,
        record_history: bool,
        use_cache: bool,
        cx: &mut Context<Self>,
    ) {
        // The Recycle Bin is a Shell namespace folder without a filesystem path, so
        // its tab path is routed to the Shell enumeration instead of `onyx-fs`.
        if Self::is_recycle_bin_path(&path) {
            self.load_recycle_bin(record_history, cx);
            return;
        }
        let same_root = same_path(&path, self.current_path());
        let is_same_dir_reload =
            same_root && !record_history && !use_cache && self.list_mode == ListMode::Browse;
        if !same_root {
            self.context_menu = None;
            self.reset_list_scroll(PaneId::Primary);
            self.cancel_all_tree_loads(PaneId::Primary);
            self.flatten_mode = false;
            self.flatten_truncated = false;
            self.extension_filter = None;
        }
        let virtual_archive = ArchiveVirtualPath::parse(&path);
        let virtual_remote = RemoteVirtualPath::parse(&path);
        if virtual_remote.is_none() {
            let watch_target = virtual_archive
                .as_ref()
                .and_then(|vp| vp.archive_path.parent().map(Path::to_path_buf))
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| path.clone());
            if self
                .watched_path
                .as_deref()
                .is_none_or(|watched| !same_path(watched, &watch_target))
            {
                self.watched_path = Some(watch_target.clone());
                let _ = self.watch_cmd_tx.send(watch_target);
            }
        }

        self.cancel_token.cancel();
        self.folder_size_cancel.cancel();
        self.thumbnail_cancel.cancel();
        self.cancel_all_tree_loads(PaneId::Primary);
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

        if let Some(tab) = self.tabs.active_tab_mut() {
            let navigated = !same_path(&tab.path, &path);
            tab.navigate(path.clone(), record_history);
            if navigated {
                self.sync_terminal_cwd(PaneId::Primary, &path, cx);
            }
        }
        self.apply_resolved_view_for(PaneId::Primary, &path);
        // Navigating away ends the search list. The query stays in the box and
        // keeps filtering the new folder, which is what the browse list does.
        if self.list_mode == ListMode::Search {
            self.cancel_list_search();
        }
        // A folder listing always leaves the Recycle Bin or Tag list behind.
        if self.list_mode == ListMode::RecycleBin || matches!(self.list_mode, ListMode::Tagged(_)) {
            self.list_mode = ListMode::Browse;
            self.recycle_items.clear();
        }
        if self.indexed_search {
            self.ensure_index_started(cx);
            if let Some(index) = &self.index {
                index.watch(self.index_roots());
            }
        }
        if !is_same_dir_reload {
            self.clear_pane_selection(PaneId::Primary);
            if self
                .inline_rename
                .as_ref()
                .is_some_and(|r| r.pane == PaneId::Primary)
            {
                self.inline_rename = None;
            }
            self.update_preview(cx);
        }
        self.error_message = None;
        self.is_loading = true;
        self.git_status = None;
        if virtual_archive.is_none() && virtual_remote.is_none() {
            self.spawn_git_status_for(
                PaneId::Primary,
                path.clone(),
                generation,
                cancel.clone(),
                cx,
            );
        }

        if use_cache
            && !self.flatten_mode
            && let Some(mut cached) = self.directories.get(&path)
        {
            sort_entries(&mut cached, self.sort_spec);
            if same_root {
                self.tree_state.update_root_entries(cached.clone());
            } else {
                self.tree_state.set_root(path.clone(), cached.clone());
            }
            self.all_entries = Arc::from(cached);
            // The cached rows are filtered and ordered on a worker now; the pending selection,
            // the icons and the thumbnails come from the completion below.
            self.request_view_refresh_now_with(
                view_state::ViewRefreshFollow::installed_listing(),
                cx,
            );
        } else if use_cache {
            if !same_root {
                self.tree_state.set_root(path.clone(), Vec::new());
            }
            self.all_entries = Arc::default();
            self.entries.clear();
            self.tree_rows.clear();
        }

        self.ensure_led_animation(cx);
        cx.notify();

        let bare_server = bare_unc_server(&path);
        let archive_path_for_err = virtual_archive.as_ref().map(|vp| vp.archive_path.clone());
        let cached_archive = virtual_archive
            .as_ref()
            .and_then(|vp| self.archive_listing_cache.get(&vp.archive_path).cloned());
        let archive_password = virtual_archive
            .as_ref()
            .and_then(|vp| self.archive_passwords.get(&vp.archive_path).cloned());
        let options = EnumerationOptions {
            show_hidden: self.show_hidden,
            show_system: self.config.show_system,
            sort: self.sort_spec,
            ..EnumerationOptions::default()
        };

        // Archive, remote and share listings come back in source order; they are ordered with
        // this spec on the worker that produced them, not when they land.
        let task_sort = self.sort_spec;
        let runtime = Arc::clone(&self.runtime);
        let path_for_task = path.clone();
        let flatten_active = self.flatten_mode;
        let show_hidden = self.show_hidden;
        let show_system = self.config.show_system;
        type ArchiveListingUpdate = Option<(PathBuf, u64, u64, Vec<ArchiveEntry>)>;
        let (tx, rx) = tokio::sync::oneshot::channel::<
            OnyxResult<(Vec<FileEntry>, bool, ArchiveListingUpdate)>,
        >();
        if let Some(vpath) = virtual_remote {
            let creds = self.credentials_for_remote(&vpath);
            runtime.spawn(async move {
                let res = remote::load_remote_dir_async(vpath, creds, show_hidden, cancel)
                    .await
                    .map(|mut entries| {
                        sort_entries(&mut entries, task_sort);
                        (entries, false, None)
                    });
                let _ = tx.send(res);
            });
        } else if let Some(vpath) = virtual_archive {
            runtime.spawn(async move {
                let res = load_archive_dir_async(vpath, cached_archive, archive_password, cancel)
                    .await
                    .map(|(mut entries, cache_upd)| {
                        sort_entries(&mut entries, task_sort);
                        (entries, false, cache_upd)
                    });
                let _ = tx.send(res);
            });
        } else if let Some(server) = bare_server {
            runtime.spawn_blocking(move || {
                let result = enumerate_server_shares(&server, false).map(|shares| {
                    let mut entries: Vec<FileEntry> =
                        shares.into_iter().map(remote_share_to_entry).collect();
                    sort_entries(&mut entries, task_sort);
                    (entries, false, None)
                });
                let _ = tx.send(result);
            });
        } else if flatten_active {
            runtime.spawn(async move {
                let result = FsEngine::enumerate_dir_flattened(
                    path_for_task,
                    show_hidden,
                    show_system,
                    DEFAULT_FLATTEN_MAX_DEPTH,
                    DEFAULT_FLATTEN_MAX_ENTRIES,
                    cancel,
                )
                .await
                .map(|(entries, truncated)| (entries, truncated, None));
                let _ = tx.send(result);
            });
        } else {
            runtime.spawn(async move {
                let result = FsEngine::new()
                    .enumerate_dir(path_for_task, generation, options, cancel)
                    .await
                    .map(|entries| (entries, false, None));
                let _ = tx.send(result);
            });
        }

        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                if explorer.generation != generation {
                    return;
                }
                explorer.is_loading = false;
                match result {
                    Ok((entries, truncated, cache_upd)) => {
                        if let Some((arch_path, len, mtime, full_entries)) = cache_upd {
                            explorer.cache_archive_listing(arch_path, len, mtime, full_entries);
                        }
                        explorer.flatten_truncated = truncated;
                        if !flatten_active {
                            explorer.directories.put(path.clone(), entries.clone());
                        }
                        let kept_root = same_path(explorer.tree_state.root(), &path);
                        if kept_root {
                            explorer.tree_state.update_root_entries(entries.clone());
                        } else {
                            explorer.tree_state.set_root(path, entries.clone());
                        }
                        explorer.all_entries = Arc::from(entries);
                        explorer.error_message = None;
                        if flatten_active {
                            let total = explorer.all_entries.len();
                            explorer.status_message = Some(if truncated {
                                format!("Flattened: {total} items (limit reached)")
                            } else {
                                format!("Flattened: {total} items")
                            });
                        }
                        // The listing is filtered and ordered on a worker; the selection it
                        // captured is restored by path, and the folder-size scan, the tags, the
                        // icons, the thumbnails and the preview follow in the completion.
                        explorer.request_view_refresh_now_with(
                            view_state::ViewRefreshFollow::folder_listing(PaneId::Primary),
                            cx,
                        );
                        if kept_root && !use_cache && !flatten_active {
                            explorer.refresh_expanded_tree_subtrees(PaneId::Primary, cx);
                        }
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        if let Some(arch_path) = archive_path_for_err.as_ref()
                            && (msg.contains("Password-protected")
                                || msg.contains("Incorrect password"))
                        {
                            explorer.pending_archive_password_prompt =
                                Some((arch_path.clone(), None));
                        }
                        explorer.flatten_truncated = false;
                        explorer.all_entries = Arc::default();
                        explorer.entries.clear();
                        explorer.tree_rows.clear();
                        explorer.clear_pane_selection(PaneId::Primary);
                        if explorer
                            .inline_rename
                            .as_ref()
                            .is_some_and(|r| r.pane == PaneId::Primary)
                        {
                            explorer.inline_rename = None;
                        }
                        explorer.error_message = Some(msg);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // ---- Address Bar (%ENV% expansion + Autocomplete) ----

    pub fn begin_address_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.address_editing = true;
        self.address_suggestions.clear();
        self.suggestion_index = None;
        let pane = if self.dual_pane {
            self.active_pane
        } else {
            PaneId::Primary
        };
        let display = normalize_display_path(self.pane_path(pane));
        self.address_input.update(cx, |input, cx| {
            input.set_value(display, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    pub fn cancel_address_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.address_editing = false;
        self.address_suggestions.clear();
        self.suggestion_index = None;
        self.focus_active_pane(window, cx);
        cx.notify();
    }

    /// Moves the keyboard focus to the list of the active file pane, the surface
    /// that owns arrow-key navigation.
    pub fn focus_active_pane(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(self.pane_focus_handle(self.active_pane), cx);
    }

    pub(super) fn on_address_changed(&mut self, text: &str, cx: &mut Context<Self>) {
        if !self.address_editing {
            return;
        }
        self.address_generation = self.address_generation.wrapping_add(1);
        let addr_gen = self.address_generation;
        let expanded = expand_env_vars(text.trim());
        let Some((parent, prefix)) = split_autocomplete_prefix(&expanded) else {
            self.address_suggestions.clear();
            self.suggestion_index = None;
            cx.notify();
            return;
        };
        let parent = if parent.is_absolute() {
            parent
        } else {
            self.current_path().join(parent)
        };

        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = tokio::sync::oneshot::channel();
        runtime.spawn_blocking(move || {
            let suggestions = list_address_suggestions(&parent, &prefix);
            let _ = tx.send(suggestions);
        });

        cx.spawn(async move |this, cx| {
            let Ok(suggestions) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                if explorer.address_generation == addr_gen && explorer.address_editing {
                    explorer.address_suggestions = suggestions;
                    explorer.suggestion_index = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn handle_address_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = ev.keystroke.key.as_str();
        if key == "escape" {
            self.cancel_address_edit(window, cx);
            cx.stop_propagation();
            return;
        }
        if self.address_suggestions.is_empty() {
            return;
        }
        if key == "down" {
            let next = match self.suggestion_index {
                Some(idx) => (idx + 1).min(self.address_suggestions.len() - 1),
                None => 0,
            };
            self.suggestion_index = Some(next);
            cx.notify();
            cx.stop_propagation();
        } else if key == "up" {
            let prev = match self.suggestion_index {
                Some(idx) => idx.saturating_sub(1),
                None => 0,
            };
            self.suggestion_index = Some(prev);
            cx.notify();
            cx.stop_propagation();
        } else if key == "tab" {
            let idx = self.suggestion_index.unwrap_or(0);
            if let Some(chosen) = self.address_suggestions.get(idx).cloned() {
                self.accept_address_suggestion(&chosen, window, cx);
                cx.stop_propagation();
            }
        }
    }

    pub fn accept_address_suggestion(
        &mut self,
        suggestion: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let with_slash = if suggestion.ends_with('\\') {
            suggestion.to_string()
        } else {
            format!("{suggestion}\\")
        };
        self.address_input.update(cx, |input, cx| {
            input.set_value(with_slash.clone(), window, cx);
            input.focus(window, cx);
        });
        self.on_address_changed(&with_slash, cx);
    }

    pub fn submit_address(&mut self, raw: &str, window: &mut Window, cx: &mut Context<Self>) {
        let trimmed = raw.trim();
        let unquoted = trimmed
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(trimmed);
        self.address_editing = false;
        self.address_suggestions.clear();
        self.suggestion_index = None;
        self.focus_active_pane(window, cx);

        if unquoted.is_empty() {
            cx.notify();
            return;
        }

        let expanded = expand_env_vars(unquoted);
        let trimmed_expanded = expanded.trim();
        let target_pane = if self.dual_pane {
            self.active_pane
        } else {
            PaneId::Primary
        };
        let resolved = if let Some(rpath) = RemoteVirtualPath::parse_str(trimmed_expanded) {
            rpath.to_path_buf()
        } else {
            let candidate = PathBuf::from(trimmed_expanded);
            if candidate.is_absolute() {
                candidate
            } else {
                let joined = self.pane_path(target_pane).join(candidate);
                std::path::absolute(&joined).unwrap_or(joined)
            }
        };
        match target_pane {
            PaneId::Primary => self.load_directory(resolved, true, true, cx),
            PaneId::Secondary => self.load_secondary_directory(resolved, true, true, cx),
        }
    }

    // ---- Secondary pane loading (Stage 2D) ----

    pub(super) fn load_secondary_directory(
        &mut self,
        path: PathBuf,
        record_history: bool,
        use_cache: bool,
        cx: &mut Context<Self>,
    ) {
        if Self::is_recycle_bin_path(&path) {
            self.status_message =
                Some("Recycle Bin is only supported in the primary pane.".to_string());
            self.secondary.is_loading = false;
            cx.notify();
            return;
        }
        let same_root = same_path(&path, &self.secondary.path);
        let is_same_dir_reload = same_root && !record_history && !use_cache;
        if !same_root {
            self.reset_list_scroll(PaneId::Secondary);
        }
        self.secondary.cancel_token.cancel();
        self.secondary.folder_size_cancel.cancel();
        self.cancel_all_tree_loads(PaneId::Secondary);
        let cancel = CancellationToken::new();
        self.secondary.cancel_token = cancel.clone();
        self.secondary.folder_size_cancel = cancel.child_token();
        self.secondary.active_folder_size_tasks = 0;
        self.secondary.generation = self.secondary.generation.next();
        let generation = self.secondary.generation;

        self.secondary.path = path.clone();
        if record_history {
            self.secondary.history.push(path.clone());
        }
        self.apply_resolved_view_for(PaneId::Secondary, &path);
        let sec_hist = self.secondary.history.clone();
        let sec_sort = self.secondary.sort_spec;
        if let Some(tab) = self.secondary.tabs.active_tab_mut() {
            let navigated = !same_path(&tab.path, &path);
            tab.path = path.clone();
            tab.title = onyx_core::navigation::derive_tab_title(&path);
            tab.history = sec_hist;
            tab.sort = sec_sort;
            if navigated {
                self.sync_terminal_cwd(PaneId::Secondary, &path, cx);
            }
        }
        if !is_same_dir_reload {
            self.clear_pane_selection(PaneId::Secondary);
            if self
                .inline_rename
                .as_ref()
                .is_some_and(|r| r.pane == PaneId::Secondary)
            {
                self.inline_rename = None;
            }
            self.update_preview(cx);
        }
        self.secondary.error_message = None;
        self.secondary.is_loading = true;
        self.secondary.git_status = None;
        self.sync_secondary_watcher();
        let virtual_archive = ArchiveVirtualPath::parse(&path);
        let virtual_remote = RemoteVirtualPath::parse(&path);
        if virtual_archive.is_none() && virtual_remote.is_none() {
            self.spawn_git_status_for(
                PaneId::Secondary,
                path.clone(),
                generation,
                cancel.clone(),
                cx,
            );
        }

        if use_cache && let Some(mut cached) = self.directories.get(&path) {
            sort_entries(&mut cached, self.secondary.sort_spec);
            if same_root {
                self.secondary
                    .tree_state
                    .update_root_entries(cached.clone());
            } else {
                self.secondary
                    .tree_state
                    .set_root(path.clone(), cached.clone());
            }
            self.secondary.all_entries = Arc::from(cached);
            self.request_view_refresh_now_with(
                view_state::ViewRefreshFollow::installed_listing(),
                cx,
            );
        } else if use_cache {
            if !same_root {
                self.secondary.tree_state.set_root(path.clone(), Vec::new());
            }
            self.secondary.all_entries = Arc::default();
            self.secondary.entries.clear();
            self.secondary.tree_rows.clear();
        }

        cx.notify();

        let bare_server = bare_unc_server(&path);
        let archive_path_for_err = virtual_archive.as_ref().map(|vp| vp.archive_path.clone());
        let cached_archive = virtual_archive
            .as_ref()
            .and_then(|vp| self.archive_listing_cache.get(&vp.archive_path).cloned());
        let archive_password = virtual_archive
            .as_ref()
            .and_then(|vp| self.archive_passwords.get(&vp.archive_path).cloned());
        let options = EnumerationOptions {
            show_hidden: self.show_hidden,
            show_system: self.config.show_system,
            sort: self.secondary.sort_spec,
            ..EnumerationOptions::default()
        };

        // Same rule as the primary pane: the unsorted sources are ordered on their worker.
        let task_sort = self.secondary.sort_spec;
        let runtime = Arc::clone(&self.runtime);
        let path_for_task = path.clone();
        type SecArchiveCache = Option<(PathBuf, u64, u64, Vec<ArchiveEntry>)>;
        let (tx, rx) =
            tokio::sync::oneshot::channel::<OnyxResult<(Vec<FileEntry>, SecArchiveCache)>>();
        if let Some(vpath) = virtual_remote {
            let creds = self.credentials_for_remote(&vpath);
            let show_hidden = self.show_hidden;
            runtime.spawn(async move {
                let res = remote::load_remote_dir_async(vpath, creds, show_hidden, cancel)
                    .await
                    .map(|mut entries| {
                        sort_entries(&mut entries, task_sort);
                        (entries, None)
                    });
                let _ = tx.send(res);
            });
        } else if let Some(vpath) = virtual_archive {
            runtime.spawn(async move {
                let res = load_archive_dir_async(vpath, cached_archive, archive_password, cancel)
                    .await
                    .map(|(mut entries, cache_upd)| {
                        sort_entries(&mut entries, task_sort);
                        (entries, cache_upd)
                    });
                let _ = tx.send(res);
            });
        } else if let Some(server) = bare_server {
            runtime.spawn_blocking(move || {
                let result = enumerate_server_shares(&server, false).map(|shares| {
                    let mut entries: Vec<FileEntry> =
                        shares.into_iter().map(remote_share_to_entry).collect();
                    sort_entries(&mut entries, task_sort);
                    (entries, None)
                });
                let _ = tx.send(result);
            });
        } else {
            runtime.spawn(async move {
                let result = FsEngine::new()
                    .enumerate_dir(path_for_task, generation, options, cancel)
                    .await
                    .map(|entries| (entries, None));
                let _ = tx.send(result);
            });
        }

        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                if explorer.secondary.generation != generation {
                    return;
                }
                explorer.secondary.is_loading = false;
                match result {
                    Ok((entries, cache_upd)) => {
                        if let Some((arch_path, len, mtime, full_entries)) = cache_upd {
                            explorer.cache_archive_listing(arch_path, len, mtime, full_entries);
                        }
                        explorer.directories.put(path.clone(), entries.clone());
                        let kept_root = same_path(explorer.secondary.tree_state.root(), &path);
                        if kept_root {
                            explorer
                                .secondary
                                .tree_state
                                .update_root_entries(entries.clone());
                        } else {
                            explorer
                                .secondary
                                .tree_state
                                .set_root(path, entries.clone());
                        }
                        explorer.secondary.all_entries = Arc::from(entries);
                        explorer.secondary.error_message = None;
                        explorer.request_view_refresh_now_with(
                            view_state::ViewRefreshFollow::folder_listing(PaneId::Secondary),
                            cx,
                        );
                        if kept_root && !use_cache {
                            explorer.refresh_expanded_tree_subtrees(PaneId::Secondary, cx);
                        }
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        if let Some(arch_path) = archive_path_for_err.as_ref()
                            && (msg.contains("Password-protected")
                                || msg.contains("Incorrect password"))
                        {
                            explorer.pending_archive_password_prompt =
                                Some((arch_path.clone(), None));
                        }
                        explorer.secondary.all_entries = Arc::default();
                        explorer.secondary.entries.clear();
                        explorer.secondary.tree_rows.clear();
                        explorer.clear_pane_selection(PaneId::Secondary);
                        if explorer
                            .inline_rename
                            .as_ref()
                            .is_some_and(|r| r.pane == PaneId::Secondary)
                        {
                            explorer.inline_rename = None;
                        }
                        explorer.secondary.error_message = Some(msg);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn spawn_git_status_for(
        &mut self,
        pane: PaneId,
        dir: PathBuf,
        generation: GenerationId,
        cancel: CancellationToken,
        cx: &mut Context<Self>,
    ) {
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();
        runtime.spawn_blocking(move || {
            if cancel.is_cancelled() {
                return;
            }
            let status = query_git_dir_status(&dir);
            let _ = tx.send(status);
        });

        cx.spawn(async move |this, cx| {
            let Ok(status) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                match pane {
                    PaneId::Primary => {
                        if explorer.generation != generation || explorer.cancel_token.is_cancelled()
                        {
                            return;
                        }
                        explorer.git_status = status;
                    }
                    PaneId::Secondary => {
                        if explorer.secondary.generation != generation
                            || explorer.secondary.cancel_token.is_cancelled()
                        {
                            return;
                        }
                        explorer.secondary.git_status = status;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn sync_secondary_watcher(&mut self) {
        if !self.dual_pane {
            return;
        }
        if RemoteVirtualPath::parse(&self.secondary.path).is_some() {
            return;
        }
        let path = ArchiveVirtualPath::parse(&self.secondary.path)
            .and_then(|vp| vp.archive_path.parent().map(Path::to_path_buf))
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| self.secondary.path.clone());
        if self
            .secondary
            .watched_path
            .as_deref()
            .is_none_or(|watched| !same_path(watched, &path))
        {
            self.secondary.watched_path = Some(path.clone());
            let _ = self.watch_cmd_tx_secondary.send(path);
        }
    }

    pub(super) fn restore_selection_preserving_lead(
        &mut self,
        pane: PaneId,
        captured: (Vec<PathBuf>, Option<PathBuf>),
    ) {
        let (selected_paths, lead_path) = captured;
        let entries = self.pane_entries(pane);
        let Some((ordered, _)) =
            resolve_preserved_selection_order(entries, &selected_paths, lead_path.as_deref())
        else {
            self.clear_pane_selection(pane);
            return;
        };
        self.pane_selection_mut(pane)
            .apply_marquee(ordered, &BTreeSet::new(), false);
        self.sync_pane_selected_index(pane);
    }

    pub(super) fn retain_inline_rename_if_present(&mut self, pane: PaneId) {
        let should_clear = self.inline_rename.as_ref().is_some_and(|rename| {
            rename.pane == pane
                && !self
                    .pane_entries(pane)
                    .iter()
                    .any(|entry| same_path(&entry.path, &rename.path))
        });
        if should_clear {
            self.inline_rename = None;
        }
    }
}

/// Resolves preserved multi-selection indices and lead order for `entries` after a reload.
/// Returns `Some((ordered_indices_with_lead_last, lead_index))` when at least one path remains.
pub(super) fn resolve_preserved_selection_order(
    entries: &[FileEntry],
    selected_paths: &[PathBuf],
    lead_path: Option<&Path>,
) -> Option<(Vec<usize>, usize)> {
    let mut indices = BTreeSet::new();
    for path in selected_paths {
        if let Some(pos) = entries
            .iter()
            .position(|entry| same_path(&entry.path, path))
        {
            indices.insert(pos);
        }
    }
    if indices.is_empty() {
        return None;
    }
    let lead_idx = lead_path
        .and_then(|lp| entries.iter().position(|entry| same_path(&entry.path, lp)))
        .filter(|idx| indices.contains(idx))
        .or_else(|| indices.iter().next_back().copied())?;
    let mut ordered = Vec::with_capacity(indices.len());
    for &idx in &indices {
        if idx != lead_idx {
            ordered.push(idx);
        }
    }
    ordered.push(lead_idx);
    Some((ordered, lead_idx))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_test_file(path: &str) -> FileEntry {
        let pb = PathBuf::from(path);
        let name = pb
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        FileEntry {
            path: pb,
            name,
            extension: None,
            kind: FileKind::File,
            size: 0,
            modified: None,
            created: None,
            attributes: FileAttributes::default(),
            is_symlink: false,
            symlink_target: None,
            type_label: "File".to_string(),
        }
    }

    #[allow(clippy::expect_used)]
    #[test]
    fn preserved_selection_restores_surviving_items_and_lead_after_reload() {
        let entries = vec![
            make_test_file(r"C:\Dir\00_inserted.txt"),
            make_test_file(r"C:\Dir\a.txt"),
            make_test_file(r"C:\Dir\c.txt"),
        ];
        let captured = vec![
            PathBuf::from(r"C:\Dir\a.txt"),
            PathBuf::from(r"C:\Dir\b_deleted.txt"),
            PathBuf::from(r"C:\Dir\c.txt"),
        ];
        let (ordered, lead) = resolve_preserved_selection_order(
            &entries,
            &captured,
            Some(Path::new(r"C:\Dir\a.txt")),
        )
        .expect("surviving entries should remain selected");

        let mut sel = PaneSelection::default();
        sel.apply_marquee(ordered, &BTreeSet::new(), false);
        assert_eq!(lead, 1);
        assert_eq!(sel.lead(), Some(1));
        assert_eq!(sel.anchor(), Some(2));
        assert_eq!(sel.indices(), &BTreeSet::from([1, 2]));
    }

    #[test]
    fn preserved_selection_returns_none_when_all_selected_items_disappear() {
        let entries = vec![make_test_file(r"C:\Dir\remaining.txt")];
        let captured = vec![PathBuf::from(r"C:\Dir\gone.txt")];
        assert!(resolve_preserved_selection_order(&entries, &captured, None).is_none());
    }
}
