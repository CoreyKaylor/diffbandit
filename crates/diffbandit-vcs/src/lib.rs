//! Unified Git and Jujutsu (`jj`) repository backend for DiffBandit.
//!
//! Invokes real `git` / `jj` executables for mutations and plumbing so user
//! hooks, SSH/GPG signing, credential helpers, and filters always work.

pub mod git;
pub mod hg;
pub mod jj;
pub mod json;
pub mod pr;
pub mod review;
pub mod undo;

use std::path::{Path, PathBuf};

use diffbandit_diff::staging::{self, HunkStageState};
use diffbandit_diff::{text, DiffOptions, Hunk};

pub use pr::{
    PrCheckItem, PrCheckState, PrComment, PrCommit, PrDetails, PrDiffScopeMode, PrDiffSide,
    PrFileInfo, PrFileViewedState, PrFilter, PrReviewDecision, PrReviewEntry, PrReviewThread,
    PrSummary, PrTimelineComment, ReviewEvent, StagedComment, StagedReview, SubmitReviewOutcome,
};
pub use review::{
    format_single_comment, format_staged_pr_review, lang_for_path, safe_fence_for_lines,
    CodeContextLine, LocalComment, LocalReview, ReviewExportFormat,
};
pub use undo::{UndoEntry, UndoStack, UndoTarget};

/// Active version-control system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VcsKind {
    Git,
    Jj,
    Hg,
    Files,
}

impl VcsKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Git => "Git",
            Self::Jj => "jj",
            Self::Hg => "hg",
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
    Folder {
        left: PathBuf,
        right: PathBuf,
        editable: bool,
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
                fn short_ref(r: &str) -> &str {
                    if r.len() >= 12 && r.bytes().all(|b| b.is_ascii_hexdigit()) {
                        &r[..8]
                    } else {
                        r
                    }
                }
                let l = short_ref(left);
                let r = short_ref(right);
                if *merge_base {
                    format!("{l}...{r}")
                } else {
                    format!("{l}..{r}")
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
            Self::Folder { editable, .. } => {
                if *editable {
                    "folder edit".to_string()
                } else {
                    "folder diff".to_string()
                }
            }
        }
    }

    pub fn is_read_only(&self) -> bool {
        matches!(
            self,
            Self::Range { .. }
                | Self::Commit(_)
                | Self::Files { .. }
                | Self::Folder { editable: false, .. }
        )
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

impl FileEntry {
    /// Sidebar section rank matching `panel_tree`:
    /// `Merge Conflicts` (0), `Changes` (1), `Unversioned Files` (2).
    pub const fn section_order(&self) -> u8 {
        match self.status {
            FileStatus::Conflicted => 0,
            FileStatus::Untracked => 2,
            _ => 1,
        }
    }
}

/// Sort file entries by sidebar section (`Merge Conflicts`, `Changes`,
/// `Unversioned Files`) and then by path within each section.
pub fn sort_entries(entries: &mut [FileEntry]) {
    entries.sort_by(|a, b| {
        a.section_order()
            .cmp(&b.section_order())
            .then_with(|| a.path.cmp(&b.path))
    });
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
    pub left_bytes: Option<Vec<u8>>,
    pub right_bytes: Option<Vec<u8>>,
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
    /// Unique shortest-prefix length for Jujutsu Change IDs (0 in Git).
    pub change_id_prefix_len: usize,
    /// Secondary short commit ID shown alongside Change ID in Jujutsu.
    pub commit_short: Option<String>,
    pub is_conflict: bool,
    pub is_empty: bool,
    pub is_immutable: bool,
    pub is_divergent: bool,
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

/// One entry in the Jujutsu Operation Log (`jj op log`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpLogEntry {
    pub id: String,
    pub short_id: String,
    pub is_current: bool,
    pub age: String,
    pub user: String,
    pub description: String,
}

/// Full rendered summary of one Jujutsu operation (`jj op show <id>`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpLogDetails {
    pub id: String,
    pub lines: Vec<String>,
}

/// Scope of a Jujutsu rebase (`-r`, `-b`, or `-s`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JjRebaseMode {
    Revision,
    Branch,
    Source,
}

/// High-level category for a Git reflog action (`%gs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReflogActionKind {
    Rebase,
    Reset,
    Amend,
    Commit,
    Checkout,
    Merge,
    CherryPick,
    Revert,
    Pull,
    Other,
}

impl ReflogActionKind {
    pub fn pill(self) -> &'static str {
        match self {
            Self::Rebase => "[REBASE  ]",
            Self::Reset => "[RESET   ]",
            Self::Amend => "[AMEND   ]",
            Self::Commit => "[COMMIT  ]",
            Self::Checkout => "[CHECKOUT]",
            Self::Merge => "[MERGE   ]",
            Self::CherryPick => "[PICK    ]",
            Self::Revert => "[REVERT  ]",
            Self::Pull => "[PULL    ]",
            Self::Other => "[EVENT   ]",
        }
    }

    pub fn classify(action_text: &str) -> Self {
        let lower = action_text.trim().to_ascii_lowercase();
        if lower.starts_with("rebase") {
            Self::Rebase
        } else if lower.starts_with("reset") {
            Self::Reset
        } else if lower.starts_with("commit (amend)") {
            Self::Amend
        } else if lower.starts_with("commit") {
            Self::Commit
        } else if lower.starts_with("checkout") || lower.starts_with("switch") {
            Self::Checkout
        } else if lower.starts_with("merge") {
            Self::Merge
        } else if lower.starts_with("cherry-pick") {
            Self::CherryPick
        } else if lower.starts_with("revert") {
            Self::Revert
        } else if lower.starts_with("pull") {
            Self::Pull
        } else {
            Self::Other
        }
    }
}

/// One entry in the Git reflog timeline (`git reflog`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflogEntry {
    pub selector: String,
    pub hash: String,
    pub short_hash: String,
    pub action_kind: ReflogActionKind,
    pub action_text: String,
    pub age: String,
    pub author: String,
    pub date: String,
    pub subject: String,
    pub is_current: bool,
}

/// Detailed inspector payload for one Git reflog snapshot, including the live
/// delta against current `HEAD` so users see what recovery will change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReflogDetails {
    pub selector: String,
    pub hash: String,
    pub short_hash: String,
    pub action_text: String,
    pub author: String,
    pub date: String,
    pub subject: String,
    pub is_same_as_head: bool,
    pub delta_vs_head: Vec<CommitFileStat>,
    pub commit_files: Vec<CommitFileStat>,
}

/// Kind of in-progress Git sequencer or merge operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationKind {
    Rebase,
    CherryPick,
    Revert,
    Merge,
}

