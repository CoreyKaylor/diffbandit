//! Unified Git and Jujutsu (`jj`) repository backend for DiffBandit.
//!
//! Invokes real `git` / `jj` executables for mutations and plumbing so user
//! hooks, SSH/GPG signing, credential helpers, and filters always work.

pub mod git;
pub mod jj;

use std::path::{Path, PathBuf};

use diffbandit_diff::{text, Hunk};

/// Active version-control system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VcsKind {
    Git,
    Jj,
    Files,
}

impl VcsKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Git => "Git",
            Self::Jj => "jj",
            Self::Files => "Files",
        }
    }
}

/// Which repository view / diff scope is open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffScope {
    WorkingTree,
    Staged,
    Compare {
        base: Option<String>,
        direct: bool,
    },
    Range {
        left: String,
        right: String,
        merge_base: bool,
    },
    Commit(String),
    Files {
        left: PathBuf,
        right: PathBuf,
    },
}

impl DiffScope {
    pub fn label(&self) -> String {
        match self {
            Self::WorkingTree => "working tree".to_string(),
            Self::Staged => "staged".to_string(),
            Self::Compare { base, direct } => match base {
                Some(b) if *direct => format!("compare {b}..worktree"),
                Some(b) => format!("compare {b}...worktree"),
                None => "compare merge-base".to_string(),
            },
            Self::Range {
                left,
                right,
                merge_base,
            } => {
                if *merge_base {
                    format!("{left}...{right}")
                } else {
                    format!("{left}..{right}")
                }
            }
            Self::Commit(rev) => format!("commit {rev}"),
            Self::Files { .. } => "file diff".to_string(),
        }
    }

    pub fn is_read_only(&self) -> bool {
        matches!(self, Self::Range { .. } | Self::Commit(_) | Self::Files { .. })
    }
}

/// File change status letter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileStatus {
    Modified,
    Added,
    Deleted,
    Renamed,
    Untracked,
    Conflicted,
}

impl FileStatus {
    pub const fn code(self) -> char {
        match self {
            Self::Modified => 'M',
            Self::Added => 'A',
            Self::Deleted => 'D',
            Self::Renamed => 'R',
            Self::Untracked => '?',
            Self::Conflicted => 'U',
        }
    }
}

/// Staging status of a file in working-tree mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageState {
    Unstaged,
    Staged,
    Partial,
    Untracked,
    ReadOnly,
}

impl StageState {
    pub const fn glyph(self) -> char {
        match self {
            Self::Staged => '▣',
            Self::Partial => '◧',
            Self::Unstaged | Self::Untracked => '□',
            Self::ReadOnly => '·',
        }
    }
}

/// One changed file in a review queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub path: String,
    pub old_path: Option<String>,
    pub status: FileStatus,
    pub stage: StageState,
}

/// Loaded text pair for one diff entry.
#[derive(Debug, Clone)]
pub struct LoadedDiff {
    pub left_text: String,
    pub right_text: String,
    pub left_label: String,
    pub right_label: String,
    pub editable_path: Option<PathBuf>,
    pub is_binary: bool,
}

/// One commit in the repository log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitInfo {
    pub hash: String,
    pub short_hash: String,
    pub age: String,
    pub author: String,
    pub refs: String,
    pub subject: String,
}

/// Repository handle encapsulating detected VCS kind and root directory.
#[derive(Debug, Clone)]
pub struct Repo {
    pub kind: VcsKind,
    pub root: PathBuf,
    pub branch: String,
}

impl Repo {
    /// Detect Jujutsu or Git repository starting from `start_dir`.
    pub fn discover(start_dir: &Path) -> Result<Self, String> {
        let mut dir = if start_dir.is_file() {
            start_dir.parent().unwrap_or(start_dir).to_path_buf()
        } else {
            start_dir.to_path_buf()
        };
        if let Ok(canon) = std::fs::canonicalize(&dir) {
            dir = canon;
        }

        let prefer = std::env::var("DIFFBANDIT_VCS").unwrap_or_else(|_| "auto".to_string());

        let mut cursor = dir.as_path();
        loop {
            if prefer != "git" && cursor.join(".jj").is_dir() && jj::is_available() {
                let root = cursor.to_path_buf();
                let branch = jj::current_summary(&root).unwrap_or_else(|| "@".to_string());
                return Ok(Self {
                    kind: VcsKind::Jj,
                    root,
                    branch,
                });
            }
            if prefer != "jj" && cursor.join(".git").exists() {
                let root = cursor.to_path_buf();
                let branch = git::current_branch(&root).unwrap_or_else(|| "HEAD".to_string());
                return Ok(Self {
                    kind: VcsKind::Git,
                    root,
                    branch,
                });
            }
            match cursor.parent() {
                Some(p) if p != cursor => cursor = p,
                _ => break,
            }
        }

        // Fallback: ask `git rev-parse --show-toplevel` (handles worktrees/GIT_DIR).
        if let Ok(root) = git::find_root(&dir) {
            let branch = git::current_branch(&root).unwrap_or_else(|| "HEAD".to_string());
            return Ok(Self {
                kind: VcsKind::Git,
                root,
                branch,
            });
        }

        Err(format!("not a git or jj repository: {}", dir.display()))
    }

