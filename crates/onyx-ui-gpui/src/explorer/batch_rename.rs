use super::*;

impl OnyxExplorer {
    pub fn open_batch_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refuse_in_recycle_bin("Renaming recycled items", cx)
            || self.refuse_in_virtual_archive("Batch renaming items inside an archive", cx)
            || self.refuse_in_remote("Batch renaming remote items", cx)
        {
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

    pub(super) fn update_batch_rename_text(
        &mut self,
        field: usize,
        value: String,
        cx: &mut Context<Self>,
    ) {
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
}
