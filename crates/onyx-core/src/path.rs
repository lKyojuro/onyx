use crate::types::{FileEntry, FileKind};
use chrono::{DateTime, Local, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

/// Delimiter separating a host archive path from an in-archive relative path
/// (e.g. `C:\Downloads\bundle.zip::src/main.rs`).
pub const ARCHIVE_PATH_DELIMITER: &str = "::";

/// Normalized representation of a folder or file inside an archive container.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ArchiveVirtualPath {
    pub archive_path: PathBuf,
    pub inner_path: String,
}

impl ArchiveVirtualPath {
    /// Creates a virtual path pointing at the root of `archive_path`.
    #[must_use]
    pub fn root(archive_path: PathBuf) -> Self {
        Self {
            archive_path,
            inner_path: String::new(),
        }
    }

    /// Creates a normalized virtual archive path for `inner_path` inside `archive_path`.
    #[must_use]
    pub fn new(archive_path: PathBuf, inner_path: impl AsRef<str>) -> Self {
        Self {
            archive_path,
            inner_path: Self::normalize_inner(inner_path.as_ref()),
        }
    }

    fn normalize_inner(raw: &str) -> String {
        raw.replace('\\', "/")
            .split('/')
            .filter(|seg| !seg.is_empty() && *seg != ".")
            .collect::<Vec<_>>()
            .join("/")
    }

    /// Parses `<archive>::<inner>` paths while ignoring Shell namespace CLSIDs (`::{...}`).
    #[must_use]
    pub fn parse(path: &Path) -> Option<Self> {
        let display = normalize_display_path(path);
        if display.starts_with(ARCHIVE_PATH_DELIMITER) {
            return None;
        }
        let (left, right) = display.split_once(ARCHIVE_PATH_DELIMITER)?;
        let archive = left.trim();
        if archive.is_empty() {
            return None;
        }
        Some(Self::new(PathBuf::from(archive), right))
    }

    /// Converts this virtual location back into `<archive>::<inner>` `PathBuf` notation.
    #[must_use]
    pub fn to_path_buf(&self) -> PathBuf {
        PathBuf::from(format!(
            "{}{}{}",
            normalize_display_path(&self.archive_path),
            ARCHIVE_PATH_DELIMITER,
            self.inner_path
        ))
    }

    /// Returns the parent directory path (either an outer inner folder or the archive's host folder).
    #[must_use]
    pub fn parent(&self) -> PathBuf {
        if self.inner_path.is_empty() {
            return self
                .archive_path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map_or_else(|| self.archive_path.clone(), Path::to_path_buf);
        }
        if let Some((dir, _)) = self.inner_path.rsplit_once('/') {
            Self::new(self.archive_path.clone(), dir).to_path_buf()
        } else {
            Self::root(self.archive_path.clone()).to_path_buf()
        }
    }

    /// Appends a child relative segment onto this virtual archive path.
    #[must_use]
    pub fn join(&self, child: &str) -> Self {
        let child_norm = Self::normalize_inner(child);
        if self.inner_path.is_empty() {
            Self::new(self.archive_path.clone(), child_norm)
        } else if child_norm.is_empty() {
            self.clone()
        } else {
            Self::new(
                self.archive_path.clone(),
                format!("{}/{}", self.inner_path, child_norm),
            )
        }
    }

    /// Returns the display label (inner folder name, or the archive file name at archive root).
    #[must_use]
    pub fn display_label(&self) -> String {
        if let Some((_, leaf)) = self.inner_path.rsplit_once('/') {
            return leaf.to_string();
        }
        if !self.inner_path.is_empty() {
            return self.inner_path.clone();
        }
        self.archive_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| normalize_display_path(&self.archive_path))
    }

    /// Builds clickable breadcrumbs combining host filesystem segments and in-archive segments.
    #[must_use]
    pub fn breadcrumbs(&self) -> Vec<BreadcrumbSegment> {
        let mut segments = self
            .archive_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(build_breadcrumbs)
            .unwrap_or_default();

        let archive_label = self
            .archive_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| normalize_display_path(&self.archive_path));

        segments.push(BreadcrumbSegment {
            label: archive_label,
            path: Self::root(self.archive_path.clone()).to_path_buf(),
        });

        let mut acc = String::new();
        for seg in self.inner_path.split('/').filter(|s| !s.is_empty()) {
            if !acc.is_empty() {
                acc.push('/');
            }
            acc.push_str(seg);
            segments.push(BreadcrumbSegment {
                label: seg.to_string(),
                path: Self::new(self.archive_path.clone(), &acc).to_path_buf(),
            });
        }
        segments
    }
}