impl OperationKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Rebase => "REBASE",
            Self::CherryPick => "CHERRY-PICK",
            Self::Revert => "REVERT",
            Self::Merge => "MERGE",
        }
    }

    pub fn subcmd(self) -> &'static str {
        match self {
            Self::Rebase => "rebase",
            Self::CherryPick => "cherry-pick",
            Self::Revert => "revert",
            Self::Merge => "merge",
        }
    }
}

/// Active Git sequencer / merge operation for guided conflict recovery banners.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InProgressOperation {
    pub kind: OperationKind,
    pub branch: Option<String>,
    pub onto: Option<String>,
    pub step: Option<usize>,
    pub total: Option<usize>,
    pub stopped_sha: Option<String>,
    pub stopped_subject: Option<String>,
    pub conflicts: usize,
    pub can_skip: bool,
}

/// Result of a history operation that may either finish cleanly or pause on conflicts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationOutcome {
    pub message: String,
    pub conflicted: bool,
}

/// Mode for safe branch reset (`git reset --soft|--mixed|--hard`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetMode {
    Soft,
    Mixed,
    Hard,
}

impl ResetMode {
    pub fn flag(self) -> &'static str {
        match self {
            Self::Soft => "--soft",
            Self::Mixed => "--mixed",
            Self::Hard => "--hard",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Soft => "soft",
            Self::Mixed => "mixed",
            Self::Hard => "hard",
        }
    }
}

/// Action assigned to one commit in the Visual Interactive Rebase Planner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebaseAction {
    Pick,
    Reword,
    Squash,
    Fixup,
    Drop,
}

impl RebaseAction {
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Pick => "pick",
            Self::Reword => "reword",
            Self::Squash => "squash",
            Self::Fixup => "fixup",
            Self::Drop => "drop",
        }
    }

    pub fn pill(self) -> &'static str {
        match self {
            Self::Pick => "[pick  ]",
            Self::Reword => "[reword]",
            Self::Squash => "[squash]",
            Self::Fixup => "[fixup ]",
            Self::Drop => "[drop  ]",
        }
    }
}

/// One commit row inside an interactive rebase plan (oldest -> newest).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebasePlanItem {
    pub hash: String,
    pub short_hash: String,
    pub author: String,
    pub age: String,
    pub subject: String,
    pub message: String,
    pub is_merge: bool,
    pub action: RebaseAction,
    pub new_message: Option<String>,
}

/// Resulting commit entry shown in the live Before -> After preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebasePreviewEntry {
    pub short_hash: String,
    pub subject: String,
    pub reworded: bool,
    pub edited: bool,
    pub squashed: usize,
    pub fixups: usize,
}

/// Summary counts for a rebase plan.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RebasePreviewCounts {
    pub total: usize,
    pub kept: usize,
    pub reworded: usize,
    pub squashed: usize,
    pub fixups: usize,
    pub dropped: usize,
}

