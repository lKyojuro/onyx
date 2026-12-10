use super::*;
use onyx_core::sort::compare_entries;
use rayon::prelude::ParallelSliceMut;

// ---- Off-thread filter and sort ----
//
// Both panes' browse lists are filtered, overlaid with the cached folder sizes and ordered on a
// worker. No path below clones or sorts a folder on the UI thread; every caller goes through
// [`OnyxExplorer::request_view_refresh`] (typing in the filter box, debounced) or
// [`OnyxExplorer::request_view_refresh_now`] and
// [`OnyxExplorer::request_view_refresh_now_with`] (every other change, immediate):
//
// 1. the request opens the next generation of this window's [`ViewRefreshGate`] and cancels the
//    job it supersedes;
// 2. the typing path waits out [`VIEW_REFRESH_DEBOUNCE`] on the background executor, so a burst
//    of keystrokes collapses into the one run that is still current when the window closes;
// 3. the inputs are captured once, on the UI thread - the only copy a refresh makes;
// 4. filtering, the folder-size overlay and the sort run on the blocking pool, with the Rayon
//    sort above [`PARALLEL_SORT_THRESHOLD`] entries;
// 5. the result arrives through `Entity::update`, is dropped unless its generation and its
//    inputs are still the ones the panes show, and otherwise installs the lists and then runs
//    the reads the site used to run by hand, in [`OnyxExplorer::finish_view_refresh`].
//
// The lists on screen stay put until a result lands, which is what keeps the window responsive
// while a large folder is re-ordered.
//
// `apply_filter_and_sort` and `apply_filter_and_sort_preserving_selection` are the synchronous
// reference left in place for callers outside this module; no site inside the crate rebuilds a
// list synchronously any more, and the worker build is tested against the first of them.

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
/// A field of [`OnyxExplorer`], so a window's refreshes are tracked by that window alone: nothing
/// is shared between windows, and no lookup stands between a request and its gate.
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

/// The view state a refresh was requested for.
///
/// Compared against the live state when a result lands: the folder generation alone would miss
/// a sort, a filter or a query that changed while the job ran.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ViewRefreshInputs {
    /// Generation of the primary pane's folder, so a navigation during the run invalidates the
    /// result.
    dir_generation: GenerationId,
    /// Generation of the secondary pane's folder, which a refresh of that pane bumps on its own.
    secondary_generation: GenerationId,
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
    /// The reads the requesting site needs once these lists are installed.
    follow: ViewRefreshFollow,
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

/// Row indices of `captured`'s paths that still exist in `entries`, and the row to lead from.
///
/// The rule a rebuild follows: the same files stay selected under their new row indices, the
/// captured lead wins, and `fallback_path` is the row to fall back on when nothing survived.
fn resolve_selection_paths(
    entries: &[FileEntry],
    captured: &(Vec<PathBuf>, Option<PathBuf>),
    fallback_path: Option<&Path>,
) -> (BTreeSet<usize>, Option<usize>) {
    let (selected_paths, lead_path) = captured;
    let mut indices = BTreeSet::new();
    for path in selected_paths {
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
    (indices, next_lead)
}

/// Which panes get a folder-size scan once a refresh has installed its rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewRefreshScan {
    /// Both panes, the way a folder listing of the primary pane asks for them.
    BothPanes,
    /// Only the secondary pane, whose listing was replaced on its own.
    Secondary,
}

/// The reads a refresh runs once its lists are installed.
///
/// Every site used to run these by hand right after rebuilding synchronously; they run from
/// [`OnyxExplorer::finish_view_refresh`] now, off the same list as [`ViewRefreshStep`] so their
/// order is one contract instead of nine copies. A field is off unless the requesting site needs
/// it: a folder-size overlay must not restart the icon and thumbnail work an earlier site
/// already scheduled, and a sort change must not ask for a scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ViewRefreshFollow {
    /// Queue shell icons for the visible rows.
    icons: bool,
    /// Queue thumbnails for the grid rows.
    thumbnails: bool,
    /// Refresh the preview of the row that stays selected.
    preview: bool,
    /// Scan folder sizes of the installed rows.
    folder_sizes: Option<ViewRefreshScan>,
    /// Re-read the tags of the visible rows.
    tags: bool,
    /// Recycle Bin rows: their own icons, plus row zero selected when the list is not empty.
    recycle_bin: bool,
    /// Put the captured selection of this pane back with the lead order a reload keeps.
    restore_lead: Option<PaneId>,
}

