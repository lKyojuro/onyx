//! Primary Onyx GPUI explorer coordinator wired to `onyx-core`, `onyx-fs`,
//! `onyx-cache`, `onyx-config`, and `onyx-windows`.

use crate::components::a11y::{self, ModalSurface, Modals};
use crate::components::archive_overlay::{self, ArchiveViewState};
use crate::components::batch_rename_overlay::{self, BatchRenameState};
use crate::components::command_palette::{
    self, CommandPaletteState, PaletteMode, file_search_query, palette_mode,
};
use crate::components::context_menu::{ContextMenuAction, ContextMenuState, ContextMenuTarget};
use crate::components::drag_drop::{self, DragState, DropTarget, validate_drop};
use crate::components::network_dialog::{self, NetworkConnectDialogState};
use crate::components::overlays::{
    self, ConflictDialogState, ConflictOutcome, ResolvedTransfer, TransferKind,
    conflict_resolution_from_policy, detect_conflicts, operation_kind_title,
};
use crate::components::preview_pane::{DecodedPreview, PreviewKind, PreviewState};
use crate::components::remote_dialog::{self, RemoteConnectDialogState};
use crate::components::selection::{
    self, InlineRenameState, MarqueeState, PaneSelection, RectF32, filename_stem_range,
    marquee_hit_test_details, marquee_hit_test_grid,
};
use crate::components::settings_overlay;
use crate::components::smooth_scroll::{SmoothScroll, content_height, keep_visible, wheel_pixels};
use crate::components::splitter::{self, ActiveSplitterDrag, SplitterKind};
use crate::components::terminal_panel::{
    TerminalCellMetrics, TerminalCellPos, TerminalMenuState, TerminalSelection,
};
use crate::components::{
    context_menu, file_pane, nav_bar, preview_pane, sidebar, status_bar, tab_bar, terminal_panel,
    toolbar,
};
use crate::icons::{
    RECYCLE_BIN_ICON_PREFIX, ShellIconStore, entry_icon_key, path_icon_key,
    rgba_pixels_to_render_image,
};
use crate::search_index::{
    self, IndexController, IndexEvent, IndexStatus, ListMode, SearchRun, SearchStatus,
    SearchStreamEvent,
};
use crate::theme::OnyxTheme;
mod archives;
mod batch_rename;
mod dnd;
mod folder_sizes;
mod keybindings;
mod layout;
mod menus;
mod navigation;
mod network;
mod operations;
mod preview;
mod recycle_bin;
mod remote;
mod render;
mod search;
mod selection_ops;
mod settings;
mod tags;
mod terminal;
mod view_state;
use operations::{ClipboardCommand, FileOperation};

use gpui_kit::{
    AnyWindowHandle, App, AppContext, Bounds, ClipboardItem, Context, DispatchPhase, Entity,
    ExternalPaths, FileDropEvent, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    NavigationDirection, ParentElement, Pixels, Point, Render, RenderImage, Role, ScrollDelta,
    ScrollEvent, ScrollHandle, StatefulInteractiveElement, Styled, Subscription, TitlebarOptions,
    Window, WindowBounds, WindowOptions, canvas,
    component::input::{InputEvent, InputState},
    div, point, px, size,
};
#[cfg(test)]
use keybindings::find_type_ahead_match;
use onyx_cache::{
    CachedFolderSize, DirectoryCache, FolderSizeCache, FolderSizeStore, MetadataStore,
    RgbaImageData, SidebarIconStore, dir_mtime_secs,
};
use onyx_config::{
    AppConfig, ColumnConfig, ConfigStore, CustomThemeEntry, FileColumn, FolderSizeMode,
    FolderViewOverride, KeyChord, KeyMatch, PreviewSide, SessionState, SplitOrientation,
    TerminalDock, TerminalFontFamily, UiDensity, WorkspacePreset, discover_custom_themes,
    is_modifier_key_name, normalize_folder_key, themes_dir_for, write_sample_custom_theme,
};
use onyx_core::{
    ArchiveVirtualPath, DriveInfo, FavoriteItem, FileAttributes, FileEntry, FileKind, FileTag,
    GenerationId, GridSize, GroupByMode, KnownFolder, KnownFolderKind, NavHistory, OnyxError,
    OnyxResult, RemoteVirtualPath, SortColumn, SortDirection, SortSpec, TabManager, TabState,
    ThemeMode, TreeRow, TreeState, TreeToggleAction, ViewMode, expand_env_vars, format_bytes,
    fuzzy_match, group_indices, natural_cmp, normalize_display_path, parent_row_index,
    sort_entries, split_autocomplete_prefix, strip_prefix_ignore_ascii_case,
};
use onyx_fs::{
    DEFAULT_FLATTEN_MAX_DEPTH, DEFAULT_FLATTEN_MAX_ENTRIES, DEFAULT_MAX_FOLDER_SIZE_ENTRIES,
    DirectoryWatcher, EnumerationOptions, FolderSizeResult, FolderSizeScanOutput, FsEngine,
    GitDirStatus, GitFileStatus, RemoteCredentials, WatchEvent, compute_folder_size_with_subtrees,
    query_git_dir_status,
};
use onyx_operations::{
    ArchiveEntry, ArchiveFormat, BatchRenameRule, CaseTransform, ConflictDecision, ConflictInfo,
    ConflictPolicy, ConflictResolution, FileOperationsEngine, OperationKind, OperationProgress,
    OperationReport, PauseGate, PermanentDeleteRequest, TransferOptions, UndoAction,
    UndoHistorySnapshot, add_to_zip, archive_preview_temp_root, create_archive,
    extract_archive_member_to_temp, extract_archive_members, extract_archive_with_password,
    is_supported_archive_path, list_archive_entries_with_password, list_archive_folder_entries,
    preview_batch_rename, remove_from_zip, rename_in_zip,
};
use onyx_preview::{
    PreviewEngine, ThumbnailEngine, is_audio_extension, is_shell_thumbnail_supported,
    is_thumbnail_supported, is_video_extension,
};
use onyx_search::{IndexBackendMode, SearchIndex, SearchQuery, UnifiedSearchEngine};
use onyx_terminal::TerminalSession;
use onyx_windows::{
    ConnectShareRequest, DragImageSource, DragOutcome, DriveChangeEvent, DriveChangeKind,
    FolderApp, IconSize, InlineMediaPlayer, IpcCommand, MediaPlaybackUpdate, NetworkConnection,
    RecycleBinItem, RemoteShareInfo, RgbaIcon, SingleInstanceServer, TerminalProfile, TrayCommand,
    TrayIcon, VolumeHotplugWatcher, connect_network_share, disconnect_network_share,
    discover_installed_folder_apps, empty_recycle_bin, enumerate_drives, enumerate_known_folders,
    enumerate_network_connections, enumerate_recycle_bin, enumerate_server_shares,
    extract_drive_icon_rgba, extract_file_icon_rgba_sized, extract_media_metadata,
    extract_path_icon_rgba, extract_path_icon_rgba_sized, extract_shell_thumbnail_rgba,
    format_media_time, get_clipboard_files, hide_window, launch_folder_in_app,
    launch_terminal_with_profile, open_file, open_with_dialog, recycle_bin_icon_rgba,
    restore_recycle_bin_items, restore_window, set_clipboard_files, set_desktop_wallpaper,
    set_lock_screen_wallpaper, show_context_menu, show_properties_dialog, start_external_file_drag,
    start_single_instance_server, start_tray_icon, start_volume_hotplug_watcher,
    trim_process_working_set,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tags::raw_tag_counts_to_map;
use tokio::runtime::Runtime;
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

const MAX_FOLDER_SIZE_CONCURRENCY: usize = 4;
const MAX_THUMBNAIL_WORKERS: usize = 4;
const MAX_RAYON_THREADS: usize = 4;

/// Builds the global rayon pool once, off the UI thread.
///
/// `onyx-fs` sorts directory listings on rayon, so the pool only has to exist
/// before the first heavy sort, not before Frame 1; building it inside the
/// deferred startup keeps its worker threads off the window's critical path.
fn init_rayon_pool() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        // A pool initialized elsewhere in the process makes this a no-op.
        let _ = rayon::ThreadPoolBuilder::new()
            .num_threads(MAX_RAYON_THREADS)
            .build_global();
    });
}

type FileList = (Vec<PathBuf>, bool);

/// Kind of modal prompt currently open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PromptKind {
    NewFolder(PathBuf),
    NewFile(PathBuf),
    Rename(PathBuf),
    PermanentDelete(Vec<PathBuf>),
    EmptyRecycleBin,
    ArchivePassword {
        archive_path: PathBuf,
        extract_dest: Option<PathBuf>,
    },
}

impl PromptKind {
    /// Whether this prompt is a destructive confirmation without a text field.
    const fn is_danger(&self) -> bool {
        matches!(self, Self::PermanentDelete(_) | Self::EmptyRecycleBin)
    }
}

/// Active state for the reusable Prompt Dialog modal.
#[derive(Debug, Clone)]
pub(crate) struct PromptState {
    pub kind: PromptKind,
    pub title: String,
    pub message: String,
    pub confirm_label: String,
    pub is_danger: bool,
    pub show_input: bool,
}

/// Files another application drags into the window.
#[derive(Debug, Clone)]
struct ExternalDropIn {
    paths: Vec<PathBuf>,
    position: (f32, f32),
}

/// Live state for the bottom-right floating Operation Progress card.
#[derive(Debug, Clone)]
pub(crate) struct ActiveOperation {
    pub title: &'static str,
    pub kind: Option<OperationKind>,
    pub source_summary: String,
    pub destination_summary: String,
    pub current_item: String,
    pub completed_items: usize,
    pub total_items: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub error: Option<String>,
    pub paused: bool,
    pub pause_gate: Option<PauseGate>,
    pub verify_after_copy: bool,
    pub cancelling: bool,
    pub cancel: CancellationToken,
}

/// Summary of an operation that ended with per-file failures or an error,
/// kept so the user can inspect exact failed files and click **Retry Failed**.
#[derive(Debug, Clone)]
pub(crate) struct OperationFailureSummary {
    pub title: &'static str,
    pub source_summary: String,
    pub destination_summary: String,
    pub succeeded: usize,
    pub skipped: usize,
    pub failures: Vec<(PathBuf, String)>,
    pub can_retry: bool,
    pub cancelled: bool,
}

/// Identifies one of the two file panes in dual-pane mode (Stage 2D).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PaneId {
    #[default]
    Primary,
    Secondary,
}

/// State of the secondary pane. The primary pane keeps the flat fields on
/// [`OnyxExplorer`] so single-pane rendering stays untouched.
struct SecondaryPane {
    path: PathBuf,
    history: NavHistory,
    tabs: TabManager,
    /// The full, sorted listing. Shared with the refresh job instead of copied per burst.
    all_entries: Arc<[FileEntry]>,
    entries: Vec<FileEntry>,
    selected_index: Option<usize>,
    selection: PaneSelection,
    pending_selection: Option<PathBuf>,
    is_loading: bool,
    error_message: Option<String>,
    view_mode: ViewMode,
    grid_size: GridSize,
    group_by: GroupByMode,
    collapsed_groups: HashSet<String>,
    columns: ColumnConfig,
    sort_spec: SortSpec,
    tree_state: TreeState,
    tree_rows: Vec<TreeRow>,
    tree_generation: GenerationId,
    tree_cancel: HashMap<PathBuf, (GenerationId, CancellationToken)>,
    list_scroll_handle: ScrollHandle,
    list_scroll: SmoothScroll,
    generation: GenerationId,
    cancel_token: CancellationToken,
    folder_size_cancel: CancellationToken,
    active_folder_size_tasks: usize,
    watched_path: Option<PathBuf>,
    git_status: Option<GitDirStatus>,
}

impl SecondaryPane {
    fn new(path: PathBuf, view_mode: ViewMode, grid_size: GridSize, columns: ColumnConfig) -> Self {
        Self {
            history: NavHistory::with_initial(path.clone()),
            tabs: TabManager::new(path.clone()),
            path,
            all_entries: Arc::default(),
            entries: Vec::new(),
            selected_index: None,
            selection: PaneSelection::default(),
            pending_selection: None,
            is_loading: false,
            error_message: None,
            view_mode,
            grid_size,
            group_by: GroupByMode::None,
            collapsed_groups: HashSet::new(),
            columns,
            sort_spec: SortSpec::default(),
            tree_state: TreeState::new(),
            tree_rows: Vec::new(),
            tree_generation: GenerationId::new(0),
            tree_cancel: HashMap::new(),
            list_scroll_handle: ScrollHandle::new(),
            list_scroll: SmoothScroll::new(),
            generation: GenerationId::new(0),
            cancel_token: CancellationToken::new(),
            folder_size_cancel: CancellationToken::new(),
            active_folder_size_tasks: 0,
            watched_path: None,
            git_status: None,
        }
    }
}

/// Borrowed snapshot of one pane's visible list, used by the status bar.
#[derive(Debug, Clone, Copy)]
pub struct PaneSnapshot<'a> {
    pub entries: &'a [FileEntry],
    pub selected_indices: &'a BTreeSet<usize>,
}

/// Timeout after which incremental type-ahead in the file list starts a fresh prefix.
const TYPE_AHEAD_TIMEOUT: Duration = Duration::from_millis(850);

/// Tracks incremental keyboard type-ahead prefix selection in the active file pane.
#[derive(Debug, Default)]
struct TypeAheadState {
    buffer: String,
    last_typed: Option<std::time::Instant>,
    pane: Option<PaneId>,
}

/// Preflight directory listing started on Tokio before GPUI window creation so
/// Frame 1 renders pre-populated entries without a loading flash.
pub(crate) struct PreflightEnumeration {
    pub path: PathBuf,
    pub generation: GenerationId,
    pub cancel: CancellationToken,
    pub rx: oneshot::Receiver<OnyxResult<Vec<FileEntry>>>,
}

/// Synchronously pre-loaded configuration, session state, and optional preflight
/// directory listing handed into [`OnyxExplorer::new`].
pub(crate) struct StartupBootstrap {
    pub config_store: ConfigStore,
    pub initial_config: AppConfig,
    pub initial_session: SessionState,
    pub preflight: Option<PreflightEnumeration>,
    pub started_in_background: bool,
    pub is_primary_window: bool,
}

const RECYCLE_BIN_SHELL_URI: &str = "shell:RecycleBinFolder";
const RECYCLE_BIN_CLSID_PATH: &str = "::{645FF040-5081-101B-9F08-00AA002F954E}";

/// Returns `true` when `path` targets the Windows Recycle Bin Shell namespace folder.
pub(crate) fn is_shell_recycle_bin_path(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    raw.eq_ignore_ascii_case(RECYCLE_BIN_SHELL_URI)
        || raw.eq_ignore_ascii_case(RECYCLE_BIN_CLSID_PATH)
}

/// Starts initial directory enumeration on `runtime` concurrently before GPUI creates its window.
pub(crate) fn start_preflight_enumeration(
    runtime: &Arc<Runtime>,
    initial_path: &Path,
    config: &AppConfig,
) -> Option<PreflightEnumeration> {
    if is_shell_recycle_bin_path(initial_path) {
        return None;
    }
    let path = initial_path.to_path_buf();
    let generation = GenerationId::new(1);
    let cancel = CancellationToken::new();
    let options = EnumerationOptions {
        show_hidden: config.show_hidden,
        show_system: config.show_system,
        sort: SortSpec::default(),
        ..EnumerationOptions::default()
    };
    let (tx, rx) = oneshot::channel();
    let task_path = path.clone();
    let task_cancel = cancel.clone();
    runtime.spawn(async move {
        let result = FsEngine::new()
            .enumerate_dir(task_path, generation, options, task_cancel)
            .await;
        let _ = tx.send(result);
    });
    Some(PreflightEnumeration {
        path,
        generation,
        cancel,
        rx,
    })
}

/// Resolves the default starting folder when launching a window without an explicit path.
pub(crate) fn default_initial_path(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(path) = explicit {
        let raw = path.to_string_lossy();
        if raw.eq_ignore_ascii_case(RECYCLE_BIN_SHELL_URI) || path.is_dir() {
            return path;
        }
    }
    dirs::home_dir()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from(r"C:\"))
}

/// Opens a new Onyx GPUI window sized from `bootstrap.initial_session` and styled from
/// `bootstrap.initial_config` on Frame 1.
pub(crate) fn open_explorer_window(
    runtime: Arc<Runtime>,
    initial_path: PathBuf,
    bootstrap: StartupBootstrap,
    cx: &mut App,
) -> Result<(), String> {
    let min_w = 960.0_f32;
    let min_h = 620.0_f32;
    let (max_w, max_h) = cx
        .primary_display()
        .map(|display| {
            let b = display.bounds();
            (
                f32::from(b.size.width).max(min_w),
                f32::from(b.size.height).max(min_h),
            )
        })
        .unwrap_or((3840.0, 2160.0));
    let win_w = (bootstrap.initial_session.window_width as f32).clamp(min_w, max_w);
    let win_h = (bootstrap.initial_session.window_height as f32).clamp(min_h, max_h);
    let bounds = Bounds::centered(None, size(px(win_w), px(win_h)), cx);
    let background = bootstrap.started_in_background;

    let window_options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(min_w), px(min_h))),
        titlebar: Some(TitlebarOptions {
            title: Some("Onyx".into()),
            appears_transparent: true,
            traffic_light_position: None,
        }),
        app_owns_titlebar_drag: true,
        // `--background` starts warm and hidden in the tray without stealing focus:
        // the window + DX11 device stay ready, the IPC pipe + tray icon listen, and
        // reopening restores the existing window in ~10-25 ms.
        focus: !background,
        show: !background,
        ..WindowOptions::default()
    };

    gpui_kit::open_window(window_options, cx, move |window, cx| {
        cx.new(|cx| OnyxExplorer::new(runtime, initial_path, bootstrap, window, cx))
    })
    .map(|_| ())
    .map_err(|err| err.to_string())
}

