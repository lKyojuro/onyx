//! Asynchronous filesystem engine and change watcher for Onyx.

mod engine;
mod folder_size;
mod git;
pub mod remote;
mod watcher;

pub use engine::{
    DEFAULT_FLATTEN_MAX_DEPTH, DEFAULT_FLATTEN_MAX_ENTRIES, DirBatch, EnumerationOptions, FsEngine,
};
pub use folder_size::{
    DEFAULT_MAX_FOLDER_SIZE_ENTRIES, FolderSizeResult, FolderSizeScanOutput, SubtreeFolderSize,
    compute_folder_size, compute_folder_size_with_subtrees,
};
pub use git::{
    GitDirStatus, GitFileStatus, find_git_repo_root, normalize_git_lookup_path,
    parse_git_status_porcelain, query_git_dir_status, read_git_branch,
};
pub use remote::{RemoteClient, RemoteCredentials};
pub use watcher::{DEFAULT_DEBOUNCE_DURATION, DirectoryWatcher, WatchEvent};