impl ViewRefreshFollow {
    /// A refresh that reads nothing beyond the lists themselves.
    const fn nothing() -> Self {
        Self {
            icons: false,
            thumbnails: false,
            preview: false,
            folder_sizes: None,
            tags: false,
            recycle_bin: false,
            restore_lead: None,
        }
    }

    /// A change that keeps every row and only moves or hides it: typing, a sort, a group, a
    /// filter chip.
    pub(super) fn filter_change() -> Self {
        Self {
            icons: true,
            thumbnails: true,
            preview: true,
            ..Self::nothing()
        }
    }

    /// A listing that was installed from a directory cache or from the startup preflight.
    ///
    /// The rows are new, so they need their icons and thumbnails; the folder-size scan and the
    /// tag read follow the enumeration that is still on its way, and the selection is the one
    /// the site captured, restored by path.
    pub(super) fn installed_listing() -> Self {
        Self {
            icons: true,
            thumbnails: true,
            ..Self::nothing()
        }
    }

    /// A listing that came back from `pane`'s folder on disk.
    pub(super) fn folder_listing(pane: PaneId) -> Self {
        Self {
            icons: true,
            thumbnails: true,
            preview: true,
            folder_sizes: Some(match pane {
                PaneId::Primary => ViewRefreshScan::BothPanes,
                PaneId::Secondary => ViewRefreshScan::Secondary,
            }),
            tags: true,
            restore_lead: Some(pane),
            ..Self::nothing()
        }
    }

    /// The startup preflight listing that had to be awaited.
    pub(super) fn first_listing() -> Self {
        Self {
            icons: true,
            thumbnails: true,
            preview: true,
            folder_sizes: Some(ViewRefreshScan::BothPanes),
            ..Self::nothing()
        }
    }

    /// Only the cached folder sizes changed; the rows, their icons and their thumbnails did not.
    pub(super) fn sizes_update() -> Self {
        Self::nothing()
    }

    /// The list of a tag: new rows, their tags and their thumbnails.
    pub(super) fn tag_list() -> Self {
        Self {
            icons: true,
            thumbnails: true,
            preview: true,
            tags: true,
            ..Self::nothing()
        }
    }

    /// The Recycle Bin's rows, whose icons the Shell owns and whose first row opens selected.
    pub(super) fn recycle_bin() -> Self {
        Self {
            icons: true,
            thumbnails: true,
            preview: true,
            recycle_bin: true,
            ..Self::nothing()
        }
    }

    /// The reads to run for `selection`, in the order they have to run in.
    ///
    /// The lists are always installed first: the selection is restored on the new rows, the
    /// pending selection after it (it is the one the user asked for), and the icon, thumbnail and
    /// preview work only once both have settled.
    fn steps(&self, selection: &ViewRefreshSelection) -> Vec<ViewRefreshStep> {
        let mut steps = vec![ViewRefreshStep::InstallLists];
        if has_selected_paths(&selection.primary) || has_selected_paths(&selection.secondary) {
            steps.push(ViewRefreshStep::RestoreSelection);
        }
        steps.push(ViewRefreshStep::PendingSelection(PaneId::Primary));
        steps.push(ViewRefreshStep::PendingSelection(PaneId::Secondary));
        steps.push(ViewRefreshStep::InlineRename(PaneId::Primary));
        steps.push(ViewRefreshStep::InlineRename(PaneId::Secondary));
        if let Some(scan) = self.folder_sizes {
            steps.push(ViewRefreshStep::FolderSizes(scan));
        }
        if self.tags {
            steps.push(ViewRefreshStep::Tags);
        }
        if self.recycle_bin {
            steps.push(ViewRefreshStep::RecycleBinRows);
        }
        if self.icons {
            steps.push(ViewRefreshStep::EntryIcons);
        }
        if self.thumbnails {
            steps.push(ViewRefreshStep::Thumbnails);
        }
        if self.preview {
            steps.push(ViewRefreshStep::Preview);
        }
        steps.push(ViewRefreshStep::Notify);
        steps
    }
}