/// Main GPUI view for Onyx Stage 1 (visual parity with Slint UI).
pub struct OnyxExplorer {
    pub(crate) runtime: Arc<Runtime>,
    pub(crate) theme: OnyxTheme,
    pub(crate) focus_handle: FocusHandle,
    /// Focus handles of the two file panes; the active pane owns the keyboard so
    /// the screen reader reads its list and rows while navigating.
    pub(crate) pane_focus: [FocusHandle; 2],
    /// Focus rings of the modal surfaces, used for `Tab` trapping and focus return.
    pub(crate) modals: Modals,
    pub(crate) tabs: TabManager,
    pub(crate) home_path: PathBuf,
    pub(crate) favorites: Vec<FavoriteItem>,
    pub(crate) known_folders: Vec<KnownFolder>,
    pub(crate) drives: Vec<DriveInfo>,
    pub(crate) network_connections: Vec<NetworkConnection>,
    pub(crate) folder_apps: Vec<FolderApp>,
    pub(crate) collapsed_sidebar_groups: HashSet<String>,
    pub(crate) sidebar_visible: bool,
    pub(crate) preview_visible: bool,
    pub(crate) quick_look_open: bool,
    pub(crate) preview: PreviewState,
    pub(crate) preview_generation: GenerationId,
    pub(crate) preview_cancel: CancellationToken,
    pub(crate) media_player: Option<InlineMediaPlayer>,
    pub(crate) media_generation: GenerationId,
    pub(crate) view_mode: ViewMode,
    pub(crate) grid_size: GridSize,
    pub(crate) markdown_raw: bool,
    pub(crate) group_by: GroupByMode,
    pub(crate) collapsed_groups: HashSet<String>,
    pub(crate) show_hidden: bool,
    pub(crate) folder_size_mode: FolderSizeMode,
    pub(crate) sort_spec: SortSpec,
    /// The full, sorted listing of the primary pane. Shared with the refresh job instead of
    /// copied once per refresh burst, which was the last full `Vec<FileEntry>` clone on the UI
    /// thread.
    pub(crate) all_entries: Arc<[FileEntry]>,
    pub(crate) entries: Vec<FileEntry>,
    pub(crate) tree_state: TreeState,
    pub(crate) tree_rows: Vec<TreeRow>,
    pub(crate) tree_generation: GenerationId,
    tree_cancel: HashMap<PathBuf, (GenerationId, CancellationToken)>,
    pub(crate) selected_index: Option<usize>,
    pub(crate) selection: PaneSelection,
    pub(crate) marquee: Option<MarqueeState>,
    pub(crate) inline_rename: Option<InlineRenameState>,
    /// Created on the first inline rename; absent means no rename started yet.
    pub(crate) inline_rename_input: Option<Entity<InputState>>,
    pending_collapse_click: Option<(PaneId, usize)>,
    type_ahead: TypeAheadState,
    pub(crate) generation: GenerationId,
    pub(crate) cancel_token: CancellationToken,
    pub(crate) folder_size_cancel: CancellationToken,
    pub(crate) active_folder_size_tasks: usize,
    pub(crate) thumbnail_engine: ThumbnailEngine,
    pub(crate) thumbnails: HashMap<PathBuf, Arc<RenderImage>>,
    pub(crate) thumbnail_generation: GenerationId,
    pub(crate) thumbnail_cancel: CancellationToken,
    pub(crate) is_loading: bool,
    pub(crate) error_message: Option<String>,
    pub(crate) directories: DirectoryCache,
    pub(crate) folder_sizes: FolderSizeCache,
    pub(crate) folder_size_store: Option<Arc<FolderSizeStore>>,
    pub(crate) metadata_store: Option<Arc<MetadataStore>>,
    pub(crate) entry_tags: HashMap<String, Vec<FileTag>>,
    pub(crate) tag_counts: HashMap<FileTag, usize>,
    tag_load_generation: GenerationId,
    pub(crate) icons: ShellIconStore,
    pub(crate) address_input: Entity<InputState>,
    pub(crate) address_editing: bool,
    pub(crate) address_generation: u64,
    pub(crate) address_suggestions: Vec<String>,
    pub(crate) suggestion_index: Option<usize>,
    pub(crate) search_input: Entity<InputState>,
    pub(crate) search_query: String,
    pub(crate) flatten_mode: bool,
    pub(crate) flatten_truncated: bool,
    pub(crate) extension_filter: Option<String>,
    /// Generation and cancellation of this window's off-thread filter-and-sort refresh.
    view_refresh_gate: view_state::ViewRefreshGate,
    pub(crate) indexed_search: bool,
    /// Which source feeds the primary pane's list.
    pub(crate) list_mode: ListMode,
    /// Generation and cancellation of the list search run in flight.
    pub(crate) search_run: SearchRun,
    /// Hits of the current list search run, in rank order.
    pub(crate) search_hits: Vec<FileEntry>,
    /// Items of the Recycle Bin listing, kept beside the rendered rows because a
    /// recycled item has no live path of its own to restore to.
    pub(crate) recycle_items: Vec<RecycleBinItem>,
    /// Whether the Windows Recycle Bin was last observed to hold at least one item,
    /// used to select the sidebar's `:empty` vs `:full` stock icon even outside bin view.
    pub(crate) recycle_bin_has_items: bool,
    /// Preferences for the library search: indexed when an index is open,
    /// otherwise a live walk of the current folder tree.
    pub(crate) search_engine: UnifiedSearchEngine,
    /// Shared handle of the open on-disk index, handed over by the worker.
    pub(crate) search_index: Option<Arc<SearchIndex>>,
    /// Index worker, started by the deferred post-Frame-1 startup or on demand.
    pub(crate) index: Option<IndexController>,
    pub(crate) index_status: IndexStatus,
    pub(crate) index_backend: IndexBackendMode,
    /// Generation and cancellation of the running `index_directory` build.
    pub(crate) build_generation: GenerationId,
    pub(crate) build_cancel: CancellationToken,
    /// Root of a build that waits for the worker to finish opening the index.
    rebuild_pending: Option<Vec<PathBuf>>,
    /// Hit selected by the command palette, revealed once its folder loaded.
    pending_selection: Option<PathBuf>,
    pub(crate) list_scroll_handle: ScrollHandle,
    pub(crate) list_scroll: SmoothScroll,
    /// Set while a frame callback is armed for the scroll glide; render re-arms
    /// it each frame so the easing runs on the display clock.
    pub(crate) scroll_frame_armed: bool,
    /// Files dragged in from another application, tracked from `Entered` until
    /// the platform reports `Submit`.
    external_drop: Option<ExternalDropIn>,
    pub(crate) operations: Arc<FileOperationsEngine>,
    clipboard_tx: mpsc::UnboundedSender<ClipboardCommand>,
    shutdown_token: CancellationToken,
    pub(crate) can_paste: bool,
    pub(crate) can_undo: bool,
    pub(crate) can_redo: bool,
    pub(crate) undo_history_open: bool,
    pub(crate) undo_history: UndoHistorySnapshot,
    pub(crate) status_message: Option<String>,
    pub(crate) prompt_state: Option<PromptState>,
    pub(crate) conflict_dialog: Option<ConflictDialogState>,
    pending_conflict_check: bool,
    /// Created on the first prompt that needs a text field.
    pub(crate) prompt_input: Option<Entity<InputState>>,
    /// Created on the first command palette open.
    pub(crate) palette_input: Option<Entity<InputState>>,
    pub(crate) prompt_focus_handle: FocusHandle,
    pub(crate) active_operation: Option<ActiveOperation>,
    queued_operations: VecDeque<FileOperation>,
    pub(crate) last_operation_report: Option<OperationFailureSummary>,
    last_failed_retry_op: Option<FileOperation>,
    pub(crate) context_menu: Option<ContextMenuState>,
    pub(crate) dual_pane: bool,
    pub(crate) active_pane: PaneId,
    secondary: SecondaryPane,
    pub(crate) sidebar_width: f32,
    pub(crate) preview_width: Option<f32>,
    pub(crate) preview_side: PreviewSide,
    pub(crate) pane_split_ratio: f32,
    pub(crate) split_orientation: SplitOrientation,
    pub(crate) columns: ColumnConfig,
    pub(crate) default_columns: ColumnConfig,
    pub(crate) folder_views: BTreeMap<String, FolderViewOverride>,
    pub(crate) splitter_drag: Option<ActiveSplitterDrag>,
    /// Whether the docked terminal panel is docked open; persisted with the layout.
    pub(crate) terminal_visible: bool,
    /// Preferred panel height in pixels; `None` means the default dock height.
    pub(crate) terminal_height: Option<f32>,
    /// Height last written to the session file, so a drag persists once it ends.
    terminal_persisted_height: Option<f32>,
    /// Preferred panel width in pixels for the side docks; `None` means the default width.
    pub(crate) terminal_width: Option<f32>,
    /// Width last written to the session file, so a drag persists once it ends.
    terminal_persisted_width: Option<f32>,
    /// Dock side of the panel (bottom row or a side column); persisted with the layout.
    pub(crate) terminal_dock: TerminalDock,
    /// Focus ring of the terminal panel; owning it is what lets the shell take the keyboard.
    pub(crate) terminal_focus: FocusHandle,
    /// Running shell, created on the first open and never at startup.
    pub(crate) terminal: Option<TerminalSession>,
    /// Last session generation the UI rendered, the poll loop compares against it.
    pub(crate) terminal_generation: u64,
    /// Grouped grid rows, rebuilt only when the generation changes.
    pub(crate) terminal_rows_cache: terminal::TerminalRowsCache,
    /// Human readable spawn/write failure, shown instead of the grid.
    pub(crate) terminal_error: Option<String>,
    /// Folder the running shell was started in, shown in the panel header.
    ///
    /// For a shell with the prompt hook this is also where the shell *is*
    /// ([`OnyxExplorer::terminal_shell_reports_folder`]); for `cmd.exe` it is only the folder
    /// Onyx last sent it to, because a `cd` typed by hand moves the shell without telling Onyx.
    pub(crate) terminal_cwd: Option<PathBuf>,
    /// Folder the shell still has to move to; set while a `cd` has to wait.
    ///
    /// Read through [`OnyxExplorer::terminal_pending_folder`], which is what the panel shows as
    /// a "waits for the shell" hint: without it a queued `cd` behind a chatty shell is invisible.
    terminal_pending_cwd: Option<PathBuf>,
    terminal_cwd_request: CancellationToken,
    /// The pane and tab that own the current shell. Tab IDs are local to a pane.
    terminal_tab: Option<(PaneId, u64)>,
    /// When the shell last produced output, for the idle gate before writing a `cd`.
    terminal_last_output_at: Instant,
    /// Whether the panel owned the keyboard on the last frame; a `cd` is never written then.
    terminal_has_focus: bool,
    /// Measured monospace cell, shared by measurement and rendering.
    pub(crate) terminal_cell_metrics: TerminalCellMetrics,
    /// Panel pixel box the metrics were measured for, so shaping runs once per resize.
    terminal_measured_box: Option<(f32, f32)>,
    /// Font size the cached cell metrics were shaped at, so a zoom re-measures them.
    terminal_measured_font_size: f32,
    /// Face the cached cell metrics were shaped with, so a font change re-measures them.
    terminal_measured_font_family: TerminalFontFamily,
    /// Whether the cursor paints on this frame; the wake loop flips it while it blinks.
    pub(crate) terminal_cursor_on: bool,
    /// When the cursor blink phase last flipped.
    terminal_cursor_blink_at: Instant,
    /// Generation poll; only alive while the panel is visible.
    terminal_wake_task: Option<gpui_kit::Task<()>>,
    /// Cell range selected in the grid, painted as one rect per selected row.
    pub(crate) terminal_selection: Option<TerminalSelection>,
    /// Cell a selection drag started on; the drag extends from here.
    terminal_selection_anchor: Option<TerminalCellPos>,
    /// Window-space origin of cell `(0, 0)`, recorded by the painted rows each frame.
    ///
    /// Shared through an `Rc<RefCell<_>>` because the recorder runs during prepaint, where the
    /// explorer itself is already borrowed.
    pub(crate) terminal_grid_origin: std::rc::Rc<std::cell::RefCell<Option<(f32, f32)>>>,
    /// The panel's own context menu, open at the window position of a right-click.
    pub(crate) terminal_menu: Option<TerminalMenuState>,
    /// Pointer gesture state the grid's mouse listeners have to remember between events: the
    /// modifiers a mouse report carries, the button the program has down, and the click count
    /// that turns two presses into a word selection.
    terminal_pointer: terminal::TerminalPointerState,
    pub(crate) column_resize: Option<file_pane::ActiveColumnResize>,
    pub(crate) column_reorder: Option<file_pane::ActiveColumnReorder>,
    suppress_next_header_click: bool,
    pub(crate) tab_drag: Option<crate::components::tab_bar::TabDragState>,
    pub(crate) git_status: Option<GitDirStatus>,
    pub(crate) command_palette: Option<CommandPaletteState>,
    pub(crate) settings_open: bool,
    pub(crate) settings_tab: settings_overlay::SettingsTab,
    pub(crate) pending_key_chord: Option<(KeyChord, Instant)>,
    pub(crate) capturing_hotkey_for: Option<String>,
    pub(crate) batch_rename: Option<BatchRenameState>,
    pub(crate) archive: Option<ArchiveViewState>,
    archive_listing_cache: HashMap<PathBuf, (u64, u64, Vec<ArchiveEntry>)>,
    /// In-memory-only passwords entered for encrypted `.7z` archives (never written to disk).
    archive_passwords: HashMap<PathBuf, String>,
    /// Queued `(archive_path, optional_extract_dest)` awaiting a modal password prompt on next render.
    pending_archive_password_prompt: Option<(PathBuf, Option<PathBuf>)>,
    archive_clipboard: Option<(PathBuf, Vec<String>)>,
    pub(crate) network_connect_dialog: Option<NetworkConnectDialogState>,
    network_connect_generation: GenerationId,
    network_disconnect_generation: GenerationId,
    pub(crate) remote_connect_dialog: Option<RemoteConnectDialogState>,
    remote_connect_generation: GenerationId,
    remote_credentials: HashMap<String, RemoteCredentials>,
    remote_clipboard: Option<Vec<(RemoteVirtualPath, bool)>>,
    #[allow(dead_code)]
    archive_generation: GenerationId,
    archive_cancel: CancellationToken,
    pub(crate) drag: Option<DragState>,
    /// Set while the OLE drag loop runs, so pointer crossings of the window edge
    /// cannot start a second drag and self-drops back into Onyx are safely ignored.
    external_drag_active: bool,
    /// Set when the user drags an item out of Onyx, drags it back over Onyx, and
    /// releases it inside our own window so `finish_external_drag` treats it as cancelled.
    external_drag_returned_inside: bool,
    /// Last painted viewport size, used for layout clamping and session persistence.
    pub(crate) viewport_size: (f32, f32),
    watch_cmd_tx: mpsc::UnboundedSender<PathBuf>,
    /// Primary watcher commands; consumed once the watcher worker starts.
    watch_cmd_rx: Option<mpsc::UnboundedReceiver<PathBuf>>,
    watched_path: Option<PathBuf>,
    watch_cmd_tx_secondary: mpsc::UnboundedSender<PathBuf>,
    /// Secondary watcher commands; consumed once its worker starts.
    watch_cmd_rx_secondary: Option<mpsc::UnboundedReceiver<PathBuf>>,
    /// Clipboard commands; consumed once the monitor thread starts.
    clipboard_rx: Option<mpsc::UnboundedReceiver<ClipboardCommand>>,
    /// Handle of this window, used by the IPC listener and system tray to hide/restore it.
    window_hwnd: Option<isize>,
    /// GPUI handle of this window for activation and frame refresh on restore.
    window_handle: AnyWindowHandle,
    /// Only the primary instance window owns the IPC server, system tray, and close-to-tray.
    is_primary_window: bool,
    /// Keeps the tray icon alive for `--background` launches until explicitly turned off or quit.
    background_tray_active: bool,
    /// Set by explicit quit (`Tray -> Quit` / `Ctrl+Q`) so `on_window_should_close` permits exit.
    force_quit: bool,
    /// Set once the deferred post-Frame-1 subsystems have been started.
    deferred_started: bool,
    /// Listener of the single-instance pipe; stops with the explorer.
    _single_instance: Option<SingleInstanceServer>,
    /// System tray icon and message loop; stops with the explorer.
    _tray_icon: Option<TrayIcon>,
    /// Listener of `WM_DEVICECHANGE` volume hotplug broadcasts; stops with the explorer.
    _hotplug_watcher: Option<VolumeHotplugWatcher>,
    pub(crate) is_default_file_manager: bool,
    pub(crate) is_win_e_intercept_enabled: bool,
    pub(crate) launch_at_startup: bool,
    pub(crate) ui_anim: crate::components::animations::UiAnimations,
    ui_anim_frame_armed: bool,
    session_write_gate: Arc<Mutex<()>>,
    layout_touched: bool,
    config_store: ConfigStore,
    pub(crate) config: AppConfig,
    pub(crate) custom_themes: Vec<CustomThemeEntry>,
    _subscriptions: Vec<Subscription>,
}

impl Drop for OnyxExplorer {
    fn drop(&mut self) {
        self.media_player = None;
        self.shutdown_token.cancel();
    }
}

impl std::fmt::Debug for OnyxExplorer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OnyxExplorer")
            .field("current_path", &self.current_path())
            .field("entries", &self.entries.len())
            .field("dark_mode", &self.theme.dark_mode)
            .finish()
    }
}