/// Supported remote virtual filesystem transport protocols (`ftp://` and `sftp://`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RemoteProtocol {
    Ftp,
    Sftp,
}

impl RemoteProtocol {
    /// URI scheme prefix without `"://"`.
    #[must_use]
    pub const fn scheme(self) -> &'static str {
        match self {
            Self::Ftp => "ftp",
            Self::Sftp => "sftp",
        }
    }

    /// Standard TCP port for the protocol (`21` for FTP, `22` for SFTP).
    #[must_use]
    pub const fn default_port(self) -> u16 {
        match self {
            Self::Ftp => 21,
            Self::Sftp => 22,
        }
    }

    /// Short uppercase UI label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ftp => "FTP",
            Self::Sftp => "SFTP",
        }
    }

    /// Parses a case-insensitive protocol name (`"ftp"` or `"sftp"`).
    #[must_use]
    pub fn from_scheme(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ftp" => Some(Self::Ftp),
            "sftp" => Some(Self::Sftp),
            _ => None,
        }
    }
}

/// Normalized representation of a directory or file accessed over `ftp://` or `sftp://`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RemoteVirtualPath {
    pub protocol: RemoteProtocol,
    pub username: Option<String>,
    pub host: String,
    pub port: u16,
    pub remote_path: String,
}

impl RemoteVirtualPath {
    /// Constructs a validated [`RemoteVirtualPath`], normalizing host and UNIX remote path (`/`).
    #[must_use]
    pub fn new(
        protocol: RemoteProtocol,
        username: Option<String>,
        host: impl Into<String>,
        port: Option<u16>,
        remote_path: impl AsRef<str>,
    ) -> Option<Self> {
        let host = host.into().trim().to_string();
        if host.is_empty()
            || host.starts_with('-')
            || host.contains('/')
            || host.contains('\\')
            || host.chars().any(char::is_whitespace)
            || host.chars().any(char::is_control)
        {
            return None;
        }
        // A leading '-' or an '@' would be reinterpreted by the OpenSSH client as an option or
        // split the `user@host` destination, so such user names are rejected rather than escaped.
        let clean_user = username.map(|u| u.trim().to_string()).filter(|u| {
            !u.is_empty()
                && !u.starts_with('-')
                && !u.contains('@')
                && !u.chars().any(char::is_control)
        });
        let port = match port {
            Some(0) | None => protocol.default_port(),
            Some(p) => p,
        };
        let remote_path = Self::normalize_remote_path(remote_path.as_ref());
        Some(Self {
            protocol,
            username: clean_user,
            host,
            port,
            remote_path,
        })
    }

