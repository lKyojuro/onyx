use super::*;
use gpui_kit::EntityId;
use onyx_core::sort::compare_entries;
use rayon::prelude::ParallelSliceMut;
use std::sync::OnceLock;

// ---- Off-thread filter and sort ----
//
// `apply_filter_and_sort` is the synchronous path: it clones `all_entries` and sorts the clone
// on the caller's thread. The filter box used to call it from `InputEvent::Change`, so on a
// 100k-entry folder every typed character paid for a full clone plus a serial sort on the UI
// thread. The keystroke path now goes through [`OnyxExplorer::request_view_refresh`]:
//
// 1. the request opens the next generation of this window's [`ViewRefreshGate`] and cancels the
//    job it supersedes;
// 2. it waits out [`VIEW_REFRESH_DEBOUNCE`] on the background executor, so a burst of
//    keystrokes collapses into the one run that is still current when the window closes;
// 3. the inputs are captured once, on the UI thread - the only copy a refresh makes;
// 4. filtering, the folder-size overlay and the sort run on the blocking pool, with the Rayon
//    sort above [`PARALLEL_SORT_THRESHOLD`] entries;
// 5. the result arrives through `Entity::update` and is dropped unless its generation and its
//    inputs are still the ones the panes show.
//
// The synchronous path stays as it is: it is the placeholder the panes keep showing while a run
// is on its way, and it is what the callers that must have the new list in hand before they go on
// (reload, folder sizes, tags, group-by and view-mode changes) still use. The filter box and the
// column-header sort go through the async path below.

/// Debounce window between the last keystroke in the filter box and the run that rebuilds both
/// panes.
///
/// Long enough that typing `readme` is one run instead of six, short enough to feel immediate.
/// It also bounds how often the entries are copied for a worker.
pub(super) const VIEW_REFRESH_DEBOUNCE: Duration = Duration::from_millis(90);

/// Entry count from which a pane's list is ordered on the Rayon pool.
///
/// The cut-off `onyx-fs` uses for directory listings: below it, handing the slice to the pool
/// costs more than the serial sort.
const PARALLEL_SORT_THRESHOLD: usize = 2_048;

/// Generation and cancellation of one window's filter-and-sort job.
///
/// The newest request owns the gate. Only its generation may reach the panes, and opening the
/// next generation cancels the job before it, so a superseded run stops at its next checkpoint
/// instead of finishing work nobody will show.
#[derive(Debug, Default)]
pub(super) struct ViewRefreshGate {
    /// Generation of the newest request; a result of any other generation is dropped.
    generation: GenerationId,
    /// Cancelled when a newer request supersedes the job that owns it.
    cancel: CancellationToken,
}

impl ViewRefreshGate {
    /// Opens the next generation, cancels the job of the previous one, and returns this
    /// request's generation together with its own cancellation token.
    fn begin(&mut self) -> (GenerationId, CancellationToken) {
        self.cancel.cancel();
        self.cancel = CancellationToken::new();
        self.generation = self.generation.next();
        (self.generation, self.cancel.clone())
    }

    /// Whether `generation` is still the newest request of this window.
    #[must_use]
    fn accepts(&self, generation: GenerationId) -> bool {
        generation == self.generation && !self.cancel.is_cancelled()
    }
}

/// Refresh gates of every window, keyed by the explorer entity that owns them.
///
/// The gate belongs on the explorer, but its field list lives in `explorer/mod.rs`, which this
/// change does not own, so the gate sits beside the entity instead of inside it. An entry is
/// created by the window's first refresh and kept for the process lifetime: a gate that started
/// over at generation 1 could accept a result an earlier job of the same window still owes the
/// panes.
static VIEW_REFRESH_GATES: OnceLock<Mutex<HashMap<EntityId, ViewRefreshGate>>> = OnceLock::new();