impl OnyxExplorer {
    /// Creates the explorer state, binds inputs, and starts initial async loading.
    pub(crate) fn new(
        runtime: Arc<Runtime>,
        initial_path: PathBuf,
        bootstrap: StartupBootstrap,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let StartupBootstrap {
            config_store,
            initial_config,
            initial_session,
            preflight,
            started_in_background,
            is_primary_window,
        } = bootstrap;

        let custom_themes = if initial_config.custom_theme.is_some() {
            let themes_dir = themes_dir_for(config_store.dir());
            discover_custom_themes(&themes_dir)
        } else {
            Vec::new()
        };
        let fallback_accent = crate::theme::resolve_theme_accent_rgb(
            initial_config.theme,
            initial_config.accent_hex.as_deref(),
        );
        let mut theme = OnyxTheme {
            dark_mode: settings_overlay::resolve_dark_mode(initial_config.theme),
            oled_mode: settings_overlay::resolve_oled_mode(initial_config.theme),
            palette: crate::theme::palette_for_mode(initial_config.theme),
            accent_rgb: fallback_accent,
            folder_icon_style: initial_config.folder_icon_style,
            folder_icon_color: initial_config.folder_icon_color,
            simple_folder_icons: initial_config.simple_folder_icons,
            custom_colors: None,
        };
        if let Some(custom_id) = initial_config.custom_theme.as_deref()
            && let Some(entry) = custom_themes
                .iter()
                .find(|t| t.id.eq_ignore_ascii_case(custom_id))
        {
            theme = theme.with_custom_colors(entry.colors, fallback_accent);
        }
        theme.sync_gpui_theme(Some(window), cx);

        // The executable carries the Onyx icon as resource 1 (see `build.rs`); pushing it
        // onto the window gives the taskbar and Alt-Tab the same mark. Off the UI thread
        // because loading the icon hits the image loader.
        let window_handle = Window::window_handle(window);
        let window_hwnd = extract_window_hwnd(window);
        if let Some(hwnd) = window_hwnd {
            let runtime = Arc::clone(&runtime);
            runtime.spawn_blocking(move || {
                let _ = onyx_windows::set_window_icon_from_exe(hwnd);
            });
        }

        let focus_handle = cx.focus_handle();
        let prompt_focus_handle = cx.focus_handle();
        let terminal_focus = cx.focus_handle();
        let pane_focus = [cx.focus_handle(), cx.focus_handle()];
        let modals = Modals::new(cx);
        let home_path = dirs::home_dir().unwrap_or_else(|| initial_path.clone());
        let address_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Enter path and press Enter..."));
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter folder..."));

        let addr_sub = cx.subscribe_in(
            &address_input,
            window,
            |explorer, state, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    let text = state.read(cx).value().to_string();
                    explorer.on_address_changed(&text, cx);
                }
                InputEvent::PressEnter { .. } => {
                    let text = state.read(cx).value().to_string();
                    explorer.submit_address(&text, window, cx);
                }
                InputEvent::Blur => {
                    if explorer.address_editing {
                        explorer.address_editing = false;
                        explorer.address_suggestions.clear();
                        explorer.suggestion_index = None;
                        cx.notify();
                    }
                }
                InputEvent::Focus => {}
            },
        );

        let search_sub = cx.subscribe_in(
            &search_input,
            window,
            |explorer, state, ev: &InputEvent, _window, cx| match ev {
                InputEvent::Change | InputEvent::PressEnter { .. } => {
                    let query = state.read(cx).value().to_string();
                    explorer.on_search_changed(query, cx);
                }
                InputEvent::Focus | InputEvent::Blur => {}
            },
        );

        // The hidden inputs (`prompt_input`, `inline_rename_input`,
        // `palette_input`) and the heavy background subsystems are created on
        // demand: Frame 1 only needs the address bar, the filter box, and the
        // initial listing.
        let (clipboard_tx, clipboard_rx) = mpsc::unbounded_channel();
        let shutdown_token = CancellationToken::new();
        let (watch_cmd_tx, watch_cmd_rx) = directory_watcher_channel();
        let (watch_cmd_tx_secondary, watch_cmd_rx_secondary) = directory_watcher_channel();

        let global_view_mode = if matches!(initial_config.default_view, ViewMode::Grid) {
            ViewMode::Grid
        } else {
            ViewMode::Details
        };
        let default_columns = initial_session.columns.clone();
        let initial_folder_views = initial_session.folder_views.clone();
        let (initial_view_mode, initial_grid_size, initial_sort, initial_group_by, initial_columns) =
            resolve_folder_view_from(
                &initial_folder_views,
                &initial_path,
                global_view_mode,
                initial_config.grid_size,
                &default_columns,
            );
        let initial_dual_pane = initial_session.dual_pane || initial_config.dual_pane_default;
        let initial_secondary_path = initial_session
            .secondary_path
            .clone()
            .unwrap_or_else(|| initial_path.clone());
        let (sec_view_mode, sec_grid_size, sec_sort, sec_group_by, sec_columns) =
            resolve_folder_view_from(
                &initial_folder_views,
                &initial_secondary_path,
                global_view_mode,
                initial_config.grid_size,
                &default_columns,
            );
        let initial_viewport = (
            initial_session.window_width.max(960) as f32,
            initial_session.window_height.max(620) as f32,
        );
        let initial_collapsed_groups: HashSet<String> = initial_session
            .collapsed_sidebar_groups
            .iter()
            .cloned()
            .collect();

        let mut initial_tabs = TabManager::new(initial_path.clone());
        if let Some(tab) = initial_tabs.active_tab_mut() {
            tab.sort = initial_sort;
        }
        let mut initial_secondary = SecondaryPane::new(
            initial_secondary_path.clone(),
            sec_view_mode,
            sec_grid_size,
            sec_columns,
        );
        initial_secondary.group_by = sec_group_by;
        initial_secondary.sort_spec = sec_sort;
        if let Some(tab) = initial_secondary.tabs.active_tab_mut() {
            tab.sort = sec_sort;
        }

        let mut explorer = Self {
            runtime,
            theme,
            focus_handle,
            pane_focus,
            modals,
            tabs: initial_tabs,
            home_path,
            favorites: initial_config.favorites.clone(),
            known_folders: Vec::new(),
            drives: Vec::new(),
            network_connections: Vec::new(),
            folder_apps: Vec::new(),
            collapsed_sidebar_groups: initial_collapsed_groups,
            sidebar_visible: initial_session.sidebar_visible,
            preview_visible: initial_config.show_preview_pane,
            quick_look_open: false,
            preview: PreviewState::default(),
            preview_generation: GenerationId::new(0),
            preview_cancel: CancellationToken::new(),
            media_player: None,
            media_generation: GenerationId::new(0),
            view_mode: initial_view_mode,
            grid_size: initial_grid_size,
            markdown_raw: false,
            group_by: initial_group_by,
            collapsed_groups: HashSet::new(),
            show_hidden: initial_config.show_hidden,
            folder_size_mode: initial_config.effective_folder_size_mode(),
            sort_spec: initial_sort,
            all_entries: Arc::default(),
            entries: Vec::new(),
            tree_state: TreeState::new(),
            tree_rows: Vec::new(),
            tree_generation: GenerationId::new(0),
            tree_cancel: HashMap::new(),
            selected_index: None,
            selection: PaneSelection::default(),
            marquee: None,
            inline_rename: None,
            inline_rename_input: None,
            pending_collapse_click: None,
            type_ahead: TypeAheadState::default(),
            generation: GenerationId::new(0),
            cancel_token: CancellationToken::new(),
            folder_size_cancel: CancellationToken::new(),
            active_folder_size_tasks: 0,
            thumbnail_engine: ThumbnailEngine::new(),
            thumbnails: HashMap::new(),
            thumbnail_generation: GenerationId::new(0),
            thumbnail_cancel: CancellationToken::new(),
            is_loading: false,
            error_message: None,
            directories: DirectoryCache::default(),
            folder_sizes: FolderSizeCache::default(),
            folder_size_store: None,
            metadata_store: None,
            entry_tags: HashMap::new(),
            tag_counts: HashMap::new(),
            tag_load_generation: GenerationId::new(0),
            icons: ShellIconStore::default(),
            address_input,
            address_editing: false,
            address_generation: 0,
            address_suggestions: Vec::new(),
            suggestion_index: None,
            search_input,
            search_query: String::new(),
            flatten_mode: false,
            flatten_truncated: false,
            extension_filter: None,
            view_refresh_gate: view_state::ViewRefreshGate::default(),
            indexed_search: false,
            list_mode: ListMode::Browse,
            search_run: SearchRun::default(),
            search_hits: Vec::new(),
            recycle_items: Vec::new(),
            recycle_bin_has_items: false,
            search_engine: UnifiedSearchEngine::live_only(),
            search_index: None,
            index: None,
            index_status: IndexStatus::Disabled,
            index_backend: IndexBackendMode::StandardWatcher,
            build_generation: GenerationId::new(0),
            build_cancel: CancellationToken::new(),
            rebuild_pending: None,
            pending_selection: None,
            list_scroll_handle: ScrollHandle::new(),
            list_scroll: SmoothScroll::new(),
            scroll_frame_armed: false,
            ui_anim: crate::components::animations::UiAnimations::default(),
            ui_anim_frame_armed: false,
            external_drop: None,
            operations: Arc::new(FileOperationsEngine::new()),
            clipboard_tx,
            shutdown_token,
            can_paste: false,
            can_undo: false,
            can_redo: false,
            undo_history_open: false,
            undo_history: UndoHistorySnapshot::default(),
            status_message: None,
            prompt_state: None,
            conflict_dialog: None,
            pending_conflict_check: false,
            prompt_input: None,
            palette_input: None,
            prompt_focus_handle,
            active_operation: None,
            queued_operations: VecDeque::new(),
            last_operation_report: None,
            last_failed_retry_op: None,
            context_menu: None,
            dual_pane: initial_dual_pane,
            active_pane: PaneId::Primary,
            secondary: initial_secondary,
            sidebar_width: initial_session.sidebar_width,
            preview_width: initial_session.preview_width,
            preview_side: initial_session.preview_side,
            pane_split_ratio: initial_session.pane_split_ratio,
            split_orientation: initial_session.split_orientation,
            columns: initial_columns,
            default_columns,
            folder_views: initial_folder_views,
            splitter_drag: None,
            terminal_visible: initial_session.terminal_visible,
            terminal_height: initial_session.terminal_height,
            terminal_persisted_height: initial_session.terminal_height,
            terminal_width: initial_session.terminal_width,
            terminal_persisted_width: initial_session.terminal_width,
            terminal_dock: initial_session.terminal_dock,
            terminal_focus,
            terminal: None,
            terminal_generation: 0,
            terminal_rows_cache: terminal::TerminalRowsCache::default(),
            terminal_error: None,
            terminal_cwd: None,
            terminal_pending_cwd: None,
            terminal_cwd_request: CancellationToken::new(),
            terminal_tab: None,
            terminal_last_output_at: Instant::now(),
            terminal_has_focus: false,
            terminal_cell_metrics: TerminalCellMetrics::default(),
            terminal_measured_box: None,
            terminal_measured_font_size: onyx_config::DEFAULT_TERMINAL_FONT_SIZE,
            terminal_measured_font_family: TerminalFontFamily::default(),
            terminal_cursor_on: true,
            terminal_cursor_blink_at: Instant::now(),
            terminal_wake_task: None,
            terminal_selection: None,
            terminal_selection_anchor: None,
            terminal_grid_origin: std::rc::Rc::new(std::cell::RefCell::new(None)),
            terminal_menu: None,
            terminal_pointer: terminal::TerminalPointerState::default(),
            column_resize: None,
            column_reorder: None,
            suppress_next_header_click: false,
            tab_drag: None,
            git_status: None,
            command_palette: None,
            settings_open: false,
            settings_tab: settings_overlay::SettingsTab::default(),
            pending_key_chord: None,
            capturing_hotkey_for: None,
            batch_rename: None,
            archive: None,
            archive_listing_cache: HashMap::new(),
            archive_passwords: HashMap::new(),
            pending_archive_password_prompt: None,
            archive_clipboard: None,
            network_connect_dialog: None,
            network_connect_generation: GenerationId::new(0),
            network_disconnect_generation: GenerationId::new(0),
            remote_connect_dialog: None,
            remote_connect_generation: GenerationId::new(0),
            remote_credentials: HashMap::new(),
            remote_clipboard: None,
            archive_generation: GenerationId::new(0),
            archive_cancel: CancellationToken::new(),
            drag: None,
            external_drag_active: false,
            external_drag_returned_inside: false,
            viewport_size: initial_viewport,
            watch_cmd_tx,
            watch_cmd_rx: Some(watch_cmd_rx),
            watched_path: None,
            watch_cmd_tx_secondary,
            watch_cmd_rx_secondary: Some(watch_cmd_rx_secondary),
            clipboard_rx: Some(clipboard_rx),
            window_hwnd,
            window_handle,
            is_primary_window,
            background_tray_active: started_in_background,
            force_quit: false,
            deferred_started: false,
            _single_instance: None,
            _tray_icon: None,
            _hotplug_watcher: None,
            is_default_file_manager: false,
            is_win_e_intercept_enabled: false,
            launch_at_startup: initial_config.launch_at_startup,
            session_write_gate: Arc::new(Mutex::new(())),
            layout_touched: false,
            config_store,
            config: initial_config,
            custom_themes,
            _subscriptions: vec![addr_sub, search_sub],
        };

        let explorer_weak = cx.weak_entity();
        window.on_window_should_close(cx, move |_window, cx| {
            let mut allow_close = true;
            let _ = explorer_weak.update(cx, |explorer, cx| {
                allow_close = explorer.handle_window_should_close(cx);
            });
            allow_close
        });

        explorer.spawn_bootstrap_sidebar_and_config(cx);
        explorer.apply_initial_directory(initial_path, preflight, cx);
        if explorer.dual_pane {
            explorer.load_secondary_directory(initial_secondary_path, false, true, cx);
        }
        window.focus(&explorer.pane_focus[0], cx);
        if started_in_background {
            // Hidden `--background` windows do not receive `WM_PAINT`, so `on_next_frame`
            // would stall until restore; start IPC + tray immediately on the main loop.
            cx.spawn(async move |this, cx| {
                let _ = this.update(cx, |explorer, cx| {
                    explorer.start_deferred_subsystems(cx);
                });
            })
            .detach();
        } else {
            explorer.schedule_deferred_startup(window, cx);
        }
        explorer
    }

    /// Consumes the preflight Tokio `FsEngine::enumerate_dir` result when already ready
    /// so Frame 1 renders populated entries immediately, or seamlessly awaits it.
    fn apply_initial_directory(
        &mut self,
        initial_path: PathBuf,
        preflight: Option<PreflightEnumeration>,
        cx: &mut Context<Self>,
    ) {
        if Self::is_recycle_bin_path(&initial_path) {
            self.load_directory(initial_path, false, true, cx);
            return;
        }
        let Some(mut preflight) = preflight else {
            self.load_directory(initial_path, false, true, cx);
            return;
        };
        if !same_path(&preflight.path, &initial_path) {
            preflight.cancel.cancel();
            self.load_directory(initial_path, false, true, cx);
            return;
        }

        self.watched_path = Some(initial_path.clone());
        let _ = self.watch_cmd_tx.send(initial_path.clone());
        self.generation = preflight.generation;
        self.cancel_token = preflight.cancel.clone();
        self.folder_size_cancel = preflight.cancel.child_token();
        self.thumbnail_cancel = preflight.cancel.child_token();
        self.spawn_git_status_for(
            PaneId::Primary,
            initial_path.clone(),
            preflight.generation,
            preflight.cancel,
            cx,
        );

        match preflight.rx.try_recv() {
            Ok(Ok(mut entries)) => {
                sort_entries(&mut entries, self.sort_spec);
                self.directories.put(initial_path.clone(), entries.clone());
                self.tree_state.set_root(initial_path, entries.clone());
                self.all_entries = Arc::from(entries);
                self.error_message = None;
                self.is_loading = false;
                // The rows are filtered and ordered on a worker; their icons and thumbnails
                // follow once it has installed them.
                self.request_view_refresh_now_with(
                    view_state::ViewRefreshFollow::installed_listing(),
                    cx,
                );
            }
            Ok(Err(err)) => {
                self.is_loading = false;
                self.error_message = Some(err.to_string());
            }
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                self.is_loading = true;
                self.ensure_led_animation(cx);
                let generation = preflight.generation;
                cx.spawn(async move |this, cx| {
                    let Ok(result) = preflight.rx.await else {
                        return;
                    };
                    let _ = this.update(cx, |explorer, cx| {
                        if explorer.generation != generation {
                            return;
                        }
                        explorer.is_loading = false;
                        match result {
                            Ok(mut entries) => {
                                sort_entries(&mut entries, explorer.sort_spec);
                                explorer
                                    .directories
                                    .put(initial_path.clone(), entries.clone());
                                explorer.tree_state.set_root(initial_path, entries.clone());
                                explorer.all_entries = Arc::from(entries);
                                explorer.error_message = None;
                                // The first listing of the window: the worker installs the rows
                                // and the completion runs the pending selection, the folder-size
                                // scan, the icons, the thumbnails and the preview.
                                explorer.request_view_refresh_now_with(
                                    view_state::ViewRefreshFollow::first_listing(),
                                    cx,
                                );
                            }
                            Err(err) => {
                                explorer.all_entries = Arc::default();
                                explorer.entries.clear();
                                explorer.tree_rows.clear();
                                explorer.error_message = Some(err.to_string());
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                self.load_directory(initial_path, false, true, cx);
            }
        }
    }

    /// Arms the one-shot startup of the background subsystems.
    ///
    /// A callback registered here runs at the start of the next frame pass,
    /// before Frame 1 is drawn, so it only arms a second one. That second
    /// callback runs right after Frame 1 reaches the screen, which is where the
    /// index worker, the watchers, the clipboard monitor, the rayon pool, and the
    /// IPC listener may start without delaying the first paint.
    fn schedule_deferred_startup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity();
        window.on_next_frame(move |window, _cx| {
            let this = this.clone();
            window.on_next_frame(move |_window, cx| {
                this.update(cx, |explorer, cx| {
                    explorer.start_deferred_subsystems(cx);
                });
            });
        });
    }

    /// Starts everything Frame 1 did not need.
    ///
    /// Idempotent: the deferred callback and any on-demand caller can race, and
    /// the first one wins.
    fn start_deferred_subsystems(&mut self, cx: &mut Context<Self>) {
        if self.deferred_started {
            return;
        }
        self.deferred_started = true;

        let runtime = Arc::clone(&self.runtime);
        runtime.spawn_blocking(init_rayon_pool);

        if self.config.indexed_search {
            self.set_indexed_search(true, cx);
        }
        self.start_directory_watchers(cx);
        if let Some(clipboard_rx) = self.clipboard_rx.take() {
            self.start_clipboard_monitor(clipboard_rx, cx);
        }
        if self.is_primary_window {
            self.start_single_instance_listener(cx);
            self.sync_tray_icon(cx);
        }
        self.start_volume_hotplug_listener(cx);

        // Gently trim SQLite page caches and reclaimed OS pages shortly after startup settles.
        let trim_runtime = Arc::clone(&self.runtime);
        let (trim_tx, trim_rx) = tokio::sync::oneshot::channel::<()>();
        trim_runtime.spawn(async move {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let _ = trim_tx.send(());
        });
        cx.spawn(async move |this, cx| {
            if trim_rx.await.is_err() {
                return;
            }
            let _ = this.update(cx, |explorer, cx| {
                explorer.trim_idle_memory(false, cx);
            });
        })
        .detach();

        cx.notify();
    }

    /// Starts the primary and secondary directory watcher workers, consuming the
    /// command channels created in `new` so paths queued for Frame 1 are watched
    /// as soon as the workers exist.
    fn start_directory_watchers(&mut self, cx: &mut Context<Self>) {
        if let Some(watch_cmd_rx) = self.watch_cmd_rx.take() {
            start_directory_watcher_worker(
                Arc::clone(&self.runtime),
                self.shutdown_token.clone(),
                PaneId::Primary,
                watch_cmd_rx,
                cx,
            );
        }
        if let Some(watch_cmd_rx_secondary) = self.watch_cmd_rx_secondary.take() {
            start_directory_watcher_worker(
                Arc::clone(&self.runtime),
                self.shutdown_token.clone(),
                PaneId::Secondary,
                watch_cmd_rx_secondary,
                cx,
            );
        }
    }

    /// Starts the index worker and its event loop the first time it is needed.
    ///
    /// The deferred startup calls this right after Frame 1; an earlier search or
    /// `set_indexed_search` call starts it on demand instead.
    fn ensure_index_started(&mut self, cx: &mut Context<Self>) {
        if self.index.is_some() {
            return;
        }
        let (index_events_tx, index_events_rx) = mpsc::unbounded_channel();
        self.index = Some(IndexController::start(
            crate::search_index::index_path(self.config_store.dir()),
            &self.shutdown_token,
            index_events_tx,
        ));
        self.start_index_event_loop(index_events_rx, cx);
    }

    /// Starts the single-instance pipe listener and forwards its commands to the
    /// UI thread, so a warm re-launch restores this window and opens its path.
    fn start_single_instance_listener(&mut self, cx: &mut Context<Self>) {
        if self._single_instance.is_some() {
            return;
        }
        // The listener thread owns the pipe; this side only receives commands.
        let (command_tx, mut command_rx) = mpsc::unbounded_channel::<IpcCommand>();
        let Ok(server) = start_single_instance_server(move |command| {
            let _ = command_tx.send(command);
        }) else {
            return;
        };
        self._single_instance = Some(server);

        cx.spawn(async move |this, cx| {
            while let Some(command) = command_rx.recv().await {
                let Ok(window_info) = this.update(cx, |explorer, cx| {
                    explorer.handle_ipc_command(command, cx);
                    (explorer.window_hwnd, explorer.window_handle)
                }) else {
                    break;
                };
                if let (Some(hwnd), window_handle) = window_info {
                    let _ = restore_window(hwnd);
                    let _ = window_handle.update(cx, |_, window, _| {
                        window.activate_window();
                        window.refresh();
                    });
                }
            }
        })
        .detach();
    }

    /// Synchronizes the Windows system tray icon with the current background-residency state.
    fn sync_tray_icon(&mut self, cx: &mut Context<Self>) {
        let should_show = self.is_primary_window
            && self._single_instance.is_some()
            && (self.config.keep_running_in_background || self.background_tray_active);
        if !should_show {
            self._tray_icon = None;
            return;
        }
        if self._tray_icon.is_some() {
            return;
        }

        let (tray_tx, mut tray_rx) = mpsc::unbounded_channel::<TrayCommand>();
        let Ok(tray) = start_tray_icon("Onyx — File Explorer", move |command| {
            let _ = tray_tx.send(command);
        }) else {
            return;
        };
        self._tray_icon = Some(tray);

        cx.spawn(async move |this, cx| {
            while let Some(command) = tray_rx.recv().await {
                match command {
                    TrayCommand::Open => {
                        let Ok(window_info) = this.update(cx, |explorer, cx| {
                            cx.notify();
                            (explorer.window_hwnd, explorer.window_handle)
                        }) else {
                            break;
                        };
                        if let (Some(hwnd), window_handle) = window_info {
                            let _ = restore_window(hwnd);
                            let _ = window_handle.update(cx, |_, window, _| {
                                window.activate_window();
                                window.refresh();
                            });
                        }
                    }
                    TrayCommand::NewWindow => {
                        let Ok(runtime) =
                            this.update(cx, |explorer, _| Arc::clone(&explorer.runtime))
                        else {
                            break;
                        };
                        let initial_path = default_initial_path(None);
                        let config_store = ConfigStore::default_location();
                        let initial_config = config_store.load_config();
                        let initial_session = config_store.load_session();
                        let preflight =
                            start_preflight_enumeration(&runtime, &initial_path, &initial_config);
                        let bootstrap = StartupBootstrap {
                            config_store,
                            initial_config,
                            initial_session,
                            preflight,
                            started_in_background: false,
                            is_primary_window: false,
                        };
                        cx.update(|cx| {
                            if let Err(err) =
                                open_explorer_window(runtime, initial_path, bootstrap, cx)
                            {
                                eprintln!("failed to open new Onyx window: {err}");
                            }
                        });
                    }
                    TrayCommand::Quit => {
                        let _ = this.update(cx, |explorer, cx| {
                            explorer.quit_app(cx);
                        });
                        break;
                    }
                }
            }
        })
        .detach();
    }

    /// Handles a direct click on the custom titlebar Close button.
    pub fn request_window_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.handle_window_should_close(cx) {
            window.remove_window();
        }
    }

    /// Intercepts window close when background-residency is active (`SW_HIDE` to tray),
    /// or persists session bounds and permits real window teardown on quit.
    fn handle_window_should_close(&mut self, cx: &mut Context<Self>) -> bool {
        if self.force_quit {
            self.persist_session_sync();
            self._tray_icon.take();
            return true;
        }

        if self.is_primary_window && self.config.keep_running_in_background {
            if !self.deferred_started {
                self.start_deferred_subsystems(cx);
            }
            self.sync_tray_icon(cx);
            if self._single_instance.is_some()
                && self._tray_icon.is_some()
                && let Some(hwnd) = self.window_hwnd
                && hide_window(hwnd).is_ok()
            {
                // Keep thumbnails, icons, and GPU/font pages hot in RAM so reopening
                // from the background tray feels instant (only shrink SQLite caches).
                self.trim_idle_memory(false, cx);
                self.persist_session();
                return false;
            }
        }

        self.persist_session_sync();
        if self.is_primary_window {
            self._tray_icon.take();
        }
        true
    }

    /// Explicitly quits Onyx (from tray **Quit**, `Ctrl+Q`, or command palette), tearing
    /// down background residency and removing the tray icon cleanly.
    pub fn quit_app(&mut self, cx: &mut Context<Self>) {
        self.force_quit = true;
        self.persist_session_sync();
        self._tray_icon.take();
        self._single_instance.take();
        self._hotplug_watcher.take();
        self.shutdown_token.cancel();
        cx.quit();
    }

    /// Raises this window and opens the path a warm re-launch forwarded.
    fn handle_ipc_command(&mut self, command: IpcCommand, cx: &mut Context<Self>) {
        if let Some(hwnd) = self.window_hwnd {
            let _ = restore_window(hwnd);
        }
        let forwarded = match command {
            IpcCommand::OpenPath(path) => path,
            IpcCommand::ShowWindow => None,
        };
        let Some(path) = forwarded else {
            cx.notify();
            return;
        };

        if Self::is_recycle_bin_path(&path) {
            self.open_ipc_target(path, true, cx);
            return;
        }

        let runtime = Arc::clone(&self.runtime);
        let path_for_check = path.clone();
        let (tx, rx) = oneshot::channel();
        runtime.spawn_blocking(move || {
            let _ = tx.send(path_for_check.is_dir());
        });
        cx.spawn(async move |this, cx| {
            let Ok(is_dir) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                explorer.open_ipc_target(path, is_dir, cx);
            });
        })
        .detach();
    }

    fn open_ipc_target(&mut self, path: PathBuf, is_dir: bool, cx: &mut Context<Self>) {
        // A forwarded file opens its folder with that file revealed.
        let (directory, selection) = if Self::is_recycle_bin_path(&path) || is_dir {
            (path, None)
        } else if let Some(parent) = path.parent() {
            (parent.to_path_buf(), Some(path))
        } else {
            return;
        };

        // Reuse the tab already showing the folder instead of stacking duplicates.
        if let Some(index) = self
            .tabs
            .tabs()
            .iter()
            .position(|tab| same_path(&tab.path, &directory))
        {
            if self.tabs.switch_tab(index) {
                self.address_editing = false;
                if let Some(tab) = self.tabs.active_tab() {
                    self.sort_spec = tab.sort;
                }
            }
        } else {
            self.tabs.new_tab(directory.clone());
            self.sort_spec = self
                .tabs
                .active_tab()
                .map_or_else(SortSpec::default, |tab| tab.sort);
        }
        self.pending_selection = selection;
        self.load_directory(directory, true, true, cx);
        cx.notify();
    }

    /// Starts the `WM_DEVICECHANGE` volume hotplug watcher and forwards drive
    /// arrival and removal events to the UI thread.
    fn start_volume_hotplug_listener(&mut self, cx: &mut Context<Self>) {
        if self._hotplug_watcher.is_some() {
            return;
        }
        let (event_tx, mut event_rx) = mpsc::unbounded_channel::<DriveChangeEvent>();
        let Ok(watcher) = start_volume_hotplug_watcher(move |event| {
            let _ = event_tx.send(event);
        }) else {
            return;
        };
        self._hotplug_watcher = Some(watcher);

        let runtime = Arc::clone(&self.runtime);
        let icon_cache_path = self
            .config_store
            .dir()
            .join("cache")
            .join("sidebar_icons.bin");
        cx.spawn(async move |this, cx| {
            while let Some(event) = event_rx.recv().await {
                let (drives_tx, drives_rx) = oneshot::channel();
                let cache_path = icon_cache_path.clone();
                runtime.spawn_blocking(move || {
                    let drives = enumerate_drives();
                    let network_connections = enumerate_network_connections().unwrap_or_default();
                    let mut icons = Vec::with_capacity(drives.len() + network_connections.len());
                    let mut disk_cache = SidebarIconStore::load(&cache_path);
                    let mut dirty = false;
                    for drive in &drives {
                        let key = path_icon_key(&drive.root);
                        let icon = extract_drive_icon_rgba(&drive.root, drive.kind);
                        if let Some(ref rgba) = icon
                            && disk_cache.put(
                                key.clone(),
                                RgbaImageData::new(rgba.width, rgba.height, rgba.pixels.clone()),
                            )
                        {
                            dirty = true;
                        }
                        icons.push((key, icon));
                    }
                    for conn in &network_connections {
                        let root = conn.root_path();
                        let key = path_icon_key(&root);
                        if !icons.iter().any(|(existing, _)| existing == &key) {
                            let icon =
                                extract_drive_icon_rgba(&root, onyx_core::DriveKind::Network);
                            icons.push((key, icon));
                        }
                    }
                    if dirty {
                        let _ = disk_cache.save();
                    }
                    let _ = drives_tx.send((drives, network_connections, icons));
                });
                let Ok((drives, network_connections, drive_icons)) = drives_rx.await else {
                    continue;
                };
                let alive = this
                    .update(cx, |explorer, cx| {
                        explorer.handle_drive_change_event(
                            event,
                            drives,
                            network_connections,
                            drive_icons,
                            cx,
                        );
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    /// Applies a volume arrival or removal notification: refreshes sidebar drives
    /// and icons, updates the status bar, and navigates away from removed volumes.
    fn handle_drive_change_event(
        &mut self,
        event: DriveChangeEvent,
        drives: Vec<DriveInfo>,
        network_connections: Vec<NetworkConnection>,
        drive_icons: Vec<(String, Option<RgbaIcon>)>,
        cx: &mut Context<Self>,
    ) {
        self.drives = drives;
        self.network_connections = network_connections;
        self.icons.insert_batch(drive_icons);
        self.status_message = Some(drive_change_status_message(&event));

        if event.kind == DriveChangeKind::Removed && !event.drive_letters.is_empty() {
            for &letter in &event.drive_letters {
                let root = PathBuf::from(format!("{letter}:\\"));
                self.invalidate_path_caches(&root);
            }
            let home = self.home_path.clone();
            if !self.is_recycle_bin_mode()
                && path_is_on_drive_letters(self.current_path(), &event.drive_letters)
            {
                self.load_directory(home.clone(), true, true, cx);
            }
            if path_is_on_drive_letters(&self.secondary.path, &event.drive_letters) {
                if self.dual_pane {
                    self.load_secondary_directory(home, true, true, cx);
                } else {
                    self.secondary.path = home.clone();
                    self.secondary.history = NavHistory::with_initial(home);
                }
            }
        }
        cx.notify();
    }

    // ---- Lazy hidden inputs ----

    /// Creates the prompt dialog's name field and its key handling on first use.
    ///
    /// The three hidden inputs are not part of Frame 1, so building them with the
    /// rest of the explorer only adds entity registration and layout time to the
    /// first paint.
    fn ensure_prompt_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(input) = &self.prompt_input {
            return input.clone();
        }
        let input = cx.new(|cx| InputState::new(window, cx));
        let subscription = cx.subscribe_in(
            &input,
            window,
            |explorer, _state, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) && explorer.prompt_state.is_some() {
                    explorer.confirm_prompt(window, cx);
                }
            },
        );
        self._subscriptions.push(subscription);
        self.prompt_input = Some(input.clone());
        input
    }

    /// Creates the inline rename field and its key handling on first use.
    fn ensure_inline_rename_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(input) = &self.inline_rename_input {
            return input.clone();
        }
        let input = cx.new(|cx| InputState::new(window, cx));
        let subscription = cx.subscribe_in(
            &input,
            window,
            |explorer, _state, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { .. } => {
                    if explorer.inline_rename.is_some() {
                        explorer.commit_inline_rename(window, cx);
                    }
                }
                InputEvent::Blur => {
                    if explorer.inline_rename.is_some() {
                        explorer.cancel_inline_rename(window, cx);
                    }
                }
                InputEvent::Change | InputEvent::Focus => {}
            },
        );
        self._subscriptions.push(subscription);
        self.inline_rename_input = Some(input.clone());
        input
    }

    /// Creates the command palette field and its key handling on first use.
    fn ensure_palette_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(input) = &self.palette_input {
            return input.clone();
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Type a command, or ? to search files…")
        });
        let subscription = cx.subscribe_in(
            &input,
            window,
            |explorer, state, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    let query = state.read(cx).value().to_string();
                    explorer.on_palette_query_changed(query, cx);
                }
                InputEvent::PressEnter { .. } => {
                    explorer.activate_palette_selection(window, cx);
                }
                InputEvent::Focus | InputEvent::Blur => {}
            },
        );
        self._subscriptions.push(subscription);
        self.palette_input = Some(input.clone());
        input
    }

    // ---- Queries for modular components ----

    #[must_use]
    pub fn current_path(&self) -> &Path {
        self.tabs
            .active_tab()
            .map_or(&self.home_path, |tab| &tab.path)
    }

    #[must_use]
    pub fn active_history(&self) -> Option<&NavHistory> {
        match self.active_pane {
            PaneId::Primary => self.tabs.active_tab().map(|tab| &tab.history),
            PaneId::Secondary => Some(&self.secondary.history),
        }
    }

    #[must_use]
    pub fn is_current_favorite(&self) -> bool {
        let pane = if self.dual_pane {
            self.active_pane
        } else {
            PaneId::Primary
        };
        let current = self.pane_path(pane);
        self.favorites
            .iter()
            .any(|fav| same_path(&fav.path, current))
    }

    #[must_use]
    pub(crate) fn pane_tabs(&self, pane: PaneId) -> &[TabState] {
        match pane {
            PaneId::Primary => self.tabs.tabs(),
            PaneId::Secondary => self.secondary.tabs.tabs(),
        }
    }

    #[must_use]
    pub(crate) fn pane_active_tab_index(&self, pane: PaneId) -> usize {
        match pane {
            PaneId::Primary => self.tabs.active_index(),
            PaneId::Secondary => self.secondary.tabs.active_index(),
        }
    }

    #[must_use]
    pub(crate) fn pane_can_go_back(&self, pane: PaneId) -> bool {
        match pane {
            PaneId::Primary => self
                .tabs
                .active_tab()
                .is_some_and(|t| t.history.can_go_back()),
            PaneId::Secondary => self.secondary.history.can_go_back(),
        }
    }

    #[must_use]
    pub(crate) fn pane_can_go_forward(&self, pane: PaneId) -> bool {
        match pane {
            PaneId::Primary => self
                .tabs
                .active_tab()
                .is_some_and(|t| t.history.can_go_forward()),
            PaneId::Secondary => self.secondary.history.can_go_forward(),
        }
    }

    #[must_use]
    pub(crate) fn pane_can_go_up(&self, pane: PaneId) -> bool {
        parent_path_for(self.pane_path(pane)).is_some()
    }

    #[must_use]
    pub fn pane_git_status(&self, pane: PaneId) -> Option<&GitDirStatus> {
        match pane {
            PaneId::Primary => self.git_status.as_ref(),
            PaneId::Secondary => self.secondary.git_status.as_ref(),
        }
    }

    #[must_use]
    pub fn entry_git_status(&self, pane: PaneId, path: &Path) -> Option<GitFileStatus> {
        self.pane_git_status(pane)?.status_for(path)
    }

    pub fn toggle_markdown_raw(&mut self, cx: &mut Context<Self>) {
        self.markdown_raw = !self.markdown_raw;
        cx.notify();
    }

    /// Computes frame padding (`left`, `right`, `bottom`) and workspace column widths
    /// cleanly so rendering, marquee hit-testing, and tab dragging stay synchronized.
    /// Padding the workspace frame adds inside the window, as `(left, right, bottom)`.
    fn workspace_frame_pads(&self) -> (f32, f32, f32) {
        let frame_pad_left = if self.theme.is_celestial() && !self.sidebar_visible {
            8.0
        } else {
            0.0
        };
        let frame_pad_right = if self.theme.is_celestial() { 8.0 } else { 0.0 };
        let frame_pad_bottom = if self.theme.is_celestial() { 8.0 } else { 0.0 };
        (frame_pad_left, frame_pad_right, frame_pad_bottom)
    }

    fn workspace_frame_layout(&self) -> (f32, f32, f32, splitter::WorkspaceLayout) {
        let (frame_pad_left, frame_pad_right, frame_pad_bottom) = self.workspace_frame_pads();
        let content_w = (self.viewport_size.0 - frame_pad_left - frame_pad_right).max(0.0);
        // A side-docked panel is a column of the workspace row, so it comes off the width the
        // file panes may use (the same way the frame padding does) instead of their height.
        let terminal_space_w = self.terminal_side_space_width(content_w);
        let horizontal_split =
            self.dual_pane && self.split_orientation == SplitOrientation::Horizontal;
        let layout = splitter::compute_workspace_layout_with_orientation(
            (content_w - terminal_space_w).max(0.0),
            self.sidebar_visible,
            self.sidebar_width,
            self.dual_pane,
            horizontal_split,
            self.pane_split_ratio,
            self.preview_visible,
            self.preview_width,
        );
        (frame_pad_left, frame_pad_right, frame_pad_bottom, layout)
    }

    fn workspace_files_height(&self) -> f32 {
        let (_, _, frame_pad_bottom) = self.workspace_frame_pads();
        let mut height = (self.viewport_size.1 - 178.0 - frame_pad_bottom).max(240.0);
        if self.terminal_visible && !self.terminal_dock.is_side() {
            // The bottom dock and its splitter come out of the file panes' height, so the
            // workspace row shrinks instead of pushing the panel off the window. A side dock
            // keeps the row at full height and takes width instead.
            height = (height - self.terminal_panel_height() - splitter::SPLITTER_WIDTH).max(240.0);
        }
        height
    }

    /// Returns `(left_x, width)` in viewport coordinates for `pane`.
    fn pane_horizontal_bounds(&self, pane: PaneId) -> (f32, f32) {
        let (frame_pad_left, frame_pad_right, _, layout) = self.workspace_frame_layout();
        let mut left = frame_pad_left;
        if self.terminal_dock == TerminalDock::Left {
            // A left-docked panel column and its splitter come before the sidebar.
            let content_w = (self.viewport_size.0 - frame_pad_left - frame_pad_right).max(0.0);
            left += self.terminal_side_space_width(content_w);
        }
        if self.sidebar_visible {
            left += layout.sidebar_w + splitter::SPLITTER_WIDTH;
        }
        if self.preview_visible && self.preview_side == PreviewSide::Left {
            left += layout.preview_w + splitter::SPLITTER_WIDTH;
        }
        if self.dual_pane && self.split_orientation == SplitOrientation::Horizontal {
            return (left, layout.files_area_w);
        }
        match pane {
            PaneId::Primary => (left, layout.primary_w),
            PaneId::Secondary => (
                left + layout.primary_w + splitter::SPLITTER_WIDTH,
                layout.secondary_w,
            ),
        }
    }

    #[must_use]
    pub fn is_sidebar_group_collapsed(&self, group_id: &str) -> bool {
        self.collapsed_sidebar_groups.contains(group_id)
    }

    #[must_use]
    pub fn search_query_text(&self) -> &str {
        &self.search_query
    }

    #[must_use]
    pub fn has_selection(&self) -> bool {
        !self.pane_selection(self.active_pane).is_empty() || self.selected_entry().is_some()
    }

    #[must_use]
    pub fn selected_entry(&self) -> Option<&FileEntry> {
        self.pane_selected_index(self.active_pane)
            .and_then(|idx| self.pane_entries(self.active_pane).get(idx))
    }

    /// Returns all currently selected entries in the active pane, ordered by index.
    #[must_use]
    pub fn selected_entries(&self) -> Vec<&FileEntry> {
        let pane = self.active_pane;
        let entries = self.pane_entries(pane);
        let mut out: Vec<&FileEntry> = self
            .pane_selection(pane)
            .indices()
            .iter()
            .filter_map(|&idx| entries.get(idx))
            .collect();
        if out.is_empty()
            && let Some(entry) = self.selected_entry()
        {
            out.push(entry);
        }
        out
    }

    /// Returns the paths of all currently selected entries in the active pane.
    #[must_use]
    pub fn selected_paths(&self) -> Vec<PathBuf> {
        self.selected_entries()
            .into_iter()
            .map(|entry| entry.path.clone())
            .collect()
    }

    #[must_use]
    pub fn pane_selection(&self, pane: PaneId) -> &PaneSelection {
        match pane {
            PaneId::Primary => &self.selection,
            PaneId::Secondary => &self.secondary.selection,
        }
    }

    fn pane_selection_mut(&mut self, pane: PaneId) -> &mut PaneSelection {
        match pane {
            PaneId::Primary => &mut self.selection,
            PaneId::Secondary => &mut self.secondary.selection,
        }
    }

    #[must_use]
    pub fn pane_is_selected(&self, pane: PaneId, idx: usize) -> bool {
        self.pane_selection(pane).contains(idx)
    }

    fn sync_pane_selected_index(&mut self, pane: PaneId) {
        let lead = self.pane_selection(pane).lead();
        match pane {
            PaneId::Primary => self.selected_index = lead,
            PaneId::Secondary => self.secondary.selected_index = lead,
        }
    }

    fn clear_pane_selection(&mut self, pane: PaneId) {
        self.pane_selection_mut(pane).clear();
        self.sync_pane_selected_index(pane);
    }

    fn set_single_selection(&mut self, pane: PaneId, idx: usize) {
        let len = self.pane_entries(pane).len();
        self.pane_selection_mut(pane).select_single(idx, len);
        self.sync_pane_selected_index(pane);
    }

    #[must_use]
    pub fn can_paste(&self) -> bool {
        self.can_paste || self.archive_clipboard.is_some() || self.remote_clipboard.is_some()
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        self.can_undo
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        self.can_redo
    }

    #[must_use]
    pub fn is_activity_active(&self) -> bool {
        self.is_loading
            || self.active_folder_size_tasks > 0
            || self.secondary.is_loading
            || self.secondary.active_folder_size_tasks > 0
            || self.active_operation.is_some()
            || self.search_run.is_busy()
            || self.index_status.is_busy()
            || self
                .command_palette
                .as_ref()
                .is_some_and(|palette| palette.search.run.is_busy())
    }

    #[must_use]
    pub fn led_label(&self) -> String {
        if self.active_operation.is_some() {
            "Working".to_string()
        } else if self.search_run.is_busy()
            || self
                .command_palette
                .as_ref()
                .is_some_and(|palette| palette.search.run.is_busy())
        {
            let matches = match self.search_run.status() {
                SearchStatus::Running { matches } => *matches,
                _ => self
                    .command_palette
                    .as_ref()
                    .and_then(|palette| match palette.search.run.status() {
                        SearchStatus::Running { matches } => Some(*matches),
                        _ => None,
                    })
                    .unwrap_or(0),
            };
            if matches > 0 {
                format!("Searching ({matches})")
            } else {
                "Searching".to_string()
            }
        } else if self.index_status.is_busy() {
            "Indexing".to_string()
        } else if self.is_loading || self.secondary.is_loading {
            "Scanning".to_string()
        } else if self.active_folder_size_tasks > 0 || self.secondary.active_folder_size_tasks > 0 {
            "Sizing".to_string()
        } else if self.active_pane_error().is_some() {
            "Error".to_string()
        } else {
            "Ready".to_string()
        }
    }

    #[must_use]
    fn active_pane_error(&self) -> Option<&str> {
        self.pane_error_message(self.active_pane)
    }

    #[must_use]
    pub(crate) fn pane_max_entry_bytes(&self, pane: PaneId) -> u64 {
        self.pane_entries(pane)
            .iter()
            .filter_map(|entry| {
                if entry.is_dir() {
                    self.folder_sizes.get(&entry.path).map(|s| s.total_bytes)
                } else {
                    Some(entry.size)
                }
            })
            .max()
            .unwrap_or(0)
    }

    // ---- Bootstrap & background tasks ----

    fn spawn_bootstrap_sidebar_and_config(&mut self, cx: &mut Context<Self>) {
        let store = self.config_store.clone();
        let favorites = self.config.favorites.clone();
        let custom_folder_apps = self.config.open_folder_apps.clone();
        let home_path = self.home_path.clone();
        let runtime = Arc::clone(&self.runtime);

        // Phase 1 (fast): known folders, drives, and cached sidebar icons so the
        // sidebar populates immediately without waiting for WNet, app discovery, or SQLite.
        let fast_store = store.clone();
        let fast_home = home_path.clone();
        let (fast_tx, fast_rx) = tokio::sync::oneshot::channel();
        runtime.spawn_blocking(move || {
            let cache_dir = fast_store.dir().join("cache");
            let icon_cache_path = cache_dir.join("sidebar_icons.bin");
            let mut icon_disk_cache = SidebarIconStore::load(&icon_cache_path);
            let mut icon_cache_dirty = false;

            let known_folders = enumerate_known_folders();
            let drives = enumerate_drives();

            let mut sidebar_icons =
                Vec::with_capacity(favorites.len() + known_folders.len() + drives.len() + 3);
            for fav in &favorites {
                let key = path_icon_key(&fav.path);
                let path = fav.path.clone();
                sidebar_icons.push(resolve_cached_sidebar_icon(
                    key,
                    &mut icon_disk_cache,
                    &mut icon_cache_dirty,
                    || extract_path_icon_rgba(&path, true),
                ));
            }
            for folder in &known_folders {
                let key = path_icon_key(&folder.path);
                let path = folder.path.clone();
                sidebar_icons.push(resolve_cached_sidebar_icon(
                    key,
                    &mut icon_disk_cache,
                    &mut icon_cache_dirty,
                    || extract_path_icon_rgba(&path, true),
                ));
            }
            for drive in &drives {
                let key = path_icon_key(&drive.root);
                let root = drive.root.clone();
                let kind = drive.kind;
                sidebar_icons.push(resolve_cached_sidebar_icon(
                    key,
                    &mut icon_disk_cache,
                    &mut icon_cache_dirty,
                    || extract_drive_icon_rgba(&root, kind),
                ));
            }

            let home_key = path_icon_key(&fast_home);
            if !sidebar_icons.iter().any(|(k, _)| k == &home_key) {
                sidebar_icons.push(resolve_cached_sidebar_icon(
                    home_key,
                    &mut icon_disk_cache,
                    &mut icon_cache_dirty,
                    || extract_path_icon_rgba(&fast_home, true),
                ));
            }
            for (suffix, full) in [(":empty", false), (":full", true)] {
                let key = format!("{RECYCLE_BIN_ICON_PREFIX}{suffix}");
                sidebar_icons.push(resolve_cached_sidebar_icon(
                    key,
                    &mut icon_disk_cache,
                    &mut icon_cache_dirty,
                    || recycle_bin_icon_rgba(full),
                ));
            }

            if icon_cache_dirty {
                let _ = icon_disk_cache.save();
            }

            let _ = fast_tx.send((known_folders, drives, sidebar_icons));
        });

        cx.spawn(async move |this, cx| {
            let Ok((known_folders, drives, sidebar_icons)) = fast_rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                explorer.known_folders = known_folders;
                explorer.drives = drives;
                explorer.icons.insert_batch(sidebar_icons);
                explorer.refresh_recycle_bin_icons(cx);
                cx.notify();
            });
        })
        .detach();

        // Phase 2 (background): SQLite stores, registry checks, WNet network shares,
        // custom theme discovery, and installed folder-app scanning.
        let (slow_tx, slow_rx) = tokio::sync::oneshot::channel();
        runtime.spawn_blocking(move || {
            let is_default_file_manager = onyx_windows::is_default_file_manager();
            let is_win_e_intercept_enabled = onyx_windows::is_win_e_intercept_enabled();
            let launch_at_startup = onyx_windows::is_launch_at_startup();
            let cache_dir = store.dir().join("cache");
            let db_path = cache_dir.join("folder_sizes.db");
            let size_store = FolderSizeStore::open(&db_path).ok().map(Arc::new);
            let meta_db_path = cache_dir.join("metadata.sqlite");
            let metadata_store = MetadataStore::open(&meta_db_path).ok().map(Arc::new);
            let tag_counts = metadata_store
                .as_ref()
                .and_then(|ms| ms.tag_counts().ok())
                .map(raw_tag_counts_to_map)
                .unwrap_or_default();

            let network_connections = enumerate_network_connections().unwrap_or_default();
            let mut network_icons = Vec::with_capacity(network_connections.len());
            if !network_connections.is_empty() {
                let icon_cache_path = cache_dir.join("sidebar_icons.bin");
                let mut icon_disk_cache = SidebarIconStore::load(&icon_cache_path);
                let mut icon_cache_dirty = false;
                for conn in &network_connections {
                    let root = conn.root_path();
                    let key = path_icon_key(&root);
                    if !network_icons.iter().any(|(k, _)| k == &key) {
                        network_icons.push(resolve_cached_sidebar_icon(
                            key,
                            &mut icon_disk_cache,
                            &mut icon_cache_dirty,
                            || extract_drive_icon_rgba(&root, onyx_core::DriveKind::Network),
                        ));
                    }
                }
                if icon_cache_dirty {
                    let _ = icon_disk_cache.save();
                }
            }

            let custom_themes = discover_custom_themes(&themes_dir_for(store.dir()));
            let mut folder_apps = discover_installed_folder_apps();
            for custom in custom_folder_apps {
                let name = custom.name.trim();
                let exe = custom.executable.trim();
                if name.is_empty() || exe.is_empty() {
                    continue;
                }
                let id = format!("custom:{}", name.to_ascii_lowercase().replace(' ', "-"));
                folder_apps.push(FolderApp {
                    id,
                    label: name.to_string(),
                    executable: PathBuf::from(exe),
                    extra_args: custom.args,
                });
            }

            let _ = slow_tx.send((
                is_default_file_manager,
                is_win_e_intercept_enabled,
                launch_at_startup,
                size_store,
                metadata_store,
                tag_counts,
                network_connections,
                network_icons,
                custom_themes,
                folder_apps,
            ));
        });

        cx.spawn(async move |this, cx| {
            let Ok((
                is_default_file_manager,
                is_win_e_intercept_enabled,
                launch_at_startup,
                size_store,
                metadata_store,
                tag_counts,
                network_connections,
                network_icons,
                custom_themes,
                folder_apps,
            )) = slow_rx.await
            else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                explorer.is_default_file_manager = is_default_file_manager;
                explorer.is_win_e_intercept_enabled = is_win_e_intercept_enabled;
                explorer.launch_at_startup = launch_at_startup;
                explorer.folder_size_store = size_store;
                explorer.metadata_store = metadata_store;
                explorer.tag_counts = tag_counts;
                explorer.network_connections = network_connections;
                explorer.folder_apps = folder_apps;
                if explorer.custom_themes.is_empty() && !custom_themes.is_empty() {
                    explorer.custom_themes = custom_themes;
                }
                if !network_icons.is_empty() {
                    explorer.icons.insert_batch(network_icons);
                }

                // Trigger folder size pass & grid thumbnails if directory already loaded
                if !explorer.is_loading && !explorer.entries.is_empty() {
                    explorer.queue_folder_sizes(cx);
                    explorer.queue_thumbnails(cx);
                    explorer.refresh_tags_for_visible_entries(cx);
                }
                explorer.update_preview(cx);
                cx.notify();
            });
        })
        .detach();
    }

    // ---- Async Grid Thumbnails (ThumbnailEngine, max 4 workers) ----

    fn queue_thumbnails(&mut self, cx: &mut Context<Self>) {
        let mut panes = Vec::new();
        if self.pane_view_mode(PaneId::Primary) == ViewMode::Grid {
            panes.push(PaneId::Primary);
        }
        if self.dual_pane && self.pane_view_mode(PaneId::Secondary) == ViewMode::Grid {
            panes.push(PaneId::Secondary);
        }
        if panes.is_empty() {
            self.thumbnail_cancel.cancel();
            return;
        }

        self.thumbnail_cancel.cancel();
        let cancel = self.cancel_token.child_token();
        self.thumbnail_cancel = cancel.clone();
        self.thumbnail_generation = self.thumbnail_generation.next();
        let thumb_gen = self.thumbnail_generation;

        let mut pending = VecDeque::new();
        let mut thumb_target_px = 0u32;
        for pane in &panes {
            thumb_target_px = thumb_target_px.max(self.pane_grid_size(*pane).thumbnail_px());
            for entry in self.pane_entries(*pane) {
                if entry.is_dir()
                    || ArchiveVirtualPath::parse(&entry.path).is_some()
                    || RemoteVirtualPath::parse(&entry.path).is_some()
                    || !is_thumbnail_supported(&entry.path)
                    || self.thumbnails.contains_key(&entry.path)
                {
                    continue;
                }
                pending.push_back(entry.path.clone());
            }
        }

        if pending.is_empty() {
            return;
        }

        let worker_count = pending.len().min(MAX_THUMBNAIL_WORKERS);
        let shared_queue = Arc::new(Mutex::new(pending));
        let (tx, mut rx) = mpsc::unbounded_channel::<(PathBuf, Arc<RenderImage>)>();

        for _ in 0..worker_count {
            let queue = Arc::clone(&shared_queue);
            let engine = self.thumbnail_engine.clone();
            let cancel_tok = cancel.clone();
            let tx_worker = tx.clone();
            self.runtime.spawn(async move {
                loop {
                    if cancel_tok.is_cancelled() {
                        break;
                    }
                    let next_path = {
                        let Ok(mut guard) = queue.lock() else {
                            break;
                        };
                        guard.pop_front()
                    };
                    let Some(path) = next_path else {
                        break;
                    };
                    match engine
                        .load_thumbnail(path.clone(), thumb_target_px, cancel_tok.clone())
                        .await
                    {
                        Ok(thumb) => {
                            if cancel_tok.is_cancelled() {
                                break;
                            }
                            if let Some(render_img) =
                                rgba_pixels_to_render_image(thumb.width, thumb.height, &thumb.rgba)
                                && tx_worker.send((path, render_img)).is_err()
                            {
                                break;
                            }
                        }
                        Err(OnyxError::Cancelled) => break,
                        Err(_) => {}
                    }
                }
            });
        }
        drop(tx);

        cx.spawn(async move |this, cx| {
            while let Some((path, render_img)) = rx.recv().await {
                let keep_going = this
                    .update(cx, |explorer, cx| {
                        let any_grid = explorer.pane_view_mode(PaneId::Primary) == ViewMode::Grid
                            || (explorer.dual_pane
                                && explorer.pane_view_mode(PaneId::Secondary) == ViewMode::Grid);
                        if explorer.thumbnail_generation != thumb_gen
                            || !any_grid
                            || explorer.thumbnail_cancel.is_cancelled()
                        {
                            return false;
                        }
                        explorer.thumbnails.insert(path, render_img);
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    // ---- Async Windows Shell Icons ----

    fn queue_entry_icons(&mut self, cx: &mut Context<Self>) {
        let mut seen: HashSet<String> = HashSet::new();
        let mut work: Vec<(String, PathBuf, bool)> = Vec::new();
        let mut panes = vec![PaneId::Primary];
        if self.dual_pane {
            panes.push(PaneId::Secondary);
        }
        let mut enqueue = |icons: &mut ShellIconStore, entry: &FileEntry| {
            let key = entry_icon_key(entry);
            if RemoteVirtualPath::parse(&entry.path).is_some() && key.starts_with("path:") {
                return;
            }
            if icons.needs_fetch(&key) && seen.insert(key.clone()) {
                icons.mark_pending(key.clone());
                work.push((key, entry.path.clone(), entry.is_dir()));
            }
        };

        for pane in panes {
            let offset = self.pane_list_offset(pane);
            let viewport = {
                let measured = self.pane_list_viewport(pane);
                if measured > 0.0 { measured } else { 720.0 }
            };
            let (first_item, end_item) = if self.pane_view_mode(pane) == ViewMode::Grid {
                let cols = self.pane_grid_columns(pane);
                let row_h = self.pane_grid_size(pane).row_height().max(1.0);
                let start_row = (offset / row_h).floor().max(0.0) as usize;
                let visible_count = (viewport / row_h).ceil().max(1.0) as usize + 3;
                (
                    start_row.saturating_mul(cols),
                    start_row.saturating_add(visible_count).saturating_mul(cols),
                )
            } else {
                let row_h = self.row_height().max(1.0);
                let start_row = (offset / row_h).floor().max(0.0) as usize;
                let visible_count = (viewport / row_h).ceil().max(1.0) as usize + 8;
                (start_row, start_row.saturating_add(visible_count))
            };

            let entries_slice: &[FileEntry] = match pane {
                PaneId::Primary => &self.entries,
                PaneId::Secondary => &self.secondary.entries,
            };
            let clamped_start = first_item.min(entries_slice.len());
            let clamped_end = end_item.min(entries_slice.len());
            // Prioritize visible viewport entries first so onscreen icons appear immediately.
            for entry in &entries_slice[clamped_start..clamped_end] {
                enqueue(&mut self.icons, entry);
            }
            for entry in &entries_slice[..clamped_start] {
                enqueue(&mut self.icons, entry);
            }
            for entry in &entries_slice[clamped_end..] {
                enqueue(&mut self.icons, entry);
            }
        }
        if work.is_empty() {
            return;
        }
        self.spawn_icon_batch(work, cx);
    }

    fn spawn_icon_batch(&self, work: Vec<(String, PathBuf, bool)>, cx: &mut Context<Self>) {
        let runtime = Arc::clone(&self.runtime);
        let (tx, mut rx) =
            tokio::sync::mpsc::unbounded_channel::<Vec<(String, Option<RgbaIcon>)>>();
        runtime.spawn_blocking(move || {
            let mut batch_limit = 8usize;
            let mut batch = Vec::with_capacity(batch_limit);
            for (key, path, is_dir) in work {
                let icon = if key.starts_with(RECYCLE_BIN_ICON_PREFIX) {
                    // Windows stock icons: they have no path, the key carries the state.
                    recycle_bin_icon_rgba(key.ends_with(":full"))
                } else if key.starts_with("path:") {
                    extract_path_icon_rgba_sized(&path, is_dir, IconSize::Jumbo)
                } else {
                    extract_file_icon_rgba_sized(&path, is_dir, IconSize::Jumbo)
                };
                batch.push((key, icon));
                if batch.len() == batch_limit {
                    let filled = std::mem::replace(&mut batch, Vec::with_capacity(16));
                    if tx.send(filled).is_err() {
                        return;
                    }
                    batch_limit = 16;
                }
            }
            if !batch.is_empty() {
                let _ = tx.send(batch);
            }
        });

        cx.spawn(async move |this, cx| {
            while let Some(batch) = rx.recv().await {
                let updated = this
                    .update(cx, |explorer, cx| {
                        explorer.icons.insert_batch(batch);
                        cx.notify();
                    })
                    .is_ok();
                if !updated {
                    break;
                }
            }
        })
        .detach();
    }

    // ---- Async Folder Size Calculation (onyx-cache + onyx-fs) ----

    // ---- LED Dot-Matrix & Transfer Shimmer VSync Wake ----

    fn ensure_led_animation(&mut self, cx: &mut Context<Self>) {
        if self.is_activity_active() {
            cx.notify();
        }
    }
}

/// Creates the command channel a directory watcher consumes once it starts.
fn directory_watcher_channel() -> (
    mpsc::UnboundedSender<PathBuf>,
    mpsc::UnboundedReceiver<PathBuf>,
) {
    mpsc::unbounded_channel()
}

/// Starts the blocking watcher worker of `pane` on `cmd_rx`.
///
/// The channel is created during `OnyxExplorer::new` so the `initial_path`
/// queued for Frame 1 is watched as soon as the worker starts after Frame 1.
fn start_directory_watcher_worker(
    runtime: Arc<Runtime>,
    shutdown: CancellationToken,
    pane: PaneId,
    mut cmd_rx: mpsc::UnboundedReceiver<PathBuf>,
    cx: &mut Context<OnyxExplorer>,
) {
    let (event_tx, mut event_rx) = mpsc::unbounded_channel::<WatchEvent>();
    let handle = runtime.handle().clone();

    runtime.spawn_blocking(move || {
        let Ok(mut watcher) = DirectoryWatcher::new(event_tx) else {
            return;
        };

        loop {
            let next_path = handle.block_on(async {
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => None,
                    path = cmd_rx.recv() => path,
                }
            });
            let Some(mut latest) = next_path else {
                break;
            };
            // Coalesce rapid navigation requests so only the latest directory is watched.
            while let Ok(newer) = cmd_rx.try_recv() {
                latest = newer;
            }
            let _ = watcher.switch_path(&latest);
        }
    });

    cx.spawn(async move |this, cx| {
        while let Some(event) = event_rx.recv().await {
            let ok = this
                .update(cx, |explorer, cx| {
                    explorer.handle_watch_event(pane, &event.path, event.needs_rescan, cx);
                })
                .is_ok();
            if !ok {
                break;
            }
        }
    })
    .detach();
}

/// Registers a raw window mouse listener that hands an armed drag to the shell
/// as soon as the pointer leaves the window.
///
/// `Window::on_mouse_event` is not gated by hit testing, so it still sees the
/// out-of-bounds positions Windows reports while the left button is held; the
/// hit-tested `on_mouse_move` handlers of the panes do not.
fn external_drag_watcher(cx: &mut Context<OnyxExplorer>) -> impl IntoElement {
    let view = cx.weak_entity();
    canvas(
        |_, _, _| (),
        move |_, (), window, _cx| {
            let drag_view = view.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let pointer = (f32::from(event.position.x), f32::from(event.position.y));
                let _ = drag_view.update(cx, |explorer, cx| {
                    explorer.hand_drag_to_shell(pointer, window, cx)
                });
            });
            window.on_mouse_event(move |event: &FileDropEvent, phase, _window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let _ = view.update(cx, |explorer, cx| explorer.handle_file_drop(event, cx));
            });
        },
    )
}

/// Appends a line to `%APPDATA%\onyx\logs\drag-debug.log` when `ONYX_DEBUG_DRAG`
/// is set.
///
/// Handing a drag to the shell depends on platform behaviour no unit test can
/// reach (capture, out-of-bounds coordinates, OLE apartment), so the path stays
/// inspectable on a real window without logging in normal operation.
fn log_drag(message: impl AsRef<str>) {
    if std::env::var_os("ONYX_DEBUG_DRAG").is_none() {
        return;
    }
    let Some(dir) = dirs::data_dir().map(|dir| dir.join("onyx").join("logs")) else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("drag-debug.log"))
    else {
        return;
    };
    use std::io::Write as _;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0);
    let _ = writeln!(file, "{stamp} {}", message.as_ref());
}

