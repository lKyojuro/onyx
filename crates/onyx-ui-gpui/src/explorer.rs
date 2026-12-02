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
use crate::components::selection::{
    self, InlineRenameState, MarqueeState, PaneSelection, RectF32, filename_stem_range,
    marquee_hit_test_details, marquee_hit_test_grid,
};
use crate::components::settings_overlay;
use crate::components::smooth_scroll::{
    DETAILS_ROW_HEIGHT, SmoothScroll, content_height, keep_visible, wheel_pixels,
};
use crate::components::splitter::{self, ActiveSplitterDrag, SplitterKind};
use crate::components::{
    context_menu, file_pane, nav_bar, preview_pane, sidebar, status_bar, tab_bar, toolbar,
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
use gpui_kit::{
    AnyWindowHandle, App, AppContext, Bounds, ClipboardItem, Context, DispatchPhase, Entity,
    ExternalPaths, FileDropEvent, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, NavigationDirection,
    ParentElement, Pixels, Point, Render, RenderImage, Role, ScrollEvent, ScrollHandle,
    StatefulInteractiveElement, Styled, Subscription, TitlebarOptions, UniformListScrollHandle,
    Window, WindowBounds, WindowOptions, canvas,
    component::input::{InputEvent, InputState},
    div, point, px, size,
};
use onyx_cache::{
    CachedFolderSize, DirectoryCache, FolderSizeCache, FolderSizeStore, MetadataStore,
    RgbaImageData, SidebarIconStore, dir_mtime_secs,
};
use onyx_config::{
    AppConfig, ColumnConfig, ConfigStore, FileColumn, FolderSizeMode, FolderViewOverride, KeyChord,
    KeyMatch, PreviewSide, SessionState, is_modifier_key_name, normalize_folder_key,
};
use onyx_core::{
    DriveInfo, FavoriteItem, FileAttributes, FileEntry, FileKind, FileTag, GenerationId, GridSize,
    GroupByMode, KnownFolder, KnownFolderKind, NavHistory, OnyxError, OnyxResult, SortColumn,
    SortDirection, SortSpec, TabManager, TabState, ThemeMode, TreeRow, TreeState, TreeToggleAction,
    ViewMode, expand_env_vars, format_bytes, fuzzy_match, group_entries, natural_cmp,
    normalize_display_path, parent_row_index, sort_entries, split_autocomplete_prefix,
};
use onyx_fs::{
    DEFAULT_FLATTEN_MAX_DEPTH, DEFAULT_FLATTEN_MAX_ENTRIES, DEFAULT_MAX_FOLDER_SIZE_ENTRIES,
    DirectoryWatcher, EnumerationOptions, FolderSizeResult, FolderSizeScanOutput, FsEngine,
    GitDirStatus, GitFileStatus, WatchEvent, compute_folder_size_with_subtrees,
    query_git_dir_status,
};
use onyx_operations::{
    BatchRenameRule, CaseTransform, ConflictDecision, ConflictInfo, ConflictPolicy,
    ConflictResolution, FileOperationsEngine, OperationKind, OperationProgress, OperationReport,
    PermanentDeleteRequest, UndoAction, create_archive, extract_archive, is_supported_archive_path,
    list_archive_entries, preview_batch_rename,
};
use onyx_preview::{
    PreviewEngine, ThumbnailEngine, is_audio_extension, is_thumbnail_supported, is_video_extension,
};
use onyx_search::{IndexBackendMode, SearchIndex, SearchQuery, UnifiedSearchEngine};
use onyx_windows::{
    ConnectShareRequest, DragImageSource, DragOutcome, DriveChangeEvent, DriveChangeKind,
    IpcCommand, NetworkConnection, RecycleBinItem, RemoteShareInfo, RgbaIcon, SingleInstanceServer,
    TerminalProfile, TrayCommand, TrayIcon, VolumeHotplugWatcher, connect_network_share,
    disconnect_network_share, empty_recycle_bin, enumerate_drives, enumerate_known_folders,
    enumerate_network_connections, enumerate_recycle_bin, enumerate_server_shares,
    extract_drive_icon_rgba, extract_file_icon_rgba, extract_media_metadata,
    extract_path_icon_rgba, extract_shell_thumbnail_rgba, get_clipboard_files, hide_window,
    launch_terminal_with_profile, open_file, open_with_dialog, recycle_bin_icon_rgba,
    restore_recycle_bin_items, restore_window, set_clipboard_files, show_context_menu,
    show_properties_dialog, start_external_file_drag, start_single_instance_server,
    start_tray_icon, start_volume_hotplug_watcher, trim_process_working_set,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

const MAX_FOLDER_SIZE_CONCURRENCY: usize = 2;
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
    Rename(PathBuf),
    PermanentDelete(Vec<PathBuf>),
    EmptyRecycleBin,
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
    pub current_item: String,
    pub completed_items: usize,
    pub total_items: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub error: Option<String>,
    pub cancelling: bool,
    pub cancel: CancellationToken,
}

enum ClipboardCommand {
    Write(FileList),
    Read(oneshot::Sender<Option<FileList>>),
    Moved {
        original: Vec<PathBuf>,
        moved: Vec<PathBuf>,
    },
}

enum ClipboardUpdate {
    CanPaste(bool),
    Status(String),
}

#[derive(Default)]
struct ClipboardState {
    observed: Option<FileList>,
    fallback: Option<FileList>,
    consumed: Vec<PathBuf>,
}

impl ClipboardState {
    fn read(&mut self) -> Option<FileList> {
        let system = get_clipboard_files();
        if system.is_some() && system != self.observed {
            self.observed = system.clone();
            self.fallback = None;
            self.consumed.clear();
        } else if system.is_none() && self.fallback.is_none() {
            self.observed = None;
            self.consumed.clear();
        }
        let (mut paths, cut) = self.fallback.clone().or(system)?;
        if cut {
            paths.retain(|path| !self.consumed.iter().any(|moved| same_path(moved, path)));
        }
        (!paths.is_empty()).then_some((paths, cut))
    }

    fn write(&mut self, files: FileList) -> Option<String> {
        let (paths, cut) = &files;
        self.consumed.clear();
        match set_clipboard_files(paths, *cut) {
            Ok(()) => {
                self.fallback = None;
                self.observed = Some(files);
                None
            }
            Err(error) => {
                self.observed = get_clipboard_files();
                self.fallback = Some(files);
                Some(format!("Available in Onyx only · {error}"))
            }
        }
    }
}

enum FileOperation {
    Create {
        parent: PathBuf,
        name: String,
    },
    Rename {
        source: PathBuf,
        name: String,
    },
    BatchRename(Vec<(PathBuf, String)>),
    Duplicate(PathBuf),
    Recycle(Vec<PathBuf>),
    PermanentDelete(PermanentDeleteRequest),
    CopyItems {
        sources: Vec<PathBuf>,
        destination: PathBuf,
        conflict: ConflictPolicy,
        per_destination: HashMap<PathBuf, ConflictResolution>,
    },
    MoveItems {
        sources: Vec<PathBuf>,
        destination: PathBuf,
        conflict: ConflictPolicy,
        per_destination: HashMap<PathBuf, ConflictResolution>,
        from_cut_clipboard: bool,
    },
    CreateArchive {
        sources: Vec<PathBuf>,
        current_dir: PathBuf,
        format_ext: &'static str,
    },
    ExtractArchive {
        archive_path: PathBuf,
        dest_dir: PathBuf,
    },
    RestoreRecycleItems(Vec<RecycleBinItem>),
    EmptyRecycleBin,
    Undo,
}

impl FileOperation {
    fn title(&self) -> &'static str {
        match self {
            Self::Create { .. } => "New folder",
            Self::Rename { .. } => "Rename",
            Self::BatchRename(_) => "Batch rename",
            Self::Duplicate(_) => "Duplicate",
            Self::Recycle(_) => "Move to Recycle Bin",
            Self::PermanentDelete(_) => "Permanent delete",
            Self::CopyItems { .. } => "Copy",
            Self::MoveItems { .. } => "Move",
            Self::CreateArchive { format_ext, .. } => match *format_ext {
                "7z" => "Compress to 7z",
                _ => "Compress to ZIP",
            },
            Self::ExtractArchive { .. } => "Extract archive",
            Self::RestoreRecycleItems(_) => "Restore",
            Self::EmptyRecycleBin => "Empty Recycle Bin",
            Self::Undo => "Undo",
        }
    }

    const fn progress_title(&self) -> &'static str {
        match self {
            Self::Create { .. } => "Creating folder",
            Self::Rename { .. } => "Renaming",
            Self::BatchRename(_) => "Batch renaming",
            Self::Duplicate(_) => "Duplicating",
            Self::Recycle(_) => "Recycling",
            Self::PermanentDelete(_) => "Deleting",
            Self::CopyItems { .. } => "Copying",
            Self::MoveItems { .. } => "Moving",
            Self::CreateArchive { .. } => "Compressing",
            Self::ExtractArchive { .. } => "Extracting",
            Self::RestoreRecycleItems(_) => "Restoring",
            Self::EmptyRecycleBin => "Emptying Recycle Bin",
            Self::Undo => "Undoing",
        }
    }

    const fn operation_kind(&self) -> Option<OperationKind> {
        match self {
            Self::Create { .. } => Some(OperationKind::CreateDir),
            Self::Rename { .. } | Self::BatchRename(_) => Some(OperationKind::Rename),
            Self::Duplicate(_) => Some(OperationKind::Duplicate),
            Self::Recycle(_) => Some(OperationKind::Recycle),
            Self::PermanentDelete(_) => Some(OperationKind::PermanentDelete),
            Self::CopyItems { .. } => Some(OperationKind::Copy),
            Self::MoveItems { .. } => Some(OperationKind::Move),
            Self::CreateArchive { .. } => Some(OperationKind::CreateArchive),
            Self::ExtractArchive { .. } => Some(OperationKind::ExtractArchive),
            Self::RestoreRecycleItems(_) | Self::EmptyRecycleBin | Self::Undo => None,
        }
    }

    const fn is_recycle_bin_operation(&self) -> bool {
        matches!(self, Self::RestoreRecycleItems(_) | Self::EmptyRecycleBin)
    }

    async fn run(
        self,
        engine: Arc<FileOperationsEngine>,
        clipboard: mpsc::UnboundedSender<ClipboardCommand>,
        cancel: CancellationToken,
        progress: mpsc::Sender<OperationProgress>,
        affected: &mut Vec<PathBuf>,
    ) -> OnyxResult<Option<OperationReport>> {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }
        let report = match self {
            Self::Create { parent, name } => {
                affected.push(parent.clone());
                engine.create_dir(&parent, &name).await
            }
            Self::Rename { source, name } => {
                add_parent(affected, &source);
                engine
                    .rename_item(&source, &name, ConflictPolicy::Fail)
                    .await
            }
            Self::BatchRename(pairs) => {
                for (source, _) in &pairs {
                    add_parent(affected, source);
                }
                engine.batch_rename(pairs).await
            }
            Self::Duplicate(source) => {
                add_parent(affected, &source);
                engine.duplicate_item(&source, cancel, Some(progress)).await
            }
            Self::Recycle(paths) => {
                for path in &paths {
                    add_parent(affected, path);
                }
                engine.recycle_items(&paths, cancel, Some(progress)).await
            }
            Self::PermanentDelete(request) => {
                for path in &request.paths {
                    add_parent(affected, path);
                }
                engine
                    .permanent_delete(request, cancel, Some(progress))
                    .await
            }
            Self::CopyItems {
                sources,
                destination,
                conflict,
                per_destination,
            } => {
                affected.push(destination.clone());
                for path in &sources {
                    add_parent(affected, path);
                }
                if per_destination.is_empty() {
                    engine
                        .copy_items(&sources, &destination, conflict, cancel, Some(progress))
                        .await
                } else {
                    let fallback = conflict_resolution_from_policy(conflict);
                    engine
                        .copy_items_with_resolver(
                            &sources,
                            &destination,
                            conflict,
                            move |info: &ConflictInfo| {
                                let resolution = per_destination
                                    .iter()
                                    .find(|(path, _)| same_path(path, &info.destination))
                                    .map_or(fallback, |(_, &res)| res);
                                ConflictDecision::once(resolution)
                            },
                            cancel,
                            Some(progress),
                        )
                        .await
                }
            }
            Self::MoveItems {
                sources,
                destination,
                conflict,
                per_destination,
                from_cut_clipboard,
            } => {
                affected.push(destination.clone());
                for path in &sources {
                    add_parent(affected, path);
                }
                let report = if per_destination.is_empty() {
                    engine
                        .move_items(&sources, &destination, conflict, cancel, Some(progress))
                        .await
                } else {
                    let fallback = conflict_resolution_from_policy(conflict);
                    engine
                        .move_items_with_resolver(
                            &sources,
                            &destination,
                            conflict,
                            move |info: &ConflictInfo| {
                                let resolution = per_destination
                                    .iter()
                                    .find(|(path, _)| same_path(path, &info.destination))
                                    .map_or(fallback, |(_, &res)| res);
                                ConflictDecision::once(resolution)
                            },
                            cancel,
                            Some(progress),
                        )
                        .await
                };
                if from_cut_clipboard
                    && let Ok(report) = &report
                    && let Some(UndoAction::ReverseMoves(moves)) = &report.undo_action
                {
                    let moved = moves.iter().map(|(_, source)| source.clone()).collect();
                    let _ = clipboard.send(ClipboardCommand::Moved {
                        original: sources,
                        moved,
                    });
                }
                report
            }
            Self::CreateArchive {
                sources,
                current_dir,
                format_ext,
            } => {
                affected.push(current_dir.clone());
                let sources_for_dest = sources.clone();
                let cancel_for_dest = cancel.clone();
                let dest_zip = tokio::task::spawn_blocking(move || {
                    if cancel_for_dest.is_cancelled() {
                        return Err(OnyxError::Cancelled);
                    }
                    Ok(archive_destination_with_ext(
                        &sources_for_dest,
                        &current_dir,
                        format_ext,
                        |path| path.exists(),
                    ))
                })
                .await
                .map_err(|err| OnyxError::OperationFailed {
                    message: format!("Archive destination task join failed: {err}"),
                })??;
                add_parent(affected, &dest_zip);
                create_archive(sources, dest_zip, Some(progress), cancel).await
            }
            Self::ExtractArchive {
                archive_path,
                dest_dir,
            } => {
                affected.push(dest_dir.clone());
                add_parent(affected, &dest_dir);
                extract_archive(
                    archive_path,
                    dest_dir,
                    ConflictPolicy::AutoRename,
                    Some(progress),
                    cancel,
                )
                .await
            }
            Self::RestoreRecycleItems(items) => {
                let mut restored_paths = Vec::with_capacity(items.len());
                for item in &items {
                    if let Some(original) = &item.original_path {
                        add_parent(affected, original);
                        restored_paths.push(original.clone());
                    } else {
                        restored_paths.push(item.shell_path.clone());
                    }
                }
                let cancel_for_restore = cancel.clone();
                tokio::task::spawn_blocking(move || {
                    if cancel_for_restore.is_cancelled() {
                        return Err(OnyxError::Cancelled);
                    }
                    restore_recycle_bin_items(&items)
                })
                .await
                .map_err(|err| OnyxError::OperationFailed {
                    message: format!("Recycle Bin restore task join failed: {err}"),
                })??;
                Ok(OperationReport {
                    succeeded: restored_paths,
                    ..OperationReport::default()
                })
            }
            Self::EmptyRecycleBin => {
                let cancel_for_empty = cancel.clone();
                tokio::task::spawn_blocking(move || {
                    if cancel_for_empty.is_cancelled() {
                        return Err(OnyxError::Cancelled);
                    }
                    empty_recycle_bin()
                })
                .await
                .map_err(|err| OnyxError::OperationFailed {
                    message: format!("Empty Recycle Bin task join failed: {err}"),
                })??;
                Ok(OperationReport::default())
            }
            Self::Undo => return engine.undo_last().await,
        };
        report.map(Some)
    }
}