/// Compute the live Before -> After commit history preview for an interactive rebase plan.
pub fn compute_rebase_preview(
    plan: &[RebasePlanItem],
) -> (Vec<RebasePreviewEntry>, RebasePreviewCounts) {
    let mut entries: Vec<RebasePreviewEntry> = Vec::new();
    let mut counts = RebasePreviewCounts {
        total: plan.len(),
        ..Default::default()
    };

    for item in plan {
        match item.action {
            RebaseAction::Drop => {
                counts.dropped += 1;
            }
            RebaseAction::Squash | RebaseAction::Fixup => {
                if let Some(cur) = entries.last_mut() {
                    if item.action == RebaseAction::Squash {
                        counts.squashed += 1;
                        cur.squashed += 1;
                        if let Some(ref msg) = item.new_message {
                            let trimmed = msg.trim();
                            if !trimmed.is_empty() {
                                cur.subject = trimmed.lines().next().unwrap_or("").to_string();
                                cur.edited = true;
                            }
                        }
                    } else {
                        counts.fixups += 1;
                        cur.fixups += 1;
                    }
                }
            }
            RebaseAction::Pick | RebaseAction::Reword => {
                let edited = item
                    .new_message
                    .as_deref()
                    .map(|m| !m.trim().is_empty())
                    .unwrap_or(false);
                let subject = if edited {
                    item.new_message
                        .as_deref()
                        .unwrap_or("")
                        .trim()
                        .lines()
                        .next()
                        .unwrap_or("")
                        .to_string()
                } else {
                    item.subject.clone()
                };
                if item.action == RebaseAction::Reword {
                    counts.reworded += 1;
                }
                counts.kept += 1;
                entries.push(RebasePreviewEntry {
                    short_hash: item.short_hash.clone(),
                    subject,
                    reworded: item.action == RebaseAction::Reword,
                    edited,
                    squashed: 0,
                    fixups: 0,
                });
            }
        }
    }

    (entries, counts)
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
            if prefer != "git" && prefer != "hg" && cursor.join(".jj").is_dir() && jj::is_available()
            {
                let root = cursor.to_path_buf();
                let branch = jj::current_summary(&root).unwrap_or_else(|| "@".to_string());
                return Ok(Self {
                    kind: VcsKind::Jj,
                    root,
                    branch,
                });
            }
            if prefer != "git" && prefer != "jj" && cursor.join(".hg").is_dir() && hg::is_available()
            {
                let root = cursor.to_path_buf();
                let branch = hg::current_branch(&root).unwrap_or_else(|| "default".to_string());
                return Ok(Self {
                    kind: VcsKind::Hg,
                    root,
                    branch,
                });
            }
            if prefer != "jj" && prefer != "hg" && cursor.join(".git").exists() {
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
        if prefer != "hg" && prefer != "jj" {
            if let Ok(root) = git::find_root(&dir) {
                let branch = git::current_branch(&root).unwrap_or_else(|| "HEAD".to_string());
                return Ok(Self {
                    kind: VcsKind::Git,
                    root,
                    branch,
                });
            }
        }
        if (prefer == "hg" || prefer == "auto") && hg::is_available() {
            if let Ok(root) = hg::find_root(&dir) {
                let branch = hg::current_branch(&root).unwrap_or_else(|| "default".to_string());
                return Ok(Self {
                    kind: VcsKind::Hg,
                    root,
                    branch,
                });
            }
        }

        Err(format!("not a git, jj, or hg repository: {}", dir.display()))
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
            VcsKind::Hg => hg::current_branch(&self.root).unwrap_or_else(|| "default".to_string()),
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
            DiffScope::Folder { .. } => Ok(Vec::new()),
            _ => match self.kind {
                VcsKind::Git => git::list_entries(&self.root, scope),
                VcsKind::Jj => jj::list_entries(&self.root, scope),
                VcsKind::Hg => hg::list_entries(&self.root, scope),
                VcsKind::Files => Ok(Vec::new()),
            },
        }
    }

    pub fn load_diff(&self, scope: &DiffScope, entry: &FileEntry) -> Result<LoadedDiff, String> {
        match scope {
            DiffScope::Files { left, right } => load_file_pair(left, right),
            DiffScope::Folder { .. } => Err("folder scope handled in folder view".to_string()),
            _ => match self.kind {
                VcsKind::Git => git::load_diff(&self.root, scope, entry),
                VcsKind::Jj => jj::load_diff(&self.root, scope, entry),
                VcsKind::Hg => hg::load_diff(&self.root, scope, entry),
                VcsKind::Files => Err("no files specified".to_string()),
            },
        }
    }

    pub fn list_commits(&self, limit: usize) -> Result<Vec<CommitInfo>, String> {
        self.list_commits_opts(limit, true)
    }

    pub fn list_commits_opts(&self, limit: usize, all_branches: bool) -> Result<Vec<CommitInfo>, String> {
        self.list_commits_revset(limit, None, all_branches)
    }

    pub fn list_commits_revset(
        &self,
        limit: usize,
        revset: Option<&str>,
        all_branches: bool,
    ) -> Result<Vec<CommitInfo>, String> {
        self.list_commits_page(0, limit, revset, all_branches)
    }

    pub fn list_commits_page(
        &self,
        skip: usize,
        limit: usize,
        revset: Option<&str>,
        all_branches: bool,
    ) -> Result<Vec<CommitInfo>, String> {
        list_commits_page_for(self.kind, &self.root, skip, limit, revset, all_branches)
    }

    pub fn commit_details(&self, hash: &str) -> Result<CommitDetails, String> {
        match self.kind {
            VcsKind::Git => git::commit_details(&self.root, hash),
            VcsKind::Jj => jj::commit_details(&self.root, hash),
            VcsKind::Hg => hg::commit_details(&self.root, hash),
            VcsKind::Files => Err("commit details require a repository".to_string()),
        }
    }

    pub fn toggle_stage_file(&self, entry: &FileEntry) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::toggle_stage_file(&self.root, entry),
            VcsKind::Jj => jj::toggle_stage_file(&self.root, entry),
            VcsKind::Hg => hg::toggle_stage_file(&self.root, entry),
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
            VcsKind::Jj => jj::stage_hunk_undoable(&self.root, entry, hunk, unstage, opts),
            VcsKind::Hg => {
                Err("Mercurial does not support hunk-level staging (select files in panel)".to_string())
            }
            VcsKind::Files => Err("staging is only available in a repository".to_string()),
        }
    }

    pub fn toggle_stage_file_undoable(
        &self,
        entry: &FileEntry,
    ) -> Result<(String, UndoEntry), String> {
        match self.kind {
            VcsKind::Git => git::toggle_stage_file_undoable(&self.root, entry),
            VcsKind::Jj => jj::toggle_stage_file_undoable(&self.root, entry),
            VcsKind::Hg => hg::toggle_stage_file_undoable(&self.root, entry),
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
            VcsKind::Hg => hg::summary(&self.root),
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
            VcsKind::Hg => hg::head_commit_message(&self.root),
            VcsKind::Files => Err("no commit history outside a repository".to_string()),
        }
    }

    pub fn read_file_blobs(&self, entry: &FileEntry) -> FileBlobs {
        match self.kind {
            VcsKind::Git => git::read_file_blobs(&self.root, entry),
            VcsKind::Jj => jj::read_file_blobs(&self.root, entry),
            VcsKind::Hg => hg::read_file_blobs(&self.root, entry),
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
        if !matches!(self.kind, VcsKind::Git | VcsKind::Jj) || hunks.is_empty() {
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
            VcsKind::Hg => hg::discard_file(&self.root, entry),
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

    /// Append `pattern` to `.gitignore` (or `.hgignore` in Mercurial) at repo
    /// root and return a snapshot undo entry.
    pub fn ignore_pattern(&self, pattern: &str) -> Result<(String, UndoEntry), String> {
        if self.kind == VcsKind::Hg {
            return hg::ignore_pattern(&self.root, pattern);
        }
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
            UndoTarget::JjOp {
                op_before,
                op_after,
                ..
            } => {
                if self.kind != VcsKind::Jj {
                    return Err("jj operation undo is only supported in Jujutsu repositories".to_string());
                }
                if !op_after.is_empty() {
                    if let Some(cur) = jj::current_op_id(&self.root) {
                        if cur != *op_after {
                            return Err(
                                "cannot undo: jj operation changed after the DiffBandit action (use 4:Ops to restore)"
                                    .to_string(),
                            );
                        }
                    }
                }
                if op_before.is_empty() {
                    jj::jj_undo(&self.root)?;
                } else {
                    jj::op_restore(&self.root, op_before)?;
                }
            }
            UndoTarget::HgFileSelect {
                path,
                before,
                after,
            } => {
                if self.kind != VcsKind::Hg {
                    return Err("hg selection undo is only supported in Mercurial repositories".to_string());
                }
                if hg::is_selected(&self.root, path) != *after {
                    return Err(format!(
                        "cannot undo: selection state for {path} changed after the DiffBandit action"
                    ));
                }
                hg::set_selected(&self.root, path, *before);
            }
        }
        Ok(format!("Undid: {}", entry.description))
    }

    pub fn load_conflict(&self, entry: &FileEntry) -> Result<ConflictBlobs, String> {
        match self.kind {
            VcsKind::Git => git::load_conflict(&self.root, entry),
            VcsKind::Jj => jj::load_conflict(&self.root, entry),
            VcsKind::Hg => hg::load_conflict(&self.root, entry),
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
            VcsKind::Hg => hg::save_resolved_conflict(&self.root, path, content),
            VcsKind::Files => Err("conflict saving requires a repository".to_string()),
        }
    }

    pub fn list_branches(&self) -> Result<Vec<BranchInfo>, String> {
        match self.kind {
            VcsKind::Git => git::list_branches(&self.root),
            VcsKind::Jj => jj::list_bookmarks(&self.root),
            VcsKind::Hg => hg::list_branches(&self.root),
            VcsKind::Files => Ok(Vec::new()),
        }
    }

    pub fn branch_details(&self, branch: &BranchInfo) -> Result<BranchDetails, String> {
        match self.kind {
            VcsKind::Git => git::branch_details(&self.root, branch),
            VcsKind::Jj => jj::branch_details(&self.root, branch),
            VcsKind::Hg => hg::branch_details(&self.root, branch),
            VcsKind::Files => Err("branch details require a repository".to_string()),
        }
    }

    pub fn checkout_branch(&self, name: &str, is_remote: bool) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::checkout_branch(&self.root, name, is_remote),
            VcsKind::Jj => jj::checkout_bookmark(&self.root, name),
            VcsKind::Hg => hg::checkout_branch(&self.root, name),
            VcsKind::Files => Err("checkout is only available in a repository".to_string()),
        }
    }

    pub fn create_branch(&self, name: &str) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::create_branch(&self.root, name),
            VcsKind::Jj => jj::create_bookmark(&self.root, name),
            VcsKind::Hg => hg::create_branch(&self.root, name, None),
            VcsKind::Files => Err("create branch is only available in a repository".to_string()),
        }
    }

    pub fn delete_branch(&self, name: &str, force: bool) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::delete_branch(&self.root, name, force),
            VcsKind::Jj => jj::delete_bookmark(&self.root, name),
            VcsKind::Hg => hg::delete_branch(&self.root, name),
            VcsKind::Files => Err("delete branch is only available in a repository".to_string()),
        }
    }

    pub fn merge_branch(&self, name: &str) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::merge_branch(&self.root, name),
            VcsKind::Jj => jj::merge_bookmark(&self.root, name).map(|o| o.message),
            VcsKind::Hg => hg::merge_branch(&self.root, name),
            VcsKind::Files => Err("merge is only available in a repository".to_string()),
        }
    }

    pub fn list_stashes(&self) -> Result<Vec<StashInfo>, String> {
        match self.kind {
            VcsKind::Git => git::list_stashes(&self.root),
            VcsKind::Jj | VcsKind::Hg | VcsKind::Files => Ok(Vec::new()),
        }
    }

    pub fn stash_details(&self, stash: &StashInfo) -> Result<StashDetails, String> {
        match self.kind {
            VcsKind::Git => git::stash_details(&self.root, stash),
            VcsKind::Jj | VcsKind::Hg | VcsKind::Files => {
                Err("stashes are only available in Git repositories".to_string())
            }
        }
    }

    pub fn stash_push(&self, message: &str, include_untracked: bool) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::stash_push(&self.root, message, include_untracked),
            VcsKind::Jj => Err("jj does not need stashes — create a new change instead".to_string()),
            VcsKind::Hg | VcsKind::Files => {
                Err("stash is only available in a Git repository".to_string())
            }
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
            VcsKind::Hg => hg::fetch(&self.root),
            VcsKind::Files => Err("fetch is only available in a repository".to_string()),
        }
    }

    pub fn pull(&self) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::pull(&self.root),
            VcsKind::Jj => jj::fetch(&self.root),
            VcsKind::Hg => hg::pull(&self.root),
            VcsKind::Files => Err("pull is only available in a repository".to_string()),
        }
    }

    pub fn push(&self) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::push(&self.root),
            VcsKind::Jj => jj::push(&self.root),
            VcsKind::Hg => hg::push(&self.root),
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
            VcsKind::Hg => hg::commit(&self.root, trimmed, amend),
            VcsKind::Files => Err("cannot commit outside a repository".to_string()),
        }
    }

    pub fn in_progress_operation(&self) -> Option<InProgressOperation> {
        match self.kind {
            VcsKind::Git => git::in_progress_operation(&self.root),
            VcsKind::Jj | VcsKind::Hg | VcsKind::Files => None,
        }
    }

    pub fn operation_continue(&self) -> Result<OperationOutcome, String> {
        match self.kind {
            VcsKind::Git => git::operation_continue(&self.root),
            _ => Err("sequencer continue is only available in Git repositories".to_string()),
        }
    }

    pub fn operation_skip(&self) -> Result<OperationOutcome, String> {
        match self.kind {
            VcsKind::Git => git::operation_skip(&self.root),
            _ => Err("sequencer skip is only available in Git repositories".to_string()),
        }
    }

    pub fn operation_abort(&self) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::operation_abort(&self.root),
            _ => Err("sequencer abort is only available in Git repositories".to_string()),
        }
    }

    pub fn is_ancestor(&self, rev: &str, descendant: &str) -> bool {
        match self.kind {
            VcsKind::Git => git::is_ancestor(&self.root, rev, descendant),
            VcsKind::Jj => jj::is_ancestor(&self.root, rev, descendant),
            VcsKind::Hg => hg::is_ancestor(&self.root, rev, descendant),
            _ => false,
        }
    }

    pub fn is_worktree_dirty(&self) -> bool {
        match self.kind {
            VcsKind::Git => git::is_worktree_dirty(&self.root),
            VcsKind::Hg => hg::is_worktree_dirty(&self.root),
            _ => false,
        }
    }

    pub fn short_commit(&self, rev: &str) -> Option<String> {
        match self.kind {
            VcsKind::Git => git::short_commit(&self.root, rev),
            VcsKind::Jj => jj::short_commit(&self.root, rev),
            VcsKind::Hg => hg::short_commit(&self.root, rev),
            _ => None,
        }
    }

    pub fn cherry_pick(&self, rev: &str, no_commit: bool) -> Result<OperationOutcome, String> {
        match self.kind {
            VcsKind::Git => git::cherry_pick(&self.root, rev, no_commit),
            VcsKind::Hg => hg::cherry_pick(&self.root, rev),
            _ => Err("cherry-pick is only available in Git or Mercurial repositories".to_string()),
        }
    }

    pub fn revert_commit(&self, rev: &str, no_commit: bool) -> Result<OperationOutcome, String> {
        match self.kind {
            VcsKind::Git => git::revert_commit(&self.root, rev, no_commit),
            VcsKind::Hg => hg::revert_commit(&self.root, rev, no_commit),
            _ => Err("revert is only available in Git or Mercurial repositories".to_string()),
        }
    }

    pub fn reset_branch(&self, rev: &str, mode: ResetMode) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::reset_branch(&self.root, rev, mode),
            _ => Err("branch reset is only available in Git repositories".to_string()),
        }
    }

    pub fn rebase_commits(&self, base_rev: &str) -> Result<Vec<RebasePlanItem>, String> {
        match self.kind {
            VcsKind::Git => git::rebase_commits(&self.root, base_rev),
            _ => Err("interactive rebase is only available in Git repositories".to_string()),
        }
    }

    pub fn rebase_onto(&self, onto_ref: &str, autostash: bool) -> Result<OperationOutcome, String> {
        match self.kind {
            VcsKind::Git => git::rebase_onto(&self.root, onto_ref, autostash),
            _ => Err("rebase is only available in Git repositories".to_string()),
        }
    }

    pub fn execute_interactive_rebase(
        &self,
        base_rev: &str,
        plan: &[RebasePlanItem],
        autostash: bool,
    ) -> Result<OperationOutcome, String> {
        match self.kind {
            VcsKind::Git => git::execute_interactive_rebase(&self.root, base_rev, plan, autostash),
            _ => Err("interactive rebase is only available in Git repositories".to_string()),
        }
    }

    pub fn list_reflog(&self, limit: usize) -> Result<Vec<ReflogEntry>, String> {
        match self.kind {
            VcsKind::Git => git::list_reflog(&self.root, limit),
            _ => Ok(Vec::new()),
        }
    }

    pub fn reflog_details(&self, entry: &ReflogEntry) -> Result<ReflogDetails, String> {
        match self.kind {
            VcsKind::Git => git::reflog_details(&self.root, entry),
            _ => Err("reflog is only available in Git repositories".to_string()),
        }
    }

    pub fn create_branch_at(&self, name: &str, rev: &str) -> Result<String, String> {
        match self.kind {
            VcsKind::Git => git::create_branch_at(&self.root, name, rev),
            VcsKind::Jj => jj::set_bookmark(&self.root, name, rev),
            VcsKind::Hg => hg::create_branch(&self.root, name, Some(rev)),
            VcsKind::Files => Err("create branch is only available in a repository".to_string()),
        }
    }

    pub fn is_hg(&self) -> bool {
        self.kind == VcsKind::Hg
    }

    // -----------------------------------------------------------------------
    // First-class Jujutsu (jj) operations

    pub fn is_jj(&self) -> bool {
        self.kind == VcsKind::Jj
    }

    pub fn jj_new(
        &self,
        revs: &[&str],
        insert_before: Option<&str>,
        insert_after: Option<&str>,
    ) -> Result<String, String> {
        if self.kind != VcsKind::Jj {
            return Err("jj new is only available in Jujutsu repositories".to_string());
        }
        jj::jj_new(&self.root, revs, insert_before, insert_after)
    }

    pub fn jj_edit(&self, rev: &str) -> Result<OperationOutcome, String> {
        if self.kind != VcsKind::Jj {
            return Err("jj edit is only available in Jujutsu repositories".to_string());
        }
        jj::jj_edit(&self.root, rev)
    }

    pub fn jj_describe(&self, rev: &str, message: &str) -> Result<String, String> {
        if self.kind != VcsKind::Jj {
            return Err("jj describe is only available in Jujutsu repositories".to_string());
        }
        jj::jj_describe(&self.root, rev, message)
    }

    pub fn jj_rev_description(&self, rev: &str) -> Result<String, String> {
        if self.kind != VcsKind::Jj {
            return Err("jj description is only available in Jujutsu repositories".to_string());
        }
        jj::rev_description(&self.root, rev)
    }

    pub fn jj_squash(&self, from_rev: &str, into_rev: Option<&str>) -> Result<OperationOutcome, String> {
        if self.kind != VcsKind::Jj {
            return Err("jj squash is only available in Jujutsu repositories".to_string());
        }
        jj::jj_squash(&self.root, from_rev, into_rev)
    }

    pub fn jj_abandon(&self, rev: &str) -> Result<String, String> {
        if self.kind != VcsKind::Jj {
            return Err("jj abandon is only available in Jujutsu repositories".to_string());
        }
        jj::jj_abandon(&self.root, rev)
    }

    pub fn jj_duplicate(&self, rev: &str, onto: Option<&str>) -> Result<String, String> {
        if self.kind != VcsKind::Jj {
            return Err("jj duplicate is only available in Jujutsu repositories".to_string());
        }
        jj::jj_duplicate(&self.root, rev, onto)
    }

    pub fn jj_revert(&self, rev: &str, onto: &str) -> Result<OperationOutcome, String> {
        if self.kind != VcsKind::Jj {
            return Err("jj revert is only available in Jujutsu repositories".to_string());
        }
        jj::jj_revert(&self.root, rev, onto)
    }

    pub fn jj_rebase(
        &self,
        mode: JjRebaseMode,
        rev: &str,
        onto: &str,
    ) -> Result<OperationOutcome, String> {
        if self.kind != VcsKind::Jj {
            return Err("jj rebase is only available in Jujutsu repositories".to_string());
        }
        jj::jj_rebase(&self.root, mode, rev, onto)
    }

    pub fn jj_undo(&self) -> Result<String, String> {
        if self.kind != VcsKind::Jj {
            return Err("jj undo is only available in Jujutsu repositories".to_string());
        }
        jj::jj_undo(&self.root)
    }

    pub fn jj_bookmark_set(&self, name: &str, rev: &str) -> Result<String, String> {
        if self.kind != VcsKind::Jj {
            return Err("jj bookmark set is only available in Jujutsu repositories".to_string());
        }
        jj::set_bookmark(&self.root, name, rev)
    }

    pub fn jj_bookmark_track(&self, name_at_remote: &str) -> Result<String, String> {
        if self.kind != VcsKind::Jj {
            return Err("jj bookmark track is only available in Jujutsu repositories".to_string());
        }
        jj::track_bookmark(&self.root, name_at_remote)
    }

    pub fn jj_bookmark_forget(&self, name: &str) -> Result<String, String> {
        if self.kind != VcsKind::Jj {
            return Err("jj bookmark forget is only available in Jujutsu repositories".to_string());
        }
        jj::forget_bookmark(&self.root, name)
    }

    pub fn jj_push_bookmark(&self, name: &str) -> Result<String, String> {
        if self.kind != VcsKind::Jj {
            return Err("jj push bookmark is only available in Jujutsu repositories".to_string());
        }
        jj::push_bookmark(&self.root, name)
    }

    pub fn jj_list_ops(&self, limit: usize) -> Result<Vec<OpLogEntry>, String> {
        if self.kind != VcsKind::Jj {
            return Ok(Vec::new());
        }
        jj::list_ops(&self.root, limit)
    }

    pub fn jj_op_details(&self, op_id: &str) -> Result<OpLogDetails, String> {
        if self.kind != VcsKind::Jj {
            return Err("jj op show is only available in Jujutsu repositories".to_string());
        }
        jj::op_details(&self.root, op_id)
    }

    pub fn jj_op_restore(&self, op_id: &str) -> Result<String, String> {
        if self.kind != VcsKind::Jj {
            return Err("jj op restore is only available in Jujutsu repositories".to_string());
        }
        jj::op_restore(&self.root, op_id)
    }
}

