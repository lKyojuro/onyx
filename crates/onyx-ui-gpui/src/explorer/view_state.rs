use super::*;

impl OnyxExplorer {
    // ---- Sorting, View Mode, Favorites, Sidebar, Theme ----

    pub fn sort_by_in(&mut self, pane: PaneId, column: SortColumn, cx: &mut Context<Self>) {
        match pane {
            PaneId::Primary => {
                self.sort_spec.direction = if self.sort_spec.column == column {
                    self.sort_spec.direction.toggled()
                } else {
                    SortDirection::Ascending
                };
                self.sort_spec.column = column;
                if let Some(tab) = self.tabs.active_tab_mut() {
                    tab.sort = self.sort_spec;
                }
            }
            PaneId::Secondary => {
                self.secondary.sort_spec.direction = if self.secondary.sort_spec.column == column {
                    self.secondary.sort_spec.direction.toggled()
                } else {
                    SortDirection::Ascending
                };
                self.secondary.sort_spec.column = column;
                if let Some(tab) = self.secondary.tabs.active_tab_mut() {
                    tab.sort = self.secondary.sort_spec;
                }
            }
        }
        self.record_folder_override_in(pane);
        self.persist_session();
        self.apply_filter_and_sort_preserving_selection();
        cx.notify();
    }

    pub(super) fn apply_filter_and_sort(&mut self) {
        // Search hits are ranked by the index and already filtered; the browse
        // lists must not overwrite them while a search is on screen.
        if self.list_mode == ListMode::Search {
            return;
        }
        let needle = self.search_query.trim();
        let flatten_root = self.flatten_mode.then(|| self.current_path());
        let primary_filtered = build_view_entries(
            &self.all_entries,
            self.sort_spec,
            needle,
            &self.folder_sizes,
            self.extension_filter.as_deref(),
            flatten_root,
        );
        if self.pane_tree_mode_active(PaneId::Primary) {
            self.tree_state.update_root_entries(primary_filtered);
            let sizes = self.folder_size_snapshot();
            self.tree_rows = self.tree_state.flatten(self.sort_spec, &sizes);
            self.entries = self.tree_rows.iter().map(|r| r.entry.clone()).collect();
        } else {
            self.tree_rows.clear();
            self.entries = if self.group_by != GroupByMode::None {
                group_entries(&primary_filtered, self.group_by)
                    .into_iter()
                    .flat_map(|g| g.entries)
                    .collect()
            } else {
                primary_filtered
            };
        }

        let secondary_filtered = build_view_entries(
            &self.secondary.all_entries,
            self.secondary.sort_spec,
            needle,
            &self.folder_sizes,
            None,
            None,
        );
        if self.pane_tree_mode_active(PaneId::Secondary) {
            self.secondary
                .tree_state
                .update_root_entries(secondary_filtered);
            let sizes = self.folder_size_snapshot();
            self.secondary.tree_rows = self
                .secondary
                .tree_state
                .flatten(self.secondary.sort_spec, &sizes);
            self.secondary.entries = self
                .secondary
                .tree_rows
                .iter()
                .map(|r| r.entry.clone())
                .collect();
        } else {
            self.secondary.tree_rows.clear();
            self.secondary.entries = if self.secondary.group_by != GroupByMode::None {
                group_entries(&secondary_filtered, self.secondary.group_by)
                    .into_iter()
                    .flat_map(|g| g.entries)
                    .collect()
            } else {
                secondary_filtered
            };
        }
    }

    pub(super) fn apply_filter_and_sort_preserving_selection(&mut self) {
        let primary_sel = self.capture_pane_selection_paths(PaneId::Primary);
        let secondary_sel = self.capture_pane_selection_paths(PaneId::Secondary);
        self.apply_filter_and_sort();
        self.restore_pane_selection_paths(PaneId::Primary, primary_sel, None);
        self.restore_pane_selection_paths(PaneId::Secondary, secondary_sel, None);
    }

    pub(super) fn capture_pane_selection_paths(
        &self,
        pane: PaneId,
    ) -> (Vec<PathBuf>, Option<PathBuf>) {
        let entries = self.pane_entries(pane);
        let selected_paths: Vec<PathBuf> = self
            .pane_selection(pane)
            .indices()
            .iter()
            .filter_map(|&idx| entries.get(idx).map(|e| e.path.clone()))
            .collect();
        let lead_path = self
            .pane_selected_index(pane)
            .and_then(|idx| entries.get(idx).map(|e| e.path.clone()));
        (selected_paths, lead_path)
    }