enum OperationEvent {
    Progress(OperationProgress),
    Finished {
        result: OnyxResult<Option<OperationReport>>,
        can_undo: bool,
        affected: Vec<PathBuf>,
        is_undo: bool,
        is_recycle_delete: bool,
        is_recycle_bin_op: bool,
        is_empty_recycle: bool,
    },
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
    all_entries: Vec<FileEntry>,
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
    grid_scroll_handle: UniformListScrollHandle,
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
            all_entries: Vec::new(),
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
            grid_scroll_handle: UniformListScrollHandle::new(),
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

/// Extracts a printable type-ahead character from a file-list keystroke, ignoring
/// modifier shortcuts (`Ctrl`/`Alt`/`Win`) and non-name control keys.
fn type_ahead_char(ev: &KeyDownEvent) -> Option<char> {
    let mods = &ev.keystroke.modifiers;
    if mods.control || mods.alt || mods.platform || mods.function {
        return None;
    }
    if let Some(key_char) = ev.keystroke.key_char.as_deref() {
        let mut chars = key_char.chars();
        if let (Some(ch), None) = (chars.next(), chars.next())
            && (ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.'))
        {
            return Some(ch);
        }
    }
    let mut chars = ev.keystroke.key.chars();
    if let (Some(ch), None) = (chars.next(), chars.next())
        && (ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.'))
    {
        return Some(ch);
    }
    None
}

/// Finds the next entry in `entries` whose name starts with `query` (case-insensitive).
///
/// - When `cycle_same_char` is `true` (e.g. pressing `d` repeatedly), advances past
///   `current` and wraps around so the user cycles through all matching items.
/// - For a multi-character prefix (e.g. `doc`), keeps `current` if it already matches,
///   otherwise searches forward from `current` (or index `0`) with wrap-around.
/// - For a fresh single-character press, jumps to the first match starting from index `0`
///   unless `current` already starts with that character, in which case it advances to
///   the next match.
fn find_type_ahead_match(
    entries: &[FileEntry],
    query: &str,
    current: Option<usize>,
    cycle_same_char: bool,
) -> Option<usize> {
    if entries.is_empty() || query.is_empty() {
        return None;
    }
    let needle = query.to_lowercase();
    let len = entries.len();
    let matches_at = |idx: usize| entries[idx].name.to_lowercase().starts_with(&needle);

    let start = if cycle_same_char {
        current.map_or(0, |idx| (idx + 1) % len)
    } else if needle.chars().count() == 1 {
        if let Some(idx) = current
            && idx < len
            && matches_at(idx)
        {
            (idx + 1) % len
        } else {
            0
        }
    } else {
        current.filter(|&idx| idx < len).unwrap_or(0)
    };

    (0..len)
        .map(|offset| (start + offset) % len)
        .find(|&idx| matches_at(idx))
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
    pub(crate) collapsed_sidebar_groups: HashSet<String>,
    pub(crate) sidebar_visible: bool,
    pub(crate) preview_visible: bool,
    pub(crate) quick_look_open: bool,
    pub(crate) preview: PreviewState,
    pub(crate) preview_generation: GenerationId,
    pub(crate) preview_cancel: CancellationToken,
    pub(crate) view_mode: ViewMode,
    pub(crate) grid_size: GridSize,
    pub(crate) markdown_raw: bool,
    pub(crate) group_by: GroupByMode,
    pub(crate) collapsed_groups: HashSet<String>,
    pub(crate) show_hidden: bool,
    pub(crate) folder_size_mode: FolderSizeMode,
    pub(crate) sort_spec: SortSpec,
    pub(crate) all_entries: Vec<FileEntry>,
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
    pub(crate) anim_frame: usize,
    pub(crate) anim_running: bool,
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
    pub(crate) search_index: Option<Arc<Mutex<SearchIndex>>>,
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
    pub(crate) grid_scroll_handle: UniformListScrollHandle,
    pub(crate) operations: Arc<FileOperationsEngine>,
    clipboard_tx: mpsc::UnboundedSender<ClipboardCommand>,
    shutdown_token: CancellationToken,
    pub(crate) can_paste: bool,
    pub(crate) can_undo: bool,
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
    pub(crate) context_menu: Option<ContextMenuState>,
    pub(crate) dual_pane: bool,
    pub(crate) active_pane: PaneId,
    secondary: SecondaryPane,
    pub(crate) sidebar_width: f32,
    pub(crate) preview_width: Option<f32>,
    pub(crate) preview_side: PreviewSide,
    pub(crate) pane_split_ratio: f32,
    pub(crate) columns: ColumnConfig,
    pub(crate) default_columns: ColumnConfig,
    pub(crate) folder_views: BTreeMap<String, FolderViewOverride>,
    pub(crate) splitter_drag: Option<ActiveSplitterDrag>,
    pub(crate) column_resize: Option<file_pane::ActiveColumnResize>,
    pub(crate) column_reorder: Option<file_pane::ActiveColumnReorder>,
    suppress_next_header_click: bool,
    pub(crate) tab_drag: Option<crate::components::tab_bar::TabDragState>,
    pub(crate) git_status: Option<GitDirStatus>,
    pub(crate) command_palette: Option<CommandPaletteState>,
    pub(crate) settings_open: bool,
    pub(crate) pending_key_chord: Option<(KeyChord, Instant)>,
    pub(crate) capturing_hotkey_for: Option<String>,
    pub(crate) batch_rename: Option<BatchRenameState>,
    pub(crate) archive: Option<ArchiveViewState>,
    pub(crate) network_connect_dialog: Option<NetworkConnectDialogState>,
    network_connect_generation: GenerationId,
    network_disconnect_generation: GenerationId,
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
    pub(crate) launch_at_startup: bool,
    pub(crate) ui_anim: crate::components::animations::UiAnimations,
    ui_anim_frame_armed: bool,
    session_write_gate: Arc<Mutex<()>>,
    layout_touched: bool,
    config_store: ConfigStore,
    pub(crate) config: AppConfig,
    _subscriptions: Vec<Subscription>,
}

impl Drop for OnyxExplorer {
    fn drop(&mut self) {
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

        let theme = OnyxTheme {
            dark_mode: settings_overlay::resolve_dark_mode(initial_config.theme),
            oled_mode: settings_overlay::resolve_oled_mode(initial_config.theme),
            palette: crate::theme::palette_for_mode(initial_config.theme),
            accent_rgb: crate::theme::resolve_theme_accent_rgb(
                initial_config.theme,
                initial_config.accent_hex.as_deref(),
            ),
        };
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
            collapsed_sidebar_groups: initial_collapsed_groups,
            sidebar_visible: initial_session.sidebar_visible,
            preview_visible: initial_config.show_preview_pane,
            quick_look_open: false,
            preview: PreviewState::default(),
            preview_generation: GenerationId::new(0),
            preview_cancel: CancellationToken::new(),
            view_mode: initial_view_mode,
            grid_size: initial_grid_size,
            markdown_raw: false,
            group_by: initial_group_by,
            collapsed_groups: HashSet::new(),
            show_hidden: initial_config.show_hidden,
            folder_size_mode: initial_config.effective_folder_size_mode(),
            sort_spec: initial_sort,
            all_entries: Vec::new(),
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
            anim_frame: 0,
            anim_running: false,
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
            grid_scroll_handle: UniformListScrollHandle::new(),
            operations: Arc::new(FileOperationsEngine::new()),
            clipboard_tx,
            shutdown_token,
            can_paste: false,
            can_undo: false,
            status_message: None,
            prompt_state: None,
            conflict_dialog: None,
            pending_conflict_check: false,
            prompt_input: None,
            palette_input: None,
            prompt_focus_handle,
            active_operation: None,
            context_menu: None,
            dual_pane: initial_dual_pane,
            active_pane: PaneId::Primary,
            secondary: initial_secondary,
            sidebar_width: initial_session.sidebar_width,
            preview_width: initial_session.preview_width,
            preview_side: initial_session.preview_side,
            pane_split_ratio: initial_session.pane_split_ratio,
            columns: initial_columns,
            default_columns,
            folder_views: initial_folder_views,
            splitter_drag: None,
            column_resize: None,
            column_reorder: None,
            suppress_next_header_click: false,
            tab_drag: None,
            git_status: None,
            command_palette: None,
            settings_open: false,
            pending_key_chord: None,
            capturing_hotkey_for: None,
            batch_rename: None,
            archive: None,
            network_connect_dialog: None,
            network_connect_generation: GenerationId::new(0),
            network_disconnect_generation: GenerationId::new(0),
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
            launch_at_startup: initial_config.launch_at_startup,
            session_write_gate: Arc::new(Mutex::new(())),
            layout_touched: false,
            config_store,
            config: initial_config,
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
                self.all_entries = entries;
                self.error_message = None;
                self.is_loading = false;
                self.apply_filter_and_sort();
                self.queue_entry_icons(cx);
                self.queue_thumbnails(cx);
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
                                explorer.all_entries = entries;
                                explorer.error_message = None;
                                explorer.apply_filter_and_sort();
                                explorer.apply_pending_selection(cx);
                                explorer.queue_entry_icons(cx);
                                explorer.queue_folder_sizes(cx);
                                explorer.queue_thumbnails(cx);
                                explorer.update_preview(cx);
                            }
                            Err(err) => {
                                explorer.all_entries.clear();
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
        } else {
            self.ensure_index_started(cx);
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
                self.trim_idle_memory(true, cx);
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

        // A forwarded file opens its folder with that file revealed.
        let (directory, selection) = if Self::is_recycle_bin_path(&path) || path.is_dir() {
            (path.clone(), None)
        } else if let Some(parent) = path.parent() {
            (parent.to_path_buf(), Some(path.clone()))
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
        self.pane_path(pane)
            .parent()
            .is_some_and(|p| !p.as_os_str().is_empty())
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
    fn workspace_frame_layout(&self) -> (f32, f32, f32, splitter::WorkspaceLayout) {
        let frame_pad_left = if self.theme.is_celestial() && !self.sidebar_visible {
            8.0
        } else {
            0.0
        };
        let frame_pad_right = if self.theme.is_celestial() { 8.0 } else { 0.0 };
        let frame_pad_bottom = if self.theme.is_celestial() { 8.0 } else { 0.0 };
        let layout = splitter::compute_workspace_layout(
            (self.viewport_size.0 - frame_pad_left - frame_pad_right).max(0.0),
            self.sidebar_visible,
            self.sidebar_width,
            self.dual_pane,
            self.pane_split_ratio,
            self.preview_visible,
            self.preview_width,
        );
        (frame_pad_left, frame_pad_right, frame_pad_bottom, layout)
    }

    /// Returns `(left_x, width)` in viewport coordinates for `pane`.
    fn pane_horizontal_bounds(&self, pane: PaneId) -> (f32, f32) {
        let (frame_pad_left, _, _, layout) = self.workspace_frame_layout();
        let mut left = frame_pad_left;
        if self.sidebar_visible {
            left += layout.sidebar_w + splitter::SPLITTER_WIDTH;
        }
        if self.preview_visible && self.preview_side == PreviewSide::Left {
            left += layout.preview_w + splitter::SPLITTER_WIDTH;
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
        self.can_paste
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        self.can_undo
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
    fn pane_max_entry_bytes(&self, pane: PaneId) -> u64 {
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

    #[must_use]
    pub fn entry_size_info_for(&self, pane: PaneId, entry: &FileEntry) -> (String, f32) {
        let max_bytes = self.pane_max_entry_bytes(pane);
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

    // ---- Dual-pane queries, focus & layout (Stage 2D) ----

    #[must_use]
    pub fn pane_entries(&self, pane: PaneId) -> &[FileEntry] {
        match pane {
            PaneId::Primary => &self.entries,
            PaneId::Secondary => &self.secondary.entries,
        }
    }

    #[must_use]
    pub fn pane_path(&self, pane: PaneId) -> &Path {
        match pane {
            PaneId::Primary => self.current_path(),
            PaneId::Secondary => &self.secondary.path,
        }
    }

    #[must_use]
    pub fn pane_selected_index(&self, pane: PaneId) -> Option<usize> {
        match pane {
            PaneId::Primary => self.selected_index,
            PaneId::Secondary => self.secondary.selected_index,
        }
    }

    #[must_use]
    pub fn pane_is_loading(&self, pane: PaneId) -> bool {
        match pane {
            PaneId::Primary => self.is_loading,
            PaneId::Secondary => self.secondary.is_loading,
        }
    }

    #[must_use]
    pub fn pane_error_message(&self, pane: PaneId) -> Option<&str> {
        match pane {
            PaneId::Primary => self.error_message.as_deref(),
            PaneId::Secondary => self.secondary.error_message.as_deref(),
        }
    }

    #[must_use]
    pub fn pane_sort_spec(&self, pane: PaneId) -> SortSpec {
        match pane {
            PaneId::Primary => self.sort_spec,
            PaneId::Secondary => self.secondary.sort_spec,
        }
    }

    #[must_use]
    pub fn pane_view_mode(&self, pane: PaneId) -> ViewMode {
        match pane {
            PaneId::Primary => self.view_mode,
            PaneId::Secondary => self.secondary.view_mode,
        }
    }

    #[must_use]
    pub fn pane_grid_size(&self, pane: PaneId) -> GridSize {
        match pane {
            PaneId::Primary => self.grid_size,
            PaneId::Secondary => self.secondary.grid_size,
        }
    }

    #[must_use]
    pub fn pane_group_by(&self, pane: PaneId) -> GroupByMode {
        match pane {
            PaneId::Primary => self.group_by,
            PaneId::Secondary => self.secondary.group_by,
        }
    }

    #[must_use]
    pub fn pane_columns(&self, pane: PaneId) -> &ColumnConfig {
        match pane {
            PaneId::Primary => &self.columns,
            PaneId::Secondary => &self.secondary.columns,
        }
    }

    fn pane_columns_mut(&mut self, pane: PaneId) -> &mut ColumnConfig {
        match pane {
            PaneId::Primary => &mut self.columns,
            PaneId::Secondary => &mut self.secondary.columns,
        }
    }

    #[must_use]
    pub fn pane_has_folder_override(&self, pane: PaneId) -> bool {
        let path = self.pane_path(pane);
        !Self::is_recycle_bin_path(path)
            && self.folder_views.contains_key(&normalize_folder_key(path))
    }

    #[must_use]
    pub fn pane_tree_mode_active(&self, pane: PaneId) -> bool {
        if self.pane_view_mode(pane) == ViewMode::Grid
            || self.pane_group_by(pane) != GroupByMode::None
            || !self.search_query.trim().is_empty()
            || (pane == PaneId::Primary && (self.flatten_mode || self.extension_filter.is_some()))
        {
            return false;
        }
        match pane {
            PaneId::Primary => self.list_mode == ListMode::Browse && !self.is_recycle_bin_mode(),
            PaneId::Secondary => !Self::is_recycle_bin_path(&self.secondary.path),
        }
    }

    #[must_use]
    pub fn pane_tree_rows(&self, pane: PaneId) -> &[TreeRow] {
        match pane {
            PaneId::Primary => &self.tree_rows,
            PaneId::Secondary => &self.secondary.tree_rows,
        }
    }

    #[must_use]
    pub fn pane_grid_scroll(&self, pane: PaneId) -> &UniformListScrollHandle {
        match pane {
            PaneId::Primary => &self.grid_scroll_handle,
            PaneId::Secondary => &self.secondary.grid_scroll_handle,
        }
    }

    #[must_use]
    pub fn pane_list_scroll(&self, pane: PaneId) -> &ScrollHandle {
        match pane {
            PaneId::Primary => &self.list_scroll_handle,
            PaneId::Secondary => &self.secondary.list_scroll_handle,
        }
    }

    fn pane_list_smooth(&mut self, pane: PaneId) -> &mut SmoothScroll {
        match pane {
            PaneId::Primary => &mut self.list_scroll,
            PaneId::Secondary => &mut self.secondary.list_scroll,
        }
    }

    /// Scrollable range of the details list for `pane`.
    ///
    /// The tracked handle only ever measures the virtualized window that is
    /// currently rendered, so its `max_offset` is the range of that window (about
    /// `offset + two rows`), not of the folder. A fast wheel spin would be
    /// clamped away against it, so derive the range from the row count instead
    /// and fall back to the handle before the viewport has been measured.
    fn list_scroll_max(&self, pane: PaneId) -> f32 {
        let viewport = self.list_viewport_height(pane);
        if viewport <= 0.0 {
            return f32::from(self.pane_list_scroll(pane).max_offset().y).abs();
        }
        (content_height(self.pane_entries(pane).len(), DETAILS_ROW_HEIGHT) - viewport).max(0.0)
    }

    fn list_viewport_height(&self, pane: PaneId) -> f32 {
        f32::from(self.pane_list_scroll(pane).bounds().size.height).max(0.0)
    }

    // ---- Smooth scrolling of the details list ----

    /// Current eased offset of the details list, in pixels from the top.
    #[must_use]
    pub fn pane_list_offset(&self, pane: PaneId) -> f32 {
        match pane {
            PaneId::Primary => self.list_scroll.offset(),
            PaneId::Secondary => self.secondary.list_scroll.offset(),
        }
    }

    /// Viewport height of the details list measured on the previous frame.
    #[must_use]
    pub fn pane_list_viewport(&self, pane: PaneId) -> f32 {
        self.list_viewport_height(pane)
    }

    fn pane_list_smooth_ref(&self, pane: PaneId) -> &SmoothScroll {
        match pane {
            PaneId::Primary => &self.list_scroll,
            PaneId::Secondary => &self.secondary.list_scroll,
        }
    }

    /// Whether either pane's offset is still easing toward its target.
    fn list_scroll_animating(&self) -> bool {
        let now = Instant::now();
        self.pane_list_smooth_ref(PaneId::Primary).is_animating(now)
            || self
                .pane_list_smooth_ref(PaneId::Secondary)
                .is_animating(now)
    }

    /// Wheel input over the details list: eases the offset instead of jumping.
    pub fn wheel_list(
        &mut self,
        pane: PaneId,
        event: &ScrollEvent,
        line_height: f32,
        cx: &mut Context<Self>,
    ) {
        if self.pane_view_mode(pane) == ViewMode::Grid {
            return;
        }
        let delta = wheel_pixels(&event.delta, line_height);
        if delta.abs() < f32::EPSILON {
            return;
        }
        let now = Instant::now();
        // Touchpad deltas are already one frame of finger movement, so easing
        // them would only add lag; wheel notches get the glide.
        let precise = event.delta.precise();
        let reduced_motion = cx.reduce_motion();
        let max = self.list_scroll_max(pane);
        let smooth = self.pane_list_smooth(pane);
        smooth.set_max(max);
        if precise || reduced_motion {
            let next = smooth.offset() + delta;
            smooth.jump_to(next);
        } else {
            smooth.wheel(delta, now);
        }
        cx.notify();
    }

    /// Returns the offset to the top of the list without animation.
    pub fn reset_list_scroll(&mut self, pane: PaneId) {
        self.pane_list_smooth(pane).jump_to(0.0);
        self.pane_list_scroll(pane)
            .set_offset(point(px(0.0), px(0.0)));
    }

    /// Scrolls so the selected row stays inside the viewport.
    pub fn reveal_list_row(&mut self, pane: PaneId, index: usize, cx: &mut Context<Self>) {
        let max = self.list_scroll_max(pane);
        let viewport = match self.list_viewport_height(pane) {
            height if height > 0.0 => height,
            _ => return,
        };
        let offset = self.pane_list_smooth_ref(pane).offset();
        let target = keep_visible(offset, index, viewport, DETAILS_ROW_HEIGHT, max);
        let smooth = self.pane_list_smooth(pane);
        smooth.set_max(max);
        smooth.scroll_to(target, Instant::now());
        cx.notify();
    }

    /// Arms one frame callback that advances every pane's glide. Called from
    /// `render` while a glide runs, which keeps the easing on the display's frame
    /// clock: exactly one step per painted frame, no timer to beat against the
    /// vsync source and no wakeups once the glide has settled.
    fn arm_scroll_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.scroll_frame_armed {
            return;
        }
        self.scroll_frame_armed = true;
        let this = cx.entity();
        window.on_next_frame(move |window, cx| {
            this.update(cx, |explorer, cx| {
                explorer.scroll_frame_armed = false;
                if explorer.step_list_scroll(Instant::now(), cx) {
                    explorer.arm_scroll_frame(window, cx);
                } else {
                    // The settling step lands exactly on target without
                    // reporting progress, so repaint that last position.
                    cx.notify();
                }
            });
        });
    }

    /// Arms one display frame to step active tab/modal UI animations (0% idle overhead).
    fn arm_ui_anim_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ui_anim_frame_armed {
            return;
        }
        self.ui_anim_frame_armed = true;
        let this = cx.entity();
        window.on_next_frame(move |window, cx| {
            this.update(cx, |explorer, cx| {
                explorer.ui_anim_frame_armed = false;
                let now = Instant::now();
                explorer.ui_anim.prune_finished(now);
                cx.notify();
                if explorer.ui_anim.is_active(now) {
                    explorer.arm_ui_anim_frame(window, cx);
                }
            });
        });
    }

    /// Advances the scroll easing to `now`; returns `true` while it animates.
    fn step_list_scroll(&mut self, now: Instant, cx: &mut Context<Self>) -> bool {
        let mut running = false;
        for pane in [PaneId::Primary, PaneId::Secondary] {
            let max = self.list_scroll_max(pane);
            let smooth = self.pane_list_smooth(pane);
            smooth.set_max(max);
            running |= smooth.step(now);
            let offset = smooth.offset();
            self.pane_list_scroll(pane)
                .set_offset(point(px(0.0), px(-offset)));
        }
        if running {
            cx.notify();
        }
        running
    }

    #[must_use]
    pub fn active_pane_state(&self) -> PaneSnapshot<'_> {
        let pane = self.active_pane;
        PaneSnapshot {
            entries: self.pane_entries(pane),
            selected_indices: self.pane_selection(pane).indices(),
        }
    }

    /// Directory driving the active pane; targets file operations and shell actions.
    #[must_use]
    pub(crate) fn active_directory(&self) -> PathBuf {
        self.pane_path(self.active_pane).to_path_buf()
    }

    pub fn set_active_pane(&mut self, pane: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_pane == pane {
            return;
        }
        self.active_pane = pane;
        // Keyboard focus follows the active pane so assistive technology keeps
        // reading the list the user is navigating.
        window.focus(self.pane_focus_handle(pane), cx);
        self.update_preview(cx);
        cx.notify();
    }

    /// Focus handle of a file pane, used by its list container.
    pub(crate) fn pane_focus_handle(&self, pane: PaneId) -> &FocusHandle {
        match pane {
            PaneId::Primary => &self.pane_focus[0],
            PaneId::Secondary => &self.pane_focus[1],
        }
    }

    pub fn toggle_dual_pane(&mut self, cx: &mut Context<Self>) {
        self.dual_pane = !self.dual_pane;
        self.layout_touched = true;
        if self.dual_pane {
            let path = self.secondary.path.clone();
            self.load_secondary_directory(path, false, true, cx);
        } else {
            self.active_pane = PaneId::Primary;
            self.secondary.cancel_token.cancel();
            self.secondary.folder_size_cancel.cancel();
            self.secondary.is_loading = false;
            self.secondary.active_folder_size_tasks = 0;
            self.update_preview(cx);
        }
        self.persist_session();
        cx.notify();
    }

    pub fn toggle_preview_side(&mut self, cx: &mut Context<Self>) {
        self.preview_side = self.preview_side.toggled();
        self.layout_touched = true;
        self.persist_session();
        cx.notify();
    }

    pub fn swap_panes(&mut self, cx: &mut Context<Self>) {
        if !self.dual_pane {
            return;
        }
        let primary = self.current_path().to_path_buf();
        let secondary = self.secondary.path.clone();
        if same_path(&primary, &secondary) {
            return;
        }
        self.load_directory(secondary, false, true, cx);
        self.load_secondary_directory(primary, false, true, cx);
        self.persist_session();
        cx.notify();
    }

    // ---- Splitter drag (Stage 2D) ----

    pub fn begin_splitter_drag(
        &mut self,
        kind: SplitterKind,
        x: f32,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let layout = splitter::compute_workspace_layout(
            self.viewport_size.0,
            self.sidebar_visible,
            self.sidebar_width,
            self.dual_pane,
            self.pane_split_ratio,
            self.preview_visible,
            self.preview_width,
        );
        self.splitter_drag = Some(ActiveSplitterDrag {
            kind,
            start_x: x,
            start_sidebar_w: self.sidebar_width,
            start_split_ratio: self.pane_split_ratio,
            start_preview_w: self.preview_width.unwrap_or(layout.preview_w),
            start_preview_pref: self.preview_width,
            files_area_w: layout.files_area_w,
        });
        cx.notify();
    }

    pub fn update_splitter_drag(&mut self, x: f32, cx: &mut Context<Self>) {
        let Some(drag) = self.splitter_drag else {
            return;
        };
        self.layout_touched = true;
        let delta = x - drag.start_x;
        match drag.kind {
            SplitterKind::Sidebar => {
                self.sidebar_width = splitter::apply_sidebar_drag(drag.start_sidebar_w, delta);
            }
            SplitterKind::DualPane => {
                self.pane_split_ratio = splitter::apply_dual_pane_drag(
                    drag.start_split_ratio,
                    drag.files_area_w,
                    delta,
                );
            }
            SplitterKind::Preview => {
                self.preview_width = Some(splitter::apply_preview_drag(
                    drag.start_preview_w,
                    delta,
                    self.preview_side == PreviewSide::Left,
                ));
            }
        }
        cx.notify();
    }

    /// Ends a splitter drag and persists the resulting layout values.
    pub fn end_splitter_drag(&mut self, cx: &mut Context<Self>) {
        if self.splitter_drag.take().is_some() {
            self.persist_session();
            cx.notify();
        }
    }

    /// Aborts a splitter drag, restoring the values captured on mouse-down.
    fn cancel_splitter_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.splitter_drag.take() else {
            return;
        };
        match drag.kind {
            SplitterKind::Sidebar => self.sidebar_width = drag.start_sidebar_w,
            SplitterKind::DualPane => self.pane_split_ratio = drag.start_split_ratio,
            SplitterKind::Preview => self.preview_width = drag.start_preview_pref,
        }
        cx.notify();
    }

    // ---- Details column resize & configuration ----

    pub fn begin_column_resize(
        &mut self,
        pane: PaneId,
        column: FileColumn,
        x: f32,
        cx: &mut Context<Self>,
    ) {
        let start_width = self.pane_columns(pane).width_for(column);
        self.column_resize = Some(file_pane::ActiveColumnResize {
            pane,
            column,
            start_x: x,
            start_width,
        });
        cx.notify();
    }

    pub fn update_column_resize(&mut self, x: f32, cx: &mut Context<Self>) {
        let Some(resize) = self.column_resize else {
            return;
        };
        // Dragging a right-aligned column's left divider leftward widens the column.
        let candidate = resize.start_width - (x - resize.start_x);
        self.layout_touched = true;
        self.pane_columns_mut(resize.pane)
            .set_width(resize.column, candidate);
        cx.notify();
    }

    pub fn end_column_resize(&mut self, cx: &mut Context<Self>) {
        if let Some(resize) = self.column_resize.take() {
            if !self.pane_has_folder_override(resize.pane) {
                self.default_columns = self.pane_columns(resize.pane).clone();
            } else {
                self.record_folder_override_in(resize.pane);
            }
            self.persist_session();
            cx.notify();
        }
    }

    fn cancel_column_resize(&mut self, cx: &mut Context<Self>) {
        let Some(resize) = self.column_resize.take() else {
            return;
        };
        self.pane_columns_mut(resize.pane)
            .set_width(resize.column, resize.start_width);
        cx.notify();
    }

    pub fn begin_column_reorder(
        &mut self,
        pane: PaneId,
        column: FileColumn,
        x: f32,
        cx: &mut Context<Self>,
    ) {
        if column == FileColumn::Name {
            return;
        }
        self.suppress_next_header_click = false;
        self.column_reorder = Some(file_pane::ActiveColumnReorder {
            pane,
            column,
            start_x: x,
            current_x: x,
            dragging: false,
            target_column: Some(column),
        });
        let _ = cx;
    }

    pub fn update_column_reorder(&mut self, x: f32, cx: &mut Context<Self>) {
        let Some(reorder) = self.column_reorder.as_mut() else {
            return;
        };
        reorder.current_x = x;
        if !reorder.dragging && (x - reorder.start_x).abs() >= 6.0 {
            reorder.dragging = true;
            cx.notify();
        }
    }

    pub fn set_column_reorder_target(
        &mut self,
        pane: PaneId,
        target: FileColumn,
        cx: &mut Context<Self>,
    ) {
        let Some(reorder) = self.column_reorder.as_mut() else {
            return;
        };
        if !reorder.dragging || reorder.pane != pane || target == FileColumn::Name {
            return;
        }
        if reorder.target_column != Some(target) {
            reorder.target_column = Some(target);
            cx.notify();
        }
    }

    pub fn end_column_reorder(&mut self, cx: &mut Context<Self>) {
        let Some(reorder) = self.column_reorder.take() else {
            return;
        };
        if !reorder.dragging {
            return;
        }
        self.suppress_next_header_click = true;
        if let Some(target) = reorder.target_column
            && target != reorder.column
            && reorder_columns_to_target(
                self.pane_columns_mut(reorder.pane),
                reorder.column,
                target,
            )
        {
            self.layout_touched = true;
            if !self.pane_has_folder_override(reorder.pane) {
                self.default_columns = self.pane_columns(reorder.pane).clone();
            } else {
                self.record_folder_override_in(reorder.pane);
            }
            self.persist_session();
        }
        cx.notify();
    }

    fn cancel_column_reorder(&mut self, cx: &mut Context<Self>) {
        if self.column_reorder.take().is_some() {
            self.suppress_next_header_click = true;
            cx.notify();
        }
    }

    pub fn consume_suppressed_header_click(&mut self) -> bool {
        std::mem::take(&mut self.suppress_next_header_click)
    }

    pub fn reset_detail_column_width_in(
        &mut self,
        pane: PaneId,
        column: FileColumn,
        cx: &mut Context<Self>,
    ) {
        let Some(default_w) = column.default_width() else {
            return;
        };
        self.layout_touched = true;
        self.pane_columns_mut(pane).set_width(column, default_w);
        self.record_folder_override_in(pane);
        self.persist_session();
        cx.notify();
    }

    pub fn open_column_header_context_menu(
        &mut self,
        pane: PaneId,
        column: Option<FileColumn>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_active_pane(pane, window, cx);
        let columns = self.pane_columns(pane).clone();
        let has_override = self.pane_has_folder_override(pane);
        self.context_menu = Some(ContextMenuState::new(
            ContextMenuTarget::ColumnHeader {
                pane,
                column,
                columns,
                has_folder_override: has_override,
            },
            f32::from(position.x),
            f32::from(position.y),
            self.can_paste,
        ));
        a11y::open_modal(self, ModalSurface::ContextMenu, 0, window, cx);
        cx.notify();
    }

    pub fn toggle_column_in(&mut self, pane: PaneId, column: FileColumn, cx: &mut Context<Self>) {
        if !self.pane_columns_mut(pane).toggle_visible(column) {
            return;
        }
        self.layout_touched = true;
        self.record_folder_override_in(pane);
        self.persist_session();
        cx.notify();
    }

    pub fn move_column_in(
        &mut self,
        pane: PaneId,
        column: FileColumn,
        left: bool,
        cx: &mut Context<Self>,
    ) {
        let changed = if left {
            self.pane_columns_mut(pane).move_left(column)
        } else {
            self.pane_columns_mut(pane).move_right(column)
        };
        if !changed {
            return;
        }
        self.layout_touched = true;
        self.record_folder_override_in(pane);
        self.persist_session();
        cx.notify();
    }

    pub fn reset_column_widths_in(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        self.layout_touched = true;
        *self.pane_columns_mut(pane) = ColumnConfig::default();
        self.record_folder_override_in(pane);
        self.persist_session();
        self.status_message = Some("Column layout reset to defaults.".to_string());
        cx.notify();
    }

    pub fn reset_folder_view_in(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        let path = self.pane_path(pane).to_path_buf();
        if Self::is_recycle_bin_path(&path) {
            return;
        }
        let key = normalize_folder_key(&path);
        let removed = self.folder_views.remove(&key).is_some();
        self.apply_resolved_view_for(pane, &path);
        self.apply_filter_and_sort();
        if self.pane_view_mode(pane) == ViewMode::Grid {
            self.queue_thumbnails(cx);
        } else {
            self.thumbnail_cancel.cancel();
        }
        if removed {
            self.persist_session();
        }
        self.status_message = Some("Reset folder view to defaults.".to_string());
        cx.notify();
    }

    fn global_view_mode(&self) -> ViewMode {
        if matches!(self.config.default_view, ViewMode::Grid) {
            ViewMode::Grid
        } else {
            ViewMode::Details
        }
    }

    fn apply_resolved_view_for(&mut self, pane: PaneId, path: &Path) {
        let (view_mode, grid_size, sort_spec, group_by, columns) =
            if Self::is_recycle_bin_path(path) {
                (
                    self.global_view_mode(),
                    self.config.grid_size,
                    SortSpec::default(),
                    GroupByMode::None,
                    self.default_columns.clone(),
                )
            } else {
                resolve_folder_view_from(
                    &self.folder_views,
                    path,
                    self.global_view_mode(),
                    self.config.grid_size,
                    &self.default_columns,
                )
            };
        match pane {
            PaneId::Primary => {
                self.view_mode = view_mode;
                self.grid_size = grid_size;
                self.sort_spec = sort_spec;
                self.group_by = group_by;
                self.collapsed_groups.clear();
                self.columns = columns;
                if let Some(tab) = self.tabs.active_tab_mut() {
                    tab.sort = sort_spec;
                }
            }
            PaneId::Secondary => {
                self.secondary.view_mode = view_mode;
                self.secondary.grid_size = grid_size;
                self.secondary.sort_spec = sort_spec;
                self.secondary.group_by = group_by;
                self.secondary.collapsed_groups.clear();
                self.secondary.columns = columns;
                if let Some(tab) = self.secondary.tabs.active_tab_mut() {
                    tab.sort = sort_spec;
                }
            }
        }
    }

    fn record_folder_override_in(&mut self, pane: PaneId) {
        let path = self.pane_path(pane).to_path_buf();
        if path.as_os_str().is_empty() || Self::is_recycle_bin_path(&path) {
            return;
        }
        let global_view = self.global_view_mode();
        let global_grid = self.config.grid_size;
        let view_mode = self.pane_view_mode(pane);
        let grid_size = self.pane_grid_size(pane);
        let sort_spec = self.pane_sort_spec(pane);
        let group_by = self.pane_group_by(pane);
        let pane_cols = self.pane_columns(pane).clone();
        let ov = FolderViewOverride {
            view_mode: (view_mode != global_view).then_some(view_mode),
            grid_size: (grid_size != global_grid).then_some(grid_size),
            sort: (sort_spec != SortSpec::default()).then_some(sort_spec),
            group_by: (group_by != GroupByMode::None).then_some(group_by),
            columns: (pane_cols != self.default_columns).then_some(pane_cols),
            last_used_secs: 0,
        };
        set_folder_view_in_map(&mut self.folder_views, &path, ov);
    }

    // ---- Tab drag-to-reorder ----

    pub(crate) fn begin_tab_drag(
        &mut self,
        source_pane: PaneId,
        tab_id: u64,
        title: String,
        pointer: (f32, f32),
        cx: &mut Context<Self>,
    ) {
        let tabs = self.pane_tabs(source_pane);
        if tabs.len() <= 1 && !self.dual_pane {
            return;
        }
        let Some(origin_index) = tabs.iter().position(|t| t.id == tab_id) else {
            return;
        };
        self.tab_drag = Some(crate::components::tab_bar::TabDragState {
            tab_id,
            source_pane,
            origin_index,
            title,
            start_x: pointer.0,
            start_y: pointer.1,
            current_x: pointer.0,
            current_y: pointer.1,
            hover_drop_pane: None,
            active: false,
        });
        cx.notify();
    }

    pub(crate) fn update_tab_drag(&mut self, pointer: (f32, f32), cx: &mut Context<Self>) {
        let Some(mut drag) = self.tab_drag.take() else {
            return;
        };
        drag.current_x = pointer.0;
        drag.current_y = pointer.1;
        let dx = pointer.0 - drag.start_x;
        let dy = pointer.1 - drag.start_y;
        if !drag.active
            && (dx * dx + dy * dy).sqrt() >= crate::components::tab_bar::TAB_DRAG_THRESHOLD_PX
        {
            drag.active = true;
        }
        if !drag.active {
            self.tab_drag = Some(drag);
            return;
        }

        if self.dual_pane {
            let other_pane = match drag.source_pane {
                PaneId::Primary => PaneId::Secondary,
                PaneId::Secondary => PaneId::Primary,
            };
            let (other_left, other_w) = self.pane_horizontal_bounds(other_pane);
            if pointer.0 >= other_left && pointer.0 <= other_left + other_w {
                drag.hover_drop_pane = Some(other_pane);
                self.tab_drag = Some(drag);
                cx.notify();
                return;
            }
            drag.hover_drop_pane = None;
            let source_pane = drag.source_pane;
            let drag_tab_id = drag.tab_id;
            let (source_left, source_w) = self.pane_horizontal_bounds(source_pane);
            let tabs = self.pane_tabs(source_pane);
            let tab_count = tabs.len();
            let current_idx = tabs.iter().position(|t| t.id == drag_tab_id);
            self.tab_drag = Some(drag);
            if let Some(idx) = current_idx {
                let target = crate::components::tab_bar::compute_tab_drag_target_in_strip(
                    idx,
                    tab_count,
                    pointer.0,
                    source_left + 6.0,
                    (source_w - 60.0).max(64.0),
                    64.0,
                    168.0,
                );
                if target != idx {
                    self.reorder_pane_tab(source_pane, idx, target, cx);
                    return;
                }
            }
            cx.notify();
            return;
        }

        drag.hover_drop_pane = None;
        let tab_count = self.tabs.tabs().len();
        let current_idx = self.tabs.tabs().iter().position(|t| t.id == drag.tab_id);
        self.tab_drag = Some(drag);
        if let Some(idx) = current_idx {
            let target = crate::components::tab_bar::compute_tab_drag_target(
                idx,
                tab_count,
                pointer.0,
                self.viewport_size.0,
            );
            if target != idx {
                self.reorder_tab(idx, target, cx);
                return;
            }
        }
        cx.notify();
    }

    pub(crate) fn end_tab_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.tab_drag.take() else {
            return;
        };
        if drag.active
            && let Some(target_pane) = drag.hover_drop_pane
            && target_pane != drag.source_pane
        {
            self.move_tab_to_pane(drag.source_pane, drag.tab_id, target_pane, cx);
            return;
        }
        cx.notify();
    }

    fn cancel_tab_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.tab_drag.take() else {
            return;
        };
        let tabs = self.pane_tabs(drag.source_pane);
        let tab_len = tabs.len();
        if let Some(current_idx) = tabs.iter().position(|t| t.id == drag.tab_id) {
            let origin = drag.origin_index.min(tab_len.saturating_sub(1));
            if current_idx != origin {
                self.reorder_pane_tab(drag.source_pane, current_idx, origin, cx);
                return;
            }
        }
        cx.notify();
    }

    // ---- Bootstrap & background tasks ----

    fn spawn_bootstrap_sidebar_and_config(&mut self, cx: &mut Context<Self>) {
        let store = self.config_store.clone();
        let favorites = self.config.favorites.clone();
        let home_path = self.home_path.clone();
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = tokio::sync::oneshot::channel();

        runtime.spawn_blocking(move || {
            let is_default_file_manager = onyx_windows::is_default_file_manager();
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
            let icon_cache_path = cache_dir.join("sidebar_icons.bin");
            let mut icon_disk_cache = SidebarIconStore::load(&icon_cache_path);
            let mut icon_cache_dirty = false;

            let known_folders = enumerate_known_folders();
            let drives = enumerate_drives();
            let network_connections = enumerate_network_connections().unwrap_or_default();

            let mut sidebar_icons = Vec::with_capacity(
                favorites.len()
                    + known_folders.len()
                    + drives.len()
                    + network_connections.len()
                    + 3,
            );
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
            for conn in &network_connections {
                let root = conn.root_path();
                let key = path_icon_key(&root);
                if !sidebar_icons.iter().any(|(k, _)| k == &key) {
                    sidebar_icons.push(resolve_cached_sidebar_icon(
                        key,
                        &mut icon_disk_cache,
                        &mut icon_cache_dirty,
                        || extract_drive_icon_rgba(&root, onyx_core::DriveKind::Network),
                    ));
                }
            }

            let home_key = path_icon_key(&home_path);
            if !sidebar_icons.iter().any(|(k, _)| k == &home_key) {
                sidebar_icons.push(resolve_cached_sidebar_icon(
                    home_key,
                    &mut icon_disk_cache,
                    &mut icon_cache_dirty,
                    || extract_path_icon_rgba(&home_path, true),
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

            let _ = tx.send((
                is_default_file_manager,
                launch_at_startup,
                size_store,
                metadata_store,
                tag_counts,
                known_folders,
                drives,
                network_connections,
                sidebar_icons,
            ));
        });

        cx.spawn(async move |this, cx| {
            let Ok((
                is_default_file_manager,
                launch_at_startup,
                size_store,
                metadata_store,
                tag_counts,
                known_folders,
                drives,
                network_connections,
                sidebar_icons,
            )) = rx.await
            else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                explorer.is_default_file_manager = is_default_file_manager;
                explorer.launch_at_startup = launch_at_startup;
                explorer.folder_size_store = size_store;
                explorer.metadata_store = metadata_store;
                explorer.tag_counts = tag_counts;
                explorer.known_folders = known_folders;
                explorer.drives = drives;
                explorer.network_connections = network_connections;
                explorer.icons.insert_batch(sidebar_icons);
                explorer.refresh_recycle_bin_icons(cx);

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

        if !transfer_tab_between_panes(
            &mut self.tabs,
            &mut secondary_tab,
            &mut self.active_pane,
            primary_tab_index,
        ) {
            return;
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
        let parent = self
            .pane_path(self.active_pane)
            .parent()
            .map(Path::to_path_buf);
        let Some(parent) = parent else {
            return;
        };
        if parent.as_os_str().is_empty() {
            return;
        }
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

    fn invalidate_path_caches(&mut self, path: &Path) {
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

    fn load_directory(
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
        if !same_root {
            self.context_menu = None;
            self.reset_list_scroll(PaneId::Primary);
            self.cancel_all_tree_loads(PaneId::Primary);
            self.flatten_mode = false;
            self.flatten_truncated = false;
            self.extension_filter = None;
        }
        if self
            .watched_path
            .as_deref()
            .is_none_or(|watched| !same_path(watched, &path))
        {
            self.watched_path = Some(path.clone());
            let _ = self.watch_cmd_tx.send(path.clone());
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
        self.thumbnails.clear();

        self.generation = self.generation.next();
        let generation = self.generation;

        if let Some(tab) = self.tabs.active_tab_mut() {
            tab.navigate(path.clone(), record_history);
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
        self.clear_pane_selection(PaneId::Primary);
        self.inline_rename = None;
        self.error_message = None;
        self.is_loading = true;
        self.git_status = None;
        self.update_preview(cx);
        self.spawn_git_status_for(
            PaneId::Primary,
            path.clone(),
            generation,
            cancel.clone(),
            cx,
        );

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
            self.all_entries = cached;
            self.apply_filter_and_sort();
            self.apply_pending_selection(cx);
            self.queue_entry_icons(cx);
            self.queue_thumbnails(cx);
        } else if use_cache {
            if !same_root {
                self.tree_state.set_root(path.clone(), Vec::new());
            }
            self.all_entries.clear();
            self.entries.clear();
            self.tree_rows.clear();
        }

        self.ensure_led_animation(cx);
        cx.notify();

        let bare_server = bare_unc_server(&path);
        let options = EnumerationOptions {
            show_hidden: self.show_hidden,
            show_system: self.config.show_system,
            sort: self.sort_spec,
            ..EnumerationOptions::default()
        };

        let runtime = Arc::clone(&self.runtime);
        let path_for_task = path.clone();
        let flatten_active = self.flatten_mode;
        let show_hidden = self.show_hidden;
        let show_system = self.config.show_system;
        let (tx, rx) = tokio::sync::oneshot::channel::<OnyxResult<(Vec<FileEntry>, bool)>>();
        if let Some(server) = bare_server {
            runtime.spawn_blocking(move || {
                let result = enumerate_server_shares(&server, false).map(|shares| {
                    (
                        shares.into_iter().map(remote_share_to_entry).collect(),
                        false,
                    )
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
                .await;
                let _ = tx.send(result);
            });
        } else {
            runtime.spawn(async move {
                let result = FsEngine::new()
                    .enumerate_dir(path_for_task, generation, options, cancel)
                    .await
                    .map(|entries| (entries, false));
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
                    Ok((mut entries, truncated)) => {
                        sort_entries(&mut entries, explorer.sort_spec);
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
                        explorer.all_entries = entries;
                        explorer.error_message = None;
                        if flatten_active {
                            let total = explorer.all_entries.len();
                            explorer.status_message = Some(if truncated {
                                format!("Flattened: {total} items (limit reached)")
                            } else {
                                format!("Flattened: {total} items")
                            });
                        }
                        explorer.apply_filter_and_sort();
                        if kept_root && !use_cache && !flatten_active {
                            explorer.refresh_expanded_tree_subtrees(PaneId::Primary, cx);
                        }
                        explorer.apply_pending_selection(cx);
                        explorer.queue_entry_icons(cx);
                        explorer.queue_folder_sizes(cx);
                        explorer.queue_thumbnails(cx);
                        explorer.refresh_tags_for_visible_entries(cx);
                        explorer.update_preview(cx);
                    }
                    Err(err) => {
                        explorer.flatten_truncated = false;
                        explorer.all_entries.clear();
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
    fn is_recycle_bin_path(path: &Path) -> bool {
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
        if !self.is_recycle_bin_mode() {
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
    fn refresh_recycle_bin_icons(&mut self, cx: &mut Context<Self>) {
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

    fn restore_recycle_item(&mut self, item: RecycleBinItem, cx: &mut Context<Self>) {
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
        if self.is_recycle_bin_mode() {
            self.refresh(cx);
            return;
        }
        self.navigate_to(Self::recycle_bin_path(), cx);
    }

    /// Fills the primary pane with the Recycle Bin listing.
    ///
    /// The Shell enumeration runs on the blocking pool; its result is dropped when the
    /// pane moved on, so a fast navigation never shows a stale bin.
    fn load_recycle_bin(&mut self, record_history: bool, cx: &mut Context<Self>) {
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
        self.thumbnails.clear();

        self.generation = self.generation.next();
        let generation = self.generation;

        if let Some(tab) = self.tabs.active_tab_mut() {
            tab.navigate(Self::recycle_bin_path(), record_history);
        }
        self.apply_resolved_view_for(PaneId::Primary, &Self::recycle_bin_path());
        // The bin is a list source of its own: neither a search result nor the browse
        // list of a folder on disk.
        self.cancel_list_search();
        self.list_mode = ListMode::RecycleBin;
        self.search_hits.clear();
        self.recycle_items.clear();
        self.all_entries.clear();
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
    fn finish_recycle_load(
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
                self.all_entries = self.recycle_items.iter().map(recycle_bin_row).collect();
                self.error_message = None;
                self.apply_filter_and_sort();
                if self.entries.is_empty() {
                    self.clear_pane_selection(PaneId::Primary);
                } else {
                    self.set_single_selection(PaneId::Primary, 0);
                }
                self.refresh_recycle_bin_icons(cx);
                self.queue_entry_icons(cx);
                self.update_preview(cx);
            }
            Err(err) => {
                self.recycle_items.clear();
                self.all_entries.clear();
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
    fn refuse_in_recycle_bin(&mut self, action: &str, cx: &mut Context<Self>) -> bool {
        if !self.is_recycle_bin_mode() {
            return false;
        }
        self.status_message = Some(format!("{action} is not available in the Recycle Bin yet."));
        cx.notify();
        true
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

    fn on_address_changed(&mut self, text: &str, cx: &mut Context<Self>) {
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
        let candidate = PathBuf::from(expanded.trim());
        let target_pane = if self.dual_pane {
            self.active_pane
        } else {
            PaneId::Primary
        };
        let resolved = if candidate.is_absolute() {
            candidate
        } else {
            let joined = self.pane_path(target_pane).join(candidate);
            std::path::absolute(&joined).unwrap_or(joined)
        };
        match target_pane {
            PaneId::Primary => self.load_directory(resolved, true, true, cx),
            PaneId::Secondary => self.load_secondary_directory(resolved, true, true, cx),
        }
    }

    // ---- Search / Filter ----

    fn on_search_changed(&mut self, query: String, cx: &mut Context<Self>) {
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
        self.apply_filter_and_sort();
        self.update_preview(cx);
        self.queue_thumbnails(cx);
        cx.notify();
    }

    pub fn clear_search_and_focus_main(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search_query.is_empty() {
            self.search_query.clear();
            self.search_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
            self.cancel_list_search();
            self.apply_filter_and_sort();
            self.update_preview(cx);
            self.queue_thumbnails(cx);
        }
        self.focus_active_pane(window, cx);
        cx.notify();
    }

    /// Leaves the search list and restores the browse list of the open folders.
    fn cancel_list_search(&mut self) {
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
    fn start_list_search(&mut self, debounce: bool, cx: &mut Context<Self>) {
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
    fn handle_list_search_event(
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
            self.apply_filter_and_sort();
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
    fn index_roots(&self) -> Vec<PathBuf> {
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
    fn start_index_event_loop(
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

    fn handle_index_event(&mut self, event: IndexEvent, cx: &mut Context<Self>) {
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

    fn restart_list_search_if_active(&mut self, cx: &mut Context<Self>) {
        if self.indexed_search && !self.search_query.trim().is_empty() {
            self.start_list_search(false, cx);
        }
    }

    /// Walks `root` into the index once it is open.
    fn request_index_build(&mut self, roots: Vec<PathBuf>, cx: &mut Context<Self>) {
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
    fn start_index_build(&mut self, roots: Vec<PathBuf>, cx: &mut Context<Self>) {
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
                let guard = shared.lock().map_err(|_| OnyxError::Search {
                    message: "search index mutex was poisoned".to_string(),
                })?;
                let mut total = 0usize;
                for root in &build_roots {
                    if cancel.is_cancelled() {
                        return Err(OnyxError::Cancelled);
                    }
                    total += guard.index_directory(root, &cancel)?;
                    guard.reconcile_directory_with_cancel(root, &cancel)?;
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

    fn finish_index_build(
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

    fn apply_filter_and_sort(&mut self) {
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

    fn apply_filter_and_sort_preserving_selection(&mut self) {
        let primary_sel = self.capture_pane_selection_paths(PaneId::Primary);
        let secondary_sel = self.capture_pane_selection_paths(PaneId::Secondary);
        self.apply_filter_and_sort();
        self.restore_pane_selection_paths(PaneId::Primary, primary_sel, None);
        self.restore_pane_selection_paths(PaneId::Secondary, secondary_sel, None);
    }

    fn folder_size_snapshot(&self) -> HashMap<PathBuf, u64> {
        let mut sizes = HashMap::new();
        for entry in &self.all_entries {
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
        for entry in &self.secondary.all_entries {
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

    fn capture_pane_selection_paths(&self, pane: PaneId) -> (Vec<PathBuf>, Option<PathBuf>) {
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

    fn restore_pane_selection_paths(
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

    fn sync_tree_view_in(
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

    fn cancel_all_tree_loads(&mut self, pane: PaneId) {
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

    fn refresh_expanded_tree_subtrees(&mut self, pane: PaneId, cx: &mut Context<Self>) {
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
                        self.sync_tree_view_in(pane, captured, None);
                        self.queue_entry_icons(cx);
                        cx.notify();
                        return;
                    }
                }
                self.sync_tree_view_in(pane, captured, None);
                self.spawn_tree_subtree_load(pane, target, generation, parent_cancel, cx);
                cx.notify();
            }
            TreeToggleAction::AlreadyLoaded => {
                self.sync_tree_view_in(pane, captured, None);
                self.queue_entry_icons(cx);
                cx.notify();
            }
            TreeToggleAction::Collapsed | TreeToggleAction::Ignored => {}
        }
    }

    fn spawn_tree_subtree_load(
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
        self.layout_touched = true;
        self.persist_session();
        cx.notify();
    }

    // ---- Preview Pane & Quick Look ----

    pub fn toggle_preview_pane(&mut self, cx: &mut Context<Self>) {
        self.preview_visible = !self.preview_visible;
        self.config.show_preview_pane = self.preview_visible;
        self.persist_config();
        self.update_preview(cx);
        cx.notify();
    }

    pub fn close_preview_pane(&mut self, cx: &mut Context<Self>) {
        if self.preview_visible {
            self.preview_visible = false;
            self.config.show_preview_pane = false;
            self.persist_config();
            self.update_preview(cx);
            cx.notify();
        }
    }

    pub fn toggle_quick_look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quick_look_open {
            self.close_quick_look(window, cx);
            return;
        }
        if self.overlay_open() {
            return;
        }
        let pane = self.active_pane;
        if self.pane_selected_index(pane).is_none() && !self.pane_entries(pane).is_empty() {
            self.set_single_selection(pane, 0);
        }
        if self.pane_selected_index(pane).is_none() {
            return;
        }
        self.quick_look_open = true;
        self.ui_anim.trigger_modal_open();
        a11y::open_modal(self, ModalSurface::QuickLook, 0, window, cx);
        self.update_preview(cx);
        cx.notify();
    }

    pub fn close_quick_look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quick_look_open {
            self.quick_look_open = false;
            a11y::close_modal(self, ModalSurface::QuickLook, window, cx);
            self.update_preview(cx);
            cx.notify();
        }
    }

    pub fn open_selected_from_quick_look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.active_pane;
        let idx = self.pane_selected_index(pane);
        self.close_quick_look(window, cx);
        if let Some(idx) = idx {
            self.activate_entry_in(pane, idx, window, cx);
        }
    }

    /// Launches the currently previewed file in Windows' registered default player/viewer.
    pub fn open_preview_in_default_app(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.preview.path.clone() else {
            return;
        };
        if let Err(err) = open_file(&path) {
            self.status_message = Some(format!("Could not open media: {err}"));
            cx.notify();
        }
    }

    fn update_preview(&mut self, cx: &mut Context<Self>) {
        let pane = self.active_pane;
        let entry = (self.preview_visible || self.quick_look_open)
            .then(|| {
                self.pane_selected_index(pane)
                    .and_then(|i| self.pane_entries(pane).get(i))
                    .cloned()
            })
            .flatten();

        let next_path = entry.as_ref().map(|e| &e.path);
        if next_path == self.preview.path.as_ref()
            && (next_path.is_none() || self.preview.kind != PreviewKind::None)
        {
            if next_path.is_none() && self.quick_look_open {
                self.quick_look_open = false;
            }
            return;
        }

        self.preview_cancel.cancel();
        let cancel = CancellationToken::new();
        self.preview_cancel = cancel.clone();
        self.preview_generation = self.preview_generation.next();
        let generation = self.preview_generation;

        if entry.is_none() && self.quick_look_open {
            self.quick_look_open = false;
        }
        self.preview.reset_for_entry(entry.as_ref());

        let Some(entry) = entry else {
            return;
        };

        let runtime = Arc::clone(&self.runtime);
        let path = entry.path;
        let (tx, rx) = oneshot::channel::<Result<DecodedPreview, OnyxError>>();
        runtime.spawn(async move {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            let is_video = is_video_extension(&ext);
            let is_audio = !is_video && is_audio_extension(&ext);

            let content = match PreviewEngine::new()
                .load_preview(path.clone(), cancel.clone())
                .await
            {
                Ok(c) => c,
                Err(err) => {
                    let _ = tx.send(Err(err));
                    return;
                }
            };

            if !(is_video || is_audio) || cancel.is_cancelled() {
                let _ = tx.send(Ok(DecodedPreview::from_content(content)));
                return;
            }

            let media_path = path;
            let (render_image, media_meta) = tokio::task::spawn_blocking(move || {
                let thumb = extract_shell_thumbnail_rgba(&media_path, 512)
                    .ok()
                    .flatten()
                    .and_then(|t| {
                        crate::icons::rgba_pixels_to_render_image(t.width, t.height, &t.rgba)
                    });
                let meta = extract_media_metadata(&media_path).ok().flatten();
                (thumb, meta)
            })
            .await
            .unwrap_or((None, None));

            if cancel.is_cancelled() {
                let _ = tx.send(Err(OnyxError::Cancelled));
                return;
            }

            let duration = media_meta
                .as_ref()
                .and_then(|m| m.duration_formatted.clone());
            let media_title = media_meta.as_ref().and_then(|m| m.title.clone());
            let mut metadata_fields = media_meta
                .as_ref()
                .map(|m| m.to_preview_rows())
                .unwrap_or_default();

            let mut kind_label = ext.to_ascii_uppercase();
            if let onyx_preview::PreviewContent::DocumentMetadata {
                kind,
                summary_fields,
            } = content
            {
                if !kind.is_empty() {
                    kind_label = kind;
                }
                for (k, v) in summary_fields {
                    if !metadata_fields.iter().any(|(ek, _)| ek == &k) {
                        metadata_fields.push((k, v));
                    }
                }
            }

            let summary = if is_video {
                let res = media_meta.as_ref().and_then(|m| {
                    m.width
                        .zip(m.height)
                        .filter(|&(w, h)| w > 0 && h > 0)
                        .map(|(w, h)| format!("{w} × {h}"))
                });
                match res {
                    Some(r) => format!("{r} • {kind_label}"),
                    None => kind_label.clone(),
                }
            } else {
                let artist = media_meta.as_ref().and_then(|m| m.artist.clone());
                let album = media_meta.as_ref().and_then(|m| m.album.clone());
                match (artist, album) {
                    (Some(a), Some(b)) => format!("{a} • {b}"),
                    (Some(a), None) => a,
                    (None, Some(b)) => b,
                    (None, None) => kind_label.clone(),
                }
            };

            let _ = tx.send(Ok(DecodedPreview::Media {
                is_video,
                kind_label,
                render_image,
                duration,
                media_title,
                summary,
                metadata_fields,
            }));
        });

        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                if explorer.preview_generation != generation
                    || explorer.preview_cancel.is_cancelled()
                {
                    return;
                }
                match result {
                    Ok(decoded) => explorer.preview.apply_decoded(decoded),
                    Err(OnyxError::Cancelled) => return,
                    Err(err) => explorer.preview.apply_error(err.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn toggle_sidebar_group(&mut self, group_id: &str, cx: &mut Context<Self>) {
        if !self.collapsed_sidebar_groups.remove(group_id) {
            self.collapsed_sidebar_groups.insert(group_id.to_string());
        }
        cx.notify();
    }

    pub fn toggle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.theme.is_celestial() {
            self.set_theme_mode(ThemeMode::Light, window, cx);
            return;
        }
        self.theme.dark_mode = !self.theme.dark_mode;
        if !self.theme.dark_mode {
            self.theme.oled_mode = false;
        }
        self.theme.palette = crate::theme::ThemePalette::Standard;
        self.theme.sync_gpui_theme(Some(window), cx);
        self.config.theme = if self.theme.oled_mode {
            ThemeMode::Oled
        } else if self.theme.dark_mode {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        self.persist_config();
        cx.notify();
    }

    pub fn toggle_favorite(&mut self, cx: &mut Context<Self>) {
        let pane = if self.dual_pane {
            self.active_pane
        } else {
            PaneId::Primary
        };
        let current = self.pane_path(pane).to_path_buf();
        if self.config.remove_favorite(&current) {
            self.favorites = self.config.favorites.clone();
            self.persist_config();
            cx.notify();
            return;
        }

        let item = FavoriteItem {
            name: onyx_core::navigation::derive_tab_title(&current),
            path: current.clone(),
        };
        self.config.add_favorite(item);
        self.favorites = self.config.favorites.clone();
        self.persist_config();

        let key = path_icon_key(&current);
        if self.icons.needs_fetch(&key) {
            self.icons.mark_pending(key.clone());
            self.spawn_icon_batch(vec![(key, current, true)], cx);
        }
        cx.notify();
    }

    pub fn unpin_favorite(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.config.remove_favorite(path) {
            self.favorites = self.config.favorites.clone();
            self.persist_config();
            cx.notify();
        }
    }

    fn persist_config(&self) {
        let store = self.config_store.clone();
        let config = self.config.clone();
        self.runtime.spawn_blocking(move || {
            let _ = store.save_config(&config);
        });
    }

    fn session_snapshot(&self) -> SessionLayoutSnapshot {
        SessionLayoutSnapshot {
            dual_pane: self.dual_pane,
            secondary_path: self.secondary.path.clone(),
            sidebar_visible: self.sidebar_visible,
            sidebar_width: self.sidebar_width,
            preview_width: self.preview_width,
            preview_side: self.preview_side,
            pane_split_ratio: self.pane_split_ratio,
            columns: self.default_columns.clone(),
            folder_views: self.folder_views.clone(),
            collapsed_groups: self.collapsed_sidebar_groups.iter().cloned().collect(),
            viewport_size: self.viewport_size,
        }
    }

    /// Persists layout values asynchronously via `ConfigStore::save_session`.
    ///
    /// The stored session is re-read first so only the layout fields this view owns
    /// are replaced; tab state written by the other Onyx front ends survives.
    fn persist_session(&self) {
        let store = self.config_store.clone();
        let snapshot = self.session_snapshot();
        let gate = Arc::clone(&self.session_write_gate);
        self.runtime.spawn_blocking(move || {
            save_session_snapshot(&store, &gate, snapshot);
        });
    }

    /// Synchronously persists layout and window dimensions right before window/app exit.
    fn persist_session_sync(&self) {
        let snapshot = self.session_snapshot();
        save_session_snapshot(&self.config_store, &self.session_write_gate, snapshot);
    }

    // ---- Secondary pane loading (Stage 2D) ----

    fn load_secondary_directory(
        &mut self,
        path: PathBuf,
        record_history: bool,
        use_cache: bool,
        cx: &mut Context<Self>,
    ) {
        let same_root = same_path(&path, &self.secondary.path);
        self.reset_list_scroll(PaneId::Secondary);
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
            tab.path = path.clone();
            tab.title = onyx_core::navigation::derive_tab_title(&path);
            tab.history = sec_hist;
            tab.sort = sec_sort;
        }
        self.clear_pane_selection(PaneId::Secondary);
        if self
            .inline_rename
            .as_ref()
            .is_some_and(|r| r.pane == PaneId::Secondary)
        {
            self.inline_rename = None;
        }
        self.secondary.error_message = None;
        self.secondary.is_loading = true;
        self.secondary.git_status = None;
        self.sync_secondary_watcher();
        self.update_preview(cx);
        self.spawn_git_status_for(
            PaneId::Secondary,
            path.clone(),
            generation,
            cancel.clone(),
            cx,
        );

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
            self.secondary.all_entries = cached;
            self.apply_filter_and_sort();
            self.apply_secondary_pending_selection(cx);
            self.queue_entry_icons(cx);
            self.queue_thumbnails(cx);
        } else if use_cache {
            if !same_root {
                self.secondary.tree_state.set_root(path.clone(), Vec::new());
            }
            self.secondary.all_entries.clear();
            self.secondary.entries.clear();
            self.secondary.tree_rows.clear();
        }

        cx.notify();

        let bare_server = bare_unc_server(&path);
        let options = EnumerationOptions {
            show_hidden: self.show_hidden,
            show_system: self.config.show_system,
            sort: self.secondary.sort_spec,
            ..EnumerationOptions::default()
        };

        let runtime = Arc::clone(&self.runtime);
        let path_for_task = path.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        if let Some(server) = bare_server {
            runtime.spawn_blocking(move || {
                let result = enumerate_server_shares(&server, false)
                    .map(|shares| shares.into_iter().map(remote_share_to_entry).collect());
                let _ = tx.send(result);
            });
        } else {
            runtime.spawn(async move {
                let result = FsEngine::new()
                    .enumerate_dir(path_for_task, generation, options, cancel)
                    .await;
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
                    Ok(mut entries) => {
                        sort_entries(&mut entries, explorer.secondary.sort_spec);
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
                        explorer.secondary.all_entries = entries;
                        explorer.secondary.error_message = None;
                        explorer.apply_filter_and_sort();
                        if kept_root && !use_cache {
                            explorer.refresh_expanded_tree_subtrees(PaneId::Secondary, cx);
                        }
                        explorer.apply_secondary_pending_selection(cx);
                        explorer.queue_entry_icons(cx);
                        explorer.queue_folder_sizes_for(PaneId::Secondary, cx);
                        explorer.queue_thumbnails(cx);
                        explorer.refresh_tags_for_visible_entries(cx);
                        explorer.update_preview(cx);
                    }
                    Err(err) => {
                        explorer.secondary.all_entries.clear();
                        explorer.secondary.entries.clear();
                        explorer.secondary.tree_rows.clear();
                        explorer.secondary.error_message = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn spawn_git_status_for(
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

    fn sync_secondary_watcher(&mut self) {
        if !self.dual_pane {
            return;
        }
        let path = self.secondary.path.clone();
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
            marquee_hit_test_details(rect, bounds, scroll_offset, DETAILS_ROW_HEIGHT, entry_count)
        };
        self.pane_selection_mut(pane)
            .apply_marquee(hits, &base, additive);
        self.sync_pane_selected_index(pane);
        self.update_preview(cx);
        cx.notify();
    }

    /// Ends any active marquee drag.
    pub fn end_marquee(&mut self, cx: &mut Context<Self>) {
        if self.marquee.take().is_some() {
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
        window: &mut Window,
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
        if entry.is_dir() {
            match pane {
                PaneId::Primary => self.load_directory(entry.path, true, true, cx),
                PaneId::Secondary => self.load_secondary_directory(entry.path, true, true, cx),
            }
        } else if entry_is_archive(&entry) {
            self.open_archive_browser(entry.path, window, cx);
        } else {
            let path = entry.path;
            self.runtime.spawn_blocking(move || {
                let _ = open_file(&path);
            });
        }
    }

    /// Opens a search hit: folders are entered, files reveal their parent
    /// folder with the hit selected.
    fn reveal_entry(&mut self, entry: FileEntry, window: &mut Window, cx: &mut Context<Self>) {
        if entry.is_dir() {
            self.navigate_to(entry.path, cx);
        } else {
            let parent = entry
                .path
                .parent()
                .map_or_else(|| entry.path.clone(), Path::to_path_buf);
            self.pending_selection = Some(entry.path.clone());
            self.navigate_to(parent, cx);
        }
        window.focus(&self.focus_handle, cx);
    }

    /// Selects and reveals the hit the palette asked for once `entries` holds it.
    fn apply_pending_selection(&mut self, cx: &mut Context<Self>) {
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
    fn apply_secondary_pending_selection(&mut self, cx: &mut Context<Self>) {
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

    fn move_selection(&mut self, offset: isize, cx: &mut Context<Self>) {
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

    /// Handles incremental letter/digit type-ahead jump in the active file pane.
    fn handle_type_ahead(&mut self, ch: char, cx: &mut Context<Self>) -> bool {
        let pane = self.active_pane;
        if self.pane_entries(pane).is_empty() {
            return false;
        }
        let now = std::time::Instant::now();
        let expired = self.type_ahead.pane != Some(pane)
            || self
                .type_ahead
                .last_typed
                .is_none_or(|ts| now.duration_since(ts) > TYPE_AHEAD_TIMEOUT);
        if expired {
            self.type_ahead.buffer.clear();
        }
        let ch_lower: String = ch.to_lowercase().collect();
        let cycle_same_char = !self.type_ahead.buffer.is_empty()
            && self.type_ahead.buffer.chars().count() == 1
            && self.type_ahead.buffer == ch_lower;
        if !cycle_same_char {
            self.type_ahead.buffer.push_str(&ch_lower);
        }
        self.type_ahead.last_typed = Some(now);
        self.type_ahead.pane = Some(pane);

        let current = self.pane_selected_index(pane);
        let query = self.type_ahead.buffer.clone();
        let mut matched =
            find_type_ahead_match(self.pane_entries(pane), &query, current, cycle_same_char);
        if matched.is_none() && query.chars().count() > 1 {
            // Fall back to starting a fresh single-character jump if the longer prefix missed.
            self.type_ahead.buffer = ch_lower;
            matched = find_type_ahead_match(
                self.pane_entries(pane),
                &self.type_ahead.buffer,
                current,
                false,
            );
        }

        let Some(idx) = matched else {
            return false;
        };
        self.set_single_selection(pane, idx);
        if self.pane_view_mode(pane) != ViewMode::Grid {
            self.reveal_list_row(pane, idx, cx);
        }
        self.update_preview(cx);
        cx.notify();
        true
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
        let mut candidates: HashMap<String, (PathBuf, bool)> = HashMap::new();
        let mut panes = vec![PaneId::Primary];
        if self.dual_pane {
            panes.push(PaneId::Secondary);
        }
        for pane in panes {
            for entry in self.pane_entries(pane) {
                let key = entry_icon_key(entry);
                if self.icons.needs_fetch(&key) {
                    candidates
                        .entry(key)
                        .or_insert_with(|| (entry.path.clone(), entry.is_dir()));
                }
            }
        }
        if candidates.is_empty() {
            return;
        }
        let work: Vec<(String, PathBuf, bool)> = candidates
            .into_iter()
            .map(|(k, (p, d))| {
                self.icons.mark_pending(k.clone());
                (k, p, d)
            })
            .collect();
        self.spawn_icon_batch(work, cx);
    }

    fn spawn_icon_batch(&self, work: Vec<(String, PathBuf, bool)>, cx: &mut Context<Self>) {
        let runtime = Arc::clone(&self.runtime);
        let (tx, mut rx) =
            tokio::sync::mpsc::unbounded_channel::<Vec<(String, Option<RgbaIcon>)>>();
        runtime.spawn_blocking(move || {
            let mut batch = Vec::with_capacity(24);
            for (key, path, is_dir) in work {
                let icon = if key.starts_with(RECYCLE_BIN_ICON_PREFIX) {
                    // Windows stock icons: they have no path, the key carries the state.
                    recycle_bin_icon_rgba(key.ends_with(":full"))
                } else if key.starts_with("path:") {
                    extract_path_icon_rgba(&path, is_dir)
                } else {
                    extract_file_icon_rgba(&path, is_dir)
                };
                batch.push((key, icon));
                if batch.len() == 24 {
                    let filled = std::mem::replace(&mut batch, Vec::with_capacity(24));
                    if tx.send(filled).is_err() {
                        return;
                    }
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

    fn queue_folder_sizes(&mut self, cx: &mut Context<Self>) {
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

    fn queue_folder_sizes_for(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        self.queue_folder_sizes_for_pane(pane, false, cx);
    }

    fn queue_folder_sizes_for_pane(
        &mut self,
        pane: PaneId,
        force_scan: bool,
        cx: &mut Context<Self>,
    ) {
        if self.folder_size_mode == FolderSizeMode::Off && !force_scan {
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
                for entry in &mut self.all_entries {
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
                for entry in &mut self.secondary.all_entries {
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
            self.apply_filter_and_sort();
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
                        PaneId::Primary => &mut explorer.all_entries,
                        PaneId::Secondary => &mut explorer.secondary.all_entries,
                    };
                    for (path, cached) in hits {
                        for entry in all_entries.iter_mut() {
                            if same_path(&entry.path, &path) {
                                entry.size = cached.total_bytes;
                            }
                        }
                        explorer.folder_sizes.put(&path, cached);
                    }
                    explorer.apply_filter_and_sort();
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
                        Ok((_, Some(cached))) => {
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
                        Ok((mtime, None)) => mtime,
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
                        for subtree in &output.subtrees {
                            explorer.folder_sizes.put(
                                &subtree.path,
                                CachedFolderSize::new(
                                    subtree.total_bytes,
                                    subtree.file_count,
                                    subtree.truncated,
                                ),
                            );
                        }
                        let cached = CachedFolderSize::new(
                            output.root.total_bytes,
                            output.root.file_count,
                            output.root.truncated,
                        );
                        explorer.folder_sizes.put(&path, cached);
                        let all_entries = match pane {
                            PaneId::Primary => &mut explorer.all_entries,
                            PaneId::Secondary => &mut explorer.secondary.all_entries,
                        };
                        for entry in all_entries {
                            if same_path(&entry.path, &path) {
                                entry.size = output.root.total_bytes;
                            }
                        }
                        explorer.apply_filter_and_sort();
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    // ---- LED Dot-Matrix Animation (zero idle timer wakeups) ----

    fn ensure_led_animation(&mut self, cx: &mut Context<Self>) {
        if self.anim_running || !self.is_activity_active() {
            return;
        }
        self.anim_running = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(65))
                    .await;
                let keep_going = this
                    .update(cx, |explorer, cx| {
                        if !explorer.is_activity_active() {
                            explorer.anim_running = false;
                            cx.notify();
                            return false;
                        }
                        explorer.anim_frame = explorer.anim_frame.wrapping_add(1);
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

    // ---- Clipboard Monitor & Async File Operations ----

    fn start_clipboard_monitor(
        &self,
        mut commands: mpsc::UnboundedReceiver<ClipboardCommand>,
        cx: &mut Context<Self>,
    ) {
        let runtime = Arc::clone(&self.runtime);
        let handle = runtime.handle().clone();
        let shutdown = self.shutdown_token.clone();
        let (update_tx, mut update_rx) = mpsc::unbounded_channel::<ClipboardUpdate>();

        runtime.spawn_blocking(move || {
            let mut clipboard = ClipboardState::default();
            let mut last_has_files = false;
            let mut timer =
                handle.block_on(async { tokio::time::interval(Duration::from_millis(800)) });
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            loop {
                let command = handle.block_on(async {
                    tokio::select! {
                        biased;
                        _ = shutdown.cancelled() => None,
                        command = commands.recv() => command.map(Some),
                        _ = timer.tick() => Some(None),
                    }
                });
                match command {
                    None => break,
                    Some(Some(ClipboardCommand::Write(files))) => {
                        let title = if files.1 { "Cut" } else { "Copied" };
                        let message = clipboard
                            .write(files)
                            .unwrap_or_else(|| format!("{title} to clipboard."));
                        let _ = update_tx.send(ClipboardUpdate::Status(message));
                    }
                    Some(Some(ClipboardCommand::Read(reply))) => {
                        let _ = reply.send(clipboard.read());
                    }
                    Some(Some(ClipboardCommand::Moved { original, moved })) => {
                        if clipboard
                            .read()
                            .is_some_and(|(paths, cut)| cut && paths == original)
                        {
                            clipboard.consumed.extend(moved);
                        }
                    }
                    Some(None) => {}
                }
                let has_files = clipboard.read().is_some();
                if has_files != last_has_files {
                    last_has_files = has_files;
                    let _ = update_tx.send(ClipboardUpdate::CanPaste(has_files));
                }
            }
        });

        cx.spawn(async move |this, cx| {
            while let Some(update) = update_rx.recv().await {
                let ok = this
                    .update(cx, |explorer, cx| {
                        match update {
                            ClipboardUpdate::CanPaste(can_paste) => {
                                explorer.can_paste = can_paste;
                                if let Some(menu) = &mut explorer.context_menu {
                                    menu.can_paste = can_paste;
                                }
                            }
                            ClipboardUpdate::Status(msg) => {
                                explorer.status_message = Some(msg);
                            }
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !ok {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn prompt_new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let parent = self.active_directory();
        self.open_prompt(
            PromptKind::NewFolder(parent),
            "New folder",
            "Enter a name for the folder.",
            "",
            "Create",
            window,
            cx,
        );
    }

    /// Whether the given entry in `pane` is currently being renamed inline.
    #[must_use]
    pub fn is_inline_renaming(&self, pane: PaneId, path: &Path) -> bool {
        self.inline_rename
            .as_ref()
            .is_some_and(|r| r.pane == pane && same_path(&r.path, path))
    }

    pub fn prompt_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refuse_in_recycle_bin("Renaming recycled items", cx) {
            return;
        }
        if self.active_operation.is_some() {
            self.status_message = Some("A file operation is already in progress.".to_string());
            cx.notify();
            return;
        }
        if self.selected_paths().len() > 1 {
            self.open_batch_rename(window, cx);
            return;
        }
        let pane = self.active_pane;
        let Some(idx) = self.pane_selected_index(pane) else {
            return;
        };
        let Some(entry) = self.pane_entries(pane).get(idx).cloned() else {
            return;
        };
        if self.pane_view_mode(pane) == ViewMode::Grid {
            self.open_prompt(
                PromptKind::Rename(entry.path),
                "Rename",
                "Enter a new name.",
                &entry.name,
                "Rename",
                window,
                cx,
            );
            return;
        }

        let name = entry.name.clone();
        let stem_range = filename_stem_range(&name, entry.is_dir());
        self.inline_rename = Some(InlineRenameState {
            pane,
            path: entry.path,
            original_name: name.clone(),
        });
        self.reveal_list_row(pane, idx, cx);
        let rename_input = self.ensure_inline_rename_input(window, cx);
        rename_input.update(cx, |input, cx| {
            input.set_value(name, window, cx);
            input.focus(window, cx);
            input.set_selected_range(stem_range, cx);
        });
        cx.notify();
    }

    /// Commits the active inline rename via `onyx-operations::rename_item`.
    pub fn commit_inline_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rename) = self.inline_rename.take() else {
            return;
        };
        let new_name = self
            .inline_rename_input
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_string())
            .unwrap_or_default();
        self.focus_active_pane(window, cx);
        if new_name.is_empty() || new_name == rename.original_name {
            cx.notify();
            return;
        }
        if let Some(parent) = rename.path.parent() {
            let renamed_path = parent.join(&new_name);
            match rename.pane {
                PaneId::Primary => self.pending_selection = Some(renamed_path),
                PaneId::Secondary => self.secondary.pending_selection = Some(renamed_path),
            }
        }
        self.start_operation(
            FileOperation::Rename {
                source: rename.path,
                name: new_name,
            },
            cx,
        );
    }

    /// Cancels any active inline rename and returns keyboard focus to the file pane.
    pub fn cancel_inline_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.inline_rename.take().is_some() {
            self.focus_active_pane(window, cx);
            cx.notify();
        }
    }

    pub fn prompt_permanent_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected: Vec<FileEntry> = self.selected_entries().into_iter().cloned().collect();
        if selected.is_empty() {
            return;
        }
        let message = if selected.len() == 1 {
            format!(
                "Permanently delete \"{}\"? This cannot be undone.",
                selected[0].name
            )
        } else {
            format!(
                "Permanently delete {} selected items? This cannot be undone.",
                selected.len()
            )
        };
        let paths: Vec<PathBuf> = selected.into_iter().map(|entry| entry.path).collect();
        self.open_prompt(
            PromptKind::PermanentDelete(paths),
            "Permanently delete?",
            &message,
            "",
            "Delete permanently",
            window,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn open_prompt(
        &mut self,
        kind: PromptKind,
        title: &str,
        message: &str,
        initial_input: &str,
        confirm_label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_operation.is_some() {
            self.status_message = Some("A file operation is already in progress.".to_string());
            cx.notify();
            return;
        }
        let is_danger = kind.is_danger();
        let show_input = !is_danger;
        self.prompt_state = Some(PromptState {
            kind,
            title: title.to_string(),
            message: message.to_string(),
            confirm_label: confirm_label.to_string(),
            is_danger,
            show_input,
        });
        a11y::open_modal(self, ModalSurface::Prompt, 0, window, cx);
        if show_input {
            let value = initial_input.to_string();
            let prompt_input = self.ensure_prompt_input(window, cx);
            prompt_input.update(cx, |input, cx| {
                input.set_value(value, window, cx);
                input.focus(window, cx);
            });
        } else {
            window.focus(&self.prompt_focus_handle, cx);
            a11y::focus_modal_slot(self, ModalSurface::Prompt, 0, window, cx);
        }
        cx.notify();
    }

    /// Walks the prompt dialog stops: the name field (when it has one), Cancel
    /// and Confirm. The text field lives in an `InputState`, so it is focused by
    /// entity rather than through the ring slot it occupies.
    fn step_prompt_focus(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let show_input = self.prompt_state.as_ref().is_some_and(|p| p.show_input);
        let input_focused = show_input
            && self
                .prompt_input
                .as_ref()
                .is_some_and(|input| input.read(cx).focus_handle(cx).is_focused(window));
        let focused_slot = a11y::modal_focused_slot(self, ModalSurface::Prompt, window);
        let current = if input_focused {
            Some(0)
        } else {
            focused_slot.map(|slot| if show_input { slot + 1 } else { slot })
        };
        let count = if show_input { 3 } else { 2 };
        let next = a11y::next_stop(current, forward, count);
        if show_input && next == 0 {
            let prompt_input = self.ensure_prompt_input(window, cx);
            prompt_input.update(cx, |input, cx| input.focus(window, cx));
        } else {
            let slot = if show_input { next - 1 } else { next };
            a11y::focus_modal_slot(self, ModalSurface::Prompt, slot, window, cx);
        }
    }

    pub fn cancel_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prompt_state = None;
        a11y::close_modal(self, ModalSurface::Prompt, window, cx);
        cx.notify();
    }

    pub fn confirm_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.prompt_state.take() else {
            return;
        };
        let input_text = self
            .prompt_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        a11y::close_modal(self, ModalSurface::Prompt, window, cx);

        let operation = match prompt.kind {
            PromptKind::NewFolder(parent) => FileOperation::Create {
                parent,
                name: input_text,
            },
            PromptKind::Rename(source) => FileOperation::Rename {
                source,
                name: input_text,
            },
            PromptKind::PermanentDelete(paths) => {
                FileOperation::PermanentDelete(PermanentDeleteRequest::confirmed(paths))
            }
            PromptKind::EmptyRecycleBin => FileOperation::EmptyRecycleBin,
        };
        self.start_operation(operation, cx);
    }

    pub fn cut_selection(&mut self, cx: &mut Context<Self>) {
        self.write_selection_to_clipboard(true, cx);
    }

    pub fn copy_selection(&mut self, cx: &mut Context<Self>) {
        self.write_selection_to_clipboard(false, cx);
    }

    fn write_selection_to_clipboard(&mut self, cut: bool, cx: &mut Context<Self>) {
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        self.can_paste = true;
        let _ = self
            .clipboard_tx
            .send(ClipboardCommand::Write((paths, cut)));
        cx.notify();
    }

    pub fn paste(&mut self, cx: &mut Context<Self>) {
        let destination = self.active_directory();
        self.initiate_paste(destination, cx);
    }

    fn initiate_paste(&mut self, destination: PathBuf, cx: &mut Context<Self>) {
        if self.refuse_in_recycle_bin("Editing recycled items", cx) {
            return;
        }
        if self.active_operation.is_some()
            || self.conflict_dialog.is_some()
            || self.pending_conflict_check
        {
            self.status_message = Some("A file operation is already in progress.".to_string());
            cx.notify();
            return;
        }
        self.pending_conflict_check = true;
        let clipboard = self.clipboard_tx.clone();
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();

        runtime.spawn(async move {
            let (reply, answer) = oneshot::channel();
            let _ = clipboard.send(ClipboardCommand::Read(reply));
            let files = answer.await.ok().flatten();
            let result = match files {
                Some((sources, cut)) => {
                    let dest_for_scan = destination.clone();
                    let sources_for_scan = sources.clone();
                    let conflicts = tokio::task::spawn_blocking(move || {
                        detect_conflicts(&sources_for_scan, &dest_for_scan)
                    })
                    .await
                    .unwrap_or_default();
                    Some((sources, cut, destination, conflicts))
                }
                None => None,
            };
            let _ = tx.send(result);
        });

        cx.spawn(async move |this, cx| {
            let result = rx.await.ok().flatten();
            let _ = this.update(cx, |explorer, cx| {
                explorer.pending_conflict_check = false;
                let Some((sources, cut, destination, conflicts)) = result else {
                    explorer.status_message =
                        Some("The clipboard has no files to paste.".to_string());
                    cx.notify();
                    return;
                };
                let kind = if cut {
                    TransferKind::Move
                } else {
                    TransferKind::Copy
                };
                if conflicts.is_empty() {
                    explorer.dispatch_resolved_transfer(
                        ResolvedTransfer {
                            kind,
                            sources,
                            destination,
                            default_policy: ConflictPolicy::AutoRename,
                            per_destination: HashMap::new(),
                            from_cut_clipboard: cut,
                        },
                        cx,
                    );
                } else {
                    explorer.conflict_dialog = Some(ConflictDialogState::new(
                        kind,
                        sources,
                        destination,
                        conflicts,
                        cut,
                    ));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn initiate_transfer(
        &mut self,
        kind: TransferKind,
        sources: Vec<PathBuf>,
        destination: PathBuf,
        from_cut_clipboard: bool,
        cx: &mut Context<Self>,
    ) {
        if self.refuse_in_recycle_bin("Editing recycled items", cx) {
            return;
        }
        if self.active_operation.is_some()
            || self.conflict_dialog.is_some()
            || self.pending_conflict_check
        {
            self.status_message = Some("A file operation is already in progress.".to_string());
            cx.notify();
            return;
        }
        if sources.is_empty() {
            return;
        }
        self.pending_conflict_check = true;
        let runtime = Arc::clone(&self.runtime);
        let sources_for_scan = sources.clone();
        let dest_for_scan = destination.clone();
        let (tx, rx) = oneshot::channel();

        runtime.spawn_blocking(move || {
            let conflicts = detect_conflicts(&sources_for_scan, &dest_for_scan);
            let _ = tx.send(conflicts);
        });

        cx.spawn(async move |this, cx| {
            let conflicts = rx.await.unwrap_or_default();
            let _ = this.update(cx, |explorer, cx| {
                explorer.pending_conflict_check = false;
                if conflicts.is_empty() {
                    explorer.dispatch_resolved_transfer(
                        ResolvedTransfer {
                            kind,
                            sources,
                            destination,
                            default_policy: ConflictPolicy::AutoRename,
                            per_destination: HashMap::new(),
                            from_cut_clipboard,
                        },
                        cx,
                    );
                } else {
                    explorer.conflict_dialog = Some(ConflictDialogState::new(
                        kind,
                        sources,
                        destination,
                        conflicts,
                        from_cut_clipboard,
                    ));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn toggle_conflict_apply_to_all(&mut self, cx: &mut Context<Self>) {
        if let Some(dialog) = &mut self.conflict_dialog {
            dialog.toggle_apply_to_all();
            cx.notify();
        }
    }

    pub fn resolve_conflict(
        &mut self,
        policy: ConflictPolicy,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut dialog) = self.conflict_dialog.take() else {
            return;
        };
        match dialog.choose(policy) {
            ConflictOutcome::NextConflict => {
                self.conflict_dialog = Some(dialog);
                cx.notify();
            }
            ConflictOutcome::Dispatch(resolved) => {
                a11y::close_modal(self, ModalSurface::Conflict, window, cx);
                self.dispatch_resolved_transfer(resolved, cx);
            }
            ConflictOutcome::Cancelled => {
                a11y::close_modal(self, ModalSurface::Conflict, window, cx);
                self.status_message = Some(format!("{} cancelled.", dialog.kind.verb()));
                cx.notify();
            }
        }
    }

    pub fn cancel_conflict_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self.conflict_dialog.take() {
            a11y::close_modal(self, ModalSurface::Conflict, window, cx);
            self.status_message = Some(format!("{} cancelled.", dialog.kind.verb()));
            cx.notify();
        }
    }

    fn activate_conflict_focused_slot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &self.conflict_dialog else {
            return;
        };
        let multi = dialog.has_multiple_conflicts();
        let Some(slot) = a11y::modal_focused_slot(self, ModalSurface::Conflict, window) else {
            return;
        };
        let action_slot = if multi {
            if slot == 0 {
                self.toggle_conflict_apply_to_all(cx);
                return;
            }
            slot - 1
        } else {
            slot
        };
        match action_slot {
            0 => self.cancel_conflict_dialog(window, cx),
            1 => self.resolve_conflict(ConflictPolicy::AutoRename, window, cx),
            2 => self.resolve_conflict(ConflictPolicy::Skip, window, cx),
            3 => self.resolve_conflict(ConflictPolicy::Overwrite, window, cx),
            _ => {}
        }
    }

    fn dispatch_resolved_transfer(&mut self, transfer: ResolvedTransfer, cx: &mut Context<Self>) {
        let operation = match transfer.kind {
            TransferKind::Copy => FileOperation::CopyItems {
                sources: transfer.sources,
                destination: transfer.destination,
                conflict: transfer.default_policy,
                per_destination: transfer.per_destination,
            },
            TransferKind::Move => FileOperation::MoveItems {
                sources: transfer.sources,
                destination: transfer.destination,
                conflict: transfer.default_policy,
                per_destination: transfer.per_destination,
                from_cut_clipboard: transfer.from_cut_clipboard,
            },
        };
        self.start_operation(operation, cx);
    }

    pub fn duplicate_selection(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        self.start_operation(FileOperation::Duplicate(entry.path), cx);
    }

    /// Moves the selected item(s) to the Windows Recycle Bin (default safe delete).
    pub fn recycle_selection(&mut self, cx: &mut Context<Self>) {
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        self.start_operation(FileOperation::Recycle(paths), cx);
    }

    pub fn undo(&mut self, cx: &mut Context<Self>) {
        self.start_operation(FileOperation::Undo, cx);
    }

    pub fn cancel_operation(&mut self, cx: &mut Context<Self>) {
        if let Some(op) = &mut self.active_operation {
            op.cancelling = true;
            op.cancel.cancel();
            self.status_message = Some("Cancelling file operation…".to_string());
            cx.notify();
        }
    }

    fn start_operation(&mut self, operation: FileOperation, cx: &mut Context<Self>) {
        let is_recycle_bin_op = operation.is_recycle_bin_operation();
        if !is_recycle_bin_op && self.refuse_in_recycle_bin("Editing recycled items", cx) {
            return;
        }
        if self.active_operation.is_some() {
            self.status_message = Some("A file operation is already in progress.".to_string());
            cx.notify();
            return;
        }
        let title = operation.title();
        let progress_title = operation.progress_title();
        let kind = operation.operation_kind();
        let is_undo = matches!(operation, FileOperation::Undo);
        let is_recycle_delete = matches!(operation, FileOperation::Recycle(_));
        let is_empty_recycle = matches!(operation, FileOperation::EmptyRecycleBin);
        let cancel = CancellationToken::new();
        self.status_message = None;
        self.active_operation = Some(ActiveOperation {
            title: progress_title,
            kind,
            current_item: String::new(),
            completed_items: 0,
            total_items: 0,
            bytes_done: 0,
            bytes_total: 0,
            error: None,
            cancelling: false,
            cancel: cancel.clone(),
        });
        self.ensure_led_animation(cx);
        cx.notify();

        let engine = Arc::clone(&self.operations);
        let clipboard = self.clipboard_tx.clone();
        let runtime = Arc::clone(&self.runtime);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel::<OperationEvent>();

        runtime.spawn(async move {
            let (progress_tx, mut progress_rx) = mpsc::channel(16);
            let drain_tx = event_tx.clone();
            let drain = async move {
                while let Some(progress) = progress_rx.recv().await {
                    let _ = drain_tx.send(OperationEvent::Progress(progress));
                }
            };
            let mut affected = Vec::new();
            let (result, ()) = tokio::join!(
                operation.run(
                    Arc::clone(&engine),
                    clipboard,
                    cancel,
                    progress_tx,
                    &mut affected,
                ),
                drain,
            );
            let can_undo = engine.can_undo().await;
            let _ = event_tx.send(OperationEvent::Finished {
                result,
                can_undo,
                affected,
                is_undo,
                is_recycle_delete,
                is_recycle_bin_op,
                is_empty_recycle,
            });
        });

        cx.spawn(async move |this, cx| {
            while let Some(event) = event_rx.recv().await {
                let ok = this
                    .update(cx, |explorer, cx| match event {
                        OperationEvent::Progress(progress) => {
                            if let Some(active) = &mut explorer.active_operation {
                                active.title = operation_kind_title(progress.kind);
                                active.kind = Some(progress.kind);
                                active.current_item = progress.current_item;
                                active.completed_items = progress.completed_items;
                                active.total_items = progress.total_items;
                                active.bytes_done = progress.bytes_copied;
                                active.bytes_total = progress.total_bytes;
                                active.error = progress.error;
                            }
                            cx.notify();
                        }
                        OperationEvent::Finished {
                            result,
                            can_undo,
                            affected,
                            is_undo,
                            is_recycle_delete,
                            is_recycle_bin_op,
                            is_empty_recycle,
                        } => {
                            let succeeded = result.is_ok();
                            explorer.active_operation = None;
                            explorer.can_undo = can_undo;
                            explorer.status_message = Some(operation_message(title, result));
                            if is_undo {
                                explorer.directories.clear();
                                explorer.refresh(cx);
                            } else if is_recycle_bin_op {
                                if is_empty_recycle && succeeded {
                                    explorer.recycle_bin_has_items = false;
                                }
                                explorer.refresh_affected_paths(&affected, cx);
                                if explorer.is_recycle_bin_mode() {
                                    explorer.load_recycle_bin(false, cx);
                                } else {
                                    explorer.refresh_recycle_bin_icons(cx);
                                }
                            } else {
                                if is_recycle_delete && succeeded {
                                    explorer.recycle_bin_has_items = true;
                                    explorer.refresh_recycle_bin_icons(cx);
                                }
                                explorer.refresh_affected_paths(&affected, cx);
                            }
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !ok {
                    break;
                }
            }
        })
        .detach();
    }

    fn refresh_affected_paths(&mut self, affected: &[PathBuf], cx: &mut Context<Self>) {
        let mut reload_current = false;
        let current = self.current_path().to_path_buf();

        for path in affected {
            self.directories.invalidate(path);
            self.folder_sizes.invalidate_prefix(path);
            self.folder_sizes.invalidate_ancestors(path);
            if let Some(store) = self.folder_size_store.clone() {
                let path_for_db = path.clone();
                self.runtime.spawn_blocking(move || {
                    let _ = store.invalidate_with_ancestors(&path_for_db);
                });
            }
            if same_path(path, &current) {
                reload_current = true;
            }
        }

        if reload_current {
            self.load_directory(current, false, false, cx);
        }
        if self.dual_pane {
            let secondary = self.secondary.path.clone();
            if affected.iter().any(|path| same_path(path, &secondary)) {
                self.load_secondary_directory(secondary, false, false, cx);
            }
        }
    }

    pub fn open_terminal(&mut self, cx: &mut Context<Self>) {
        let path = self.active_directory();
        let profile = terminal_profile_from_config(self.config.normalized_terminal());
        self.spawn_shell_task(
            path,
            move |dir| launch_terminal_with_profile(dir, profile),
            cx,
        );
    }

    pub fn show_properties(&mut self, cx: &mut Context<Self>) {
        let path = self
            .selected_entry()
            .map_or_else(|| self.active_directory(), |e| e.path.clone());
        self.spawn_shell_task(path, show_properties_dialog, cx);
    }

    fn spawn_shell_task(
        &mut self,
        path: PathBuf,
        action: impl FnOnce(&Path) -> OnyxResult<()> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.refuse_in_recycle_bin("That Shell action", cx) {
            return;
        }
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel::<String>();
        runtime.spawn_blocking(move || {
            if let Err(error) = action(&path) {
                let _ = tx.send(error.to_string());
            }
        });
        cx.spawn(async move |this, cx| {
            let Ok(message) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                explorer.status_message = Some(message);
                cx.notify();
            });
        })
        .detach();
    }

    // ---- Context Menu & Live Filesystem Watcher (Stage 2C) ----

    pub fn open_in_new_tab(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.tabs.new_tab(path.clone());
        self.sort_spec = self
            .tabs
            .active_tab()
            .map_or_else(SortSpec::default, |t| t.sort);
        self.load_directory(path, false, true, cx);
    }

    pub fn open_item_context_menu(
        &mut self,
        idx: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = self.active_pane;
        if self.pane_shows_recycle_bin(pane) {
            let Some(entry) = self.pane_entries(pane).get(idx).cloned() else {
                return;
            };
            self.select_entry_in(pane, idx, cx);
            let can_restore = self.active_operation.is_none()
                && self
                    .recycle_items
                    .iter()
                    .find(|item| item.shell_path == entry.path)
                    .is_some_and(can_restore_recycle_item);
            self.context_menu = Some(ContextMenuState::new(
                ContextMenuTarget::RecycleItem {
                    index: idx,
                    can_restore,
                },
                f32::from(position.x),
                f32::from(position.y),
                false,
            ));
            a11y::open_modal(self, ModalSurface::ContextMenu, 0, window, cx);
            cx.notify();
            return;
        }
        let Some(entry) = self.pane_entries(pane).get(idx).cloned() else {
            return;
        };
        let is_dir = entry.is_dir();
        if !self.pane_is_selected(pane, idx) {
            self.select_entry_in(pane, idx, cx);
        }
        self.context_menu = Some(ContextMenuState::new(
            ContextMenuTarget::Item {
                index: idx,
                path: entry.path,
                is_dir,
            },
            f32::from(position.x),
            f32::from(position.y),
            self.can_paste,
        ));
        a11y::open_modal(self, ModalSurface::ContextMenu, 0, window, cx);
        cx.notify();
    }

    pub fn open_background_context_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_recycle_bin_mode() {
            self.context_menu = Some(ContextMenuState::new(
                ContextMenuTarget::RecycleBackground {
                    has_items: self.can_empty_recycle_bin(),
                },
                f32::from(position.x),
                f32::from(position.y),
                false,
            ));
            a11y::open_modal(self, ModalSurface::ContextMenu, 0, window, cx);
            cx.notify();
            return;
        }
        let active_pane = self.active_pane;
        let has_override = self.pane_has_folder_override(active_pane);
        self.context_menu = Some(ContextMenuState::new(
            ContextMenuTarget::Background {
                dir_path: self.active_directory(),
                pane: active_pane,
                has_folder_override: has_override,
            },
            f32::from(position.x),
            f32::from(position.y),
            self.can_paste,
        ));
        a11y::open_modal(self, ModalSurface::ContextMenu, 0, window, cx);
        cx.notify();
    }

    pub fn close_context_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.context_menu.take().is_some() {
            a11y::close_modal(self, ModalSurface::ContextMenu, window, cx);
            cx.notify();
        }
    }

    pub fn execute_context_menu_action(
        &mut self,
        action: ContextMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.context_menu.take() else {
            return;
        };
        a11y::close_modal(self, ModalSurface::ContextMenu, window, cx);
        cx.notify();

        match (action, state.target) {
            (ContextMenuAction::Open, ContextMenuTarget::Item { index, .. }) => {
                self.activate_entry(index, window, cx);
            }
            (
                ContextMenuAction::OpenInNewTab,
                ContextMenuTarget::Item {
                    path, is_dir: true, ..
                },
            ) => {
                self.open_in_new_tab(path, cx);
            }
            (ContextMenuAction::OpenWith, ContextMenuTarget::Item { path, .. }) => {
                self.spawn_shell_task(path, open_with_dialog, cx);
            }
            (ContextMenuAction::Cut, ContextMenuTarget::Item { .. }) => {
                self.cut_selection(cx);
            }
            (ContextMenuAction::Copy, ContextMenuTarget::Item { .. }) => {
                self.copy_selection(cx);
            }
            (ContextMenuAction::Paste, ContextMenuTarget::Item { path, is_dir, .. }) => {
                let destination = if is_dir {
                    path
                } else {
                    self.active_directory()
                };
                self.initiate_paste(destination, cx);
            }
            (ContextMenuAction::Paste, ContextMenuTarget::Background { dir_path, .. }) => {
                self.initiate_paste(dir_path, cx);
            }
            (ContextMenuAction::CopyPath, ContextMenuTarget::Item { path, .. }) => {
                let display = normalize_display_path(&path);
                cx.write_to_clipboard(ClipboardItem::new_string(display));
                self.status_message = Some("Copied path to clipboard.".to_string());
                cx.notify();
            }
            (ContextMenuAction::Rename, ContextMenuTarget::Item { .. }) => {
                self.prompt_rename(window, cx);
            }
            (ContextMenuAction::BatchRename, ContextMenuTarget::Item { .. }) => {
                self.open_batch_rename(window, cx);
            }
            (ContextMenuAction::Duplicate, ContextMenuTarget::Item { path, .. }) => {
                self.start_operation(FileOperation::Duplicate(path), cx);
            }
            (ContextMenuAction::CompressZip, ContextMenuTarget::Item { .. }) => {
                self.compress_selection_to_zip(cx);
            }
            (ContextMenuAction::Compress7z, ContextMenuTarget::Item { .. }) => {
                self.compress_selection_to_7z(cx);
            }
            (ContextMenuAction::ToggleTag(tag), ContextMenuTarget::Item { .. }) => {
                self.toggle_tag_on_selection(tag, cx);
            }
            (ContextMenuAction::ClearTags, ContextMenuTarget::Item { .. }) => {
                self.clear_tags_on_selection(cx);
            }
            (ContextMenuAction::OpenInTerminal, ContextMenuTarget::Item { path, is_dir, .. }) => {
                let dir = if is_dir {
                    path
                } else {
                    self.active_directory()
                };
                let profile = terminal_profile_from_config(self.config.normalized_terminal());
                self.spawn_shell_task(
                    dir,
                    move |target| launch_terminal_with_profile(target, profile),
                    cx,
                );
            }
            (ContextMenuAction::OpenInTerminal, ContextMenuTarget::Background { dir_path, .. }) => {
                let profile = terminal_profile_from_config(self.config.normalized_terminal());
                self.spawn_shell_task(
                    dir_path,
                    move |target| launch_terminal_with_profile(target, profile),
                    cx,
                );
            }
            (ContextMenuAction::Properties, ContextMenuTarget::Item { path, .. }) => {
                self.spawn_shell_task(path, show_properties_dialog, cx);
            }
            (ContextMenuAction::Properties, ContextMenuTarget::Background { dir_path, .. }) => {
                self.spawn_shell_task(dir_path, show_properties_dialog, cx);
            }
            (ContextMenuAction::RecycleBin, ContextMenuTarget::Item { .. }) => {
                self.recycle_selection(cx);
            }
            (ContextMenuAction::Restore, ContextMenuTarget::RecycleItem { index, .. }) => {
                self.restore_recycle_item_at(index, cx);
            }
            (ContextMenuAction::EmptyRecycleBin, ContextMenuTarget::RecycleBackground { .. }) => {
                self.prompt_empty_recycle_bin(window, cx);
            }
            (ContextMenuAction::NewFolder, ContextMenuTarget::Background { dir_path, .. }) => {
                self.open_prompt(
                    PromptKind::NewFolder(dir_path),
                    "New folder",
                    "Enter a name for the folder.",
                    "",
                    "Create",
                    window,
                    cx,
                );
            }
            (ContextMenuAction::ToggleColumn(pane, col), _) => {
                self.toggle_column_in(pane, col, cx);
            }
            (ContextMenuAction::MoveColumnLeft(pane, col), _) => {
                self.move_column_in(pane, col, true, cx);
            }
            (ContextMenuAction::MoveColumnRight(pane, col), _) => {
                self.move_column_in(pane, col, false, cx);
            }
            (ContextMenuAction::ResetColumnWidths(pane), _) => {
                self.reset_column_widths_in(pane, cx);
            }
            (ContextMenuAction::ResetFolderView(pane), _) => {
                self.reset_folder_view_in(pane, cx);
            }
            (ContextMenuAction::Refresh, _) => {
                self.refresh(cx);
            }
            (ContextMenuAction::CalculateFolderSizes, target) => {
                let target_pane = match target {
                    ContextMenuTarget::Background { pane, .. } => pane,
                    _ => self.active_pane,
                };
                self.queue_folder_sizes_for_pane(target_pane, true, cx);
                self.status_message = Some("Calculating folder sizes...".to_string());
                cx.notify();
            }
            (ContextMenuAction::ShowMoreOptions, target) => {
                let paths = match target {
                    ContextMenuTarget::Item { path, .. } => vec![path],
                    ContextMenuTarget::Background { dir_path, .. } => vec![dir_path],
                    ContextMenuTarget::ColumnHeader { .. }
                    | ContextMenuTarget::RecycleItem { .. }
                    | ContextMenuTarget::RecycleBackground { .. } => return,
                };
                self.trigger_native_shell_menu(paths, window, cx);
            }
            _ => {}
        }
    }

    fn trigger_native_shell_menu(
        &mut self,
        paths: Vec<PathBuf>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(hwnd) = extract_window_hwnd(window) else {
            self.status_message = Some("Unable to resolve native window handle.".to_string());
            cx.notify();
            return;
        };

        let affected_dir = self.active_directory();
        let (tx, rx) = oneshot::channel::<Result<(), String>>();

        // `onyx_windows::show_context_menu` requires a fresh STA thread with no prior MTA init.
        let spawn_res = std::thread::Builder::new()
            .name("onyx-shell-context-menu".to_string())
            .spawn(move || {
                let res = show_context_menu(hwnd, &paths).map_err(|err| err.to_string());
                let _ = tx.send(res);
            });

        if let Err(err) = spawn_res {
            self.status_message = Some(format!("Failed to launch native menu: {err}"));
            cx.notify();
            return;
        }

        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                match result {
                    Ok(()) => {
                        explorer.invalidate_path_caches(&affected_dir);
                        if same_path(&affected_dir, explorer.current_path()) {
                            explorer.load_directory(affected_dir, false, false, cx);
                        } else if explorer.dual_pane
                            && same_path(&affected_dir, &explorer.secondary.path)
                        {
                            explorer.load_secondary_directory(affected_dir, false, false, cx);
                        }
                    }
                    Err(message) => {
                        explorer.status_message = Some(message);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_tree_subtree(&mut self, pane: PaneId, subdir: PathBuf, cx: &mut Context<Self>) {
        let (gen_val, parent_cancel) = match pane {
            PaneId::Primary => {
                self.tree_generation = self.tree_generation.next();
                let next_gen = self.tree_generation;
                if self
                    .tree_state
                    .begin_subtree_refresh(&subdir, next_gen)
                    .is_none()
                {
                    return;
                }
                (next_gen, self.cancel_token.clone())
            }
            PaneId::Secondary => {
                self.secondary.tree_generation = self.secondary.tree_generation.next();
                let next_gen = self.secondary.tree_generation;
                if self
                    .secondary
                    .tree_state
                    .begin_subtree_refresh(&subdir, next_gen)
                    .is_none()
                {
                    return;
                }
                (next_gen, self.secondary.cancel_token.clone())
            }
        };
        self.spawn_tree_subtree_load(pane, subdir, gen_val, parent_cancel, cx);
    }

    fn handle_watch_event(&mut self, pane: PaneId, changed_path: &Path, cx: &mut Context<Self>) {
        self.invalidate_path_caches(changed_path);
        match pane {
            PaneId::Primary => {
                if self.pane_tree_mode_active(PaneId::Primary)
                    && let Some(subdir) = self.tree_state.find_affected_expanded_dir(changed_path)
                {
                    self.tree_state.invalidate_subtree(changed_path);
                    self.refresh_tree_subtree(PaneId::Primary, subdir, cx);
                    return;
                }
                let current = self.current_path().to_path_buf();
                if (same_path(changed_path, &current) || changed_path.starts_with(&current))
                    && !self.is_loading
                {
                    self.load_directory(current, false, false, cx);
                }
            }
            PaneId::Secondary => {
                if !self.dual_pane {
                    return;
                }
                if self.pane_tree_mode_active(PaneId::Secondary)
                    && let Some(subdir) = self
                        .secondary
                        .tree_state
                        .find_affected_expanded_dir(changed_path)
                {
                    self.secondary.tree_state.invalidate_subtree(changed_path);
                    self.refresh_tree_subtree(PaneId::Secondary, subdir, cx);
                    return;
                }
                let current = self.secondary.path.clone();
                if (same_path(changed_path, &current) || changed_path.starts_with(&current))
                    && !self.secondary.is_loading
                {
                    self.load_secondary_directory(current, false, false, cx);
                }
            }
        }
    }

    // ---- Archive browser & ZIP actions (Stage 3B) ----

    /// Opens the archive browser for `path` and lists its entries asynchronously.
    pub fn open_archive_browser(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.archive_cancel.cancel();
        let cancel = CancellationToken::new();
        self.archive_cancel = cancel.clone();
        self.archive_generation = self.archive_generation.next();
        let generation = self.archive_generation;

        self.command_palette = None;
        self.settings_open = false;
        self.quick_look_open = false;
        self.context_menu = None;
        self.prompt_state = None;
        self.drag = None;
        self.archive = Some(ArchiveViewState::new(path.clone()));
        a11y::open_modal(self, ModalSurface::Archive, 1, window, cx);
        cx.notify();

        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();
        runtime.spawn(async move {
            let result = list_archive_entries(path, cancel).await;
            let _ = tx.send(result);
        });

        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                if explorer.archive_generation != generation {
                    return;
                }
                match result {
                    Ok(entries) => {
                        if let Some(archive) = &mut explorer.archive {
                            archive.apply_entries(entries);
                        }
                    }
                    Err(OnyxError::Cancelled) => return,
                    Err(err) => {
                        if let Some(archive) = &mut explorer.archive {
                            archive.apply_error(err.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn close_archive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.archive.take().is_some() {
            self.archive_cancel.cancel();
            a11y::close_modal(self, ModalSurface::Archive, window, cx);
            cx.notify();
        }
    }

    #[must_use]
    pub fn archive_is_open(&self) -> bool {
        self.archive.is_some()
    }

    /// Extracts the open archive into its own folder.
    pub fn extract_archive_here(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.archive.as_ref() else {
            return;
        };
        let archive_path = state.path.clone();
        let Some(parent) = archive_path.parent().map(Path::to_path_buf) else {
            return;
        };
        self.archive = None;
        self.archive_cancel.cancel();
        self.start_operation(
            FileOperation::ExtractArchive {
                archive_path,
                dest_dir: parent,
            },
            cx,
        );
    }

    /// Extracts the open archive into `<parent>/<stem>`.
    pub fn extract_archive_to_folder(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.archive.as_ref() else {
            return;
        };
        let archive_path = state.path.clone();
        let dest_dir = extract_folder_for(&archive_path);
        self.archive = None;
        self.archive_cancel.cancel();
        self.start_operation(
            FileOperation::ExtractArchive {
                archive_path,
                dest_dir,
            },
            cx,
        );
    }

    /// Compresses the selected item(s) into a ZIP next to them.
    pub fn compress_selection_to_zip(&mut self, cx: &mut Context<Self>) {
        self.compress_selection_with_ext("zip", cx);
    }

    /// Compresses the selected item(s) into a 7z archive next to them.
    pub fn compress_selection_to_7z(&mut self, cx: &mut Context<Self>) {
        self.compress_selection_with_ext("7z", cx);
    }

    fn compress_selection_with_ext(&mut self, format_ext: &'static str, cx: &mut Context<Self>) {
        let selected = self.selected_entries();
        if selected.is_empty() {
            self.status_message = Some("Select a file or folder to compress.".to_string());
            cx.notify();
            return;
        }
        if selected.len() == 1 && entry_is_archive(selected[0]) {
            self.status_message = Some("Archives cannot be compressed again.".to_string());
            cx.notify();
            return;
        }
        let sources: Vec<PathBuf> = selected
            .into_iter()
            .map(|entry| entry.path.clone())
            .collect();
        let current_dir = self.active_directory();
        self.start_operation(
            FileOperation::CreateArchive {
                sources,
                current_dir,
                format_ext,
            },
            cx,
        );
    }

    /// Extracts the selected archive into the active directory.
    pub fn extract_selected_archive(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        if !entry_is_archive(entry) {
            self.status_message =
                Some("Select a .zip, .tar.gz, .tgz or .7z archive first.".to_string());
            cx.notify();
            return;
        }
        let archive_path = entry.path.clone();
        let dest_dir = self.active_directory();
        self.start_operation(
            FileOperation::ExtractArchive {
                archive_path,
                dest_dir,
            },
            cx,
        );
    }

    #[must_use]
    pub fn selection_is_archive(&self) -> bool {
        self.selected_entry().is_some_and(entry_is_archive)
    }

    /// Resets the workspace layout to the defaults (`reset-layout`), mirroring
    /// Slint's `Controller::reset_layout`.
    pub fn reset_layout(&mut self, cx: &mut Context<Self>) {
        self.sidebar_visible = true;
        self.preview_visible = true;
        self.sidebar_width = onyx_config::DEFAULT_SIDEBAR_WIDTH;
        self.preview_width = None;
        self.preview_side = PreviewSide::Right;
        self.pane_split_ratio = onyx_config::DEFAULT_PANE_SPLIT_RATIO;
        self.default_columns = ColumnConfig::default();
        if !self.pane_has_folder_override(PaneId::Primary) {
            self.columns = ColumnConfig::default();
        }
        if !self.pane_has_folder_override(PaneId::Secondary) {
            self.secondary.columns = ColumnConfig::default();
        }
        self.collapsed_sidebar_groups.clear();
        // A layout the user picked explicitly wins over a session that is still
        // being restored by the bootstrap task.
        self.layout_touched = true;
        self.persist_session();
        cx.notify();
    }

    /// Extracts the selected archive into `<active dir>/<stem>`.
    pub fn extract_selection_to_folder(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        if !entry_is_archive(entry) {
            self.status_message =
                Some("Select a .zip, .tar.gz, .tgz or .7z archive first.".to_string());
            cx.notify();
            return;
        }
        let archive_path = entry.path.clone();
        let dest_dir = extract_folder_for(&archive_path);
        self.start_operation(
            FileOperation::ExtractArchive {
                archive_path,
                dest_dir,
            },
            cx,
        );
    }

    /// Opens the archive browser for the selected archive.
    pub fn browse_selected_archive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        if !entry_is_archive(entry) {
            self.status_message =
                Some("Select a .zip, .tar.gz, .tgz or .7z archive first.".to_string());
            cx.notify();
            return;
        }
        let path = entry.path.clone();
        self.open_archive_browser(path, window, cx);
    }

    // ---- Internal drag & drop (Stage 3B) ----

    /// Starts a potential drag on mouse-down; it only arms after the threshold.
    pub fn begin_drag(
        &mut self,
        source: PathBuf,
        is_dir: bool,
        origin: (f32, f32),
        cx: &mut Context<Self>,
    ) {
        if self.refuse_in_recycle_bin("Dragging recycled items", cx) {
            return;
        }
        let label = source.file_name().map_or_else(
            || source.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let selected_paths = self.selected_paths();
        let sources =
            if selected_paths.len() > 1 && selected_paths.iter().any(|p| same_path(p, &source)) {
                selected_paths
            } else {
                vec![source.clone()]
            };
        self.drag = Some(DragState::new(source, label, is_dir, origin).with_sources(sources));
        cx.notify();
    }

    /// Tracks the pointer while a drag is in flight.
    pub fn update_drag(&mut self, pointer: (f32, f32), copy: bool, cx: &mut Context<Self>) {
        let Some(drag) = &mut self.drag else {
            return;
        };
        drag.track(pointer, copy);
        if drag.armed {
            cx.notify();
        }
    }

    /// Records the drop target under the pointer while dragging.
    pub fn set_drop_hover(&mut self, target: DropTarget, cx: &mut Context<Self>) {
        let Some(drag) = &mut self.drag else {
            return;
        };
        if !drag.armed || drag.hover.as_ref() == Some(&target) {
            return;
        }
        drag.hover = Some(target);
        cx.notify();
    }

    /// Aborts the drag without touching the file system.
    pub fn cancel_drag(&mut self, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            cx.notify();
        }
    }

    /// Completes the drag: copies or moves the source(s) into the hovered folder.
    pub fn finish_drag(&mut self, cx: &mut Context<Self>) {
        let pending_collapse = self.pending_collapse_click.take();
        let Some(drag) = self.drag.take() else {
            if let Some((pane, idx)) = pending_collapse {
                self.set_single_selection(pane, idx);
                self.update_preview(cx);
                cx.notify();
            }
            return;
        };
        cx.notify();
        if !drag.armed {
            if let Some((pane, idx)) = pending_collapse {
                self.set_single_selection(pane, idx);
                self.update_preview(cx);
                cx.notify();
            }
            return;
        }
        let Some(target) = drag.hover else {
            self.status_message = Some("Drop onto a folder, tab, or the other pane.".to_string());
            cx.notify();
            return;
        };
        let destination_dir = match &target {
            DropTarget::Directory(path) => path.clone(),
            DropTarget::Pane(pane) | DropTarget::PaneRow { pane, .. } => {
                self.pane_path(*pane).to_path_buf()
            }
        };
        let mut valid_sources = Vec::with_capacity(drag.sources.len());
        let mut last_reject = None;
        for source in drag.sources {
            match validate_drop(&source, &destination_dir) {
                Ok(_) => valid_sources.push(source),
                Err(reject) => last_reject = Some(reject),
            }
        }
        if valid_sources.is_empty() {
            if let Some(reject) = last_reject {
                self.status_message = Some(reject.message().to_string());
                cx.notify();
            }
            return;
        }
        let kind = if drag.copy {
            TransferKind::Copy
        } else {
            TransferKind::Move
        };
        self.initiate_transfer(kind, valid_sources, destination_dir, false, cx);
    }

    /// Whether an internal drag is currently armed (pointer passed drag threshold).
    #[must_use]
    pub fn is_drag_armed(&self) -> bool {
        self.drag.as_ref().is_some_and(|drag| drag.armed)
    }

    /// Whether `path` is the folder currently highlighted as a drop target.
    #[must_use]
    pub fn drag_hover_is(&self, path: &Path) -> bool {
        self.drag.as_ref().is_some_and(|drag| {
            drag.armed
                && matches!(
                    drag.hover.as_ref(),
                    Some(DropTarget::Directory(hovered)) if same_path(hovered, path)
                )
        })
    }

    /// Whether a non-folder Details row is currently hovered as an insertion-line drop target.
    #[must_use]
    pub fn drag_hover_is_pane_row(&self, pane: PaneId, row_index: usize) -> bool {
        self.drag.as_ref().is_some_and(|drag| {
            drag.armed && drag.hover.as_ref() == Some(&DropTarget::PaneRow { pane, row_index })
        })
    }

    /// Whether the given pane background is the highlighted drop target.
    #[must_use]
    pub fn drag_hover_is_pane(&self, pane: PaneId) -> bool {
        self.drag.as_ref().is_some_and(|drag| {
            drag.armed
                && matches!(
                    drag.hover.as_ref(),
                    Some(DropTarget::Pane(p)) | Some(DropTarget::PaneRow { pane: p, .. }) if *p == pane
                )
        })
    }

    // ---- External drag & drop (OLE `DoDragDrop` out of the window) ----

    /// Hands the armed drag over to the shell once the pointer has left the
    /// window, so items can be dropped into Explorer, the desktop or Outlook.
    ///
    /// Callers reach this through the raw window mouse listener of
    /// [`external_drag_watcher`], because GPUI's hit-tested `on_mouse_move`
    /// handlers stop firing at the window edge. The internal drag is dropped
    /// without touching the selection, so a cancelled drop behaves like `Escape`.
    pub(crate) fn hand_drag_to_shell(
        &mut self,
        pointer: (f32, f32),
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        log_drag(format!(
            "handover pointer=({:.0},{:.0}) viewport=({:.0},{:.0}) drag={} armed={} external={}",
            pointer.0,
            pointer.1,
            self.viewport_size.0,
            self.viewport_size.1,
            self.drag.is_some(),
            self.drag.as_ref().is_some_and(|drag| drag.armed),
            self.external_drag_active,
        ));
        if !drag_drop::should_start_external_drag(
            self.drag.as_ref(),
            self.external_drag_active,
            pointer,
            self.viewport_size,
        ) {
            return;
        }
        let Some(drag) = self.drag.take() else {
            return;
        };
        cx.notify();
        // The pointer already left the client area, so the drag image is anchored
        // at the point the drag started from: that is where the held item sits.
        let drag_image = drag_image_source(window, drag.origin);
        self.start_external_drag(drag.source, drag_image, cx);
    }

    /// Handles files dropped into Onyx from Windows Explorer, the Desktop, or another
    /// application via GPUI's `ExternalPaths` drag-and-drop pipeline (`.on_drop`),
    /// targeting the active directory as fallback when dropped outside a specific pane/folder.
    pub(crate) fn handle_external_paths_drop(
        &mut self,
        paths: &ExternalPaths,
        cx: &mut Context<Self>,
    ) {
        let destination = self.active_directory();
        self.handle_external_paths_drop_to(paths, destination, cx);
    }

    /// Handles files dropped into a specific destination folder (a pane's current directory,
    /// a hovered folder row/card, a tab, or a sidebar entry).
    pub(crate) fn handle_external_paths_drop_to(
        &mut self,
        paths: &ExternalPaths,
        destination: PathBuf,
        cx: &mut Context<Self>,
    ) {
        // When Onyx itself is the active OLE drag source, releasing back inside our own
        // window cancels cleanly instead of running a self-drop or recycling the file.
        if self.external_drag_active {
            self.external_drag_returned_inside = true;
            self.external_drop = None;
            cx.notify();
            return;
        }
        if Self::is_recycle_bin_path(&destination) {
            self.status_message =
                Some("Dropping files here is not available in Recycle Bin.".to_string());
            cx.notify();
            return;
        }
        let raw_paths = paths.paths();
        if raw_paths.is_empty() {
            return;
        }
        let mut valid_sources = Vec::with_capacity(raw_paths.len());
        let mut last_reject = None;
        for path in raw_paths {
            match validate_drop(path, &destination) {
                Ok(_) => valid_sources.push(path.clone()),
                Err(reject) => last_reject = Some(reject),
            }
        }
        if valid_sources.is_empty() {
            if let Some(reject) = last_reject {
                self.status_message = Some(reject.message().to_string());
                cx.notify();
            }
            return;
        }
        // Same volume moves, another volume copies — matching Windows Explorer's CF_HDROP rule.
        let same_volume = valid_sources
            .iter()
            .all(|path| path.components().next() == destination.components().next());
        let kind = if same_volume {
            TransferKind::Move
        } else {
            TransferKind::Copy
        };
        self.initiate_transfer(kind, valid_sources, destination, false, cx);
    }

    /// Files another application drags into the window: remember them on
    /// `Entered`, follow the pointer on `Pending` and run the operation on
    /// `Submit`.
    pub(crate) fn handle_file_drop(&mut self, event: &FileDropEvent, cx: &mut Context<Self>) {
        // When Onyx itself is the active OLE drag source, dragging the item back
        // into our own window and releasing must cancel cleanly rather than running
        // a self-drop operation or letting `finish_external_drag` recycle the file.
        if self.external_drag_active {
            if matches!(event, FileDropEvent::Submit { .. }) {
                self.external_drag_returned_inside = true;
                self.external_drop = None;
                cx.notify();
            }
            return;
        }
        match event {
            FileDropEvent::Entered { position, paths } => {
                let paths = paths.paths().to_vec();
                if paths.is_empty() {
                    return;
                }
                self.external_drop = Some(ExternalDropIn {
                    paths,
                    position: (f32::from(position.x), f32::from(position.y)),
                });
                self.status_message = Some("Drop the files to add them here.".to_string());
                cx.notify();
            }
            FileDropEvent::Pending { position } => {
                if let Some(drop) = self.external_drop.as_mut() {
                    drop.position = (f32::from(position.x), f32::from(position.y));
                    cx.notify();
                }
            }
            FileDropEvent::Submit { .. } => {
                let Some(drop) = self.external_drop.take() else {
                    return;
                };
                let destination = self.active_directory();
                // Same volume moves, another volume copies - the Windows rule the
                // shell applies for `CF_HDROP` drops.
                let same_volume = drop
                    .paths
                    .iter()
                    .all(|path| path.components().next() == destination.components().next());
                let kind = if same_volume {
                    TransferKind::Move
                } else {
                    TransferKind::Copy
                };
                self.initiate_transfer(kind, drop.paths, destination, false, cx);
            }
            FileDropEvent::Exited | FileDropEvent::Ended => {
                if self.external_drop.take().is_some() {
                    self.status_message = None;
                    cx.notify();
                }
            }
        }
    }

    /// Schedules the synchronous OLE `DoDragDrop` loop for one dragged item on the
    /// UI STA thread *outside* the active `MouseMoveEvent` / `Entity::update` borrow.
    ///
    /// Running `DoDragDrop` directly inside `Entity::update` leaves `App` and
    /// `OnyxExplorer` mutably borrowed while OLE pumps a nested Win32 message loop;
    /// dragging the item back over Onyx then re-enters GPUI's `IDropTarget` and
    /// panics with `BorrowMutError`. Deferring via `cx.spawn` runs `DoDragDrop` on
    /// the same UI STA thread (so `ReleaseCapture` and mouse capture work) with zero
    /// `App` borrows held.
    fn start_external_drag(
        &mut self,
        source: PathBuf,
        drag_image: Option<DragImageSource>,
        cx: &mut Context<Self>,
    ) {
        if self.external_drag_active {
            return;
        }
        self.external_drag_active = true;
        self.external_drag_returned_inside = false;
        self.status_message = Some("Drag the selection into another application.".to_string());
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = start_external_file_drag(std::slice::from_ref(&source), drag_image)
                .map_err(|err| err.to_string());
            let _ = this.update(cx, |explorer, cx| {
                explorer.finish_external_drag(result, &source, cx);
            });
        })
        .detach();
    }

    /// Reports the OLE outcome and keeps the panes in sync with the shell.
    fn finish_external_drag(
        &mut self,
        result: Result<DragOutcome, String>,
        source: &Path,
        cx: &mut Context<Self>,
    ) {
        self.external_drag_active = false;
        let returned_inside = std::mem::take(&mut self.external_drag_returned_inside);
        let source_still_exists = source.exists();
        log_drag(format!(
            "finished source={} outcome={:?} returned_inside={} still_exists={}",
            source.display(),
            result.as_ref().map(|outcome| format!("{outcome:?}")),
            returned_inside,
            source_still_exists,
        ));
        let mut affected = Vec::new();
        add_parent(&mut affected, source);

        let (should_refresh, message) =
            resolve_external_drag_outcome(result, returned_inside, source_still_exists);
        if should_refresh {
            self.refresh_affected_paths(&affected, cx);
        }
        self.status_message = Some(message);
        cx.notify();
    }

    // ---- Command Palette & Settings overlays (Stage 3A) ----

    /// Reports whether a blocking overlay owns the keyboard right now.
    #[must_use]
    /// Modal surface that currently owns the keyboard, in key-routing order.
    pub(crate) fn active_modal_surface(&self) -> Option<ModalSurface> {
        if self.context_menu.is_some() {
            Some(ModalSurface::ContextMenu)
        } else if self.conflict_dialog.is_some() {
            Some(ModalSurface::Conflict)
        } else if self.network_connect_dialog.is_some() {
            Some(ModalSurface::NetworkConnect)
        } else if self.prompt_state.is_some() {
            Some(ModalSurface::Prompt)
        } else if self.command_palette.is_some() {
            Some(ModalSurface::Palette)
        } else if self.archive.is_some() {
            Some(ModalSurface::Archive)
        } else if self.settings_open {
            Some(ModalSurface::Settings)
        } else if self.quick_look_open {
            Some(ModalSurface::QuickLook)
        } else {
            None
        }
    }

    pub fn overlay_open(&self) -> bool {
        self.command_palette.is_some()
            || self.settings_open
            || self.batch_rename.is_some()
            || self.network_connect_dialog.is_some()
            || self.archive_is_open()
            || self.conflict_dialog.is_some()
    }

    pub fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.prompt_state = None;
        self.settings_open = false;
        self.batch_rename = None;
        self.quick_look_open = false;
        a11y::remember_modal_focus(self, ModalSurface::Palette, window, cx);
        let palette_input = self.ensure_palette_input(window, cx);
        palette_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        self.command_palette = Some(CommandPaletteState::new(palette_input));
        self.ui_anim.trigger_modal_open();
        cx.notify();
    }

    pub fn close_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(mut palette) = self.command_palette.take() {
            // A palette file search dies with the modal that asked for it.
            palette.search.cancel();
            a11y::close_modal(self, ModalSurface::Palette, window, cx);
            cx.notify();
        }
    }

    pub fn toggle_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.command_palette.is_some() {
            self.close_command_palette(window, cx);
        } else {
            self.open_command_palette(window, cx);
        }
    }

    fn on_palette_query_changed(&mut self, query: String, cx: &mut Context<Self>) {
        let mode = {
            let Some(palette) = self.command_palette.as_mut() else {
                return;
            };
            palette.filter.set_query(query);
            palette_mode(&palette.filter.query)
        };
        match mode {
            PaletteMode::Files => {
                let text = self
                    .command_palette
                    .as_ref()
                    .map_or_else(String::new, |palette| {
                        file_search_query(&palette.filter.query).to_string()
                    });
                self.start_palette_search(text, cx);
            }
            PaletteMode::Commands => {
                if let Some(palette) = self.command_palette.as_mut() {
                    palette.search.cancel();
                }
                cx.notify();
            }
        }
    }

    /// Runs the indexed file search of the palette's `?` mode. Every keystroke
    /// restarts the run under a new generation, so stale hits never render.
    fn start_palette_search(&mut self, text: String, cx: &mut Context<Self>) {
        if !self.indexed_search {
            if let Some(palette) = self.command_palette.as_mut() {
                palette.search.fail(
                    "Indexed search is off. Use the `index` command to enable it.".to_string(),
                );
            }
            cx.notify();
            return;
        }
        let Some(palette) = self.command_palette.as_mut() else {
            return;
        };
        if text.trim().is_empty() {
            palette.search.cancel();
            cx.notify();
            return;
        }
        let (generation, cancel) = palette.search.run.restart(text.clone());
        palette.search.hits.clear();
        palette.search.selected = 0;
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
                true,
                tx,
            )
            .await;
        });
        cx.spawn(async move |this, cx| {
            while let Some(event) = rx.recv().await {
                let keep_going = this
                    .update(cx, |explorer, cx| {
                        explorer.handle_palette_search_event(event, cx)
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

    fn handle_palette_search_event(
        &mut self,
        event: SearchStreamEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let show_system = self.config.show_system;
        let Some(palette) = self.command_palette.as_mut() else {
            return false;
        };
        match event {
            SearchStreamEvent::Batch {
                generation,
                results,
            } => {
                let Some(hits) = palette.search.run.accept_batch(generation, results) else {
                    return false;
                };
                let filtered: Vec<FileEntry> = hits
                    .into_iter()
                    .filter(|entry| show_system || !entry.attributes.system)
                    .collect();
                if !filtered.is_empty() {
                    palette.search.append_hits(filtered);
                }
                cx.notify();
                true
            }
            SearchStreamEvent::Finished {
                generation,
                outcome,
            } => {
                if !palette.search.run.finish_stream(generation, outcome) {
                    return false;
                }
                cx.notify();
                false
            }
        }
    }

    fn palette_selected_id(&self) -> Option<&'static str> {
        self.command_palette
            .as_ref()
            .and_then(|palette| palette.filter.selected_id())
    }

    pub fn palette_move_focus(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(palette) = self.command_palette.as_mut() else {
            return;
        };
        if palette_mode(&palette.filter.query) == PaletteMode::Files {
            palette.search.move_focus(delta);
        } else {
            palette.filter.move_focus(delta);
        }
        cx.notify();
    }

    /// Enter in the palette: runs the focused command, or opens the focused hit.
    pub fn activate_palette_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let files_mode = self
            .command_palette
            .as_ref()
            .is_some_and(|palette| palette_mode(&palette.filter.query) == PaletteMode::Files);
        if files_mode {
            let hit = self
                .command_palette
                .as_ref()
                .and_then(|palette| palette.search.selected_hit().cloned());
            self.close_command_palette(window, cx);
            if let Some(entry) = hit {
                self.reveal_entry(entry, window, cx);
            }
        } else if let Some(id) = self.palette_selected_id() {
            self.run_palette_command(id, window, cx);
        }
    }

    /// Closes the palette and runs the command with `id`.
    /// Opens the palette file hit at `index`, used by mouse clicks on a row.
    pub fn open_palette_hit(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(palette) = self.command_palette.as_mut() {
            palette.search.selected = index;
        }
        self.activate_palette_selection(window, cx);
    }

    pub fn run_palette_command(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.close_command_palette(window, cx);
        match id {
            "settings" => self.open_settings(window, cx),
            "quit" => self.quit_app(cx),
            "new-tab" => self.new_pane_tab(self.active_pane, cx),
            "close-tab" => {
                if self.dual_pane && self.active_pane == PaneId::Secondary {
                    if let Some(tab) = self.secondary.tabs.active_tab() {
                        self.close_pane_tab(PaneId::Secondary, tab.id, cx);
                    }
                } else {
                    self.close_tab(None, cx);
                }
            }
            "move-tab-pane" => self.move_tab_to_other_pane(None, cx),
            "refresh" => self.refresh(cx),
            "up" => self.go_up(cx),
            "go-home" => self.navigate_known_folder(KnownFolderKind::Home, cx),
            "go-downloads" => self.navigate_known_folder(KnownFolderKind::Downloads, cx),
            "go-desktop" => self.navigate_known_folder(KnownFolderKind::Desktop, cx),
            "go-documents" => self.navigate_known_folder(KnownFolderKind::Documents, cx),
            "go-top" => self.jump_selection_edge(false, cx),
            "go-bottom" => self.jump_selection_edge(true, cx),
            "favorite" => self.toggle_favorite(cx),
            "quick-look" => self.toggle_quick_look(window, cx),
            "theme" => self.toggle_theme(window, cx),
            "view-mode" => self.toggle_view_mode(cx),
            "group-by" => self.cycle_group_by(cx),
            "hidden" => self.set_show_hidden(!self.show_hidden, cx),
            "system-files" => self.set_show_system(!self.config.show_system, cx),
            "sidebar" => self.toggle_sidebar(cx),
            "dual" => self.toggle_dual_pane(cx),
            "swap-panes" => self.swap_panes(cx),
            "preview" => self.set_preview_visible(!self.preview_visible, cx),
            "preview-side" => self.toggle_preview_side(cx),
            "folder-sizes" => {
                let next = match self.folder_size_mode {
                    FolderSizeMode::Auto => FolderSizeMode::OnDemand,
                    FolderSizeMode::OnDemand => FolderSizeMode::Off,
                    FolderSizeMode::Off => FolderSizeMode::Auto,
                };
                self.set_folder_size_mode(next, cx);
            }
            "toggle-flatten" => self.toggle_flatten_mode(cx),
            "calculate-folder-sizes" => self.calculate_folder_sizes_now(cx),
            "trim-memory" => {
                self.trim_idle_memory(true, cx);
                self.status_message = Some("Trimmed idle memory and caches.".to_string());
                cx.notify();
            }
            "new-folder" => self.prompt_new_folder(window, cx),
            "rename" => self.prompt_rename(window, cx),
            "batch-rename" => self.open_batch_rename(window, cx),
            "duplicate" => self.duplicate_selection(cx),
            "copy" => self.copy_selection(cx),
            "cut" => self.cut_selection(cx),
            "paste" => self.paste(cx),
            "recycle" => self.recycle_selection(cx),
            "copy-path" => self.copy_active_path(cx),
            "properties" => self.show_properties(cx),
            "terminal" => self.open_terminal(cx),
            "reset-layout" => self.reset_layout(cx),
            "reset-folder-view" => self.reset_folder_view_in(self.active_pane, cx),
            "collapse-all-tree" => self.collapse_all_tree_folders(cx),
            "connect-network" => self.open_network_connect_dialog(window, cx),
            "compress-zip" => self.compress_selection_to_zip(cx),
            "compress-7z" => self.compress_selection_to_7z(cx),
            "extract-here" => self.extract_selected_archive(cx),
            "extract-to-folder" => self.extract_selection_to_folder(cx),
            "browse-archive" => self.browse_selected_archive(window, cx),
            "tag-red" => self.toggle_tag_on_selection(FileTag::Red, cx),
            "tag-orange" => self.toggle_tag_on_selection(FileTag::Orange, cx),
            "tag-yellow" => self.toggle_tag_on_selection(FileTag::Yellow, cx),
            "tag-green" => self.toggle_tag_on_selection(FileTag::Green, cx),
            "tag-blue" => self.toggle_tag_on_selection(FileTag::Blue, cx),
            "tag-purple" => self.toggle_tag_on_selection(FileTag::Purple, cx),
            "tag-gray" => self.toggle_tag_on_selection(FileTag::Gray, cx),
            "tag-clear" => self.clear_tags_on_selection(cx),
            "index" => self.toggle_indexed_search(cx),
            "index-rebuild" => self.rebuild_index(cx),
            _ => {}
        }
    }

    /// Copies the active directory or the selected item's path to the clipboard.
    pub fn copy_active_path(&mut self, cx: &mut Context<Self>) {
        let path = self
            .selected_entry()
            .map_or_else(|| self.active_directory(), |entry| entry.path.clone());
        cx.write_to_clipboard(ClipboardItem::new_string(normalize_display_path(&path)));
        self.status_message = Some("Copied path to clipboard.".to_string());
        cx.notify();
    }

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
        let (tx, rx) = tokio::sync::oneshot::channel();
        runtime.spawn_blocking(move || {
            let store = match existing_store {
                Some(s) => Some(s),
                None => MetadataStore::open(&meta_db_path).ok().map(Arc::new),
            };
            let Some(store) = store else {
                return;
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
            let _ = tx.send((store, updated_entries, counts, added, removed));
        });

        cx.spawn(async move |this, cx| {
            let Ok((store, updated_entries, counts, added, removed)) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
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
                    explorer.open_tag_view(tag, cx);
                } else {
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
        let (tx, rx) = tokio::sync::oneshot::channel();
        runtime.spawn_blocking(move || {
            let store = match existing_store {
                Some(s) => Some(s),
                None => MetadataStore::open(&meta_db_path).ok().map(Arc::new),
            };
            let Some(store) = store else {
                return;
            };
            for path in &paths {
                let _ = store.clear_tags_for_path(path);
            }
            let cleared_keys: Vec<String> = paths.iter().map(|p| tag_key(p)).collect();
            let counts = store
                .tag_counts()
                .map(raw_tag_counts_to_map)
                .unwrap_or_default();
            let _ = tx.send((store, cleared_keys, counts));
        });

        cx.spawn(async move |this, cx| {
            let Ok((store, cleared_keys, counts)) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                explorer.metadata_store = Some(store);
                for key in cleared_keys {
                    explorer.entry_tags.remove(&key);
                }
                explorer.tag_counts = counts;
                explorer.status_message = Some("Cleared tags on selection.".to_string());
                if let Some(active) = explorer.active_tag_filter() {
                    explorer.open_tag_view(active, cx);
                } else {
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
        let (tx, rx) = tokio::sync::oneshot::channel();
        runtime.spawn_blocking(move || {
            let store = match existing_store {
                Some(s) => Some(s),
                None => MetadataStore::open(&meta_db_path).ok().map(Arc::new),
            };
            let Some(store) = store else {
                return;
            };
            let tagged_paths = store.paths_with_tag(tag.id()).unwrap_or_default();
            let mut entries = Vec::with_capacity(tagged_paths.len());
            for path in tagged_paths {
                if let Some(entry) = file_entry_from_disk_path(&path) {
                    entries.push(entry);
                }
            }
            let counts = store
                .tag_counts()
                .map(raw_tag_counts_to_map)
                .unwrap_or_default();
            let _ = tx.send((store, entries, counts));
        });

        cx.spawn(async move |this, cx| {
            let Ok((store, mut entries, counts)) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                if explorer.generation != generation {
                    return;
                }
                explorer.is_loading = false;
                explorer.metadata_store = Some(store);
                explorer.tag_counts = counts;
                sort_entries(&mut entries, explorer.sort_spec);
                let total = entries.len();
                explorer.all_entries = entries;
                explorer.apply_filter_and_sort();
                explorer.queue_entry_icons(cx);
                explorer.queue_thumbnails(cx);
                explorer.refresh_tags_for_visible_entries(cx);
                explorer.update_preview(cx);
                explorer.status_message =
                    Some(format!("Showing {total} item(s) tagged {}.", tag.label()));
                cx.notify();
            });
        })
        .detach();
    }

    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_command_palette(window, cx);
        self.context_menu = None;
        self.prompt_state = None;
        self.batch_rename = None;
        self.quick_look_open = false;
        self.settings_open = true;
        self.ui_anim.trigger_modal_open();
        // Start on the first settings control; the header close affordances are
        // reachable with Shift+Tab.
        a11y::open_modal(self, ModalSurface::Settings, 2, window, cx);
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();
        runtime.spawn_blocking(move || {
            let _ = tx.send((
                onyx_windows::is_default_file_manager(),
                onyx_windows::is_launch_at_startup(),
            ));
        });
        cx.spawn(async move |this, cx| {
            if let Ok((is_default, launch_at_startup)) = rx.await {
                let _ = this.update(cx, |explorer, cx| {
                    let mut changed = false;
                    if explorer.is_default_file_manager != is_default {
                        explorer.is_default_file_manager = is_default;
                        changed = true;
                    }
                    if explorer.launch_at_startup != launch_at_startup {
                        explorer.launch_at_startup = launch_at_startup;
                        changed = true;
                    }
                    if changed {
                        cx.notify();
                    }
                });
            }
        })
        .detach();
        cx.notify();
    }

    pub fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open {
            self.settings_open = false;
            self.capturing_hotkey_for = None;
            a11y::close_modal(self, ModalSurface::Settings, window, cx);
            cx.notify();
        }
    }

    pub fn start_hotkey_capture(&mut self, command_id: String, cx: &mut Context<Self>) {
        self.capturing_hotkey_for = Some(command_id);
        cx.notify();
    }

    pub fn reset_single_hotkey(&mut self, command_id: &str, cx: &mut Context<Self>) {
        self.capturing_hotkey_for = None;
        self.config.keybindings.clear_override(command_id);
        self.persist_config();
        self.status_message = Some(format!("Reset shortcut for {command_id}."));
        cx.notify();
    }

    pub fn reset_all_hotkeys(&mut self, cx: &mut Context<Self>) {
        self.capturing_hotkey_for = None;
        self.config.keybindings.reset_all();
        self.persist_config();
        self.status_message = Some("Restored default keyboard shortcuts.".to_string());
        cx.notify();
    }

    fn navigate_known_folder(&mut self, kind: KnownFolderKind, cx: &mut Context<Self>) {
        let target = self
            .known_folders
            .iter()
            .find(|kf| kf.kind == kind)
            .map(|kf| kf.path.clone())
            .or_else(|| match kind {
                KnownFolderKind::Home => dirs::home_dir(),
                KnownFolderKind::Downloads => dirs::download_dir(),
                KnownFolderKind::Desktop => dirs::desktop_dir(),
                KnownFolderKind::Documents => dirs::document_dir(),
                KnownFolderKind::Pictures => dirs::picture_dir(),
                KnownFolderKind::Music => dirs::audio_dir(),
                KnownFolderKind::Videos => dirs::video_dir(),
            });
        if let Some(path) = target {
            self.navigate_pane(self.active_pane, path, cx);
        }
    }

    fn jump_selection_edge(&mut self, to_bottom: bool, cx: &mut Context<Self>) {
        let pane = self.active_pane;
        let count = self.pane_entries(pane).len();
        if count == 0 {
            return;
        }
        let idx = if to_bottom { count - 1 } else { 0 };
        self.set_single_selection(pane, idx);
        if self.pane_view_mode(pane) != ViewMode::Grid {
            self.reveal_list_row(pane, idx, cx);
        }
        self.update_preview(cx);
        cx.notify();
    }

    pub fn open_batch_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refuse_in_recycle_bin("Renaming recycled items", cx) {
            return;
        }
        if self.active_operation.is_some() {
            self.status_message = Some("A file operation is already in progress.".to_string());
            cx.notify();
            return;
        }
        let sources = self.selected_paths();
        if sources.is_empty() {
            self.status_message = Some("Select one or more items to batch rename.".to_string());
            cx.notify();
            return;
        }

        self.close_command_palette(window, cx);
        self.context_menu = None;
        self.prompt_state = None;
        self.settings_open = false;
        self.quick_look_open = false;

        let find_input = cx.new(|cx| InputState::new(window, cx).placeholder("Text to find..."));
        let replace_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Replacement text..."));
        let prefix_input = cx.new(|cx| InputState::new(window, cx).placeholder("Prefix..."));
        let suffix_input = cx.new(|cx| InputState::new(window, cx).placeholder("Suffix..."));

        let wire =
            |entity: &Entity<InputState>, field: usize, cx: &mut Context<Self>| -> Subscription {
                cx.subscribe_in(
                    entity,
                    window,
                    move |explorer, state, ev: &InputEvent, window, cx| match ev {
                        InputEvent::Change => {
                            let value = state.read(cx).value().to_string();
                            explorer.update_batch_rename_text(field, value, cx);
                        }
                        InputEvent::PressEnter { .. } => {
                            explorer.submit_batch_rename(window, cx);
                        }
                        InputEvent::Focus | InputEvent::Blur => {}
                    },
                )
            };

        let subs = vec![
            wire(&find_input, 0, cx),
            wire(&replace_input, 1, cx),
            wire(&prefix_input, 2, cx),
            wire(&suffix_input, 3, cx),
        ];

        let rule = BatchRenameRule::default();
        let preview = preview_batch_rename(&sources, &rule);
        find_input.update(cx, |input, cx| input.focus(window, cx));
        self.batch_rename = Some(BatchRenameState {
            sources,
            rule,
            preview,
            find_input,
            replace_input,
            prefix_input,
            suffix_input,
            _subs: subs,
        });
        self.ui_anim.trigger_modal_open();
        cx.notify();
    }

    pub fn close_batch_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.batch_rename.take().is_some() {
            self.focus_active_pane(window, cx);
            cx.notify();
        }
    }

    fn update_batch_rename_text(&mut self, field: usize, value: String, cx: &mut Context<Self>) {
        let Some(state) = self.batch_rename.as_mut() else {
            return;
        };
        match field {
            0 => state.rule.find = value,
            1 => state.rule.replace = value,
            2 => state.rule.prefix = value,
            3 => state.rule.suffix = value,
            _ => return,
        }
        state.preview = preview_batch_rename(&state.sources, &state.rule);
        cx.notify();
    }

    pub fn set_batch_rename_case(&mut self, case: CaseTransform, cx: &mut Context<Self>) {
        if let Some(state) = self.batch_rename.as_mut() {
            state.rule.case_transform = case;
            state.preview = preview_batch_rename(&state.sources, &state.rule);
            cx.notify();
        }
    }

    pub fn toggle_batch_rename_numbering(&mut self, cx: &mut Context<Self>) {
        if let Some(state) = self.batch_rename.as_mut() {
            state.rule.numbering_start = if state.rule.numbering_start.is_some() {
                None
            } else {
                Some(1)
            };
            state.rule.numbering_pad = 2;
            state.preview = preview_batch_rename(&state.sources, &state.rule);
            cx.notify();
        }
    }

    pub fn toggle_batch_rename_include_ext(&mut self, cx: &mut Context<Self>) {
        if let Some(state) = self.batch_rename.as_mut() {
            state.rule.include_extension = !state.rule.include_extension;
            state.preview = preview_batch_rename(&state.sources, &state.rule);
            cx.notify();
        }
    }

    pub fn toggle_batch_rename_case_sensitive(&mut self, cx: &mut Context<Self>) {
        if let Some(state) = self.batch_rename.as_mut() {
            state.rule.case_sensitive = !state.rule.case_sensitive;
            state.preview = preview_batch_rename(&state.sources, &state.rule);
            cx.notify();
        }
    }

    pub fn toggle_batch_rename_regex(&mut self, cx: &mut Context<Self>) {
        if let Some(state) = self.batch_rename.as_mut() {
            state.rule.use_regex = !state.rule.use_regex;
            state.preview = preview_batch_rename(&state.sources, &state.rule);
            cx.notify();
        }
    }

    pub fn insert_batch_rename_token(
        &mut self,
        token: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.batch_rename.as_mut() else {
            return;
        };
        let mut next = state.rule.suffix.clone();
        next.push_str(token);
        state.rule.suffix = next.clone();
        state.preview = preview_batch_rename(&state.sources, &state.rule);
        let suffix_input = state.suffix_input.clone();
        suffix_input.update(cx, |input, cx| {
            input.set_value(next, window, cx);
        });
        cx.notify();
    }

    pub fn submit_batch_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.batch_rename.as_ref() else {
            return;
        };
        if state.preview.iter().any(|item| item.error.is_some()) {
            return;
        }
        let pairs: Vec<(PathBuf, String)> = state
            .preview
            .iter()
            .filter(|item| item.changed)
            .map(|item| (item.source.clone(), item.new_name.clone()))
            .collect();
        if pairs.is_empty() {
            return;
        }
        self.batch_rename = None;
        self.focus_active_pane(window, cx);
        self.start_operation(FileOperation::BatchRename(pairs), cx);
    }

    pub fn toggle_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open {
            self.close_settings(window, cx);
        } else {
            self.open_settings(window, cx);
        }
    }

    // ---- Settings setters (apply immediately, persist atomically) ----

    pub fn set_theme_mode(&mut self, mode: ThemeMode, window: &mut Window, cx: &mut Context<Self>) {
        self.config.theme = mode;
        self.theme.dark_mode = settings_overlay::resolve_dark_mode(mode);
        self.theme.oled_mode = settings_overlay::resolve_oled_mode(mode);
        self.theme.palette = crate::theme::palette_for_mode(mode);
        if let Some(rgb_val) = self
            .config
            .accent_hex
            .as_deref()
            .and_then(crate::theme::parse_accent_hex)
        {
            self.theme.accent_rgb = rgb_val;
        } else if self.theme.is_celestial() {
            self.theme.accent_rgb = crate::theme::resolve_theme_accent_rgb(mode, None);
        } else {
            let runtime = Arc::clone(&self.runtime);
            let (tx, rx) = oneshot::channel();
            runtime.spawn_blocking(move || {
                let _ = tx.send(crate::theme::resolve_theme_accent_rgb(mode, None));
            });
            cx.spawn(async move |this, cx| {
                if let Ok(rgb_val) = rx.await {
                    let _ = this.update(cx, |explorer, cx| {
                        if explorer.config.accent_hex.is_none() && explorer.config.theme == mode {
                            explorer.theme.accent_rgb = rgb_val;
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
        }
        self.theme.sync_gpui_theme(Some(window), cx);
        self.persist_config();
        cx.notify();
    }

    pub fn set_accent_hex(&mut self, accent_hex: Option<String>, cx: &mut Context<Self>) {
        self.config.accent_hex = accent_hex.clone();
        self.persist_config();
        if let Some(hex) = accent_hex {
            if let Some(rgb_val) = crate::theme::parse_accent_hex(&hex) {
                self.theme.accent_rgb = rgb_val;
            }
            cx.notify();
            return;
        }
        let active_mode = self.config.theme;
        if self.theme.is_celestial() {
            self.theme.accent_rgb = crate::theme::resolve_theme_accent_rgb(active_mode, None);
            cx.notify();
            return;
        }
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();
        runtime.spawn_blocking(move || {
            let _ = tx.send(crate::theme::resolve_theme_accent_rgb(active_mode, None));
        });
        cx.spawn(async move |this, cx| {
            if let Ok(rgb_val) = rx.await {
                let _ = this.update(cx, |explorer, cx| {
                    if explorer.config.accent_hex.is_none() && explorer.config.theme == active_mode
                    {
                        explorer.theme.accent_rgb = rgb_val;
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub fn set_default_file_manager(&mut self, enable: bool, cx: &mut Context<Self>) {
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();
        runtime.spawn_blocking(move || {
            let res = onyx_windows::set_default_file_manager(enable);
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                match result {
                    Ok(()) => {
                        explorer.is_default_file_manager = enable;
                        explorer.status_message = Some(if enable {
                            "Onyx registered as default file manager.".to_string()
                        } else {
                            "Restored Windows File Explorer as default.".to_string()
                        });
                    }
                    Err(err) => {
                        explorer.status_message =
                            Some(format!("Failed to update default file manager: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn set_keep_running_in_background(&mut self, enable: bool, cx: &mut Context<Self>) {
        if self.config.keep_running_in_background == enable {
            return;
        }
        self.config.keep_running_in_background = enable;
        if !enable {
            self.background_tray_active = false;
        }
        self.persist_config();
        if self.is_primary_window {
            if enable && !self.deferred_started {
                self.start_deferred_subsystems(cx);
            }
            self.sync_tray_icon(cx);
        }
        self.status_message = Some(if enable {
            "Onyx will stay warm in the system tray when closed.".to_string()
        } else {
            "Closing the Onyx window will exit the application.".to_string()
        });
        cx.notify();
    }

    pub fn set_launch_at_startup(&mut self, enable: bool, cx: &mut Context<Self>) {
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();
        runtime.spawn_blocking(move || {
            let res = onyx_windows::set_launch_at_startup(enable);
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                match result {
                    Ok(()) => {
                        explorer.launch_at_startup = enable;
                        explorer.config.launch_at_startup = enable;
                        explorer.persist_config();
                        explorer.status_message = Some(if enable {
                            "Onyx will launch silently in the tray at Windows sign-in.".to_string()
                        } else {
                            "Removed Onyx from Windows startup.".to_string()
                        });
                    }
                    Err(err) => {
                        explorer.status_message =
                            Some(format!("Failed to update Windows startup entry: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn set_grid_size(&mut self, size: GridSize, cx: &mut Context<Self>) {
        let pane = self.active_pane;
        let current = self.pane_grid_size(pane);
        if current == size {
            return;
        }
        let prev_px = current.thumbnail_px();
        match pane {
            PaneId::Primary => self.grid_size = size,
            PaneId::Secondary => self.secondary.grid_size = size,
        }
        self.record_folder_override_in(pane);
        self.persist_session();
        if self.pane_view_mode(pane) == ViewMode::Grid && size.thumbnail_px() > prev_px {
            self.thumbnails.clear();
            self.queue_thumbnails(cx);
        }
        cx.notify();
    }

    pub fn step_grid_size(&mut self, delta: i32, cx: &mut Context<Self>) {
        let cur = self.pane_grid_size(self.active_pane);
        let next = if delta > 0 {
            cur.step_up()
        } else if delta < 0 {
            cur.step_down()
        } else {
            cur
        };
        self.set_grid_size(next, cx);
    }

    pub fn step_grid_size_from_wheel(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        if self.pane_view_mode(self.active_pane) != ViewMode::Grid {
            return;
        }
        let delta = wheel_pixels(&event.delta, 16.0);
        if delta.abs() < f32::EPSILON {
            return;
        }
        if delta < 0.0 {
            self.step_grid_size(1, cx);
        } else {
            self.step_grid_size(-1, cx);
        }
    }

    pub fn set_default_grid_size(&mut self, size: GridSize, cx: &mut Context<Self>) {
        if self.config.grid_size == size {
            return;
        }
        let prev_px = self.config.grid_size.thumbnail_px();
        self.config.grid_size = size;
        self.persist_config();
        let primary_path = self.current_path().to_path_buf();
        if !self.pane_has_folder_override(PaneId::Primary) {
            self.apply_resolved_view_for(PaneId::Primary, &primary_path);
        }
        let sec_path = self.secondary.path.clone();
        if !self.pane_has_folder_override(PaneId::Secondary) {
            self.apply_resolved_view_for(PaneId::Secondary, &sec_path);
        }
        if size.thumbnail_px() > prev_px
            && (self.pane_view_mode(PaneId::Primary) == ViewMode::Grid
                || (self.dual_pane && self.pane_view_mode(PaneId::Secondary) == ViewMode::Grid))
        {
            self.thumbnails.clear();
            self.queue_thumbnails(cx);
        }
        cx.notify();
    }

    pub fn set_default_view(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        self.config.default_view = mode;
        self.persist_config();
        let primary_path = self.current_path().to_path_buf();
        if !self.pane_has_folder_override(PaneId::Primary) {
            self.apply_resolved_view_for(PaneId::Primary, &primary_path);
        }
        let sec_path = self.secondary.path.clone();
        if !self.pane_has_folder_override(PaneId::Secondary) {
            self.apply_resolved_view_for(PaneId::Secondary, &sec_path);
        }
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

    // ---- Network Shares (SMB/UNC) Connect & Disconnect ----

    pub fn open_network_connect_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(prev) = self.network_connect_dialog.take() {
            prev.password_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
        }
        self.context_menu = None;
        self.prompt_state = None;
        self.settings_open = false;

        let used_letters: HashSet<char> = self
            .drives
            .iter()
            .filter_map(|d| d.root.to_str())
            .filter_map(|s| s.chars().next())
            .map(|c| c.to_ascii_uppercase())
            .collect();
        let available_letters: Vec<char> =
            ('D'..='Z').filter(|c| !used_letters.contains(c)).collect();

        let unc_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(r"\\server\share")
                .default_value("")
        });
        let username_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(r"DOMAIN\user (optional)")
                .default_value("")
        });
        let password_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx)
                .placeholder("Password (optional)")
                .default_value("");
            state.set_masked(true, window, cx);
            state
        });
        let enter_sub = cx.subscribe_in(&unc_input, window, |explorer, _, ev, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                explorer.submit_network_connect_dialog(window, cx);
            }
        });
        let pass_enter_sub =
            cx.subscribe_in(&password_input, window, |explorer, _, ev, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    explorer.submit_network_connect_dialog(window, cx);
                }
            });

        self.network_connect_generation = self.network_connect_generation.next();
        self.network_connect_dialog = Some(NetworkConnectDialogState {
            unc_input: unc_input.clone(),
            drive_letter: None,
            available_letters,
            username_input,
            password_input,
            persistent: false,
            connecting: false,
            error_message: None,
            _subs: vec![enter_sub, pass_enter_sub],
        });
        a11y::open_modal(self, ModalSurface::NetworkConnect, 0, window, cx);
        unc_input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    pub fn close_network_connect_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.network_connect_generation = self.network_connect_generation.next();
        if let Some(state) = self.network_connect_dialog.take() {
            state.password_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
            a11y::close_modal(self, ModalSurface::NetworkConnect, window, cx);
            cx.notify();
        }
    }

    pub fn cycle_network_dialog_drive_letter(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.network_connect_dialog.as_mut() else {
            return;
        };
        if state.available_letters.is_empty() {
            state.drive_letter = None;
            state.persistent = false;
            cx.notify();
            return;
        }
        state.drive_letter = match state.drive_letter {
            None => state.available_letters.last().copied(),
            Some(cur) => {
                let pos = state
                    .available_letters
                    .iter()
                    .position(|c| *c == cur)
                    .unwrap_or(0);
                if pos == 0 {
                    None
                } else {
                    Some(state.available_letters[pos - 1])
                }
            }
        };
        if state.drive_letter.is_none() {
            state.persistent = false;
        }
        cx.notify();
    }

    pub fn toggle_network_dialog_persistent(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.network_connect_dialog.as_mut() else {
            return;
        };
        if state.drive_letter.is_none() {
            state.persistent = false;
        } else {
            state.persistent = !state.persistent;
        }
        cx.notify();
    }

    pub fn submit_network_connect_dialog(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.network_connect_dialog.as_mut() else {
            return;
        };
        if state.connecting {
            return;
        }
        let remote_path = state.unc_input.read(cx).value().to_string();
        let username_raw = state.username_input.read(cx).value().to_string();
        let password_raw = state.password_input.read(cx).value().to_string();
        let local_drive = state.drive_letter;
        let persistent = state.persistent && local_drive.is_some();

        let username = {
            let trimmed = username_raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        };
        let password = if password_raw.is_empty() {
            None
        } else {
            Some(password_raw)
        };

        state.connecting = true;
        state.error_message = None;
        self.network_connect_generation = self.network_connect_generation.next();
        let req_gen = self.network_connect_generation;

        let req = ConnectShareRequest {
            remote_path,
            local_drive,
            username,
            password,
            persistent,
            interactive: false,
        };
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();
        runtime.spawn_blocking(move || {
            let res = connect_network_share(req);
            let _ = tx.send(res);
        });
        cx.notify();

        let window_handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = cx.update_window(window_handle, |_, window, cx| {
                let _ = this.update(cx, |explorer, cx| {
                    if explorer.network_connect_generation != req_gen
                        || explorer.network_connect_dialog.is_none()
                    {
                        return;
                    }
                    match result {
                        Ok(conn) => {
                            let target_root = conn.root_path();
                            let label = conn.display_label();
                            explorer.close_network_connect_dialog(window, cx);
                            explorer.refresh_network_state(cx);
                            explorer.navigate_to(target_root, cx);
                            explorer.status_message = Some(format!("Connected {label}."));
                            cx.notify();
                        }
                        Err(err) => {
                            if let Some(dialog) = explorer.network_connect_dialog.as_mut() {
                                dialog.connecting = false;
                                dialog.error_message = Some(err.to_string());
                            }
                            cx.notify();
                        }
                    }
                });
            });
        })
        .detach();
    }

    pub fn disconnect_network_target(
        &mut self,
        target: String,
        update_profile: bool,
        cx: &mut Context<Self>,
    ) {
        self.network_disconnect_generation = self.network_disconnect_generation.next();
        let req_gen = self.network_disconnect_generation;
        let runtime = Arc::clone(&self.runtime);
        let target_clone = target.clone();
        let (tx, rx) = oneshot::channel();
        runtime.spawn_blocking(move || {
            let res = disconnect_network_share(&target_clone, update_profile, false);
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                if explorer.network_disconnect_generation != req_gen {
                    return;
                }
                match result {
                    Ok(()) => {
                        explorer.invalidate_path_caches(Path::new(&target));
                        let prefix = normalize_folder_key(Path::new(&target));
                        let home = explorer.home_path.clone();
                        let primary_cur = normalize_folder_key(explorer.current_path());
                        if !explorer.is_recycle_bin_mode()
                            && is_same_or_under_normalized(&primary_cur, &prefix)
                        {
                            explorer.load_directory(home.clone(), true, true, cx);
                        }
                        let sec_cur = normalize_folder_key(&explorer.secondary.path);
                        if explorer.dual_pane && is_same_or_under_normalized(&sec_cur, &prefix) {
                            explorer.load_secondary_directory(home, true, true, cx);
                        }
                        explorer.refresh_network_state(cx);
                        explorer.status_message = Some(format!("Disconnected {target}."));
                    }
                    Err(err) => {
                        explorer.status_message = Some(format!("Disconnect failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_network_state(&mut self, cx: &mut Context<Self>) {
        let icon_cache_path = self
            .config_store
            .dir()
            .join("cache")
            .join("sidebar_icons.bin");
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();
        runtime.spawn_blocking(move || {
            let drives = enumerate_drives();
            let connections = enumerate_network_connections().unwrap_or_default();
            let mut icons = Vec::with_capacity(drives.len() + connections.len());
            let mut disk_cache = SidebarIconStore::load(&icon_cache_path);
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
            for conn in &connections {
                let root = conn.root_path();
                let key = path_icon_key(&root);
                if !icons.iter().any(|(k, _)| k == &key) {
                    let icon = extract_drive_icon_rgba(&root, onyx_core::DriveKind::Network);
                    icons.push((key, icon));
                }
            }
            if dirty {
                let _ = disk_cache.save();
            }
            let _ = tx.send((drives, connections, icons));
        });
        cx.spawn(async move |this, cx| {
            let Ok((drives, connections, icons)) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                explorer.drives = drives;
                explorer.network_connections = connections;
                explorer.icons.insert_batch(icons);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn set_show_hidden(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.show_hidden == value {
            return;
        }
        self.show_hidden = value;
        self.config.show_hidden = value;
        self.persist_config();
        self.reload_panes_after_listing_change(cx);
        cx.notify();
    }

    pub fn set_show_system(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.config.show_system == value {
            return;
        }
        self.config.show_system = value;
        self.persist_config();
        self.reload_panes_after_listing_change(cx);
        cx.notify();
    }

    pub fn set_preview_visible(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.preview_visible == value {
            return;
        }
        self.preview_visible = value;
        self.config.show_preview_pane = value;
        self.persist_config();
        self.update_preview(cx);
        cx.notify();
    }

    pub fn set_dual_pane_default(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.config.dual_pane_default == value {
            return;
        }
        self.config.dual_pane_default = value;
        self.persist_config();
        cx.notify();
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

    pub fn toggle_flatten_mode(&mut self, cx: &mut Context<Self>) {
        if self.list_mode != ListMode::Browse || self.is_recycle_bin_mode() {
            self.list_mode = ListMode::Browse;
        }
        self.flatten_mode = !self.flatten_mode;
        self.flatten_truncated = false;
        self.status_message = Some(if self.flatten_mode {
            "Flattening subfolders...".to_string()
        } else {
            "Flattened view off".to_string()
        });
        let path = self.current_path().to_path_buf();
        self.load_directory(path, false, !self.flatten_mode, cx);
    }

    pub fn set_extension_filter(&mut self, ext: Option<String>, cx: &mut Context<Self>) {
        let normalized = ext.and_then(|raw| {
            let trimmed = raw.trim().trim_start_matches('.').to_ascii_lowercase();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        });
        if self.extension_filter == normalized {
            return;
        }
        self.extension_filter = normalized;
        self.apply_filter_and_sort_preserving_selection();
        cx.notify();
    }

    #[must_use]
    pub(crate) fn available_extension_chips(&self, pane: PaneId) -> Vec<(String, usize)> {
        let source = match pane {
            PaneId::Primary => &self.all_entries,
            PaneId::Secondary => &self.secondary.all_entries,
        };
        let mut counts: HashMap<String, usize> = HashMap::new();
        for entry in source {
            if entry.is_dir() {
                continue;
            }
            if let Some(ext) = entry.extension.as_deref().map(str::trim)
                && !ext.is_empty()
            {
                *counts.entry(ext.to_ascii_lowercase()).or_insert(0) += 1;
            }
        }
        let mut ranked: Vec<(String, usize)> = counts.into_iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.truncate(8);
        ranked
    }

    #[must_use]
    pub(crate) fn entry_flattened_rel_dir(
        &self,
        pane: PaneId,
        entry: &FileEntry,
    ) -> Option<String> {
        if pane != PaneId::Primary || !self.flatten_mode {
            return None;
        }
        let root = self.current_path();
        let parent = entry.path.parent()?;
        if same_path(parent, root) {
            return None;
        }
        if let Ok(rel) = parent.strip_prefix(root) {
            let display = rel.to_string_lossy().into_owned();
            if !display.is_empty() {
                return Some(display);
            }
        }
        let root_norm = normalize_display_path(root);
        let parent_norm = normalize_display_path(parent);
        if parent_norm.len() > root_norm.len()
            && parent_norm[..root_norm.len()].eq_ignore_ascii_case(&root_norm)
        {
            let trimmed = parent_norm[root_norm.len()..].trim_start_matches(['\\', '/']);
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        None
    }

    pub fn trim_idle_memory(&mut self, aggressive: bool, cx: &mut Context<Self>) {
        if aggressive {
            self.thumbnails.clear();
            self.directories.trim_to(4);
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
            if let Some(index) = search_index
                && let Ok(guard) = index.lock()
            {
                guard.shrink_memory();
            }
            let _ = trim_process_working_set();
        });
        cx.notify();
    }

    pub fn set_default_terminal(&mut self, value: &str, cx: &mut Context<Self>) {
        self.config.set_default_terminal(value);
        self.persist_config();
        cx.notify();
    }

    pub fn add_excluded_index_dir(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.config.add_excluded_index_dir(path) {
            self.persist_config();
            self.restart_indexer(cx);
            cx.notify();
        }
    }

    pub fn remove_excluded_index_dir(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.config.remove_excluded_index_dir(path) {
            self.persist_config();
            self.restart_indexer(cx);
            cx.notify();
        }
    }

    pub fn clear_excluded_index_dirs(&mut self, cx: &mut Context<Self>) {
        if self.config.excluded_index_dirs.is_empty() {
            return;
        }
        self.config.excluded_index_dirs.clear();
        self.persist_config();
        self.restart_indexer(cx);
        cx.notify();
    }

    /// Re-opens the index worker with the current exclusions and rebuilds the
    /// open folder, so new exclusion rules apply to the watcher and the index.
    fn restart_indexer(&mut self, cx: &mut Context<Self>) {
        if !self.indexed_search {
            return;
        }
        self.ensure_index_started(cx);
        if let Some(index) = &self.index {
            index.disable();
        }
        self.search_index = None;
        self.search_engine = UnifiedSearchEngine::live_only();
        self.index_status = IndexStatus::Opening;
        if let Some(index) = &self.index {
            index.enable(self.index_roots(), self.config.excluded_index_dirs.clone());
        }
        self.request_index_build(self.index_roots(), cx);
        cx.notify();
    }

    fn reload_panes_after_listing_change(&mut self, cx: &mut Context<Self>) {
        let path = self.current_path().to_path_buf();
        self.directories.invalidate(&path);
        self.load_directory(path, false, false, cx);
        if self.dual_pane {
            let secondary = self.secondary.path.clone();
            self.directories.invalidate(&secondary);
            self.load_secondary_directory(secondary, false, false, cx);
        }
    }

    // ---- Global Keyboard Shortcuts ----

    fn handle_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        let mods = &ev.keystroke.modifiers;

        // Modal surfaces own the keyboard: Tab walks their stops in reading order
        // and wraps there, so it can never reach the panes behind the surface.
        if let Some(surface) = self.active_modal_surface()
            && key == "tab"
        {
            match surface {
                ModalSurface::Palette if a11y::modal_slot_is_focused(self, surface, 0, window) => {
                    if let Some(palette_input) = self.palette_input.clone() {
                        palette_input.update(cx, |input, cx| input.focus(window, cx));
                    }
                }
                ModalSurface::Prompt => self.step_prompt_focus(!mods.shift, window, cx),
                ModalSurface::NetworkConnect => {
                    if let Some(dialog) = &self.network_connect_dialog {
                        let forward = !mods.shift;
                        let on_unc = dialog
                            .unc_input
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(window);
                        let on_user = dialog
                            .username_input
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(window);
                        let on_pass = dialog
                            .password_input
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(window);
                        let unc = dialog.unc_input.clone();
                        let user = dialog.username_input.clone();
                        let pass = dialog.password_input.clone();
                        let slot = a11y::modal_focused_slot(self, surface, window);
                        if forward {
                            if on_unc {
                                user.update(cx, |i, cx| i.focus(window, cx));
                            } else if on_user {
                                pass.update(cx, |i, cx| i.focus(window, cx));
                            } else if on_pass {
                                a11y::focus_modal_slot(self, surface, 0, window, cx);
                            } else if slot.is_some_and(|s| s >= 3) {
                                unc.update(cx, |i, cx| i.focus(window, cx));
                            } else {
                                a11y::step_modal_focus(self, surface, true, window, cx);
                            }
                        } else if on_unc {
                            a11y::focus_modal_slot(self, surface, 3, window, cx);
                        } else if on_user {
                            unc.update(cx, |i, cx| i.focus(window, cx));
                        } else if on_pass {
                            user.update(cx, |i, cx| i.focus(window, cx));
                        } else if slot == Some(0) {
                            pass.update(cx, |i, cx| i.focus(window, cx));
                        } else {
                            a11y::step_modal_focus(self, surface, false, window, cx);
                        }
                    }
                }
                _ => a11y::step_modal_focus(self, surface, !mods.shift, window, cx),
            }
            cx.stop_propagation();
            return;
        }

        if let Some(menu) = &mut self.context_menu {
            match key {
                "escape" => {
                    self.close_context_menu(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "down" => {
                    menu.move_focus(1);
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                "up" => {
                    menu.move_focus(-1);
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                "enter" | "space" => {
                    if let Some(action) = menu.focused_action() {
                        self.execute_context_menu_action(action, window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        if self.conflict_dialog.is_some() {
            match key {
                "escape" => {
                    self.cancel_conflict_dialog(window, cx);
                    cx.stop_propagation();
                }
                "enter" | "space" => {
                    self.activate_conflict_focused_slot(window, cx);
                    cx.stop_propagation();
                }
                _ => {}
            }
            return;
        }

        if self.prompt_state.is_some() {
            if key == "escape" {
                self.cancel_prompt(window, cx);
                cx.stop_propagation();
            }
            return;
        }

        if self.network_connect_dialog.is_some() {
            match key {
                "escape" => {
                    self.close_network_connect_dialog(window, cx);
                    cx.stop_propagation();
                }
                "enter" | "space" => {
                    if let Some(slot) =
                        a11y::modal_focused_slot(self, ModalSurface::NetworkConnect, window)
                    {
                        match slot {
                            0 => self.cycle_network_dialog_drive_letter(cx),
                            1 => self.toggle_network_dialog_persistent(cx),
                            2 => self.close_network_connect_dialog(window, cx),
                            3 => self.submit_network_connect_dialog(window, cx),
                            _ => {}
                        }
                        cx.stop_propagation();
                    }
                }
                _ => {}
            }
            return;
        }

        // The command palette stays modal: it owns the keyboard while open and
        // routes Escape/arrows/Enter itself.
        if self.command_palette.is_some() {
            // Enter runs the highlighted command while the result list itself
            // owns the keyboard; the query field handles Enter through its own
            // submit listener.
            let list_focused = a11y::modal_slot_is_focused(self, ModalSurface::Palette, 0, window);
            match key {
                "escape" => {
                    self.close_command_palette(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "up" => {
                    self.palette_move_focus(-1, cx);
                    cx.stop_propagation();
                    return;
                }
                "down" => {
                    self.palette_move_focus(1, cx);
                    cx.stop_propagation();
                    return;
                }
                "enter" if list_focused => {
                    // Both modes: commands run, file hits open. Going through
                    // `palette_selected_id` alone dropped Enter in search mode.
                    self.activate_palette_selection(window, cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
            if mods.control && key == "k" {
                self.close_command_palette(window, cx);
                cx.stop_propagation();
            }
            return;
        }

        if self.archive.is_some() {
            if key == "escape" {
                self.close_archive(window, cx);
                cx.stop_propagation();
            }
            return;
        }

        if self.drag.is_some() && key == "escape" {
            self.cancel_drag(cx);
            cx.stop_propagation();
            return;
        }

        if self.marquee.is_some() && key == "escape" {
            self.end_marquee(cx);
            cx.stop_propagation();
            return;
        }

        if self.inline_rename.is_some() {
            if key == "escape" {
                self.cancel_inline_rename(window, cx);
                cx.stop_propagation();
            }
            return;
        }

        if self.settings_open {
            if let Some(cmd_id) = self.capturing_hotkey_for.clone() {
                if key == "escape" {
                    self.capturing_hotkey_for = None;
                    self.status_message = Some("Shortcut capture cancelled.".to_string());
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if !is_modifier_key_name(key) {
                    let chord = KeyChord::new(mods.control, mods.alt, mods.shift, key);
                    let spec = chord.to_spec();
                    if self.config.keybindings.set_override(cmd_id, &spec) {
                        self.persist_config();
                        self.status_message =
                            Some(format!("Shortcut set to {}", chord.display_label()));
                    }
                    self.capturing_hotkey_for = None;
                    cx.stop_propagation();
                    cx.notify();
                }
                return;
            }
            if key == "escape" || (mods.control && key == ",") {
                self.close_settings(window, cx);
                cx.stop_propagation();
            } else if mods.control && key == "k" {
                self.close_settings(window, cx);
                self.open_command_palette(window, cx);
                cx.stop_propagation();
            }
            return;
        }

        if self.batch_rename.is_some() {
            if key == "escape" {
                self.close_batch_rename(window, cx);
                cx.stop_propagation();
            }
            return;
        }

        if mods.control && key == "q" {
            self.quit_app(cx);
            cx.stop_propagation();
            return;
        }
        if mods.control && key == "k" {
            self.toggle_command_palette(window, cx);
            cx.stop_propagation();
            return;
        }
        if mods.control && key == "," {
            self.toggle_settings(window, cx);
            cx.stop_propagation();
            return;
        }

        // A live splitter drag swallows Escape so the resized boundary snaps back.
        // Any other key reports the drag as finished first, so a release outside the
        // window can never leave the splitter stuck and keyboard input dead.
        if self.tab_drag.is_some() {
            if key == "escape" {
                self.cancel_tab_drag(cx);
                cx.stop_propagation();
                return;
            }
            self.end_tab_drag(cx);
        }

        if self.splitter_drag.is_some() {
            if key == "escape" {
                self.cancel_splitter_drag(cx);
                cx.stop_propagation();
                return;
            }
            self.end_splitter_drag(cx);
        }

        if self.column_resize.is_some() {
            if key == "escape" {
                self.cancel_column_resize(cx);
                cx.stop_propagation();
                return;
            }
            self.end_column_resize(cx);
        }

        if self.column_reorder.is_some() {
            if key == "escape" {
                self.cancel_column_reorder(cx);
                cx.stop_propagation();
                return;
            }
            self.end_column_reorder(cx);
        }

        if let Some((_, ts)) = self.pending_key_chord
            && ts.elapsed() > Duration::from_millis(1500)
        {
            self.pending_key_chord = None;
        }

        let chord = KeyChord::new(mods.control, mods.alt, mods.shift, key);
        if !is_modifier_key_name(key) && (chord.ctrl || chord.alt || chord.is_function_key()) {
            let pending_first = self.pending_key_chord.as_ref().map(|(c, _)| c).cloned();
            let resolved = match self
                .config
                .keybindings
                .resolve(pending_first.as_ref(), &chord)
            {
                KeyMatch::NoMatch if pending_first.is_some() => {
                    self.pending_key_chord = None;
                    self.config.keybindings.resolve(None, &chord)
                }
                other => other,
            };
            match resolved {
                KeyMatch::Matched(cmd_id) => {
                    self.pending_key_chord = None;
                    self.run_palette_command(&cmd_id, window, cx);
                    cx.stop_propagation();
                    return;
                }
                KeyMatch::PrefixPending => {
                    let label = chord.display_label();
                    self.pending_key_chord = Some((chord, Instant::now()));
                    self.status_message = Some(format!("Chord: {label} …"));
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                KeyMatch::NoMatch => {}
            }
        }

        if mods.control && key == "l" {
            self.begin_address_edit(window, cx);
            cx.stop_propagation();
            return;
        }
        if mods.control && key == "f" && !mods.shift {
            self.search_input
                .update(cx, |input, cx| input.focus(window, cx));
            cx.stop_propagation();
            return;
        }
        if mods.alt && key == "enter" {
            self.show_properties(cx);
            cx.stop_propagation();
            return;
        }
        if mods.alt && key == "left" {
            self.go_back(cx);
            cx.stop_propagation();
            return;
        }
        if mods.alt && key == "right" {
            self.go_forward(cx);
            cx.stop_propagation();
            return;
        }
        if mods.alt && key == "up" {
            self.go_up(cx);
            cx.stop_propagation();
            return;
        }

        // Ignore file-pane navigation & file-operation keys while a text input is focused
        let search_focused = self
            .search_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        if self.address_editing || search_focused {
            return;
        }

        // In Recycle Bin mode, navigation keys move selection, Enter restores the
        // selected item, and Shift+Delete opens the Empty Recycle Bin confirmation modal.
        if self.is_recycle_bin_mode() {
            match key {
                "up" | "left" => self.move_selection(-1, cx),
                "down" | "right" => self.move_selection(1, cx),
                "backspace" => self.go_up(cx),
                "enter" => {
                    if let Some(idx) = self.pane_selected_index(self.active_pane) {
                        self.activate_entry(idx, window, cx);
                    }
                }
                "delete" if mods.shift => {
                    self.prompt_empty_recycle_bin(window, cx);
                }
                _ => {
                    if let Some(ch) = type_ahead_char(ev)
                        && self.handle_type_ahead(ch, cx)
                    {
                        cx.stop_propagation();
                    }
                }
            }
            return;
        }

        // Quick Look modal captures Space, Escape, Enter, and Arrow keys
        if self.quick_look_open {
            match key {
                "escape" | "space" | " " => {
                    self.close_quick_look(window, cx);
                    cx.stop_propagation();
                }
                "left" | "up" => {
                    self.move_selection(-1, cx);
                    cx.stop_propagation();
                }
                "right" | "down" => {
                    self.move_selection(1, cx);
                    cx.stop_propagation();
                }
                "enter" => {
                    self.open_selected_from_quick_look(window, cx);
                    cx.stop_propagation();
                }
                _ => {}
            }
            return;
        }

        if !(is_modifier_key_name(key) || chord.ctrl || chord.alt || chord.is_function_key()) {
            let pending_first = self.pending_key_chord.as_ref().map(|(c, _)| c).cloned();
            match self
                .config
                .keybindings
                .resolve(pending_first.as_ref(), &chord)
            {
                KeyMatch::Matched(cmd_id) => {
                    self.pending_key_chord = None;
                    self.run_palette_command(&cmd_id, window, cx);
                    cx.stop_propagation();
                    return;
                }
                KeyMatch::PrefixPending => {
                    let label = chord.display_label();
                    self.pending_key_chord = Some((chord, Instant::now()));
                    self.status_message = Some(format!("Chord: {label} …"));
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                KeyMatch::NoMatch => {
                    if self.pending_key_chord.take().is_some()
                        && let KeyMatch::Matched(cmd_id) =
                            self.config.keybindings.resolve(None, &chord)
                    {
                        self.run_palette_command(&cmd_id, window, cx);
                        cx.stop_propagation();
                        return;
                    }
                }
            }
        }

        if !mods.control && !mods.alt && (key == "space" || key == " ") {
            self.toggle_quick_look(window, cx);
            cx.stop_propagation();
            return;
        }

        if key == "f2" {
            self.prompt_rename(window, cx);
            cx.stop_propagation();
            return;
        }
        if mods.shift && key == "delete" {
            self.prompt_permanent_delete(window, cx);
            cx.stop_propagation();
            return;
        }
        if !mods.shift && !mods.control && !mods.alt && key == "delete" {
            self.recycle_selection(cx);
            cx.stop_propagation();
            return;
        }
        if mods.control && !mods.shift && !mods.alt && key == "a" {
            self.select_all_in_active_pane(cx);
            cx.stop_propagation();
            return;
        }
        if mods.control && !mods.shift && !mods.alt && key == "c" {
            self.copy_selection(cx);
            cx.stop_propagation();
            return;
        }
        if mods.control && !mods.shift && !mods.alt && key == "x" {
            self.cut_selection(cx);
            cx.stop_propagation();
            return;
        }
        if mods.control && !mods.shift && !mods.alt && key == "v" {
            self.paste(cx);
            cx.stop_propagation();
            return;
        }
        if mods.control && !mods.shift && !mods.alt && key == "z" {
            self.undo(cx);
            cx.stop_propagation();
            return;
        }
        if mods.control && mods.shift && key == "s" {
            self.swap_panes(cx);
            cx.stop_propagation();
            return;
        }
        if mods.control && mods.shift && key == "m" {
            self.move_tab_to_other_pane(None, cx);
            cx.stop_propagation();
            return;
        }
        if mods.control && mods.shift && key == "n" {
            self.prompt_new_folder(window, cx);
            cx.stop_propagation();
            return;
        }

        let active_pane = self.active_pane;
        if self.pane_view_mode(active_pane) == ViewMode::Grid {
            if mods.control && !mods.alt {
                match key {
                    "=" | "+" | "plus" => {
                        self.step_grid_size(1, cx);
                        cx.stop_propagation();
                        return;
                    }
                    "-" | "minus" => {
                        self.step_grid_size(-1, cx);
                        cx.stop_propagation();
                        return;
                    }
                    "0" => {
                        self.set_grid_size(GridSize::Medium, cx);
                        cx.stop_propagation();
                        return;
                    }
                    _ => {}
                }
            }
            let viewport_w: f32 = window.viewport_size().width.into();
            let layout = splitter::compute_workspace_layout(
                viewport_w,
                self.sidebar_visible,
                self.sidebar_width,
                self.dual_pane,
                self.pane_split_ratio,
                self.preview_visible,
                self.preview_width,
            );
            let pane_w = match active_pane {
                PaneId::Primary => layout.primary_w,
                PaneId::Secondary => layout.secondary_w,
            };
            let cols = file_pane::compute_grid_columns_for(
                pane_w.max(240.0),
                self.pane_grid_size(active_pane),
            ) as isize;
            match key {
                "left" => self.move_selection(-1, cx),
                "right" => self.move_selection(1, cx),
                "up" => self.move_selection(-cols, cx),
                "down" => self.move_selection(cols, cx),
                "enter" => {
                    if let Some(idx) = self.pane_selected_index(active_pane) {
                        self.activate_entry(idx, window, cx);
                    }
                }
                "backspace" => self.go_up(cx),
                _ => {
                    if let Some(ch) = type_ahead_char(ev)
                        && self.handle_type_ahead(ch, cx)
                    {
                        cx.stop_propagation();
                    }
                }
            }
        } else if self.pane_tree_mode_active(active_pane)
            && !mods.control
            && !mods.alt
            && !mods.shift
        {
            match key {
                "up" => self.move_selection(-1, cx),
                "down" => self.move_selection(1, cx),
                "right" => {
                    if let Some(idx) = self.pane_selected_index(active_pane)
                        && let Some(row) = self.pane_tree_rows(active_pane).get(idx).cloned()
                        && row.is_dir
                    {
                        if !row.is_expanded {
                            self.toggle_tree_folder(
                                active_pane,
                                row.entry.path,
                                row.depth,
                                false,
                                window,
                                cx,
                            );
                        } else if self
                            .pane_tree_rows(active_pane)
                            .get(idx + 1)
                            .is_some_and(|next| next.depth > row.depth)
                        {
                            self.move_selection(1, cx);
                        }
                    }
                }
                "left" => {
                    if let Some(idx) = self.pane_selected_index(active_pane) {
                        let rows = self.pane_tree_rows(active_pane);
                        if let Some(row) = rows.get(idx).cloned() {
                            if row.is_dir && row.is_expanded {
                                self.toggle_tree_folder(
                                    active_pane,
                                    row.entry.path,
                                    row.depth,
                                    false,
                                    window,
                                    cx,
                                );
                            } else if let Some(parent_idx) = parent_row_index(rows, idx) {
                                self.set_single_selection(active_pane, parent_idx);
                                self.reveal_list_row(active_pane, parent_idx, cx);
                                self.update_preview(cx);
                                cx.notify();
                            }
                        }
                    }
                }
                "enter" => {
                    if let Some(idx) = self.pane_selected_index(active_pane) {
                        self.activate_entry(idx, window, cx);
                    }
                }
                "backspace" => self.go_up(cx),
                _ => {
                    if let Some(ch) = type_ahead_char(ev)
                        && self.handle_type_ahead(ch, cx)
                    {
                        cx.stop_propagation();
                    }
                }
            }
        } else {
            match key {
                // In flat/grouped/search Details mode, left/right step selection while
                // history stays on Alt+Left/Right.
                "up" | "left" => self.move_selection(-1, cx),
                "down" | "right" => self.move_selection(1, cx),
                "enter" => {
                    if let Some(idx) = self.pane_selected_index(active_pane) {
                        self.activate_entry(idx, window, cx);
                    }
                }
                "backspace" => self.go_up(cx),
                _ => {
                    if let Some(ch) = type_ahead_char(ev)
                        && self.handle_type_ahead(ch, cx)
                    {
                        cx.stop_propagation();
                    }
                }
            }
        }
    }
}

impl Render for OnyxExplorer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let viewport = window.viewport_size();
        self.viewport_size = (f32::from(viewport.width), f32::from(viewport.height));

        let now = Instant::now();
        self.ui_anim.prune_finished(now);
        if self.ui_anim.is_active(now) {
            self.arm_ui_anim_frame(window, cx);
        }

        if self.list_scroll_animating() {
            self.arm_scroll_frame(window, cx);
        }

        let (frame_pad_left, frame_pad_right, frame_pad_bottom, layout) =
            self.workspace_frame_layout();
        let dragging_kind = self.splitter_drag.map(|drag| drag.kind);

        let mut workspace = div().flex().flex_row().flex_1().min_h(px(0.0)).w_full();
        if theme.is_celestial() {
            workspace = workspace
                .bg(theme.bg_workspace_frame_fill())
                .pl(px(frame_pad_left))
                .pr(px(frame_pad_right))
                .pb(px(frame_pad_bottom));
        }

        if let Some(sidebar_el) = sidebar::render_sidebar(self, layout.sidebar_w, cx) {
            workspace = workspace.child(sidebar_el);
        }
        if self.sidebar_visible {
            workspace = workspace.child(splitter::render_splitter(
                SplitterKind::Sidebar,
                dragging_kind == Some(SplitterKind::Sidebar),
                theme,
                cx,
            ));
        }
        if self.preview_side == PreviewSide::Left {
            if let Some(preview_el) = preview_pane::render_preview_pane(self, layout.preview_w, cx)
            {
                workspace = workspace.child(preview_el);
            }
            if self.preview_visible {
                workspace = workspace.child(splitter::render_splitter(
                    SplitterKind::Preview,
                    dragging_kind == Some(SplitterKind::Preview),
                    theme,
                    cx,
                ));
            }
        }
        workspace = workspace.child(file_pane::render_file_pane(
            self,
            PaneId::Primary,
            layout.primary_w,
            cx,
        ));
        if self.dual_pane {
            workspace = workspace.child(splitter::render_splitter(
                SplitterKind::DualPane,
                dragging_kind == Some(SplitterKind::DualPane),
                theme,
                cx,
            ));
            workspace = workspace.child(file_pane::render_file_pane(
                self,
                PaneId::Secondary,
                layout.secondary_w,
                cx,
            ));
        }
        if self.preview_side == PreviewSide::Right {
            if self.preview_visible {
                workspace = workspace.child(splitter::render_splitter(
                    SplitterKind::Preview,
                    dragging_kind == Some(SplitterKind::Preview),
                    theme,
                    cx,
                ));
            }
            if let Some(preview_el) = preview_pane::render_preview_pane(self, layout.preview_w, cx)
            {
                workspace = workspace.child(preview_el);
            }
        }

        let mut root = div()
            .id("onyx-root")
            .role(Role::Application)
            .aria_label("Onyx")
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .track_focus(&self.focus_handle)
            .bg(theme.bg_base())
            .text_color(theme.text_primary())
            .on_key_down(cx.listener(|explorer, ev: &KeyDownEvent, window, cx| {
                explorer.handle_key_down(ev, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|explorer, _: &MouseDownEvent, _, cx| explorer.go_back(cx)),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|explorer, _: &MouseDownEvent, _, cx| explorer.go_forward(cx)),
            )
            .on_mouse_move(cx.listener(|explorer, ev: &MouseMoveEvent, _, cx| {
                let pointer = (f32::from(ev.position.x), f32::from(ev.position.y));
                if explorer.tab_drag.is_some() {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        explorer.update_tab_drag(pointer, cx);
                    } else {
                        explorer.end_tab_drag(cx);
                    }
                } else if explorer.column_resize.is_some() {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        explorer.update_column_resize(pointer.0, cx);
                    } else {
                        explorer.end_column_resize(cx);
                    }
                } else if explorer.column_reorder.is_some() {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        explorer.update_column_reorder(pointer.0, cx);
                    } else {
                        explorer.end_column_reorder(cx);
                    }
                } else if explorer.splitter_drag.is_some() {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        explorer.update_splitter_drag(pointer.0, cx);
                    } else {
                        explorer.end_splitter_drag(cx);
                    }
                } else if explorer.marquee.is_some() {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        explorer.update_marquee(pointer, cx);
                    } else {
                        explorer.end_marquee(cx);
                    }
                } else if explorer.drag.is_some() {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        explorer.update_drag(pointer, ev.modifiers.control, cx);
                    } else if !drag_drop::pointer_left_window(pointer, explorer.viewport_size) {
                        // Windows drops the button state once the pointer is
                        // outside the client area, so a missing button only ends
                        // the gesture inside the window; outside, the drag has to
                        // survive so the raw listener can hand it to the shell.
                        explorer.cancel_drag(cx);
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|explorer, _: &MouseUpEvent, _, cx| {
                    explorer.end_tab_drag(cx);
                    explorer.end_column_resize(cx);
                    explorer.end_column_reorder(cx);
                    explorer.end_splitter_drag(cx);
                    explorer.end_marquee(cx);
                    explorer.finish_drag(cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|explorer, _: &MouseUpEvent, _, cx| {
                    explorer.end_tab_drag(cx);
                    explorer.end_column_resize(cx);
                    explorer.end_column_reorder(cx);
                    explorer.end_splitter_drag(cx);
                    explorer.end_marquee(cx);
                    explorer.finish_drag(cx);
                }),
            )
            .on_drop(cx.listener(|explorer, paths: &ExternalPaths, _window, cx| {
                explorer.handle_external_paths_drop(paths, cx);
            }))
            .child(tab_bar::render_tab_bar(self, window, cx))
            .child(nav_bar::render_nav_bar(self, window, cx))
            .child(toolbar::render_toolbar(self, window, cx))
            .child(workspace)
            .child(status_bar::render_status_bar(self, cx))
            // Only there to register the pointer listener that turns a drag
            // leaving the window into a native OLE drag. It must have bounds
            // (GPUI does not paint a zero-sized element, and the listener is
            // registered in the paint callback), so it is a one-pixel strip along
            // the top edge that no interactive element relies on.
            .child(
                div()
                    .absolute()
                    .top(px(0.0))
                    .left(px(0.0))
                    .w_full()
                    .h(px(1.0))
                    .child(external_drag_watcher(cx)),
            );

        if let Some(suggestions_overlay) = nav_bar::render_address_suggestions_overlay(self, cx) {
            root = root.child(suggestions_overlay);
        }
        if let Some(quick_look_overlay) = preview_pane::render_quick_look_modal(self, cx) {
            root = root.child(quick_look_overlay);
        }
        if let Some(dialog) = self.conflict_dialog.as_mut()
            && dialog.needs_focus
        {
            dialog.needs_focus = false;
            let initial_slot = usize::from(dialog.has_multiple_conflicts());
            a11y::open_modal(self, ModalSurface::Conflict, initial_slot, window, cx);
        }

        if let Some(progress_toast) = overlays::render_operation_progress_toast(self, cx) {
            root = root.child(progress_toast);
        }
        if let Some(prompt_dialog) = overlays::render_prompt_dialog(self, cx) {
            root = root.child(prompt_dialog);
        }
        if let Some(network_dialog) = network_dialog::render_network_connect_dialog(self, cx) {
            root = root.child(network_dialog);
        }
        if let Some(conflict_dialog) = overlays::render_conflict_dialog(self, cx) {
            root = root.child(conflict_dialog);
        }
        if let Some(context_overlay) = context_menu::render_context_menu_overlay(self, window, cx) {
            root = root.child(context_overlay);
        }
        if let Some(palette_overlay) = command_palette::render_command_palette(self, cx) {
            root = root.child(palette_overlay);
        }
        if let Some(archive_element) = archive_overlay::render_archive_overlay(self, window, cx) {
            root = root.child(archive_element);
        }
        if let Some(settings_element) = settings_overlay::render_settings_overlay(self, window, cx)
        {
            root = root.child(settings_element);
        }
        if let Some(batch_rename_element) =
            batch_rename_overlay::render_batch_rename_overlay(self, window, cx)
        {
            root = root.child(batch_rename_element);
        }
        if let Some(marquee_box) = selection::render_marquee_overlay(self) {
            root = root.child(marquee_box);
        }
        if let Some(ghost) = drag_drop::render_drag_ghost(self) {
            root = root.child(ghost);
        }
        if let Some(tab_ghost) = tab_bar::render_tab_drag_ghost(self) {
            root = root.child(tab_ghost);
        }

        root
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
                    explorer.handle_watch_event(pane, &event.path, cx);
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
                        (p_norm.len() > root_norm.len()
                            && p_norm[..root_norm.len()].eq_ignore_ascii_case(root_norm))
                        .then(|| {
                            p_norm[root_norm.len()..]
                                .trim_start_matches(['\\', '/'])
                                .to_string()
                        })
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

/// Whether the entry is a supported archive (`.zip`, `.tar.gz`, `.tgz`, `.7z`).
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
        Ok(None) => "Nothing to undo.".into(),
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

fn raw_tag_counts_to_map(raw: HashMap<String, usize>) -> HashMap<FileTag, usize> {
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
}