    fn normalize_remote_path(raw: &str) -> String {
        let mut stack: Vec<String> = Vec::new();
        for seg in raw.replace('\\', "/").split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    stack.pop();
                }
                other => stack.push(other.to_string()),
            }
        }
        if stack.is_empty() {
            "/".to_string()
        } else {
            format!("/{}", stack.join("/"))
        }
    }

    /// Parses a `ftp://...` or `sftp://...` [`Path`].
    #[must_use]
    pub fn parse(path: &Path) -> Option<Self> {
        Self::parse_str(&normalize_display_path(path))
    }

    /// Parses a raw string URI such as `"sftp://alice@host:2222/var/www"` or `"ftp://host/pub"`.
    #[must_use]
    pub fn parse_str(raw: &str) -> Option<Self> {
        let trimmed = raw.trim().replace('\\', "/");
        let (scheme, rest) = trimmed.split_once("://")?;
        let protocol = RemoteProtocol::from_scheme(scheme)?;
        let rest = rest.trim_start_matches('/');
        if rest.is_empty() {
            return None;
        }
        let (authority, path_part) = match rest.split_once('/') {
            Some((auth, path_tail)) => (auth, path_tail),
            None => (rest, ""),
        };
        if authority.is_empty() {
            return None;
        }

        let (username, host_port) = match authority.rsplit_once('@') {
            Some((u, hp)) => (Some(u.to_string()), hp),
            None => (None, authority),
        };
        if host_port.is_empty() {
            return None;
        }

        let (host, port) = if let Some(bracket_rest) = host_port.strip_prefix('[') {
            let (ipv6, tail) = bracket_rest.split_once(']')?;
            let port = if let Some(port_str) = tail.strip_prefix(':') {
                if port_str.is_empty() {
                    None
                } else {
                    Some(port_str.parse::<u16>().ok()?)
                }
            } else if tail.is_empty() {
                None
            } else {
                return None;
            };
            (ipv6.to_string(), port)
        } else if let Some((h, port_str)) = host_port.rsplit_once(':') {
            let port = if port_str.is_empty() {
                None
            } else {
                Some(port_str.parse::<u16>().ok()?)
            };
            (h.to_string(), port)
        } else {
            (host_port.to_string(), None)
        };

        Self::new(protocol, username, host, port, path_part)
    }

    /// Formats the canonical remote URI, omitting the port when it equals `protocol.default_port()`.
    #[must_use]
    pub fn to_uri_string(&self) -> String {
        let host_fmt = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        let auth = match &self.username {
            Some(user) if !user.is_empty() => format!("{user}@{host_fmt}"),
            _ => host_fmt,
        };
        let port_suffix = if self.port == self.protocol.default_port() {
            String::new()
        } else {
            format!(":{}", self.port)
        };
        format!(
            "{}://{auth}{port_suffix}{}",
            self.protocol.scheme(),
            self.remote_path
        )
    }

    /// Converts the canonical remote URI into a [`PathBuf`] for tabs, history, and breadcrumbs.
    #[must_use]
    pub fn to_path_buf(&self) -> PathBuf {
        PathBuf::from(self.to_uri_string())
    }

    /// Stable session credential lookup key (`protocol://user@host:port`).
    #[must_use]
    pub fn connection_key(&self) -> String {
        format!(
            "{}://{}@{}:{}",
            self.protocol.scheme(),
            self.username.as_deref().unwrap_or("").to_ascii_lowercase(),
            self.host.to_ascii_lowercase(),
            self.port
        )
    }

    /// Returns the parent directory URI, or `None` when already at remote root `"/"`.
    #[must_use]
    pub fn parent(&self) -> Option<PathBuf> {
        if self.remote_path == "/" {
            return None;
        }
        let parent_remote = match self.remote_path.rsplit_once('/') {
            Some(("", _)) | None => "/",
            Some((prefix, _)) => prefix,
        };
        Some(
            Self {
                protocol: self.protocol,
                username: self.username.clone(),
                host: self.host.clone(),
                port: self.port,
                remote_path: parent_remote.to_string(),
            }
            .to_path_buf(),
        )
    }

    /// Appends a child name or relative subpath onto `self.remote_path`.
    #[must_use]
    pub fn join(&self, child: &str) -> Self {
        let combined = if self.remote_path == "/" {
            format!("/{}", child.trim_start_matches(['/', '\\']))
        } else {
            format!(
                "{}/{}",
                self.remote_path,
                child.trim_start_matches(['/', '\\'])
            )
        };
        Self {
            protocol: self.protocol,
            username: self.username.clone(),
            host: self.host.clone(),
            port: self.port,
            remote_path: Self::normalize_remote_path(&combined),
        }
    }

    /// Returns the concise label for tabs and location titles.
    #[must_use]
    pub fn display_label(&self) -> String {
        if self.remote_path != "/"
            && let Some((_, leaf)) = self.remote_path.rsplit_once('/')
            && !leaf.is_empty()
        {
            return leaf.to_string();
        }
        format!("{} ({})", self.host, self.protocol.label())
    }

    /// Builds clickable breadcrumbs from the server root through `remote_path`.
    #[must_use]
    pub fn breadcrumbs(&self) -> Vec<BreadcrumbSegment> {
        let root_vpath = Self {
            protocol: self.protocol,
            username: self.username.clone(),
            host: self.host.clone(),
            port: self.port,
            remote_path: "/".to_string(),
        };
        let mut segments = vec![BreadcrumbSegment {
            label: format!("{} ({})", self.host, self.protocol.label()),
            path: root_vpath.to_path_buf(),
        }];

        let mut acc = String::new();
        for seg in self.remote_path.split('/').filter(|s| !s.is_empty()) {
            acc.push('/');
            acc.push_str(seg);
            segments.push(BreadcrumbSegment {
                label: seg.to_string(),
                path: Self {
                    protocol: self.protocol,
                    username: self.username.clone(),
                    host: self.host.clone(),
                    port: self.port,
                    remote_path: acc.clone(),
                }
                .to_path_buf(),
            });
        }
        segments
    }
}

