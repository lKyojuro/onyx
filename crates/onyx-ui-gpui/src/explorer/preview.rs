use super::*;

impl OnyxExplorer {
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
        if self.preview.media_playing
            && let Some(player) = &self.media_player
        {
            player.pause();
            self.preview.media_playing = false;
            cx.notify();
        }

        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel::<OnyxResult<()>>();

        if let Some(vpath) = ArchiveVirtualPath::parse(&path) {
            let cancel = CancellationToken::new();
            runtime.spawn(async move {
                let temp_root = std::env::temp_dir().join("onyx-archive-preview");
                let res = match extract_archive_member_to_temp(
                    vpath.archive_path,
                    vpath.inner_path,
                    temp_root,
                    64 * 1024 * 1024,
                    cancel,
                )
                .await
                {
                    Ok(temp_path) => spawn_open_file_blocking(temp_path).await,
                    Err(err) => Err(err),
                };
                let _ = tx.send(res);
            });
        } else if let Some(vpath) = RemoteVirtualPath::parse(&path) {
            let creds = self.credentials_for_remote(&vpath);
            let cancel = CancellationToken::new();
            runtime.spawn(async move {
                let res = match remote::download_remote_to_temp_async(vpath, creds, cancel).await {
                    Ok(temp_path) => spawn_open_file_blocking(temp_path).await,
                    Err(err) => Err(err),
                };
                let _ = tx.send(res);
            });
        } else {
            runtime.spawn_blocking(move || {
                let _ = tx.send(open_file(&path));
            });
        }