/// Read one page of commits (`skip` newest skipped, up to `limit` returned)
/// without holding a `&Repo` reference (suitable for background threads).
/// In Jujutsu repositories, subsequent pages (`skip > 0`) run with
/// `--ignore-working-copy` so background pagination never races with working
/// copy snapshotting.
pub fn list_commits_page_for(
    kind: VcsKind,
    root: &Path,
    skip: usize,
    limit: usize,
    revset: Option<&str>,
    all_branches: bool,
) -> Result<Vec<CommitInfo>, String> {
    match kind {
        VcsKind::Git => git::list_commits_page(root, skip, limit, all_branches),
        VcsKind::Jj => jj::list_commits_page(root, skip, limit, revset, all_branches, skip > 0),
        VcsKind::Hg => hg::list_commits_page(root, skip, limit, all_branches),
        VcsKind::Files => Ok(Vec::new()),
    }
}

pub fn is_binary_bytes(bytes: &[u8]) -> bool {
    diffbandit_diff::hex::is_binary(bytes)
}

pub fn read_file_lossy(path: &Path) -> (String, bool) {
    let (text, is_bin, _) = read_file_with_bytes(path);
    (text, is_bin)
}

pub fn read_file_with_bytes(path: &Path) -> (String, bool, Option<Vec<u8>>) {
    match std::fs::read(path) {
        Ok(bytes) => {
            if is_binary_bytes(&bytes) {
                (format!("[binary file: {} bytes]\n", bytes.len()), true, Some(bytes))
            } else {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                let keep = is_svg_or_image_path(path);
                (text, false, keep.then_some(bytes))
            }
        }
        Err(_) => (String::new(), false, None),
    }
}

