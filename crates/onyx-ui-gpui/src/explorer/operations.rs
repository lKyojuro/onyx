use super::*;

pub(super) enum ClipboardCommand {
    Write(FileList),
    Read(oneshot::Sender<Option<FileList>>),
    Moved {
        original: Vec<PathBuf>,
        moved: Vec<PathBuf>,
    },
}

pub(super) enum ClipboardUpdate {
    State {
        has_files: bool,
        external_changed: bool,
    },
    Status(String),
}

#[derive(Default)]
pub(super) struct ClipboardState {
    observed: Option<FileList>,
    fallback: Option<FileList>,
    consumed: Vec<PathBuf>,
}

impl ClipboardState {
    pub(super) fn read(&mut self) -> Option<FileList> {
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

    pub(super) fn write(&mut self, files: FileList) -> Option<String> {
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

pub(super) enum FileOperation {
    Create {
        parent: PathBuf,
        name: String,
    },
    CreateFile {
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
        password: Option<String>,
    },
    ExtractArchiveMembers {
        archive_path: PathBuf,
        inner_paths: Vec<String>,
        dest_dir: PathBuf,
    },
    ZipAdd {
        archive_path: PathBuf,
        target_inner_dir: String,
        sources: Vec<PathBuf>,
    },
    ZipRename {
        archive_path: PathBuf,
        old_inner_path: String,
        new_name: String,
    },
    ZipRemove {
        archive_path: PathBuf,
        inner_paths: Vec<String>,
    },
    RemoteDownload {
        sources: Vec<(RemoteVirtualPath, bool)>,
        creds: RemoteCredentials,
        dest_dir: PathBuf,
    },
    RemoteUpload {
        sources: Vec<PathBuf>,
        dest_dir: RemoteVirtualPath,
        creds: RemoteCredentials,
    },
    RemoteCreateDir {
        parent: RemoteVirtualPath,
        name: String,
        creds: RemoteCredentials,
    },
    RemoteRename {
        source: RemoteVirtualPath,
        name: String,
        creds: RemoteCredentials,
    },
    RemoteDelete {
        targets: Vec<(RemoteVirtualPath, bool)>,
        creds: RemoteCredentials,
    },
    RestoreRecycleItems(Vec<RecycleBinItem>),
    EmptyRecycleBin,
    Undo,
    Redo,
}

impl FileOperation {
    pub(super) fn title(&self) -> &'static str {
        match self {
            Self::Create { .. } => "New folder",
            Self::CreateFile { .. } => "New file",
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
            Self::ExtractArchiveMembers { .. } => "Extract from archive",
            Self::ZipAdd { .. } => "Add to ZIP",
            Self::ZipRename { .. } => "Rename in ZIP",
            Self::ZipRemove { .. } => "Remove from ZIP",
            Self::RemoteDownload { .. } => "Download remote items",
            Self::RemoteUpload { .. } => "Upload to remote",
            Self::RemoteCreateDir { .. } => "New remote folder",
            Self::RemoteRename { .. } => "Rename remote item",
            Self::RemoteDelete { .. } => "Delete remote items",
            Self::RestoreRecycleItems(_) => "Restore",
            Self::EmptyRecycleBin => "Empty Recycle Bin",
            Self::Undo => "Undo",
            Self::Redo => "Redo",
        }
    }

    const fn progress_title(&self) -> &'static str {
        match self {
            Self::Create { .. } => "Creating folder",
            Self::CreateFile { .. } => "Creating file",
            Self::Rename { .. } => "Renaming",
            Self::BatchRename(_) => "Batch renaming",
            Self::Duplicate(_) => "Duplicating",
            Self::Recycle(_) => "Recycling",
            Self::PermanentDelete(_) => "Deleting",
            Self::CopyItems { .. } => "Copying",
            Self::MoveItems { .. } => "Moving",
            Self::CreateArchive { .. } => "Compressing",
            Self::ExtractArchive { .. } => "Extracting",
            Self::ExtractArchiveMembers { .. } => "Extracting from archive",
            Self::ZipAdd { .. } => "Adding to ZIP",
            Self::ZipRename { .. } => "Renaming in ZIP",
            Self::ZipRemove { .. } => "Removing from ZIP",
            Self::RemoteDownload { .. } => "Downloading remote items",
            Self::RemoteUpload { .. } => "Uploading to remote",
            Self::RemoteCreateDir { .. } => "Creating remote folder",
            Self::RemoteRename { .. } => "Renaming remote item",
            Self::RemoteDelete { .. } => "Deleting remote items",
            Self::RestoreRecycleItems(_) => "Restoring",
            Self::EmptyRecycleBin => "Emptying Recycle Bin",
            Self::Undo => "Undoing",
            Self::Redo => "Redoing",
        }
    }

    const fn operation_kind(&self) -> Option<OperationKind> {
        match self {
            Self::Create { .. } | Self::CreateFile { .. } | Self::RemoteCreateDir { .. } => {
                Some(OperationKind::CreateDir)
            }
            Self::Rename { .. } | Self::BatchRename(_) | Self::RemoteRename { .. } => {
                Some(OperationKind::Rename)
            }
            Self::Duplicate(_) => Some(OperationKind::Duplicate),
            Self::Recycle(_) => Some(OperationKind::Recycle),
            Self::PermanentDelete(_) | Self::RemoteDelete { .. } => {
                Some(OperationKind::PermanentDelete)
            }
            Self::CopyItems { .. } | Self::RemoteDownload { .. } | Self::RemoteUpload { .. } => {
                Some(OperationKind::Copy)
            }
            Self::MoveItems { .. } => Some(OperationKind::Move),
            Self::CreateArchive { .. } => Some(OperationKind::CreateArchive),
            Self::ExtractArchive { .. } | Self::ExtractArchiveMembers { .. } => {
                Some(OperationKind::ExtractArchive)
            }
            Self::ZipAdd { .. } => Some(OperationKind::CreateArchive),
            Self::ZipRename { .. } => Some(OperationKind::Rename),
            Self::ZipRemove { .. } => Some(OperationKind::PermanentDelete),
            Self::RestoreRecycleItems(_) | Self::EmptyRecycleBin | Self::Undo | Self::Redo => None,
        }
    }

    pub(super) const fn is_recycle_bin_operation(&self) -> bool {
        matches!(self, Self::RestoreRecycleItems(_) | Self::EmptyRecycleBin)
    }

    pub(super) fn refusal_message(&self) -> Option<&'static str> {
        fn is_forbidden_local_path(path: &Path) -> Option<&'static str> {
            if is_shell_recycle_bin_path(path) || same_path(path, &OnyxExplorer::recycle_bin_path())
            {
                Some("Editing recycled items is not available in the Recycle Bin yet.")
            } else if ArchiveVirtualPath::parse(path).is_some() {
                Some(
                    "Modifying items is read-only inside archives — copy items out to modify them.",
                )
            } else {
                None
            }
        }