/// A clickable segment in the breadcrumb address bar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BreadcrumbSegment {
    pub label: String,
    pub path: PathBuf,
}

/// Strips Windows extended-length prefixes (`\\?\` and `\\?\UNC\`) for clean UI display.
#[must_use]
pub fn normalize_display_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        stripped.to_string()
    } else {
        raw.into_owned()
    }
}

/// Strips `prefix` from `path` ASCII-case-insensitively, returning the remainder.
///
/// Full-path prefix checks in the UI compare two independently normalized display strings,
/// so the byte length of `prefix` can land in the middle of a multi-byte character of `path`.
/// Slicing there would panic; this helper bails out instead, which is correct because a byte
/// prefix that is not a character boundary cannot be a real prefix.
#[must_use]
pub fn strip_prefix_ignore_ascii_case<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    if path.len() <= prefix.len() {
        return None;
    }
    if !path.get(..prefix.len())?.eq_ignore_ascii_case(prefix) {
        return None;
    }
    path.get(prefix.len()..)
}

/// Converts a path into a Windows extended-length path (`\\?\...` or `\\?\UNC\...`)
/// when needed to safely handle paths longer than `MAX_PATH` (260 chars).
#[must_use]
pub fn to_extended_length_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if raw.starts_with(r"\\?\") || raw.starts_with(r"\\.\") {
        return path.to_path_buf();
    }
    // Extended-length paths are handed to Win32 verbatim, so a `/` left in place is not a
    // separator there. Normalize first, then decide between the UNC and drive forms.
    let cleaned = raw.replace('/', r"\");
    if let Some(unc) = cleaned.strip_prefix(r"\\") {
        return PathBuf::from(format!(r"\\?\UNC\{unc}"));
    }
    if cleaned.len() >= 248 && path.is_absolute() {
        return PathBuf::from(format!(r"\\?\{cleaned}"));
    }
    path.to_path_buf()
}

/// Looks up an environment variable case-insensitively.
fn lookup_env_var(name: &str) -> Option<String> {
    std::env::var(name).ok().or_else(|| {
        std::env::vars_os().find_map(|(key, value)| {
            (key.to_string_lossy().eq_ignore_ascii_case(name))
                .then(|| value.to_string_lossy().into_owned())
        })
    })
}