pub fn is_svg_or_image_path(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    matches!(
        ext.as_deref(),
        Some("png" | "jpg" | "jpeg" | "jpe" | "webp" | "gif" | "bmp" | "ico" | "tif" | "tiff" | "qoi" | "tga" | "avif" | "svg")
    )
}

pub fn load_file_pair(left: &Path, right: &Path) -> Result<LoadedDiff, String> {
    let (left_text, lb, left_bytes) = read_file_with_bytes(left);
    let (right_text, rb, right_bytes) = read_file_with_bytes(right);
    Ok(LoadedDiff {
        left_text,
        right_text,
        left_label: left.display().to_string(),
        right_label: right.display().to_string(),
        editable_path: right.exists().then(|| right.to_path_buf()),
        is_binary: lb || rb,
        left_bytes,
        right_bytes,
    })
}

/// Apply left sides of one or more `hunks` (sorted ascending by right line;
/// applied bottom-to-top so line numbers remain valid) into `editable_path` and
/// return a snapshot undo entry. Works both inside a repository and in
/// standalone `diffbandit edit` sessions.
pub fn apply_left_hunks_standalone(
    editable_path: &Path,
    display_label: &str,
    hunks: &[&Hunk],
    left_lines: &[String],
    right_text: &str,
    description: String,
) -> Result<(String, UndoEntry), String> {
    if hunks.is_empty() {
        return Err("no hunks to apply".to_string());
    }
    let before = std::fs::read(editable_path).ok();
    let (mut updated, fmt) = text::decode(right_text);
    let mut ordered: Vec<&Hunk> = hunks.to_vec();
    ordered.sort_by(|a, b| b.right.start.cmp(&a.right.start).then_with(|| b.index.cmp(&a.index)));
    for hunk in ordered {
        let replacement = text::copy_range(left_lines, hunk.left.start, hunk.left.count);
        updated = text::replace_range(&updated, hunk.right.start, hunk.right.count, &replacement);
    }
    let encoded = text::encode(&updated, fmt);
    let after_bytes = encoded.into_bytes();
    if let Some(parent) = editable_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(editable_path, &after_bytes)
        .map_err(|e| format!("failed to write {}: {e}", editable_path.display()))?;
    let path_str = if display_label.is_empty() {
        editable_path.to_string_lossy().into_owned()
    } else {
        display_label.to_string()
    };
    Ok((
        description.clone(),
        UndoEntry {
            description,
            target: UndoTarget::WorktreeFile {
                path: path_str,
                before,
                after: Some(after_bytes),
            },
        },
    ))
}