pub(super) fn parent_path_for(path: &Path) -> Option<PathBuf> {
    if let Some(rpath) = RemoteVirtualPath::parse(path) {
        rpath.parent()
    } else if let Some(vpath) = ArchiveVirtualPath::parse(path) {
        Some(vpath.parent())
    } else {
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
    }
}

/// Resolves the post-drag UI update (`(should_refresh_parent, status_message)`) after an
/// outbound Windows OLE `CF_HDROP` drag finishes.
///
/// In Windows shell `CF_HDROP` drag-and-drop, the drop target performs any filesystem move
/// itself. Many targets (browsers, Electron apps, input fields that reject or only read a
/// dropped file) return `DROPEFFECT_MOVE` without moving the file on disk. Therefore Onyx
/// must **never** delete or recycle the source file here; it only refreshes the source
/// directory when the target actually removed/moved the file on disk.
fn resolve_external_drag_outcome(
    result: Result<DragOutcome, String>,
    returned_inside: bool,
    source_still_exists: bool,
) -> (bool, String) {
    let effective = if returned_inside {
        Ok(DragOutcome::Cancelled)
    } else {
        result
    };
    match effective {
        Ok(DragOutcome::Moved) => {
            if source_still_exists {
                (true, "External drag finished.".to_string())
            } else {
                (true, "Dragged selection moved.".to_string())
            }
        }
        Ok(DragOutcome::Copied) => (
            !source_still_exists,
            "Dragged selection copied.".to_string(),
        ),
        Ok(DragOutcome::Cancelled) => {
            // Windows Explorer uses an "Optimized Move" for `CF_HDROP`, moving the file
            // itself and returning `DROPEFFECT_NONE`. Refresh when the file is gone.
            if !returned_inside && !source_still_exists {
                (true, "Dragged selection moved.".to_string())
            } else {
                (false, "External drag cancelled.".to_string())
            }
        }
        Err(message) => (false, format!("External drag failed: {message}")),
    }
}