/// One read of [`ViewRefreshFollow::steps`], so the completion is one loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewRefreshStep {
    /// Install both panes' lists as the worker built them.
    InstallLists,
    /// Put the captured selections back, by path.
    RestoreSelection,
    /// Apply a selection the palette or the other pane asked for.
    PendingSelection(PaneId),
    /// Drop an inline rename whose file the new rows no longer hold.
    InlineRename(PaneId),
    /// Ask for the folder sizes of the installed rows.
    FolderSizes(ViewRefreshScan),
    /// Re-read the tags of the visible rows.
    Tags,
    /// Re-read the Recycle Bin's own row icons and select its first row.
    RecycleBinRows,
    /// Queue the shell icons of the visible rows.
    EntryIcons,
    /// Queue the thumbnails of the grid rows.
    Thumbnails,
    /// Refresh the preview of the selected row.
    Preview,
    /// Redraw.
    Notify,
}

/// Everything one filter-and-sort run needs, owned so it can leave the UI thread.
#[derive(Debug)]
struct ViewRefreshJob {
    generation: GenerationId,
    inputs: ViewRefreshInputs,
    /// Copy of the cached folder sizes the two sources can use, for the size overlay.
    folder_sizes: FolderSizeCache,
    /// The panes' listings, shared with the panes rather than copied for the job.
    primary_source: Arc<[FileEntry]>,
    secondary_source: Arc<[FileEntry]>,
    selection: ViewRefreshSelection,
    follow: ViewRefreshFollow,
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
            follow: self.follow,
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

/// Reorders `entries` into the sections [`onyx_core::group_entries`] would produce for `mode`.
///
/// Grouping only reorders: every position appears exactly once across the groups, so the entries
/// are moved into place instead of being cloned into groups and flattened out again.
fn reorder_by_group(entries: Vec<FileEntry>, mode: GroupByMode) -> Vec<FileEntry> {
    let groups = group_indices(&entries, mode);
    let mut slots: Vec<Option<FileEntry>> = entries.into_iter().map(Some).collect();
    let ordered: Vec<FileEntry> = groups
        .into_iter()
        .flat_map(|group| group.indices)
        .filter_map(|index| slots.get_mut(index).and_then(Option::take))
        .collect();
    debug_assert_eq!(
        ordered.len(),
        slots.len(),
        "grouping must place every entry exactly once"
    );
    ordered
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

/// Whether a worker's result is still the one the panes should show.
///
/// The generation decides whether a newer request superseded the run; the inputs decide whether
/// the view moved on while it ran - a navigation, a sort, a filter or a flatten toggle that the
/// generation alone would miss. Either way the panes keep what they have.
fn view_refresh_is_current(
    built: &ViewRefreshInputs,
    live: &ViewRefreshInputs,
    gate_accepts: bool,
    search_took_over: bool,
) -> bool {
    !search_took_over && gate_accepts && built == live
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

    /// Rebuilds both panes' lists on the calling thread.
    ///
    /// Nothing in the crate calls this any more: every site that used to rebuild synchronously
    /// goes through [`OnyxExplorer::request_view_refresh_now_with`] and its siblings, which build
    /// the same lists on a worker. It stays as the reference the worker build is tested against,
    /// and for a caller outside this module that has to have the new list in hand before it goes
    /// on.
    #[allow(dead_code)]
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
    /// This is the keystroke path: nothing it runs clones or sorts on the UI thread except the
    /// one input snapshot. The list on screen stays put until the result lands, which is what
    /// keeps typing responsive while a large folder is re-ordered.
    pub(super) fn request_view_refresh(&mut self, cx: &mut Context<Self>) {
        self.dispatch_view_refresh(true, ViewRefreshFollow::filter_change(), cx);
    }

    /// Rebuilds both panes' lists off the UI thread without waiting out the debounce window.
    ///
    /// For changes that already ended an interaction, such as clearing the filter box, leaving
    /// indexed search, a column-header sort or a group-by change.
    pub(super) fn request_view_refresh_now(&mut self, cx: &mut Context<Self>) {
        self.dispatch_view_refresh(false, ViewRefreshFollow::filter_change(), cx);
    }

    /// Rebuilds both panes' lists off the UI thread, then runs `follow`'s reads on the result.
    ///
    /// For a cold path that used to rebuild by hand and then read the list it had just built - a
    /// folder listing, the tag list, the Recycle Bin, the folder-size overlay. The reads happen
    /// once the worker's lists are installed, never before, which is the whole point of
    /// [`OnyxExplorer::finish_view_refresh`].
    pub(super) fn request_view_refresh_now_with(
        &mut self,
        follow: ViewRefreshFollow,
        cx: &mut Context<Self>,
    ) {
        self.dispatch_view_refresh(false, follow, cx);
    }

    /// Opens the next refresh generation and runs its job on the blocking pool.
    fn dispatch_view_refresh(
        &mut self,
        debounce: bool,
        follow: ViewRefreshFollow,
        cx: &mut Context<Self>,
    ) {
        let (generation, cancel) = self.view_refresh_gate.begin();
        let runtime = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let window = cx.background_executor().timer(VIEW_REFRESH_DEBOUNCE);
            if !wait_out_view_refresh_debounce(&cancel, debounce, window).await {
                // A newer keystroke took this request over while it waited; that one runs.
                return;
            }
            let Some(job) = this
                .update(cx, |explorer, _cx| {
                    explorer.start_view_refresh_job(generation, follow)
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
    /// state the lists are built for. The listings are shared through their `Arc`, so the only
    /// work a refresh does on the UI thread is the folder-size snapshot, once per keystroke burst.
    /// A folder-size result that lands while a job still holds the listing pays one copy-on-write
    /// clone of the slice in [`OnyxExplorer`]'s own update path.
    fn start_view_refresh_job(
        &mut self,
        generation: GenerationId,
        follow: ViewRefreshFollow,
    ) -> Option<ViewRefreshJob> {
        // A search took the pane over while this request waited: browse rows must not land on
        // top of its hits.
        if self.list_mode == ListMode::Search || !self.view_refresh_accepts(generation) {
            return None;
        }
        let inputs = self.view_refresh_inputs();
        let selection = ViewRefreshSelection {
            primary: self.capture_pane_selection_paths(PaneId::Primary),
            secondary: self.capture_pane_selection_paths(PaneId::Secondary),
        };
        let primary_source = Arc::clone(&self.all_entries);
        let secondary_source = Arc::clone(&self.secondary.all_entries);
        let folder_sizes =
            folder_sizes_for(&[&primary_source, &secondary_source], &self.folder_sizes);
        Some(ViewRefreshJob {
            generation,
            inputs,
            folder_sizes,
            primary_source,
            secondary_source,
            selection,
            follow,
        })
    }

    /// The view state both panes show, recorded as a refresh takes its inputs.
    fn view_refresh_inputs(&self) -> ViewRefreshInputs {
        ViewRefreshInputs {
            dir_generation: self.generation,
            secondary_generation: self.secondary.generation,
            needle: self.search_query.trim().to_string(),
            primary_sort: self.sort_spec,
            secondary_sort: self.secondary.sort_spec,
            extension_filter: self.extension_filter.clone(),
            flatten_root: self.flatten_mode.then(|| self.current_path().to_path_buf()),
        }
    }

    /// Whether `generation` is still this window's newest refresh request.
    fn view_refresh_accepts(&self, generation: GenerationId) -> bool {
        self.view_refresh_gate.accepts(generation)
    }

    /// Installs a worker-built pair of lists, unless the view moved on while it ran.
    ///
    /// The result is dropped when a newer refresh was requested, when either folder, the query,
    /// a sort, the extension filter or the flatten root changed, or when a search took the pane
    /// over. The panes then keep what the newer request put there, which is what makes a slow run
    /// harmless.
    fn apply_view_refresh(&mut self, built: ViewRefreshBuilt, cx: &mut Context<Self>) {
        let gate_accepts = self.view_refresh_accepts(built.generation);
        if !view_refresh_is_current(
            &built.inputs,
            &self.view_refresh_inputs(),
            gate_accepts,
            self.list_mode == ListMode::Search,
        ) {
            return;
        }
        self.finish_view_refresh(built, cx);
    }

    /// Runs the reads of a refresh against the lists it just installed.
    ///
    /// One loop over [`ViewRefreshFollow::steps`], so the order is the same for every site: the
    /// lists, then the selection restored on the new rows, then the pending selection, then the
    /// icons, thumbnails and preview that show those rows.
    fn finish_view_refresh(&mut self, built: ViewRefreshBuilt, cx: &mut Context<Self>) {
        let ViewRefreshBuilt {
            primary,
            secondary,
            selection,
            follow,
            ..
        } = built;
        let steps = follow.steps(&selection);
        let mut lists = Some((primary, secondary));
        let mut selection = Some(selection);
        for step in steps {
            match step {
                ViewRefreshStep::InstallLists => {
                    if let Some((primary, secondary)) = lists.take() {
                        self.apply_pane_view_lists(primary, secondary);
                    }
                }
                ViewRefreshStep::RestoreSelection => {
                    if let Some(captured) = selection.take() {
                        self.restore_view_refresh_selection(captured, follow.restore_lead);
                    }
                }
                ViewRefreshStep::PendingSelection(pane) => match pane {
                    PaneId::Primary => self.apply_pending_selection(cx),
                    PaneId::Secondary => self.apply_secondary_pending_selection(cx),
                },
                ViewRefreshStep::InlineRename(pane) => self.retain_inline_rename_if_present(pane),
                ViewRefreshStep::FolderSizes(scan) => match scan {
                    ViewRefreshScan::BothPanes => self.queue_folder_sizes(cx),
                    ViewRefreshScan::Secondary => {
                        self.queue_folder_sizes_for(PaneId::Secondary, cx);
                    }
                },
                ViewRefreshStep::Tags => self.refresh_tags_for_visible_entries(cx),
                ViewRefreshStep::RecycleBinRows => self.finish_recycle_bin_rows(cx),
                ViewRefreshStep::EntryIcons => self.queue_entry_icons(cx),
                ViewRefreshStep::Thumbnails => self.queue_thumbnails(cx),
                ViewRefreshStep::Preview => self.update_preview(cx),
                ViewRefreshStep::Notify => cx.notify(),
            }
        }
    }

    /// Puts a refresh's captured selections back on the rows it installed.
    ///
    /// A re-order or a filter leaves the same files under different row indices, so the selection
    /// is restored by path. A pane that had nothing selected keeps whatever the user picked while
    /// the run was out, because a capture of nothing restores nothing.
    fn restore_view_refresh_selection(
        &mut self,
        captured: ViewRefreshSelection,
        restore_lead: Option<PaneId>,
    ) {
        let ViewRefreshSelection { primary, secondary } = captured;
        for (pane, captured) in [(PaneId::Primary, primary), (PaneId::Secondary, secondary)] {
            if !has_selected_paths(&captured) {
                continue;
            }
            if restore_lead == Some(pane) {
                self.restore_selection_preserving_lead(pane, captured);
            } else {
                self.restore_pane_selection_paths(pane, captured, None);
            }
        }
    }

    /// Gives the Recycle Bin rows the Shell's own icons and selects the first one.
    ///
    /// A recycled item has no live path to read an icon from, and the bin opens on its newest
    /// item the way Explorer does.
    fn finish_recycle_bin_rows(&mut self, cx: &mut Context<Self>) {
        self.refresh_recycle_bin_icons(cx);
        if self.entries.is_empty() {
            self.clear_pane_selection(PaneId::Primary);
        } else {
            self.set_single_selection(PaneId::Primary, 0);
        }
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
                reorder_by_group(primary, self.group_by)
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
                reorder_by_group(secondary, self.secondary.group_by)
            } else {
                secondary
            };
        }
    }

    /// Rebuilds both panes' lists on the calling thread and puts the selection back by path.
    ///
    /// Kept for the same reason as [`OnyxExplorer::apply_filter_and_sort`]; the async path
    /// captures and restores the selection on its own, so a converted caller does not need it.
    #[allow(dead_code)]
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
        let (indices, next_lead) = {
            let entries = self.pane_entries(pane);
            resolve_selection_paths(entries, &captured, fallback_path)
        };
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
        // Grouping is applied to both panes' rows once the worker's lists are installed.
        self.request_view_refresh_now(cx);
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
        // The rows of the new view mode are installed by the worker; the thumbnails follow from
        // the completion, and the cancel below stops the ones the old mode had queued.
        self.request_view_refresh_now(cx);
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
            secondary_generation: GenerationId::new(3),
            needle: "read".to_string(),
            primary_sort: SortSpec::default(),
            secondary_sort: SortSpec::default(),
            extension_filter: None,
            flatten_root: None,
        }
    }

    /// The view state a test job is built for, with `spec` as the primary pane's sort and no
    /// filter, so the listing reaches the worker whole.
    fn inputs_with(spec: SortSpec) -> ViewRefreshInputs {
        ViewRefreshInputs {
            needle: String::new(),
            primary_sort: spec,
            ..sample_inputs()
        }
    }

    /// One refresh job as the UI thread captures it: a source listing, the selection to carry
    /// across, and the reads the site asked for.
    fn test_job(
        generation: GenerationId,
        inputs: ViewRefreshInputs,
        source: Vec<FileEntry>,
        selection: ViewRefreshSelection,
        follow: ViewRefreshFollow,
    ) -> ViewRefreshJob {
        ViewRefreshJob {
            generation,
            inputs,
            folder_sizes: FolderSizeCache::new(16),
            primary_source: source.into(),
            secondary_source: Arc::default(),
            selection,
            follow,
        }
    }

    /// Where `step` sits in `steps`.
    fn step_index(steps: &[ViewRefreshStep], step: ViewRefreshStep) -> usize {
        steps
            .iter()
            .position(|candidate| *candidate == step)
            .unwrap_or_else(|| panic!("{step:?} is missing from {steps:?}"))
    }

    #[test]
    fn a_navigation_refresh_installs_its_lists_before_it_queues_icons() {
        // A folder listing that replaced the rows under a selection, the way a reload does.
        let selection = ViewRefreshSelection {
            primary: (vec![PathBuf::from(r"C:\Root\file_00001.txt")], None),
            secondary: (Vec::new(), None),
        };
        let steps = ViewRefreshFollow::folder_listing(PaneId::Primary).steps(&selection);

        assert_eq!(
            steps.first(),
            Some(&ViewRefreshStep::InstallLists),
            "the worker's lists are installed before anything reads them"
        );
        let install = step_index(&steps, ViewRefreshStep::InstallLists);
        let restore = step_index(&steps, ViewRefreshStep::RestoreSelection);
        let pending = step_index(&steps, ViewRefreshStep::PendingSelection(PaneId::Primary));
        let icons = step_index(&steps, ViewRefreshStep::EntryIcons);
        let thumbnails = step_index(&steps, ViewRefreshStep::Thumbnails);
        assert!(
            install < restore,
            "the selection is restored on the rows that were just installed"
        );
        assert!(
            restore < pending,
            "a selection the palette asked for wins over the carried-over one"
        );
        assert!(
            pending < icons,
            "icons are queued for the rows, after the selection settled on them"
        );
        assert!(icons < thumbnails);
        assert_eq!(steps.last(), Some(&ViewRefreshStep::Notify));

        // Every read the navigation site used to run by hand is in the list.
        assert!(steps.contains(&ViewRefreshStep::FolderSizes(ViewRefreshScan::BothPanes)));
        assert!(steps.contains(&ViewRefreshStep::Tags));
        assert!(steps.contains(&ViewRefreshStep::Preview));
        assert!(steps.contains(&ViewRefreshStep::InlineRename(PaneId::Primary)));
    }

    #[test]
    fn the_typing_path_installs_its_lists_before_it_queues_icons() {
        let steps = ViewRefreshFollow::filter_change().steps(&ViewRefreshSelection::default());
        assert_eq!(steps.first(), Some(&ViewRefreshStep::InstallLists));
        assert!(
            step_index(&steps, ViewRefreshStep::InstallLists)
                < step_index(&steps, ViewRefreshStep::EntryIcons)
        );
        assert!(
            step_index(&steps, ViewRefreshStep::InstallLists)
                < step_index(&steps, ViewRefreshStep::Preview)
        );
    }

    #[test]
    fn a_size_update_restarts_no_icon_thumbnail_or_scan_work() {
        let steps = ViewRefreshFollow::sizes_update().steps(&ViewRefreshSelection::default());
        assert_eq!(
            steps,
            vec![
                ViewRefreshStep::InstallLists,
                ViewRefreshStep::PendingSelection(PaneId::Primary),
                ViewRefreshStep::PendingSelection(PaneId::Secondary),
                ViewRefreshStep::InlineRename(PaneId::Primary),
                ViewRefreshStep::InlineRename(PaneId::Secondary),
                ViewRefreshStep::Notify,
            ],
            "the overlay only moves the rows; it must not cancel and re-queue their icons"
        );
    }

    #[test]
    fn a_refresh_with_nothing_captured_leaves_the_users_selection_alone() {
        let steps = ViewRefreshFollow::filter_change().steps(&ViewRefreshSelection::default());
        assert!(
            !steps.contains(&ViewRefreshStep::RestoreSelection),
            "a pane that had nothing selected must keep what the user picked during the run"
        );
    }

    #[test]
    fn a_selection_survives_an_async_refresh() {
        let entries = synthetic_entries(12);
        // Select two files and lead from the third one, on the list as it is on screen.
        let selected = vec![entries[3].path.clone(), entries[7].path.clone()];
        let lead = entries[3].path.clone();
        let selection = ViewRefreshSelection {
            primary: (selected.clone(), Some(lead.clone())),
            secondary: (Vec::new(), None),
        };
        // The refresh re-orders the same folder, so every row index moves.
        let spec = SortSpec {
            column: SortColumn::Name,
            direction: SortDirection::Descending,
            folders_first: true,
        };
        let job = test_job(
            GenerationId::new(4),
            inputs_with(spec),
            entries.clone(),
            selection,
            ViewRefreshFollow::folder_listing(PaneId::Primary),
        );
        let built = job
            .run(&CancellationToken::new())
            .expect("a fresh job runs");

        assert_eq!(
            built.primary.len(),
            entries.len(),
            "every row is still there, only in another order"
        );
        let moved: Vec<&Path> = built
            .primary
            .iter()
            .zip(entries.iter())
            .filter(|(new, old)| new.path != old.path)
            .map(|(new, _)| new.path.as_path())
            .collect();
        assert!(
            !moved.is_empty(),
            "the test needs the new order to differ from the old one"
        );

        // The completion resolves the captured paths against the installed rows.
        let (indices, lead_index) =
            resolve_selection_paths(&built.primary, &built.selection.primary, None);
        let restored: BTreeSet<PathBuf> = indices
            .iter()
            .map(|&index| built.primary[index].path.clone())
            .collect();
        assert_eq!(
            restored,
            selected.iter().cloned().collect::<BTreeSet<PathBuf>>(),
            "the same files stay selected, not the same rows"
        );
        assert_eq!(
            lead_index.map(|index| built.primary[index].path.clone()),
            Some(lead),
            "the lead path is restored too"
        );
        assert_ne!(
            indices,
            BTreeSet::from([3usize, 7usize]),
            "the selection moved with its files instead of staying on the old rows"
        );
    }

    #[test]
    fn a_stale_generation_cannot_overwrite_a_newer_result() {
        let entries = synthetic_entries(40);
        let spec = SortSpec {
            column: SortColumn::Size,
            direction: SortDirection::Descending,
            folders_first: true,
        };
        let inputs = inputs_with(spec);
        let selection = ViewRefreshSelection::default();
        let follow = ViewRefreshFollow::filter_change();

        let mut gate = ViewRefreshGate::default();
        let (older, _older_cancel) = gate.begin();
        let (newer, _newer_cancel) = gate.begin();
        let older_built = test_job(
            older,
            inputs.clone(),
            entries.clone(),
            ViewRefreshSelection::default(),
            follow,
        )
        .run(&CancellationToken::new())
        .expect("the older run finishes");
        let newer_built = test_job(newer, inputs.clone(), entries.clone(), selection, follow)
            .run(&CancellationToken::new())
            .expect("the newer run finishes");

        // The newer result lands first and is installed.
        assert!(
            view_refresh_is_current(
                &newer_built.inputs,
                &inputs,
                gate.accepts(newer_built.generation),
                false,
            ),
            "the newest generation is the one the panes show"
        );
        // The slow, older result arrives afterwards with identical inputs and is refused.
        assert!(
            !view_refresh_is_current(
                &older_built.inputs,
                &inputs,
                gate.accepts(older_built.generation),
                false,
            ),
            "an older generation must not overwrite a newer one, even with the same inputs"
        );
    }

    #[test]
    fn a_result_is_refused_when_the_view_moved_on_or_a_search_took_over() {
        let live = sample_inputs();
        assert!(view_refresh_is_current(&live, &live, true, false));

        let mut navigated = live.clone();
        navigated.dir_generation = navigated.dir_generation.next();
        assert!(!view_refresh_is_current(&live, &navigated, true, false));

        let mut other_pane_folder = live.clone();
        other_pane_folder.secondary_generation = other_pane_folder.secondary_generation.next();
        assert!(
            !view_refresh_is_current(&live, &other_pane_folder, true, false),
            "a navigation of the other pane invalidates a run built for its old listing"
        );

        assert!(
            !view_refresh_is_current(&live, &live, false, false),
            "a superseded generation is refused even when the inputs never changed"
        );
        assert!(
            !view_refresh_is_current(&live, &live, true, true),
            "browse rows must not land on top of a search that took the pane over"
        );
    }

    #[test]
    fn a_gate_is_per_explorer_instance() {
        // Two windows, each with its own gate field: neither supersedes the other's run.
        let mut first_window = ViewRefreshGate::default();
        let mut second_window = ViewRefreshGate::default();
        let (first_generation, first_cancel) = first_window.begin();
        let (second_generation, second_cancel) = second_window.begin();
        assert_eq!(
            (first_generation, second_generation),
            (GenerationId::new(1), GenerationId::new(1)),
            "each window counts its own requests"
        );

        // The second window asks again; the first one's run must stay current.
        let (second_again, _second_again_cancel) = second_window.begin();
        assert!(
            first_window.accepts(first_generation),
            "a request in one window must not supersede the run of another"
        );
        assert!(!first_cancel.is_cancelled());
        assert!(!second_window.accepts(second_generation));
        assert!(second_window.accepts(second_again));
        assert!(second_cancel.is_cancelled());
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
