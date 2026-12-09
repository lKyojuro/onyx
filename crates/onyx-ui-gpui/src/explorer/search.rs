use super::*;

impl OnyxExplorer {
    // ---- Search / Filter ----

    pub(super) fn on_search_changed(&mut self, query: String, cx: &mut Context<Self>) {
        self.search_query = query;
        self.clear_pane_selection(PaneId::Primary);
        self.clear_pane_selection(PaneId::Secondary);
        // The Recycle Bin list is filtered in memory: an index run walks filesystem
        // roots and cannot reach Shell namespace items.
        if self.indexed_search
            && !self.is_recycle_bin_mode()
            && !self.search_query.trim().is_empty()
        {
            self.start_list_search(true, cx);
            return;
        }
        self.cancel_list_search();
        // Every character used to clone and sort the whole folder here, on the UI thread.
        // The list stays as it is and the debounced run replaces it once typing pauses.
        self.request_view_refresh(cx);
        cx.notify();
    }

    pub fn clear_search_and_focus_main(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search_query.is_empty() {
            self.search_query.clear();
            self.search_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
            self.cancel_list_search();
            // Clearing is the end of an interaction, so the full list comes back without
            // waiting out the typing debounce.
            self.request_view_refresh_now(cx);
        }
        self.focus_active_pane(window, cx);
        cx.notify();
    }

    /// Leaves the search list and restores the browse list of the open folders.
    pub(super) fn cancel_list_search(&mut self) {
        self.search_run.cancel();
        self.search_hits.clear();
        if self.list_mode == ListMode::Search {
            self.list_mode = ListMode::Browse;
        }
    }

    /// Starts one streaming search run over the open folder tree and feeds
    /// matched batches into the primary pane as they arrive. The previous run
    /// is cancelled immediately, so a new keystroke or navigation aborts the
    /// old stream and drops any stale batches.
    pub(super) fn start_list_search(&mut self, debounce: bool, cx: &mut Context<Self>) {
        let text = self.search_query.trim().to_string();
        if text.is_empty() {
            return;
        }
        let (generation, cancel) = self.search_run.restart(text.clone());
        self.list_mode = ListMode::Search;
        self.search_hits.clear();
        self.entries.clear();
        self.clear_pane_selection(PaneId::Primary);
        self.error_message = None;

        let root = self.current_path().to_path_buf();
        let engine = self.search_engine.clone();
        let query = SearchQuery {
            text,
            include_hidden: self.show_hidden,
            use_index: self.search_index.is_some(),
            ..SearchQuery::default()
        };
        let (tx, mut rx) = mpsc::channel(search_index::STREAM_EVENT_CHANNEL_CAPACITY);
        let worker_cancel = cancel.clone();
        self.runtime.spawn(async move {
            search_index::run_query_streaming(
                engine,
                generation,
                root,
                query,
                worker_cancel,
                debounce,
                tx,
            )
            .await;
        });
        cx.spawn(async move |this, cx| {
            while let Some(event) = rx.recv().await {
                let keep_going = this
                    .update(cx, |explorer, cx| {
                        explorer.handle_list_search_event(event, cx)
                    })
                    .unwrap_or(false);
                if !keep_going {
                    cancel.cancel();
                    break;
                }
            }
        })
        .detach();

        self.ensure_led_animation(cx);
        cx.notify();
    }

    /// Applies one incremental streaming search event for the primary pane.
    /// Events of a superseded generation are dropped; returns `true` while the
    /// stream for this generation remains active.
    pub(super) fn handle_list_search_event(
        &mut self,
        event: SearchStreamEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        match event {
            SearchStreamEvent::Batch {
                generation,
                results,
            } => {
                let Some(hits) = self.search_run.accept_batch(generation, results) else {
                    return false;
                };
                // The index ignores the listing options of the browse view, so protect
                // the protected-system-file preference here, as the Slint app does.
                let show_system = self.config.show_system;
                let filtered: Vec<FileEntry> = hits
                    .into_iter()
                    .filter(|entry| show_system || !entry.attributes.system)
                    .collect();
                if !filtered.is_empty() {
                    let was_empty = self.entries.is_empty();
                    self.search_hits.extend(filtered.iter().cloned());
                    self.entries.extend(filtered);
                    if was_empty && self.selected_index.is_none() {
                        self.set_single_selection(PaneId::Primary, 0);
                        self.update_preview(cx);
                    }
                    self.queue_entry_icons(cx);
                }
                cx.notify();
                true
            }
            SearchStreamEvent::Finished {
                generation,
                outcome,
            } => {
                if !self.search_run.finish_stream(generation, outcome) {
                    return false;
                }
                if let SearchStatus::Failed { message } = self.search_run.status() {
                    self.error_message = Some(message.clone());
                } else if self.selected_index.is_none() && !self.entries.is_empty() {
                    self.set_single_selection(PaneId::Primary, 0);
                }
                self.update_preview(cx);
                self.queue_entry_icons(cx);
                self.queue_thumbnails(cx);
                cx.notify();
                false
            }
        }
    }

