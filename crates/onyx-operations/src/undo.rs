//! Bounded dual undo/redo journal and multi-step history for reversible file operations.

use chrono::{DateTime, Utc};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// Default maximum number of operations retained in each [`UndoJournal`] stack.
pub const DEFAULT_UNDO_CAPACITY: usize = 32;

fn short_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.display().to_string())
}

/// A single reversible file operation recorded in [`UndoJournal`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoAction {
    /// Reverses a rename by moving `from` (current path) back to `to` (original path).
    ReverseRename { from: PathBuf, to: PathBuf },
    /// Removes a newly created empty directory.
    RemoveCreatedDir(PathBuf),
    /// Reverses a batch move: each `(from, to)` pair moves `from` (current) back to `to` (original).
    ReverseMoves(Vec<(PathBuf, PathBuf)>),
    /// Reverses a copy or duplicate by recycling the newly created target paths.
    RecycleCreatedCopies(Vec<PathBuf>),
}

impl UndoAction {
    /// Returns a concise human-readable description of the operation represented by this entry.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::ReverseRename { from, to } => {
                format!("Rename '{}' -> '{}'", short_name(to), short_name(from))
            }
            Self::RemoveCreatedDir(path) => format!("Create folder '{}'", short_name(path)),
            Self::ReverseMoves(moves) => match moves.as_slice() {
                [] => "Move items".to_string(),
                [(dest, orig)] if dest.parent() == orig.parent() => {
                    format!("Rename '{}' -> '{}'", short_name(orig), short_name(dest))
                }
                [(dest, orig)] => {
                    format!("Move '{}' -> '{}'", short_name(orig), short_name(dest))
                }
                many => format!("Move / rename {} items", many.len()),
            },
            Self::RecycleCreatedCopies(paths) => match paths.as_slice() {
                [] => "Copy items".to_string(),
                [single] => format!("Copy '{}'", short_name(single)),
                many => format!("Copy {} items", many.len()),
            },
        }
    }
}

/// A single redoable file operation stored in [`UndoJournal`] after an undo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RedoAction {
    /// Re-applies a rename by moving `from` (current path) back to `to` (target path).
    ApplyRename { from: PathBuf, to: PathBuf },
    /// Recreates an empty directory previously removed by undo.
    RecreateDir(PathBuf),
    /// Re-applies a batch move or batch rename: each `(from, to)` moves `from` -> `to`.
    ApplyMoves(Vec<(PathBuf, PathBuf)>),
    /// Re-applies copies/duplications from `(source, target)` pairs.
    CopyFiles(Vec<(PathBuf, PathBuf)>),
}

impl RedoAction {
    /// Returns a concise human-readable description of this redoable operation.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::ApplyRename { from, to } => {
                format!("Rename '{}' -> '{}'", short_name(from), short_name(to))
            }
            Self::RecreateDir(path) => format!("Create folder '{}'", short_name(path)),
            Self::ApplyMoves(moves) => match moves.as_slice() {
                [] => "Move items".to_string(),
                [(from, to)] if from.parent() == to.parent() => {
                    format!("Rename '{}' -> '{}'", short_name(from), short_name(to))
                }
                [(from, to)] => format!("Move '{}' -> '{}'", short_name(from), short_name(to)),
                many => format!("Move / rename {} items", many.len()),
            },
            Self::CopyFiles(pairs) => match pairs.as_slice() {
                [] => "Copy items".to_string(),
                [(src, _)] => format!("Copy '{}'", short_name(src)),
                many => format!("Copy {} items", many.len()),
            },
        }
    }
}

/// Rich entry stored in the undo stack of [`UndoJournal`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoEntry {
    pub action: UndoAction,
    pub redo: Option<RedoAction>,
    pub label: String,
    pub timestamp_utc: DateTime<Utc>,
}

/// Rich entry stored in the redo stack of [`UndoJournal`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedoEntry {
    pub action: RedoAction,
    pub label: String,
    pub timestamp_utc: DateTime<Utc>,
}

/// UI-facing item in a multi-step undo/redo history snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoHistoryItem {
    pub label: String,
    pub timestamp_utc: DateTime<Utc>,
    pub redoable: bool,
}

/// Read-only snapshot of both undo and redo stacks (newest / next-to-execute first).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UndoHistorySnapshot {
    pub undo_items: Vec<UndoHistoryItem>,
    pub redo_items: Vec<UndoHistoryItem>,
}

/// Bounded LIFO dual stack of undoable and redoable operations (default capacity: 32 per stack).
#[derive(Debug, Clone)]
pub struct UndoJournal {
    entries: VecDeque<UndoEntry>,
    redo_entries: VecDeque<RedoEntry>,
    max_entries: usize,
}

impl Default for UndoJournal {
    fn default() -> Self {
        Self::new()
    }
}

