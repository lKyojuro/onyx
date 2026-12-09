//! Windows Network (WNet / SMB) connection management and share enumeration.
//!
//! Provides safe Rust wrappers around `WNetAddConnection2W`, `WNetCancelConnection2W`,
//! `WNetOpenEnumW`, `WNetEnumResourceW`, and `NetShareEnum` with RAII resource guards,
//! strict UNC/drive validation, and explicit secret zeroization.

use crate::to_wide_null;
use onyx_core::{OnyxError, OnyxResult};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{Ordering, compiler_fence};
use windows::Win32::Foundation::{
    ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, HANDLE, NO_ERROR, WIN32_ERROR,
};
use windows::Win32::NetworkManagement::NetManagement::{MAX_PREFERRED_LENGTH, NetApiBufferFree};
use windows::Win32::NetworkManagement::WNet::{
    CONNECT_INTERACTIVE, CONNECT_UPDATE_PROFILE, NET_CONNECT_FLAGS, NET_RESOURCE_SCOPE,
    NETRESOURCEW, RESOURCE_CONNECTED, RESOURCE_REMEMBERED, RESOURCETYPE_DISK, RESOURCEUSAGE_ALL,
    WNetAddConnection2W, WNetCancelConnection2W, WNetCloseEnum, WNetEnumResourceW, WNetOpenEnumW,
};
use windows::Win32::Storage::FileSystem::{
    NetShareEnum, SHARE_INFO_1, STYPE_DISKTREE, STYPE_MASK, STYPE_SPECIAL,
};
use windows::core::{PCWSTR, PWSTR};

const INITIAL_ENUM_BUFFER_WORDS: usize = 2048;
const MAX_ENUM_BUF_BYTES: usize = 1024 * 1024;
const MAX_ENUM_ITERATIONS: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MoreDataAction {
    Resize(usize),
    ReturnPartial,
    Fail,
}

fn next_enum_buffer_words(current_words: usize, reported_bytes: usize) -> Option<usize> {
    let word_bytes = std::mem::size_of::<usize>();
    let max_words = MAX_ENUM_BUF_BYTES / word_bytes;
    if current_words >= max_words {
        return None;
    }
    let current_bytes = current_words.saturating_mul(word_bytes);
    let desired_bytes = reported_bytes
        .max(current_bytes.saturating_mul(2))
        .min(MAX_ENUM_BUF_BYTES);
    let needed_words = desired_bytes
        .div_ceil(word_bytes)
        .max(current_words.saturating_add(1))
        .min(max_words);
    (needed_words > current_words).then_some(needed_words)
}

fn plan_more_data_action(
    current_words: usize,
    reported_bytes: usize,
    has_partial_results: bool,
) -> MoreDataAction {
    if let Some(needed_words) = next_enum_buffer_words(current_words, reported_bytes) {
        MoreDataAction::Resize(needed_words)
    } else if has_partial_results {
        MoreDataAction::ReturnPartial
    } else {
        MoreDataAction::Fail
    }
}

/// Classification of a Windows network connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkShareKind {
    /// A network share mapped to a local drive letter (e.g. `Z:`).
    MappedDrive,
    /// A direct UNC connection without a mapped drive letter (e.g. `\\server\share`).
    UncConnection,
}

/// Active or remembered Windows network share connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkConnection {
    pub local_name: Option<String>,
    pub remote_path: String,
    pub provider: Option<String>,
    pub comment: Option<String>,
    pub persistent: bool,
    pub connected: bool,
}

impl NetworkConnection {
    /// Returns whether this connection is a mapped drive letter or an unmapped UNC connection.
    #[must_use]
    pub fn kind(&self) -> NetworkShareKind {
        match self.local_name.as_deref().map(str::trim) {
            Some(name) if !name.is_empty() => NetworkShareKind::MappedDrive,
            _ => NetworkShareKind::UncConnection,
        }
    }

    /// Returns the filesystem root path (`Z:\` for mapped drives, or the UNC path otherwise).
    #[must_use]
    pub fn root_path(&self) -> PathBuf {
        if let Some(local) = self
            .local_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let trimmed = local.trim_end_matches(['\\', '/']);
            if trimmed.len() == 2 && trimmed.as_bytes()[1] == b':' {
                return PathBuf::from(format!("{trimmed}\\"));
            }
            return PathBuf::from(local);
        }
        PathBuf::from(&self.remote_path)
    }

    /// Returns a human-readable display label for UI presentation.
    #[must_use]
    pub fn display_label(&self) -> String {
        if let Some(local) = self
            .local_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            format!("{} ({local})", self.remote_path)
        } else {
            self.remote_path.clone()
        }
    }
}

/// Request parameters for connecting or mapping a Windows network share.
#[derive(Clone, Default)]
pub struct ConnectShareRequest {
    pub remote_path: String,
    pub local_drive: Option<char>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub persistent: bool,
    pub interactive: bool,
}

