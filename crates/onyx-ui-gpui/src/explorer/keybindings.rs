use super::*;

/// Extracts a printable type-ahead character from a file-list keystroke, ignoring
/// modifier shortcuts (`Ctrl`/`Alt`/`Win`) and non-name control keys.
pub(super) fn type_ahead_char(ev: &KeyDownEvent) -> Option<char> {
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
pub(super) fn find_type_ahead_match(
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

impl OnyxExplorer {
    /// Handles incremental letter/digit type-ahead jump in the active file pane.
    pub(super) fn handle_type_ahead(&mut self, ch: char, cx: &mut Context<Self>) -> bool {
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

    pub(super) fn navigate_known_folder(&mut self, kind: KnownFolderKind, cx: &mut Context<Self>) {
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

    pub(super) fn jump_selection_edge(&mut self, to_bottom: bool, cx: &mut Context<Self>) {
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

    // ---- Global Keyboard Shortcuts ----

    pub(super) fn handle_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
                ModalSurface::RemoteConnect => {
                    if let Some(dialog) = &self.remote_connect_dialog {
                        let secret_input = if dialog.protocol == onyx_core::RemoteProtocol::Ftp {
                            dialog.password_input.clone()
                        } else {
                            dialog.key_path_input.clone()
                        };
                        let inputs = [
                            dialog.host_input.clone(),
                            dialog.port_input.clone(),
                            dialog.initial_path_input.clone(),
                            dialog.name_input.clone(),
                            dialog.username_input.clone(),
                            secret_input,
                        ];
                        let slot = a11y::modal_focused_slot(self, surface, window);
                        let focused_input = inputs
                            .iter()
                            .position(|input| input.read(cx).focus_handle(cx).is_focused(window));
                        let current = match (slot, focused_input) {
                            (Some(s), _) if s <= 1 => Some(s),
                            (_, Some(i)) => Some(2 + i),
                            (Some(s), _) if (2..=4).contains(&s) => Some(6 + s),
                            _ => None,
                        };
                        let next = a11y::next_stop(current, !mods.shift, 11);
                        match next {
                            0..=1 => a11y::focus_modal_slot(self, surface, next, window, cx),
                            2..=7 => inputs[next - 2].update(cx, |i, cx| i.focus(window, cx)),
                            8..=10 => a11y::focus_modal_slot(self, surface, next - 6, window, cx),
                            _ => {}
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

        if self.remote_connect_dialog.is_some() {
            match key {
                "escape" => {
                    self.close_remote_connect_dialog(window, cx);
                    cx.stop_propagation();
                }
                "enter" | "space" => {
                    if let Some(slot) =
                        a11y::modal_focused_slot(self, ModalSurface::RemoteConnect, window)
                    {
                        match slot {
                            0 => self.set_remote_dialog_protocol(
                                onyx_core::RemoteProtocol::Ftp,
                                window,
                                cx,
                            ),
                            1 => self.set_remote_dialog_protocol(
                                onyx_core::RemoteProtocol::Sftp,
                                window,
                                cx,
                            ),
                            2 => self.toggle_remote_dialog_save_profile(cx),
                            3 => self.close_remote_connect_dialog(window, cx),
                            4 => self.submit_remote_connect_dialog(window, cx),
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
                    let (applied, message) =
                        apply_hotkey_override(&mut self.config.keybindings, cmd_id, &chord);
                    if applied {
                        self.persist_config();
                    }
                    self.status_message = Some(message);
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

        if self.undo_history_open {
            if key == "escape" || (mods.control && mods.shift && key == "h") {
                self.close_undo_history(window, cx);
                cx.stop_propagation();
            } else if mods.control && !mods.shift && !mods.alt && key == "z" {
                self.undo(cx);
                cx.stop_propagation();
            } else if matches!(
                (mods.control, mods.alt, mods.shift, key),
                (true, false, false, "y") | (true, false, true, "z")
            ) {
                self.redo(cx);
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

        // A focused text input must not receive file-pane commands, so resolve that state before
        // any dispatch — including the customizable chord table below.
        let search_focused = self
            .search_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let text_input_focused = self.address_editing || search_focused;

        // Ctrl+L / Ctrl+F stay live while typing: they are how the user leaves a text input.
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

        let chord = KeyChord::new(mods.control, mods.alt, mods.shift, key);
        if !text_input_focused
            && !is_modifier_key_name(key)
            && (chord.ctrl || chord.alt || chord.is_function_key())
        {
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

        if text_input_focused {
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

        // In Recycle Bin mode, navigation keys move selection, Enter restores the
        // selected item, and Shift+Delete opens the Empty Recycle Bin confirmation modal.
        if self.pane_shows_recycle_bin(self.active_pane) {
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
        if matches!(
            (mods.control, mods.alt, mods.shift, key),
            (true, false, false, "y") | (true, false, true, "z")
        ) {
            self.redo(cx);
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

fn apply_hotkey_override(
    keybindings: &mut onyx_config::KeyBindingsConfig,
    cmd_id: String,
    chord: &KeyChord,
) -> (bool, String) {
    let spec = chord.to_spec();
    if keybindings.set_override(cmd_id, &spec) {
        (true, format!("Shortcut set to {}", chord.display_label()))
    } else {
        (
            false,
            format!(
                "Shortcut {} is already assigned to another command or conflicts with a two-key prefix.",
                chord.display_label()
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_override_reports_status_on_acceptance_and_collision() {
        let mut kb = onyx_config::KeyBindingsConfig::default();

        // Free chord succeeds with confirmation message.
        let free = KeyChord::new(true, true, false, "h");
        let (ok, msg) = apply_hotkey_override(&mut kb, "go-home".to_string(), &free);
        assert!(ok);
        assert!(msg.contains(&free.display_label()));

        // Chord already bound to another command ("toggle-flatten" -> Ctrl+Shift+F) is rejected with explanation.
        let colliding = KeyChord::new(true, false, true, "f");
        let (ok, msg) = apply_hotkey_override(&mut kb, "go-home".to_string(), &colliding);
        assert!(!ok);
        assert!(msg.contains("already assigned"));
        assert!(msg.contains(&colliding.display_label()));

        // Chord matching first key of a 2-key sequence ("g") is also rejected with explanation.
        let prefix_chord = KeyChord::new(false, false, false, "g");
        let (ok, msg) = apply_hotkey_override(&mut kb, "preview".to_string(), &prefix_chord);
        assert!(!ok);
        assert!(msg.contains("already assigned"));
    }
}