/// Expands Windows `%VAR%` environment variable references (case-insensitive).
/// Unknown variables are left intact and an unclosed `%` keeps the rest verbatim.
#[must_use]
pub fn expand_env_vars(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('%') {
        result.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if !after[..end].is_empty() => {
                let name = &after[..end];
                match lookup_env_var(name) {
                    Some(value) => result.push_str(&value),
                    None => {
                        result.push('%');
                        result.push_str(name);
                        result.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            // Unclosed or empty `%` pair: keep the remainder verbatim.
            _ => {
                result.push('%');
                rest = &rest[start + 1..];
                break;
            }
        }
    }
    result.push_str(rest);
    result
}

/// Splits a typed path into `(parent_directory, prefix)` for autocomplete.
/// `C:\Users\Alice\Doc` splits into `(C:\Users\Alice, "Doc")`, a trailing separator
/// such as `C:\Users\` yields an empty prefix. Returns `None` when there is no
/// usable parent directory (empty input or a bare relative name).
#[must_use]
pub fn split_autocomplete_prefix(expanded: &str) -> Option<(PathBuf, String)> {
    let trimmed = expanded.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = Path::new(trimmed);
    if trimmed.ends_with('\\') || trimmed.ends_with('/') {
        return Some((path.to_path_buf(), String::new()));
    }
    let prefix = path.file_name()?.to_string_lossy().into_owned();
    let parent = path.parent()?;
    if parent.as_os_str().is_empty() {
        return None;
    }
    Some((parent.to_path_buf(), prefix))
}

/// Builds clickable breadcrumb segments from an absolute Windows or UNC path.
#[must_use]
pub fn build_breadcrumbs(path: &Path) -> Vec<BreadcrumbSegment> {
    if let Some(rp) = RemoteVirtualPath::parse(path) {
        return rp.breadcrumbs();
    }
    if let Some(vp) = ArchiveVirtualPath::parse(path) {
        return vp.breadcrumbs();
    }
    let display = normalize_display_path(path);
    let normalized = PathBuf::from(&display);
    let mut segments = Vec::new();
    let mut acc = PathBuf::new();

    for component in normalized.components() {
        match component {
            Component::Prefix(prefix) => {
                let p = prefix.as_os_str().to_string_lossy().into_owned();
                acc.push(prefix.as_os_str());
                segments.push(BreadcrumbSegment {
                    label: p,
                    path: acc.clone(),
                });
            }
            Component::RootDir => {
                acc.push(component.as_os_str());
                if let Some(last) = segments.last_mut() {
                    last.path = acc.clone();
                } else {
                    segments.push(BreadcrumbSegment {
                        label: r"\".to_string(),
                        path: acc.clone(),
                    });
                }
            }
            Component::Normal(part) => {
                acc.push(part);
                segments.push(BreadcrumbSegment {
                    label: part.to_string_lossy().into_owned(),
                    path: acc.clone(),
                });
            }
            Component::CurDir | Component::ParentDir => {}
        }
    }

    segments
}

/// Formats a byte count into a clean Windows-friendly human-readable string.
#[must_use]
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit_idx = 0usize;
    while value >= 1024.0 && unit_idx < UNITS.len() - 1 {
        value /= 1024.0;
        unit_idx += 1;
    }
    if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit_idx])
    } else if value >= 10.0 {
        format!("{value:.1} {}", UNITS[unit_idx])
    } else {
        format!("{value:.2} {}", UNITS[unit_idx])
    }
}

/// Formats a UTC Unix timestamp (seconds) into local date/time display text.
#[must_use]
pub fn format_timestamp(unix_secs: Option<i64>) -> String {
    let Some(secs) = unix_secs else {
        return String::new();
    };
    let Some(utc): Option<DateTime<Utc>> = Utc.timestamp_opt(secs, 0).single() else {
        return String::new();
    };
    let local: DateTime<Local> = utc.with_timezone(&Local);
    local.format("%Y-%m-%d %H:%M").to_string()
}

/// Derives a concise Windows-style file type label from kind and extension.
#[must_use]
pub fn infer_type_label(kind: FileKind, extension: Option<&str>) -> String {
    match kind {
        FileKind::Directory => "File folder".to_string(),
        FileKind::Symlink => "Symbolic link".to_string(),
        FileKind::ReparsePoint => "Junction / Reparse".to_string(),
        FileKind::File | FileKind::Other => {
            match extension.map(|e| e.to_ascii_lowercase()).as_deref() {
                Some("rs") => "Rust Source".to_string(),
                Some("toml") => "TOML Config".to_string(),
                Some("json") => "JSON Document".to_string(),
                Some("md") => "Markdown".to_string(),
                Some("txt" | "log") => "Text Document".to_string(),
                Some("pdf") => "PDF Document".to_string(),
                Some("png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" | "svg") => {
                    "Image".to_string()
                }
                Some("mp4" | "mkv" | "avi" | "mov" | "webm") => "Video".to_string(),
                Some("mp3" | "wav" | "flac" | "ogg" | "m4a") => "Audio".to_string(),
                Some("zip" | "7z" | "rar" | "tar" | "gz") => "Archive".to_string(),
                Some("exe" | "msi") => "Application".to_string(),
                Some("dll" | "sys") => "System File".to_string(),
                Some("ps1" | "bat" | "cmd") => "Script".to_string(),
                Some("slint") => "Slint UI".to_string(),
                Some(ext) if !ext.is_empty() => format!("{} File", ext.to_ascii_uppercase()),
                _ => "File".to_string(),
            }
        }
    }
}