    pub fn toggle_indexed_search(&mut self, cx: &mut Context<Self>) {
        self.set_indexed_search(!self.indexed_search, cx);
    }

    /// Switches the persistent index on or off and persists the choice in
    /// `AppConfig`. Enabling opens `cache/search.sqlite` and indexes the open
    /// folder; disabling stops the watcher and falls back to live walks.
    pub fn set_indexed_search(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.indexed_search == value {
            return;
        }
        self.indexed_search = value;
        self.config.indexed_search = value;
        self.persist_config();
        if value {
            self.ensure_index_started(cx);
            self.index_status = IndexStatus::Opening;
            if let Some(index) = &self.index {
                index.enable(self.index_roots(), self.config.excluded_index_dirs.clone());
            }
            // Index the configured roots, not just the folder that happens to
            // be open: a search from elsewhere has to find these files too.
            self.request_index_build(self.index_roots(), cx);
            self.status_message = Some("Indexed search on.".to_string());
        } else {
            if let Some(index) = &self.index {
                index.disable();
            }
            self.build_cancel.cancel();
            self.search_index = None;
            self.search_engine = UnifiedSearchEngine::live_only();
            self.index_status = IndexStatus::Disabled;
            self.rebuild_pending = None;
            self.cancel_list_search();
            self.request_view_refresh_now(cx);
            self.status_message = Some("Indexed search off.".to_string());
        }
        self.update_preview(cx);
        cx.notify();
    }