struct SessionLayoutSnapshot {
    dual_pane: bool,
    secondary_path: PathBuf,
    sidebar_visible: bool,
    sidebar_width: f32,
    preview_width: Option<f32>,
    preview_side: PreviewSide,
    pane_split_ratio: f32,
    split_orientation: SplitOrientation,
    columns: ColumnConfig,
    folder_views: BTreeMap<String, FolderViewOverride>,
    collapsed_groups: Vec<String>,
    viewport_size: (f32, f32),
}

fn save_session_snapshot(store: &ConfigStore, gate: &Mutex<()>, snapshot: SessionLayoutSnapshot) {
    // Serialize read-modify-write so overlapping persists cannot overwrite a newer
    // layout snapshot with a stale one.
    let _guard = gate.lock();
    let mut session = store.load_session();
    session.dual_pane = snapshot.dual_pane;
    session.secondary_path = Some(snapshot.secondary_path);
    session.sidebar_visible = snapshot.sidebar_visible;
    session.sidebar_width = snapshot.sidebar_width;
    session.preview_width = snapshot.preview_width;
    session.preview_side = snapshot.preview_side;
    session.pane_split_ratio = snapshot.pane_split_ratio;
    session.split_orientation = snapshot.split_orientation;
    session.col_date_width = snapshot.columns.width_for(FileColumn::Modified);
    session.col_type_width = snapshot.columns.width_for(FileColumn::Kind);
    session.col_size_width = snapshot.columns.width_for(FileColumn::Size);
    session.columns = snapshot.columns;
    session.folder_views = snapshot.folder_views;
    session.collapsed_sidebar_groups = snapshot.collapsed_groups;
    let (viewport_w, viewport_h) = snapshot.viewport_size;
    if viewport_w > 1.0 && viewport_h > 1.0 {
        session.window_width = viewport_w.round() as u32;
        session.window_height = viewport_h.round() as u32;
    }
    session.sanitize();
    let _ = store.save_session(&session);
}

