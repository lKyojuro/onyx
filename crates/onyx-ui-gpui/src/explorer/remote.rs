//! Remote (`ftp://` and `sftp://`) navigation, preview download, Connect dialog, and file operations.

use super::*;
use crate::components::remote_dialog::RemoteConnectDialogState;
use onyx_config::RemoteConnectionProfile;
use onyx_core::{RemoteProtocol, RemoteVirtualPath};
use onyx_fs::{RemoteClient, RemoteCredentials};

const MAX_REMOTE_RECURSION_DEPTH: usize = 32;
pub(super) const MAX_REMOTE_PREVIEW_BYTES: u64 = 32 * 1024 * 1024;

impl OnyxExplorer {
    #[must_use]
    pub(super) fn is_remote_pane(&self, pane: PaneId) -> bool {
        RemoteVirtualPath::parse(self.pane_path(pane)).is_some()
    }

    pub(super) fn refuse_in_remote(&mut self, action: &str, cx: &mut Context<Self>) -> bool {
        if !self.is_remote_pane(self.active_pane) {
            return false;
        }
        self.status_message = Some(format!(
            "{action} is only available for local folders — copy items locally first."
        ));
        cx.notify();
        true
    }

    /// Resolves session credentials for `vpath` from the in-memory session cache first,
    /// falling back to saved sidebar profiles (username + SSH key path only; passwords are never stored).
    #[must_use]
    pub(super) fn credentials_for_remote(&self, vpath: &RemoteVirtualPath) -> RemoteCredentials {
        let key = vpath.connection_key();
        if let Some(cached) = self.remote_credentials.get(&key) {
            return cached.clone();
        }
        for profile in &self.config.remote_connections {
            let Some(profile_vpath) = profile.to_virtual_path() else {
                continue;
            };
            let key_matches = profile_vpath.connection_key() == key
                || (vpath.username.is_none()
                    && profile_vpath.protocol == vpath.protocol
                    && profile_vpath.host.eq_ignore_ascii_case(&vpath.host)
                    && profile_vpath.port == vpath.port);
            if key_matches {
                let username = {
                    let trimmed = profile.username.trim();
                    if trimmed.is_empty() {
                        vpath.username.clone()
                    } else {
                        Some(trimmed.to_string())
                    }
                };
                let key_path = profile
                    .key_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from);
                return RemoteCredentials {
                    username,
                    password: None,
                    key_path,
                };
            }
        }
        RemoteCredentials {
            username: vpath.username.clone(),
            password: None,
            key_path: None,
        }
    }

    /// Opens the Connect Remote Server (FTP / SFTP) modal dialog.
    pub fn open_remote_connect_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(prev) = self.remote_connect_dialog.take() {
            prev.password_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
        }
        self.close_command_palette(window, cx);
        self.context_menu = None;
        self.prompt_state = None;
        self.settings_open = false;

        let protocol = RemoteProtocol::Ftp;
        let name_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Production Web")
                .default_value("")
        });
        let host_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("files.example.com")
                .default_value("")
        });
        let port_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("21")
                .default_value("21")
        });
        let initial_path_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("/")
                .default_value("/")
        });
        let username_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("anonymous")
                .default_value("")
        });
        let password_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx)
                .placeholder("Password (session memory only)")
                .default_value("");
            state.set_masked(true, window, cx);
            state
        });
        let key_path_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(r"C:\Users\you\.ssh\id_ed25519")
                .default_value("")
        });

        let host_enter_sub = cx.subscribe_in(&host_input, window, |explorer, _, ev, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                explorer.submit_remote_connect_dialog(window, cx);
            }
        });
        let pass_enter_sub =
            cx.subscribe_in(&password_input, window, |explorer, _, ev, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    explorer.submit_remote_connect_dialog(window, cx);
                }
            });
        let path_enter_sub = cx.subscribe_in(
            &initial_path_input,
            window,
            |explorer, _, ev, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    explorer.submit_remote_connect_dialog(window, cx);
                }
            },
        );
        let key_enter_sub =
            cx.subscribe_in(&key_path_input, window, |explorer, _, ev, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    explorer.submit_remote_connect_dialog(window, cx);
                }
            });

        self.remote_connect_generation = self.remote_connect_generation.next();
        self.remote_connect_dialog = Some(RemoteConnectDialogState {
            protocol,
            name_input,
            host_input: host_input.clone(),
            port_input,
            initial_path_input,
            username_input,
            password_input,
            key_path_input,
            save_profile: true,
            connecting: false,
            error_message: None,
            _subscriptions: vec![
                host_enter_sub,
                pass_enter_sub,
                path_enter_sub,
                key_enter_sub,
            ],
        });
        a11y::open_modal(self, ModalSurface::RemoteConnect, 0, window, cx);
        host_input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    pub fn close_remote_connect_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.remote_connect_generation = self.remote_connect_generation.next();
        if let Some(state) = self.remote_connect_dialog.take() {
            state.password_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
            a11y::close_modal(self, ModalSurface::RemoteConnect, window, cx);
            cx.notify();
        }
    }

    pub fn set_remote_dialog_protocol(
        &mut self,
        protocol: RemoteProtocol,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.remote_connect_dialog.as_mut() else {
            return;
        };
        if state.connecting || state.protocol == protocol {
            return;
        }
        state.protocol = protocol;
        let current_port = state.port_input.read(cx).value().trim().to_string();
        if current_port.is_empty() || current_port == "21" || current_port == "22" {
            let next_port = protocol.default_port().to_string();
            state.port_input.update(cx, |input, cx| {
                input.set_value(next_port, window, cx);
            });
        }
        cx.notify();
    }

    pub fn toggle_remote_dialog_save_profile(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.remote_connect_dialog.as_mut() else {
            return;
        };
        if state.connecting {
            return;
        }
        state.save_profile = !state.save_profile;
        cx.notify();
    }

    pub fn remove_remote_connection(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx >= self.config.remote_connections.len() {
            return;
        }
        let removed = self.config.remote_connections.remove(idx);
        if let Some(vpath) = removed.to_virtual_path() {
            self.remote_credentials.remove(&vpath.connection_key());
        }
        self.persist_config();
        self.status_message = Some(format!(
            "Removed saved connection \"{}\".",
            removed.display_label()
        ));
        cx.notify();
    }

    pub fn submit_remote_connect_dialog(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.remote_connect_dialog.as_mut() else {
            return;
        };
        if state.connecting {
            return;
        }
        let protocol = state.protocol;
        let name_raw = state.name_input.read(cx).value().trim().to_string();
        let host_raw = state.host_input.read(cx).value().trim().to_string();
        let port_raw = state.port_input.read(cx).value().trim().to_string();
        let initial_path_raw = state.initial_path_input.read(cx).value().trim().to_string();
        let username_raw = state.username_input.read(cx).value().trim().to_string();
        let password_raw = state.password_input.read(cx).value().to_string();
        let key_path_raw = state.key_path_input.read(cx).value().trim().to_string();
        let save_profile = state.save_profile;

        if host_raw.is_empty()
            || host_raw.contains(['/', '\\', '@', ' '])
            || host_raw.chars().any(char::is_control)
        {
            state.error_message = Some("Enter a valid hostname or IP address.".to_string());
            cx.notify();
            return;
        }

        let port = if port_raw.is_empty() {
            protocol.default_port()
        } else {
            match port_raw.parse::<u16>() {
                Ok(p) if p > 0 => p,
                _ => {
                    state.error_message =
                        Some("Port must be a number between 1 and 65535.".to_string());
                    cx.notify();
                    return;
                }
            }
        };

        let username = (!username_raw.is_empty()).then_some(username_raw.clone());
        let password = (!password_raw.is_empty()).then_some(password_raw);
        let key_path = (protocol == RemoteProtocol::Sftp && !key_path_raw.is_empty())
            .then_some(PathBuf::from(&key_path_raw));
        let initial_path = if initial_path_raw.is_empty() {
            "/".to_string()
        } else {
            initial_path_raw
        };

        let Some(vpath) = RemoteVirtualPath::new(
            protocol,
            username.clone(),
            host_raw.clone(),
            Some(port),
            &initial_path,
        ) else {
            state.error_message =
                Some("Enter a valid host and path for the remote connection.".to_string());
            cx.notify();
            return;
        };
        let creds = RemoteCredentials {
            username,
            password,
            key_path,
        };
        let profile = save_profile.then(|| RemoteConnectionProfile {
            name: name_raw,
            protocol: protocol.scheme().to_string(),
            host: host_raw,
            port,
            username: username_raw,
            initial_path: vpath.remote_path.clone(),
            key_path: (protocol == RemoteProtocol::Sftp && !key_path_raw.is_empty())
                .then_some(key_path_raw),
        });

        state.connecting = true;
        state.error_message = None;
        self.remote_connect_generation = self.remote_connect_generation.next();
        let req_gen = self.remote_connect_generation;

        let runtime = Arc::clone(&self.runtime);
        let vpath_for_test = vpath.clone();
        let creds_for_test = creds.clone();
        let (tx, rx) = oneshot::channel();
        runtime.spawn(async move {
            let cancel = CancellationToken::new();
            let res = RemoteClient::test_connection(&vpath_for_test, &creds_for_test, cancel).await;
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
                    if explorer.remote_connect_generation != req_gen
                        || explorer.remote_connect_dialog.is_none()
                    {
                        return;
                    }
                    match result {
                        Ok(()) => {
                            let conn_key = vpath.connection_key();
                            explorer.remote_credentials.insert(conn_key.clone(), creds);
                            if let Some(new_profile) = profile {
                                explorer.upsert_remote_profile(new_profile);
                                explorer.persist_config();
                            }
                            let target_path = vpath.to_path_buf();
                            let label = vpath.display_label();
                            explorer.close_remote_connect_dialog(window, cx);
                            explorer.navigate_to(target_path, cx);
                            explorer.status_message = Some(format!("Connected to {label}."));
                            cx.notify();
                        }
                        Err(err) => {
                            if let Some(dialog) = explorer.remote_connect_dialog.as_mut() {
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

    fn upsert_remote_profile(&mut self, profile: RemoteConnectionProfile) {
        let Some(new_vpath) = profile.to_virtual_path() else {
            return;
        };
        let new_key = new_vpath.connection_key();
        if let Some(existing) = self.config.remote_connections.iter_mut().find(|item| {
            item.to_virtual_path()
                .is_some_and(|vp| vp.connection_key() == new_key)
        }) {
            *existing = profile;
        } else {
            self.config.remote_connections.push(profile);
        }
    }

    pub(super) fn pane_remote_entry_is_dir(&self, pane: PaneId, target: &Path) -> bool {
        self.pane_entries(pane)
            .iter()
            .find(|entry| same_path(&entry.path, target))
            .is_some_and(FileEntry::is_dir)
    }

    pub(super) fn handle_remote_drop_to(
        &mut self,
        sources: Vec<PathBuf>,
        destination: PathBuf,
        cx: &mut Context<Self>,
    ) -> bool {
        let dest_remote = RemoteVirtualPath::parse(&destination);
        let all_src_remote = !sources.is_empty()
            && sources
                .iter()
                .all(|p| RemoteVirtualPath::parse(p).is_some());
        let any_src_remote = sources
            .iter()
            .any(|p| RemoteVirtualPath::parse(p).is_some());

        if dest_remote.is_some() && any_src_remote {
            self.status_message = Some(
                "Direct server-to-server transfers are not supported — copy to a local folder first."
                    .to_string(),
            );
            cx.notify();
            return true;
        }

        if all_src_remote {
            let mut items = Vec::with_capacity(sources.len());
            let mut first_vpath = None;
            for src in &sources {
                if let Some(vp) = RemoteVirtualPath::parse(src) {
                    if first_vpath.is_none() {
                        first_vpath = Some(vp.clone());
                    }
                    let is_dir = self.remote_path_is_dir(src);
                    items.push((vp, is_dir));
                }
            }
            let Some(first) = first_vpath else {
                return false;
            };
            let creds = self.credentials_for_remote(&first);
            self.start_operation(
                FileOperation::RemoteDownload {
                    sources: items,
                    creds,
                    dest_dir: destination,
                },
                cx,
            );
            return true;
        }

        if let Some(dest_vpath) = dest_remote {
            let local_sources: Vec<PathBuf> = sources
                .into_iter()
                .filter(|p| {
                    RemoteVirtualPath::parse(p).is_none() && ArchiveVirtualPath::parse(p).is_none()
                })
                .collect();
            if local_sources.is_empty() {
                self.status_message = Some(
                    "Only local files and folders can be uploaded to a remote server.".to_string(),
                );
                cx.notify();
                return true;
            }
            let creds = self.credentials_for_remote(&dest_vpath);
            self.start_operation(
                FileOperation::RemoteUpload {
                    sources: local_sources,
                    dest_dir: dest_vpath,
                    creds,
                },
                cx,
            );
            return true;
        }

        false
    }

    fn remote_path_is_dir(&self, path: &Path) -> bool {
        self.all_entries
            .iter()
            .chain(self.secondary.all_entries.iter())
            .find(|entry| same_path(&entry.path, path))
            .is_some_and(FileEntry::is_dir)
    }
}

pub(super) async fn load_remote_dir_async(
    vpath: RemoteVirtualPath,
    creds: RemoteCredentials,
    show_hidden: bool,
    cancel: CancellationToken,
) -> OnyxResult<Vec<FileEntry>> {
    let mut entries = RemoteClient::list_dir(&vpath, &creds, cancel).await?;
    if !show_hidden {
        entries.retain(|entry| !entry.name.starts_with('.'));
    }
    Ok(entries)
}

pub(super) async fn download_remote_to_temp_async(
    vpath: RemoteVirtualPath,
    creds: RemoteCredentials,
    cancel: CancellationToken,
) -> OnyxResult<PathBuf> {
    let temp_root = std::env::temp_dir().join("onyx-remote-preview");
    let raw_name = vpath
        .remote_path
        .rsplit('/')
        .find(|s| !s.is_empty())
        .unwrap_or("remote-file");
    let safe_name = sanitize_filename(raw_name);
    let key_hash = fnv1a_64(&vpath.to_uri_string());
    let dest_path = temp_root.join(format!("{key_hash:016x}_{safe_name}"));
    RemoteClient::download_file(&vpath, &dest_path, &creds, cancel).await?;
    Ok(dest_path)
}

pub(super) async fn run_remote_download_op(
    sources: Vec<(RemoteVirtualPath, bool)>,
    creds: RemoteCredentials,
    dest_dir: PathBuf,
    cancel: CancellationToken,
    progress: mpsc::Sender<OperationProgress>,
    affected: &mut Vec<PathBuf>,
) -> OnyxResult<OperationReport> {
    affected.push(dest_dir.clone());
    let total_items = sources.len();
    let mut report = OperationReport::default();
    let mut bytes_copied = 0u64;

    for (idx, (vpath, is_dir)) in sources.into_iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }
        let item_name = remote_leaf_name(&vpath);
        let _ = progress.try_send(remote_progress(
            OperationKind::Copy,
            item_name.clone(),
            idx,
            total_items,
            bytes_copied,
            0,
        ));

        let target_base = dest_dir.join(sanitize_filename(&item_name));
        let dest_path = unique_local_path(&target_base);
        let item_result = if is_dir {
            download_remote_dir_recursive(
                vpath.clone(),
                dest_path.clone(),
                creds.clone(),
                0,
                cancel.clone(),
            )
            .await
        } else {
            RemoteClient::download_file(&vpath, &dest_path, &creds, cancel.clone()).await
        };
        match item_result {
            Ok(written) => {
                bytes_copied = bytes_copied.saturating_add(written);
                report.succeeded.push(dest_path);
            }
            Err(OnyxError::Cancelled) => {
                if !is_dir {
                    let _ = std::fs::remove_file(&dest_path);
                }
                return Err(OnyxError::Cancelled);
            }
            Err(err) => {
                if !is_dir {
                    let _ = std::fs::remove_file(&dest_path);
                }
                report.failed.push((vpath.to_path_buf(), err.to_string()));
            }
        }
    }

    let _ = progress.try_send(remote_progress(
        OperationKind::Copy,
        String::new(),
        total_items,
        total_items,
        bytes_copied,
        bytes_copied,
    ));
    Ok(report)
}

fn download_remote_dir_recursive(
    remote_dir: RemoteVirtualPath,
    local_dir: PathBuf,
    creds: RemoteCredentials,
    depth: usize,
    cancel: CancellationToken,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = OnyxResult<u64>> + Send>> {
    Box::pin(async move {
        if depth >= MAX_REMOTE_RECURSION_DEPTH {
            return Err(OnyxError::OperationFailed {
                message: format!(
                    "Remote directory recursion limit ({MAX_REMOTE_RECURSION_DEPTH}) exceeded."
                ),
            });
        }
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }
        let dir_for_create = local_dir.clone();
        tokio::task::spawn_blocking(move || std::fs::create_dir_all(&dir_for_create))
            .await
            .map_err(|err| OnyxError::OperationFailed {
                message: format!("Create download directory failed: {err}"),
            })??;

        let children = RemoteClient::list_dir(&remote_dir, &creds, cancel.clone()).await?;
        let mut total_bytes = 0u64;
        for child in children {
            if cancel.is_cancelled() {
                return Err(OnyxError::Cancelled);
            }
            if !is_safe_child_name(&child.name) {
                continue;
            }
            let child_remote = remote_dir.join(&child.name);
            let child_local = local_dir.join(sanitize_filename(&child.name));
            if child.is_dir() {
                total_bytes = total_bytes.saturating_add(
                    download_remote_dir_recursive(
                        child_remote,
                        child_local,
                        creds.clone(),
                        depth + 1,
                        cancel.clone(),
                    )
                    .await?,
                );
            } else {
                let written = RemoteClient::download_file(
                    &child_remote,
                    &child_local,
                    &creds,
                    cancel.clone(),
                )
                .await?;
                total_bytes = total_bytes.saturating_add(written);
            }
        }
        Ok(total_bytes)
    })
}

pub(super) async fn run_remote_upload_op(
    sources: Vec<PathBuf>,
    dest_dir: RemoteVirtualPath,
    creds: RemoteCredentials,
    cancel: CancellationToken,
    progress: mpsc::Sender<OperationProgress>,
    affected: &mut Vec<PathBuf>,
) -> OnyxResult<OperationReport> {
    affected.push(dest_dir.to_path_buf());
    let total_items = sources.len();
    let mut report = OperationReport::default();
    let mut bytes_copied = 0u64;

    for (idx, src) in sources.into_iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }
        let Some(name) = src
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| is_safe_child_name(n))
            .map(str::to_string)
        else {
            report.failed.push((
                src.clone(),
                format!("Cannot upload invalid item path '{}'.", src.display()),
            ));
            continue;
        };
        let _ = progress.try_send(remote_progress(
            OperationKind::Copy,
            name.clone(),
            idx,
            total_items,
            bytes_copied,
            0,
        ));

        let target_remote = dest_dir.join(&name);
        let is_dir = src.is_dir();
        let item_result = if is_dir {
            upload_local_dir_recursive(
                src.clone(),
                target_remote.clone(),
                creds.clone(),
                0,
                cancel.clone(),
            )
            .await
        } else {
            RemoteClient::upload_file(&src, &target_remote, &creds, cancel.clone()).await
        };
        match item_result {
            Ok(sent) => {
                bytes_copied = bytes_copied.saturating_add(sent);
                report.succeeded.push(target_remote.to_path_buf());
            }
            Err(OnyxError::Cancelled) => return Err(OnyxError::Cancelled),
            Err(err) => {
                report.failed.push((src, err.to_string()));
            }
        }
    }

    let _ = progress.try_send(remote_progress(
        OperationKind::Copy,
        String::new(),
        total_items,
        total_items,
        bytes_copied,
        bytes_copied,
    ));
    Ok(report)
}