impl fmt::Debug for ConnectShareRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let password_display: &dyn fmt::Debug = if self.password.is_some() {
            &"<redacted>"
        } else {
            &None::<&str>
        };
        f.debug_struct("ConnectShareRequest")
            .field("remote_path", &self.remote_path)
            .field("local_drive", &self.local_drive)
            .field("username", &self.username)
            .field("password", password_display)
            .field("persistent", &self.persistent)
            .field("interactive", &self.interactive)
            .finish()
    }
}

impl Drop for ConnectShareRequest {
    fn drop(&mut self) {
        if let Some(password) = self.password.as_mut() {
            zeroize_string(password);
        }
    }
}

/// Information about an enumerated share hosted by a remote SMB server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteShareInfo {
    pub server: String,
    pub name: String,
    pub unc_path: String,
    pub comment: Option<String>,
    pub is_special: bool,
}

/// RAII guard for a WNet enumeration handle returned by `WNetOpenEnumW`.
struct WNetEnumGuard(HANDLE);

impl Drop for WNetEnumGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is a valid enumeration handle obtained from `WNetOpenEnumW`
            // and has not been closed yet.
            let _ = unsafe { WNetCloseEnum(self.0) };
        }
    }
}

/// RAII guard for a buffer allocated by `NetShareEnum`.
struct NetApiBufferGuard(*mut u8);

impl Drop for NetApiBufferGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by `NetShareEnum` and has not been freed yet.
            let _ = unsafe { NetApiBufferFree(Some(self.0.cast())) };
            self.0 = std::ptr::null_mut();
        }
    }
}

fn zeroize_string(secret: &mut String) {
    // SAFETY: `as_mut_vec` exposes the initialized backing byte buffer of `secret`.
    // Writing `0u8` preserves valid UTF-8 across the entire slice before clearing it.
    let bytes = unsafe { secret.as_mut_vec() };
    for byte in bytes.iter_mut() {
        // SAFETY: `byte` points to an initialized, aligned element inside `bytes`.
        unsafe {
            std::ptr::write_volatile(byte, 0);
        }
    }
    compiler_fence(Ordering::SeqCst);
    bytes.clear();
}

fn zeroize_wide_vec(buf: &mut Vec<u16>) {
    for word in buf.iter_mut() {
        // SAFETY: `word` points to an initialized, aligned element inside `buf`.
        unsafe {
            std::ptr::write_volatile(word, 0);
        }
    }
    compiler_fence(Ordering::SeqCst);
    buf.clear();
}

fn strip_outer_quotes_and_trim(raw: &str) -> &str {
    let mut s = raw.trim();
    loop {
        let stripped = if s.len() >= 2
            && ((s.starts_with('"') && s.ends_with('"'))
                || (s.starts_with('\'') && s.ends_with('\'')))
        {
            s[1..s.len() - 1].trim()
        } else {
            break;
        };
        s = stripped;
    }
    s
}

fn strip_unc_device_prefix(normalized: &str) -> OnyxResult<String> {
    if normalized.starts_with(r"\\?\") {
        if normalized.len() >= 8 && normalized[4..8].eq_ignore_ascii_case(r"UNC\") {
            return Ok(format!(r"\\{}", &normalized[8..]));
        }
        return Err(OnyxError::InvalidPath {
            message: format!("expected a UNC path, got device path '{normalized}'"),
        });
    }
    Ok(normalized.to_string())
}

/// Validates and normalizes a UNC path (`\\server\share` or deeper).
///
/// Trims whitespace and surrounding quotes, converts `\\?\UNC\` to `\\`, converts `/`
/// to `\`, strips trailing `\`, and rejects empty inputs, control characters, `..`
/// traversal components, local paths (`C:\...`), bare `\\`, or bare `\\server`.
pub fn validate_unc_path(raw: &str) -> OnyxResult<String> {
    let cleaned = strip_outer_quotes_and_trim(raw);
    if cleaned.is_empty() {
        return Err(OnyxError::InvalidPath {
            message: "UNC path cannot be empty".to_string(),
        });
    }
    if cleaned.chars().any(char::is_control) {
        return Err(OnyxError::InvalidPath {
            message: "UNC path contains control characters".to_string(),
        });
    }

    let slashes_normalized = cleaned.replace('/', "\\");
    let unprefixed = strip_unc_device_prefix(&slashes_normalized)?;
    let trimmed = unprefixed.trim_end_matches('\\');

    if !trimmed.starts_with(r"\\") || trimmed.starts_with(r"\\\") {
        return Err(OnyxError::InvalidPath {
            message: format!("invalid UNC path '{raw}': must start with \\\\server\\share"),
        });
    }

    let body = &trimmed[2..];
    if body.is_empty() {
        return Err(OnyxError::InvalidPath {
            message: "UNC path is missing server and share name".to_string(),
        });
    }

    let parts: Vec<&str> = body.split('\\').collect();
    if parts.len() < 2 {
        return Err(OnyxError::InvalidPath {
            message: format!("UNC path '{raw}' must include both a server and a share name"),
        });
    }
    if parts.iter().any(|part| part.is_empty()) {
        return Err(OnyxError::InvalidPath {
            message: format!("UNC path '{raw}' contains empty path segments"),
        });
    }
    if parts.iter().any(|part| *part == ".." || *part == ".") {
        return Err(OnyxError::InvalidPath {
            message: format!("UNC path '{raw}' cannot contain relative traversal segments"),
        });
    }
    if parts[0].contains(':') || parts[1].contains(':') {
        return Err(OnyxError::InvalidPath {
            message: format!("UNC path '{raw}' contains an invalid drive designator"),
        });
    }

    Ok(format!(r"\\{}", parts.join("\\")))
}