fn resolve_folder_view_from(
    folder_views: &BTreeMap<String, FolderViewOverride>,
    path: &Path,
    default_view_mode: ViewMode,
    default_grid_size: GridSize,
    default_columns: &ColumnConfig,
) -> (ViewMode, GridSize, SortSpec, GroupByMode, ColumnConfig) {
    let key = normalize_folder_key(path);
    if let Some(ov) = folder_views.get(&key) {
        (
            ov.view_mode.unwrap_or(default_view_mode),
            ov.grid_size.unwrap_or(default_grid_size),
            ov.sort.unwrap_or_default(),
            ov.group_by.unwrap_or(GroupByMode::None),
            ov.columns
                .clone()
                .unwrap_or_else(|| default_columns.clone()),
        )
    } else {
        (
            default_view_mode,
            default_grid_size,
            SortSpec::default(),
            GroupByMode::None,
            default_columns.clone(),
        )
    }
}

fn set_folder_view_in_map(
    folder_views: &mut BTreeMap<String, FolderViewOverride>,
    path: &Path,
    mut ov: FolderViewOverride,
) {
    let key = normalize_folder_key(path);
    if ov.is_empty() {
        folder_views.remove(&key);
        return;
    }
    ov.sanitize();
    if ov.last_used_secs == 0 {
        ov.last_used_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
    }
    folder_views.insert(key, ov);
    while folder_views.len() > onyx_config::MAX_FOLDER_VIEW_OVERRIDES {
        if let Some(oldest_key) = folder_views
            .iter()
            .min_by_key(|(_, entry)| entry.last_used_secs)
            .map(|(k, _)| k.clone())
        {
            folder_views.remove(&oldest_key);
        } else {
            break;
        }
    }
}

fn is_same_or_under_normalized(candidate: &str, prefix: &str) -> bool {
    if prefix.is_empty() {
        return false;
    }
    if candidate == prefix {
        return true;
    }
    if prefix.ends_with('\\') {
        candidate.starts_with(prefix)
    } else {
        candidate
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('\\'))
    }
}

fn bare_unc_server(path: &Path) -> Option<String> {
    let normalized = normalize_display_path(path);
    let trimmed = normalized.trim_end_matches(['\\', '/']);
    let rest = trimmed.strip_prefix(r"\\")?;
    if rest.is_empty() || rest.contains('\\') || rest.contains('/') {
        return None;
    }
    Some(format!(r"\\{rest}"))
}

fn remote_share_to_entry(share: RemoteShareInfo) -> FileEntry {
    FileEntry {
        path: PathBuf::from(&share.unc_path),
        name: share.name,
        extension: None,
        kind: FileKind::Directory,
        size: 0,
        modified: None,
        created: None,
        attributes: FileAttributes::default(),
        is_symlink: false,
        symlink_target: None,
        type_label: share
            .comment
            .filter(|c| !c.trim().is_empty())
            .unwrap_or_else(|| "Network Share".to_string()),
    }
}

fn resolve_cached_sidebar_icon<F>(
    key: String,
    disk: &mut SidebarIconStore,
    dirty: &mut bool,
    extract: F,
) -> (String, Option<RgbaIcon>)
where
    F: FnOnce() -> Option<RgbaIcon>,
{
    if let Some(cached) = disk.get(&key) {
        return (
            key,
            Some(RgbaIcon {
                width: cached.width,
                height: cached.height,
                pixels: cached.pixels.clone(),
            }),
        );
    }
    let icon = extract();
    if let Some(ref rgba) = icon
        && disk.put(
            key.clone(),
            RgbaImageData::new(rgba.width, rgba.height, rgba.pixels.clone()),
        )
    {
        *dirty = true;
    }
    (key, icon)
}

fn extract_window_hwnd(window: &Window) -> Option<isize> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
        _ => None,
    }
}

/// Turns a viewport point into the window handle plus client-area point Windows
/// snapshots into the drag image of an external drag.
fn drag_image_source(window: &Window, point: (f32, f32)) -> Option<DragImageSource> {
    let hwnd = extract_window_hwnd(window)?;
    Some(DragImageSource::new(
        hwnd,
        point.0.round() as i32,
        point.1.round() as i32,
    ))
}

pub(crate) fn same_path(first: &Path, second: &Path) -> bool {
    let normalize = |path: &Path| {
        normalize_display_path(path)
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    };
    first == second || normalize(first) == normalize(second)
}

/// Formats a concise status-bar notification for a volume arrival or removal.
fn drive_change_status_message(event: &DriveChangeEvent) -> String {
    let verb = match event.kind {
        DriveChangeKind::Arrived => "connected",
        DriveChangeKind::Removed => "removed",
    };
    match event.drive_letters.as_slice() {
        [] => format!("Drive {verb}"),
        [letter] => format!("Drive {}: {verb}", letter.to_ascii_uppercase()),
        letters => {
            let list = letters
                .iter()
                .map(|letter| format!("{}:", letter.to_ascii_uppercase()))
                .collect::<Vec<_>>()
                .join(", ");
            format!("Drives {list} {verb}")
        }
    }
}

/// Returns `true` when `path` resides on any of the drive roots in `letters` (`<L>:\`).
fn path_is_on_drive_letters(path: &Path, letters: &[char]) -> bool {
    if letters.is_empty() {
        return false;
    }
    let normalized = normalize_display_path(path);
    let bytes = normalized.as_bytes();
    if bytes.len() >= 2
        && bytes[1] == b':'
        && (bytes.len() == 2 || matches!(bytes[2], b'\\' | b'/'))
    {
        let drive = char::from(bytes[0]).to_ascii_uppercase();
        letters
            .iter()
            .any(|&letter| letter.to_ascii_uppercase() == drive)
    } else {
        false
    }
}

/// Builds the list row for one Recycle Bin item.
///
/// The row keeps the item's Shell path as its identity — unique per item and usable
/// as the icon cache key — reports the deletion time in the date column, and shows
/// the folder the item is restored to in the type column.
fn recycle_bin_row(item: &RecycleBinItem) -> FileEntry {
    let extension = Path::new(&item.name)
        .extension()
        .map(|ext| ext.to_string_lossy().into_owned())
        .filter(|ext| !ext.is_empty());
    FileEntry {
        path: item.shell_path.clone(),
        name: item.name.clone(),
        extension,
        kind: if item.is_dir {
            FileKind::Directory
        } else {
            FileKind::File
        },
        size: item.size,
        modified: item.deleted_at,
        created: None,
        attributes: FileAttributes::default(),
        is_symlink: false,
        symlink_target: None,
        type_label: item
            .original_path
            .as_deref()
            .and_then(Path::parent)
            .map_or_else(String::new, normalize_display_path),
    }
}

/// Filters `all_entries` by optional `extension_filter` and `needle`, overlays
/// cached folder sizes, and sorts the result for one pane.
fn build_view_entries(
    all_entries: &[FileEntry],
    sort_spec: SortSpec,
    needle: &str,
    folder_sizes: &FolderSizeCache,
    extension_filter: Option<&str>,
    flatten_root: Option<&Path>,
) -> Vec<FileEntry> {
    let ext_filter = extension_filter
        .map(str::trim)
        .map(|s| s.trim_start_matches('.'))
        .filter(|s| !s.is_empty());
    let matches_ext = |entry: &FileEntry| -> bool {
        let Some(ext) = ext_filter else {
            return true;
        };
        if ext == "__dir__" {
            entry.is_dir()
        } else {
            !entry.is_dir()
                && entry
                    .extension
                    .as_deref()
                    .is_some_and(|e| e.eq_ignore_ascii_case(ext))
        }
    };

    let query = needle.trim();
    if query.is_empty() {
        let mut entries: Vec<FileEntry> = all_entries
            .iter()
            .filter(|entry| matches_ext(entry))
            .cloned()
            .collect();
        for entry in &mut entries {
            if entry.is_dir()
                && let Some(cached) = folder_sizes.get(&entry.path)
            {
                entry.size = cached.total_bytes;
            }
        }
        sort_entries(&mut entries, sort_spec);
        return entries;
    }

    let query_slash = query.replace('\\', "/");
    let flatten_root_norm = flatten_root.map(normalize_display_path);

    // Inline fuzzy filter: matches filename, type label, or relative flattened path
    // using `onyx_core::fuzzy_match`, ranking stronger hits first.
    let mut scored: Vec<(i64, FileEntry)> = all_entries
        .iter()
        .filter(|entry| matches_ext(entry))
        .filter_map(|entry| {
            let name_score = fuzzy_match(query, &entry.name).map(|m| m.score);
            let type_score = fuzzy_match(query, &entry.type_label).map(|m| m.score - 20);
            let rel_score = flatten_root.and_then(|root| {
                let rel_opt = entry
                    .path
                    .strip_prefix(root)
                    .ok()
                    .map(|p| p.to_string_lossy().into_owned())
                    .or_else(|| {
                        let root_norm = flatten_root_norm.as_deref()?;
                        let p_norm = normalize_display_path(&entry.path);
                        strip_prefix_ignore_ascii_case(&p_norm, root_norm)
                            .map(|rest| rest.trim_start_matches(['\\', '/']).to_string())
                    });
                let rel = rel_opt?;
                let rel_slash = rel.replace('\\', "/");
                fuzzy_match(&query_slash, &rel_slash)
                    .or_else(|| fuzzy_match(query, &rel))
                    .map(|m| m.score - 5)
            });
            let best = [name_score, type_score, rel_score]
                .into_iter()
                .flatten()
                .max()?;
            let mut cloned = entry.clone();
            if cloned.is_dir()
                && let Some(cached) = folder_sizes.get(&cloned.path)
            {
                cloned.size = cached.total_bytes;
            }
            Some((best, cloned))
        })
        .collect();

    scored.sort_by(|(score_a, entry_a), (score_b, entry_b)| {
        score_b
            .cmp(score_a)
            .then_with(|| natural_cmp(&entry_a.name, &entry_b.name))
    });
    scored.into_iter().map(|(_, entry)| entry).collect()
}

fn compute_size_ratio(known_bytes: Option<u64>, max_bytes: u64) -> f32 {
    match known_bytes {
        Some(bytes) if max_bytes > 0 && bytes > 0 => {
            ((bytes as f64) / (max_bytes as f64)).clamp(0.0, 1.0) as f32
        }
        _ => 0.0,
    }
}

/// Lists up to 8 subdirectories of `parent` whose names case-insensitively
/// start with `prefix`, sorted naturally. Runs on a blocking worker only.
fn list_address_suggestions(parent: &Path, prefix: &str) -> Vec<String> {
    let prefix = prefix.to_ascii_lowercase();
    let mut matches: Vec<(String, String)> = Vec::new();
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.to_ascii_lowercase().starts_with(&prefix) {
            continue;
        }
        let path = normalize_display_path(&entry.path());
        matches.push((name, path));
    }
    matches.sort_by(|first, second| natural_cmp(&first.0, &second.0));
    matches.truncate(8);
    matches.into_iter().map(|(_, path)| path).collect()
}

/// Resolves virtual folder entries inside `vpath.archive_path`, reusing `cached` when the
/// archive file's size and modification timestamp have not changed.
async fn load_archive_dir_async(
    vpath: ArchiveVirtualPath,
    cached: Option<(u64, u64, Vec<ArchiveEntry>)>,
    password: Option<String>,
    cancel: CancellationToken,
) -> OnyxResult<(
    Vec<FileEntry>,
    Option<(PathBuf, u64, u64, Vec<ArchiveEntry>)>,
)> {
    let meta = tokio::fs::metadata(&vpath.archive_path).await?;
    let len = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0u64, |d| d.as_secs());

    if let Some((cached_len, cached_mtime, cached_entries)) = cached
        && cached_len == len
        && cached_mtime == mtime
    {
        let projected =
            list_archive_folder_entries(&vpath.archive_path, &vpath.inner_path, &cached_entries);
        return Ok((projected, None));
    }

    let full_entries =
        list_archive_entries_with_password(vpath.archive_path.clone(), password, cancel).await?;
    let projected =
        list_archive_folder_entries(&vpath.archive_path, &vpath.inner_path, &full_entries);
    Ok((
        projected,
        Some((vpath.archive_path, len, mtime, full_entries)),
    ))
}

/// Whether the entry is a supported archive (`.zip`, `.tar.gz`, `.tgz`, `.7z`, `.rar`).
fn entry_is_archive(entry: &FileEntry) -> bool {
    !entry.is_dir() && is_supported_archive_path(&entry.path)
}

/// Computes `<dir>/<stem>.zip` for `sources`, appending ` (n)` until `exists`
/// reports the path as free.
#[cfg_attr(not(test), allow(dead_code))]
fn archive_destination(sources: &[PathBuf], dir: &Path, exists: impl Fn(&Path) -> bool) -> PathBuf {
    archive_destination_with_ext(sources, dir, "zip", exists)
}