/// Borrows the refresh gates, treating a poisoned lock as intact: the gate holds no state a
/// panic could leave half-written.
fn view_refresh_gates() -> std::sync::MutexGuard<'static, HashMap<EntityId, ViewRefreshGate>> {
    VIEW_REFRESH_GATES
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The view state a refresh was requested for.
///
/// Compared against the live state when a result lands: the folder generation alone would miss
/// a sort, a filter or a query that changed while the job ran.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ViewRefreshInputs {
    /// Generation of the open folder, so a navigation during the run invalidates the result.
    dir_generation: GenerationId,
    /// Filter text, trimmed, as both panes use it.
    needle: String,
    primary_sort: SortSpec,
    secondary_sort: SortSpec,
    /// Extension filter of the primary pane only, where the synchronous path applies it.
    extension_filter: Option<String>,
    /// Root of flatten mode for the primary pane only.
    flatten_root: Option<PathBuf>,
}

/// Both panes' filtered, ordered lists as a worker left them.
#[derive(Debug)]
struct ViewRefreshBuilt {
    /// Generation of the request that produced these lists.
    generation: GenerationId,
    /// Inputs they were built from, so they cannot land on a view that moved on.
    inputs: ViewRefreshInputs,
    primary: Vec<FileEntry>,
    secondary: Vec<FileEntry>,
    /// Selected items of each pane as they were when the refresh started, so a re-order or a
    /// filter keeps the same files selected instead of the same row indices.
    selection: ViewRefreshSelection,
}

/// Selection of both panes, carried across a rebuild.
#[derive(Debug, Default)]
struct ViewRefreshSelection {
    primary: (Vec<PathBuf>, Option<PathBuf>),
    secondary: (Vec<PathBuf>, Option<PathBuf>),
}

/// Whether a captured pane selection holds anything worth restoring.
fn has_selected_paths(captured: &(Vec<PathBuf>, Option<PathBuf>)) -> bool {
    !captured.0.is_empty() || captured.1.is_some()
}

/// Everything one filter-and-sort run needs, owned so it can leave the UI thread.
#[derive(Debug)]
struct ViewRefreshJob {
    generation: GenerationId,
    inputs: ViewRefreshInputs,
    /// Copy of the cached folder sizes the two sources can use, for the size overlay.
    folder_sizes: FolderSizeCache,
    primary_source: Vec<FileEntry>,
    secondary_source: Vec<FileEntry>,
    selection: ViewRefreshSelection,
}

impl ViewRefreshJob {
    /// Filters, overlays folder sizes and orders both panes; runs on the blocking pool.
    ///
    /// `cancel` is checked between the panes so a superseded run gives up instead of finishing.
    /// The Rayon sort itself is not interrupted - it is the last step of a pane and already
    /// parallel.
    fn run(self, cancel: &CancellationToken) -> Option<ViewRefreshBuilt> {
        if cancel.is_cancelled() {
            return None;
        }
        let primary = build_pane_entries(
            &self.primary_source,
            self.inputs.primary_sort,
            &self.inputs.needle,
            &self.folder_sizes,
            self.inputs.extension_filter.as_deref(),
            self.inputs.flatten_root.as_deref(),
        );
        if cancel.is_cancelled() {
            return None;
        }
        let secondary = build_pane_entries(
            &self.secondary_source,
            self.inputs.secondary_sort,
            &self.inputs.needle,
            &self.folder_sizes,
            None,
            None,
        );
        Some(ViewRefreshBuilt {
            generation: self.generation,
            inputs: self.inputs,
            primary,
            secondary,
            selection: self.selection,
        })
    }
}