/// Validates and normalizes a server specifier (`server`, `\\server`, or `\\server\share`)
/// to `\\server`.
pub fn validate_unc_server(raw: &str) -> OnyxResult<String> {
    let cleaned = strip_outer_quotes_and_trim(raw);
    if cleaned.is_empty() {
        return Err(OnyxError::InvalidPath {
            message: "server name cannot be empty".to_string(),
        });
    }
    if cleaned.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(OnyxError::InvalidPath {
            message: format!("server name '{raw}' contains whitespace or control characters"),
        });
    }

    let slashes_normalized = cleaned.replace('/', "\\");
    let unprefixed = strip_unc_device_prefix(&slashes_normalized)?;

    if unprefixed.contains(':') {
        return Err(OnyxError::InvalidPath {
            message: format!("expected a network server name, got local path '{raw}'"),
        });
    }

    let without_prefix = if let Some(rest) = unprefixed.strip_prefix(r"\\") {
        if rest.starts_with('\\') {
            return Err(OnyxError::InvalidPath {
                message: format!("invalid server name '{raw}'"),
            });
        }
        rest
    } else if unprefixed.starts_with('\\') {
        return Err(OnyxError::InvalidPath {
            message: format!("invalid server name '{raw}'"),
        });
    } else {
        unprefixed.as_str()
    };

    let server = without_prefix.split('\\').next().unwrap_or("");
    if server.is_empty() || server == "." || server == ".." {
        return Err(OnyxError::InvalidPath {
            message: format!("invalid server name '{raw}'"),
        });
    }

    Ok(format!(r"\\{server}"))
}

/// Validates and normalizes a mapped drive letter (`'A'..='Z'` excluding system drive `'C'`),
/// returning `"X:"` without a trailing backslash.
pub fn normalize_drive_letter(letter: char) -> OnyxResult<String> {
    let upper = letter.to_ascii_uppercase();
    if !upper.is_ascii_alphabetic() {
        return Err(OnyxError::InvalidPath {
            message: format!("invalid drive letter '{letter}': expected an ASCII letter A-Z"),
        });
    }
    if upper == 'C' {
        return Err(OnyxError::InvalidPath {
            message: "drive letter 'C:' is reserved for the system drive".to_string(),
        });
    }
    Ok(format!("{upper}:"))
}

fn normalize_disconnect_target(raw: &str) -> OnyxResult<String> {
    let cleaned = strip_outer_quotes_and_trim(raw);
    if cleaned.is_empty() {
        return Err(OnyxError::InvalidPath {
            message: "disconnect target cannot be empty".to_string(),
        });
    }
    if cleaned.chars().any(char::is_control) {
        return Err(OnyxError::InvalidPath {
            message: "disconnect target contains control characters".to_string(),
        });
    }

    let slashes_normalized = cleaned.replace('/', "\\");
    let trimmed = slashes_normalized.trim_end_matches('\\');
    if trimmed.len() == 2
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed.as_bytes()[1] == b':'
        && let Some(ch) = trimmed.chars().next()
    {
        return normalize_drive_letter(ch);
    }

    validate_unc_path(trimmed)
}

/// Formats a Win32/WNet error code into a clear user-facing [`OnyxError::Platform`].
#[must_use]
pub fn format_wnet_error(code: u32, context: &str) -> OnyxError {
    let detail = match code {
        5 => "Access denied".to_string(),
        53 => "Network path not found".to_string(),
        67 => "Network name not found".to_string(),
        85 => "Local device name already in use".to_string(),
        86 | 1326 => "Invalid credentials / logon failure".to_string(),
        1219 => "Multiple connections / credential conflict to the same server".to_string(),
        _ => {
            let msg = WIN32_ERROR(code).to_hresult().message();
            let trimmed = msg.trim();
            if trimmed.is_empty() {
                "Unknown Windows network error".to_string()
            } else {
                trimmed.to_string()
            }
        }
    };

    OnyxError::Platform {
        message: format!("{context}: {detail} (Win32 error {code})"),
    }
}