    /// Re-walks the open folder into the index on demand.
    pub fn rebuild_index(&mut self, cx: &mut Context<Self>) {
        if !self.indexed_search {
            self.set_indexed_search(true, cx);
            return;
        }
        let roots = self.index_roots();
        let names = roots
            .iter()
            .filter_map(|root| {
                root.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .collect::<Vec<_>>()
            .join(", ");
        self.status_message = Some(format!("Rebuilding index for {names}…"));
        self.request_index_build(roots, cx);
        cx.notify();
    }

    /// Roots the watcher keeps up to date: the home folder and the open one.
    pub(super) fn index_roots(&self) -> Vec<PathBuf> {
        let mut roots = vec![self.home_path.clone()];
        let current = self.current_path().to_path_buf();
        if !roots.iter().any(|root| same_path(root, &current)) {
            roots.push(current);
        }
        roots
    }

    /// Short status text for the status bar: run state, matches, or nothing.
    #[must_use]
    pub fn search_status_label(&self) -> Option<String> {
        if self.search_query.trim().is_empty() {
            return None;
        }
        Some(match self.search_run.status() {
            SearchStatus::Running { matches: 0 } => "Searching…".to_string(),
            SearchStatus::Running { matches } => format!("Searching… ({matches})"),
            SearchStatus::Done { matches } => format!("{matches} matches"),
            SearchStatus::Failed { message } => format!("Search failed · {message}"),
            SearchStatus::Idle => format!("{} matches", self.entries.len()),
        })
    }

    // ---- Index lifecycle (worker events + blocking builds) ----

    /// Consumes the index worker's events on the GPUI thread.
    pub(super) fn start_index_event_loop(
        &mut self,
        mut events: mpsc::UnboundedReceiver<IndexEvent>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            while let Some(event) = events.recv().await {
                let alive = this
                    .update(cx, |explorer, cx| explorer.handle_index_event(event, cx))
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn handle_index_event(&mut self, event: IndexEvent, cx: &mut Context<Self>) {
        match event {
            IndexEvent::Ready { index, backend } => {
                self.search_index = Some(Arc::clone(&index));
                self.search_engine = UnifiedSearchEngine::with_index(index);
                self.index_backend = backend;
                if !self.index_status.is_busy() {
                    self.index_status = IndexStatus::Watching {
                        indexed: 0,
                        backend,
                    };
                }
                if let Some(roots) = self.rebuild_pending.take() {
                    self.start_index_build(roots, cx);
                }
                // Queries that fell back to a live walk get a second chance now.
                self.restart_list_search_if_active(cx);
            }
            IndexEvent::BackendChanged { backend } => {
                self.index_backend = backend;
                if let IndexStatus::Watching { indexed, .. } = self.index_status {
                    self.index_status = IndexStatus::Watching { indexed, backend };
                }
            }
            IndexEvent::Disabled => {
                self.search_index = None;
                self.search_engine = UnifiedSearchEngine::live_only();
                self.index_backend = IndexBackendMode::StandardWatcher;
                self.index_status = IndexStatus::Disabled;
            }
            IndexEvent::Failed { message } => {
                self.index_status = IndexStatus::Failed {
                    message: message.clone(),
                };
                self.status_message = Some(message);
            }
        }
        cx.notify();
    }

    pub(super) fn restart_list_search_if_active(&mut self, cx: &mut Context<Self>) {
        if self.indexed_search && !self.search_query.trim().is_empty() {
            self.start_list_search(false, cx);
        }
    }

    /// Walks `root` into the index once it is open.
    pub(super) fn request_index_build(&mut self, roots: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.search_index.is_some() {
            self.start_index_build(roots, cx);
        } else {
            // The worker still opens the database; build as soon as it is ready.
            self.rebuild_pending = Some(roots);
            cx.notify();
        }
    }

    /// Runs `index_directory` plus a reconcile of `root` on the blocking pool,
    /// never on the UI thread.
    pub(super) fn start_index_build(&mut self, roots: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(shared) = self.search_index.clone() else {
            self.rebuild_pending = Some(roots);
            return;
        };
        let Some(root) = roots.first().cloned() else {
            return;
        };
        self.rebuild_pending = None;
        self.build_cancel.cancel();
        let cancel = CancellationToken::new();
        self.build_cancel = cancel.clone();
        self.build_generation = self.build_generation.next();
        let generation = self.build_generation;
        self.index_status = IndexStatus::Building { root: root.clone() };

        let build_roots = roots.clone();
        let (tx, rx) = oneshot::channel();
        self.runtime.spawn(async move {
            let indexed = tokio::task::spawn_blocking(move || -> OnyxResult<usize> {
                if cancel.is_cancelled() {
                    return Err(OnyxError::Cancelled);
                }
                let mut total = 0usize;
                for root in &build_roots {
                    if cancel.is_cancelled() {
                        return Err(OnyxError::Cancelled);
                    }
                    total += shared.index_directory(root, &cancel)?;
                    shared.reconcile_directory_with_cancel(root, &cancel)?;
                }
                Ok(total)
            })
            .await;
            let result = match indexed {
                Ok(inner) => inner,
                Err(error) => Err(OnyxError::Search {
                    message: format!("index worker failed: {error}"),
                }),
            };
            let _ = tx.send(result);
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                explorer.finish_index_build(generation, result, cx);
            });
        })
        .detach();

        self.ensure_led_animation(cx);
        cx.notify();
    }

    pub(super) fn finish_index_build(
        &mut self,
        generation: GenerationId,
        result: OnyxResult<usize>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.build_generation {
            return;
        }
        match result {
            Ok(count) => {
                self.index_status = IndexStatus::Watching {
                    indexed: count,
                    backend: self.index_backend,
                };
                self.status_message = Some(format!("Indexed {count} items."));
            }
            Err(OnyxError::Cancelled) => {
                self.index_status = IndexStatus::Watching {
                    indexed: 0,
                    backend: self.index_backend,
                };
            }
            Err(error) => {
                self.index_status = IndexStatus::Failed {
                    message: error.to_string(),
                };
                self.status_message = Some(format!("Indexing failed · {error}"));
            }
        }
        // The fresh entries can now answer the query without a live walk.
        self.restart_list_search_if_active(cx);
        cx.notify();
    }
}