        fn check_paths<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Option<&'static str> {
            for path in paths {
                if let Some(msg) = is_forbidden_local_path(path) {
                    return Some(msg);
                }
            }
            None
        }

        match self {
            Self::Create { parent, .. } | Self::CreateFile { parent, .. } => {
                is_forbidden_local_path(parent)
            }
            Self::Rename { source, .. } | Self::Duplicate(source) => {
                is_forbidden_local_path(source)
            }
            Self::BatchRename(pairs) => {
                check_paths(pairs.iter().map(|(source, _)| source.as_path()))
            }
            Self::Recycle(paths) => check_paths(paths.iter().map(PathBuf::as_path)),
            Self::PermanentDelete(request) => {
                check_paths(request.paths.iter().map(PathBuf::as_path))
            }
            Self::CopyItems {
                sources,
                destination,
                ..
            }
            | Self::MoveItems {
                sources,
                destination,
                ..
            } => is_forbidden_local_path(destination)
                .or_else(|| check_paths(sources.iter().map(PathBuf::as_path))),
            Self::CreateArchive {
                sources,
                current_dir,
                ..
            } => is_forbidden_local_path(current_dir)
                .or_else(|| check_paths(sources.iter().map(PathBuf::as_path))),
            Self::ExtractArchive {
                archive_path,
                dest_dir,
                ..
            }
            | Self::ExtractArchiveMembers {
                archive_path,
                dest_dir,
                ..
            } => {
                is_forbidden_local_path(archive_path).or_else(|| is_forbidden_local_path(dest_dir))
            }
            Self::ZipAdd {
                archive_path,
                sources,
                ..
            } => is_forbidden_local_path(archive_path)
                .or_else(|| check_paths(sources.iter().map(PathBuf::as_path))),
            Self::ZipRename { archive_path, .. } | Self::ZipRemove { archive_path, .. } => {
                is_forbidden_local_path(archive_path)
            }
            Self::RemoteDownload { dest_dir, .. } => is_forbidden_local_path(dest_dir),
            Self::RemoteUpload { sources, .. } => check_paths(sources.iter().map(PathBuf::as_path)),
            Self::RemoteCreateDir { .. }
            | Self::RemoteRename { .. }
            | Self::RemoteDelete { .. }
            | Self::RestoreRecycleItems(_)
            | Self::EmptyRecycleBin
            | Self::Undo
            | Self::Redo => None,
        }
    }

    pub(super) fn edited_archive_path(&self) -> Option<PathBuf> {
        match self {
            Self::ZipAdd { archive_path, .. }
            | Self::ZipRename { archive_path, .. }
            | Self::ZipRemove { archive_path, .. } => Some(archive_path.clone()),
            _ => None,
        }
    }

    pub(super) fn extract_password_target(&self) -> Option<(PathBuf, PathBuf)> {
        match self {
            Self::ExtractArchive {
                archive_path,
                dest_dir,
                ..
            } => Some((archive_path.clone(), dest_dir.clone())),
            _ => None,
        }
    }

    pub(super) fn transfer_route_summary(&self) -> (String, String) {
        fn summarize_paths(paths: &[PathBuf]) -> String {
            match paths {
                [] => String::new(),
                [single] => single
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| normalize_display_path(single)),
                [first, ..] => {
                    let first_name = first
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("items");
                    format!("{first_name} (+{})", paths.len() - 1)
                }
            }
        }
        fn summarize_dest(path: &Path) -> String {
            if let Some(remote) = RemoteVirtualPath::parse(path) {
                return format!(
                    "{}://{}{}",
                    remote.protocol.scheme(),
                    remote.host,
                    remote.remote_path
                );
            }
            normalize_display_path(path)
        }
        match self {
            Self::CopyItems {
                sources,
                destination,
                ..
            }
            | Self::MoveItems {
                sources,
                destination,
                ..
            } => (summarize_paths(sources), summarize_dest(destination)),
            Self::RemoteUpload {
                sources, dest_dir, ..
            } => (
                summarize_paths(sources),
                format!(
                    "{}://{}{}",
                    dest_dir.protocol.scheme(),
                    dest_dir.host,
                    dest_dir.remote_path
                ),
            ),
            Self::RemoteDownload {
                sources, dest_dir, ..
            } => {
                let src_label = sources.first().map_or_else(String::new, |(vp, _)| {
                    if sources.len() == 1 {
                        format!("{}://{}{}", vp.protocol.scheme(), vp.host, vp.remote_path)
                    } else {
                        format!(
                            "{}://{} ({} items)",
                            vp.protocol.scheme(),
                            vp.host,
                            sources.len()
                        )
                    }
                });
                (src_label, summarize_dest(dest_dir))
            }
            Self::ExtractArchive {
                archive_path,
                dest_dir,
                ..
            } => (
                summarize_paths(std::slice::from_ref(archive_path)),
                summarize_dest(dest_dir),
            ),
            Self::CreateArchive {
                sources,
                current_dir,
                ..
            } => (summarize_paths(sources), summarize_dest(current_dir)),
            Self::ZipAdd {
                archive_path,
                sources,
                ..
            } => (summarize_paths(sources), summarize_dest(archive_path)),
            Self::ZipRename {
                archive_path,
                old_inner_path,
                ..
            } => (old_inner_path.clone(), summarize_dest(archive_path)),
            Self::ZipRemove {
                archive_path,
                inner_paths,
            } => (
                format!("{} archive item(s)", inner_paths.len()),
                summarize_dest(archive_path),
            ),
            _ => (String::new(), String::new()),
        }
    }

    pub(super) fn clone_retry_template(&self) -> Option<Self> {
        match self {
            Self::CopyItems {
                sources,
                destination,
                conflict,
                per_destination,
            } => Some(Self::CopyItems {
                sources: sources.clone(),
                destination: destination.clone(),
                conflict: *conflict,
                per_destination: per_destination.clone(),
            }),
            Self::MoveItems {
                sources,
                destination,
                conflict,
                per_destination,
                from_cut_clipboard,
            } => Some(Self::MoveItems {
                sources: sources.clone(),
                destination: destination.clone(),
                conflict: *conflict,
                per_destination: per_destination.clone(),
                from_cut_clipboard: *from_cut_clipboard,
            }),
            Self::RemoteUpload {
                sources,
                dest_dir,
                creds,
            } => Some(Self::RemoteUpload {
                sources: sources.clone(),
                dest_dir: dest_dir.clone(),
                creds: creds.clone(),
            }),
            Self::RemoteDownload {
                sources,
                creds,
                dest_dir,
            } => Some(Self::RemoteDownload {
                sources: sources.clone(),
                creds: creds.clone(),
                dest_dir: dest_dir.clone(),
            }),
            _ => None,
        }
    }

    pub(super) fn filter_for_failed(self, failed_paths: &[PathBuf]) -> Option<Self> {
        if failed_paths.is_empty() {
            return Some(self);
        }
        match self {
            Self::CopyItems {
                sources,
                destination,
                conflict,
                per_destination,
            } => {
                let filtered: Vec<PathBuf> = sources
                    .into_iter()
                    .filter(|s| failed_paths.iter().any(|f| same_path(s, f)))
                    .collect();
                (!filtered.is_empty()).then_some(Self::CopyItems {
                    sources: filtered,
                    destination,
                    conflict,
                    per_destination,
                })
            }
            Self::MoveItems {
                sources,
                destination,
                conflict,
                per_destination,
                from_cut_clipboard,
            } => {
                let filtered: Vec<PathBuf> = sources
                    .into_iter()
                    .filter(|s| failed_paths.iter().any(|f| same_path(s, f)))
                    .collect();
                (!filtered.is_empty()).then_some(Self::MoveItems {
                    sources: filtered,
                    destination,
                    conflict,
                    per_destination,
                    from_cut_clipboard,
                })
            }
            Self::RemoteUpload {
                sources,
                dest_dir,
                creds,
            } => {
                let filtered: Vec<PathBuf> = sources
                    .into_iter()
                    .filter(|s| failed_paths.iter().any(|f| same_path(s, f)))
                    .collect();
                (!filtered.is_empty()).then_some(Self::RemoteUpload {
                    sources: filtered,
                    dest_dir,
                    creds,
                })
            }
            Self::RemoteDownload {
                sources,
                creds,
                dest_dir,
            } => {
                let filtered: Vec<(RemoteVirtualPath, bool)> = sources
                    .into_iter()
                    .filter(|(vp, _)| failed_paths.iter().any(|f| same_path(&vp.to_path_buf(), f)))
                    .collect();
                (!filtered.is_empty()).then_some(Self::RemoteDownload {
                    sources: filtered,
                    creds,
                    dest_dir,
                })
            }
            other => Some(other),
        }
    }

    pub(super) async fn run(
        self,
        engine: Arc<FileOperationsEngine>,
        clipboard: mpsc::UnboundedSender<ClipboardCommand>,
        transfer_options: TransferOptions,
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
            Self::CreateFile { parent, name } => {
                affected.push(parent.clone());
                let trimmed = name.trim().to_string();
                tokio::task::spawn_blocking(move || {
                    if trimmed.is_empty()
                        || trimmed.contains('/')
                        || trimmed.contains('\\')
                        || trimmed == "."
                        || trimmed == ".."
                    {
                        return Err(OnyxError::InvalidPath {
                            message: "File name must not be empty or contain path separators."
                                .to_string(),
                        });
                    }
                    let target = parent.join(&trimmed);
                    std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&target)
                        .map_err(|err| OnyxError::OperationFailed {
                            message: format!("Could not create '{}': {err}", target.display()),
                        })?;
                    Ok(OperationReport {
                        succeeded: vec![target],
                        ..OperationReport::default()
                    })
                })
                .await
                .map_err(|err| OnyxError::OperationFailed {
                    message: format!("Create file task join failed: {err}"),
                })?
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
                let fallback = conflict_resolution_from_policy(conflict);
                engine
                    .copy_items_with_options(
                        &sources,
                        &destination,
                        conflict,
                        move |info: &ConflictInfo| {
                            if per_destination.is_empty() {
                                ConflictDecision::for_all(fallback)
                            } else {
                                let resolution = per_destination
                                    .iter()
                                    .find(|(path, _)| same_path(path, &info.destination))
                                    .map_or(fallback, |(_, &res)| res);
                                ConflictDecision::once(resolution)
                            }
                        },
                        transfer_options,
                        cancel,
                        Some(progress),
                    )
                    .await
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
                let fallback = conflict_resolution_from_policy(conflict);
                let report = engine
                    .move_items_with_options(
                        &sources,
                        &destination,
                        conflict,
                        move |info: &ConflictInfo| {
                            if per_destination.is_empty() {
                                ConflictDecision::for_all(fallback)
                            } else {
                                let resolution = per_destination
                                    .iter()
                                    .find(|(path, _)| same_path(path, &info.destination))
                                    .map_or(fallback, |(_, &res)| res);
                                ConflictDecision::once(resolution)
                            }
                        },
                        transfer_options,
                        cancel,
                        Some(progress),
                    )
                    .await;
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
                password,
            } => {
                affected.push(dest_dir.clone());
                add_parent(affected, &dest_dir);
                extract_archive_with_password(
                    archive_path,
                    dest_dir,
                    ConflictPolicy::AutoRename,
                    password,
                    Some(progress),
                    cancel,
                )
                .await
            }
            Self::ExtractArchiveMembers {
                archive_path,
                inner_paths,
                dest_dir,
            } => {
                affected.push(dest_dir.clone());
                add_parent(affected, &dest_dir);
                extract_archive_members(
                    archive_path,
                    inner_paths,
                    dest_dir,
                    ConflictPolicy::AutoRename,
                    Some(progress),
                    cancel,
                )
                .await
            }
            Self::ZipAdd {
                archive_path,
                target_inner_dir,
                sources,
            } => {
                add_parent(affected, &archive_path);
                add_to_zip(archive_path, target_inner_dir, sources, cancel).await
            }
            Self::ZipRename {
                archive_path,
                old_inner_path,
                new_name,
            } => {
                add_parent(affected, &archive_path);
                rename_in_zip(archive_path, old_inner_path, new_name, cancel).await
            }
            Self::ZipRemove {
                archive_path,
                inner_paths,
            } => {
                add_parent(affected, &archive_path);
                remove_from_zip(archive_path, inner_paths, cancel).await
            }
            Self::RemoteDownload {
                sources,
                creds,
                dest_dir,
            } => {
                remote::run_remote_download_op(sources, creds, dest_dir, cancel, progress, affected)
                    .await
            }
            Self::RemoteUpload {
                sources,
                dest_dir,
                creds,
            } => {
                remote::run_remote_upload_op(sources, dest_dir, creds, cancel, progress, affected)
                    .await
            }
            Self::RemoteCreateDir {
                parent,
                name,
                creds,
            } => remote::run_remote_create_dir_op(parent, name, creds, cancel, affected).await,
            Self::RemoteRename {
                source,
                name,
                creds,
            } => remote::run_remote_rename_op(source, name, creds, cancel, affected).await,
            Self::RemoteDelete { targets, creds } => {
                remote::run_remote_delete_op(targets, creds, cancel, progress, affected).await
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
            Self::Redo => return engine.redo_last().await,
        };
        report.map(Some)
    }
}

