//! Safe, non-blocking Git repository detection and working-tree status parsing.

use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Git working-tree state for a file or summary state for a folder containing changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GitFileStatus {
    Modified,
    Added,
    Deleted,
    Renamed,
    Untracked,
    Conflicted,
}

impl GitFileStatus {
    /// Single-character status indicator rendered on file rows and Grid tiles.
    #[must_use]
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Modified => "M",
            Self::Added => "A",
            Self::Deleted => "D",
            Self::Renamed => "R",
            Self::Untracked => "?",
            Self::Conflicted => "!",
        }
    }

    /// Human-readable description used for tooltips and accessibility labels.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Modified => "Modified",
            Self::Added => "Added",
            Self::Deleted => "Deleted",
            Self::Renamed => "Renamed",
            Self::Untracked => "Untracked",
            Self::Conflicted => "Conflicted",
        }
    }

    /// Merge priority when aggregating nested file changes onto a parent directory.
    const fn priority(self) -> u8 {
        match self {
            Self::Conflicted => 6,
            Self::Modified => 5,
            Self::Added => 4,
            Self::Renamed => 3,
            Self::Deleted => 2,
            Self::Untracked => 1,
        }
    }
}

/// Snapshot of Git repository state for a browsed directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitDirStatus {
    pub repo_root: PathBuf,
    pub branch: String,
    pub file_statuses: HashMap<PathBuf, GitFileStatus>,
    pub dirty_count: usize,
}

impl GitDirStatus {
    /// Looks up the status for a direct child entry path (case-insensitive on Windows).
    #[must_use]
    pub fn status_for(&self, path: &Path) -> Option<GitFileStatus> {
        let normalized = normalize_git_lookup_path(path);
        self.file_statuses.get(&normalized).copied()
    }
}

/// Normalizes a path into a canonical lookup key so Windows casing differences match reliably.
#[must_use]
pub fn normalize_git_lookup_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    let stripped = raw
        .strip_prefix(r"\\?\UNC\")
        .map(|s| format!(r"\\{s}"))
        .or_else(|| raw.strip_prefix(r"\\?\").map(ToString::to_string))
        .unwrap_or_else(|| raw.into_owned());
    let trimmed = if stripped.len() > 3 {
        stripped.trim_end_matches(['\\', '/']).to_string()
    } else {
        stripped
    };
    #[cfg(windows)]
    {
        PathBuf::from(trimmed.replace('/', "\\").to_ascii_lowercase())
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(trimmed)
    }
}

/// Walks parent directories from `dir` to locate the enclosing Git repository root.
#[must_use]
pub fn find_git_repo_root(dir: &Path) -> Option<PathBuf> {
    let mut current = Some(dir);
    while let Some(candidate) = current {
        let marker = candidate.join(".git");
        if marker.is_dir() || marker.is_file() {
            return Some(candidate.to_path_buf());
        }
        current = candidate.parent();
    }
    None
}

fn resolve_git_dir(repo_root: &Path) -> Option<PathBuf> {
    let marker = repo_root.join(".git");
    if marker.is_dir() {
        return Some(marker);
    }
    if marker.is_file() {
        let content = fs::read_to_string(&marker).ok()?;
        let rel_or_abs = content.trim().strip_prefix("gitdir:")?.trim();
        let git_dir = PathBuf::from(rel_or_abs);
        return Some(if git_dir.is_absolute() {
            git_dir
        } else {
            repo_root.join(git_dir)
        });
    }
    None
}

/// Reads the checked-out branch name (or short commit SHA when detached) from `.git/HEAD`.
#[must_use]
pub fn read_git_branch(repo_root: &Path) -> Option<String> {
    let git_dir = resolve_git_dir(repo_root)?;
    let head = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let trimmed = head.trim();
    if let Some(reference) = trimmed.strip_prefix("ref:") {
        let ref_name = reference.trim();
        let branch = ref_name.strip_prefix("refs/heads/").unwrap_or(ref_name);
        if !branch.is_empty() {
            return Some(branch.to_string());
        }
    }
    if trimmed.len() >= 7 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(trimmed[..7].to_string());
    }
    None
}

fn classify_porcelain_xy(x: u8, y: u8) -> Option<GitFileStatus> {
    match (x, y) {
        (b'?', b'?') => Some(GitFileStatus::Untracked),
        (b'U', _) | (_, b'U') | (b'A', b'A') | (b'D', b'D') => Some(GitFileStatus::Conflicted),
        (b'R', _) | (_, b'R') => Some(GitFileStatus::Renamed),
        (b'A', _) => Some(GitFileStatus::Added),
        (b'D', _) | (_, b'D') => Some(GitFileStatus::Deleted),
        (b'M', _) | (_, b'M') | (b'T', _) | (_, b'T') | (b'C', _) => Some(GitFileStatus::Modified),
        _ => None,
    }
}

fn record_status(map: &mut HashMap<PathBuf, GitFileStatus>, path: &Path, status: GitFileStatus) {
    let key = normalize_git_lookup_path(path);
    match map.get_mut(&key) {
        Some(existing) if existing.priority() >= status.priority() => {}
        Some(existing) => *existing = status,
        None => {
            map.insert(key, status);
        }
    }
}

fn join_repo_rel_path(base: &Path, rel: &str) -> PathBuf {
    let mut out = base.to_path_buf();
    for segment in rel.split(['/', '\\']) {
        if !segment.is_empty() && segment != "." {
            out.push(segment);
        }
    }
    out
}

/// Parses raw output of `git status --porcelain=v1 -z` for `repo_root`, returning
/// normalized entry statuses visible inside `dir` (propagating nested changes onto
/// immediate child folders) along with total dirty path count.
#[must_use]
pub fn parse_git_status_porcelain(
    repo_root: &Path,
    dir: &Path,
    raw: &[u8],
) -> (HashMap<PathBuf, GitFileStatus>, usize) {
    let mut map = HashMap::new();
    let mut dirty_count = 0usize;
    let norm_dir = normalize_git_lookup_path(dir);

    let tokens: Vec<&[u8]> = raw.split(|&b| b == 0).collect();
    let mut idx = 0usize;
    while idx < tokens.len() {
        let token = tokens[idx];
        idx += 1;
        if token.len() < 4 || token[2] != b' ' {
            continue;
        }
        let x = token[0];
        let y = token[1];
        if x == b'!' && y == b'!' {
            continue;
        }
        let Ok(rel_path) = std::str::from_utf8(&token[3..]) else {
            continue;
        };
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            // Porcelain v1 `-z` emits the original path as an extra NUL-separated token.
            idx += 1;
        }
        let Some(status) = classify_porcelain_xy(x, y) else {
            continue;
        };
        dirty_count += 1;

        let abs = join_repo_rel_path(repo_root, rel_path);
        let norm_abs = normalize_git_lookup_path(&abs);
        if let Ok(rel_to_dir) = norm_abs.strip_prefix(&norm_dir) {
            let mut components = rel_to_dir.components();
            if let Some(Component::Normal(first_segment)) = components.next() {
                let immediate_child = dir.join(first_segment);
                if components.next().is_none() {
                    record_status(&mut map, &immediate_child, status);
                } else {
                    // Propagate child changes up to immediate subdirectories shown in `dir`.
                    let dir_badge = match status {
                        GitFileStatus::Untracked => GitFileStatus::Untracked,
                        GitFileStatus::Conflicted => GitFileStatus::Conflicted,
                        _ => GitFileStatus::Modified,
                    };
                    record_status(&mut map, &immediate_child, dir_badge);
                }
            }
        }
    }

    (map, dirty_count)
}

