use super::*;

impl OnyxExplorer {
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
        let folder_apps = self.folder_app_menu_entries();
        self.context_menu = Some(
            ContextMenuState::new(
                ContextMenuTarget::Item {
                    index: idx,
                    path: entry.path,
                    is_dir,
                },
                f32::from(position.x),
                f32::from(position.y),
                self.can_paste,
            )
            .with_folder_apps(folder_apps),
        );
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
        let folder_apps = self.folder_app_menu_entries();
        self.context_menu = Some(
            ContextMenuState::new(
                ContextMenuTarget::Background {
                    dir_path: self.active_directory(),
                    pane: active_pane,
                    has_folder_override: has_override,
                },
                f32::from(position.x),
                f32::from(position.y),
                self.can_paste,
            )
            .with_folder_apps(folder_apps),
        );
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
            (ContextMenuAction::SetDesktopWallpaper, ContextMenuTarget::Item { path, .. }) => {
                let runtime = Arc::clone(&self.runtime);
                let (tx, rx) = oneshot::channel();
                runtime.spawn_blocking(move || {
                    let _ = tx.send(set_desktop_wallpaper(&path));
                });
                cx.spawn(async move |this, cx| {
                    let Ok(result) = rx.await else {
                        return;
                    };
                    let _ = this.update(cx, |explorer, cx| {
                        explorer.status_message = Some(match result {
                            Ok(()) => "Desktop background updated.".to_string(),
                            Err(err) => err.to_string(),
                        });
                        cx.notify();
                    });
                })
                .detach();
            }
            (ContextMenuAction::SetLockScreenWallpaper, ContextMenuTarget::Item { path, .. }) => {
                self.status_message = Some("Updating lock screen...".to_string());
                cx.notify();
                let runtime = Arc::clone(&self.runtime);
                let (tx, rx) = oneshot::channel();
                runtime.spawn_blocking(move || {
                    let _ = tx.send(set_lock_screen_wallpaper(&path));
                });
                cx.spawn(async move |this, cx| {
                    let Ok(result) = rx.await else {
                        return;
                    };
                    let _ = this.update(cx, |explorer, cx| {
                        explorer.status_message = Some(match result {
                            Ok(()) => "Lock screen background updated.".to_string(),
                            Err(err) => err.to_string(),
                        });
                        cx.notify();
                    });
                })
                .detach();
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
            (
                ContextMenuAction::OpenInFolderApp(app_idx),
                ContextMenuTarget::Item { path, is_dir, .. },
            ) => {
                let dir = if is_dir {
                    path
                } else {
                    self.active_directory()
                };
                self.open_directory_in_app_index(dir, app_idx, cx);
            }
            (
                ContextMenuAction::OpenInFolderApp(app_idx),
                ContextMenuTarget::Background { dir_path, .. },
            ) => {
                self.open_directory_in_app_index(dir_path, app_idx, cx);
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
            (ContextMenuAction::NewFile, ContextMenuTarget::Background { dir_path, .. }) => {
                if RemoteVirtualPath::parse(&dir_path).is_some() {
                    self.status_message = Some(
                        "Creating files directly on remote servers is not supported yet."
                            .to_string(),
                    );
                    cx.notify();
                } else {
                    self.open_prompt(
                        PromptKind::NewFile(dir_path),
                        "New file",
                        "Enter a file name including its extension (e.g. notes.txt).",
                        "New File.txt",
                        "Create",
                        window,
                        cx,
                    );
                }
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

    pub(super) fn trigger_native_shell_menu(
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

    pub(super) fn refresh_tree_subtree(
        &mut self,
        pane: PaneId,
        subdir: PathBuf,
        cx: &mut Context<Self>,
    ) {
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

    pub(super) fn handle_watch_event(
        &mut self,
        pane: PaneId,
        changed_path: &Path,
        needs_rescan: bool,
        cx: &mut Context<Self>,
    ) {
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
                if (needs_rescan
                    || same_path(changed_path, &current)
                    || changed_path.starts_with(&current))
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
                if (needs_rescan
                    || same_path(changed_path, &current)
                    || changed_path.starts_with(&current))
                    && !self.secondary.is_loading
                {
                    self.load_secondary_directory(current, false, false, cx);
                }
            }
        }
    }
}