    pub(super) fn restore_pane_selection_paths(
        &mut self,
        pane: PaneId,
        captured: (Vec<PathBuf>, Option<PathBuf>),
        fallback_path: Option<&Path>,
    ) {
        let (selected_paths, lead_path) = captured;
        let entries = self.pane_entries(pane);
        let mut indices = BTreeSet::new();
        for path in &selected_paths {
            if let Some(pos) = entries.iter().position(|e| same_path(&e.path, path)) {
                indices.insert(pos);
            }
        }
        let mut lead_idx = lead_path
            .as_deref()
            .and_then(|lp| entries.iter().position(|e| same_path(&e.path, lp)));
        if indices.is_empty()
            && let Some(fb) = fallback_path
            && let Some(pos) = entries.iter().position(|e| same_path(&e.path, fb))
        {
            indices.insert(pos);
            lead_idx = Some(pos);
        }
        let next_lead = lead_idx.or_else(|| indices.iter().next().copied());
        if let Some(anchor) = next_lead {
            self.pane_selection_mut(pane)
                .apply_marquee(indices, &BTreeSet::new(), false);
            match pane {
                PaneId::Primary => self.selected_index = Some(anchor),
                PaneId::Secondary => self.secondary.selected_index = Some(anchor),
            }
        } else {
            self.clear_pane_selection(pane);
        }
    }

    pub(super) fn sync_tree_view_in(
        &mut self,
        pane: PaneId,
        captured: (Vec<PathBuf>, Option<PathBuf>),
        fallback_path: Option<&Path>,
    ) {
        let sizes = self.folder_size_snapshot();
        match pane {
            PaneId::Primary => {
                if self.pane_tree_mode_active(PaneId::Primary) {
                    self.tree_rows = self.tree_state.flatten(self.sort_spec, &sizes);
                    self.entries = self.tree_rows.iter().map(|r| r.entry.clone()).collect();
                } else {
                    self.tree_rows.clear();
                }
            }
            PaneId::Secondary => {
                if self.pane_tree_mode_active(PaneId::Secondary) {
                    self.secondary.tree_rows = self
                        .secondary
                        .tree_state
                        .flatten(self.secondary.sort_spec, &sizes);
                    self.secondary.entries = self
                        .secondary
                        .tree_rows
                        .iter()
                        .map(|r| r.entry.clone())
                        .collect();
                } else {
                    self.secondary.tree_rows.clear();
                }
            }
        }
        self.restore_pane_selection_paths(pane, captured, fallback_path);
    }

    pub(super) fn cancel_all_tree_loads(&mut self, pane: PaneId) {
        let map = match pane {
            PaneId::Primary => &mut self.tree_cancel,
            PaneId::Secondary => &mut self.secondary.tree_cancel,
        };
        let cancelled: Vec<(PathBuf, GenerationId)> = map
            .drain()
            .map(|(path, (gen_id, token))| {
                token.cancel();
                (path, gen_id)
            })
            .collect();
        let tree_state = match pane {
            PaneId::Primary => &mut self.tree_state,
            PaneId::Secondary => &mut self.secondary.tree_state,
        };
        for (path, gen_id) in cancelled {
            tree_state.clear_loading(&path, gen_id);
        }
    }

    pub(super) fn refresh_expanded_tree_subtrees(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        if !self.pane_tree_mode_active(pane) {
            return;
        }
        let expanded = match pane {
            PaneId::Primary => self.tree_state.expanded_dirs(),
            PaneId::Secondary => self.secondary.tree_state.expanded_dirs(),
        };
        for subdir in expanded {
            self.directories.invalidate(&subdir);
            self.refresh_tree_subtree(pane, subdir, cx);
        }
    }