fn upload_local_dir_recursive(
    local_dir: PathBuf,
    remote_dir: RemoteVirtualPath,
    creds: RemoteCredentials,
    depth: usize,
    cancel: CancellationToken,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = OnyxResult<u64>> + Send>> {
    Box::pin(async move {
        if depth >= MAX_REMOTE_RECURSION_DEPTH {
            return Err(OnyxError::OperationFailed {
                message: format!(
                    "Upload directory recursion limit ({MAX_REMOTE_RECURSION_DEPTH}) exceeded."
                ),
            });
        }
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }

        if let Err(err) = RemoteClient::create_dir(&remote_dir, &creds, cancel.clone()).await {
            // Directory may already exist on server; verify list_dir succeeds before proceeding.
            if RemoteClient::list_dir(&remote_dir, &creds, cancel.clone())
                .await
                .is_err()
            {
                return Err(err);
            }
        }

        let dir_clone = local_dir.clone();
        let child_paths =
            tokio::task::spawn_blocking(move || -> OnyxResult<Vec<(PathBuf, bool)>> {
                let mut items = Vec::new();
                for entry in std::fs::read_dir(&dir_clone)? {
                    let entry = entry?;
                    let path = entry.path();
                    let ft = entry.file_type()?;
                    if ft.is_symlink() {
                        continue;
                    }
                    items.push((path, ft.is_dir()));
                }
                Ok(items)
            })
            .await
            .map_err(|err| OnyxError::OperationFailed {
                message: format!("Read upload directory failed: {err}"),
            })??;

        let mut total_bytes = 0u64;
        for (child_local, is_dir) in child_paths {
            if cancel.is_cancelled() {
                return Err(OnyxError::Cancelled);
            }
            let Some(name) = child_local
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| is_safe_child_name(n))
            else {
                continue;
            };
            let child_remote = remote_dir.join(name);
            if is_dir {
                total_bytes = total_bytes.saturating_add(
                    upload_local_dir_recursive(
                        child_local,
                        child_remote,
                        creds.clone(),
                        depth + 1,
                        cancel.clone(),
                    )
                    .await?,
                );
            } else {
                let sent =
                    RemoteClient::upload_file(&child_local, &child_remote, &creds, cancel.clone())
                        .await?;
                total_bytes = total_bytes.saturating_add(sent);
            }
        }
        Ok(total_bytes)
    })
}