    pub fn name(&self) -> String {
        self.root
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.root.display().to_string())
    }

    pub fn refresh_branch(&mut self) {
        self.branch = match self.kind {
            VcsKind::Git => git::current_branch(&self.root).unwrap_or_else(|| "HEAD".to_string()),
            VcsKind::Jj => jj::current_summary(&self.root).unwrap_or_else(|| "@".to_string()),
            VcsKind::Files => "files".to_string(),
        };
    }

    pub fn list_entries(&self, scope: &DiffScope) -> Result<Vec<FileEntry>, String> {
        match scope {
            DiffScope::Files { right, .. } => Ok(vec![FileEntry {
                path: right.display().to_string(),
                old_path: None,
                status: FileStatus::Modified,
                stage: StageState::ReadOnly,
            }]),
            _ => match self.kind {
                VcsKind::Git => git::list_entries(&self.root, scope),
                VcsKind::Jj => jj::list_entries(&self.root, scope),
                VcsKind::Files => Ok(Vec::new()),
            },
        }
    }

    pub fn load_diff(&self, scope: &DiffScope, entry: &FileEntry) -> Result<LoadedDiff, String> {
        match scope {
            DiffScope::Files { left, right } => load_file_pair(left, right),
            _ => match self.kind {
                VcsKind::Git => git::load_diff(&self.root, scope, entry),
                VcsKind::Jj => jj::load_diff(&self.root, scope, entry),
                VcsKind::Files => Err("no files specified".to_string()),
            },
        }
    }

    pub fn list_commits(&self, limit: usize) -> Result<Vec<CommitInfo>, String> {
        match self.kind {
            VcsKind::Git => git::list_commits(&self.root, limit),
            VcsKind::Jj => jj::list_commits(&self.root, limit),
            VcsKind::Files => Ok(Vec::new()),
        }
    }

    pub fn toggle_stage_file(&self, entry: &FileEntry) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::toggle_stage_file(&self.root, entry),
            VcsKind::Jj => jj::toggle_stage_file(&self.root, entry),
            VcsKind::Files => Err("staging is only available in a repository".to_string()),
        }
    }

    pub fn stage_hunk(
        &self,
        entry: &FileEntry,
        hunk: &Hunk,
        left_lines: &[String],
        right_lines: &[String],
        unstage: bool,
    ) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::apply_hunk_index(
                &self.root,
                entry,
                hunk,
                left_lines,
                right_lines,
                unstage,
            ),
            VcsKind::Jj => Err("hunk-level jj squash coming soon (use Space in panel to squash file)".to_string()),
            VcsKind::Files => Err("staging is only available in a repository".to_string()),
        }
    }

    /// Apply left side of `hunk` into the working-tree file (discard change).
    pub fn apply_left_hunk_to_file(
        &self,
        editable_path: &Path,
        hunk: &Hunk,
        left_lines: &[String],
        right_text: &str,
    ) -> Result<String, String> {
        let (right_lines, fmt) = text::decode(right_text);
        let replacement = text::copy_range(left_lines, hunk.left.start, hunk.left.count);
        let updated = text::replace_range(&right_lines, hunk.right.start, hunk.right.count, &replacement);
        let encoded = text::encode(&updated, fmt);
        std::fs::write(editable_path, encoded)
            .map_err(|e| format!("failed to write {}: {e}", editable_path.display()))?;
        Ok(format!("Applied left hunk #{} to {}", hunk.index, editable_path.display()))
    }

    pub fn commit(&self, message: &str, amend: bool) -> Result<String, String> {
        let trimmed = message.trim();
        if trimmed.is_empty() {
            return Err("commit message cannot be empty".to_string());
        }
        match self.kind {
            VcsKind::Git => git::commit(&self.root, trimmed, amend),
            VcsKind::Jj => jj::commit(&self.root, trimmed, amend),
            VcsKind::Files => Err("cannot commit outside a repository".to_string()),
        }
    }
}

pub fn is_binary_bytes(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(8192)];
    sample.contains(&0)
}

pub fn read_file_lossy(path: &Path) -> (String, bool) {
    match std::fs::read(path) {
        Ok(bytes) => {
            if is_binary_bytes(&bytes) {
                (format!("[binary file: {} bytes]\n", bytes.len()), true)
            } else {
                (String::from_utf8_lossy(&bytes).into_owned(), false)
            }
        }
        Err(_) => (String::new(), false),
    }
}

pub fn load_file_pair(left: &Path, right: &Path) -> Result<LoadedDiff, String> {
    let (left_text, lb) = read_file_lossy(left);
    let (right_text, rb) = read_file_lossy(right);
    Ok(LoadedDiff {
        left_text,
        right_text,
        left_label: left.display().to_string(),
        right_label: right.display().to_string(),
        editable_path: right.exists().then(|| right.to_path_buf()),
        is_binary: lb || rb,
    })
}
