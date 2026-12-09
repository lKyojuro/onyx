use super::*;

impl OnyxExplorer {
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
        if ArchiveVirtualPath::parse(&destination_dir).is_some() {
            self.status_message =
                Some("Archives are read-only — copy items out to modify them.".to_string());
            cx.notify();
            return;
        }
        if drag
            .sources
            .iter()
            .any(|src| ArchiveVirtualPath::parse(src).is_some())
        {
            let mut archive_root: Option<PathBuf> = None;
            let mut inner_paths = Vec::new();
            for src in &drag.sources {
                if let Some(vp) = ArchiveVirtualPath::parse(src)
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
                self.ui_anim.trigger_drop_tuck(
                    drag.source.clone(),
                    drag.is_dir,
                    drag.ghost_pos,
                    drag.tilt_deg,
                );
                self.ui_anim.trigger_absorb_pulse(destination_dir.clone());
                self.start_operation(
                    FileOperation::ExtractArchiveMembers {
                        archive_path,
                        inner_paths,
                        dest_dir: destination_dir,
                    },
                    cx,
                );
            }
            return;
        }
        if drag
            .sources
            .iter()
            .any(|src| RemoteVirtualPath::parse(src).is_some())
            || RemoteVirtualPath::parse(&destination_dir).is_some()
        {
            self.ui_anim.trigger_drop_tuck(
                drag.source.clone(),
                drag.is_dir,
                drag.ghost_pos,
                drag.tilt_deg,
            );
            self.ui_anim.trigger_absorb_pulse(destination_dir.clone());
            self.handle_remote_drop_to(drag.sources, destination_dir, cx);
            return;
        }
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
        self.ui_anim.trigger_drop_tuck(
            drag.source.clone(),
            drag.is_dir,
            drag.ghost_pos,
            drag.tilt_deg,
        );
        self.ui_anim.trigger_absorb_pulse(destination_dir.clone());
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

    /// Whether `path` is one of the source items currently held in an armed drag.
    #[must_use]
    pub(crate) fn is_dragging_path(&self, path: &Path) -> bool {
        self.drag
            .as_ref()
            .is_some_and(|drag| drag.armed && drag.sources.iter().any(|src| same_path(src, path)))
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
        if drag
            .sources
            .iter()
            .any(|src| RemoteVirtualPath::parse(src).is_some())
        {
            self.status_message =
                Some("Drag onto another Onyx pane or folder to download remote files.".to_string());
            cx.notify();
            return;
        }
        cx.notify();
        // The pointer already left the client area, so the drag image is anchored
        // at the point the drag started from: that is where the held item sits.
        let drag_image = drag_image_source(window, drag.origin);
        self.start_external_drag(drag.sources, drag_image, cx);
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
        self.handle_external_path_list_drop_to(paths.paths(), destination, cx);
    }

    pub(super) fn handle_external_path_list_drop_to(
        &mut self,
        raw_paths: &[PathBuf],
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
        if let Some(message) = external_drop_destination_error(&destination) {
            self.status_message = Some(message.to_string());
            cx.notify();
            return;
        }
        if raw_paths.is_empty() {
            return;
        }
        if RemoteVirtualPath::parse(&destination).is_some() {
            self.handle_remote_drop_to(raw_paths.to_vec(), destination, cx);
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
                self.handle_external_path_list_drop_to(&drop.paths, destination, cx);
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
    pub(super) fn start_external_drag(
        &mut self,
        sources: Vec<PathBuf>,
        drag_image: Option<DragImageSource>,
        cx: &mut Context<Self>,
    ) {
        if self.external_drag_active || sources.is_empty() {
            return;
        }
        self.external_drag_active = true;
        self.external_drag_returned_inside = false;
        self.status_message = Some("Drag the selection into another application.".to_string());
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result =
                start_external_file_drag(&sources, drag_image).map_err(|err| err.to_string());
            let _ = this.update(cx, |explorer, cx| {
                explorer.finish_external_drag(result, sources, cx);
            });
        })
        .detach();
    }

    /// Reports the OLE outcome and keeps the panes in sync with the shell.
    pub(super) fn finish_external_drag(
        &mut self,
        result: Result<DragOutcome, String>,
        sources: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.external_drag_active = false;
        let returned_inside = std::mem::take(&mut self.external_drag_returned_inside);
        let runtime = Arc::clone(&self.runtime);
        let sources_for_check = sources.clone();
        let (tx, rx) = oneshot::channel();
        runtime.spawn_blocking(move || {
            let all_still_exist = sources_for_check.iter().all(|src| src.exists());
            let _ = tx.send(all_still_exist);
        });

        cx.spawn(async move |this, cx| {
            let Ok(source_still_exists) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                if let Some(first) = sources.first() {
                    log_drag(format!(
                        "finished count={} first={} outcome={:?} returned_inside={} still_exists={}",
                        sources.len(),
                        first.display(),
                        result.as_ref().map(|outcome| format!("{outcome:?}")),
                        returned_inside,
                        source_still_exists,
                    ));
                }
                let mut affected = Vec::with_capacity(sources.len());
                for source in &sources {
                    add_parent(&mut affected, source);
                }

                let (should_refresh, message) =
                    resolve_external_drag_outcome(result, returned_inside, source_still_exists);
                if should_refresh {
                    explorer.refresh_affected_paths(&affected, cx);
                }
                explorer.status_message = Some(message);
                cx.notify();
            });
        })
        .detach();
    }
}

pub(super) fn external_drop_destination_error(destination: &Path) -> Option<&'static str> {
    if OnyxExplorer::is_recycle_bin_path(destination) {
        Some("Dropping files here is not available in Recycle Bin.")
    } else if ArchiveVirtualPath::parse(destination).is_some() {
        Some("Archives are read-only — copy items out to modify them.")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_drop_destination_rejects_recycle_bin_and_virtual_archives() {
        assert!(external_drop_destination_error(&OnyxExplorer::recycle_bin_path()).is_some());
        assert!(
            external_drop_destination_error(
                &ArchiveVirtualPath::root(PathBuf::from(r"C:\Temp\bundle.zip")).to_path_buf(),
            )
            .is_some()
        );
        assert!(
            external_drop_destination_error(
                &ArchiveVirtualPath::new(PathBuf::from(r"C:\Temp\bundle.7z"), "sub").to_path_buf(),
            )
            .is_some()
        );
        assert!(external_drop_destination_error(Path::new(r"C:\Temp\Dest")).is_none());
    }
}