pub(super) async fn run_remote_create_dir_op(
    parent: RemoteVirtualPath,
    name: String,
    creds: RemoteCredentials,
    cancel: CancellationToken,
    affected: &mut Vec<PathBuf>,
) -> OnyxResult<OperationReport> {
    let trimmed = name.trim();
    if trimmed.is_empty() || !is_safe_child_name(trimmed) {
        return Err(OnyxError::InvalidPath {
            message: "Invalid remote folder name.".to_string(),
        });
    }
    let target = parent.join(trimmed);
    RemoteClient::create_dir(&target, &creds, cancel).await?;
    affected.push(parent.to_path_buf());
    Ok(OperationReport {
        succeeded: vec![target.to_path_buf()],
        ..OperationReport::default()
    })
}

pub(super) async fn run_remote_rename_op(
    source: RemoteVirtualPath,
    name: String,
    creds: RemoteCredentials,
    cancel: CancellationToken,
    affected: &mut Vec<PathBuf>,
) -> OnyxResult<OperationReport> {
    let trimmed = name.trim();
    if trimmed.is_empty() || !is_safe_child_name(trimmed) {
        return Err(OnyxError::InvalidPath {
            message: "Invalid remote target name.".to_string(),
        });
    }
    let parent_path = source.parent().ok_or_else(|| OnyxError::InvalidPath {
        message: "Cannot rename the remote root directory.".to_string(),
    })?;
    let parent_vp =
        RemoteVirtualPath::parse(&parent_path).ok_or_else(|| OnyxError::InvalidPath {
            message: "Invalid remote parent path.".to_string(),
        })?;
    let target = parent_vp.join(trimmed);
    RemoteClient::rename_entry(&source, &target, &creds, cancel).await?;
    affected.push(parent_path);
    Ok(OperationReport {
        succeeded: vec![target.to_path_buf()],
        ..OperationReport::default()
    })
}