/// Queries the enclosing Git repository branch and status for `dir`.
#[must_use]
pub fn query_git_dir_status(dir: &Path) -> Option<GitDirStatus> {
    let repo_root = find_git_repo_root(dir)?;
    let branch = read_git_branch(&repo_root).unwrap_or_else(|| "HEAD".to_string());

    let mut cmd = Command::new("git");
    cmd.args([
        "-C",
        &repo_root.to_string_lossy(),
        "--no-optional-locks",
        "-c",
        "core.quotepath=false",
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=normal",
    ]);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let (file_statuses, dirty_count) = match cmd.output() {
        Ok(output) if output.status.success() => {
            parse_git_status_porcelain(&repo_root, dir, &output.stdout)
        }
        _ => (HashMap::new(), 0),
    };

    Some(GitDirStatus {
        repo_root,
        branch,
        file_statuses,
        dirty_count,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn finds_repo_root_and_reads_branch_and_detached_head() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        let nested = repo.join("crates").join("app");
        let git_dir = repo.join(".git");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir_all(&git_dir).unwrap();
        fs::write(git_dir.join("HEAD"), "ref: refs/heads/feature/onyx-git\n").unwrap();

        assert_eq!(find_git_repo_root(&nested), Some(repo.clone()));
        assert_eq!(read_git_branch(&repo), Some("feature/onyx-git".to_string()));

        fs::write(
            git_dir.join("HEAD"),
            "9e0810eaabbccddeeff001122334455667788990\n",
        )
        .unwrap();
        assert_eq!(read_git_branch(&repo), Some("9e0810e".to_string()));
    }

    #[test]
    fn resolves_gitdir_pointer_file_for_worktrees() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("worktree");
        let actual_git = tmp.path().join("real-git");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&actual_git).unwrap();
        fs::write(
            repo.join(".git"),
            format!("gitdir: {}\n", actual_git.display()),
        )
        .unwrap();
        fs::write(actual_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();

        assert_eq!(find_git_repo_root(&repo), Some(repo.clone()));
        assert_eq!(read_git_branch(&repo), Some("main".to_string()));
    }

    #[test]
    fn parses_porcelain_statuses_and_propagates_subfolder_changes() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        let src_dir = repo.join("src");
        fs::create_dir_all(&src_dir).unwrap();

        let payload = b" M Cargo.toml\0?? notes.txt\0A  src/main.rs\0R  src/new.rs\0src/old.rs\0";
        let (statuses, dirty) = parse_git_status_porcelain(&repo, &repo, payload);
        assert_eq!(dirty, 4);

        let dir_status = GitDirStatus {
            repo_root: repo.clone(),
            branch: "main".to_string(),
            file_statuses: statuses,
            dirty_count: dirty,
        };
        assert_eq!(
            dir_status.status_for(&repo.join("Cargo.toml")),
            Some(GitFileStatus::Modified)
        );
        assert_eq!(
            dir_status.status_for(&repo.join("notes.txt")),
            Some(GitFileStatus::Untracked)
        );
        // Nested Added + Renamed changes under `src/` surface as Modified on `src`.
        assert_eq!(
            dir_status.status_for(&src_dir),
            Some(GitFileStatus::Modified)
        );
    }
}
