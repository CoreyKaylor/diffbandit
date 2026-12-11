//! Unified Git and Jujutsu (`jj`) repository backend for DiffBandit.
//!
//! Invokes real `git` / `jj` executables for mutations and plumbing so user
//! hooks, SSH/GPG signing, credential helpers, and filters always work.

pub mod git;
pub mod jj;
pub mod undo;

use std::path::{Path, PathBuf};

use diffbandit_diff::staging::{self, HunkStageState};
use diffbandit_diff::{text, DiffOptions, Hunk};

pub use undo::{UndoEntry, UndoStack, UndoTarget};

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
            Self::Commit(rev) => {
                let short = if rev.len() >= 12 && rev.bytes().all(|b| b.is_ascii_hexdigit()) {
                    &rev[..8]
                } else {
                    rev.as_str()
                };
                format!("commit {short}")
            }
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

/// One commit in the repository DAG / log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitInfo {
    pub hash: String,
    pub short_hash: String,
    pub parents: Vec<String>,
    pub age: String,
    pub author: String,
    pub refs: Vec<String>,
    pub is_head: bool,
    pub subject: String,
}

/// Per-file diffstat inside a [`CommitDetails`] view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitFileStat {
    pub status: char,
    pub path: String,
    pub old_path: Option<String>,
    pub added: usize,
    pub removed: usize,
    pub is_binary: bool,
}

/// Full metadata and changed-files summary for one commit (matching `diffbandit.nvim`'s `log_view.lua`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommitDetails {
    pub hash: String,
    pub short_hash: String,
    pub parents: Vec<String>,
    pub refs: Vec<String>,
    pub author: String,
    pub author_email: String,
    pub author_date: String,
    pub committer: String,
    pub committer_email: String,
    pub committer_date: String,
    pub message_lines: Vec<String>,
    pub files: Vec<CommitFileStat>,
}

/// High-level repository status summary for headers and status bars.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoSummary {
    pub branch: String,
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    pub staged_count: usize,
    pub unstaged_count: usize,
    pub untracked_count: usize,
    pub conflicted_count: usize,
    pub head_subject: Option<String>,
}

/// HEAD, index, and working-tree text snapshots for a single file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileBlobs {
    pub head: Option<String>,
    pub index: Option<String>,
    pub worktree: Option<String>,
    pub is_binary: bool,
}

/// Three-way conflict blobs for an unmerged/conflicted entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictBlobs {
    pub path: String,
    pub base: String,
    pub local: String,
    pub remote: String,
    pub worktree: String,
    pub local_label: String,
    pub remote_label: String,
    pub is_binary: bool,
}

/// Candidate `.gitignore` rule for a file path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgnorePattern {
    pub label: String,
    pub pattern: String,
}

/// One local or remote branch (or Jujutsu bookmark).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchInfo {
    pub name: String,
    pub refname: String,
    pub short_hash: String,
    pub age: String,
    pub author: String,
    pub upstream: Option<String>,
    pub track: String,
    pub ahead_upstream: usize,
    pub behind_upstream: usize,
    pub subject: String,
    pub is_current: bool,
    pub is_remote: bool,
}

/// Origin, divergence, mini-DAG fork commits, and changed-file summary for a branch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BranchDetails {
    pub name: String,
    pub is_current: bool,
    pub is_remote: bool,
    pub upstream: Option<String>,
    pub ahead_upstream: usize,
    pub behind_upstream: usize,
    pub base_ref: String,
    pub merge_base_hash: Option<String>,
    pub merge_base_short: Option<String>,
    pub merge_base_subject: String,
    pub merge_base_age: String,
    pub ahead_base: usize,
    pub behind_base: usize,
    pub is_merged: bool,
    pub divergence_commits: Vec<CommitInfo>,
    pub changed_files: Vec<CommitFileStat>,
}

/// One Git stash entry (`stash@{0}`, etc.).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StashInfo {
    pub reference: String,
    pub hash: String,
    pub short_hash: String,
    pub branch: String,
    pub age: String,
    pub message: String,
}

