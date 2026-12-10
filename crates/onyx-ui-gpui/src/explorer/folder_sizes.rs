use super::*;

impl OnyxExplorer {
    #[must_use]
    pub fn entry_size_info_for(&self, pane: PaneId, entry: &FileEntry) -> (String, f32) {
        self.entry_size_info_with_max(entry, self.pane_max_entry_bytes(pane))
    }

    /// Size label and bar ratio for `entry`, scaled against a caller-provided pane maximum.
    ///
    /// Row rendering hoists [`Self::pane_max_entry_bytes`] out of the per-row loop: computing it
    /// per row made a repaint O(visible rows x entries) with a hash lookup per entry.
    #[must_use]
    pub fn entry_size_info_with_max(&self, entry: &FileEntry, max_bytes: u64) -> (String, f32) {
        if entry.is_dir() {
            match self.folder_sizes.get(&entry.path) {
                Some(cached) => {
                    let label = if cached.truncated {
                        format!("{}+", format_bytes(cached.total_bytes))
                    } else {
                        format_bytes(cached.total_bytes)
                    };
                    (
                        label,
                        compute_size_ratio(Some(cached.total_bytes), max_bytes),
                    )
                }
                None => (String::new(), 0.0),
            }
        } else {
            (
                format_bytes(entry.size),
                compute_size_ratio(Some(entry.size), max_bytes),
            )
        }
    }

    /// Returns `true` when cached folder-size or directory metadata shows the directory is non-empty.
    #[must_use]
    pub fn is_folder_non_empty(&self, path: &Path) -> bool {
        if let Some(cached) = self.folder_sizes.get(path) {
            return cached.total_bytes > 0 || cached.file_count > 0;
        }
        self.directories
            .get(path)
            .is_some_and(|entries| !entries.is_empty())
    }

    pub(super) fn folder_size_snapshot(&self) -> HashMap<PathBuf, u64> {
        let mut sizes = HashMap::new();
        for entry in self.all_entries.iter() {
            if entry.is_dir()
                && let Some(cached) = self.folder_sizes.get(&entry.path)
            {
                sizes.insert(entry.path.clone(), cached.total_bytes);
            }
        }
        for row in &self.tree_rows {
            if row.entry.is_dir()
                && let Some(cached) = self.folder_sizes.get(&row.entry.path)
            {
                sizes.insert(row.entry.path.clone(), cached.total_bytes);
            }
        }
        for entry in self.secondary.all_entries.iter() {
            if entry.is_dir()
                && let Some(cached) = self.folder_sizes.get(&entry.path)
            {
                sizes.insert(entry.path.clone(), cached.total_bytes);
            }
        }
        for row in &self.secondary.tree_rows {
            if row.entry.is_dir()
                && let Some(cached) = self.folder_sizes.get(&row.entry.path)
            {
                sizes.insert(row.entry.path.clone(), cached.total_bytes);
            }
        }
        sizes
    }

    pub(super) fn queue_folder_sizes(&mut self, cx: &mut Context<Self>) {
        // The Shell reports the size of a recycled folder itself, and its items have
        // no live path to walk.
        if self.is_recycle_bin_mode() {
            return;
        }
        self.queue_folder_sizes_for(PaneId::Primary, cx);
        if self.dual_pane {
            self.queue_folder_sizes_for(PaneId::Secondary, cx);
        }
    }

    pub(super) fn queue_folder_sizes_for(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        self.queue_folder_sizes_for_pane(pane, false, cx);
    }