/// Connects or maps a Windows network share using `WNetAddConnection2W`.
///
/// Sensitive password buffers are explicitly zeroized before returning regardless of success
/// or failure. `CONNECT_UPDATE_PROFILE` is only applied when both `req.persistent` is `true`
/// and `req.local_drive` is specified (Win32 rejects `CONNECT_UPDATE_PROFILE` on driveless
/// UNC connections with `ERROR_INVALID_PARAMETER`).
pub fn connect_network_share(mut req: ConnectShareRequest) -> OnyxResult<NetworkConnection> {
    let remote_path = validate_unc_path(&req.remote_path)?;
    let local_name = req.local_drive.map(normalize_drive_letter).transpose()?;

    let mut remote_w = to_wide_null(OsStr::new(&remote_path));
    let mut local_w = local_name.as_deref().map(|s| to_wide_null(OsStr::new(s)));
    let user_w = req
        .username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| to_wide_null(OsStr::new(s)));
    let mut pass_w = req.password.as_deref().map(|s| to_wide_null(OsStr::new(s)));

    let persistent = req.persistent && local_w.is_some();
    let mut flags = NET_CONNECT_FLAGS::default();
    if persistent {
        flags |= CONNECT_UPDATE_PROFILE;
    }
    if req.interactive {
        flags |= CONNECT_INTERACTIVE;
    }

    let local_pwstr = local_w
        .as_mut()
        .map_or_else(PWSTR::null, |buf| PWSTR(buf.as_mut_ptr()));
    let net_resource = NETRESOURCEW {
        dwType: RESOURCETYPE_DISK,
        lpLocalName: local_pwstr,
        lpRemoteName: PWSTR(remote_w.as_mut_ptr()),
        ..Default::default()
    };

    let pass_pcwstr = pass_w
        .as_ref()
        .map_or_else(PCWSTR::null, |buf| PCWSTR(buf.as_ptr()));
    let user_pcwstr = user_w
        .as_ref()
        .map_or_else(PCWSTR::null, |buf| PCWSTR(buf.as_ptr()));

    // SAFETY: `net_resource` points to valid null-terminated UTF-16 buffers (`remote_w` and
    // optional `local_w`), and `pass_pcwstr` / `user_pcwstr` are either null or point to
    // valid null-terminated UTF-16 buffers for the duration of `WNetAddConnection2W`.
    let err =
        unsafe { WNetAddConnection2W(&raw const net_resource, pass_pcwstr, user_pcwstr, flags) };

    if let Some(buf) = pass_w.as_mut() {
        zeroize_wide_vec(buf);
    }
    if let Some(password) = req.password.as_mut() {
        zeroize_string(password);
    }
    req.password = None;

    if err != NO_ERROR {
        return Err(format_wnet_error(
            err.0,
            &format!("Failed to connect network share '{remote_path}'"),
        ));
    }

    Ok(NetworkConnection {
        local_name,
        remote_path,
        provider: None,
        comment: None,
        persistent,
        connected: true,
    })
}

/// Disconnects a mapped drive (`Z:` or `Z:\`) or UNC connection (`\\server\share`).
pub fn disconnect_network_share(target: &str, update_profile: bool, force: bool) -> OnyxResult<()> {
    let normalized = normalize_disconnect_target(target)?;
    let target_w = to_wide_null(OsStr::new(&normalized));
    let flags = if update_profile {
        CONNECT_UPDATE_PROFILE
    } else {
        NET_CONNECT_FLAGS::default()
    };

    // SAFETY: `target_w` is a valid null-terminated UTF-16 device or UNC name.
    let err = unsafe { WNetCancelConnection2W(PCWSTR(target_w.as_ptr()), flags, force) };
    if err != NO_ERROR {
        return Err(format_wnet_error(
            err.0,
            &format!("Failed to disconnect network share '{normalized}'"),
        ));
    }
    Ok(())
}