pub(super) async fn run_remote_delete_op(
    targets: Vec<(RemoteVirtualPath, bool)>,
    creds: RemoteCredentials,
    cancel: CancellationToken,
    progress: mpsc::Sender<OperationProgress>,
    affected: &mut Vec<PathBuf>,
) -> OnyxResult<OperationReport> {
    let total_items = targets.len();
    let mut report = OperationReport::default();
    for (idx, (target, is_dir)) in targets.into_iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }
        let _ = progress.try_send(remote_progress(
            OperationKind::PermanentDelete,
            remote_leaf_name(&target),
            idx,
            total_items,
            0,
            0,
        ));
        if let Some(parent) = target.parent() {
            affected.push(parent);
        }
        if is_dir {
            delete_remote_dir_recursive(target.clone(), creds.clone(), 0, cancel.clone()).await?;
        } else {
            RemoteClient::delete_entry(&target, false, &creds, cancel.clone()).await?;
        }
        report.succeeded.push(target.to_path_buf());
    }
    Ok(report)
}

fn delete_remote_dir_recursive(
    target: RemoteVirtualPath,
    creds: RemoteCredentials,
    depth: usize,
    cancel: CancellationToken,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = OnyxResult<()>> + Send>> {
    Box::pin(async move {
        if depth >= MAX_REMOTE_RECURSION_DEPTH {
            return Err(OnyxError::OperationFailed {
                message: format!(
                    "Remote delete recursion limit ({MAX_REMOTE_RECURSION_DEPTH}) exceeded."
                ),
            });
        }
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }
        // Attempt fast empty-dir removal first; on non-empty failure, list and delete children.
        if RemoteClient::delete_entry(&target, true, &creds, cancel.clone())
            .await
            .is_ok()
        {
            return Ok(());
        }
        let children = RemoteClient::list_dir(&target, &creds, cancel.clone()).await?;
        for child in children {
            if cancel.is_cancelled() {
                return Err(OnyxError::Cancelled);
            }
            if !is_safe_child_name(&child.name) {
                continue;
            }
            let child_vpath = target.join(&child.name);
            if child.is_dir() {
                delete_remote_dir_recursive(child_vpath, creds.clone(), depth + 1, cancel.clone())
                    .await?;
            } else {
                RemoteClient::delete_entry(&child_vpath, false, &creds, cancel.clone()).await?;
            }
        }
        RemoteClient::delete_entry(&target, true, &creds, cancel).await
    })
}