/// Filters, overlays cached folder sizes and orders one pane's list, off the UI thread.
///
/// The empty-needle branch is the hot one and is reproduced here so that ordering a large folder
/// can use the Rayon sort; `build_view_entries` in `explorer/mod.rs`, which the synchronous path
/// calls, keeps sorting serially. A scored query still goes through `build_view_entries`, because
/// there the order is relevance rather than `sort_spec`, and the ranking rules must not be
/// duplicated.
fn build_pane_entries(
    source: &[FileEntry],
    sort_spec: SortSpec,
    needle: &str,
    folder_sizes: &FolderSizeCache,
    extension_filter: Option<&str>,
    flatten_root: Option<&Path>,
) -> Vec<FileEntry> {
    let query = needle.trim();
    if !query.is_empty() {
        return super::build_view_entries(
            source,
            sort_spec,
            query,
            folder_sizes,
            extension_filter,
            flatten_root,
        );
    }
    let ext_filter = extension_filter
        .map(str::trim)
        .map(|filter| filter.trim_start_matches('.'))
        .filter(|filter| !filter.is_empty());
    let mut entries: Vec<FileEntry> = source
        .iter()
        .filter(|entry| extension_matches(entry, ext_filter))
        .cloned()
        .collect();
    for entry in &mut entries {
        if entry.is_dir()
            && let Some(cached) = folder_sizes.get(&entry.path)
        {
            entry.size = cached.total_bytes;
        }
    }
    sort_view_entries(&mut entries, sort_spec);
    entries
}

/// Whether `entry` passes the extension filter of the filter box.
///
/// The same rules as the synchronous builder: `__dir__` selects folders, any other value selects
/// files with that extension, and no filter selects everything.
fn extension_matches(entry: &FileEntry, ext_filter: Option<&str>) -> bool {
    let Some(ext) = ext_filter else {
        return true;
    };
    if ext == "__dir__" {
        return entry.is_dir();
    }
    !entry.is_dir()
        && entry
            .extension
            .as_deref()
            .is_some_and(|entry_ext| entry_ext.eq_ignore_ascii_case(ext))
}

/// Orders a pane's list, spreading the comparison over the Rayon pool for large folders.
fn sort_view_entries(entries: &mut [FileEntry], sort_spec: SortSpec) {
    if entries.len() >= PARALLEL_SORT_THRESHOLD {
        entries.par_sort_by(|first, second| compare_entries(first, second, sort_spec));
    } else {
        sort_entries(entries, sort_spec);
    }
}

/// Copies the cached folder sizes the sources can use into a cache the worker owns.
///
/// `FolderSizeCache` has no iterator, so one lookup per folder of the listing is the only way to
/// carry its sizes across: a few hundred hits, and no entry of the listing is copied for it. An
/// empty cache - the common case in folders whose sizes were never scanned - skips the loop.
fn folder_sizes_for(sources: &[&[FileEntry]], cache: &FolderSizeCache) -> FolderSizeCache {
    let snapshot = FolderSizeCache::new(cache.capacity());
    if cache.is_empty() {
        return snapshot;
    }
    for entry in sources.iter().flat_map(|source| source.iter()) {
        if entry.is_dir()
            && let Some(size) = cache.get(&entry.path)
        {
            snapshot.put(&entry.path, size);
        }
    }
    snapshot
}