/// SAFETY: Caller must guarantee `ptr` is either null or points to a valid null-terminated
/// UTF-16 string alive for the duration of this call.
unsafe fn pwstr_to_optional_string(ptr: PWSTR) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Guaranteed by caller's precondition.
    let wide = unsafe { ptr.as_wide() };
    let decoded = String::from_utf16_lossy(wide);
    let trimmed = decoded.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn enumerate_wnet_scope(
    scope: NET_RESOURCE_SCOPE,
    is_connected_scope: bool,
) -> OnyxResult<Vec<NetworkConnection>> {
    let mut handle = HANDLE::default();
    // SAFETY: `handle` receives a new WNet enumeration handle; `lpnetresource` is `None` to
    // enumerate top-level resources in `scope`.
    let open_err = unsafe {
        WNetOpenEnumW(
            scope,
            RESOURCETYPE_DISK,
            RESOURCEUSAGE_ALL,
            None,
            &raw mut handle,
        )
    };
    if open_err == ERROR_NO_MORE_ITEMS {
        return Ok(Vec::new());
    }
    if open_err != NO_ERROR {
        return Err(format_wnet_error(
            open_err.0,
            "Failed to open network connection enumeration",
        ));
    }
    let guard = WNetEnumGuard(handle);

    let mut buffer = vec![0usize; INITIAL_ENUM_BUFFER_WORDS];
    let mut results = Vec::new();

    for _ in 0..MAX_ENUM_ITERATIONS {
        let mut count = u32::MAX;
        let mut byte_size =
            u32::try_from(std::mem::size_of_val(buffer.as_slice())).unwrap_or(u32::MAX);

        // SAFETY: `guard.0` is an open WNet enumeration handle, `buffer` is `usize`-aligned
        // (matching `NETRESOURCEW` pointer alignment), and `byte_size` reflects its byte length.
        let enum_err = unsafe {
            WNetEnumResourceW(
                guard.0,
                &raw mut count,
                buffer.as_mut_ptr().cast(),
                &raw mut byte_size,
            )
        };

        if enum_err == ERROR_NO_MORE_ITEMS {
            break;
        }
        if enum_err == ERROR_MORE_DATA {
            match plan_more_data_action(buffer.len(), byte_size as usize, !results.is_empty()) {
                MoreDataAction::Resize(needed_words) => {
                    buffer.resize(needed_words, 0);
                    continue;
                }
                MoreDataAction::ReturnPartial => break,
                MoreDataAction::Fail => {
                    return Err(format_wnet_error(
                        enum_err.0,
                        "Failed to enumerate network connections",
                    ));
                }
            }
        }
        if enum_err != NO_ERROR {
            return Err(format_wnet_error(
                enum_err.0,
                "Failed to enumerate network connections",
            ));
        }

        let entry_count = count as usize;
        let max_entries =
            std::mem::size_of_val(buffer.as_slice()) / std::mem::size_of::<NETRESOURCEW>();
        let safe_count = entry_count.min(max_entries);
        let entries_ptr = buffer.as_ptr().cast::<NETRESOURCEW>();

        for idx in 0..safe_count {
            // SAFETY: `WNetEnumResourceW` populated `safe_count` contiguous `NETRESOURCEW`
            // structures in `buffer`, and string pointers remain valid until the next call.
            let nr = unsafe { &*entries_ptr.add(idx) };
            // SAFETY: `lpRemoteName`, `lpLocalName`, `lpProvider`, and `lpComment` are null or
            // null-terminated UTF-16 strings inside `buffer` owned by this function.
            let remote_opt = unsafe { pwstr_to_optional_string(nr.lpRemoteName) };
            let Some(remote_path) = remote_opt else {
                continue;
            };
            // SAFETY: Same lifetime guarantee inside `buffer`.
            let local_name = unsafe { pwstr_to_optional_string(nr.lpLocalName) };
            // SAFETY: Same lifetime guarantee inside `buffer`.
            let provider = unsafe { pwstr_to_optional_string(nr.lpProvider) };
            // SAFETY: Same lifetime guarantee inside `buffer`.
            let comment = unsafe { pwstr_to_optional_string(nr.lpComment) };

            results.push(NetworkConnection {
                local_name,
                remote_path,
                provider,
                comment,
                persistent: !is_connected_scope,
                connected: is_connected_scope,
            });
        }
    }

    Ok(results)
}

fn connection_dedup_key(conn: &NetworkConnection) -> (String, String) {
    let local_key = conn
        .local_name
        .as_deref()
        .map(|s| s.trim().trim_end_matches(['\\', '/']).to_ascii_lowercase())
        .unwrap_or_default();
    let remote_key = conn
        .remote_path
        .trim()
        .trim_end_matches(['\\', '/'])
        .to_ascii_lowercase();
    (local_key, remote_key)
}

/// Deduplicates connected and remembered network connections, preferring `connected = true`
/// and `persistent = true` when the same connection appears in both scopes.
#[must_use]
pub fn merge_network_connections(
    connected: Vec<NetworkConnection>,
    remembered: Vec<NetworkConnection>,
) -> Vec<NetworkConnection> {
    let mut merged: HashMap<(String, String), NetworkConnection> = HashMap::new();

    for incoming in connected.into_iter().chain(remembered) {
        let key = connection_dedup_key(&incoming);
        match merged.get_mut(&key) {
            Some(existing) => {
                existing.connected |= incoming.connected;
                existing.persistent |= incoming.persistent;
                if existing.local_name.is_none() {
                    existing.local_name = incoming.local_name;
                }
                if existing.provider.is_none() {
                    existing.provider = incoming.provider;
                }
                if existing.comment.is_none() {
                    existing.comment = incoming.comment;
                }
            }
            None => {
                merged.insert(key, incoming);
            }
        }
    }

    let mut list: Vec<NetworkConnection> = merged.into_values().collect();
    list.sort_by(|a, b| {
        let a_is_mapped = a.kind() == NetworkShareKind::MappedDrive;
        let b_is_mapped = b.kind() == NetworkShareKind::MappedDrive;
        b_is_mapped
            .cmp(&a_is_mapped)
            .then_with(|| {
                let a_local = a.local_name.as_deref().unwrap_or("").to_ascii_lowercase();
                let b_local = b.local_name.as_deref().unwrap_or("").to_ascii_lowercase();
                a_local.cmp(&b_local)
            })
            .then_with(|| {
                a.remote_path
                    .to_ascii_lowercase()
                    .cmp(&b.remote_path.to_ascii_lowercase())
            })
    });
    list
}

/// Enumerates currently connected and remembered Windows network disk connections.
pub fn enumerate_network_connections() -> OnyxResult<Vec<NetworkConnection>> {
    let connected = enumerate_wnet_scope(RESOURCE_CONNECTED, true)?;
    let remembered = enumerate_wnet_scope(RESOURCE_REMEMBERED, false)?;
    Ok(merge_network_connections(connected, remembered))
}