/// Computes `<dir>/<stem>.<ext>` for `sources`, appending ` (n)` until `exists`
/// reports the path as free.
fn archive_destination_with_ext(
    sources: &[PathBuf],
    dir: &Path,
    ext: &str,
    exists: impl Fn(&Path) -> bool,
) -> PathBuf {
    let base = if sources.len() == 1 {
        let only = &sources[0];
        let stem = if only.is_dir() {
            only.file_name()
        } else {
            only.file_stem().or_else(|| only.file_name())
        };
        stem.and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("Archive")
            .to_string()
    } else {
        "Archive".to_string()
    };

    let clean_ext = ext.trim_start_matches('.');
    let first = dir.join(format!("{base}.{clean_ext}"));
    if !exists(&first) {
        return first;
    }
    for index in 2..=999 {
        let candidate = dir.join(format!("{base} ({index}).{clean_ext}"));
        if !exists(&candidate) {
            return candidate;
        }
    }
    first
}

/// Extraction folder used by "Extract to Folder": `<parent>/<stem>`.
fn extract_folder_for(archive_path: &Path) -> PathBuf {
    let parent = archive_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stem = archive_path
        .file_stem()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("Extracted");
    parent.join(stem)
}

fn add_parent(affected: &mut Vec<PathBuf>, path: &Path) {
    if let Some(parent) = path.parent()
        && !affected.iter().any(|existing| existing == parent)
    {
        affected.push(parent.to_path_buf());
    }
}

fn terminal_profile_from_config(value: &str) -> TerminalProfile {
    match value.trim().to_ascii_lowercase().as_str() {
        "pwsh" | "powershell" => TerminalProfile::PowerShell,
        "cmd" | "command-prompt" => TerminalProfile::Cmd,
        _ => TerminalProfile::WindowsTerminal,
    }
}

fn can_restore_recycle_item(item: &RecycleBinItem) -> bool {
    !item.shell_path.as_os_str().is_empty()
        && item
            .original_path
            .as_deref()
            .and_then(Path::parent)
            .is_some_and(|parent| !parent.as_os_str().is_empty())
}

fn empty_recycle_bin_prompt_message(item_count: usize) -> String {
    if item_count == 1 {
        "Permanently delete 1 item in the Recycle Bin? This cannot be undone.".to_string()
    } else {
        format!("Permanently delete {item_count} items in the Recycle Bin? This cannot be undone.")
    }
}

fn operation_message(title: &str, result: OnyxResult<Option<OperationReport>>) -> String {
    match result {
        Ok(None) => {
            if title == "Redo" {
                "Nothing to redo.".into()
            } else {
                "Nothing to undo.".into()
            }
        }
        Ok(Some(report)) if report.failed.is_empty() && report.skipped.is_empty() => {
            if report.succeeded.is_empty() {
                format!("{title} complete.")
            } else {
                format!("{title} complete · {} items", report.succeeded.len())
            }
        }
        Ok(Some(report)) => {
            let summary = format!(
                "{title} · {} completed, {} skipped, {} failed",
                report.succeeded.len(),
                report.skipped.len(),
                report.failed.len()
            );
            report.failed.first().map_or_else(
                || summary.clone(),
                |(path, error)| format!("{summary} · {}: {error}", path.display()),
            )
        }
        Err(OnyxError::Cancelled) => format!("{title} cancelled."),
        Err(error) => error.to_string(),
    }
}

/// Transfers a tab between the primary [`TabManager`] and the secondary [`TabState`]
/// while preserving `path`, `history`, `sort`, and `selected_paths`.
///
/// Mirrors `crates/onyx-app/src/state.rs::AppState::move_tab_to_other_pane`.
fn transfer_tab_between_panes(
    tabs: &mut TabManager,
    secondary_tab: &mut TabState,
    active_pane: &mut PaneId,
    primary_tab_index: Option<usize>,
) -> bool {
    let source_primary_index = match primary_tab_index {
        Some(idx) => Some(idx),
        None if *active_pane == PaneId::Primary => Some(tabs.active_index()),
        None => None,
    };

    if let Some(index) = source_primary_index {
        if index >= tabs.tabs().len() {
            return false;
        }
        if tabs.tabs().len() <= 1 {
            let Some(primary_tab) = tabs.active_tab_mut() else {
                return false;
            };
            let primary_id = primary_tab.id;
            std::mem::swap(primary_tab, secondary_tab);
            primary_tab.id = primary_id;
            *active_pane = PaneId::Secondary;
            return true;
        }

        let Some(moved) = tabs.tabs().get(index).cloned() else {
            return false;
        };
        if !tabs.close_tab(index) {
            return false;
        }
        *secondary_tab = moved;
        *active_pane = PaneId::Secondary;
        true
    } else {
        let moved = secondary_tab.clone();
        tabs.new_tab(moved.path.clone());
        if let Some(dst) = tabs.active_tab_mut() {
            let new_id = dst.id;
            *dst = moved;
            dst.id = new_id;
        }
        *active_pane = PaneId::Primary;
        true
    }
}