    pub(super) fn queue_folder_sizes_for_pane(
        &mut self,
        pane: PaneId,
        force_scan: bool,
        cx: &mut Context<Self>,
    ) {
        if (self.folder_size_mode == FolderSizeMode::Off && !force_scan)
            || self.is_virtual_archive_pane(pane)
            || self.is_remote_pane(pane)
        {
            return;
        }

        let cancel = match pane {
            PaneId::Primary => {
                self.folder_size_cancel.cancel();
                self.folder_size_cancel = self.cancel_token.child_token();
                self.folder_size_cancel.clone()
            }
            PaneId::Secondary => {
                self.secondary.folder_size_cancel.cancel();
                self.secondary.folder_size_cancel = self.secondary.cancel_token.child_token();
                self.secondary.folder_size_cancel.clone()
            }
        };
        let generation = match pane {
            PaneId::Primary => self.generation,
            PaneId::Secondary => self.secondary.generation,
        };

        let mut pending: Vec<(PathBuf, Option<i64>)> = Vec::new();
        let mut any_cached = false;

        match pane {
            PaneId::Primary => {
                let cached_sizes = &self.folder_sizes;
                for entry in Arc::make_mut(&mut self.all_entries) {
                    if !entry.is_dir() || entry.is_symlink || entry.attributes.reparse_point {
                        continue;
                    }
                    if let Some(cached) = cached_sizes.get(&entry.path) {
                        if entry.size != cached.total_bytes {
                            entry.size = cached.total_bytes;
                            any_cached = true;
                        }
                    } else {
                        pending.push((entry.path.clone(), entry.modified));
                    }
                }
            }
            PaneId::Secondary => {
                let cached_sizes = &self.folder_sizes;
                for entry in Arc::make_mut(&mut self.secondary.all_entries) {
                    if !entry.is_dir() || entry.is_symlink || entry.attributes.reparse_point {
                        continue;
                    }
                    if let Some(cached) = cached_sizes.get(&entry.path) {
                        if entry.size != cached.total_bytes {
                            entry.size = cached.total_bytes;
                            any_cached = true;
                        }
                    } else {
                        pending.push((entry.path.clone(), entry.modified));
                    }
                }
            }
        }

        if any_cached {
            // Only the cached sizes changed: the rows are re-ordered and re-sized on a worker,
            // and no icon, thumbnail or preview work is restarted for it.
            self.request_view_refresh_now_with(view_state::ViewRefreshFollow::sizes_update(), cx);
            cx.notify();
        }

        if pending.is_empty() {
            return;
        }

        if self.folder_size_mode == FolderSizeMode::OnDemand && !force_scan {
            let Some(store) = self.folder_size_store.clone() else {
                return;
            };
            let cancel_tok = cancel;
            let (tx, rx) = tokio::sync::oneshot::channel::<Vec<(PathBuf, CachedFolderSize)>>();
            self.runtime.spawn(async move {
                if cancel_tok.is_cancelled() {
                    let _ = tx.send(Vec::new());
                    return;
                }
                let hits = tokio::task::spawn_blocking(move || {
                    let mut found = Vec::new();
                    for (dir_path, entry_modified) in pending {
                        if cancel_tok.is_cancelled() {
                            break;
                        }
                        let mtime = entry_modified.or_else(|| dir_mtime_secs(&dir_path));
                        if let Some(cached) =
                            mtime.and_then(|ts| store.get_if_fresh(&dir_path, ts).ok().flatten())
                        {
                            found.push((dir_path, cached));
                        }
                    }
                    found
                })
                .await
                .unwrap_or_default();
                let _ = tx.send(hits);
            });

            cx.spawn(async move |this, cx| {
                let Ok(hits) = rx.await else {
                    return;
                };
                if hits.is_empty() {
                    return;
                }
                let _ = this.update(cx, |explorer, cx| {
                    let pane_generation = match pane {
                        PaneId::Primary => explorer.generation,
                        PaneId::Secondary => explorer.secondary.generation,
                    };
                    if pane_generation != generation {
                        return;
                    }
                    let all_entries = match pane {
                        PaneId::Primary => Arc::make_mut(&mut explorer.all_entries),
                        PaneId::Secondary => Arc::make_mut(&mut explorer.secondary.all_entries),
                    };
                    for (path, cached) in hits {
                        for entry in all_entries.iter_mut() {
                            if same_path(&entry.path, &path) {
                                entry.size = cached.total_bytes;
                            }
                        }
                        explorer.folder_sizes.put(&path, cached);
                    }
                    explorer.request_view_refresh_now_with(
                        view_state::ViewRefreshFollow::sizes_update(),
                        cx,
                    );
                    cx.notify();
                });
            })
            .detach();
            return;
        }

        if self.folder_size_mode != FolderSizeMode::Auto && !force_scan {
            return;
        }

        match pane {
            PaneId::Primary => {
                self.active_folder_size_tasks =
                    self.active_folder_size_tasks.saturating_add(pending.len());
            }
            PaneId::Secondary => {
                self.secondary.active_folder_size_tasks = self
                    .secondary
                    .active_folder_size_tasks
                    .saturating_add(pending.len());
            }
        }
        self.ensure_led_animation(cx);

        let semaphore = Arc::new(Semaphore::new(MAX_FOLDER_SIZE_CONCURRENCY));
        let store = self.folder_size_store.clone();
        let runtime = Arc::clone(&self.runtime);

        for (dir_path, entry_modified) in pending {
            let sem = Arc::clone(&semaphore);
            let cancel_tok = cancel.clone();
            let store_opt = store.clone();
            let (tx, rx) =
                tokio::sync::oneshot::channel::<Option<(PathBuf, FolderSizeScanOutput)>>();

            runtime.spawn(async move {
                if cancel_tok.is_cancelled() {
                    let _ = tx.send(None);
                    return;
                }

                let mtime_secs = if let Some(store_ref) = &store_opt {
                    let path_db = dir_path.clone();
                    let store_db = Arc::clone(store_ref);
                    let lookup = tokio::task::spawn_blocking(move || {
                        let mtime = entry_modified.or_else(|| dir_mtime_secs(&path_db));
                        let cached =
                            mtime.and_then(|ts| store_db.get_if_fresh(&path_db, ts).ok().flatten());
                        (mtime, cached)
                    })
                    .await;

                    match lookup {
                        Ok((_, Some(cached))) if !cached.truncated => {
                            let output = FolderSizeScanOutput {
                                root: FolderSizeResult {
                                    total_bytes: cached.total_bytes,
                                    file_count: cached.file_count,
                                    truncated: cached.truncated,
                                },
                                subtrees: Vec::new(),
                            };
                            let _ = tx.send(Some((dir_path, output)));
                            return;
                        }
                        Ok((mtime, _)) => mtime,
                        Err(_) => entry_modified,
                    }
                } else {
                    entry_modified
                };

                let Ok(permit) = sem.acquire_owned().await else {
                    let _ = tx.send(None);
                    return;
                };
                if cancel_tok.is_cancelled() {
                    drop(permit);
                    let _ = tx.send(None);
                    return;
                }

                let result = compute_folder_size_with_subtrees(
                    dir_path.clone(),
                    DEFAULT_MAX_FOLDER_SIZE_ENTRIES,
                    cancel_tok.clone(),
                )
                .await;
                drop(permit);

                match result {
                    Ok(output) => {
                        if let Some(store_ref) = store_opt {
                            let batch: Vec<(PathBuf, CachedFolderSize, i64)> = output
                                .subtrees
                                .iter()
                                .filter_map(|subtree| {
                                    let mtime = subtree.mtime_secs.or_else(|| {
                                        same_path(&subtree.path, &dir_path)
                                            .then_some(mtime_secs)
                                            .flatten()
                                    })?;
                                    Some((
                                        subtree.path.clone(),
                                        CachedFolderSize::new(
                                            subtree.total_bytes,
                                            subtree.file_count,
                                            subtree.truncated,
                                        ),
                                        mtime,
                                    ))
                                })
                                .collect();
                            if !batch.is_empty() {
                                let _ = tokio::task::spawn_blocking(move || {
                                    let _ = store_ref.upsert_batch(&batch);
                                })
                                .await;
                            }
                        }
                        let _ = tx.send(Some((dir_path, output)));
                    }
                    Err(_) => {
                        let _ = tx.send(None);
                    }
                }
            });

            cx.spawn(async move |this, cx| {
                let Ok(outcome) = rx.await else {
                    return;
                };
                let _ = this.update(cx, |explorer, cx| {
                    let pane_generation = match pane {
                        PaneId::Primary => explorer.generation,
                        PaneId::Secondary => explorer.secondary.generation,
                    };
                    if pane_generation != generation {
                        return;
                    }
                    match pane {
                        PaneId::Primary => {
                            explorer.active_folder_size_tasks =
                                explorer.active_folder_size_tasks.saturating_sub(1);
                        }
                        PaneId::Secondary => {
                            explorer.secondary.active_folder_size_tasks = explorer
                                .secondary
                                .active_folder_size_tasks
                                .saturating_sub(1);
                        }
                    }
                    if let Some((path, output)) = outcome {
                        // All nested subtrees are persisted to SQLite (`upsert_batch`);
                        // only insert the scanned root into the bounded in-memory LRU
                        // so deep subtrees never evict sibling folders in the current view.
                        let cached = CachedFolderSize::new(
                            output.root.total_bytes,
                            output.root.file_count,
                            output.root.truncated,
                        );
                        explorer.folder_sizes.put(&path, cached);
                        let all_entries = match pane {
                            PaneId::Primary => Arc::make_mut(&mut explorer.all_entries),
                            PaneId::Secondary => Arc::make_mut(&mut explorer.secondary.all_entries),
                        };
                        for entry in all_entries {
                            if same_path(&entry.path, &path) {
                                entry.size = output.root.total_bytes;
                            }
                        }
                        explorer.request_view_refresh_now_with(
                            view_state::ViewRefreshFollow::sizes_update(),
                            cx,
                        );
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    pub fn set_folder_size_mode(&mut self, mode: FolderSizeMode, cx: &mut Context<Self>) {
        if self.folder_size_mode == mode {
            return;
        }
        self.folder_size_mode = mode;
        self.config.set_folder_size_mode(mode);
        self.persist_config();
        match mode {
            FolderSizeMode::Auto | FolderSizeMode::OnDemand => {
                self.queue_folder_sizes(cx);
            }
            FolderSizeMode::Off => {
                self.folder_size_cancel.cancel();
                self.secondary.folder_size_cancel.cancel();
                self.active_folder_size_tasks = 0;
                self.secondary.active_folder_size_tasks = 0;
            }
        }
        self.status_message = Some(format!("Folder sizes: {}", mode.label()));
        cx.notify();
    }

    pub fn calculate_folder_sizes_now(&mut self, cx: &mut Context<Self>) {
        self.queue_folder_sizes_for_pane(self.active_pane, true, cx);
        self.status_message = Some("Calculating folder sizes...".to_string());
        cx.notify();
    }

    pub fn trim_idle_memory(&mut self, aggressive: bool, cx: &mut Context<Self>) {
        if aggressive {
            self.thumbnails.clear();
            self.thumbnails.shrink_to_fit();
            self.icons.trim_non_pinned(128);
            self.directories.trim_to(4);
            self.folder_sizes.trim_to(128);
            if self.entry_tags.len() > 256 {
                self.entry_tags.clear();
                self.refresh_tags_for_visible_entries(cx);
            }
        }
        let size_store = self.folder_size_store.clone();
        let metadata_store = self.metadata_store.clone();
        let search_index = self.search_index.clone();
        self.runtime.spawn_blocking(move || {
            if let Some(store) = size_store {
                store.shrink_memory();
            }
            if let Some(store) = metadata_store {
                store.shrink_memory();
            }
            if let Some(index) = search_index {
                index.shrink_memory();
            }
            // Only flush the OS working set on explicit aggressive trims; keeping
            // DX11/GPUI/font pages resident makes warm tray restores instant.
            if aggressive {
                let _ = trim_process_working_set();
            }
        });
        cx.notify();
    }
}