/// Enumerates disk shares exposed by a remote server via `NetShareEnum` (level 1).
pub fn enumerate_server_shares(
    server: &str,
    include_special: bool,
) -> OnyxResult<Vec<RemoteShareInfo>> {
    let normalized_server = validate_unc_server(server)?;
    let server_w = to_wide_null(OsStr::new(&normalized_server));

    let mut buf_ptr: *mut u8 = std::ptr::null_mut();
    let mut entries_read: u32 = 0;
    let mut total_entries: u32 = 0;

    // SAFETY: `server_w` is a valid null-terminated UTF-16 server name (`\\server`),
    // and `buf_ptr`, `entries_read`, and `total_entries` are valid writable out-pointers.
    let status = unsafe {
        NetShareEnum(
            PCWSTR(server_w.as_ptr()),
            1,
            &raw mut buf_ptr,
            MAX_PREFERRED_LENGTH,
            &raw mut entries_read,
            &raw mut total_entries,
            None,
        )
    };
    let _guard = NetApiBufferGuard(buf_ptr);

    if status != 0 {
        return Err(format_wnet_error(
            status,
            &format!("Failed to enumerate shares on '{normalized_server}'"),
        ));
    }

    if buf_ptr.is_null() || entries_read == 0 {
        return Ok(Vec::new());
    }

    let base = buf_ptr.cast::<SHARE_INFO_1>();
    let mut shares = Vec::with_capacity(entries_read as usize);

    for idx in 0..(entries_read as usize) {
        // SAFETY: `NetShareEnum` succeeded and returned `entries_read` `SHARE_INFO_1` entries
        // inside the buffer kept alive by `_guard`.
        let info = unsafe { base.add(idx).read_unaligned() };
        if (info.shi1_type & STYPE_MASK) != STYPE_DISKTREE {
            continue;
        }
        let is_special = info.shi1_type.contains(STYPE_SPECIAL);
        if is_special && !include_special {
            continue;
        }

        // SAFETY: `shi1_netname` and `shi1_remark` are null or point to null-terminated
        // UTF-16 strings inside the `NetShareEnum` buffer owned by `_guard`.
        let Some(name) = (unsafe { pwstr_to_optional_string(info.shi1_netname) }) else {
            continue;
        };
        // SAFETY: Same buffer lifetime guarantee as `shi1_netname`.
        let comment = unsafe { pwstr_to_optional_string(info.shi1_remark) };
        let unc_path = format!(r"{normalized_server}\{name}");

        shares.push(RemoteShareInfo {
            server: normalized_server.clone(),
            name,
            unc_path,
            comment,
            is_special,
        });
    }

    shares.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });

    Ok(shares)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn validate_unc_path_normalizes_valid_inputs() {
        assert_eq!(
            validate_unc_path(r"  \\fileserver\media\  ").unwrap(),
            r"\\fileserver\media"
        );
        assert_eq!(
            validate_unc_path(r#" "\\fileserver\media\docs\" "#).unwrap(),
            r"\\fileserver\media\docs"
        );
        assert_eq!(
            validate_unc_path("//nas.local/public/photos/").unwrap(),
            r"\\nas.local\public\photos"
        );
        assert_eq!(
            validate_unc_path(r"\\?\UNC\fileserver\share\").unwrap(),
            r"\\fileserver\share"
        );
        assert_eq!(
            validate_unc_path(r"\\?\unc\fileserver\share\sub").unwrap(),
            r"\\fileserver\share\sub"
        );
    }

    #[test]
    fn validate_unc_path_rejects_invalid_inputs() {
        for bad in [
            "",
            "   ",
            "\"\"",
            r"\\",
            r"\\\",
            r"\\server",
            r"\\server\",
            r"C:\Windows",
            r"D:/Projects",
            r"\\?\C:\Windows",
            r"\\server\share\..\secret",
            r"\\server\.\share",
            r"\\server\\share",
            r"\\C:\share",
            "\\\\server\\share\0bad",
            "\\\\server\\share\nbad",
        ] {
            let res = validate_unc_path(bad);
            assert!(
                matches!(res, Err(OnyxError::InvalidPath { .. })),
                "expected InvalidPath for {bad:?}, got {res:?}"
            );
        }
    }

    #[test]
    fn validate_unc_server_normalizes_and_rejects_bad_inputs() {
        assert_eq!(validate_unc_server("fileserver").unwrap(), r"\\fileserver");
        assert_eq!(
            validate_unc_server(r"  \\fileserver  ").unwrap(),
            r"\\fileserver"
        );
        assert_eq!(
            validate_unc_server(r#" "\\fileserver\share\sub" "#).unwrap(),
            r"\\fileserver"
        );
        assert_eq!(validate_unc_server("//nas/public").unwrap(), r"\\nas");
        assert_eq!(
            validate_unc_server(r"\\?\UNC\nas\public").unwrap(),
            r"\\nas"
        );

        for bad in [
            "",
            "   ",
            r"\\",
            r"\\\",
            r"\fileserver",
            r"C:\",
            "C:",
            r"\\?\C:\Windows",
            "bad server",
            "bad\tserver",
            "..",
            r"\\..",
        ] {
            let res = validate_unc_server(bad);
            assert!(
                matches!(res, Err(OnyxError::InvalidPath { .. })),
                "expected InvalidPath for {bad:?}, got {res:?}"
            );
        }
    }

    #[test]
    fn normalize_drive_letter_validates_letters_and_blocks_c() {
        assert_eq!(normalize_drive_letter('z').unwrap(), "Z:");
        assert_eq!(normalize_drive_letter('D').unwrap(), "D:");
        assert_eq!(normalize_drive_letter('a').unwrap(), "A:");

        assert!(matches!(
            normalize_drive_letter('c'),
            Err(OnyxError::InvalidPath { .. })
        ));
        assert!(matches!(
            normalize_drive_letter('C'),
            Err(OnyxError::InvalidPath { .. })
        ));
        assert!(matches!(
            normalize_drive_letter('1'),
            Err(OnyxError::InvalidPath { .. })
        ));
        assert!(matches!(
            normalize_drive_letter('é'),
            Err(OnyxError::InvalidPath { .. })
        ));
    }

    #[test]
    fn normalize_disconnect_target_handles_drives_and_unc() {
        assert_eq!(normalize_disconnect_target(r" z:\ ").unwrap(), "Z:");
        assert_eq!(normalize_disconnect_target("Z:").unwrap(), "Z:");
        assert_eq!(
            normalize_disconnect_target(r#" "//nas/media/" "#).unwrap(),
            r"\\nas\media"
        );
        assert!(matches!(
            normalize_disconnect_target(r"C:\"),
            Err(OnyxError::InvalidPath { .. })
        ));
        assert!(matches!(
            normalize_disconnect_target(""),
            Err(OnyxError::InvalidPath { .. })
        ));
    }

    #[test]
    fn connect_share_request_debug_redacts_password() {
        let with_secret = ConnectShareRequest {
            remote_path: r"\\server\share".to_string(),
            local_drive: Some('Z'),
            username: Some("alice".to_string()),
            password: Some("SuperSecret123!".to_string()),
            persistent: true,
            interactive: false,
        };
        let debug_with = format!("{with_secret:?}");
        assert!(debug_with.contains("<redacted>"), "{debug_with}");
        assert!(!debug_with.contains("SuperSecret123!"), "{debug_with}");
        assert!(debug_with.contains("alice"), "{debug_with}");

        let without_secret = ConnectShareRequest::default();
        let debug_without = format!("{without_secret:?}");
        assert!(debug_without.contains("None"), "{debug_without}");
        assert!(!debug_without.contains("<redacted>"), "{debug_without}");
    }

    #[test]
    fn zeroize_helpers_overwrite_backing_memory_before_drop() {
        let mut secret = String::with_capacity(32);
        secret.push_str("TopSecretPassphrase!");
        let ptr = secret.as_ptr();
        let orig_len = secret.len();
        assert!(secret.capacity() >= orig_len);

        zeroize_string(&mut secret);
        assert!(secret.is_empty());
        // SAFETY: `secret` is still alive with `capacity >= orig_len`, and `zeroize_string`
        // wrote initialized `0u8` bytes across `0..orig_len` before clearing `len`.
        let wiped = unsafe { std::slice::from_raw_parts(ptr, orig_len) };
        assert!(wiped.iter().all(|&b| b == 0));

        let mut wide = vec![0x0041u16, 0x0042, 0x0043, 0];
        let wptr = wide.as_ptr();
        let wlen = wide.len();
        zeroize_wide_vec(&mut wide);
        assert!(wide.is_empty());
        // SAFETY: `wide` is still alive with `capacity >= wlen` and initialized zeroed `u16`s.
        let wiped_wide = unsafe { std::slice::from_raw_parts(wptr, wlen) };
        assert!(wiped_wide.iter().all(|&w| w == 0));

        let req = ConnectShareRequest {
            remote_path: r"\\server\share".to_string(),
            local_drive: None,
            username: None,
            password: Some("AnotherSecret".to_string()),
            persistent: false,
            interactive: false,
        };
        drop(req);
    }

    #[test]
    fn format_wnet_error_produces_clear_messages() {
        let cases = [
            (5, "Access denied"),
            (53, "Network path not found"),
            (67, "Network name not found"),
            (85, "Local device name already in use"),
            (86, "Invalid credentials"),
            (1326, "Invalid credentials"),
            (1219, "credential conflict"),
        ];
        for (code, expected_substr) in cases {
            match format_wnet_error(code, "Mount share") {
                OnyxError::Platform { message } => {
                    assert!(
                        message.contains("Mount share"),
                        "missing context for code {code}: {message}"
                    );
                    assert!(
                        message.contains(expected_substr),
                        "missing '{expected_substr}' for code {code}: {message}"
                    );
                    assert!(
                        message.contains(&code.to_string()),
                        "missing numeric code {code}: {message}"
                    );
                }
                other => panic!("expected OnyxError::Platform, got {other:?}"),
            }
        }

        // Fallback code uses WIN32_ERROR(code).to_hresult().message()
        match format_wnet_error(87, "Connect") {
            OnyxError::Platform { message } => {
                assert!(message.contains("Connect"));
                assert!(message.contains("87"));
            }
            other => panic!("expected OnyxError::Platform, got {other:?}"),
        }
    }

    #[test]
    fn merge_network_connections_deduplicates_and_prefers_connected_and_persistent() {
        let connected = vec![
            NetworkConnection {
                local_name: Some("Z:".to_string()),
                remote_path: r"\\fileserver\media".to_string(),
                provider: Some("Microsoft Windows Network".to_string()),
                comment: None,
                persistent: false,
                connected: true,
            },
            NetworkConnection {
                local_name: None,
                remote_path: r"\\fileserver\scratch".to_string(),
                provider: Some("Microsoft Windows Network".to_string()),
                comment: Some("Temp".to_string()),
                persistent: false,
                connected: true,
            },
        ];

        let remembered = vec![
            NetworkConnection {
                local_name: Some("z:".to_string()),
                remote_path: r"\\FILESERVER\Media\".to_string(),
                provider: None,
                comment: Some("Media library".to_string()),
                persistent: true,
                connected: false,
            },
            NetworkConnection {
                local_name: Some("Y:".to_string()),
                remote_path: r"\\fileserver\archive".to_string(),
                provider: Some("Microsoft Windows Network".to_string()),
                comment: None,
                persistent: true,
                connected: false,
            },
        ];

        let merged = merge_network_connections(connected, remembered);
        assert_eq!(merged.len(), 3);

        // Mapped drives sorted before UNC connections: Y: then Z:, then UNC \\fileserver\scratch.
        assert_eq!(merged[0].local_name.as_deref(), Some("Y:"));
        assert!(!merged[0].connected);
        assert!(merged[0].persistent);

        assert_eq!(merged[1].local_name.as_deref(), Some("Z:"));
        assert!(merged[1].connected);
        assert!(merged[1].persistent);
        assert_eq!(
            merged[1].provider.as_deref(),
            Some("Microsoft Windows Network")
        );
        assert_eq!(merged[1].comment.as_deref(), Some("Media library"));

        assert_eq!(merged[2].local_name, None);
        assert_eq!(merged[2].remote_path, r"\\fileserver\scratch");
        assert!(merged[2].connected);
        assert!(!merged[2].persistent);
    }

    #[test]
    fn network_connection_helpers_return_expected_kind_root_and_label() {
        let mapped = NetworkConnection {
            local_name: Some("Z:".to_string()),
            remote_path: r"\\nas\media".to_string(),
            provider: None,
            comment: None,
            persistent: true,
            connected: true,
        };
        assert_eq!(mapped.kind(), NetworkShareKind::MappedDrive);
        assert_eq!(mapped.root_path(), PathBuf::from(r"Z:\"));
        assert_eq!(mapped.display_label(), r"\\nas\media (Z:)");

        let unc = NetworkConnection {
            local_name: None,
            remote_path: r"\\nas\public".to_string(),
            provider: None,
            comment: None,
            persistent: false,
            connected: true,
        };
        assert_eq!(unc.kind(), NetworkShareKind::UncConnection);
        assert_eq!(unc.root_path(), PathBuf::from(r"\\nas\public"));
        assert_eq!(unc.display_label(), r"\\nas\public");
    }

    #[test]
    fn enum_buffer_growth_and_cap_terminate_cleanly() {
        let word_bytes = std::mem::size_of::<usize>();
        let max_words = MAX_ENUM_BUF_BYTES / word_bytes;

        // Doubles when reported_bytes is zero or smaller than current size.
        assert_eq!(
            next_enum_buffer_words(INITIAL_ENUM_BUFFER_WORDS, 0),
            Some(INITIAL_ENUM_BUFFER_WORDS * 2)
        );

        // Honors larger reported_bytes up to the maximum cap.
        let requested_bytes = 128 * 1024;
        assert_eq!(
            next_enum_buffer_words(INITIAL_ENUM_BUFFER_WORDS, requested_bytes),
            Some(requested_bytes.div_ceil(word_bytes))
        );

        // Clamps oversized reported_bytes to MAX_ENUM_BUF_BYTES, then returns None at the cap.
        assert_eq!(
            next_enum_buffer_words(INITIAL_ENUM_BUFFER_WORDS, MAX_ENUM_BUF_BYTES * 4),
            Some(max_words)
        );
        assert_eq!(
            next_enum_buffer_words(max_words, MAX_ENUM_BUF_BYTES * 4),
            None
        );

        // Repeated doubling reaches the cap well within MAX_ENUM_ITERATIONS.
        let mut words = INITIAL_ENUM_BUFFER_WORDS;
        let mut steps = 0usize;
        while let Some(next_words) = next_enum_buffer_words(words, 0) {
            assert!(next_words > words);
            words = next_words;
            steps += 1;
            assert!(steps <= MAX_ENUM_ITERATIONS);
        }
        assert_eq!(words, max_words);

        // At the cap, partial results are preserved instead of failing.
        assert_eq!(
            plan_more_data_action(INITIAL_ENUM_BUFFER_WORDS, 0, true),
            MoreDataAction::Resize(INITIAL_ENUM_BUFFER_WORDS * 2)
        );
        assert_eq!(
            plan_more_data_action(max_words, 0, true),
            MoreDataAction::ReturnPartial
        );
        assert_eq!(
            plan_more_data_action(max_words, 0, false),
            MoreDataAction::Fail
        );
    }
}