/// Helper to populate `type_label` on a `FileEntry`.
pub fn populate_type_label(entry: &mut FileEntry) {
    entry.type_label = infer_type_label(entry.kind, entry.extension.as_deref());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_strip_matches_ascii_case_insensitively() {
        assert_eq!(
            strip_prefix_ignore_ascii_case(r"c:\Users\me\docs", r"C:\users\ME"),
            Some(r"\docs")
        );
        assert_eq!(
            strip_prefix_ignore_ascii_case(r"C:\Users\me", r"C:\Users\me"),
            None
        );
        assert_eq!(
            strip_prefix_ignore_ascii_case(r"C:\Users", r"D:\Users"),
            None
        );
    }

    #[test]
    fn prefix_strip_never_slices_inside_a_code_point() {
        // `C:\Ü` is five bytes; index five falls inside the second `Ö`, which used to panic
        // when the prefix length was applied to an unrelated path.
        assert_eq!(strip_prefix_ignore_ascii_case(r"C:\ÖÖx", r"C:\Ü"), None);
        assert_eq!(
            strip_prefix_ignore_ascii_case(r"c:\Ünicode\sub", r"C:\Ü"),
            Some(r"nicode\sub")
        );
    }

    #[test]
    fn extended_length_path_handles_forward_slash_unc_and_long_paths() {
        assert_eq!(
            to_extended_length_path(Path::new("//server/share/ünïcode")),
            PathBuf::from(r"\\?\UNC\server\share\ünïcode")
        );
        assert_eq!(
            to_extended_length_path(Path::new(r"\\server\share\dir")),
            PathBuf::from(r"\\?\UNC\server\share\dir")
        );
        let long_forward_slash = PathBuf::from(format!("C:/{}", "a".repeat(260)));
        let extended = to_extended_length_path(&long_forward_slash);
        assert!(extended.to_string_lossy().starts_with(r"\\?\C:\aaaa"));
        assert!(!extended.to_string_lossy().contains('/'));
    }

    #[test]
    fn remote_virtual_path_rejects_option_like_hosts_and_users() {
        assert!(
            RemoteVirtualPath::new(RemoteProtocol::Sftp, None, "-oProxyCommand=calc", None, "/")
                .is_none()
        );
        assert!(RemoteVirtualPath::parse_str("sftp://-oProxyCommand=calc/").is_none());
        let with_bad_user = RemoteVirtualPath::new(
            RemoteProtocol::Sftp,
            Some("-x".to_string()),
            "host",
            None,
            "/",
        );
        assert!(
            with_bad_user
                .as_ref()
                .is_some_and(|v| v.username.is_none() && v.host == "host")
        );
    }

    #[test]
    fn display_path_strips_extended_prefixes() {
        assert_eq!(
            normalize_display_path(Path::new(r"\\?\C:\Users\Test")),
            r"C:\Users\Test"
        );
        assert_eq!(
            normalize_display_path(Path::new(r"\\?\UNC\server\share\docs")),
            r"\\server\share\docs"
        );
    }

    #[test]
    fn extended_length_handles_long_and_unc_paths() {
        let unc = to_extended_length_path(Path::new(r"\\fileserver\share\dir"));
        assert_eq!(unc, PathBuf::from(r"\\?\UNC\fileserver\share\dir"));

        let long_seg = "a".repeat(260);
        let long = PathBuf::from(format!(r"C:\{long_seg}"));
        let ext = to_extended_length_path(&long);
        assert!(ext.to_string_lossy().starts_with(r"\\?\"));
    }

    #[test]
    fn breadcrumbs_split_windows_path() {
        let crumbs = build_breadcrumbs(Path::new(r"C:\Users\Alice\Documents"));
        assert_eq!(crumbs.len(), 4);
        assert_eq!(crumbs[0].label, "C:");
        assert_eq!(crumbs[0].path, PathBuf::from(r"C:\"));
        assert_eq!(crumbs[3].label, "Documents");
        assert_eq!(crumbs[3].path, PathBuf::from(r"C:\Users\Alice\Documents"));
    }

    #[test]
    fn breadcrumbs_split_unc_path_without_double_slashes() {
        let crumbs = build_breadcrumbs(Path::new(r"\\server\share\docs"));
        assert_eq!(crumbs.len(), 2);
        assert_eq!(crumbs[0].label, r"\\server\share");
        assert_eq!(crumbs[0].path, PathBuf::from(r"\\server\share\"));
        assert_eq!(crumbs[1].label, "docs");
        assert_eq!(crumbs[1].path, PathBuf::from(r"\\server\share\docs"));

        // Extended UNC prefix is stripped and produces identical clean segments.
        let ext_crumbs = build_breadcrumbs(Path::new(r"\\?\UNC\server\share\docs"));
        assert_eq!(ext_crumbs, crumbs);
    }

    #[test]
    fn format_bytes_human_readable() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.50 KB");
        assert_eq!(format_bytes(10 * 1024 * 1024), "10.0 MB");
    }

    #[test]
    fn expand_env_vars_resolves_known_variable() {
        let expected = std::env::var("PATH").unwrap_or_default();
        assert_eq!(expand_env_vars("%PATH%"), expected);
        // Lookup is case-insensitive.
        assert_eq!(expand_env_vars("%pAtH%"), expected);
        assert_eq!(
            expand_env_vars(r"prefix %PATH% suffix"),
            format!("prefix {expected} suffix")
        );
    }

    #[test]
    fn expand_env_vars_keeps_unknown_and_unclosed() {
        assert_eq!(
            expand_env_vars("%NO_SUCH_VAR_ONYX_42%"),
            "%NO_SUCH_VAR_ONYX_42%"
        );
        assert_eq!(
            expand_env_vars(r"%NO_SUCH_VAR_ONYX_42%\sub"),
            r"%NO_SUCH_VAR_ONYX_42%\sub"
        );
        // Unclosed `%` keeps the remainder verbatim.
        assert_eq!(expand_env_vars(r"C:\100%\done"), r"C:\100%\done");
        assert_eq!(expand_env_vars("trailing %"), "trailing %");
        // Empty `%%` is not a variable reference.
        assert_eq!(expand_env_vars("a %% b"), "a %% b");
        assert_eq!(expand_env_vars(""), "");
        assert_eq!(expand_env_vars("no vars here"), "no vars here");
    }

    #[test]
    fn split_autocomplete_prefix_splits_parent_and_prefix() {
        let Some((parent, prefix)) = split_autocomplete_prefix(r"C:\Users\Alice\Doc") else {
            panic!("expected a parent/prefix split");
        };
        assert_eq!(parent, PathBuf::from(r"C:\Users\Alice"));
        assert_eq!(prefix, "Doc");

        let Some((parent, prefix)) = split_autocomplete_prefix(r"C:\Users\") else {
            panic!("expected a parent/prefix split");
        };
        assert_eq!(parent, PathBuf::from(r"C:\Users"));
        assert_eq!(prefix, "");

        let Some((parent, prefix)) = split_autocomplete_prefix(r"C:\") else {
            panic!("expected a parent/prefix split");
        };
        assert_eq!(parent, PathBuf::from(r"C:\"));
        assert_eq!(prefix, "");

        let Some((parent, prefix)) = split_autocomplete_prefix(r"C:/Users/Alice/Do") else {
            panic!("expected a parent/prefix split");
        };
        assert_eq!(parent, PathBuf::from(r"C:\Users\Alice"));
        assert_eq!(prefix, "Do");
    }

    #[test]
    fn split_autocomplete_prefix_rejects_unusable_input() {
        assert!(split_autocomplete_prefix("").is_none());
        assert!(split_autocomplete_prefix("   ").is_none());
        // A bare relative name has no parent directory to list.
        assert!(split_autocomplete_prefix("Doc").is_none());
    }

    #[test]
    fn archive_virtual_path_parse_parent_join_and_breadcrumbs() {
        // Windows Recycle Bin CLSID starts with `::` and must NOT parse as an archive path.
        assert!(
            ArchiveVirtualPath::parse(Path::new("::{645FF040-5081-101B-9F08-00AA002F954E}"))
                .is_none()
        );

        let root = ArchiveVirtualPath::root(PathBuf::from(r"C:\Temp\bundle.zip"));
        assert_eq!(root.to_path_buf(), PathBuf::from(r"C:\Temp\bundle.zip::"));
        assert_eq!(root.display_label(), "bundle.zip");
        assert_eq!(root.parent(), PathBuf::from(r"C:\Temp"));

        let nested = root.join(r"src\ui/");
        assert_eq!(nested.inner_path, "src/ui");
        assert_eq!(nested.display_label(), "ui");
        assert_eq!(nested.parent(), PathBuf::from(r"C:\Temp\bundle.zip::src"));

        let Some(parsed) = ArchiveVirtualPath::parse(&nested.to_path_buf()) else {
            panic!("expected parsed archive virtual path");
        };
        assert_eq!(parsed, nested);
        assert_eq!(parsed.join("app.rs").inner_path, "src/ui/app.rs");

        let crumbs = build_breadcrumbs(&nested.to_path_buf());
        let labels: Vec<&str> = crumbs.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, vec!["C:", "Temp", "bundle.zip", "src", "ui"]);
        assert_eq!(crumbs[2].path, PathBuf::from(r"C:\Temp\bundle.zip::"));
        assert_eq!(crumbs[3].path, PathBuf::from(r"C:\Temp\bundle.zip::src"));
        assert_eq!(crumbs[4].path, PathBuf::from(r"C:\Temp\bundle.zip::src/ui"));
    }

    #[test]
    fn remote_virtual_path_parses_parent_joins_and_breadcrumbs() {
        assert!(RemoteVirtualPath::parse_str("https://example.com").is_none());
        assert!(RemoteVirtualPath::parse_str("ftp://").is_none());
        assert!(RemoteVirtualPath::parse_str(r"C:\Users\me").is_none());

        let Some(root) = RemoteVirtualPath::parse_str("SFTP://deploy@prod.example.com") else {
            panic!("expected parsed SFTP URL");
        };
        assert_eq!(root.protocol, RemoteProtocol::Sftp);
        assert_eq!(root.port, 22);
        assert_eq!(root.username.as_deref(), Some("deploy"));
        assert_eq!(root.remote_path, "/");
        assert_eq!(root.to_uri_string(), "sftp://deploy@prod.example.com/");
        assert!(root.parent().is_none());

        let nested = root.join("var/www/app");
        assert_eq!(
            nested.to_uri_string(),
            "sftp://deploy@prod.example.com/var/www/app"
        );
        assert_eq!(nested.display_label(), "app");
        assert_eq!(
            nested.parent(),
            Some(PathBuf::from("sftp://deploy@prod.example.com/var/www"))
        );

        let crumbs = build_breadcrumbs(&nested.to_path_buf());
        let labels: Vec<&str> = crumbs.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, vec!["prod.example.com (SFTP)", "var", "www", "app"]);

        let Some(custom_ftp) = RemoteVirtualPath::parse_str("ftp://127.0.0.1:2121/files/sub/")
        else {
            panic!("expected parsed FTP URL with custom port");
        };
        assert_eq!(custom_ftp.port, 2121);
        assert_eq!(custom_ftp.to_uri_string(), "ftp://127.0.0.1:2121/files/sub");
        assert_eq!(custom_ftp.connection_key(), "ftp://@127.0.0.1:2121");
    }
}