    /// Expands or collapses a folder inline inside Details tree view.
    pub fn toggle_tree_folder(
        &mut self,
        pane: PaneId,
        path: PathBuf,
        depth: usize,
        recursive: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.pane_tree_mode_active(pane) {
            return;
        }
        let captured = self.capture_pane_selection_paths(pane);
        let expanded = match pane {
            PaneId::Primary => self.tree_state.is_expanded(&path),
            PaneId::Secondary => self.secondary.tree_state.is_expanded(&path),
        };
        if expanded {
            self.ui_anim.trigger_tree_chevron(path.clone(), false);
            let collapsed_paths = match pane {
                PaneId::Primary => self.tree_state.collapse(&path, recursive),
                PaneId::Secondary => self.secondary.tree_state.collapse(&path, recursive),
            };
            let tree_cancel = match pane {
                PaneId::Primary => &mut self.tree_cancel,
                PaneId::Secondary => &mut self.secondary.tree_cancel,
            };
            for p in collapsed_paths {
                if let Some((_, tok)) = tree_cancel.remove(&p) {
                    tok.cancel();
                }
            }
            self.sync_tree_view_in(pane, captured, Some(&path));
            self.update_preview(cx);
            cx.notify();
            return;
        }

        let (gen_val, parent_cancel) = match pane {
            PaneId::Primary => {
                self.tree_generation = self.tree_generation.next();
                (self.tree_generation, self.cancel_token.clone())
            }
            PaneId::Secondary => {
                self.secondary.tree_generation = self.secondary.tree_generation.next();
                (
                    self.secondary.tree_generation,
                    self.secondary.cancel_token.clone(),
                )
            }
        };
        let action = match pane {
            PaneId::Primary => self.tree_state.expand(&path, depth, gen_val),
            PaneId::Secondary => self.secondary.tree_state.expand(&path, depth, gen_val),
        };
        match action {
            TreeToggleAction::NeedsLoad {
                path: target,
                generation,
            } => {
                if let Some(mut cached) = self.directories.get(&target) {
                    let sort = self.pane_sort_spec(pane);
                    sort_entries(&mut cached, sort);
                    let applied = match pane {
                        PaneId::Primary => {
                            self.tree_state
                                .apply_loaded_children(&target, generation, Ok(cached))
                        }
                        PaneId::Secondary => self.secondary.tree_state.apply_loaded_children(
                            &target,
                            generation,
                            Ok(cached),
                        ),
                    };
                    if applied {
                        self.ui_anim.trigger_tree_chevron(target.clone(), true);
                        self.ui_anim.trigger_tree_expand(target.clone());
                        self.sync_tree_view_in(pane, captured, None);
                        self.queue_entry_icons(cx);
                        cx.notify();
                        return;
                    }
                }
                self.ui_anim.trigger_tree_chevron(target.clone(), true);
                self.sync_tree_view_in(pane, captured, None);
                self.spawn_tree_subtree_load(pane, target, generation, parent_cancel, cx);
                cx.notify();
            }
            TreeToggleAction::AlreadyLoaded => {
                self.ui_anim.trigger_tree_chevron(path.clone(), true);
                self.ui_anim.trigger_tree_expand(path.clone());
                self.sync_tree_view_in(pane, captured, None);
                self.queue_entry_icons(cx);
                cx.notify();
            }
            TreeToggleAction::Collapsed | TreeToggleAction::Ignored => {}
        }
    }