fn is_safe_child_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0'])
}

fn sanitize_filename(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| match c {
            ':' | '\\' | '/' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim_matches([' ', '.']);
    if trimmed.is_empty() {
        "remote-item".to_string()
    } else {
        trimmed.to_string()
    }
}

fn remote_leaf_name(vpath: &RemoteVirtualPath) -> String {
    vpath
        .remote_path
        .rsplit('/')
        .find(|s| !s.is_empty())
        .map_or_else(|| vpath.host.clone(), ToString::to_string)
}

fn unique_local_path(candidate: &Path) -> PathBuf {
    if !candidate.exists() {
        return candidate.to_path_buf();
    }
    let parent = candidate.parent().unwrap_or_else(|| Path::new("."));
    let stem = candidate
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let ext = candidate.extension().and_then(|e| e.to_str());
    for n in 2..1000u32 {
        let name = match ext {
            Some(ext) if !ext.is_empty() => format!("{stem} ({n}).{ext}"),
            _ => format!("{stem} ({n})"),
        };
        let next = parent.join(name);
        if !next.exists() {
            return next;
        }
    }
    candidate.to_path_buf()
}

fn remote_progress(
    kind: OperationKind,
    current_item: String,
    completed_items: usize,
    total_items: usize,
    bytes_copied: u64,
    total_bytes: u64,
) -> OperationProgress {
    OperationProgress {
        op_id: 0,
        kind,
        current_item,
        completed_items,
        total_items,
        bytes_copied,
        total_bytes,
        finished: false,
        cancelled: false,
        error: None,
    }
}

fn fnv1a_64(input: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}