impl UndoJournal {
    /// Creates an empty undo/redo journal with the default capacity (32 entries).
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_UNDO_CAPACITY)
    }

    /// Creates an empty undo/redo journal bounded to `max_entries` per stack.
    #[must_use]
    pub fn with_capacity(max_entries: usize) -> Self {
        let cap = max_entries.min(DEFAULT_UNDO_CAPACITY);
        Self {
            entries: VecDeque::with_capacity(cap),
            redo_entries: VecDeque::with_capacity(cap),
            max_entries,
        }
    }

    /// Pushes a new undoable action (with no explicit redo payload), clearing the redo stack.
    pub fn push(&mut self, action: UndoAction) {
        self.push_entry(action, None, None);
    }

    /// Pushes a rich undo entry onto the journal, clearing any stale redo entries.
    pub fn push_entry(
        &mut self,
        action: UndoAction,
        redo: Option<RedoAction>,
        label: Option<String>,
    ) {
        if self.max_entries == 0 {
            return;
        }
        self.redo_entries.clear();
        let entry = UndoEntry {
            label: label.unwrap_or_else(|| action.describe()),
            action,
            redo,
            timestamp_utc: Utc::now(),
        };
        while self.entries.len() >= self.max_entries {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
    }

    /// Pushes an undo entry produced by executing a redo without clearing remaining redo items.
    pub fn push_undo_from_redo(&mut self, entry: UndoEntry) {
        if self.max_entries == 0 {
            return;
        }
        while self.entries.len() >= self.max_entries {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
    }

    /// Pushes a redo entry produced by executing an undo.
    pub fn push_redo(&mut self, entry: RedoEntry) {
        if self.max_entries == 0 {
            return;
        }
        while self.redo_entries.len() >= self.max_entries {
            self.redo_entries.pop_front();
        }
        self.redo_entries.push_back(entry);
    }

    /// Pops the most recent undoable action (LIFO).
    pub fn pop(&mut self) -> Option<UndoAction> {
        self.pop_undo_entry().map(|entry| entry.action)
    }

    /// Pops the most recent rich undo entry (LIFO).
    pub fn pop_undo_entry(&mut self) -> Option<UndoEntry> {
        self.entries.pop_back()
    }

    /// Pops the most recent redo entry (LIFO).
    pub fn pop_redo_entry(&mut self) -> Option<RedoEntry> {
        self.redo_entries.pop_back()
    }

    /// Returns a reference to the most recent undoable action without popping it.
    #[must_use]
    pub fn peek(&self) -> Option<&UndoAction> {
        self.entries.back().map(|entry| &entry.action)
    }

    /// Returns `true` if at least one undo action is available.
    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.entries.is_empty()
    }

    /// Returns `true` if at least one redo action is available.
    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo_entries.is_empty()
    }

    /// Returns the number of stored undo actions.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns the number of stored redo actions.
    #[must_use]
    pub fn redo_len(&self) -> usize {
        self.redo_entries.len()
    }

    /// Returns `true` if no undo actions are stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Clears only the redo stack.
    pub fn clear_redo(&mut self) {
        self.redo_entries.clear();
    }

    /// Clears both undo and redo stacks.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.redo_entries.clear();
    }

    /// Captures a UI-ready snapshot of both stacks, newest/next-to-execute first.
    #[must_use]
    pub fn snapshot(&self) -> UndoHistorySnapshot {
        UndoHistorySnapshot {
            undo_items: self
                .entries
                .iter()
                .rev()
                .map(|entry| UndoHistoryItem {
                    label: entry.label.clone(),
                    timestamp_utc: entry.timestamp_utc,
                    redoable: entry.redo.is_some()
                        || !matches!(entry.action, UndoAction::RecycleCreatedCopies(_)),
                })
                .collect(),
            redo_items: self
                .redo_entries
                .iter()
                .rev()
                .map(|entry| UndoHistoryItem {
                    label: entry.label.clone(),
                    timestamp_utc: entry.timestamp_utc,
                    redoable: true,
                })
                .collect(),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn undo_journal_enforces_32_entry_bound_and_lifo_order() {
        let mut journal = UndoJournal::new();
        assert!(!journal.can_undo());
        assert!(!journal.can_redo());
        assert_eq!(journal.len(), 0);
        assert_eq!(journal.redo_len(), 0);

        for idx in 0..40 {
            journal.push(UndoAction::RemoveCreatedDir(PathBuf::from(format!(
                "dir_{idx}"
            ))));
        }

        assert!(journal.can_undo());
        assert_eq!(journal.len(), DEFAULT_UNDO_CAPACITY);
        assert_eq!(
            journal.pop(),
            Some(UndoAction::RemoveCreatedDir(PathBuf::from("dir_39")))
        );

        let mut last = None;
        while let Some(item) = journal.pop() {
            last = Some(item);
        }
        // Entries 0..8 were evicted; oldest retained entry was dir_8.
        assert_eq!(
            last,
            Some(UndoAction::RemoveCreatedDir(PathBuf::from("dir_8")))
        );
        assert!(!journal.can_undo());
    }

    #[test]
    fn redo_stack_is_bounded_cleared_on_fresh_push_and_preserved_on_redo() {
        let mut journal = UndoJournal::with_capacity(4);
        for idx in 0..6 {
            journal.push_redo(RedoEntry {
                action: RedoAction::RecreateDir(PathBuf::from(format!("r_{idx}"))),
                label: format!("Create folder 'r_{idx}'"),
                timestamp_utc: Utc::now(),
            });
        }
        assert!(journal.can_redo());
        assert_eq!(journal.redo_len(), 4);

        let snap = journal.snapshot();
        assert_eq!(snap.redo_items.len(), 4);
        assert_eq!(snap.redo_items[0].label, "Create folder 'r_5'");

        // Redoing an entry preserves remaining redo entries when pushing back to undo stack.
        let popped = journal.pop_redo_entry().unwrap();
        assert_eq!(popped.label, "Create folder 'r_5'");
        journal.push_undo_from_redo(UndoEntry {
            action: UndoAction::RemoveCreatedDir(PathBuf::from("r_5")),
            redo: Some(popped.action),
            label: popped.label,
            timestamp_utc: Utc::now(),
        });
        assert_eq!(journal.len(), 1);
        assert_eq!(journal.redo_len(), 3);

        // Fresh user action invalidates stale redo history.
        journal.push(UndoAction::RemoveCreatedDir(PathBuf::from("fresh")));
        assert!(!journal.can_redo());
        assert_eq!(journal.redo_len(), 0);
        assert_eq!(
            journal.snapshot().undo_items[0].label,
            "Create folder 'fresh'"
        );
    }
}