    pub(super) fn spawn_tree_subtree_load(
        &mut self,
        pane: PaneId,
        target: PathBuf,
        generation: GenerationId,
        parent_cancel: CancellationToken,
        cx: &mut Context<Self>,
    ) {
        let child_cancel = parent_cancel.child_token();
        let tree_cancel = match pane {
            PaneId::Primary => &mut self.tree_cancel,
            PaneId::Secondary => &mut self.secondary.tree_cancel,
        };
        if let Some((_, prev)) =
            tree_cancel.insert(target.clone(), (generation, child_cancel.clone()))
        {
            prev.cancel();
        }
        let sort = self.pane_sort_spec(pane);
        let options = EnumerationOptions {
            show_hidden: self.show_hidden,
            show_system: self.config.show_system,
            sort,
            ..EnumerationOptions::default()
        };
        let runtime = Arc::clone(&self.runtime);
        let task_target = target.clone();
        let (tx, rx) = oneshot::channel();
        runtime.spawn(async move {
            let result = FsEngine::new()
                .enumerate_dir(task_target, generation, options, child_cancel)
                .await;
            let _ = tx.send(result);
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                let remove_token =
                    |map: &mut HashMap<PathBuf, (GenerationId, CancellationToken)>| {
                        if map
                            .get(&target)
                            .is_some_and(|(pending_gen, _)| *pending_gen == generation)
                        {
                            map.remove(&target);
                        }
                    };
                match pane {
                    PaneId::Primary => remove_token(&mut explorer.tree_cancel),
                    PaneId::Secondary => remove_token(&mut explorer.secondary.tree_cancel),
                }

                let captured = explorer.capture_pane_selection_paths(pane);
                if matches!(&result, Err(OnyxError::Cancelled)) {
                    let cleared = match pane {
                        PaneId::Primary => explorer.tree_state.clear_loading(&target, generation),
                        PaneId::Secondary => explorer
                            .secondary
                            .tree_state
                            .clear_loading(&target, generation),
                    };
                    if cleared {
                        explorer.sync_tree_view_in(pane, captured, None);
                        cx.notify();
                    }
                    return;
                }

                let sort = explorer.pane_sort_spec(pane);
                let mapped = match result {
                    Ok(mut entries) => {
                        sort_entries(&mut entries, sort);
                        explorer.directories.put(target.clone(), entries.clone());
                        Ok(entries)
                    }
                    Err(err) => Err(err.to_string()),
                };
                let applied = match pane {
                    PaneId::Primary => explorer
                        .tree_state
                        .apply_loaded_children(&target, generation, mapped),
                    PaneId::Secondary => explorer
                        .secondary
                        .tree_state
                        .apply_loaded_children(&target, generation, mapped),
                };
                if !applied {
                    return;
                }
                explorer.ui_anim.trigger_tree_expand(target.clone());
                explorer.sync_tree_view_in(pane, captured, None);
                explorer.queue_entry_icons(cx);
                explorer.update_preview(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn collapse_all_tree_folders(&mut self, cx: &mut Context<Self>) {
        let pane = self.active_pane;
        if !self.pane_tree_mode_active(pane) {
            return;
        }
        let captured = self.capture_pane_selection_paths(pane);
        let cleared = match pane {
            PaneId::Primary => self.tree_state.clear_expanded(),
            PaneId::Secondary => self.secondary.tree_state.clear_expanded(),
        };
        if cleared.is_empty() {
            return;
        }
        self.cancel_all_tree_loads(pane);
        self.sync_tree_view_in(pane, captured, None);
        self.update_preview(cx);
        self.status_message = Some("Collapsed all expanded folders.".to_string());
        cx.notify();
    }

    /// Short display label for a [`GroupByMode`].
    #[must_use]
    pub const fn group_by_label(mode: GroupByMode) -> &'static str {
        match mode {
            GroupByMode::None => "Group",
            GroupByMode::Kind => "Group: Type",
            GroupByMode::Extension => "Group: Ext",
            GroupByMode::ModifiedDate => "Group: Date",
            GroupByMode::Size => "Group: Size",
        }
    }

    /// Cycles the active Group-By mode (`None -> Kind -> Extension -> ModifiedDate -> Size -> None`).
    pub fn cycle_group_by(&mut self, cx: &mut Context<Self>) {
        let pane = self.active_pane;
        let next = match self.pane_group_by(pane) {
            GroupByMode::None => GroupByMode::Kind,
            GroupByMode::Kind => GroupByMode::Extension,
            GroupByMode::Extension => GroupByMode::ModifiedDate,
            GroupByMode::ModifiedDate => GroupByMode::Size,
            GroupByMode::Size => GroupByMode::None,
        };
        match pane {
            PaneId::Primary => {
                self.group_by = next;
                self.collapsed_groups.clear();
            }
            PaneId::Secondary => {
                self.secondary.group_by = next;
                self.secondary.collapsed_groups.clear();
            }
        }
        self.record_folder_override_in(pane);
        self.persist_session();
        self.apply_filter_and_sort_preserving_selection();
        self.status_message = Some(match next {
            GroupByMode::None => "Grouping turned off.".to_string(),
            mode => format!("Grouped by {}.", Self::group_by_label(mode)),
        });
        cx.notify();
    }

    /// Toggles whether a group section header is collapsed in Details view.
    pub fn toggle_group_collapsed_in(&mut self, pane: PaneId, key: &str, cx: &mut Context<Self>) {
        let set = match pane {
            PaneId::Primary => &mut self.collapsed_groups,
            PaneId::Secondary => &mut self.secondary.collapsed_groups,
        };
        if !set.remove(key) {
            set.insert(key.to_string());
        }
        cx.notify();
    }

    /// Returns whether the given group key is currently collapsed.
    #[must_use]
    pub fn is_group_collapsed_in(&self, pane: PaneId, key: &str) -> bool {
        match pane {
            PaneId::Primary => self.collapsed_groups.contains(key),
            PaneId::Secondary => self.secondary.collapsed_groups.contains(key),
        }
    }

    pub fn toggle_view_mode(&mut self, cx: &mut Context<Self>) {
        let pane = self.active_pane;
        let next = match self.pane_view_mode(pane) {
            ViewMode::Details | ViewMode::List => ViewMode::Grid,
            ViewMode::Grid => ViewMode::Details,
        };
        match pane {
            PaneId::Primary => self.view_mode = next,
            PaneId::Secondary => self.secondary.view_mode = next,
        }
        self.record_folder_override_in(pane);
        self.persist_session();
        self.apply_filter_and_sort_preserving_selection();
        if self.pane_view_mode(PaneId::Primary) == ViewMode::Grid
            || (self.dual_pane && self.pane_view_mode(PaneId::Secondary) == ViewMode::Grid)
        {
            self.queue_thumbnails(cx);
        } else {
            self.thumbnail_cancel.cancel();
        }
        cx.notify();
    }

    pub fn toggle_hidden(&mut self, cx: &mut Context<Self>) {
        self.set_show_hidden(!self.show_hidden, cx);
    }

    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_visible = !self.sidebar_visible;
        self.ui_anim.trigger_sidebar_slide(self.sidebar_visible);
        self.layout_touched = true;
        self.persist_session();
        cx.notify();
    }
}