/// Detailed metadata & changed-files summary for a Git stash entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StashDetails {
    pub reference: String,
    pub hash: String,
    pub short_hash: String,
    pub branch: String,
    pub author: String,
    pub date: String,
    pub message: String,
    pub parent_short: String,
    pub parent_subject: String,
    pub files: Vec<CommitFileStat>,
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
        self.list_commits_opts(limit, true)
    }

    pub fn list_commits_opts(&self, limit: usize, all_branches: bool) -> Result<Vec<CommitInfo>, String> {
        match self.kind {
            VcsKind::Git => git::list_commits(&self.root, limit, all_branches),
            VcsKind::Jj => jj::list_commits(&self.root, limit),
            VcsKind::Files => Ok(Vec::new()),
        }
    }

    pub fn commit_details(&self, hash: &str) -> Result<CommitDetails, String> {
        match self.kind {
            VcsKind::Git => git::commit_details(&self.root, hash),
            VcsKind::Jj => jj::commit_details(&self.root, hash),
            VcsKind::Files => Err("commit details require a repository".to_string()),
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
        _left_lines: &[String],
        _right_lines: &[String],
        unstage: bool,
    ) -> Result<String, String> {
        let (msg, _undo) = self.stage_hunk_undoable(entry, hunk, unstage, DiffOptions::default())?;
        Ok(msg)
    }

    pub fn stage_hunk_undoable(
        &self,
        entry: &FileEntry,
        hunk: &Hunk,
        unstage: bool,
        opts: DiffOptions,
    ) -> Result<(String, UndoEntry), String> {
        match self.kind {
            VcsKind::Git => git::stage_hunk_undoable(&self.root, entry, hunk, unstage, opts),
            VcsKind::Jj => Err(
                "hunk-level jj squash coming soon (use Space in panel to squash file)".to_string(),
            ),
            VcsKind::Files => Err("staging is only available in a repository".to_string()),
        }
    }

    pub fn toggle_stage_file_undoable(
        &self,
        entry: &FileEntry,
    ) -> Result<(String, UndoEntry), String> {
        match self.kind {
            VcsKind::Git => git::toggle_stage_file_undoable(&self.root, entry),
            VcsKind::Jj => Err("undoable jj squash coming in Phase 2 (use jj undo)".to_string()),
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
        let (msg, _undo) =
            self.apply_left_hunk_undoable(editable_path, hunk, left_lines, right_text)?;
        Ok(msg)
    }

    /// Apply left side of `hunk` into `editable_path` and return a snapshot undo entry.
    pub fn apply_left_hunk_undoable(
        &self,
        editable_path: &Path,
        hunk: &Hunk,
        left_lines: &[String],
        right_text: &str,
    ) -> Result<(String, UndoEntry), String> {
        let before = std::fs::read(editable_path).ok();
        let (right_lines, fmt) = text::decode(right_text);
        let replacement = text::copy_range(left_lines, hunk.left.start, hunk.left.count);
        let updated =
            text::replace_range(&right_lines, hunk.right.start, hunk.right.count, &replacement);
        let encoded = text::encode(&updated, fmt);
        let after_bytes = encoded.into_bytes();
        std::fs::write(editable_path, &after_bytes)
            .map_err(|e| format!("failed to write {}: {e}", editable_path.display()))?;

        let rel = editable_path
            .strip_prefix(&self.root)
            .unwrap_or(editable_path)
            .to_string_lossy()
            .into_owned();
        let msg = format!("Applied left hunk #{} to {rel}", hunk.index);
        Ok((
            msg.clone(),
            UndoEntry {
                description: msg,
                target: UndoTarget::WorktreeFile {
                    path: rel,
                    before,
                    after: Some(after_bytes),
                },
            },
        ))
    }

    pub fn summary(&self) -> RepoSummary {
        match self.kind {
            VcsKind::Git => git::summary(&self.root),
            VcsKind::Jj => jj::summary(&self.root),
            VcsKind::Files => RepoSummary {
                branch: "files".to_string(),
                ..Default::default()
            },
        }
    }

    pub fn head_commit_message(&self) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::head_commit_message(&self.root),
            VcsKind::Jj => jj::head_commit_message(&self.root),
            VcsKind::Files => Err("no commit history outside a repository".to_string()),
        }
    }

    pub fn read_file_blobs(&self, entry: &FileEntry) -> FileBlobs {
        match self.kind {
            VcsKind::Git => git::read_file_blobs(&self.root, entry),
            VcsKind::Jj => jj::read_file_blobs(&self.root, entry),
            VcsKind::Files => FileBlobs::default(),
        }
    }

    /// Compute per-hunk staging state for `hunks` (from a `WorkingTree` diff).
    pub fn staged_hunk_states(
        &self,
        entry: &FileEntry,
        hunks: &[Hunk],
        opts: DiffOptions,
    ) -> Vec<HunkStageState> {
        if self.kind != VcsKind::Git || hunks.is_empty() {
            return vec![HunkStageState::Unstaged; hunks.len()];
        }
        if entry.stage == StageState::Staged {
            return vec![HunkStageState::Staged; hunks.len()];
        }
        if matches!(
            entry.stage,
            StageState::Unstaged | StageState::Untracked | StageState::ReadOnly
        ) {
            return vec![HunkStageState::Unstaged; hunks.len()];
        }
        let blobs = self.read_file_blobs(entry);
        if blobs.is_binary {
            return vec![HunkStageState::Unstaged; hunks.len()];
        }
        staging::staged_hunk_states(
            blobs.head.as_deref().unwrap_or(""),
            blobs.index.as_deref().unwrap_or(""),
            blobs.worktree.as_deref().unwrap_or(""),
            hunks,
            opts,
        )
    }

    pub fn discard_file(&self, entry: &FileEntry) -> Result<(String, UndoEntry), String> {
        match self.kind {
            VcsKind::Git => git::discard_file(&self.root, entry),
            VcsKind::Jj => jj::discard_file(&self.root, entry),
            VcsKind::Files => Err("discard is only available in a repository".to_string()),
        }
    }

    pub fn delete_untracked(&self, entry: &FileEntry) -> Result<(String, UndoEntry), String> {
        if entry.status != FileStatus::Untracked {
            return Err(format!("{} is not an untracked file", entry.path));
        }
        let full = self.root.join(&entry.path);
        let before = std::fs::read(&full)
            .map_err(|e| format!("failed to read {}: {e}", full.display()))?;
        std::fs::remove_file(&full)
            .map_err(|e| format!("failed to delete {}: {e}", full.display()))?;
        let msg = format!("Deleted untracked file {}", entry.path);
        Ok((
            msg.clone(),
            UndoEntry {
                description: msg,
                target: UndoTarget::WorktreeFile {
                    path: entry.path.clone(),
                    before: Some(before),
                    after: None,
                },
            },
        ))
    }

    /// Suggest `.gitignore` rules for `path` (exact path, extension, parent dir).
    pub fn ignore_patterns_for(path: &str) -> Vec<IgnorePattern> {
        let normalized = path.replace('\\', "/");
        if normalized.is_empty() {
            return Vec::new();
        }
        let escape = |s: &str| -> String {
            let mut out = String::with_capacity(s.len());
            for (i, ch) in s.chars().enumerate() {
                if (i == 0 && (ch == '#' || ch == '!')) || matches!(ch, '*' | '?' | '[' | ']') {
                    out.push('\\');
                }
                out.push(ch);
            }
            out
        };

        let mut patterns = vec![IgnorePattern {
            label: "Ignore exact path".to_string(),
            pattern: format!("/{}", escape(&normalized)),
        }];
        let filename = normalized.rsplit('/').next().unwrap_or(&normalized);
        if let Some((_, ext)) = filename.rsplit_once('.') {
            if !ext.is_empty() && filename.len() > ext.len() + 1 {
                patterns.push(IgnorePattern {
                    label: format!("Ignore *.{ext}"),
                    pattern: format!("*.{}", escape(ext)),
                });
            }
        }
        if let Some((dir, _)) = normalized.rsplit_once('/') {
            if !dir.is_empty() {
                patterns.push(IgnorePattern {
                    label: format!("Ignore {dir}/"),
                    pattern: format!("/{}/", escape(dir)),
                });
            }
        }
        patterns
    }

    /// Append `pattern` to `.gitignore` at repo root and return a snapshot undo entry.
    pub fn ignore_pattern(&self, pattern: &str) -> Result<(String, UndoEntry), String> {
        let trimmed = pattern.trim();
        if trimmed.is_empty() {
            return Err("ignore pattern cannot be empty".to_string());
        }
        let gitignore = self.root.join(".gitignore");
        let before = std::fs::read(&gitignore).ok();
        let mut content = before
            .as_ref()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default();
        if content.lines().any(|l| l.trim() == trimmed) {
            return Err(format!("{trimmed} is already in .gitignore"));
        }
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str(trimmed);
        content.push('\n');
        let after = content.into_bytes();
        std::fs::write(&gitignore, &after)
            .map_err(|e| format!("failed to write .gitignore: {e}"))?;
        let msg = format!("Added {trimmed} to .gitignore");
        Ok((
            msg.clone(),
            UndoEntry {
                description: msg,
                target: UndoTarget::WorktreeFile {
                    path: ".gitignore".to_string(),
                    before,
                    after: Some(after),
                },
            },
        ))
    }

    /// Safely restore a recorded [`UndoEntry`] if the target still matches its
    /// post-action snapshot.
    pub fn apply_undo(&self, entry: &UndoEntry) -> Result<String, String> {
        let restore_file = |rel: &str,
                            before: &Option<Vec<u8>>,
                            after: &Option<Vec<u8>>|
         -> Result<(), String> {
            let full = if Path::new(rel).is_absolute() {
                PathBuf::from(rel)
            } else {
                self.root.join(rel)
            };
            let current = std::fs::read(&full).ok();
            if &current != after {
                return Err(format!(
                    "cannot undo: {rel} changed on disk after the DiffBandit action"
                ));
            }
            match before {
                Some(bytes) => {
                    if let Some(parent) = full.parent() {
                        std::fs::create_dir_all(parent)
                            .map_err(|e| format!("failed to recreate dir: {e}"))?;
                    }
                    std::fs::write(&full, bytes)
                        .map_err(|e| format!("failed to restore {rel}: {e}"))
                }
                None => {
                    if full.exists() {
                        std::fs::remove_file(&full)
                            .map_err(|e| format!("failed to remove {rel}: {e}"))?;
                    }
                    Ok(())
                }
            }
        };

        let restore_index = |rel: &str,
                             before: &Option<Vec<u8>>,
                             after: &Option<Vec<u8>>,
                             before_mode: &Option<String>|
         -> Result<(), String> {
            if self.kind != VcsKind::Git {
                return Err("index undo is only supported in Git repositories".to_string());
            }
            let current = git::read_index_bytes(&self.root, rel);
            if &current != after {
                return Err(format!(
                    "cannot undo: staged index for {rel} changed after the DiffBandit action"
                ));
            }
            git::write_index_blob(&self.root, rel, before.as_deref(), before_mode.as_deref())
        };

        match &entry.target {
            UndoTarget::WorktreeFile {
                path,
                before,
                after,
            } => {
                restore_file(path, before, after)?;
            }
            UndoTarget::GitIndexBlob {
                path,
                before,
                after,
                before_mode,
            } => {
                restore_index(path, before, after, before_mode)?;
            }
            UndoTarget::GitBoth {
                path,
                index_before,
                index_after,
                index_before_mode,
                worktree_before,
                worktree_after,
            } => {
                // Verify both sides before mutating either so undo is atomic.
                let full = self.root.join(path);
                if &std::fs::read(&full).ok() != worktree_after {
                    return Err(format!(
                        "cannot undo: {path} changed on disk after the DiffBandit action"
                    ));
                }
                if &git::read_index_bytes(&self.root, path) != index_after {
                    return Err(format!(
                        "cannot undo: staged index for {path} changed after the DiffBandit action"
                    ));
                }
                restore_index(path, index_before, index_after, index_before_mode)?;
                restore_file(path, worktree_before, worktree_after)?;
            }
        }
        Ok(format!("Undid: {}", entry.description))
    }

    pub fn load_conflict(&self, entry: &FileEntry) -> Result<ConflictBlobs, String> {
        match self.kind {
            VcsKind::Git => git::load_conflict(&self.root, entry),
            VcsKind::Jj => jj::load_conflict(&self.root, entry),
            VcsKind::Files => Err("conflict loading requires a repository".to_string()),
        }
    }

    pub fn save_resolved_conflict(
        &self,
        path: &str,
        content: &str,
        stage: bool,
    ) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::save_resolved_conflict(&self.root, path, content, stage),
            VcsKind::Jj => jj::save_resolved_conflict(&self.root, path, content),
            VcsKind::Files => Err("conflict saving requires a repository".to_string()),
        }
    }

    pub fn list_branches(&self) -> Result<Vec<BranchInfo>, String> {
        match self.kind {
            VcsKind::Git => git::list_branches(&self.root),
            VcsKind::Jj => jj::list_bookmarks(&self.root),
            VcsKind::Files => Ok(Vec::new()),
        }
    }

    pub fn branch_details(&self, branch: &BranchInfo) -> Result<BranchDetails, String> {
        match self.kind {
            VcsKind::Git => git::branch_details(&self.root, branch),
            VcsKind::Jj => jj::branch_details(&self.root, branch),
            VcsKind::Files => Err("branch details require a repository".to_string()),
        }
    }

    pub fn checkout_branch(&self, name: &str, is_remote: bool) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::checkout_branch(&self.root, name, is_remote),
            VcsKind::Jj => jj::checkout_bookmark(&self.root, name),
            VcsKind::Files => Err("checkout is only available in a repository".to_string()),
        }
    }

    pub fn create_branch(&self, name: &str) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::create_branch(&self.root, name),
            VcsKind::Jj => jj::create_bookmark(&self.root, name),
            VcsKind::Files => Err("create branch is only available in a repository".to_string()),
        }
    }

    pub fn delete_branch(&self, name: &str, force: bool) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::delete_branch(&self.root, name, force),
            VcsKind::Jj => jj::delete_bookmark(&self.root, name),
            VcsKind::Files => Err("delete branch is only available in a repository".to_string()),
        }
    }

    pub fn merge_branch(&self, name: &str) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::merge_branch(&self.root, name),
            VcsKind::Jj => Err("use `jj new @ <rev>` to create a merge commit in jj".to_string()),
            VcsKind::Files => Err("merge is only available in a repository".to_string()),
        }
    }

    pub fn list_stashes(&self) -> Result<Vec<StashInfo>, String> {
        match self.kind {
            VcsKind::Git => git::list_stashes(&self.root),
            VcsKind::Jj | VcsKind::Files => Ok(Vec::new()),
        }
    }

    pub fn stash_details(&self, stash: &StashInfo) -> Result<StashDetails, String> {
        match self.kind {
            VcsKind::Git => git::stash_details(&self.root, stash),
            VcsKind::Jj | VcsKind::Files => Err("stashes are only available in Git repositories".to_string()),
        }
    }

    pub fn stash_push(&self, message: &str, include_untracked: bool) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::stash_push(&self.root, message, include_untracked),
            VcsKind::Jj => Err("jj does not need stashes — create a new change instead".to_string()),
            VcsKind::Files => Err("stash is only available in a Git repository".to_string()),
        }
    }

    pub fn stash_apply(&self, reference: &str) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::stash_apply(&self.root, reference),
            _ => Err("stash is only available in a Git repository".to_string()),
        }
    }

    pub fn stash_pop(&self, reference: &str) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::stash_pop(&self.root, reference),
            _ => Err("stash is only available in a Git repository".to_string()),
        }
    }

    pub fn stash_drop(&self, reference: &str) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::stash_drop(&self.root, reference),
            _ => Err("stash is only available in a Git repository".to_string()),
        }
    }

    pub fn fetch(&self) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::fetch(&self.root),
            VcsKind::Jj => jj::fetch(&self.root),
            VcsKind::Files => Err("fetch is only available in a repository".to_string()),
        }
    }

    pub fn pull(&self) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::pull(&self.root),
            VcsKind::Jj => jj::fetch(&self.root),
            VcsKind::Files => Err("pull is only available in a repository".to_string()),
        }
    }

    pub fn push(&self) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::push(&self.root),
            VcsKind::Jj => jj::push(&self.root),
            VcsKind::Files => Err("push is only available in a repository".to_string()),
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempRepo {
        dir: PathBuf,
        repo: Repo,
    }

    impl Drop for TempRepo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn git_cmd(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .expect("git command should spawn");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn make_temp_git_repo() -> TempRepo {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "diffbandit_vcs_test_{}_{}",
            std::process::id(),
            id
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        git_cmd(&dir, &["init", "-q", "-b", "main"]);
        git_cmd(&dir, &["config", "user.email", "test@example.com"]);
        git_cmd(&dir, &["config", "user.name", "Test User"]);
        git_cmd(&dir, &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join("app.txt"), "one\ntwo\nthree\nfour\nfive\n").unwrap();
        git_cmd(&dir, &["add", "app.txt"]);
        git_cmd(&dir, &["commit", "-q", "-m", "initial commit"]);
        let repo = Repo::discover(&dir).unwrap();
        TempRepo { dir, repo }
    }

    #[test]
    fn git_summary_blobs_hunk_staging_and_undo() {
        let tr = make_temp_git_repo();
        let file_path = tr.dir.join("app.txt");
        std::fs::write(&file_path, "ONE\ntwo\nthree\nfour\nFIVE\n").unwrap();
        std::fs::write(tr.dir.join("notes.tmp"), "scratch\n").unwrap();

        let summary = tr.repo.summary();
        assert_eq!(summary.branch, "main");
        assert_eq!(summary.unstaged_count, 1);
        assert_eq!(summary.untracked_count, 1);
        assert_eq!(summary.staged_count, 0);
        assert_eq!(summary.head_subject.as_deref(), Some("initial commit"));
        assert_eq!(tr.repo.head_commit_message().unwrap(), "initial commit");

        let entries = tr.repo.list_entries(&DiffScope::WorkingTree).unwrap();
        let app = entries.iter().find(|e| e.path == "app.txt").unwrap().clone();
        let loaded = tr.repo.load_diff(&DiffScope::WorkingTree, &app).unwrap();
        let hunks =
            diffbandit_diff::compute_hunks(&loaded.left_text, &loaded.right_text, DiffOptions::default());
        assert_eq!(hunks.len(), 2);

        // Stage only hunk #2, verify partial staged state and per-hunk states.
        let mut stack = UndoStack::new();
        let (_msg, undo_stage) = tr
            .repo
            .stage_hunk_undoable(&app, &hunks[1], false, DiffOptions::default())
            .unwrap();
        stack.push(undo_stage);

        let entries2 = tr.repo.list_entries(&DiffScope::WorkingTree).unwrap();
        let app2 = entries2.iter().find(|e| e.path == "app.txt").unwrap().clone();
        assert_eq!(app2.stage, StageState::Partial);
        let states = tr.repo.staged_hunk_states(&app2, &hunks, DiffOptions::default());
        assert_eq!(
            states,
            vec![
                diffbandit_diff::staging::HunkStageState::Unstaged,
                diffbandit_diff::staging::HunkStageState::Staged
            ]
        );

        // Undo hunk #2 staging -> returns to fully unstaged.
        let entry = stack.pop().unwrap();
        tr.repo.apply_undo(&entry).unwrap();
        let entries3 = tr.repo.list_entries(&DiffScope::WorkingTree).unwrap();
        let app3 = entries3.iter().find(|e| e.path == "app.txt").unwrap();
        assert_eq!(app3.stage, StageState::Unstaged);
    }

    #[test]
    fn git_discard_delete_ignore_and_safe_undo() {
        let tr = make_temp_git_repo();
        std::fs::write(tr.dir.join("app.txt"), "modified\n").unwrap();
        std::fs::write(tr.dir.join("temp.log"), "ephemeral\n").unwrap();

        let entries = tr.repo.list_entries(&DiffScope::WorkingTree).unwrap();
        let app = entries.iter().find(|e| e.path == "app.txt").unwrap().clone();
        let temp = entries.iter().find(|e| e.path == "temp.log").unwrap().clone();

        // Discard tracked file & undo restores modification.
        let (_, undo_discard) = tr.repo.discard_file(&app).unwrap();
        assert_eq!(
            std::fs::read_to_string(tr.dir.join("app.txt")).unwrap(),
            "one\ntwo\nthree\nfour\nfive\n"
        );
        tr.repo.apply_undo(&undo_discard).unwrap();
        assert_eq!(
            std::fs::read_to_string(tr.dir.join("app.txt")).unwrap(),
            "modified\n"
        );

        // Undo refuses to clobber external modification.
        let (_, undo_discard2) = tr.repo.discard_file(&app).unwrap();
        std::fs::write(tr.dir.join("app.txt"), "external edit\n").unwrap();
        assert!(tr.repo.apply_undo(&undo_discard2).is_err());

        // Delete untracked file & undo restores it cleanly.
        let (_, undo_del) = tr.repo.delete_untracked(&temp).unwrap();
        assert!(!tr.dir.join("temp.log").exists());
        tr.repo.apply_undo(&undo_del).unwrap();
        assert_eq!(
            std::fs::read_to_string(tr.dir.join("temp.log")).unwrap(),
            "ephemeral\n"
        );

        // Ignore pattern suggestions & .gitignore edit + undo.
        let patterns = Repo::ignore_patterns_for("src/temp.log");
        assert_eq!(patterns.len(), 3);
        let (_, undo_ign) = tr.repo.ignore_pattern("*.log").unwrap();
        assert_eq!(
            std::fs::read_to_string(tr.dir.join(".gitignore")).unwrap(),
            "*.log\n"
        );
        tr.repo.apply_undo(&undo_ign).unwrap();
        assert!(!tr.dir.join(".gitignore").exists());
    }

    #[test]
    fn git_conflict_load_resolve_and_save() {
        let tr = make_temp_git_repo();
        git_cmd(&tr.dir, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(tr.dir.join("app.txt"), "one\nfeature_two\nthree\nfour\nfive\n").unwrap();
        git_cmd(&tr.dir, &["commit", "-q", "-am", "feature change"]);

        git_cmd(&tr.dir, &["checkout", "-q", "main"]);
        std::fs::write(tr.dir.join("app.txt"), "one\nmain_two\nthree\nfour\nfive\n").unwrap();
        git_cmd(&tr.dir, &["commit", "-q", "-am", "main change"]);

        // Produce a real merge conflict.
        let merge_out = Command::new("git")
            .current_dir(&tr.dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["merge", "feature"])
            .output()
            .unwrap();
        assert!(!merge_out.status.success(), "merge should conflict");

        let summary = tr.repo.summary();
        assert_eq!(summary.conflicted_count, 1);

        let entries = tr.repo.list_entries(&DiffScope::WorkingTree).unwrap();
        let entry = entries.iter().find(|e| e.path == "app.txt").unwrap();
        assert_eq!(entry.status, FileStatus::Conflicted);

        let blobs = tr.repo.load_conflict(entry).unwrap();
        assert_eq!(blobs.base, "one\ntwo\nthree\nfour\nfive\n");
        assert_eq!(blobs.local, "one\nmain_two\nthree\nfour\nfive\n");
        assert_eq!(blobs.remote, "one\nfeature_two\nthree\nfour\nfive\n");
        assert!(blobs.remote_label.contains("MERGE_HEAD"));

        let mut doc = diffbandit_diff::merge::MergeDocument::new(
            &blobs.base,
            &blobs.local,
            &blobs.remote,
            DiffOptions::default(),
        );
        assert_eq!(doc.unresolved_count(), 1);
        assert!(doc.accept_both(0, true));
        assert!(doc.is_resolved());

        tr.repo
            .save_resolved_conflict("app.txt", &doc.result_text(), true)
            .unwrap();
        assert_eq!(tr.repo.summary().conflicted_count, 0);
        assert_eq!(
            std::fs::read_to_string(tr.dir.join("app.txt")).unwrap(),
            "one\nmain_two\nfeature_two\nthree\nfour\nfive\n"
        );
    }

    #[test]
    fn jj_conflict_marker_parser() {
        let diff3 = "keep\n<<<<<<< HEAD\nlocal_val\n||||||| base\nbase_val\n=======\nremote_val\n>>>>>>> other\ntail\n";
        let (base, local, remote) = jj::parse_conflict_markers(diff3).unwrap();
        assert_eq!(base, "keep\nbase_val\ntail\n");
        assert_eq!(local, "keep\nlocal_val\ntail\n");
        assert_eq!(remote, "keep\nremote_val\ntail\n");
    }

    #[test]
    fn git_branches_stashes_and_remote_sync() {
        let tr = make_temp_git_repo();
        let bare = std::env::temp_dir().join(format!(
            "diffbandit_vcs_bare_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&bare);
        std::fs::create_dir_all(&bare).unwrap();
        git_cmd(&bare, &["init", "-q", "--bare"]);

        git_cmd(&tr.dir, &["remote", "add", "origin", &bare.display().to_string()]);

        // Push sets upstream automatically when none is configured.
        let push_msg = tr.repo.push().unwrap();
        assert!(push_msg.contains("origin/main"));

        // Create feature branch, make commit, switch back, list branches, merge, delete!
        tr.repo.create_branch("feature/ui").unwrap();
        std::fs::write(tr.dir.join("feature.txt"), "hello\n").unwrap();
        git_cmd(&tr.dir, &["add", "feature.txt"]);
        git_cmd(&tr.dir, &["commit", "-q", "-m", "add feature"]);
        let branches = tr.repo.list_branches().unwrap();
        assert!(branches[0].is_current && branches[0].name == "feature/ui");
        assert!(branches.iter().any(|b| b.name == "main" && !b.is_remote));
        assert!(branches.iter().any(|b| b.name == "origin/main" && b.is_remote));

        tr.repo.checkout_branch("main", false).unwrap();
        tr.repo.merge_branch("feature/ui").unwrap();
        assert!(tr.dir.join("feature.txt").exists());
        tr.repo.delete_branch("feature/ui", false).unwrap();
        assert!(!tr
            .repo
            .list_branches()
            .unwrap()
            .iter()
            .any(|b| b.name == "feature/ui"));

        // Stash push (-u with untracked), list, stash_details, preview diff via Range, pop!
        std::fs::write(tr.dir.join("app.txt"), "one\nstashed line\nthree\nfour\nfive\n").unwrap();
        std::fs::write(tr.dir.join("notes.tmp"), "a\nb\n").unwrap();
        tr.repo.stash_push("wip notes", true).unwrap();
        assert_eq!(
            std::fs::read_to_string(tr.dir.join("app.txt")).unwrap(),
            "one\ntwo\nthree\nfour\nfive\n"
        );
        let stashes = tr.repo.list_stashes().unwrap();
        assert_eq!(stashes.len(), 1);
        assert_eq!(stashes[0].branch, "main");
        assert!(stashes[0].message.contains("wip notes"));
        let st_det = tr.repo.stash_details(&stashes[0]).unwrap();
        assert_eq!(st_det.branch, "main");
        assert!(st_det.files.iter().any(|f| f.path == "app.txt" && f.added == 1 && f.removed == 1));
        assert!(st_det.files.iter().any(|f| f.path == "notes.tmp" && f.status == '?' && f.added == 2));

        let stash_scope = DiffScope::Range {
            left: format!("{}^1", stashes[0].reference),
            right: stashes[0].reference.clone(),
            merge_base: false,
        };
        let stash_files = tr.repo.list_entries(&stash_scope).unwrap();
        assert_eq!(stash_files.len(), 1);
        assert_eq!(stash_files[0].path, "app.txt");
        let diff = tr.repo.load_diff(&stash_scope, &stash_files[0]).unwrap();
        assert!(diff.right_text.contains("stashed line"));

        tr.repo.stash_pop(&stashes[0].reference).unwrap();
        assert!(tr.repo.list_stashes().unwrap().is_empty());
        assert!(std::fs::read_to_string(tr.dir.join("app.txt"))
            .unwrap()
            .contains("stashed line"));

        // Fetch succeeds cleanly against bare origin.
        tr.repo.fetch().unwrap();

        let _ = std::fs::remove_dir_all(&bare);
    }

    #[test]
    fn git_branch_details_origin_and_divergence() {
        let tr = make_temp_git_repo();
        // Advance feature branch by 2 commits, and main by 1 commit after fork.
        tr.repo.create_branch("feat/graph").unwrap();
        std::fs::write(tr.dir.join("graph.rs"), "pub fn a() {}\n").unwrap();
        git_cmd(&tr.dir, &["add", "graph.rs"]);
        git_cmd(&tr.dir, &["commit", "-q", "-m", "feat: add graph"]);
        std::fs::write(tr.dir.join("graph.rs"), "pub fn a() {}\npub fn b() {}\n").unwrap();
        git_cmd(&tr.dir, &["commit", "-q", "-am", "feat: add second fn"]);

        tr.repo.checkout_branch("main", false).unwrap();
        std::fs::write(tr.dir.join("app.txt"), "one\nMAIN_CHANGE\nthree\nfour\nfive\n").unwrap();
        git_cmd(&tr.dir, &["commit", "-q", "-am", "main: advance trunk"]);

        let branches = tr.repo.list_branches().unwrap();
        let feat = branches.iter().find(|b| b.name == "feat/graph").unwrap();
        assert!(!feat.age.is_empty());
        assert_eq!(feat.author, "Test User");

        let det = tr.repo.branch_details(feat).unwrap();
        assert_eq!(det.base_ref, "main");
        assert_eq!(det.ahead_base, 2);
        assert_eq!(det.behind_base, 1);
        assert!(!det.is_merged);
        assert!(det.merge_base_short.is_some());
        assert_eq!(det.merge_base_subject, "initial commit");
        // Divergence mini-DAG has 2 feat commits + 1 main commit + 1 merge-base = 4 commits.
        assert_eq!(det.divergence_commits.len(), 4);
        assert_eq!(det.changed_files.len(), 1);
        assert_eq!(det.changed_files[0].path, "graph.rs");
        assert_eq!(det.changed_files[0].added, 2);
    }
}
