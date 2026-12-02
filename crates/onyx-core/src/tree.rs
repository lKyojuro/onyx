use crate::sort::{SortSpec, sort_entries};
use crate::types::{FileEntry, FileKind, GenerationId};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Default maximum expansion depth for the hierarchical directory tree.
pub const DEFAULT_MAX_TREE_DEPTH: usize = 16;

/// Asynchronous load state for an expandable directory node's direct children.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildLoadState {
    Unloaded,
    Loading { generation: GenerationId },
    Loaded(Vec<FileEntry>),
    Failed(String),
}

/// Result of attempting to toggle or expand a directory node in [`TreeState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeToggleAction {
    Collapsed,
    AlreadyLoaded,
    NeedsLoad {
        path: PathBuf,
        generation: GenerationId,
    },
    Ignored,
}

/// A single visible row produced by flattening [`TreeState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    pub entry: FileEntry,
    pub depth: usize,
    pub parent_path: Option<PathBuf>,
    pub is_dir: bool,
    pub is_expanded: bool,
    pub is_loading: bool,
    pub load_error: Option<String>,
}

/// Normalizes a filesystem path into a canonical lookup key for tree state maps.
///
/// Strips Windows extended-length prefixes (`\\?\UNC\` -> `\\`, `\\?\`), converts `/` to `\`,
/// removes trailing `\` except for `C:\` and `\`, and lowercases on Windows.
#[must_use]
pub fn normalize_tree_key(path: &Path) -> String {
    let replaced = path.to_string_lossy().replace('/', r"\");
    let mut normalized = if replaced
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"\\?\UNC\"))
    {
        format!(r"\\{}", &replaced[8..])
    } else if let Some(stripped) = replaced.strip_prefix(r"\\?\") {
        stripped.to_string()
    } else {
        replaced
    };

    while normalized.ends_with('\\') {
        let bytes = normalized.as_bytes();
        let is_root_slash = normalized.len() == 1;
        let is_drive_root =
            normalized.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
        if is_root_slash || is_drive_root {
            break;
        }
        normalized.pop();
    }

    #[cfg(windows)]
    {
        normalized = normalized.to_lowercase();
    }

    normalized
}

fn is_same_or_descendant_key(parent_key: &str, candidate_key: &str) -> bool {
    if parent_key.is_empty() {
        return false;
    }
    if candidate_key == parent_key {
        return true;
    }
    if parent_key.ends_with('\\') {
        candidate_key.starts_with(parent_key)
    } else {
        candidate_key
            .strip_prefix(parent_key)
            .is_some_and(|rest| rest.starts_with('\\'))
    }
}

fn is_expandable_entry(entry: &FileEntry) -> bool {
    !entry.is_symlink && entry.kind == FileKind::Directory
}

/// Pure, UI-agnostic state for an expandable hierarchical file tree rooted at a directory.
#[derive(Debug, Clone)]
pub struct TreeState {
    root: PathBuf,
    root_key: String,
    root_entries: Vec<FileEntry>,
    expanded: HashSet<String>,
    expanded_paths: HashMap<String, PathBuf>,
    children: HashMap<String, ChildLoadState>,
    max_depth: usize,
}

impl Default for TreeState {
    fn default() -> Self {
        Self::new()
    }
}

impl TreeState {
    /// Creates an empty [`TreeState`] with [`DEFAULT_MAX_TREE_DEPTH`].
    #[must_use]
    pub fn new() -> Self {
        Self::with_max_depth(DEFAULT_MAX_TREE_DEPTH)
    }

    /// Creates an empty [`TreeState`] with a custom maximum expansion depth.
    #[must_use]
    pub fn with_max_depth(max_depth: usize) -> Self {
        Self {
            root: PathBuf::new(),
            root_key: String::new(),
            root_entries: Vec::new(),
            expanded: HashSet::new(),
            expanded_paths: HashMap::new(),
            children: HashMap::new(),
            max_depth,
        }
    }

    /// Replaces the tree root and top-level entries, clearing all expanded and cached child state.
    pub fn set_root(&mut self, root: PathBuf, entries: Vec<FileEntry>) {
        self.root_key = normalize_tree_key(&root);
        self.root = root;
        self.root_entries = entries;
        self.expanded.clear();
        self.expanded_paths.clear();
        self.children.clear();
    }

    /// Updates the top-level `root_entries` and prunes expanded/cached subtrees no longer reachable
    /// from the new root entries without disturbing unaffected subtrees.
    pub fn update_root_entries(&mut self, entries: Vec<FileEntry>) {
        let mut reachable = HashSet::new();
        let mut loading_ancestors = Vec::new();
        let mut stack: Vec<String> = entries
            .iter()
            .filter(|entry| is_expandable_entry(entry))
            .map(|entry| normalize_tree_key(&entry.path))
            .collect();

        while let Some(key) = stack.pop() {
            if key.is_empty() || !reachable.insert(key.clone()) {
                continue;
            }
            match self.children.get(&key) {
                Some(ChildLoadState::Loaded(sub_entries)) => {
                    for child in sub_entries {
                        if is_expandable_entry(child) {
                            stack.push(normalize_tree_key(&child.path));
                        }
                    }
                }
                Some(ChildLoadState::Loading { .. }) => {
                    loading_ancestors.push(key);
                }
                _ => {}
            }
        }

        let is_kept = |key: &str| {
            reachable.contains(key)
                || loading_ancestors
                    .iter()
                    .any(|loading| is_same_or_descendant_key(loading, key))
        };

        self.expanded.retain(|key| is_kept(key));
        self.expanded_paths.retain(|key, _| is_kept(key));
        self.children.retain(|key, _| is_kept(key));
        self.root_entries = entries;
    }

    /// Returns the current tree root directory path.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns `true` if `path` is currently marked expanded.
    #[must_use]
    pub fn is_expanded(&self, path: &Path) -> bool {
        self.expanded.contains(&normalize_tree_key(path))
    }

    /// Returns `true` if any directory in the tree is currently expanded.
    #[must_use]
    pub fn has_expanded(&self) -> bool {
        !self.expanded.is_empty()
    }

    /// Clears all expanded and cached child state, returning all paths that were expanded or loading
    /// so callers can cancel any in-flight load tokens.
    pub fn clear_expanded(&mut self) -> Vec<PathBuf> {
        self.expanded.clear();
        self.children.clear();
        self.expanded_paths.drain().map(|(_, path)| path).collect()
    }

    /// Toggles expansion for `path` at `depth`, collapsing if currently expanded or expanding otherwise.
    pub fn toggle_expand(
        &mut self,
        path: &Path,
        depth: usize,
        next_gen: GenerationId,
    ) -> TreeToggleAction {
        if self.is_expanded(path) {
            self.collapse(path, false);
            TreeToggleAction::Collapsed
        } else {
            self.expand(path, depth, next_gen)
        }
    }

    /// Expands `path` at `depth`, returning whether children are already cached or need loading.
    ///
    /// Ignores requests when `depth >= self.max_depth` or when `path` is already loading.
    pub fn expand(
        &mut self,
        path: &Path,
        depth: usize,
        next_gen: GenerationId,
    ) -> TreeToggleAction {
        if depth >= self.max_depth {
            return TreeToggleAction::Ignored;
        }
        let key = normalize_tree_key(path);
        if key.is_empty() {
            return TreeToggleAction::Ignored;
        }

        match self.children.get(&key) {
            Some(ChildLoadState::Loaded(_)) => {
                self.expanded.insert(key.clone());
                self.expanded_paths.insert(key, path.to_path_buf());
                TreeToggleAction::AlreadyLoaded
            }
            Some(ChildLoadState::Loading { .. }) if self.expanded.contains(&key) => {
                TreeToggleAction::Ignored
            }
            Some(
                ChildLoadState::Unloaded
                | ChildLoadState::Failed(_)
                | ChildLoadState::Loading { .. },
            )
            | None => {
                self.expanded.insert(key.clone());
                self.expanded_paths.insert(key.clone(), path.to_path_buf());
                self.children.insert(
                    key,
                    ChildLoadState::Loading {
                        generation: next_gen,
                    },
                );
                TreeToggleAction::NeedsLoad {
                    path: path.to_path_buf(),
                    generation: next_gen,
                }
            }
        }
    }

    /// Collapses `path`, optionally recursively collapsing all expanded/loading descendants.
    ///
    /// When `!recursive`, removes `path` from expanded state and clears any active `Loading` state
    /// (returning `vec![path]` if a load was cancelled). When `recursive`, removes `path` and all
    /// descendant paths from expanded state, cancels any `Loading` states, and returns the affected paths.
    pub fn collapse(&mut self, path: &Path, recursive: bool) -> Vec<PathBuf> {
        let key = normalize_tree_key(path);
        if key.is_empty() {
            return Vec::new();
        }

        if !recursive {
            self.expanded.remove(&key);
            let saved_path = self.expanded_paths.remove(&key);
            return match self.children.get(&key) {
                Some(ChildLoadState::Loading { .. }) => {
                    self.children.remove(&key);
                    vec![saved_path.unwrap_or_else(|| path.to_path_buf())]
                }
                Some(ChildLoadState::Failed(_)) => {
                    self.children.remove(&key);
                    Vec::new()
                }
                _ => Vec::new(),
            };
        }

        let mut affected = Vec::new();
        let matching_expanded: Vec<String> = self
            .expanded
            .iter()
            .filter(|candidate| is_same_or_descendant_key(&key, candidate))
            .cloned()
            .collect();

        for k in matching_expanded {
            self.expanded.remove(&k);
            if let Some(saved_path) = self.expanded_paths.remove(&k) {
                affected.push(saved_path);
            } else if k == key {
                affected.push(path.to_path_buf());
            }
        }

        let matching_children: Vec<String> = self
            .children
            .keys()
            .filter(|candidate| is_same_or_descendant_key(&key, candidate))
            .cloned()
            .collect();

        for k in matching_children {
            if matches!(
                self.children.get(&k),
                Some(ChildLoadState::Loading { .. } | ChildLoadState::Failed(_))
            ) {
                if let Some(saved_path) = self.expanded_paths.remove(&k) {
                    affected.push(saved_path);
                }
                self.children.remove(&k);
            }
        }

        affected
    }

    /// Applies an async directory read result if `path` is still expanded and waiting on `generation`.
    ///
    /// Returns `false` and drops stale or cancelled results.
    pub fn apply_loaded_children(
        &mut self,
        path: &Path,
        generation: GenerationId,
        result: Result<Vec<FileEntry>, String>,
    ) -> bool {
        let key = normalize_tree_key(path);
        if !self.expanded.contains(&key) {
            return false;
        }
        let is_expected_gen = matches!(
            self.children.get(&key),
            Some(ChildLoadState::Loading { generation: pending }) if *pending == generation
        );
        if !is_expected_gen {
            return false;
        }

        let next_state = match result {
            Ok(entries) => ChildLoadState::Loaded(entries),
            Err(message) => ChildLoadState::Failed(message),
        };
        self.children.insert(key, next_state);
        true
    }

    /// Begins a refresh load for an already-expanded directory without collapsing it.
    ///
    /// Returns `Some(next_gen)` if `path` is currently expanded, or `None` otherwise.
    pub fn begin_subtree_refresh(
        &mut self,
        path: &Path,
        next_gen: GenerationId,
    ) -> Option<GenerationId> {
        let key = normalize_tree_key(path);
        if !self.expanded.contains(&key) {
            return None;
        }
        self.expanded_paths
            .entry(key.clone())
            .or_insert_with(|| path.to_path_buf());
        self.children.insert(
            key,
            ChildLoadState::Loading {
                generation: next_gen,
            },
        );
        Some(next_gen)
    }

    /// Returns all currently expanded directory paths.
    #[must_use]
    pub fn expanded_dirs(&self) -> Vec<PathBuf> {
        self.expanded_paths.values().cloned().collect()
    }

    /// Clears a pending [`ChildLoadState::Loading`] state when its async read was cancelled,
    /// collapsing the directory if no previously loaded children remain so it never shows a stale error.
    pub fn clear_loading(&mut self, path: &Path, generation: GenerationId) -> bool {
        let key = normalize_tree_key(path);
        let is_expected = matches!(
            self.children.get(&key),
            Some(ChildLoadState::Loading { generation: pending }) if *pending == generation
        );
        if !is_expected {
            return false;
        }
        self.children.remove(&key);
        self.expanded.remove(&key);
        self.expanded_paths.remove(&key);
        true
    }

    /// Finds the deepest expanded directory strictly inside `self.root` (excluding `self.root`)
    /// that equals or contains `changed_path`.
    #[must_use]
    pub fn find_affected_expanded_dir(&self, changed_path: &Path) -> Option<PathBuf> {
        if self.root_key.is_empty() {
            return None;
        }
        let changed_key = normalize_tree_key(changed_path);
        if changed_key.is_empty() {
            return None;
        }

        let mut best_key: Option<&str> = None;
        for candidate in &self.expanded {
            if candidate == &self.root_key {
                continue;
            }
            if !is_same_or_descendant_key(&self.root_key, candidate) {
                continue;
            }
            if is_same_or_descendant_key(candidate, &changed_key)
                && best_key.is_none_or(|current| candidate.len() > current.len())
            {
                best_key = Some(candidate.as_str());
            }
        }

        best_key.and_then(|key| self.expanded_paths.get(key).cloned())
    }

    /// Removes cached `Loaded` children for `changed_path` and its expanded parent (if strictly under root).
    pub fn invalidate_subtree(&mut self, changed_path: &Path) {
        let key = normalize_tree_key(changed_path);
        if matches!(self.children.get(&key), Some(ChildLoadState::Loaded(_))) {
            self.children.remove(&key);
        }
        if let Some(parent) = changed_path.parent() {
            let parent_key = normalize_tree_key(parent);
            if parent_key != self.root_key
                && self.expanded.contains(&parent_key)
                && matches!(
                    self.children.get(&parent_key),
                    Some(ChildLoadState::Loaded(_))
                )
            {
                self.children.remove(&parent_key);
            }
        }
    }

    /// Flattens the visible tree into pre-order DFS rows sorted per directory level by `sort`.
    ///
    /// Applies cached `folder_sizes` to directories at every level before sorting, refuses to
    /// expand symlinks/reparse points, enforces `self.max_depth`, and guards against ancestor cycles.
    #[must_use]
    pub fn flatten(&self, sort: SortSpec, folder_sizes: &HashMap<PathBuf, u64>) -> Vec<TreeRow> {
        struct DfsFrame {
            entry: FileEntry,
            depth: usize,
            parent_path: Option<PathBuf>,
            ancestors: Rc<Vec<String>>,
        }

        let normalized_sizes: HashMap<String, u64> = folder_sizes
            .iter()
            .map(|(path, &size)| (normalize_tree_key(path), size))
            .collect();

        let sort_level = |entries: &mut Vec<FileEntry>| {
            if !normalized_sizes.is_empty() {
                for entry in entries.iter_mut() {
                    if is_expandable_entry(entry) {
                        let key = normalize_tree_key(&entry.path);
                        if let Some(&size) = normalized_sizes.get(&key) {
                            entry.size = size;
                        }
                    }
                }
            }
            sort_entries(entries, sort);
        };

        let root_ancestors = if self.root_key.is_empty() {
            Rc::new(Vec::new())
        } else {
            Rc::new(vec![self.root_key.clone()])
        };

        let mut root_level = self.root_entries.clone();
        sort_level(&mut root_level);

        let mut stack: Vec<DfsFrame> = Vec::with_capacity(root_level.len());
        for entry in root_level.into_iter().rev() {
            stack.push(DfsFrame {
                entry,
                depth: 0,
                parent_path: None,
                ancestors: Rc::clone(&root_ancestors),
            });
        }

        let mut rows = Vec::with_capacity(stack.len());

        while let Some(frame) = stack.pop() {
            let is_dir = is_expandable_entry(&frame.entry);
            let key = normalize_tree_key(&frame.entry.path);
            let in_cycle = frame.ancestors.iter().any(|ancestor| ancestor == &key);
            let can_expand = is_dir && frame.depth < self.max_depth && !in_cycle;
            let is_expanded = can_expand && self.expanded.contains(&key);

            let (is_loading, load_error, loaded_children) = if is_expanded {
                match self.children.get(&key) {
                    Some(ChildLoadState::Loading { .. }) => (true, None, None),
                    Some(ChildLoadState::Failed(err)) => (false, Some(err.clone()), None),
                    Some(ChildLoadState::Loaded(children)) => (false, None, Some(children)),
                    Some(ChildLoadState::Unloaded) | None => (false, None, None),
                }
            } else {
                (false, None, None)
            };

            let entry_path = frame.entry.path.clone();
            rows.push(TreeRow {
                entry: frame.entry,
                depth: frame.depth,
                parent_path: frame.parent_path,
                is_dir,
                is_expanded,
                is_loading,
                load_error,
            });

            if let Some(children) = loaded_children {
                let mut child_level = children.clone();
                sort_level(&mut child_level);

                let mut next_ancestors_vec = (*frame.ancestors).clone();
                next_ancestors_vec.push(key);
                let next_ancestors = Rc::new(next_ancestors_vec);

                for child in child_level.into_iter().rev() {
                    stack.push(DfsFrame {
                        entry: child,
                        depth: frame.depth + 1,
                        parent_path: Some(entry_path.clone()),
                        ancestors: Rc::clone(&next_ancestors),
                    });
                }
            }
        }

        rows
    }
}

/// Returns the index of the nearest preceding row matching `rows[index].parent_path`
/// (or `depth == rows[index].depth - 1` when `parent_path` is absent).
#[must_use]
pub fn parent_row_index(rows: &[TreeRow], index: usize) -> Option<usize> {
    let row = rows.get(index)?;
    if row.depth == 0 {
        return None;
    }
    let target_depth = row.depth - 1;
    if let Some(parent_path) = &row.parent_path {
        let parent_key = normalize_tree_key(parent_path);
        (0..index).rev().find(|&i| {
            rows[i].depth == target_depth && normalize_tree_key(&rows[i].entry.path) == parent_key
        })
    } else {
        (0..index).rev().find(|&i| rows[i].depth == target_depth)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sort::{SortColumn, SortDirection};
    use crate::types::FileAttributes;

    fn make_entry(path: &str, kind: FileKind, size: u64, is_symlink: bool) -> FileEntry {
        let pb = PathBuf::from(path);
        let name = pb
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string());
        FileEntry {
            path: pb,
            name,
            extension: None,
            kind,
            size,
            modified: Some(100),
            created: Some(100),
            attributes: FileAttributes::default(),
            is_symlink,
            symlink_target: None,
            type_label: String::new(),
        }
    }

    fn make_dir(path: &str) -> FileEntry {
        make_entry(path, FileKind::Directory, 0, false)
    }

    fn make_file(path: &str, size: u64) -> FileEntry {
        make_entry(path, FileKind::File, size, false)
    }

    #[test]
    fn normalize_tree_key_handles_prefixes_slashes_and_trailing_separators() {
        assert_eq!(
            normalize_tree_key(Path::new(r"\\?\C:\Users\Alice\")),
            if cfg!(windows) {
                r"c:\users\alice"
            } else {
                r"C:\Users\Alice"
            }
        );
        assert_eq!(
            normalize_tree_key(Path::new(r"\\?\UNC\Server\Share\Docs/")),
            if cfg!(windows) {
                r"\\server\share\docs"
            } else {
                r"\\Server\Share\Docs"
            }
        );
        assert_eq!(
            normalize_tree_key(Path::new("C:/")),
            if cfg!(windows) { r"c:\" } else { r"C:\" }
        );
        assert_eq!(normalize_tree_key(Path::new(r"\")), r"\");
    }

    #[test]
    fn expand_collapse_and_recursive_collapse() {
        let mut tree = TreeState::new();
        let root = PathBuf::from(r"C:\root");
        let dir_a = PathBuf::from(r"C:\root\alpha");
        let dir_b = PathBuf::from(r"C:\root\beta");
        let dir_a_sub = PathBuf::from(r"C:\root\alpha\sub");
        let dir_a_sub_nested = PathBuf::from(r"C:\root\alpha\sub\nested");

        tree.set_root(
            root,
            vec![
                make_dir(r"C:\root\alpha"),
                make_dir(r"C:\root\beta"),
                make_file(r"C:\root\readme.txt", 10),
            ],
        );

        let g1 = GenerationId::new(1);
        assert_eq!(
            tree.toggle_expand(&dir_a, 0, g1),
            TreeToggleAction::NeedsLoad {
                path: dir_a.clone(),
                generation: g1,
            }
        );
        assert!(tree.is_expanded(&dir_a));
        assert!(tree.has_expanded());

        assert!(tree.apply_loaded_children(&dir_a, g1, Ok(vec![make_dir(r"C:\root\alpha\sub")]),));

        // Expand nested child and start loading grandchild.
        let g2 = GenerationId::new(2);
        assert_eq!(
            tree.expand(&dir_a_sub, 1, g2),
            TreeToggleAction::NeedsLoad {
                path: dir_a_sub.clone(),
                generation: g2,
            }
        );
        assert!(tree.apply_loaded_children(
            &dir_a_sub,
            g2,
            Ok(vec![make_dir(r"C:\root\alpha\sub\nested")]),
        ));
        let g3 = GenerationId::new(3);
        assert_eq!(
            tree.expand(&dir_a_sub_nested, 2, g3),
            TreeToggleAction::NeedsLoad {
                path: dir_a_sub_nested.clone(),
                generation: g3,
            }
        );

        // Non-recursive collapse of dir_a preserves loaded cache and returns empty since dir_a is Loaded.
        assert_eq!(
            tree.toggle_expand(&dir_a, 0, g3),
            TreeToggleAction::Collapsed
        );
        assert!(!tree.is_expanded(&dir_a));
        assert!(tree.is_expanded(&dir_a_sub));

        // Re-expanding dir_a uses cached children.
        assert_eq!(
            tree.expand(&dir_a, 0, GenerationId::new(4)),
            TreeToggleAction::AlreadyLoaded
        );

        // Start loading dir_b, then non-recursively collapse while Loading -> returns vec![dir_b].
        let g5 = GenerationId::new(5);
        assert_eq!(
            tree.expand(&dir_b, 0, g5),
            TreeToggleAction::NeedsLoad {
                path: dir_b.clone(),
                generation: g5,
            }
        );
        let cancelled = tree.collapse(&dir_b, false);
        assert_eq!(cancelled, vec![dir_b.clone()]);
        assert!(!tree.is_expanded(&dir_b));

        // Recursive collapse of dir_a removes dir_a, dir_a_sub, and loading dir_a_sub_nested.
        let affected = tree.collapse(&dir_a, true);
        assert!(!tree.is_expanded(&dir_a));
        assert!(!tree.is_expanded(&dir_a_sub));
        assert!(!tree.is_expanded(&dir_a_sub_nested));
        assert_eq!(affected.len(), 3);
        assert!(affected.contains(&dir_a));
        assert!(affected.contains(&dir_a_sub));
        assert!(affected.contains(&dir_a_sub_nested));
    }

    #[test]
    fn stale_generation_is_rejected_and_collapsed_load_dropped() {
        let mut tree = TreeState::new();
        let dir = PathBuf::from(r"C:\root\dir");
        tree.set_root(PathBuf::from(r"C:\root"), vec![make_dir(r"C:\root\dir")]);

        let g1 = GenerationId::new(1);
        let g2 = GenerationId::new(2);
        assert_eq!(
            tree.expand(&dir, 0, g1),
            TreeToggleAction::NeedsLoad {
                path: dir.clone(),
                generation: g1,
            }
        );

        // Wrong generation is dropped.
        assert!(!tree.apply_loaded_children(
            &dir,
            g2,
            Ok(vec![make_file(r"C:\root\dir\a.txt", 1)])
        ));

        // Begin refresh bumps generation to g2; g1 is now stale.
        assert_eq!(tree.begin_subtree_refresh(&dir, g2), Some(g2));
        assert!(!tree.apply_loaded_children(
            &dir,
            g1,
            Ok(vec![make_file(r"C:\root\dir\old.txt", 1)])
        ));
        assert!(tree.apply_loaded_children(
            &dir,
            g2,
            Ok(vec![make_file(r"C:\root\dir\new.txt", 2)])
        ));

        // Collapsing while loading causes pending load to be dropped.
        let g3 = GenerationId::new(3);
        assert_eq!(tree.begin_subtree_refresh(&dir, g3), Some(g3));
        assert_eq!(tree.collapse(&dir, false), vec![dir.clone()]);
        assert!(!tree.apply_loaded_children(&dir, g3, Ok(vec![])));
    }

    #[test]
    fn flatten_iterative_dfs_sorts_with_folders_first_and_folder_sizes() {
        let mut tree = TreeState::new();
        let dir_b = PathBuf::from(r"C:\root\b_dir");
        let dir_a = PathBuf::from(r"C:\root\a_dir");

        tree.set_root(
            PathBuf::from(r"C:\root"),
            vec![
                make_file(r"C:\root\alpha.txt", 500),
                make_dir(r"C:\root\b_dir"),
                make_dir(r"C:\root\a_dir"),
            ],
        );

        let g1 = GenerationId::new(1);
        tree.expand(&dir_a, 0, g1);
        tree.apply_loaded_children(
            &dir_a,
            g1,
            Ok(vec![
                make_file(r"C:\root\a_dir\file10.txt", 20),
                make_file(r"C:\root\a_dir\file2.txt", 10),
                make_dir(r"C:\root\a_dir\sub"),
            ]),
        );

        let mut sizes = HashMap::new();
        sizes.insert(dir_a.clone(), 100);
        sizes.insert(dir_b.clone(), 900);

        // Name ascending, folders first.
        let rows = tree.flatten(SortSpec::default(), &sizes);
        let names: Vec<&str> = rows.iter().map(|r| r.entry.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "a_dir",
                "sub",
                "file2.txt",
                "file10.txt",
                "b_dir",
                "alpha.txt",
            ]
        );
        assert_eq!(rows[0].depth, 0);
        assert_eq!(rows[0].entry.size, 100);
        assert_eq!(rows[1].depth, 1);
        assert_eq!(rows[1].parent_path.as_ref(), Some(&dir_a));

        // Size descending, folders first: b_dir (900) before a_dir (100), and inside a_dir:
        // sub (dir, 0) before file10.txt (20) before file2.txt (10).
        let size_desc = SortSpec {
            column: SortColumn::Size,
            direction: SortDirection::Descending,
            folders_first: true,
        };
        let rows_desc = tree.flatten(size_desc, &sizes);
        let names_desc: Vec<&str> = rows_desc.iter().map(|r| r.entry.name.as_str()).collect();
        assert_eq!(
            names_desc,
            vec![
                "b_dir",
                "a_dir",
                "sub",
                "file10.txt",
                "file2.txt",
                "alpha.txt",
            ]
        );
    }

    #[test]
    fn max_depth_is_enforced_in_expand_and_flatten() {
        let mut tree = TreeState::with_max_depth(2);
        let d0 = PathBuf::from(r"C:\root\d0");
        let d1 = PathBuf::from(r"C:\root\d0\d1");
        let d2 = PathBuf::from(r"C:\root\d0\d1\d2");

        tree.set_root(PathBuf::from(r"C:\root"), vec![make_dir(r"C:\root\d0")]);

        let g1 = GenerationId::new(1);
        assert!(matches!(
            tree.expand(&d0, 0, g1),
            TreeToggleAction::NeedsLoad { .. }
        ));
        tree.apply_loaded_children(&d0, g1, Ok(vec![make_dir(r"C:\root\d0\d1")]));

        let g2 = GenerationId::new(2);
        assert!(matches!(
            tree.expand(&d1, 1, g2),
            TreeToggleAction::NeedsLoad { .. }
        ));
        tree.apply_loaded_children(&d1, g2, Ok(vec![make_dir(r"C:\root\d0\d1\d2")]));

        // Depth 2 hits max_depth == 2 -> Ignored.
        assert_eq!(
            tree.expand(&d2, 2, GenerationId::new(3)),
            TreeToggleAction::Ignored
        );
        assert!(!tree.is_expanded(&d2));

        let rows = tree.flatten(SortSpec::default(), &HashMap::new());
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].depth, 0);
        assert_eq!(rows[1].depth, 1);
        assert_eq!(rows[2].depth, 2);
        assert!(!rows[2].is_expanded);
    }

    #[test]
    fn flatten_guards_against_ancestor_cycles_and_never_expands_symlinks() {
        let mut tree = TreeState::new();
        let d0 = PathBuf::from(r"C:\root\loop");
        let d1 = PathBuf::from(r"C:\root\loop\child");
        let symlink_dir = make_entry(r"C:\root\sym_dir", FileKind::Directory, 0, true);
        let reparse_dir = make_entry(r"C:\root\junction", FileKind::ReparsePoint, 0, false);

        tree.set_root(
            PathBuf::from(r"C:\root"),
            vec![make_dir(r"C:\root\loop"), symlink_dir, reparse_dir],
        );

        let g1 = GenerationId::new(1);
        tree.expand(&d0, 0, g1);
        tree.apply_loaded_children(&d0, g1, Ok(vec![make_dir(r"C:\root\loop\child")]));

        // Inject synthetic cycle: d1 contains d0 again.
        let g2 = GenerationId::new(2);
        tree.expand(&d1, 1, g2);
        tree.apply_loaded_children(&d1, g2, Ok(vec![make_dir(r"C:\root\loop")]));

        let rows = tree.flatten(SortSpec::default(), &HashMap::new());
        // loop (depth 0) -> child (depth 1) -> loop (depth 2, cycle stopped!) -> junction -> sym_dir
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0].entry.name, "loop");
        assert!(rows[0].is_expanded);
        assert_eq!(rows[1].entry.name, "child");
        assert!(rows[1].is_expanded);
        assert_eq!(rows[2].entry.name, "loop");
        assert_eq!(rows[2].depth, 2);
        assert!(!rows[2].is_expanded);

        // Symlink and reparse point rows have is_dir == false and are never expandable.
        let junction_row = rows.iter().find(|r| r.entry.name == "junction");
        let sym_row = rows.iter().find(|r| r.entry.name == "sym_dir");
        assert!(junction_row.is_some_and(|r| !r.is_dir && !r.is_expanded));
        assert!(sym_row.is_some_and(|r| !r.is_dir && !r.is_expanded));
    }

    #[test]
    fn find_affected_expanded_dir_picks_deepest_and_excludes_root() {
        let mut tree = TreeState::new();
        let root = PathBuf::from(r"C:\root");
        let dir_a = PathBuf::from(r"C:\root\a");
        let dir_ab = PathBuf::from(r"C:\root\a\b");
        let dir_ab_prefix_trap = PathBuf::from(r"C:\root\a\bc");

        tree.set_root(root.clone(), vec![make_dir(r"C:\root\a")]);
        let g1 = GenerationId::new(1);
        tree.expand(&dir_a, 0, g1);
        tree.apply_loaded_children(&dir_a, g1, Ok(vec![make_dir(r"C:\root\a\b")]));
        tree.expand(&dir_ab, 1, GenerationId::new(2));

        assert_eq!(
            tree.find_affected_expanded_dir(Path::new(r"C:\root\a\b\file.txt")),
            Some(dir_ab.clone())
        );
        assert_eq!(
            tree.find_affected_expanded_dir(&dir_ab),
            Some(dir_ab.clone())
        );
        // Sibling prefix trap ("bc" vs "b") must match `a`, not `a\b`.
        assert_eq!(
            tree.find_affected_expanded_dir(&dir_ab_prefix_trap),
            Some(dir_a)
        );
        // Root and direct root children must return None.
        assert_eq!(tree.find_affected_expanded_dir(&root), None);
        assert_eq!(
            tree.find_affected_expanded_dir(Path::new(r"C:\root\other.txt")),
            None
        );
    }

    #[test]
    fn parent_row_index_and_update_root_entries_and_clear() {
        let mut tree = TreeState::new();
        let dir_a = PathBuf::from(r"C:\root\a");
        let dir_b = PathBuf::from(r"C:\root\b");
        let dir_a_sub = PathBuf::from(r"C:\root\a\sub");

        tree.set_root(
            PathBuf::from(r"C:\root"),
            vec![make_dir(r"C:\root\a"), make_dir(r"C:\root\b")],
        );

        let g1 = GenerationId::new(1);
        tree.expand(&dir_a, 0, g1);
        tree.apply_loaded_children(
            &dir_a,
            g1,
            Ok(vec![
                make_dir(r"C:\root\a\sub"),
                make_file(r"C:\root\a\file.txt", 5),
            ]),
        );
        let g2 = GenerationId::new(2);
        tree.expand(&dir_a_sub, 1, g2);
        tree.apply_loaded_children(
            &dir_a_sub,
            g2,
            Ok(vec![make_file(r"C:\root\a\sub\leaf.txt", 1)]),
        );
        tree.expand(&dir_b, 0, GenerationId::new(3));

        let rows = tree.flatten(SortSpec::default(), &HashMap::new());
        // [0]=a (d0), [1]=sub (d1), [2]=leaf.txt (d2), [3]=file.txt (d1), [4]=b (d0)
        assert_eq!(parent_row_index(&rows, 0), None);
        assert_eq!(parent_row_index(&rows, 1), Some(0));
        assert_eq!(parent_row_index(&rows, 2), Some(1));
        assert_eq!(parent_row_index(&rows, 3), Some(0));
        assert_eq!(parent_row_index(&rows, 4), None);
        assert_eq!(parent_row_index(&rows, 99), None);

        // Removing `b` via update_root_entries prunes `b` while preserving `a` and `a\sub`.
        tree.update_root_entries(vec![make_dir(r"C:\root\a")]);
        assert!(tree.is_expanded(&dir_a));
        assert!(tree.is_expanded(&dir_a_sub));
        assert!(!tree.is_expanded(&dir_b));

        // invalidate_subtree clears cached Loaded entry for expanded parent.
        tree.invalidate_subtree(Path::new(r"C:\root\a\sub\leaf.txt"));
        assert_eq!(
            tree.begin_subtree_refresh(&dir_a_sub, GenerationId::new(4)),
            Some(GenerationId::new(4))
        );

        // clear_expanded clears everything and returns expanded/loading paths.
        let cleared = tree.clear_expanded();
        assert!(!tree.has_expanded());
        assert_eq!(cleared.len(), 2);
        assert!(cleared.contains(&dir_a));
        assert!(cleared.contains(&dir_a_sub));
    }
}
