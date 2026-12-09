//! Centralized safe file operations engine for Onyx.
//!
//! All filesystem I/O executes off the caller/UI thread via `tokio::task::spawn_blocking`,
//! enforces data-integrity invariants (Recycle Bin default, explicit permanent-delete opt-in,
//! recursion guards, symlink/junction cycle safety, disk-space preflight, cancellation),
//! and maintains a bounded undo journal.

pub mod archive;
pub mod batch_rename;
pub mod engine;
pub mod path_guard;
pub mod recycler;
pub mod types;
pub mod undo;

pub use archive::{
    ArchiveEntry, ArchiveFormat, ArchiveLimits, DEFAULT_MAX_ARCHIVE_ENTRIES,
    DEFAULT_MAX_ARCHIVE_UNCOMPRESSED_BYTES, DEFAULT_MAX_COMPRESSION_RATIO, add_to_zip,
    archive_preview_temp_root, cleanup_archive_preview_temp_root, create_archive, extract_archive,
    extract_archive_member_to_temp, extract_archive_members, extract_archive_with_limits,
    extract_archive_with_password, is_supported_archive_path, list_archive_entries,
    list_archive_entries_with_limits, list_archive_entries_with_password,
    list_archive_folder_entries, remove_from_zip, rename_in_zip,
};
pub use batch_rename::{
    BatchRenamePreviewItem, BatchRenameRule, CaseTransform, apply_batch_rename_blocking,
    preview_batch_rename,
};
pub use engine::FileOperationsEngine;
pub use path_guard::{
    generate_auto_rename_path, generate_keep_both_path, is_same_or_descendant, validate_item_name,
};
pub use recycler::{Recycler, SpaceChecker, WindowsRecycler, WindowsSpaceChecker};
pub use types::{
    ConflictDecision, ConflictInfo, ConflictPolicy, ConflictResolution, ConflictResolver,
    OperationKind, OperationProgress, OperationReport, PauseGate, PermanentDeleteRequest,
    TransferOptions,
};
pub use undo::{
    DEFAULT_UNDO_CAPACITY, RedoAction, RedoEntry, UndoAction, UndoEntry, UndoHistoryItem,
    UndoHistorySnapshot, UndoJournal,
};