/// Moves `dragged` to `target`'s slot while keeping [`FileColumn::Name`] anchored at index 0.
fn reorder_columns_to_target(
    columns: &mut ColumnConfig,
    dragged: FileColumn,
    target: FileColumn,
) -> bool {
    if dragged == FileColumn::Name || target == FileColumn::Name || dragged == target {
        return false;
    }
    columns.sanitize();
    let Some(from_idx) = columns.columns.iter().position(|spec| spec.id == dragged) else {
        return false;
    };
    let Some(to_idx) = columns.columns.iter().position(|spec| spec.id == target) else {
        return false;
    };
    if from_idx == 0 || to_idx == 0 || from_idx == to_idx {
        return false;
    }
    let item = columns.columns.remove(from_idx);
    columns.columns.insert(to_idx, item);
    columns.sanitize();
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use onyx_core::{FileAttributes, FileKind};

    fn test_entry(name: &str, kind: FileKind, size: u64) -> FileEntry {
        FileEntry {
            path: PathBuf::from(format!("C:\\test\\{name}")),
            name: name.to_string(),
            extension: None,
            kind,
            size,
            modified: None,
            created: None,
            attributes: FileAttributes::default(),
            is_symlink: false,
            symlink_target: None,
            type_label: "File".to_string(),
        }
    }

    fn test_recycle_item(name: &str, is_dir: bool) -> RecycleBinItem {
        RecycleBinItem {
            name: name.to_string(),
            shell_path: PathBuf::from(format!(r"C:\$Recycle.Bin\S-1-5-21\$RABCDEF.{name}")),
            original_path: Some(PathBuf::from(format!(r"C:\Users\me\Desktop\{name}"))),
            size: 4096,
            deleted_at: Some(1_700_000_000),
            is_dir,
        }
    }

    #[test]
    fn entry_is_archive_supports_rar_and_standard_containers() {
        for name in ["a.zip", "b.tar.gz", "c.tgz", "d.7z", "e.rar", "F.RAR"] {
            assert!(
                entry_is_archive(&test_entry(name, FileKind::File, 10)),
                "expected {name} to be detected as archive"
            );
        }
        assert!(!entry_is_archive(&test_entry(
            "folder.rar",
            FileKind::Directory,
            0
        )));
        assert!(!entry_is_archive(&test_entry(
            "notes.txt",
            FileKind::File,
            10
        )));
    }

    #[test]
    fn recycle_bin_row_maps_the_shell_item() {
        let row = recycle_bin_row(&test_recycle_item("report.txt", false));
        assert_eq!(row.name, "report.txt");
        assert_eq!(row.extension.as_deref(), Some("txt"));
        assert_eq!(row.kind, FileKind::File);
        assert!(!row.is_dir());
        assert_eq!(row.size, 4096);
        // The date column shows when the item was deleted.
        assert_eq!(row.modified, Some(1_700_000_000));
        // The type column shows the folder the item is restored to.
        assert_eq!(row.type_label, r"C:\Users\me\Desktop");
        assert!(
            row.path.to_string_lossy().contains("$RABCDEF"),
            "the shell path identifies the item"
        );
    }

    #[test]
    fn recycle_bin_row_keeps_deleted_folders_folders() {
        let row = recycle_bin_row(&test_recycle_item("photos", true));
        assert_eq!(row.kind, FileKind::Directory);
        assert!(row.is_dir());
        assert_eq!(row.extension, None);
    }

    #[test]
    fn recycle_bin_row_survives_a_missing_original_location() {
        let mut item = test_recycle_item("report.txt", false);
        item.original_path = None;
        let row = recycle_bin_row(&item);
        assert_eq!(row.type_label, "");
        assert_eq!(row.name, "report.txt");
    }

    #[test]
    fn the_recycle_bin_namespace_path_routes_to_the_shell_listing() {
        let namespace = OnyxExplorer::recycle_bin_path();
        assert!(OnyxExplorer::is_recycle_bin_path(&namespace));
        assert!(OnyxExplorer::is_recycle_bin_path(&PathBuf::from(
            r"::{645ff040-5081-101b-9f08-00aa002f954e}"
        )));
        assert!(!OnyxExplorer::is_recycle_bin_path(Path::new(r"C:\Users")));
        assert!(!OnyxExplorer::is_recycle_bin_path(Path::new(
            r"C:\$Recycle.Bin"
        )));
    }

    #[test]
    fn archive_destination_renames_when_occupied() {
        let sources = vec![PathBuf::from("C:/data/photos")];
        let dir = Path::new("C:/data");
        assert_eq!(
            archive_destination(&sources, dir, |_| false),
            PathBuf::from("C:/data/photos.zip")
        );
        assert_eq!(
            archive_destination(&sources, dir, |candidate| {
                matches!(
                    candidate.file_name().and_then(|name| name.to_str()),
                    Some("photos.zip" | "photos (2).zip" | "photos (3).zip")
                )
            }),
            PathBuf::from("C:/data/photos (4).zip")
        );
        let taken = PathBuf::from("C:/data/photos.zip");
        assert_eq!(
            archive_destination(&sources, dir, move |candidate| candidate == taken),
            PathBuf::from("C:/data/photos (2).zip")
        );

        let many = vec![
            PathBuf::from("C:/data/a.txt"),
            PathBuf::from("C:/data/b.txt"),
        ];
        assert_eq!(
            archive_destination(&many, dir, |_| false),
            PathBuf::from("C:/data/Archive.zip")
        );
    }

    #[test]
    fn extract_folder_uses_archive_stem_next_to_the_file() {
        assert_eq!(
            extract_folder_for(Path::new("C:/data/photos.zip")),
            PathBuf::from("C:/data/photos")
        );
        assert_eq!(
            extract_folder_for(Path::new("photos.zip")),
            PathBuf::from("./photos")
        );
    }

    #[test]
    fn archive_detection_covers_supported_extensions() {
        let zip = test_entry("a.zip", FileKind::File, 1);
        let tar = test_entry("b.tar.gz", FileKind::File, 1);
        let seven_z = test_entry("c.7z", FileKind::File, 1);
        let txt = test_entry("d.txt", FileKind::File, 1);
        let dir = test_entry("e.zip", FileKind::Directory, 1);
        assert!(entry_is_archive(&zip));
        assert!(entry_is_archive(&tar));
        assert!(entry_is_archive(&seven_z));
        assert!(!entry_is_archive(&txt));
        assert!(!entry_is_archive(&dir));
        assert_eq!(
            extract_folder_for(Path::new("C:/data/archive.7z")),
            PathBuf::from("C:/data/archive")
        );
    }

    #[test]
    fn view_entries_filter_and_overlay_cached_folder_sizes() {
        let sizes = FolderSizeCache::default();
        sizes.put(
            PathBuf::from("C:\\test\\dir"),
            CachedFolderSize::new(4096, 3, false),
        );
        let all_entries = vec![
            test_entry("dir", FileKind::Directory, 0),
            test_entry("report.txt", FileKind::File, 128),
        ];

        let filtered =
            build_view_entries(&all_entries, SortSpec::default(), "rep", &sizes, None, None);
        assert_eq!(filtered.len(), 1);
        assert_eq!(
            filtered.first().map(|entry| entry.name.as_str()),
            Some("report.txt")
        );

        let full = build_view_entries(&all_entries, SortSpec::default(), "", &sizes, None, None);
        assert_eq!(full.len(), 2);
        assert_eq!(
            full.iter()
                .find(|entry| entry.name == "dir")
                .map(|e| e.size),
            Some(4096)
        );
        assert_eq!(
            full.iter()
                .find(|entry| entry.name == "report.txt")
                .map(|e| e.size),
            Some(128)
        );
    }

    #[test]
    fn build_view_entries_filters_extensions_and_matches_flattened_relative_paths() {
        let sizes = FolderSizeCache::default();
        let root = PathBuf::from(r"C:\repo");
        let mut rs_entry = test_entry("explorer.rs", FileKind::File, 256);
        rs_entry.path = root.join(r"src\explorer.rs");
        rs_entry.extension = Some("rs".to_string());
        let mut md_entry = test_entry("README.md", FileKind::File, 64);
        md_entry.path = root.join(r"docs\README.md");
        md_entry.extension = Some("md".to_string());
        let dir_entry = test_entry("src", FileKind::Directory, 0);

        let all = vec![rs_entry, md_entry, dir_entry];
        let ext_only = build_view_entries(
            &all,
            SortSpec::default(),
            "",
            &sizes,
            Some("RS"),
            Some(&root),
        );
        assert_eq!(ext_only.len(), 1);
        assert_eq!(ext_only[0].name, "explorer.rs");

        let dirs_only = build_view_entries(
            &all,
            SortSpec::default(),
            "",
            &sizes,
            Some("__dir__"),
            Some(&root),
        );
        assert_eq!(dirs_only.len(), 1);
        assert_eq!(dirs_only[0].kind, FileKind::Directory);

        let rel_hit = build_view_entries(
            &all,
            SortSpec::default(),
            "src/exp",
            &sizes,
            None,
            Some(&root),
        );
        assert_eq!(rel_hit.len(), 1);
        assert_eq!(rel_hit[0].name, "explorer.rs");
    }

    #[test]
    fn size_ratio_bounds_match_slint_ui() {
        assert_eq!(compute_size_ratio(None, 1000), 0.0);
        assert_eq!(compute_size_ratio(Some(0), 1000), 0.0);
        assert_eq!(compute_size_ratio(Some(500), 0), 0.0);
        assert!((compute_size_ratio(Some(250), 1000) - 0.25).abs() < 1e-6);
        assert!((compute_size_ratio(Some(2000), 1000) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn grid_columns_respect_minimum_width() {
        assert_eq!(file_pane::compute_grid_columns(100.0), 1);
        assert_eq!(file_pane::compute_grid_columns(444.0), 3);
    }

    #[test]
    fn terminal_profile_mapping_covers_config_values() {
        assert_eq!(
            terminal_profile_from_config("wt"),
            TerminalProfile::WindowsTerminal
        );
        assert_eq!(
            terminal_profile_from_config("pwsh"),
            TerminalProfile::PowerShell
        );
        assert_eq!(terminal_profile_from_config("cmd"), TerminalProfile::Cmd);
        assert_eq!(
            terminal_profile_from_config("unknown"),
            TerminalProfile::WindowsTerminal
        );
    }

    #[test]
    fn operation_message_formats_outcomes() {
        assert_eq!(operation_message("Undo", Ok(None)), "Nothing to undo.");
        assert_eq!(operation_message("Redo", Ok(None)), "Nothing to redo.");
        assert_eq!(
            operation_message("Copy", Err(OnyxError::Cancelled)),
            "Copy cancelled."
        );
        let mut report = OperationReport::default();
        report.succeeded.push(PathBuf::from("a.txt"));
        assert_eq!(
            operation_message("Copy", Ok(Some(report))),
            "Copy complete · 1 items"
        );
        assert_eq!(
            operation_message("Empty Recycle Bin", Ok(Some(OperationReport::default()))),
            "Empty Recycle Bin complete."
        );
    }

    #[test]
    fn recycle_bin_restore_and_empty_state_helpers() {
        let valid = test_recycle_item("report.txt", false);
        assert!(can_restore_recycle_item(&valid));

        let mut missing_origin = valid.clone();
        missing_origin.original_path = None;
        assert!(!can_restore_recycle_item(&missing_origin));

        let mut empty_shell = valid;
        empty_shell.shell_path = PathBuf::new();
        assert!(!can_restore_recycle_item(&empty_shell));

        assert!(PromptKind::EmptyRecycleBin.is_danger());
        assert!(PromptKind::PermanentDelete(vec![PathBuf::from("a.txt")]).is_danger());
        assert!(!PromptKind::NewFolder(PathBuf::from("C:\\Temp")).is_danger());
        assert!(!PromptKind::Rename(PathBuf::from("C:\\Temp\\a.txt")).is_danger());

        assert!(FileOperation::EmptyRecycleBin.is_recycle_bin_operation());
        assert!(FileOperation::RestoreRecycleItems(Vec::new()).is_recycle_bin_operation());
        assert!(!FileOperation::Undo.is_recycle_bin_operation());

        assert_eq!(
            empty_recycle_bin_prompt_message(1),
            "Permanently delete 1 item in the Recycle Bin? This cannot be undone."
        );
        assert_eq!(
            empty_recycle_bin_prompt_message(4),
            "Permanently delete 4 items in the Recycle Bin? This cannot be undone."
        );
    }

    #[test]
    fn transfer_primary_tab_to_secondary_preserves_state() {
        let mut tabs = TabManager::new(PathBuf::from(r"C:\Alpha"));
        tabs.new_tab(PathBuf::from(r"C:\Beta"));
        if let Some(tab) = tabs.active_tab_mut() {
            tab.navigate(PathBuf::from(r"C:\Beta\Sub"), true);
            tab.sort = SortSpec {
                column: SortColumn::Size,
                direction: SortDirection::Descending,
                folders_first: true,
            };
            tab.selected_paths = vec![PathBuf::from(r"C:\Beta\Sub\notes.txt")];
        }
        let mut secondary = TabState::new(0, PathBuf::from(r"C:\Secondary"));
        let mut active_pane = PaneId::Primary;

        assert!(transfer_tab_between_panes(
            &mut tabs,
            &mut secondary,
            &mut active_pane,
            None,
        ));
        assert_eq!(active_pane, PaneId::Secondary);
        assert_eq!(tabs.tabs().len(), 1);
        assert_eq!(
            tabs.active_tab().map(|t| t.path.as_path()),
            Some(Path::new(r"C:\Alpha"))
        );
        assert_eq!(secondary.path, PathBuf::from(r"C:\Beta\Sub"));
        assert!(secondary.history.can_go_back());
        assert_eq!(
            secondary.sort,
            SortSpec {
                column: SortColumn::Size,
                direction: SortDirection::Descending,
                folders_first: true,
            }
        );
        assert_eq!(
            secondary.selected_paths,
            vec![PathBuf::from(r"C:\Beta\Sub\notes.txt")]
        );
    }

    #[test]
    fn transfer_sole_primary_tab_swaps_with_secondary_and_preserves_both() {
        let mut tabs = TabManager::new(PathBuf::from(r"C:\Primary"));
        let primary_id = tabs.active_tab().map(|t| t.id).unwrap_or(0);
        if let Some(tab) = tabs.active_tab_mut() {
            tab.navigate(PathBuf::from(r"C:\Primary\Deep"), true);
            tab.sort = SortSpec {
                column: SortColumn::Modified,
                direction: SortDirection::Descending,
                folders_first: true,
            };
            tab.selected_paths = vec![PathBuf::from(r"C:\Primary\Deep\a.txt")];
        }
        let mut secondary = TabState::new(0, PathBuf::from(r"C:\Secondary"));
        secondary.navigate(PathBuf::from(r"C:\Secondary\Child"), true);
        secondary.sort = SortSpec {
            column: SortColumn::Kind,
            direction: SortDirection::Ascending,
            folders_first: true,
        };
        secondary.selected_paths = vec![PathBuf::from(r"C:\Secondary\Child\b.txt")];

        let mut active_pane = PaneId::Primary;
        assert!(transfer_tab_between_panes(
            &mut tabs,
            &mut secondary,
            &mut active_pane,
            None,
        ));

        assert_eq!(active_pane, PaneId::Secondary);
        assert_eq!(tabs.tabs().len(), 1);
        let Some(new_primary) = tabs.active_tab() else {
            panic!("primary tab remains");
        };
        assert_eq!(new_primary.id, primary_id);
        assert_eq!(new_primary.path, PathBuf::from(r"C:\Secondary\Child"));
        assert!(new_primary.history.can_go_back());
        assert_eq!(new_primary.sort.column, SortColumn::Kind);
        assert_eq!(
            new_primary.selected_paths,
            vec![PathBuf::from(r"C:\Secondary\Child\b.txt")]
        );

        assert_eq!(secondary.path, PathBuf::from(r"C:\Primary\Deep"));
        assert!(secondary.history.can_go_back());
        assert_eq!(secondary.sort.column, SortColumn::Modified);
        assert_eq!(
            secondary.selected_paths,
            vec![PathBuf::from(r"C:\Primary\Deep\a.txt")]
        );
    }

    #[test]
    fn transfer_secondary_tab_to_primary_opens_new_active_tab_with_state() {
        let mut tabs = TabManager::new(PathBuf::from(r"C:\Primary"));
        let mut secondary = TabState::new(0, PathBuf::from(r"C:\Secondary"));
        secondary.navigate(PathBuf::from(r"C:\Secondary\Logs"), true);
        secondary.sort = SortSpec {
            column: SortColumn::Size,
            direction: SortDirection::Descending,
            folders_first: true,
        };
        secondary.selected_paths = vec![PathBuf::from(r"C:\Secondary\Logs\app.log")];

        let mut active_pane = PaneId::Secondary;
        assert!(transfer_tab_between_panes(
            &mut tabs,
            &mut secondary,
            &mut active_pane,
            None,
        ));

        assert_eq!(active_pane, PaneId::Primary);
        assert_eq!(tabs.tabs().len(), 2);
        let Some(moved) = tabs.active_tab() else {
            panic!("new active tab exists");
        };
        assert_ne!(moved.id, 0);
        assert_eq!(moved.path, PathBuf::from(r"C:\Secondary\Logs"));
        assert!(moved.history.can_go_back());
        assert_eq!(
            moved.sort,
            SortSpec {
                column: SortColumn::Size,
                direction: SortDirection::Descending,
                folders_first: true,
            }
        );
        assert_eq!(
            moved.selected_paths,
            vec![PathBuf::from(r"C:\Secondary\Logs\app.log")]
        );

        // Out-of-bounds index is a safe no-op.
        assert!(!transfer_tab_between_panes(
            &mut tabs,
            &mut secondary,
            &mut active_pane,
            Some(99),
        ));
    }

    #[test]
    fn type_ahead_matches_prefix_cycles_and_handles_unicode() {
        let make_dir = |name: &str| FileEntry {
            path: PathBuf::from(format!(r"C:\Test\{name}")),
            name: name.to_string(),
            extension: None,
            kind: FileKind::Directory,
            size: 0,
            modified: None,
            created: None,
            attributes: FileAttributes::default(),
            is_symlink: false,
            symlink_target: None,
            type_label: "Folder".to_string(),
        };
        let entries = vec![
            make_dir("Assets"),
            make_dir("Desktop"),
            make_dir("Documents"),
            make_dir("Downloads"),
            make_dir("Übungen"),
        ];

        // Fresh single-letter press jumps to the first matching folder.
        assert_eq!(find_type_ahead_match(&entries, "d", None, false), Some(1));
        // Repeated single-letter press cycles through Desktop -> Documents -> Downloads -> Desktop.
        assert_eq!(find_type_ahead_match(&entries, "d", Some(1), true), Some(2));
        assert_eq!(find_type_ahead_match(&entries, "d", Some(2), true), Some(3));
        assert_eq!(find_type_ahead_match(&entries, "d", Some(3), true), Some(1));
        // Multi-character prefix narrows directly to Downloads.
        assert_eq!(
            find_type_ahead_match(&entries, "dow", Some(1), false),
            Some(3)
        );
        // Case-insensitive Unicode (German umlaut).
        assert_eq!(
            find_type_ahead_match(&entries, "ü", Some(0), false),
            Some(4)
        );
        // Non-matching prefix returns None.
        assert_eq!(find_type_ahead_match(&entries, "z", Some(0), false), None);
    }

    #[test]
    fn resolve_cached_sidebar_icon_skips_shell_extraction_on_hit() -> OnyxResult<()> {
        let tmp = tempfile::TempDir::new()?;
        let cache_path = tmp.path().join("sidebar_icons.bin");
        let mut store = SidebarIconStore::empty(&cache_path);
        let mut dirty = false;

        let expected = RgbaIcon {
            width: 2,
            height: 2,
            pixels: vec![0xAA; 16],
        };
        let mut extract_calls = 0usize;
        let (k1, i1) =
            resolve_cached_sidebar_icon("path:C:\\".to_string(), &mut store, &mut dirty, || {
                extract_calls += 1;
                Some(expected.clone())
            });
        assert_eq!(k1, "path:C:\\");
        assert_eq!(i1.as_ref(), Some(&expected));
        assert_eq!(extract_calls, 1);
        assert!(dirty);

        store.save()?;
        let mut reloaded = SidebarIconStore::load(&cache_path);
        let mut reloaded_dirty = false;
        let (k2, i2) = resolve_cached_sidebar_icon(
            "path:C:\\".to_string(),
            &mut reloaded,
            &mut reloaded_dirty,
            || {
                extract_calls += 1;
                None
            },
        );
        assert_eq!(k2, "path:C:\\");
        assert_eq!(i2.as_ref(), Some(&expected));
        assert_eq!(extract_calls, 1, "cache hit must bypass Shell extraction");
        assert!(!reloaded_dirty);
        Ok(())
    }

    #[test]
    fn preflight_enumeration_populates_entries_and_skips_recycle_bin() -> OnyxResult<()> {
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()?,
        );
        let cfg = AppConfig::default();

        assert!(
            start_preflight_enumeration(&rt, &OnyxExplorer::recycle_bin_path(), &cfg).is_none()
        );
        assert!(
            start_preflight_enumeration(&rt, Path::new("shell:RecycleBinFolder"), &cfg).is_none()
        );

        let tmp = tempfile::TempDir::new()?;
        std::fs::write(tmp.path().join("hello.txt"), b"hi")?;
        let Some(preflight) = start_preflight_enumeration(&rt, tmp.path(), &cfg) else {
            panic!("preflight should start for a normal directory");
        };
        let Ok(entries_res) = rt.block_on(preflight.rx) else {
            panic!("preflight channel closed unexpectedly");
        };
        let entries = entries_res?;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "hello.txt");
        Ok(())
    }

    #[test]
    fn folder_view_resolution_falls_back_and_cleans_empty_overrides() {
        let mut map = BTreeMap::new();
        let folder = Path::new(r"C:\Users\Demo\Pictures");
        let default_cols = ColumnConfig::default();

        let (vm, gs, sort, grp, cols) = resolve_folder_view_from(
            &map,
            folder,
            ViewMode::Details,
            GridSize::Medium,
            &default_cols,
        );
        assert_eq!(vm, ViewMode::Details);
        assert_eq!(gs, GridSize::Medium);
        assert_eq!(sort, SortSpec::default());
        assert_eq!(grp, GroupByMode::None);
        assert_eq!(cols, default_cols);

        let custom_sort = SortSpec {
            column: SortColumn::Modified,
            direction: SortDirection::Descending,
            folders_first: true,
        };
        set_folder_view_in_map(
            &mut map,
            folder,
            FolderViewOverride {
                view_mode: Some(ViewMode::Grid),
                grid_size: Some(GridSize::Large),
                sort: Some(custom_sort),
                group_by: None,
                columns: None,
                last_used_secs: 42,
            },
        );

        let (vm2, gs2, sort2, grp2, _) = resolve_folder_view_from(
            &map,
            Path::new(r"\\?\C:\users\demo\pictures\"),
            ViewMode::Details,
            GridSize::Medium,
            &default_cols,
        );
        assert_eq!(vm2, ViewMode::Grid);
        assert_eq!(gs2, GridSize::Large);
        assert_eq!(sort2, custom_sort);
        assert_eq!(grp2, GroupByMode::None);

        // An empty override deletes the map entry cleanly.
        set_folder_view_in_map(&mut map, folder, FolderViewOverride::default());
        assert!(map.is_empty());
    }

    #[test]
    fn bare_unc_server_detection_handles_only_server_roots() {
        assert_eq!(
            bare_unc_server(Path::new(r"\\nas-box")),
            Some(r"\\nas-box".to_string())
        );
        assert_eq!(
            bare_unc_server(Path::new(r"\\nas-box\")),
            Some(r"\\nas-box".to_string())
        );
        assert_eq!(bare_unc_server(Path::new(r"\\nas-box\media")), None);
        assert_eq!(bare_unc_server(Path::new(r"C:\Users")), None);
    }

    #[test]
    fn normalized_prefix_check_enforces_path_boundaries() {
        assert!(is_same_or_under_normalized(
            r"\\server\share",
            r"\\server\share"
        ));
        assert!(is_same_or_under_normalized(
            r"\\server\share\docs",
            r"\\server\share"
        ));
        assert!(!is_same_or_under_normalized(
            r"\\server\share2\docs",
            r"\\server\share"
        ));
        assert!(is_same_or_under_normalized(r"z:\projects", r"z:\"));
        assert!(!is_same_or_under_normalized(r"c:\projects", r"z:\"));
    }

    #[test]
    fn external_drag_moved_with_surviving_source_never_deletes_and_refreshes() {
        // Browsers / Electron / rejecting drop targets frequently report DROPEFFECT_MOVE
        // even when they rejected or only read the file. The source must remain untouched.
        let (refresh, msg) = resolve_external_drag_outcome(Ok(DragOutcome::Moved), false, true);
        assert!(refresh);
        assert_eq!(msg, "External drag finished.");

        // Real filesystem move by the target removes the source on disk.
        let (refresh, msg) = resolve_external_drag_outcome(Ok(DragOutcome::Moved), false, false);
        assert!(refresh);
        assert_eq!(msg, "Dragged selection moved.");
    }

    #[test]
    fn external_drag_cancelled_handles_normal_cancel_and_explorer_optimized_move() {
        // Normal cancellation or drop back inside Onyx: file still exists, no refresh needed.
        assert_eq!(
            resolve_external_drag_outcome(Ok(DragOutcome::Cancelled), false, true),
            (false, "External drag cancelled.".to_string())
        );
        assert_eq!(
            resolve_external_drag_outcome(Ok(DragOutcome::Moved), true, true),
            (false, "External drag cancelled.".to_string())
        );
        // Explorer Optimized Move: target moved the file and returned DROPEFFECT_NONE.
        assert_eq!(
            resolve_external_drag_outcome(Ok(DragOutcome::Cancelled), false, false),
            (true, "Dragged selection moved.".to_string())
        );
    }

    #[test]
    fn column_drag_reorder_keeps_name_anchored_and_moves_columns_both_ways() {
        let mut cfg = ColumnConfig::default();
        assert!(!reorder_columns_to_target(
            &mut cfg,
            FileColumn::Name,
            FileColumn::Size
        ));
        assert!(!reorder_columns_to_target(
            &mut cfg,
            FileColumn::Size,
            FileColumn::Name
        ));
        assert!(reorder_columns_to_target(
            &mut cfg,
            FileColumn::Size,
            FileColumn::Modified
        ));
        let order: Vec<FileColumn> = cfg.columns.iter().map(|c| c.id).collect();
        assert_eq!(
            order,
            vec![
                FileColumn::Name,
                FileColumn::Size,
                FileColumn::Modified,
                FileColumn::Kind
            ]
        );
        assert!(reorder_columns_to_target(
            &mut cfg,
            FileColumn::Size,
            FileColumn::Kind
        ));
        let order_after: Vec<FileColumn> = cfg.columns.iter().map(|c| c.id).collect();
        assert_eq!(
            order_after,
            vec![
                FileColumn::Name,
                FileColumn::Modified,
                FileColumn::Kind,
                FileColumn::Size
            ]
        );
    }

    #[test]
    fn archive_destination_supports_7z_and_zip() {
        let sources = vec![PathBuf::from("C:/data/docs")];
        let dir = Path::new("C:/data");
        assert_eq!(
            archive_destination_with_ext(&sources, dir, "7z", |_| false),
            PathBuf::from("C:/data/docs.7z")
        );
        let taken = PathBuf::from("C:/data/docs.7z");
        assert_eq!(
            archive_destination_with_ext(&sources, dir, "7z", move |p| p == taken),
            PathBuf::from("C:/data/docs (2).7z")
        );
    }

    #[allow(clippy::expect_used)]
    #[test]
    fn remote_profile_virtual_path_and_connection_key_match() {
        let profile = onyx_config::RemoteConnectionProfile {
            name: "Prod SFTP".to_string(),
            protocol: "sftp".to_string(),
            host: "Files.Example.com".to_string(),
            port: 2222,
            username: "deploy".to_string(),
            initial_path: "/var/www".to_string(),
            key_path: Some(r"C:\keys\id_ed25519".to_string()),
        };
        let vpath = profile.to_virtual_path().expect("valid remote profile");
        assert_eq!(vpath.protocol, onyx_core::RemoteProtocol::Sftp);
        assert_eq!(
            vpath.to_uri_string(),
            "sftp://deploy@Files.Example.com:2222/var/www"
        );
        let root = RemoteVirtualPath::new(
            onyx_core::RemoteProtocol::Sftp,
            Some("deploy".to_string()),
            "files.example.com",
            Some(2222),
            "/",
        )
        .expect("valid remote root");
        assert_eq!(vpath.connection_key(), root.connection_key());
        assert_eq!(
            vpath.parent().expect("parent"),
            PathBuf::from("sftp://deploy@Files.Example.com:2222/var")
        );
    }

    #[allow(clippy::expect_used)]
    #[test]
    fn remote_upload_and_download_filter_for_failed_keeps_only_failed_items() {
        let creds = onyx_fs::RemoteCredentials {
            username: Some("deploy".to_string()),
            password: None,
            key_path: None,
        };
        let remote_dir = RemoteVirtualPath::new(
            onyx_core::RemoteProtocol::Sftp,
            Some("deploy".to_string()),
            "example.com",
            None,
            "/var/www",
        )
        .expect("valid remote dir");

        let upload = operations::FileOperation::RemoteUpload {
            sources: vec![
                PathBuf::from(r"C:\proj\a.txt"),
                PathBuf::from(r"C:\proj\b.txt"),
                PathBuf::from(r"C:\proj\c.txt"),
            ],
            dest_dir: remote_dir.clone(),
            creds: creds.clone(),
        };
        let filtered_upload = upload
            .clone_retry_template()
            .expect("retryable upload")
            .filter_for_failed(&[PathBuf::from(r"C:\proj\b.txt")])
            .expect("matching failed upload item");
        match filtered_upload {
            operations::FileOperation::RemoteUpload { sources, .. } => {
                assert_eq!(sources, vec![PathBuf::from(r"C:\proj\b.txt")]);
            }
            _ => panic!("expected RemoteUpload"),
        }
        assert!(
            upload
                .filter_for_failed(&[PathBuf::from(r"C:\proj\missing.txt")])
                .is_none()
        );

        let remote_a = remote_dir.join("a.txt");
        let remote_b = remote_dir.join("b.txt");
        let download = operations::FileOperation::RemoteDownload {
            sources: vec![(remote_a, false), (remote_b.clone(), false)],
            creds,
            dest_dir: PathBuf::from(r"C:\proj\downloads"),
        };
        let filtered_download = download
            .clone_retry_template()
            .expect("retryable download")
            .filter_for_failed(&[remote_b.to_path_buf()])
            .expect("matching failed download item");
        match filtered_download {
            operations::FileOperation::RemoteDownload { sources, .. } => {
                assert_eq!(sources, vec![(remote_b, false)]);
            }
            _ => panic!("expected RemoteDownload"),
        }
        assert!(
            download
                .filter_for_failed(&[remote_dir.join("other.txt").to_path_buf()])
                .is_none()
        );
    }

    #[allow(clippy::expect_used)]
    #[test]
    fn remote_transfer_route_summary_formats_source_and_destination() {
        let creds = onyx_fs::RemoteCredentials {
            username: Some("deploy".to_string()),
            password: None,
            key_path: None,
        };
        let remote_dir = RemoteVirtualPath::new(
            onyx_core::RemoteProtocol::Sftp,
            Some("deploy".to_string()),
            "example.com",
            None,
            "/var/www",
        )
        .expect("valid remote dir");

        let upload = operations::FileOperation::RemoteUpload {
            sources: vec![PathBuf::from(r"C:\proj\index.html")],
            dest_dir: remote_dir.clone(),
            creds: creds.clone(),
        };
        let (up_src, up_dst) = upload.transfer_route_summary();
        assert_eq!(up_src, "index.html");
        assert_eq!(up_dst, "sftp://example.com/var/www");

        let remote_file = remote_dir.join("archive.tar.gz");
        let download = operations::FileOperation::RemoteDownload {
            sources: vec![(remote_file, false)],
            creds,
            dest_dir: PathBuf::from(r"C:\proj\downloads"),
        };
        let (dl_src, dl_dst) = download.transfer_route_summary();
        assert_eq!(dl_src, "sftp://example.com/var/www/archive.tar.gz");
        assert_eq!(dl_dst, r"C:\proj\downloads");
    }

    #[allow(clippy::expect_used)]
    #[test]
    fn parent_path_for_handles_remote_root_archive_and_recycle_bin() {
        let remote_root = RemoteVirtualPath::new(
            onyx_core::RemoteProtocol::Sftp,
            None,
            "example.com",
            None,
            "/",
        )
        .expect("valid remote root");
        assert_eq!(parent_path_for(&remote_root.to_path_buf()), None);

        let remote_sub = RemoteVirtualPath::new(
            onyx_core::RemoteProtocol::Sftp,
            None,
            "example.com",
            None,
            "/var/www",
        )
        .expect("valid remote subdir");
        assert_eq!(
            parent_path_for(&remote_sub.to_path_buf()),
            Some(PathBuf::from("sftp://example.com/var"))
        );

        let arch_root = ArchiveVirtualPath::root(PathBuf::from(r"C:\Temp\demo.zip"));
        assert_eq!(
            parent_path_for(&arch_root.to_path_buf()),
            Some(PathBuf::from(r"C:\Temp"))
        );

        assert_eq!(parent_path_for(&OnyxExplorer::recycle_bin_path()), None);
        assert_eq!(parent_path_for(Path::new(r"C:\")), None);
        assert_eq!(
            parent_path_for(Path::new(r"C:\Users")),
            Some(PathBuf::from(r"C:\"))
        );
    }
}