pub(super) enum OperationEvent {
    Progress(OperationProgress),
    Finished {
        result: OnyxResult<Option<OperationReport>>,
        can_undo: bool,
        can_redo: bool,
        undo_history: UndoHistorySnapshot,
        affected: Vec<PathBuf>,
        is_undo: bool,
        is_redo: bool,
        is_recycle_delete: bool,
        is_recycle_bin_op: bool,
        is_empty_recycle: bool,
    },
}

impl OnyxExplorer {
    // ---- Clipboard Monitor & Async File Operations ----

    pub(super) fn start_clipboard_monitor(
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
                let is_write = matches!(command, Some(Some(ClipboardCommand::Write(_))));
                let prev_observed = clipboard.observed.clone();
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
                let external_changed = !is_write && clipboard.observed != prev_observed;
                if external_changed || has_files != last_has_files {
                    last_has_files = has_files;
                    let _ = update_tx.send(ClipboardUpdate::State {
                        has_files,
                        external_changed,
                    });
                }
            }
        });

        cx.spawn(async move |this, cx| {
            while let Some(update) = update_rx.recv().await {
                let ok = this
                    .update(cx, |explorer, cx| {
                        match update {
                            ClipboardUpdate::State {
                                has_files,
                                external_changed,
                            } => {
                                if external_changed {
                                    explorer.archive_clipboard = None;
                                    explorer.remote_clipboard = None;
                                }
                                explorer.can_paste = has_files;
                                let effective_can_paste = explorer.can_paste();
                                if let Some(menu) = &mut explorer.context_menu {
                                    menu.can_paste = effective_can_paste;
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
        if self.refuse_in_virtual_archive("Creating folders", cx)
            || self.refuse_in_recycle_bin("Creating folders", cx)
        {
            return;
        }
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

    pub fn prompt_new_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refuse_in_virtual_archive("Creating files", cx)
            || self.refuse_in_recycle_bin("Creating files", cx)
        {
            return;
        }
        let parent = self.active_directory();
        if RemoteVirtualPath::parse(&parent).is_some() {
            self.status_message =
                Some("Creating files directly on remote servers is not supported yet.".to_string());
            cx.notify();
            return;
        }
        self.open_prompt(
            PromptKind::NewFile(parent),
            "New file",
            "Enter a file name including its extension (e.g. notes.txt).",
            "New File.txt",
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
        let active_dir = self.active_directory();
        if let Some(vp) = ArchiveVirtualPath::parse(&active_dir)
            && ArchiveFormat::from_path(&vp.archive_path) != Some(ArchiveFormat::Zip)
        {
            self.refuse_in_virtual_archive("Renaming items", cx);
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
        if let Some(avp) = ArchiveVirtualPath::parse(&rename.path) {
            if ArchiveFormat::from_path(&avp.archive_path) != Some(ArchiveFormat::Zip) {
                self.refuse_in_virtual_archive("Renaming items", cx);
                return;
            }
            let parent_vp = ArchiveVirtualPath::new(
                avp.archive_path.clone(),
                avp.inner_path
                    .rsplit_once('/')
                    .map_or("", |(parent, _)| parent),
            );
            let renamed_path = parent_vp.join(&new_name).to_path_buf();
            match rename.pane {
                PaneId::Primary => self.pending_selection = Some(renamed_path),
                PaneId::Secondary => self.secondary.pending_selection = Some(renamed_path),
            }
            self.start_operation(
                FileOperation::ZipRename {
                    archive_path: avp.archive_path,
                    old_inner_path: avp.inner_path,
                    new_name,
                },
                cx,
            );
            return;
        }
        if let Some(rpath) = RemoteVirtualPath::parse(&rename.path) {
            if let Some(parent_vp) = rpath.parent().and_then(|p| RemoteVirtualPath::parse(&p)) {
                let renamed_path = parent_vp.join(&new_name).to_path_buf();
                match rename.pane {
                    PaneId::Primary => self.pending_selection = Some(renamed_path),
                    PaneId::Secondary => self.secondary.pending_selection = Some(renamed_path),
                }
            }
            let creds = self.credentials_for_remote(&rpath);
            self.start_operation(
                FileOperation::RemoteRename {
                    source: rpath,
                    name: new_name,
                    creds,
                },
                cx,
            );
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
        if self.refuse_in_virtual_archive("Permanent deletion", cx)
            || self.refuse_in_recycle_bin("Deleting recycled items", cx)
        {
            return;
        }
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
    pub(super) fn open_prompt(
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
    pub(super) fn step_prompt_focus(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
            PromptKind::NewFolder(parent) => {
                if let Some(rpath) = RemoteVirtualPath::parse(&parent) {
                    let creds = self.credentials_for_remote(&rpath);
                    FileOperation::RemoteCreateDir {
                        parent: rpath,
                        name: input_text,
                        creds,
                    }
                } else {
                    FileOperation::Create {
                        parent,
                        name: input_text,
                    }
                }
            }
            PromptKind::NewFile(parent) => FileOperation::CreateFile {
                parent,
                name: input_text,
            },
            PromptKind::Rename(source) => {
                if let Some(avp) = ArchiveVirtualPath::parse(&source) {
                    if ArchiveFormat::from_path(&avp.archive_path) != Some(ArchiveFormat::Zip) {
                        self.refuse_in_virtual_archive("Renaming items", cx);
                        return;
                    }
                    FileOperation::ZipRename {
                        archive_path: avp.archive_path,
                        old_inner_path: avp.inner_path,
                        new_name: input_text,
                    }
                } else if let Some(rpath) = RemoteVirtualPath::parse(&source) {
                    let creds = self.credentials_for_remote(&rpath);
                    FileOperation::RemoteRename {
                        source: rpath,
                        name: input_text,
                        creds,
                    }
                } else {
                    FileOperation::Rename {
                        source,
                        name: input_text,
                    }
                }
            }
            PromptKind::PermanentDelete(paths) => {
                let first_remote = paths.first().and_then(|p| RemoteVirtualPath::parse(p));
                if let Some(first) = first_remote {
                    let creds = self.credentials_for_remote(&first);
                    let pane = self.active_pane;
                    let targets = paths
                        .into_iter()
                        .filter_map(|p| {
                            RemoteVirtualPath::parse(&p)
                                .map(|rp| (rp, self.pane_remote_entry_is_dir(pane, &p)))
                        })
                        .collect();
                    FileOperation::RemoteDelete { targets, creds }
                } else {
                    FileOperation::PermanentDelete(PermanentDeleteRequest::confirmed(paths))
                }
            }
            PromptKind::EmptyRecycleBin => FileOperation::EmptyRecycleBin,
            PromptKind::ArchivePassword {
                archive_path,
                extract_dest,
            } => {
                if input_text.is_empty() {
                    self.status_message = Some("Archive password cannot be empty.".to_string());
                    cx.notify();
                    return;
                }
                self.archive_passwords
                    .insert(archive_path.clone(), input_text.clone());
                self.archive_listing_cache.remove(&archive_path);
                if let Some(dest_dir) = extract_dest {
                    FileOperation::ExtractArchive {
                        archive_path,
                        dest_dir,
                        password: Some(input_text),
                    }
                } else {
                    let vroot = ArchiveVirtualPath::root(archive_path).to_path_buf();
                    match self.active_pane {
                        PaneId::Primary => self.load_directory(vroot, true, true, cx),
                        PaneId::Secondary => self.load_secondary_directory(vroot, true, true, cx),
                    }
                    return;
                }
            }
        };
        self.start_operation(operation, cx);
    }

    pub fn cut_selection(&mut self, cx: &mut Context<Self>) {
        self.write_selection_to_clipboard(true, cx);
    }

    pub fn copy_selection(&mut self, cx: &mut Context<Self>) {
        self.write_selection_to_clipboard(false, cx);
    }

    pub(super) fn write_selection_to_clipboard(&mut self, cut: bool, cx: &mut Context<Self>) {
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        if self.is_remote_pane(self.active_pane) {
            if cut {
                self.status_message = Some(
                    "Cut is not supported on remote servers — copy items and delete manually if needed."
                        .to_string(),
                );
                cx.notify();
                return;
            }
            let pane = self.active_pane;
            let items: Vec<(RemoteVirtualPath, bool)> = paths
                .iter()
                .filter_map(|p| {
                    RemoteVirtualPath::parse(p)
                        .map(|rp| (rp, self.pane_remote_entry_is_dir(pane, p)))
                })
                .collect();
            if !items.is_empty() {
                let count = items.len();
                self.archive_clipboard = None;
                self.remote_clipboard = Some(items);
                self.can_paste = true;
                self.status_message = Some(format!(
                    "Copied {count} remote item(s) — Paste (Ctrl+V) in a local folder to download."
                ));
                cx.notify();
            }
            return;
        }
        if self.is_virtual_archive_pane(self.active_pane) {
            if cut {
                self.status_message = Some(
                    "Cut is not supported inside archives — use Copy (Ctrl+C) to extract."
                        .to_string(),
                );
                cx.notify();
                return;
            }
            let mut archive_root: Option<PathBuf> = None;
            let mut inner_paths = Vec::new();
            for path in &paths {
                if let Some(vp) = ArchiveVirtualPath::parse(path)
                    && !vp.inner_path.is_empty()
                {
                    if archive_root.is_none() {
                        archive_root = Some(vp.archive_path);
                    }
                    inner_paths.push(vp.inner_path);
                }
            }
            if let Some(archive_path) = archive_root
                && !inner_paths.is_empty()
            {
                let count = inner_paths.len();
                self.remote_clipboard = None;
                self.archive_clipboard = Some((archive_path, inner_paths));
                self.can_paste = true;
                self.status_message = Some(format!(
                    "Copied {count} item(s) from archive — Paste (Ctrl+V) in a folder to extract."
                ));
                cx.notify();
            }
            return;
        }
        self.archive_clipboard = None;
        self.remote_clipboard = None;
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

    pub(super) fn initiate_paste(&mut self, destination: PathBuf, cx: &mut Context<Self>) {
        if Self::is_recycle_bin_path(&destination) {
            self.status_message =
                Some("Editing recycled items is not available in the Recycle Bin yet.".to_string());
            cx.notify();
            return;
        }
        if let Some(dest_avp) = ArchiveVirtualPath::parse(&destination) {
            if ArchiveFormat::from_path(&dest_avp.archive_path) != Some(ArchiveFormat::Zip) {
                self.refuse_in_virtual_archive("Pasting into an archive", cx);
                return;
            }
            if self.remote_clipboard.is_some() || self.archive_clipboard.is_some() {
                self.status_message = Some(
                    "Only local files can be pasted directly into a .zip archive.".to_string(),
                );
                cx.notify();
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
                let files = answer.await.ok().flatten().map(|(sources, _cut)| sources);
                let _ = tx.send(files);
            });
            cx.spawn(async move |this, cx| {
                let sources = rx.await.ok().flatten().unwrap_or_default();
                let _ = this.update(cx, |explorer, cx| {
                    explorer.pending_conflict_check = false;
                    if sources.is_empty() {
                        explorer.status_message = Some(
                            "The clipboard has no local files to add to this ZIP.".to_string(),
                        );
                        cx.notify();
                        return;
                    }
                    explorer.start_operation(
                        FileOperation::ZipAdd {
                            archive_path: dest_avp.archive_path,
                            target_inner_dir: dest_avp.inner_path,
                            sources,
                        },
                        cx,
                    );
                });
            })
            .detach();
            return;
        }
        if let Some(remote_items) = self.remote_clipboard.clone() {
            if RemoteVirtualPath::parse(&destination).is_some() {
                self.status_message = Some(
                    "Direct server-to-server copy is not supported — paste into a local folder first."
                        .to_string(),
                );
                cx.notify();
                return;
            }
            if let Some((first, _)) = remote_items.first() {
                let creds = self.credentials_for_remote(first);
                self.start_operation(
                    FileOperation::RemoteDownload {
                        sources: remote_items,
                        creds,
                        dest_dir: destination,
                    },
                    cx,
                );
            }
            return;
        }
        if let Some((archive_path, inner_paths)) = self.archive_clipboard.clone() {
            if RemoteVirtualPath::parse(&destination).is_some() {
                self.status_message = Some(
                    "Extract archive items to a local folder before uploading to a remote server."
                        .to_string(),
                );
                cx.notify();
                return;
            }
            self.start_operation(
                FileOperation::ExtractArchiveMembers {
                    archive_path,
                    inner_paths,
                    dest_dir: destination,
                },
                cx,
            );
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
        if let Some(dest_vpath) = RemoteVirtualPath::parse(&destination) {
            self.pending_conflict_check = true;
            let clipboard = self.clipboard_tx.clone();
            let runtime = Arc::clone(&self.runtime);
            let creds = self.credentials_for_remote(&dest_vpath);
            let (tx, rx) = oneshot::channel();
            runtime.spawn(async move {
                let (reply, answer) = oneshot::channel();
                let _ = clipboard.send(ClipboardCommand::Read(reply));
                let files = answer.await.ok().flatten().map(|(sources, _cut)| sources);
                let _ = tx.send(files);
            });
            cx.spawn(async move |this, cx| {
                let sources = rx.await.ok().flatten().unwrap_or_default();
                let _ = this.update(cx, |explorer, cx| {
                    explorer.pending_conflict_check = false;
                    if sources.is_empty() {
                        explorer.status_message =
                            Some("The clipboard has no local files to upload.".to_string());
                        cx.notify();
                        return;
                    }
                    explorer.start_operation(
                        FileOperation::RemoteUpload {
                            sources,
                            dest_dir: dest_vpath,
                            creds,
                        },
                        cx,
                    );
                });
            })
            .detach();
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

    pub(super) fn initiate_transfer(
        &mut self,
        kind: TransferKind,
        sources: Vec<PathBuf>,
        destination: PathBuf,
        from_cut_clipboard: bool,
        cx: &mut Context<Self>,
    ) {
        if Self::is_recycle_bin_path(&destination) {
            self.status_message =
                Some("Editing recycled items is not available in the Recycle Bin yet.".to_string());
            cx.notify();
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

    pub(super) fn activate_conflict_focused_slot(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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

    pub(super) fn dispatch_resolved_transfer(
        &mut self,
        transfer: ResolvedTransfer,
        cx: &mut Context<Self>,
    ) {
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
        if self.refuse_in_recycle_bin("Duplicating recycled items", cx)
            || self.refuse_in_virtual_archive("Duplicating items", cx)
            || self.refuse_in_remote("Duplicating remote items", cx)
        {
            return;
        }
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        self.start_operation(FileOperation::Duplicate(entry.path), cx);
    }

    /// Moves the selected item(s) to the Windows Recycle Bin (default safe delete),
    /// or removes selected entries when browsing inside a `.zip` archive.
    pub fn recycle_selection(&mut self, cx: &mut Context<Self>) {
        if self.refuse_in_recycle_bin("Recycling items", cx) {
            return;
        }
        let active_dir = self.active_directory();
        if let Some(vp) = ArchiveVirtualPath::parse(&active_dir) {
            if ArchiveFormat::from_path(&vp.archive_path) != Some(ArchiveFormat::Zip) {
                self.refuse_in_virtual_archive("Deleting items", cx);
                return;
            }
            let inner_paths: Vec<String> = self
                .selected_paths()
                .into_iter()
                .filter_map(|p| ArchiveVirtualPath::parse(&p).map(|avp| avp.inner_path))
                .filter(|inner| !inner.is_empty())
                .collect();
            if inner_paths.is_empty() {
                return;
            }
            self.start_operation(
                FileOperation::ZipRemove {
                    archive_path: vp.archive_path,
                    inner_paths,
                },
                cx,
            );
            return;
        }
        if self.is_remote_pane(self.active_pane) {
            self.status_message = Some(
                "Remote servers have no Recycle Bin — press Shift+Delete to delete permanently."
                    .to_string(),
            );
            cx.notify();
            return;
        }
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        self.start_operation(FileOperation::Recycle(paths), cx);
    }

    pub fn undo(&mut self, cx: &mut Context<Self>) {
        self.start_operation(FileOperation::Undo, cx);
    }

    pub fn redo(&mut self, cx: &mut Context<Self>) {
        self.start_operation(FileOperation::Redo, cx);
    }

    pub fn open_undo_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_command_palette(window, cx);
        self.context_menu = None;
        self.prompt_state = None;
        self.batch_rename = None;
        self.quick_look_open = false;
        self.settings_open = false;
        self.undo_history_open = true;
        self.ui_anim.trigger_modal_open();
        a11y::open_modal(self, ModalSurface::UndoHistory, 0, window, cx);

        let engine = Arc::clone(&self.operations);
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();
        runtime.spawn(async move {
            let can_undo = engine.can_undo().await;
            let can_redo = engine.can_redo().await;
            let snapshot = engine.undo_history_snapshot().await;
            let _ = tx.send((can_undo, can_redo, snapshot));
        });
        cx.spawn(async move |this, cx| {
            if let Ok((can_undo, can_redo, snapshot)) = rx.await {
                let _ = this.update(cx, |explorer, cx| {
                    explorer.can_undo = can_undo;
                    explorer.can_redo = can_redo;
                    explorer.undo_history = snapshot;
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    pub fn close_undo_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.undo_history_open {
            self.undo_history_open = false;
            a11y::close_modal(self, ModalSurface::UndoHistory, window, cx);
            cx.notify();
        }
    }

    #[must_use]
    pub(crate) fn queued_operation_count(&self) -> usize {
        self.queued_operations.len()
    }

    #[must_use]
    pub(crate) fn queued_operation_summaries(&self) -> Vec<(&'static str, String, String)> {
        self.queued_operations
            .iter()
            .map(|op| {
                let (src, dst) = op.transfer_route_summary();
                (op.title(), src, dst)
            })
            .collect()
    }

    pub fn clear_operation_queue(&mut self, cx: &mut Context<Self>) {
        if !self.queued_operations.is_empty() {
            let cleared = self.queued_operations.len();
            self.queued_operations.clear();
            self.status_message = Some(format!("Cleared {cleared} queued operation(s)."));
            cx.notify();
        }
    }

    pub fn retry_failed_operation(&mut self, cx: &mut Context<Self>) {
        let Some(op) = self.last_failed_retry_op.take() else {
            return;
        };
        self.last_operation_report = None;
        self.start_operation(op, cx);
    }

    pub fn dismiss_operation_report(&mut self, cx: &mut Context<Self>) {
        if self.last_operation_report.is_some() || self.last_failed_retry_op.is_some() {
            self.last_operation_report = None;
            self.last_failed_retry_op = None;
            cx.notify();
        }
    }

    pub fn toggle_pause_operation(&mut self, cx: &mut Context<Self>) {
        if let Some(op) = &mut self.active_operation
            && !op.cancelling
            && let Some(gate) = &op.pause_gate
        {
            let paused = gate.toggle();
            op.paused = paused;
            self.status_message = Some(if paused {
                format!("Paused {}…", op.title.to_ascii_lowercase())
            } else {
                format!("Resumed {}.", op.title.to_ascii_lowercase())
            });
            cx.notify();
        }
    }

    pub fn cancel_operation(&mut self, cx: &mut Context<Self>) {
        if let Some(op) = &mut self.active_operation {
            op.cancelling = true;
            op.paused = false;
            if let Some(gate) = &op.pause_gate {
                gate.resume();
            }
            op.cancel.cancel();
            self.status_message = Some("Cancelling file operation…".to_string());
            cx.notify();
        }
    }

    pub(super) fn start_operation(&mut self, operation: FileOperation, cx: &mut Context<Self>) {
        if let Some(message) = operation.refusal_message() {
            self.status_message = Some(message.to_string());
            cx.notify();
            return;
        }
        let is_recycle_bin_op = operation.is_recycle_bin_operation();
        if self.active_operation.is_some() {
            let queued_title = operation.title();
            self.queued_operations.push_back(operation);
            let waiting = self.queued_operations.len();
            self.status_message = Some(format!(
                "Queued {queued_title} ({waiting} operation{} waiting).",
                if waiting == 1 { "" } else { "s" }
            ));
            cx.notify();
            return;
        }
        let title = operation.title();
        let progress_title = operation.progress_title();
        let kind = operation.operation_kind();
        let (source_summary, destination_summary) = operation.transfer_route_summary();
        let mut retry_template = operation.clone_retry_template();
        let edited_archive = operation.edited_archive_path();
        let extract_password_target = operation.extract_password_target();
        let is_transfer = matches!(
            operation,
            FileOperation::CopyItems { .. } | FileOperation::MoveItems { .. }
        );
        let is_move_op = matches!(operation, FileOperation::MoveItems { .. });
        let is_local_rename = matches!(
            operation,
            FileOperation::Rename { .. } | FileOperation::BatchRename(_)
        );
        let is_undo = matches!(operation, FileOperation::Undo);
        let is_redo = matches!(operation, FileOperation::Redo);
        let is_recycle_delete = matches!(operation, FileOperation::Recycle(_));
        let is_empty_recycle = matches!(operation, FileOperation::EmptyRecycleBin);
        let cancel = CancellationToken::new();
        let pause_gate = is_transfer.then(PauseGate::new);
        let verify_after_copy = is_transfer && self.config.verify_transfers;
        let transfer_options = TransferOptions {
            pause_gate: pause_gate.clone(),
            verify_after_copy,
        };
        self.status_message = None;
        self.last_operation_report = None;
        self.last_failed_retry_op = None;
        self.ui_anim.trigger_transfer_open();
        self.active_operation = Some(ActiveOperation {
            title: progress_title,
            kind,
            source_summary: source_summary.clone(),
            destination_summary: destination_summary.clone(),
            current_item: String::new(),
            completed_items: 0,
            total_items: 0,
            bytes_done: 0,
            bytes_total: 0,
            error: None,
            paused: false,
            pause_gate,
            verify_after_copy,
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
                    transfer_options,
                    cancel,
                    progress_tx,
                    &mut affected,
                ),
                drain,
            );
            let can_undo = engine.can_undo().await;
            let can_redo = engine.can_redo().await;
            let undo_history = engine.undo_history_snapshot().await;
            let _ = event_tx.send(OperationEvent::Finished {
                result,
                can_undo,
                can_redo,
                undo_history,
                affected,
                is_undo,
                is_redo,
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
                            can_redo,
                            undo_history,
                            affected,
                            is_undo,
                            is_redo,
                            is_recycle_delete,
                            is_recycle_bin_op,
                            is_empty_recycle,
                        } => {
                            let succeeded = result.is_ok();
                            let succeeded_count = match &result {
                                Ok(Some(report)) => report.succeeded.len(),
                                _ => 0,
                            };
                            let rename_pairs = if is_local_rename && let Ok(Some(report)) = &result
                            {
                                extract_rename_pairs(report)
                            } else {
                                Vec::new()
                            };
                            explorer.active_operation = None;
                            explorer.can_undo = can_undo;
                            explorer.can_redo = can_redo;
                            explorer.undo_history = undo_history;

                            match &result {
                                Ok(Some(report)) if !report.failed.is_empty() => {
                                    let failed_paths: Vec<PathBuf> =
                                        report.failed.iter().map(|(p, _)| p.clone()).collect();
                                    let retry_op = retry_template
                                        .take()
                                        .and_then(|t| t.filter_for_failed(&failed_paths));
                                    let can_retry = retry_op.is_some();
                                    explorer.last_failed_retry_op = retry_op;
                                    explorer.last_operation_report =
                                        Some(OperationFailureSummary {
                                            title,
                                            source_summary: source_summary.clone(),
                                            destination_summary: destination_summary.clone(),
                                            succeeded: report.succeeded.len(),
                                            skipped: report.skipped.len(),
                                            failures: report.failed.clone(),
                                            can_retry,
                                            cancelled: false,
                                        });
                                }
                                Err(OnyxError::Cancelled) => {
                                    if let Some(retry_op) = retry_template.take() {
                                        explorer.last_failed_retry_op = Some(retry_op);
                                        explorer.last_operation_report =
                                            Some(OperationFailureSummary {
                                                title,
                                                source_summary: source_summary.clone(),
                                                destination_summary: destination_summary.clone(),
                                                succeeded: 0,
                                                skipped: 0,
                                                failures: Vec::new(),
                                                can_retry: true,
                                                cancelled: true,
                                            });
                                    }
                                }
                                Err(err) => {
                                    let msg = err.to_string();
                                    if let Some((arch_path, dest_dir)) = &extract_password_target
                                        && (msg.contains("Password-protected")
                                            || msg.contains("Incorrect password"))
                                    {
                                        explorer.pending_archive_password_prompt =
                                            Some((arch_path.clone(), Some(dest_dir.clone())));
                                    }
                                    let label = if source_summary.is_empty() {
                                        title.to_string()
                                    } else {
                                        source_summary.clone()
                                    };
                                    let retry_op = retry_template.take();
                                    let can_retry = retry_op.is_some();
                                    explorer.last_failed_retry_op = retry_op;
                                    explorer.last_operation_report =
                                        Some(OperationFailureSummary {
                                            title,
                                            source_summary: source_summary.clone(),
                                            destination_summary: destination_summary.clone(),
                                            succeeded: 0,
                                            skipped: 0,
                                            failures: vec![(PathBuf::from(label), msg)],
                                            can_retry,
                                            cancelled: false,
                                        });
                                }
                                _ => {}
                            }

                            explorer.status_message = Some(operation_message(title, result));
                            if let Some(arch_path) = &edited_archive {
                                explorer.archive_listing_cache.remove(arch_path);
                                let pri = explorer.current_path().to_path_buf();
                                if ArchiveVirtualPath::parse(&pri)
                                    .is_some_and(|vp| same_path(&vp.archive_path, arch_path))
                                {
                                    explorer.load_directory(pri, false, false, cx);
                                }
                                if explorer.dual_pane {
                                    let sec = explorer.secondary.path.clone();
                                    if ArchiveVirtualPath::parse(&sec)
                                        .is_some_and(|vp| same_path(&vp.archive_path, arch_path))
                                    {
                                        explorer.load_secondary_directory(sec, false, false, cx);
                                    }
                                }
                            }
                            if is_undo || is_redo {
                                explorer.directories.clear();
                                explorer.refresh(cx);
                            } else if is_recycle_bin_op {
                                if is_empty_recycle && succeeded {
                                    explorer.recycle_bin_has_items = false;
                                    explorer.ui_anim.trigger_recycle_emptied();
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
                                    if succeeded_count > 0 {
                                        explorer.ui_anim.trigger_recycle_added(succeeded_count);
                                    }
                                } else if is_transfer && succeeded && succeeded_count > 0 {
                                    let verb = if is_move_op { "Moved" } else { "Copied" };
                                    explorer.ui_anim.trigger_drop_confirm(format!(
                                        "{verb} {succeeded_count} item{}",
                                        if succeeded_count == 1 { "" } else { "s" }
                                    ));
                                    explorer.ui_anim.trigger_land_pop(affected.iter().cloned());
                                } else if succeeded && !is_recycle_delete && !affected.is_empty() {
                                    explorer.ui_anim.trigger_land_pop(affected.iter().cloned());
                                }
                                explorer.refresh_affected_paths(&affected, cx);
                            }
                            if !rename_pairs.is_empty() {
                                explorer.migrate_tags_for_renames(rename_pairs, cx);
                            }
                            while let Some(next_op) = explorer.queued_operations.pop_front() {
                                if let Some(message) = next_op.refusal_message() {
                                    explorer.status_message = Some(message.to_string());
                                    continue;
                                }
                                explorer.start_operation(next_op, cx);
                                break;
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

    pub(super) fn refresh_affected_paths(&mut self, affected: &[PathBuf], cx: &mut Context<Self>) {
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

    pub(super) fn migrate_tags_for_renames(
        &mut self,
        pairs: Vec<(PathBuf, PathBuf)>,
        cx: &mut Context<Self>,
    ) {
        if pairs.is_empty() {
            return;
        }
        for (old_path, new_path) in &pairs {
            if let Some(tags) = self.entry_tags.remove(&rename_tag_key(old_path)) {
                self.entry_tags.insert(rename_tag_key(new_path), tags);
            }
        }
        let existing_store = self.metadata_store.clone();
        let meta_db_path = self
            .config_store
            .dir()
            .join("cache")
            .join("metadata.sqlite");
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel::<Option<Arc<MetadataStore>>>();
        runtime.spawn_blocking(move || {
            let store = match existing_store {
                Some(s) => s,
                None => match MetadataStore::open(&meta_db_path) {
                    Ok(s) => Arc::new(s),
                    Err(err) => {
                        eprintln!(
                            "failed to open MetadataStore '{}' for tag rename migration: {err}",
                            meta_db_path.display()
                        );
                        let _ = tx.send(None);
                        return;
                    }
                },
            };
            for (old_path, new_path) in &pairs {
                if let Err(err) = store.rename_tagged_path(old_path, new_path) {
                    eprintln!(
                        "failed to migrate tags from '{}' to '{}': {err}",
                        old_path.display(),
                        new_path.display()
                    );
                }
            }
            let _ = tx.send(Some(store));
        });
        cx.spawn(async move |this, cx| {
            let Ok(Some(store)) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                if explorer.metadata_store.is_none() {
                    explorer.metadata_store = Some(store);
                }
                if let Some(active) = explorer.active_tag_filter() {
                    explorer.reload_tag_view(active, cx);
                } else {
                    explorer.refresh_tags_for_visible_entries(cx);
                }
            });
        })
        .detach();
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

    pub(super) fn folder_app_menu_entries(&self) -> Vec<(usize, String)> {
        self.folder_apps
            .iter()
            .enumerate()
            .map(|(idx, app)| (idx, app.label.clone()))
            .collect()
    }

    pub fn open_directory_in_app_index(
        &mut self,
        dir: PathBuf,
        app_idx: usize,
        cx: &mut Context<Self>,
    ) {
        if ArchiveVirtualPath::parse(&dir).is_some()
            || RemoteVirtualPath::parse(&dir).is_some()
            || Self::is_recycle_bin_path(&dir)
        {
            self.status_message =
                Some("Opening virtual folders in external apps is not supported.".to_string());
            cx.notify();
            return;
        }
        let Some(app) = self.folder_apps.get(app_idx).cloned() else {
            return;
        };
        let label = app.label.clone();
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();
        runtime.spawn_blocking(move || {
            let _ = tx.send(launch_folder_in_app(&dir, &app.executable, &app.extra_args));
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                explorer.status_message = Some(match result {
                    Ok(()) => format!("Opened in {label}."),
                    Err(err) => err.to_string(),
                });
                cx.notify();
            });
        })
        .detach();
    }

    pub fn open_active_directory_in_app_id(&mut self, app_id: &str, cx: &mut Context<Self>) {
        if let Some(idx) = self
            .folder_apps
            .iter()
            .position(|app| app.id.eq_ignore_ascii_case(app_id))
        {
            let dir = self.active_directory();
            self.open_directory_in_app_index(dir, idx, cx);
        } else {
            self.status_message = Some(format!(
                "Application '{app_id}' was not detected on this system."
            ));
            cx.notify();
        }
    }

    pub fn show_properties(&mut self, cx: &mut Context<Self>) {
        let path = self
            .selected_entry()
            .map_or_else(|| self.active_directory(), |e| e.path.clone());
        self.spawn_shell_task(path, show_properties_dialog, cx);
    }

    pub(super) fn spawn_shell_task(
        &mut self,
        path: PathBuf,
        action: impl FnOnce(&Path) -> OnyxResult<()> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.refuse_in_recycle_bin("That Shell action", cx)
            || ArchiveVirtualPath::parse(&path).is_some()
                && self.refuse_in_virtual_archive("That Shell action", cx)
            || RemoteVirtualPath::parse(&path).is_some()
                && self.refuse_in_remote("That Shell action", cx)
        {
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
}

fn rename_tag_key(path: &Path) -> String {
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

fn extract_rename_pairs(report: &OperationReport) -> Vec<(PathBuf, PathBuf)> {
    match &report.undo_action {
        Some(UndoAction::ReverseRename { from, to }) => vec![(to.clone(), from.clone())],
        Some(UndoAction::ReverseMoves(moves)) => moves
            .iter()
            .map(|(new_path, old_path)| (old_path.clone(), new_path.clone()))
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_local_operation_is_not_blocked_by_path_validation() {
        let copy_op = FileOperation::CopyItems {
            sources: vec![PathBuf::from(r"C:\Source\a.txt")],
            destination: PathBuf::from(r"C:\Dest"),
            conflict: ConflictPolicy::AutoRename,
            per_destination: HashMap::new(),
        };
        assert!(copy_op.refusal_message().is_none());

        let extract_op = FileOperation::ExtractArchiveMembers {
            archive_path: PathBuf::from(r"C:\Archives\bundle.zip"),
            inner_paths: vec!["docs/readme.md".to_string()],
            dest_dir: PathBuf::from(r"C:\Dest"),
        };
        assert!(extract_op.refusal_message().is_none());
    }

    #[test]
    fn operations_targeting_recycle_bin_or_virtual_archive_are_refused_by_own_paths() {
        let recycle_create = FileOperation::Create {
            parent: OnyxExplorer::recycle_bin_path(),
            name: "folder".to_string(),
        };
        assert!(recycle_create.refusal_message().is_some());

        let archive_copy = FileOperation::CopyItems {
            sources: vec![PathBuf::from(r"C:\Src\a.txt")],
            destination: ArchiveVirtualPath::root(PathBuf::from(r"C:\Dest\test.zip")).to_path_buf(),
            conflict: ConflictPolicy::AutoRename,
            per_destination: HashMap::new(),
        };
        assert!(archive_copy.refusal_message().is_some());

        assert!(FileOperation::EmptyRecycleBin.refusal_message().is_none());
        assert!(FileOperation::Undo.refusal_message().is_none());
    }

    #[test]
    fn extract_rename_pairs_maps_single_and_batch_rename_undo_actions() {
        let single_report = OperationReport {
            succeeded: vec![PathBuf::from(r"C:\Work\new.txt")],
            undo_action: Some(UndoAction::ReverseRename {
                from: PathBuf::from(r"C:\Work\new.txt"),
                to: PathBuf::from(r"C:\Work\old.txt"),
            }),
            ..OperationReport::default()
        };
        assert_eq!(
            extract_rename_pairs(&single_report),
            vec![(
                PathBuf::from(r"C:\Work\old.txt"),
                PathBuf::from(r"C:\Work\new.txt")
            )]
        );

        let batch_report = OperationReport {
            succeeded: vec![
                PathBuf::from(r"C:\Work\img_01.jpg"),
                PathBuf::from(r"C:\Work\img_02.jpg"),
            ],
            undo_action: Some(UndoAction::ReverseMoves(vec![
                (
                    PathBuf::from(r"C:\Work\img_01.jpg"),
                    PathBuf::from(r"C:\Work\a.jpg"),
                ),
                (
                    PathBuf::from(r"C:\Work\img_02.jpg"),
                    PathBuf::from(r"C:\Work\b.jpg"),
                ),
            ])),
            ..OperationReport::default()
        };
        assert_eq!(
            extract_rename_pairs(&batch_report),
            vec![
                (
                    PathBuf::from(r"C:\Work\a.jpg"),
                    PathBuf::from(r"C:\Work\img_01.jpg")
                ),
                (
                    PathBuf::from(r"C:\Work\b.jpg"),
                    PathBuf::from(r"C:\Work\img_02.jpg")
                ),
            ]
        );

        let non_rename_report = OperationReport {
            undo_action: Some(UndoAction::RemoveCreatedDir(PathBuf::from(r"C:\Work\New"))),
            ..OperationReport::default()
        };
        assert!(extract_rename_pairs(&non_rename_report).is_empty());
    }
}
