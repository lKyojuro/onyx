use super::*;

impl OnyxExplorer {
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

    pub(super) fn pane_columns_mut(&mut self, pane: PaneId) -> &mut ColumnConfig {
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
    pub fn pane_list_scroll(&self, pane: PaneId) -> &ScrollHandle {
        match pane {
            PaneId::Primary => &self.list_scroll_handle,
            PaneId::Secondary => &self.secondary.list_scroll_handle,
        }
    }

    pub(super) fn pane_list_smooth(&mut self, pane: PaneId) -> &mut SmoothScroll {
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
    /// Active details-list row height in logical pixels derived from `UiDensity`.
    #[must_use]
    pub fn row_height(&self) -> f32 {
        self.config.ui_density.row_height_px()
    }

    /// Active details-row icon size in logical pixels derived from `UiDensity`.
    #[must_use]
    pub fn row_icon_size(&self) -> f32 {
        self.config.ui_density.icon_size_px()
    }

    pub(super) fn pane_grid_columns(&self, pane: PaneId) -> usize {
        let width = f32::from(self.pane_list_scroll(pane).bounds().size.width).max(0.0);
        if width > 0.0 {
            file_pane::compute_grid_columns_for(width, self.pane_grid_size(pane))
        } else {
            4
        }
    }

    pub(super) fn list_scroll_max(&self, pane: PaneId) -> f32 {
        let viewport = self.list_viewport_height(pane);
        if viewport <= 0.0 {
            return f32::from(self.pane_list_scroll(pane).max_offset().y).abs();
        }
        if self.pane_view_mode(pane) == ViewMode::Grid {
            let cols = self.pane_grid_columns(pane);
            let rows = self.pane_entries(pane).len().div_ceil(cols);
            return (content_height(rows, self.pane_grid_size(pane).row_height()) - viewport)
                .max(0.0);
        }
        (content_height(self.pane_entries(pane).len(), self.row_height()) - viewport).max(0.0)
    }

    pub(super) fn list_viewport_height(&self, pane: PaneId) -> f32 {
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

    pub(super) fn pane_list_smooth_ref(&self, pane: PaneId) -> &SmoothScroll {
        match pane {
            PaneId::Primary => &self.list_scroll,
            PaneId::Secondary => &self.secondary.list_scroll,
        }
    }

    /// Steps both panes' scroll easing for the frame being rendered right now (no extra notify lag).
    pub(super) fn step_list_scroll_for_render(&mut self, now: Instant) -> bool {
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
        running
    }

    /// Wheel input over the file list or grid: eases the offset instead of jumping.
    pub fn wheel_list(
        &mut self,
        pane: PaneId,
        event: &ScrollEvent,
        line_height: f32,
        cx: &mut Context<Self>,
    ) {
        if self.settings_open
            || self.command_palette.is_some()
            || self.prompt_state.is_some()
            || self.conflict_dialog.is_some()
            || self.archive.is_some()
            || self.quick_look_open
            || self.undo_history_open
            || self.batch_rename.is_some()
            || self.network_connect_dialog.is_some()
            || self.remote_connect_dialog.is_some()
            || self.context_menu.is_some()
        {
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
            let settled = smooth.offset();
            self.pane_list_scroll(pane)
                .set_offset(point(px(0.0), px(-settled)));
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

    /// Scrolls so the selected row or grid card stays inside the viewport.
    pub fn reveal_list_row(&mut self, pane: PaneId, index: usize, cx: &mut Context<Self>) {
        let max = self.list_scroll_max(pane);
        let viewport = match self.list_viewport_height(pane) {
            height if height > 0.0 => height,
            _ => return,
        };
        let (row_index, row_h) = if self.pane_view_mode(pane) == ViewMode::Grid {
            let cols = self.pane_grid_columns(pane);
            (index / cols, self.pane_grid_size(pane).row_height())
        } else {
            (index, self.row_height())
        };
        let offset = self.pane_list_smooth_ref(pane).offset();
        let target = keep_visible(offset, row_index, viewport, row_h, max);
        let smooth = self.pane_list_smooth(pane);
        smooth.set_max(max);
        smooth.scroll_to(target, Instant::now());
        cx.notify();
    }

    /// Arms one display-vsync frame callback to keep scrolling locked to the monitor refresh rate.
    pub(super) fn arm_scroll_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.scroll_frame_armed {
            return;
        }
        self.scroll_frame_armed = true;
        let this = cx.entity();
        window.on_next_frame(move |_window, cx| {
            this.update(cx, |explorer, cx| {
                explorer.scroll_frame_armed = false;
                cx.notify();
            });
        });
    }

    /// Arms one display-vsync frame callback to keep UI/drag/activity animations locked to the monitor refresh rate (0% idle overhead).
    pub(super) fn arm_ui_anim_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ui_anim_frame_armed {
            return;
        }
        self.ui_anim_frame_armed = true;
        let this = cx.entity();
        window.on_next_frame(move |_window, cx| {
            this.update(cx, |explorer, cx| {
                explorer.ui_anim_frame_armed = false;
                cx.notify();
            });
        });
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
        if self.is_recycle_bin_mode()
            || Self::is_recycle_bin_path(self.current_path())
            || Self::is_recycle_bin_path(&self.secondary.path)
        {
            self.status_message = Some(
                "Cannot swap panes while the Recycle Bin is open in the primary pane.".to_string(),
            );
            cx.notify();
            return;
        }
        let primary = self.current_path().to_path_buf();
        let secondary = self.secondary.path.clone();
        if same_path(&primary, &secondary) {
            return;
        }
        let old_owner = self.terminal_tab;
        let primary_tab = self.terminal_tab_in_pane(PaneId::Primary);
        let secondary_tab = self.terminal_tab_in_pane(PaneId::Secondary);
        // Keep the shell with the directory that moved to the other pane.
        self.terminal_tab = None;
        self.load_directory(secondary, false, true, cx);
        self.load_secondary_directory(primary, false, true, cx);
        self.terminal_tab = match old_owner {
            Some(tab) if Some(tab) == primary_tab => secondary_tab,
            Some(tab) if Some(tab) == secondary_tab => primary_tab,
            _ => old_owner,
        };
        self.persist_session();
        cx.notify();
    }

    // ---- Splitter drag (Stage 2D) ----

    pub fn begin_splitter_drag(
        &mut self,
        kind: SplitterKind,
        x: f32,
        y: f32,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (_, _, _, layout) = self.workspace_frame_layout();
        let files_area_h = (self.workspace_files_height() - splitter::SPLITTER_WIDTH).max(1.0);
        self.splitter_drag = Some(ActiveSplitterDrag {
            kind,
            start_x: x,
            start_y: y,
            start_sidebar_w: self.sidebar_width,
            start_split_ratio: self.pane_split_ratio,
            start_preview_w: self.preview_width.unwrap_or(layout.preview_w),
            start_preview_pref: self.preview_width,
            start_terminal_h: self
                .terminal_height
                .unwrap_or(onyx_config::DEFAULT_TERMINAL_HEIGHT),
            start_terminal_w: self
                .terminal_width
                .unwrap_or(onyx_config::DEFAULT_TERMINAL_WIDTH),
            files_area_w: layout.files_area_w,
            files_area_h,
        });
        cx.notify();
    }

    pub fn update_splitter_drag(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        let Some(drag) = self.splitter_drag else {
            return;
        };
        self.layout_touched = true;
        let delta_x = x - drag.start_x;
        let delta_y = y - drag.start_y;
        match drag.kind {
            SplitterKind::Sidebar => {
                self.sidebar_width = splitter::apply_sidebar_drag(drag.start_sidebar_w, delta_x);
            }
            SplitterKind::DualPane => {
                if self.split_orientation == SplitOrientation::Horizontal {
                    self.pane_split_ratio = splitter::apply_dual_pane_drag(
                        drag.start_split_ratio,
                        drag.files_area_h,
                        delta_y,
                    );
                } else {
                    self.pane_split_ratio = splitter::apply_dual_pane_drag(
                        drag.start_split_ratio,
                        drag.files_area_w,
                        delta_x,
                    );
                }
            }
            SplitterKind::Preview => {
                self.preview_width = Some(splitter::apply_preview_drag(
                    drag.start_preview_w,
                    delta_x,
                    self.preview_side == PreviewSide::Left,
                ));
            }
            SplitterKind::Terminal => {
                self.terminal_height = Some(splitter::apply_terminal_drag(
                    drag.start_terminal_h,
                    drag.files_area_h,
                    delta_y,
                ));
                self.refresh_terminal_size(cx);
            }
            SplitterKind::TerminalSide => {
                // The panel and the file panes share what the sidebar and the preview leave
                // over, so that is what the 55% cap is measured against.
                let shared_w = drag.files_area_w + drag.start_terminal_w + splitter::SPLITTER_WIDTH;
                self.terminal_width = Some(splitter::apply_terminal_side_drag(
                    drag.start_terminal_w,
                    shared_w,
                    delta_x,
                    self.terminal_dock == TerminalDock::Left,
                ));
                self.refresh_terminal_size(cx);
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
    pub(super) fn cancel_splitter_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.splitter_drag.take() else {
            return;
        };
        match drag.kind {
            SplitterKind::Sidebar => self.sidebar_width = drag.start_sidebar_w,
            SplitterKind::DualPane => self.pane_split_ratio = drag.start_split_ratio,
            SplitterKind::Preview => self.preview_width = drag.start_preview_pref,
            SplitterKind::Terminal => {
                self.terminal_height = Some(drag.start_terminal_h);
                self.refresh_terminal_size(cx);
            }
            SplitterKind::TerminalSide => {
                self.terminal_width = Some(drag.start_terminal_w);
                self.refresh_terminal_size(cx);
            }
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

    pub(super) fn cancel_column_resize(&mut self, cx: &mut Context<Self>) {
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

    pub(super) fn cancel_column_reorder(&mut self, cx: &mut Context<Self>) {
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
        // The rows of the resolved view are installed by the worker; the thumbnails it queues
        // land with them.
        self.request_view_refresh_now(cx);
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

    pub(super) fn global_view_mode(&self) -> ViewMode {
        if matches!(self.config.default_view, ViewMode::Grid) {
            ViewMode::Grid
        } else {
            ViewMode::Details
        }
    }

    pub(super) fn apply_resolved_view_for(&mut self, pane: PaneId, path: &Path) {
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

    pub(super) fn record_folder_override_in(&mut self, pane: PaneId) {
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

    pub(super) fn cancel_tab_drag(&mut self, cx: &mut Context<Self>) {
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
}
