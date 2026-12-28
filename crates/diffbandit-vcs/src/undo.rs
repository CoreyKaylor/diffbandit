//! Safe before/after snapshot undo stack for working-tree and Git index actions.
//!
//! Before restoring `before`, [`crate::Repo::apply_undo`] verifies the current
//! state still matches `after` so external edits made after a DiffBandit action
//! are never silently overwritten.

/// Target state captured before and after a single VCS mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoTarget {
    /// A single file on disk (e.g. discard hunk, discard file, delete untracked,
    /// or `.gitignore` edit). `None` represents a missing file.
    WorktreeFile {
        path: String,
        before: Option<Vec<u8>>,
        after: Option<Vec<u8>>,
    },
    /// A single Git index entry (`:0:<path>`). `None` means absent from index.
    GitIndexBlob {
        path: String,
        before: Option<Vec<u8>>,
        after: Option<Vec<u8>>,
        before_mode: Option<String>,
    },
    /// Both Git index and working-tree file mutated together.
    GitBoth {
        path: String,
        index_before: Option<Vec<u8>>,
        index_after: Option<Vec<u8>>,
        index_before_mode: Option<String>,
        worktree_before: Option<Vec<u8>>,
        worktree_after: Option<Vec<u8>>,
    },
    /// A Jujutsu operation snapshot that can be safely restored via `jj op restore`.
    JjOp {
        path: String,
        op_before: String,
        op_after: String,
    },
    /// A Mercurial in-memory commit-selection toggle.
    HgFileSelect {
        path: String,
        before: bool,
        after: bool,
    },
}

/// One undoable action recorded by DiffBandit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoEntry {
    pub description: String,
    pub target: UndoTarget,
}

impl UndoEntry {
    pub fn path(&self) -> &str {
        match &self.target {
            UndoTarget::WorktreeFile { path, .. }
            | UndoTarget::GitIndexBlob { path, .. }
            | UndoTarget::GitBoth { path, .. }
            | UndoTarget::JjOp { path, .. }
            | UndoTarget::HgFileSelect { path, .. } => path,
        }
    }
}

/// Bounded LIFO undo stack for repository actions.
#[derive(Debug, Clone)]
pub struct UndoStack {
    entries: Vec<UndoEntry>,
    capacity: usize,
}

impl Default for UndoStack {
    fn default() -> Self {
        Self::new()
    }
}

impl UndoStack {
    pub const DEFAULT_CAPACITY: usize = 64;

    pub fn new() -> Self {
        Self::with_capacity(Self::DEFAULT_CAPACITY)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Vec::new(),
            capacity: capacity.max(1),
        }
    }

    pub fn push(&mut self, entry: UndoEntry) {
        if self.entries.len() >= self.capacity {
            self.entries.remove(0);
        }
        self.entries.push(entry);
    }

    pub fn pop(&mut self) -> Option<UndoEntry> {
        self.entries.pop()
    }

    pub fn peek(&self) -> Option<&UndoEntry> {
        self.entries.last()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}