        cx.spawn(async move |this, cx| {
            if let Ok(Err(err)) = rx.await {
                let _ = this.update(cx, |explorer, cx| {
                    explorer.status_message = Some(format!("Could not open file: {err}"));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn stop_media_playback(&mut self) {
        self.media_player = None;
        self.media_generation = self.media_generation.next();
        self.preview.reset_playback();
    }

    /// Starts, pauses, or resumes inline Media Foundation playback for the active Audio/Video preview.
    pub fn toggle_inline_media_playback(&mut self, cx: &mut Context<Self>) {
        if let Some(player) = &self.media_player {
            if self.preview.media_playing {
                player.pause();
                self.preview.media_playing = false;
            } else {
                player.play();
                self.preview.media_playing = true;
            }
            cx.notify();
            return;
        }

        if !matches!(self.preview.kind, PreviewKind::Video | PreviewKind::Audio) {
            return;
        }
        let Some(path) = self.preview.path.clone() else {
            return;
        };
        let is_video = self.preview.kind == PreviewKind::Video;
        let max_dim = if self.quick_look_open { 960 } else { 640 };

        self.media_generation = self.media_generation.next();
        let generation = self.media_generation;
        let (tx, mut rx) = mpsc::unbounded_channel::<MediaPlaybackUpdate>();

        match InlineMediaPlayer::start(path, is_video, max_dim, move |update| {
            let _ = tx.send(update);
        }) {
            Ok(player) => {
                self.media_player = Some(player);
                self.preview.media_active = true;
                self.preview.media_playing = true;
                self.preview.media_error = None;
                cx.notify();

                cx.spawn(async move |this, cx| {
                    while let Some(update) = rx.recv().await {
                        let keep_going = this
                            .update(cx, |explorer, cx| {
                                if explorer.media_generation != generation {
                                    return false;
                                }
                                match update {
                                    MediaPlaybackUpdate::Frame(frame) => {
                                        if let Some(img) = crate::icons::bgra_pixels_to_render_image(
                                            frame.width,
                                            frame.height,
                                            frame.bgra,
                                        ) {
                                            explorer.preview.video_frame = Some(img);
                                            cx.notify();
                                        }
                                    }
                                    MediaPlaybackUpdate::Status(status) => {
                                        explorer.preview.media_playing = status.playing;
                                        explorer.preview.media_position_secs = status.position_secs;
                                        if status.duration_secs > 0.0 {
                                            explorer.preview.media_duration_secs =
                                                status.duration_secs;
                                            if explorer.preview.media_duration.is_none() {
                                                explorer.preview.media_duration = Some(
                                                    format_media_time(status.duration_secs),
                                                );
                                            }
                                        }
                                        explorer.preview.media_muted = status.muted;
                                        if let Some(err) = status.error {
                                            explorer.preview.media_error = Some(err);
                                            explorer.preview.media_playing = false;
                                        }
                                        cx.notify();
                                    }
                                }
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
            Err(err) => {
                self.preview.media_error = Some(err.to_string());
                self.preview.media_playing = false;
                cx.notify();
            }
        }
    }

    pub fn seek_inline_media_delta(&mut self, delta_secs: f64, cx: &mut Context<Self>) {
        let Some(player) = &self.media_player else {
            return;
        };
        let duration = self.preview.media_duration_secs;
        let target = if duration > 0.0 {
            (self.preview.media_position_secs + delta_secs).clamp(0.0, duration)
        } else {
            (self.preview.media_position_secs + delta_secs).max(0.0)
        };
        self.preview.media_position_secs = target;
        player.seek(target);
        cx.notify();
    }

    pub fn seek_inline_media_fraction(&mut self, fraction: f64, cx: &mut Context<Self>) {
        let Some(player) = &self.media_player else {
            return;
        };
        let duration = self.preview.media_duration_secs;
        if duration <= 0.0 {
            return;
        }
        let target = fraction.clamp(0.0, 1.0) * duration;
        self.preview.media_position_secs = target;
        player.seek(target);
        cx.notify();
    }

    pub fn toggle_inline_media_mute(&mut self, cx: &mut Context<Self>) {
        let next_muted = !self.preview.media_muted;
        self.preview.media_muted = next_muted;
        if let Some(player) = &self.media_player {
            player.set_muted(next_muted);
        }
        cx.notify();
    }

    pub(super) fn update_preview(&mut self, cx: &mut Context<Self>) {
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
            if next_path.is_none() {
                self.stop_media_playback();
                if self.quick_look_open {
                    self.quick_look_open = false;
                }
            }
            return;
        }

        self.stop_media_playback();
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

        let virtual_archive = ArchiveVirtualPath::parse(&entry.path);
        let virtual_remote = RemoteVirtualPath::parse(&entry.path);
        if virtual_remote.is_some() && entry.is_dir() {
            let summary = onyx_preview::PreviewContent::DirectorySummary {
                item_count: 0,
                dir_count: 0,
                file_count: 0,
                immediate_size_bytes: 0,
                truncated: false,
            };
            self.preview
                .apply_decoded(DecodedPreview::from_content(summary));
            return;
        }
        if let Some(ref vpath) = virtual_archive
            && entry.is_dir()
        {
            let summary = if let Some((_, _, cached_entries)) =
                self.archive_listing_cache.get(&vpath.archive_path)
            {
                let children = list_archive_folder_entries(
                    &vpath.archive_path,
                    &vpath.inner_path,
                    cached_entries,
                );
                let dir_count = children.iter().filter(|c| c.is_dir()).count();
                let file_count = children.len().saturating_sub(dir_count);
                let immediate_size_bytes: u64 = children
                    .iter()
                    .filter(|c| !c.is_dir())
                    .map(|c| c.size)
                    .sum();
                onyx_preview::PreviewContent::DirectorySummary {
                    item_count: children.len(),
                    dir_count,
                    file_count,
                    immediate_size_bytes,
                    truncated: false,
                }
            } else {
                onyx_preview::PreviewContent::DirectorySummary {
                    item_count: 0,
                    dir_count: 0,
                    file_count: 0,
                    immediate_size_bytes: 0,
                    truncated: false,
                }
            };
            self.preview
                .apply_decoded(DecodedPreview::from_content(summary));
            return;
        }

        let runtime = Arc::clone(&self.runtime);
        let remote_creds = virtual_remote
            .as_ref()
            .map(|vp| self.credentials_for_remote(vp));
        let remote_entry_size = entry.size;
        let original_path = entry.path;
        let (tx, rx) = oneshot::channel::<Result<DecodedPreview, OnyxError>>();
        runtime.spawn(async move {
            let path = if let Some(vpath) = virtual_remote {
                if remote_entry_size > remote::MAX_REMOTE_PREVIEW_BYTES {
                    let _ = tx.send(Err(OnyxError::OperationFailed {
                        message: format!(
                            "Remote file exceeds {} MiB preview limit — copy locally to inspect.",
                            remote::MAX_REMOTE_PREVIEW_BYTES / (1024 * 1024)
                        ),
                    }));
                    return;
                }
                let creds = remote_creds.unwrap_or_default();
                match remote::download_remote_to_temp_async(vpath, creds, cancel.clone()).await {
                    Ok(temp_path) => temp_path,
                    Err(err) => {
                        let _ = tx.send(Err(err));
                        return;
                    }
                }
            } else if let Some(vpath) = virtual_archive {
                let temp_root = std::env::temp_dir().join("onyx-archive-preview");
                match extract_archive_member_to_temp(
                    vpath.archive_path,
                    vpath.inner_path,
                    temp_root,
                    64 * 1024 * 1024,
                    cancel.clone(),
                )
                .await
                {
                    Ok(temp_path) => temp_path,
                    Err(err) => {
                        let _ = tx.send(Err(err));
                        return;
                    }
                }
            } else {
                original_path
            };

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

            let is_shell_doc = !is_video
                && !is_audio
                && is_shell_thumbnail_supported(&path)
                && matches!(
                    content,
                    onyx_preview::PreviewContent::DocumentMetadata { .. }
                        | onyx_preview::PreviewContent::BinaryMetadata { .. }
                );

            if is_shell_doc && !cancel.is_cancelled() {
                let doc_path = path;
                let render_image = tokio::task::spawn_blocking(move || {
                    extract_shell_thumbnail_rgba(&doc_path, 1024)
                        .ok()
                        .flatten()
                        .and_then(|t| {
                            crate::icons::rgba_pixels_to_render_image(t.width, t.height, &t.rgba)
                        })
                })
                .await
                .unwrap_or(None);

                if cancel.is_cancelled() {
                    let _ = tx.send(Err(OnyxError::Cancelled));
                    return;
                }

                let (kind_label, summary_fields) = match content {
                    onyx_preview::PreviewContent::DocumentMetadata {
                        kind,
                        summary_fields,
                    } => (kind, summary_fields),
                    onyx_preview::PreviewContent::BinaryMetadata { mime_guess, .. } => {
                        let label = if ext.is_empty() {
                            mime_guess
                        } else {
                            ext.to_ascii_uppercase()
                        };
                        (label, Vec::new())
                    }
                    _ => (ext.to_ascii_uppercase(), Vec::new()),
                };

                let _ = tx.send(Ok(DecodedPreview::Document {
                    kind_label,
                    render_image,
                    summary_fields,
                }));
                return;
            }

            if !(is_video || is_audio) || cancel.is_cancelled() {
                let _ = tx.send(Ok(DecodedPreview::from_content(content)));
                return;
            }

            let media_path = path;
            let (render_image, media_meta) = tokio::task::spawn_blocking(move || {
                let thumb = extract_shell_thumbnail_rgba(&media_path, 768)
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

    pub(super) fn persist_config(&self) {
        let store = self.config_store.clone();
        let config = self.config.clone();
        self.runtime.spawn_blocking(move || {
            let _ = store.save_config(&config);
        });
    }

    pub(super) fn session_snapshot(&self) -> SessionLayoutSnapshot {
        SessionLayoutSnapshot {
            dual_pane: self.dual_pane,
            secondary_path: self.secondary.path.clone(),
            sidebar_visible: self.sidebar_visible,
            sidebar_width: self.sidebar_width,
            preview_width: self.preview_width,
            preview_side: self.preview_side,
            pane_split_ratio: self.pane_split_ratio,
            split_orientation: self.split_orientation,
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
    pub(super) fn persist_session(&self) {
        let store = self.config_store.clone();
        let snapshot = self.session_snapshot();
        let gate = Arc::clone(&self.session_write_gate);
        self.runtime.spawn_blocking(move || {
            save_session_snapshot(&store, &gate, snapshot);
        });
    }

    /// Synchronously persists layout and window dimensions right before window/app exit.
    pub(super) fn persist_session_sync(&self) {
        let snapshot = self.session_snapshot();
        save_session_snapshot(&self.config_store, &self.session_write_gate, snapshot);
    }
}

async fn spawn_open_file_blocking(path: PathBuf) -> OnyxResult<()> {
    tokio::task::spawn_blocking(move || open_file(&path))
        .await
        .map_err(|err| OnyxError::OperationFailed {
            message: format!("Open file task failed: {err}"),
        })?
}