/// Restore a standalone [`UndoTarget::WorktreeFile`] entry without requiring a
/// [`Repo`] instance.
pub fn apply_standalone_file_undo(entry: &UndoEntry) -> Result<String, String> {
    match &entry.target {
        UndoTarget::WorktreeFile {
            path,
            before,
            after,
        } => {
            let full = PathBuf::from(path);
            let current = std::fs::read(&full).ok();
            if &current != after {
                return Err(format!(
                    "cannot undo: {path} changed on disk after the DiffBandit action"
                ));
            }
            match before {
                Some(bytes) => {
                    if let Some(parent) = full.parent() {
                        std::fs::create_dir_all(parent)
                            .map_err(|e| format!("failed to recreate dir: {e}"))?;
                    }
                    std::fs::write(&full, bytes)
                        .map_err(|e| format!("failed to restore {path}: {e}"))?;
                }
                None => {
                    if full.exists() {
                        std::fs::remove_file(&full)
                            .map_err(|e| format!("failed to remove {path}: {e}"))?;
                    }
                }
            }
            Ok(format!("Undid: {}", entry.description))
        }
        _ => Err("undo target requires a repository".to_string()),
    }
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

    const NULL_DEV: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

    fn git_cmd(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", NULL_DEV)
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
            .env("GIT_CONFIG_GLOBAL", NULL_DEV)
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

    #[test]
    fn git_interactive_rebase_cherry_pick_revert_reset_and_conflict_recovery() {
        let tr = make_temp_git_repo();
        let rev_head = |dir: &Path| -> String {
            let out = std::process::Command::new("git")
                .current_dir(dir)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap();
            assert!(out.status.success());
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let base_sha = rev_head(&tr.dir);

        for (file, content, msg) in [
            ("c1.txt", "one\n", "feat: commit one"),
            ("c2.txt", "two\n", "feat: commit two"),
            ("c3.txt", "three\n", "wip: fixup three"),
            ("c4.txt", "four\n", "temp: drop four"),
            ("c5.txt", "five\n", "feat: commit five"),
        ] {
            std::fs::write(tr.dir.join(file), content).unwrap();
            git_cmd(&tr.dir, &["add", file]);
            git_cmd(&tr.dir, &["commit", "-q", "-m", msg]);
        }

        let mut plan = tr.repo.rebase_commits(&base_sha).unwrap();
        assert_eq!(plan.len(), 5);
        assert_eq!(plan[0].subject, "feat: commit one");
        assert_eq!(plan[4].subject, "feat: commit five");

        // Reword #1, squash #2 with custom message, fixup #3, drop #4, pick #5.
        plan[0].action = RebaseAction::Reword;
        plan[0].new_message = Some("feat: polished one".to_string());
        plan[1].action = RebaseAction::Squash;
        plan[1].new_message = Some("feat: unified 1+2".to_string());
        plan[2].action = RebaseAction::Fixup;
        plan[3].action = RebaseAction::Drop;

        let (preview, counts) = compute_rebase_preview(&plan);
        assert_eq!(counts.total, 5);
        assert_eq!(counts.kept, 2);
        assert_eq!(counts.squashed, 1);
        assert_eq!(counts.fixups, 1);
        assert_eq!(counts.dropped, 1);
        assert_eq!(preview.len(), 2);
        assert_eq!(preview[0].subject, "feat: unified 1+2");
        assert_eq!(preview[1].subject, "feat: commit five");

        let outcome = tr
            .repo
            .execute_interactive_rebase(&base_sha, &plan, false)
            .unwrap();
        assert!(!outcome.conflicted);

        let after = tr.repo.rebase_commits(&base_sha).unwrap();
        assert_eq!(after.len(), 2);
        assert_eq!(after[0].subject, "feat: unified 1+2");
        assert_eq!(after[1].subject, "feat: commit five");
        assert!(tr.dir.join("c1.txt").exists());
        assert!(tr.dir.join("c2.txt").exists());
        assert!(tr.dir.join("c3.txt").exists());
        assert!(!tr.dir.join("c4.txt").exists());
        assert!(tr.dir.join("c5.txt").exists());

        // Cherry-pick, revert, and safe reset.
        git_cmd(&tr.dir, &["switch", "-q", "-c", "side", &base_sha]);
        std::fs::write(tr.dir.join("side.txt"), "side\n").unwrap();
        git_cmd(&tr.dir, &["add", "side.txt"]);
        git_cmd(&tr.dir, &["commit", "-q", "-m", "feat: side"]);
        let side_sha = rev_head(&tr.dir);

        std::fs::write(tr.dir.join("app.txt"), "SIDE CONFLICT\n").unwrap();
        git_cmd(&tr.dir, &["commit", "-q", "-am", "feat: side conflict"]);
        let conflict_sha = rev_head(&tr.dir);

        git_cmd(&tr.dir, &["switch", "-q", "main"]);
        let cp = tr.repo.cherry_pick(&side_sha, false).unwrap();
        assert!(!cp.conflicted);
        assert!(tr.dir.join("side.txt").exists());

        let before_revert = rev_head(&tr.dir);
        let rv = tr.repo.revert_commit(&before_revert, false).unwrap();
        assert!(!rv.conflicted);
        assert!(!tr.dir.join("side.txt").exists());

        tr.repo.reset_branch(&before_revert, ResetMode::Soft).unwrap();
        assert!(tr.repo.is_worktree_dirty());
        tr.repo.reset_branch(&before_revert, ResetMode::Hard).unwrap();
        assert!(!tr.repo.is_worktree_dirty());

        // Trigger a cherry-pick conflict, detect in_progress_operation, resolve, and Continue.
        std::fs::write(tr.dir.join("app.txt"), "MAIN CONFLICT\n").unwrap();
        git_cmd(&tr.dir, &["commit", "-q", "-am", "feat: main conflict"]);
        let cp_conf = tr.repo.cherry_pick(&conflict_sha, false).unwrap();
        assert!(cp_conf.conflicted);
        let op = tr.repo.in_progress_operation().unwrap();
        assert_eq!(op.kind, OperationKind::CherryPick);
        assert_eq!(op.conflicts, 1);

        std::fs::write(tr.dir.join("app.txt"), "RESOLVED\n").unwrap();
        git_cmd(&tr.dir, &["add", "app.txt"]);
        let op_ready = tr.repo.in_progress_operation().unwrap();
        assert_eq!(op_ready.conflicts, 0);
        let cont = tr.repo.operation_continue().unwrap();
        assert!(!cont.conflicted);
        assert!(tr.repo.in_progress_operation().is_none());

        // Trigger rebase conflict and verify Abort restores cleanly.
        git_cmd(&tr.dir, &["switch", "-q", "side"]);
        let rb = tr.repo.rebase_onto("main", false).unwrap();
        assert!(rb.conflicted);
        assert_eq!(
            tr.repo.in_progress_operation().unwrap().kind,
            OperationKind::Rebase
        );
        tr.repo.operation_abort().unwrap();
        assert!(tr.repo.in_progress_operation().is_none());
    }

    #[test]
    fn jj_full_workbench_staging_history_bookmarks_conflicts_and_ops() {
        if !jj::is_available() {
            return;
        }
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "diffbandit_jj_vcs_test_{}_{}",
            std::process::id(),
            id
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let jj_cmd = |args: &[&str]| {
            let out = Command::new("jj")
                .current_dir(&dir)
                .args(["--no-pager", "--color=never"])
                .args(args)
                .output()
                .expect("jj should run");
            assert!(
                out.status.success(),
                "jj {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };

        jj_cmd(&["git", "init", "--colocate"]);
        jj_cmd(&["config", "set", "--repo", "user.name", "JJ Tester"]);
        jj_cmd(&["config", "set", "--repo", "user.email", "jj@example.com"]);

        std::fs::write(dir.join("app.txt"), "one\ntwo\nthree\nfour\nfive\n").unwrap();
        jj_cmd(&["describe", "-m", "chore: initial base"]);
        jj_cmd(&["bookmark", "create", "main", "-r", "@"]);
        jj_cmd(&["new"]);

        let repo = Repo::discover(&dir).unwrap();
        assert_eq!(repo.kind, VcsKind::Jj);

        // 1. Hunk-level staging in jj (creates staging change @- and squashes hunk 1 only).
        std::fs::write(dir.join("app.txt"), "ONE\ntwo\nthree\nfour\nFIVE\n").unwrap();
        let entries = repo.list_entries(&DiffScope::WorkingTree).unwrap();
        assert_eq!(entries.len(), 1);
        let loaded = repo.load_diff(&DiffScope::WorkingTree, &entries[0]).unwrap();
        let hunks = diffbandit_diff::compute_hunks(
            &loaded.left_text,
            &loaded.right_text,
            DiffOptions::default(),
        );
        assert_eq!(hunks.len(), 2);

        let (_msg, undo_hunk) = repo
            .stage_hunk_undoable(&entries[0], &hunks[0], false, DiffOptions::default())
            .unwrap();
        let partial_entries = repo.list_entries(&DiffScope::WorkingTree).unwrap();
        assert_eq!(partial_entries[0].stage, StageState::Partial);
        let states = repo.staged_hunk_states(&partial_entries[0], &hunks, DiffOptions::default());
        assert_eq!(states, vec![HunkStageState::Staged, HunkStageState::Unstaged]);

        // Undo hunk staging via UndoTarget::JjOp!
        repo.apply_undo(&undo_hunk).unwrap();
        let after_undo = repo.list_entries(&DiffScope::WorkingTree).unwrap();
        assert_eq!(after_undo[0].stage, StageState::Unstaged);

        // 2. Commit & history operations (`describe`, `new`, `duplicate`, `revert`, `abandon`, `undo`).
        repo.jj_describe("@", "feat: update app bounds").unwrap();
        assert_eq!(repo.jj_rev_description("@").unwrap(), "feat: update app bounds");

        let commits = repo.list_commits_revset(50, Some("mutable()"), false).unwrap();
        assert!(!commits.is_empty());
        assert!(commits[0].change_id_prefix_len >= 1);
        assert!(commits[0].is_head);
        assert!(commits[0].commit_short.is_some());

        let det = repo.commit_details(&commits[0].hash).unwrap();
        assert_eq!(det.files.len(), 1);
        assert!(det.files[0].added >= 2);
        assert!(det.files[0].removed >= 2);

        // Create a second commit, abandon it, and bring it back with `jj_undo`!
        repo.jj_new(&["@"], None, None).unwrap();
        std::fs::write(dir.join("extra.txt"), "extra\n").unwrap();
        repo.jj_describe("@", "feat: extra file").unwrap();
        let extra_hash = repo.list_commits_revset(1, Some("@"), false).unwrap()[0].hash.clone();
        repo.jj_abandon(&extra_hash).unwrap();
        assert!(!dir.join("extra.txt").exists());
        repo.jj_undo().unwrap();
        assert!(dir.join("extra.txt").exists());

        // 3. Bookmarks & divergence against trunk/main.
        repo.create_branch("feature/jj").unwrap();
        let bms = repo.list_branches().unwrap();
        assert!(bms.iter().any(|b| b.name == "feature/jj"));
        let bm = bms.iter().find(|b| b.name == "feature/jj").unwrap();
        let bm_det = repo.branch_details(bm).unwrap();
        assert!(!bm_det.divergence_commits.is_empty());

        // 4. Create a real jj conflict, load 3-way blobs with labels, and resolve!
        repo.jj_new(&["main"], None, None).unwrap();
        std::fs::write(dir.join("app.txt"), "SIDE-ONE\ntwo\nthree\nfour\nfive\n").unwrap();
        repo.jj_describe("@", "feat: side conflict").unwrap();
        let side_hash = repo.list_commits_revset(1, Some("@"), false).unwrap()[0].hash.clone();
        let merge_out = repo.jj_new(&["feature/jj", &side_hash], None, None);
        assert!(merge_out.is_ok());
        let conflict_entries = repo.list_entries(&DiffScope::WorkingTree).unwrap();
        let c_entry = conflict_entries
            .iter()
            .find(|e| e.path == "app.txt" && e.status == FileStatus::Conflicted)
            .expect("app.txt should be conflicted in @");
        let blobs = repo.load_conflict(c_entry).unwrap();
        assert!(blobs.base.contains("one"));
        assert!(blobs.local.contains("ONE") || blobs.remote.contains("ONE"));
        assert!(blobs.local.contains("SIDE-ONE") || blobs.remote.contains("SIDE-ONE"));

        repo.save_resolved_conflict("app.txt", "RESOLVED\ntwo\nthree\nfour\nFIVE\n", true)
            .unwrap();
        let resolved_entries = repo.list_entries(&DiffScope::WorkingTree).unwrap();
        assert!(resolved_entries
            .iter()
            .all(|e| e.status != FileStatus::Conflicted));

        // 5. Operation Log (`jj op log`, `jj op show`, `jj op restore`).
        let ops = repo.jj_list_ops(20).unwrap();
        assert!(ops.len() >= 5);
        assert!(ops[0].is_current);
        let op_det = repo.jj_op_details(&ops[0].id).unwrap();
        assert!(!op_det.lines.is_empty());
        // Restore to an earlier op and undo right back.
        let restore_msg = repo.jj_op_restore(&ops[2].id).unwrap();
        assert!(restore_msg.contains("Restored repo to operation"));
        repo.jj_undo().unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_reflog_time_machine_delta_and_rescue_branch() {
        let tr = make_temp_git_repo();
        std::fs::write(tr.dir.join("lost.txt"), "precious work\n").unwrap();
        git_cmd(&tr.dir, &["add", "lost.txt"]);
        git_cmd(&tr.dir, &["commit", "-q", "-m", "feat: precious work"]);
        let lost_sha = String::from_utf8(
            Command::new("git")
                .current_dir(&tr.dir)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_string();

        // Simulate an accidental hard reset that drops `feat: precious work`!
        tr.repo.reset_branch("HEAD~1", ResetMode::Hard).unwrap();
        assert!(!tr.dir.join("lost.txt").exists());

        let entries = tr.repo.list_reflog(20).unwrap();
        assert!(entries.len() >= 3);
        assert!(entries[0].is_current);
        assert_eq!(entries[0].action_kind, ReflogActionKind::Reset);
        let lost_entry = entries
            .iter()
            .find(|e| e.hash == lost_sha)
            .expect("lost commit must appear in reflog");
        assert_eq!(lost_entry.action_kind, ReflogActionKind::Commit);

        // Live delta vs current HEAD shows `lost.txt` would be recovered!
        let det = tr.repo.reflog_details(lost_entry).unwrap();
        assert!(!det.is_same_as_head);
        assert!(det.delta_vs_head.iter().any(|f| f.path == "lost.txt"));

        // Non-destructive rescue branch creates `rescue/lost` without moving HEAD!
        let msg = tr.repo.create_branch_at("rescue/lost", &lost_entry.hash).unwrap();
        assert!(msg.contains("rescue/lost"));
        let branches = tr.repo.list_branches().unwrap();
        assert!(branches.iter().any(|b| b.name == "rescue/lost"));
        assert!(!tr.dir.join("lost.txt").exists(), "rescue branch must not move HEAD");

        // Time-travel restore via Hard reset brings `lost.txt` right back!
        tr.repo.reset_branch(&lost_entry.hash, ResetMode::Hard).unwrap();
        assert!(tr.dir.join("lost.txt").exists());
    }
}