/// Waits out the debounce window, or gives up as soon as a newer request supersedes this one.
///
/// `sleep` is the wait itself: the UI path passes the background executor's timer, the tests a
/// plain `tokio::time::sleep`, so both exercise the same coalescing rule instead of a copy of it.
async fn wait_out_view_refresh_debounce<S>(
    cancel: &CancellationToken,
    debounce: bool,
    sleep: S,
) -> bool
where
    S: std::future::Future<Output = ()>,
{
    if debounce {
        tokio::select! {
            biased;
            () = cancel.cancelled() => return false,
            () = sleep => {}
        }
    }
    !cancel.is_cancelled()
}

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
        // Clicking a column header used to re-sort the whole folder on the UI thread; the
        // sorted list is built on a worker now, with the selection restored by path.
        self.request_view_refresh_now(cx);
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
        let primary = super::build_view_entries(
            &self.all_entries,
            self.sort_spec,
            needle,
            &self.folder_sizes,
            self.extension_filter.as_deref(),
            flatten_root,
        );
        let secondary = super::build_view_entries(
            &self.secondary.all_entries,
            self.secondary.sort_spec,
            needle,
            &self.folder_sizes,
            None,
            None,
        );
        self.apply_pane_view_lists(primary, secondary);
    }

    /// Rebuilds both panes' lists off the UI thread, debounced for typing.
    ///
    /// This is the keystroke path: it replaces the synchronous call the filter box used to make,
    /// so nothing it runs clones or sorts on the UI thread except the one input snapshot. The
    /// list on screen stays put until the result lands, which is what keeps typing responsive
    /// while a large folder is re-ordered.
    pub(super) fn request_view_refresh(&mut self, cx: &mut Context<Self>) {
        self.dispatch_view_refresh(true, cx);
    }

    /// Rebuilds both panes' lists off the UI thread without waiting out the debounce window.
    ///
    /// For changes that already ended an interaction, such as clearing the filter box or leaving
    /// indexed search.
    pub(super) fn request_view_refresh_now(&mut self, cx: &mut Context<Self>) {
        self.dispatch_view_refresh(false, cx);
    }

    /// Opens the next refresh generation and runs its job on the blocking pool.
    fn dispatch_view_refresh(&mut self, debounce: bool, cx: &mut Context<Self>) {
        let (generation, cancel) = view_refresh_gates()
            .entry(cx.entity_id())
            .or_default()
            .begin();
        let runtime = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let window = cx.background_executor().timer(VIEW_REFRESH_DEBOUNCE);
            if !wait_out_view_refresh_debounce(&cancel, debounce, window).await {
                // A newer keystroke took this request over while it waited; that one runs.
                return;
            }
            let Some(job) = this
                .update(cx, |explorer, cx| {
                    explorer.start_view_refresh_job(generation, cx)
                })
                .ok()
                .flatten()
            else {
                return;
            };
            let worker_cancel = cancel.clone();
            let Ok(Some(built)) = runtime
                .spawn_blocking(move || job.run(&worker_cancel))
                .await
            else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| explorer.apply_view_refresh(built, cx));
        })
        .detach();
    }

    /// Captures the inputs of one refresh on the UI thread, or `None` when it is stale.
    ///
    /// The result is the whole job: both panes' entries, the folder sizes they can use and the
    /// state the lists are built for. The entry copies here are the only work a refresh does on
    /// the UI thread, once per keystroke burst.
    fn start_view_refresh_job(
        &mut self,
        generation: GenerationId,
        cx: &Context<Self>,
    ) -> Option<ViewRefreshJob> {
        // A search took the pane over while this request waited: browse rows must not land on
        // top of its hits.
        if self.list_mode == ListMode::Search || !self.view_refresh_accepts(generation, cx) {
            return None;
        }
        let inputs = self.view_refresh_inputs();
        let selection = ViewRefreshSelection {
            primary: self.capture_pane_selection_paths(PaneId::Primary),
            secondary: self.capture_pane_selection_paths(PaneId::Secondary),
        };
        let primary_source = self.all_entries.clone();
        let secondary_source = self.secondary.all_entries.clone();
        let folder_sizes =
            folder_sizes_for(&[&primary_source, &secondary_source], &self.folder_sizes);
        Some(ViewRefreshJob {
            generation,
            inputs,
            folder_sizes,
            primary_source,
            secondary_source,
            selection,
        })
    }

    /// The view state both panes show, recorded as a refresh takes its inputs.
    fn view_refresh_inputs(&self) -> ViewRefreshInputs {
        ViewRefreshInputs {
            dir_generation: self.generation,
            needle: self.search_query.trim().to_string(),
            primary_sort: self.sort_spec,
            secondary_sort: self.secondary.sort_spec,
            extension_filter: self.extension_filter.clone(),
            flatten_root: self.flatten_mode.then(|| self.current_path().to_path_buf()),
        }
    }

    /// Whether `generation` is still this window's newest refresh request.
    fn view_refresh_accepts(&self, generation: GenerationId, cx: &Context<Self>) -> bool {
        view_refresh_gates()
            .get(&cx.entity_id())
            .is_some_and(|gate| gate.accepts(generation))
    }

    /// Installs a worker-built pair of lists, unless the view moved on while it ran.
    ///
    /// The result is dropped when a newer refresh was requested, when the folder, query, sort,
    /// extension filter or flatten root changed, or when a search took the pane over. The panes
    /// then keep what the newer request put there, which is what makes a slow run harmless.
    fn apply_view_refresh(&mut self, built: ViewRefreshBuilt, cx: &mut Context<Self>) {
        if self.list_mode == ListMode::Search
            || !self.view_refresh_accepts(built.generation, cx)
            || built.inputs != self.view_refresh_inputs()
        {
            return;
        }
        self.apply_pane_view_lists(built.primary, built.secondary);
        // Re-ordering or filtering leaves the same files under different row indices, so the
        // selection is restored by path - the rule the synchronous sort path applies too. A
        // pane that had nothing selected keeps whatever the user picked while the run was out.
        let ViewRefreshSelection {
            primary: primary_selection,
            secondary: secondary_selection,
        } = built.selection;
        if has_selected_paths(&primary_selection) {
            self.restore_pane_selection_paths(PaneId::Primary, primary_selection, None);
        }
        if has_selected_paths(&secondary_selection) {
            self.restore_pane_selection_paths(PaneId::Secondary, secondary_selection, None);
        }
        self.queue_entry_icons(cx);
        self.update_preview(cx);
        self.queue_thumbnails(cx);
        cx.notify();
    }

    /// Installs the filtered, ordered lists of both panes.
    ///
    /// Shared by the synchronous path and the async one, so tree rows, group sections and the
    /// plain list stay identical whichever path produced the lists.
    fn apply_pane_view_lists(&mut self, primary: Vec<FileEntry>, secondary: Vec<FileEntry>) {
        if self.pane_tree_mode_active(PaneId::Primary) {
            self.tree_state.update_root_entries(primary);
            let sizes = self.folder_size_snapshot();
            self.tree_rows = self.tree_state.flatten(self.sort_spec, &sizes);
            self.entries = self.tree_rows.iter().map(|r| r.entry.clone()).collect();
        } else {
            self.tree_rows.clear();
            self.entries = if self.group_by != GroupByMode::None {
                group_entries(&primary, self.group_by)
                    .into_iter()
                    .flat_map(|g| g.entries)
                    .collect()
            } else {
                primary
            };
        }

        if self.pane_tree_mode_active(PaneId::Secondary) {
            self.secondary.tree_state.update_root_entries(secondary);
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
                group_entries(&secondary, self.secondary.group_by)
                    .into_iter()
                    .flat_map(|g| g.entries)
                    .collect()
            } else {
                secondary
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// One entry with the fields the builders read.
    fn test_entry(name: &str, kind: FileKind, size: u64, modified: i64) -> FileEntry {
        FileEntry {
            path: PathBuf::from(format!(r"C:\Root\{name}")),
            name: name.to_string(),
            extension: Path::new(name)
                .extension()
                .map(|ext| ext.to_string_lossy().into_owned()),
            kind,
            size,
            modified: Some(modified),
            created: Some(modified),
            attributes: FileAttributes::default(),
            is_symlink: false,
            symlink_target: None,
            type_label: if kind.is_dir() {
                "File folder".to_string()
            } else {
                "File".to_string()
            },
        }
    }

    /// A listing with folders, files, mixed sizes and two extensions.
    fn synthetic_entries(count: usize) -> Vec<FileEntry> {
        (0..count)
            .map(|index| {
                let name = if index % 5 == 0 {
                    format!("folder_{index:05}")
                } else if index % 3 == 0 {
                    format!("file_{index:05}.rs")
                } else {
                    format!("file_{index:05}.txt")
                };
                let kind = if index % 5 == 0 {
                    FileKind::Directory
                } else {
                    FileKind::File
                };
                let size = u64::try_from(index).unwrap_or(0) * 7 % 100_000;
                let modified = 1_700_000_000 + i64::try_from(index % 1_000).unwrap_or(0);
                test_entry(&name, kind, size, modified)
            })
            .collect()
    }

    /// The view state the input tests compare against.
    fn sample_inputs() -> ViewRefreshInputs {
        ViewRefreshInputs {
            dir_generation: GenerationId::new(7),
            needle: "read".to_string(),
            primary_sort: SortSpec::default(),
            secondary_sort: SortSpec::default(),
            extension_filter: None,
            flatten_root: None,
        }
    }

    #[test]
    fn gate_accepts_only_the_newest_generation() {
        let mut gate = ViewRefreshGate::default();
        let (first, first_cancel) = gate.begin();
        assert!(gate.accepts(first));

        let (second, second_cancel) = gate.begin();
        assert!(
            second > first,
            "every request opens a fresh generation, never a re-used one"
        );
        assert!(gate.accepts(second));
        assert!(
            !gate.accepts(first),
            "a superseded generation must not reach the panes"
        );
        assert!(
            first_cancel.is_cancelled(),
            "the superseded job must be told to stop"
        );
        assert!(!second_cancel.is_cancelled());
    }

    #[test]
    fn a_late_result_of_an_older_generation_is_dropped() {
        let mut gate = ViewRefreshGate::default();
        // The older job is still running when the newer one is requested and lands.
        let (older, _older_cancel) = gate.begin();
        let (newer, _newer_cancel) = gate.begin();

        let mut shown: Vec<&str> = Vec::new();
        if gate.accepts(newer) {
            shown = vec!["newer"];
        }
        // The slow, older result arrives after the newer one and must not overwrite it.
        if gate.accepts(older) {
            shown = vec!["older"];
        }
        assert_eq!(shown, vec!["newer"]);
    }

    #[test]
    fn a_result_of_another_folder_or_query_does_not_match_the_live_view() {
        assert_eq!(
            sample_inputs(),
            sample_inputs(),
            "the same view state compares equal"
        );

        let mut other_folder = sample_inputs();
        other_folder.dir_generation = GenerationId::new(8);
        assert_ne!(sample_inputs(), other_folder, "a navigation invalidates it");

        let mut other_sort = sample_inputs();
        other_sort.primary_sort = SortSpec {
            column: SortColumn::Size,
            direction: SortDirection::Descending,
            folders_first: true,
        };
        assert_ne!(sample_inputs(), other_sort, "a new sort invalidates it");

        let mut other_query = sample_inputs();
        other_query.needle = "readme".to_string();
        assert_ne!(sample_inputs(), other_query, "a new query invalidates it");

        let mut other_filter = sample_inputs();
        other_filter.extension_filter = Some("txt".to_string());
        assert_ne!(
            sample_inputs(),
            other_filter,
            "an extension filter invalidates it"
        );
    }

    /// One debounced refresh as the UI path runs it, without a GPUI context: wait out the
    /// window, build off the UI thread, then show the result only if it is still the newest.
    async fn run_debounced_refresh(
        gate: Arc<Mutex<ViewRefreshGate>>,
        needle: String,
        window: Duration,
        shown: Arc<Mutex<Vec<String>>>,
    ) {
        let (generation, cancel) = gate.lock().unwrap().begin();
        if !wait_out_view_refresh_debounce(&cancel, true, tokio::time::sleep(window)).await {
            return;
        }
        let built = tokio::task::spawn_blocking(move || needle).await.unwrap();
        if gate.lock().unwrap().accepts(generation) {
            shown.lock().unwrap().push(built);
        }
    }

    #[tokio::test]
    async fn two_requests_inside_the_window_produce_one_run() {
        // A window wide enough that the second keystroke always lands inside the first one's.
        let window = VIEW_REFRESH_DEBOUNCE * 4;
        let gate = Arc::new(Mutex::new(ViewRefreshGate::default()));
        let shown = Arc::new(Mutex::new(Vec::new()));

        let first = tokio::spawn(run_debounced_refresh(
            Arc::clone(&gate),
            "r".to_string(),
            window,
            Arc::clone(&shown),
        ));
        tokio::time::sleep(VIEW_REFRESH_DEBOUNCE).await;
        let second = tokio::spawn(run_debounced_refresh(
            Arc::clone(&gate),
            "re".to_string(),
            window,
            Arc::clone(&shown),
        ));
        first.await.unwrap();
        second.await.unwrap();

        assert_eq!(
            *shown.lock().unwrap(),
            vec!["re".to_string()],
            "one run for the burst, and it is the newest request's"
        );
    }

    #[test]
    fn the_worker_build_matches_the_synchronous_builder() {
        let entries = synthetic_entries(1_000);
        let sizes = FolderSizeCache::new(64);
        sizes.put(
            r"C:\Root\folder_00000",
            CachedFolderSize::new(4_096, 12, false),
        );
        sizes.put(
            r"C:\Root\folder_00005",
            CachedFolderSize::new(8_192, 30, false),
        );
        let specs = [
            SortSpec::default(),
            SortSpec {
                column: SortColumn::Name,
                direction: SortDirection::Descending,
                folders_first: true,
            },
            SortSpec {
                column: SortColumn::Size,
                direction: SortDirection::Descending,
                folders_first: false,
            },
            SortSpec {
                column: SortColumn::Modified,
                direction: SortDirection::Ascending,
                folders_first: true,
            },
        ];

        for spec in specs {
            for filter in [None, Some("txt"), Some(".rs"), Some("__dir__")] {
                let synchronous =
                    super::super::build_view_entries(&entries, spec, "", &sizes, filter, None);
                let worker = build_pane_entries(&entries, spec, "", &sizes, filter, None);
                assert_eq!(
                    synchronous, worker,
                    "sort {spec:?} and filter {filter:?} must order and filter alike"
                );
            }
        }
    }

    #[test]
    fn a_scored_query_keeps_the_shared_ranking() {
        let entries = synthetic_entries(200);
        let sizes = FolderSizeCache::new(16);
        let synchronous = super::super::build_view_entries(
            &entries,
            SortSpec::default(),
            "file_001",
            &sizes,
            None,
            None,
        );
        let worker = build_pane_entries(
            &entries,
            SortSpec::default(),
            "file_001",
            &sizes,
            None,
            None,
        );
        assert!(!worker.is_empty(), "the query has to match something");
        assert_eq!(synchronous, worker);
    }

    #[test]
    fn a_hundred_thousand_entries_are_ordered_off_the_ui_thread() {
        let entries = synthetic_entries(100_000);
        let sizes = FolderSizeCache::new(1_024);
        let spec = SortSpec::default();

        // Before: the synchronous path clones and sorts on the caller's thread.
        let started = Instant::now();
        let synchronous = super::super::build_view_entries(&entries, spec, "", &sizes, None, None);
        let synchronous_time = started.elapsed();

        // After, on the UI thread: the one input snapshot a request hands to a worker.
        let started = Instant::now();
        let snapshot = entries.clone();
        let snapshot_time = started.elapsed();

        // After, on the worker: everything the UI thread used to do.
        let started = Instant::now();
        let worker = build_pane_entries(&snapshot, spec, "", &sizes, None, None);
        let worker_time = started.elapsed();

        assert_eq!(
            synchronous, worker,
            "the worker build must order like the synchronous one"
        );
        println!(
            "100k entries: synchronous path {synchronous_time:?}, \
             new UI-thread snapshot {snapshot_time:?}, worker build {worker_time:?}"
        );
    }
}
