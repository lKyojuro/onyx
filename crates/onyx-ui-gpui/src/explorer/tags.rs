use super::*;

impl OnyxExplorer {
    // ---- Color File Tags (SQLite-persisted via MetadataStore) ----

    #[must_use]
    pub fn tags_for_entry(&self, path: &Path) -> &[FileTag] {
        self.entry_tags
            .get(&tag_key(path))
            .map_or(&[], Vec::as_slice)
    }

    #[must_use]
    pub fn tag_count(&self, tag: FileTag) -> usize {
        self.tag_counts.get(&tag).copied().unwrap_or(0)
    }

    #[must_use]
    pub fn active_tag_filter(&self) -> Option<FileTag> {
        match self.list_mode {
            ListMode::Tagged(tag) => Some(tag),
            _ => None,
        }
    }

    pub fn refresh_tags_for_visible_entries(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.metadata_store.clone() else {
            return;
        };
        let mut paths = Vec::with_capacity(self.entries.len() + self.secondary.entries.len());
        for entry in &self.entries {
            paths.push(entry.path.clone());
        }
        for entry in &self.secondary.entries {
            paths.push(entry.path.clone());
        }

        self.tag_load_generation = self.tag_load_generation.next();
        let generation = self.tag_load_generation;
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = tokio::sync::oneshot::channel();
        runtime.spawn_blocking(move || {
            let batch = store.tags_for_paths(&paths).unwrap_or_default();
            let counts = store.tag_counts().unwrap_or_default();
            let mapped_entries: HashMap<String, Vec<FileTag>> = batch
                .into_iter()
                .map(|(p, ids)| (tag_key(&p), tags_from_ids(&ids)))
                .collect();
            let _ = tx.send((mapped_entries, raw_tag_counts_to_map(counts)));
        });

        cx.spawn(async move |this, cx| {
            let Ok((mapped_entries, counts)) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                if explorer.tag_load_generation != generation {
                    return;
                }
                explorer.entry_tags.extend(mapped_entries);
                explorer.tag_counts = counts;
                cx.notify();
            });
        })
        .detach();
    }

    pub fn toggle_tag_on_selection(&mut self, tag: FileTag, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = self
            .selected_entries()
            .into_iter()
            .map(|entry| entry.path.clone())
            .collect();
        if paths.is_empty() {
            self.status_message = Some("Select a file or folder to tag.".to_string());
            cx.notify();
            return;
        }

        let existing_store = self.metadata_store.clone();
        let meta_db_path = self
            .config_store
            .dir()
            .join("cache")
            .join("metadata.sqlite");
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = tokio::sync::oneshot::channel::<OnyxResult<_>>();
        runtime.spawn_blocking(move || {
            let res = (|| -> OnyxResult<_> {
                let store = match existing_store {
                    Some(s) => s,
                    None => Arc::new(MetadataStore::open(&meta_db_path)?),
                };
                let mut added = 0usize;
                let mut removed = 0usize;
                for path in &paths {
                    match store.toggle_tag(path, tag.id()) {
                        Ok(true) => added += 1,
                        Ok(false) => removed += 1,
                        Err(_) => {}
                    }
                }
                let batch = store.tags_for_paths(&paths).unwrap_or_default();
                let mut updated_entries = HashMap::new();
                for path in &paths {
                    let ids = batch.get(path).cloned().unwrap_or_default();
                    updated_entries.insert(tag_key(path), tags_from_ids(&ids));
                }
                let counts = store
                    .tag_counts()
                    .map(raw_tag_counts_to_map)
                    .unwrap_or_default();
                Ok((store, updated_entries, counts, added, removed))
            })();
            let _ = tx.send(res);
        });

        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| match result {
                Ok((store, updated_entries, counts, added, removed)) => {
                    explorer.metadata_store = Some(store);
                    explorer.entry_tags.extend(updated_entries);
                    explorer.tag_counts = counts;
                    explorer.status_message = Some(match (added, removed) {
                        (a, 0) => format!("Applied {} tag to {a} item(s).", tag.label()),
                        (0, r) => format!("Removed {} tag from {r} item(s).", tag.label()),
                        (a, r) => {
                            format!("{} tag: {a} added, {r} removed.", tag.label())
                        }
                    });
                    if removed > 0 && explorer.active_tag_filter() == Some(tag) {
                        explorer.reload_tag_view(tag, cx);
                    } else {
                        cx.notify();
                    }
                }
                Err(err) => {
                    explorer.status_message = Some(err.to_string());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn clear_tags_on_selection(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = self
            .selected_entries()
            .into_iter()
            .map(|entry| entry.path.clone())
            .collect();
        if paths.is_empty() {
            return;
        }

        let existing_store = self.metadata_store.clone();
        let meta_db_path = self
            .config_store
            .dir()
            .join("cache")
            .join("metadata.sqlite");
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = tokio::sync::oneshot::channel::<OnyxResult<_>>();
        runtime.spawn_blocking(move || {
            let res = (|| -> OnyxResult<_> {
                let store = match existing_store {
                    Some(s) => s,
                    None => Arc::new(MetadataStore::open(&meta_db_path)?),
                };
                for path in &paths {
                    let _ = store.clear_tags_for_path(path);
                }
                let cleared_keys: Vec<String> = paths.iter().map(|p| tag_key(p)).collect();
                let counts = store
                    .tag_counts()
                    .map(raw_tag_counts_to_map)
                    .unwrap_or_default();
                Ok((store, cleared_keys, counts))
            })();
            let _ = tx.send(res);
        });

        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| match result {
                Ok((store, cleared_keys, counts)) => {
                    explorer.metadata_store = Some(store);
                    for key in cleared_keys {
                        explorer.entry_tags.remove(&key);
                    }
                    explorer.tag_counts = counts;
                    explorer.status_message = Some("Cleared tags on selection.".to_string());
                    if let Some(active) = explorer.active_tag_filter() {
                        explorer.reload_tag_view(active, cx);
                    } else {
                        cx.notify();
                    }
                }
                Err(err) => {
                    explorer.status_message = Some(err.to_string());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn open_tag_view(&mut self, tag: FileTag, cx: &mut Context<Self>) {
        if self.active_tag_filter() == Some(tag) && !self.is_loading {
            self.list_mode = ListMode::Browse;
            let current = self.current_path().to_path_buf();
            self.load_directory(current, false, true, cx);
            return;
        }
        self.reload_tag_view(tag, cx);
    }

    pub(super) fn reload_tag_view(&mut self, tag: FileTag, cx: &mut Context<Self>) {
        self.cancel_token.cancel();
        self.folder_size_cancel.cancel();
        self.thumbnail_cancel.cancel();
        self.cancel_all_tree_loads(PaneId::Primary);
        let cancel = CancellationToken::new();
        self.cancel_token = cancel.clone();
        self.folder_size_cancel = cancel.child_token();
        self.thumbnail_cancel = cancel.child_token();
        self.generation = self.generation.next();
        let generation = self.generation;

        self.search_run.cancel();
        self.search_hits.clear();
        self.recycle_items.clear();
        self.list_mode = ListMode::Tagged(tag);
        self.clear_pane_selection(PaneId::Primary);
        self.inline_rename = None;
        self.error_message = None;
        self.git_status = None;
        self.is_loading = true;
        self.ensure_led_animation(cx);
        cx.notify();

        let existing_store = self.metadata_store.clone();
        let meta_db_path = self
            .config_store
            .dir()
            .join("cache")
            .join("metadata.sqlite");
        let runtime = Arc::clone(&self.runtime);
        type TagLoadResult =
            OnyxResult<(Arc<MetadataStore>, Vec<FileEntry>, HashMap<FileTag, usize>)>;
        let (tx, rx) = tokio::sync::oneshot::channel::<TagLoadResult>();
        runtime.spawn_blocking(move || {
            let res = (|| -> TagLoadResult {
                let store = match existing_store {
                    Some(s) => s,
                    None => Arc::new(MetadataStore::open(&meta_db_path)?),
                };
                let tagged_paths = store.paths_with_tag(tag.id())?;
                let mut entries = Vec::with_capacity(tagged_paths.len());
                for path in tagged_paths {
                    if let Some(entry) = file_entry_from_disk_path(&path) {
                        entries.push(entry);
                    }
                }
                let counts = raw_tag_counts_to_map(store.tag_counts()?);
                Ok((store, entries, counts))
            })();
            let _ = tx.send(res);
        });

        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update(cx, |explorer, cx| {
                if explorer.generation != generation {
                    return;
                }
                explorer.is_loading = false;
                match result {
                    Ok(Ok((store, mut entries, counts))) => {
                        explorer.metadata_store = Some(store);
                        explorer.tag_counts = counts;
                        sort_entries(&mut entries, explorer.sort_spec);
                        let total = entries.len();
                        explorer.all_entries = Arc::from(entries);
                        // The tagged rows are ordered on a worker; their icons, thumbnails and
                        // tags follow once they are installed.
                        explorer.request_view_refresh_now_with(
                            view_state::ViewRefreshFollow::tag_list(),
                            cx,
                        );
                        explorer.status_message =
                            Some(format!("Showing {total} item(s) tagged {}.", tag.label()));
                    }
                    Ok(Err(err)) => {
                        explorer.all_entries = Arc::default();
                        explorer.entries.clear();
                        explorer.tree_rows.clear();
                        explorer.error_message = Some(err.to_string());
                    }
                    Err(_) => {
                        explorer.all_entries = Arc::default();
                        explorer.entries.clear();
                        explorer.tree_rows.clear();
                        explorer.error_message =
                            Some("Tag loading task failed unexpectedly.".to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn tag_key(path: &Path) -> String {
    let display = normalize_display_path(path);
    #[cfg(windows)]
    {
        display.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        display
    }
}

fn tags_from_ids(ids: &[String]) -> Vec<FileTag> {
    ids.iter().filter_map(|id| FileTag::from_id(id)).collect()
}

pub(super) fn raw_tag_counts_to_map(raw: HashMap<String, usize>) -> HashMap<FileTag, usize> {
    let mut map = HashMap::new();
    for (id, count) in raw {
        if let Some(tag) = FileTag::from_id(&id) {
            *map.entry(tag).or_insert(0) += count;
        }
    }
    map
}

fn file_entry_from_disk_path(path: &Path) -> Option<FileEntry> {
    let ext_path = onyx_core::to_extended_length_path(path);
    let meta = std::fs::symlink_metadata(ext_path).ok()?;
    let file_type = meta.file_type();
    let is_symlink = file_type.is_symlink();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| normalize_display_path(path));
    let kind = if file_type.is_dir() {
        FileKind::Directory
    } else if file_type.is_file() {
        FileKind::File
    } else {
        FileKind::Other
    };
    let extension = if kind == FileKind::Directory {
        None
    } else {
        path.extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty())
            .map(str::to_owned)
    };
    let size = if kind == FileKind::Directory {
        0
    } else {
        meta.len()
    };
    let to_secs = |res: std::io::Result<std::time::SystemTime>| -> Option<i64> {
        res.ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
    };
    let modified = to_secs(meta.modified());
    let created = to_secs(meta.created());
    let type_label = onyx_core::infer_type_label(kind, extension.as_deref());

    #[cfg(windows)]
    let attributes = {
        use std::os::windows::fs::MetadataExt;
        let raw = meta.file_attributes();
        FileAttributes {
            hidden: (raw & 0x02) != 0,
            system: (raw & 0x04) != 0,
            readonly: (raw & 0x01) != 0,
            archive: (raw & 0x20) != 0,
            compressed: (raw & 0x0800) != 0,
            encrypted: (raw & 0x4000) != 0,
            reparse_point: (raw & 0x0400) != 0,
        }
    };
    #[cfg(not(windows))]
    let attributes = FileAttributes::default();

    Some(FileEntry {
        path: path.to_path_buf(),
        name,
        extension,
        kind,
        size,
        modified,
        created,
        attributes,
        is_symlink,
        symlink_target: None,
        type_label,
    })
}
