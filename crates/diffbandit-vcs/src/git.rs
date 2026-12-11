//! Git CLI plumbing backend.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use diffbandit_diff::{staging, DiffOptions, Hunk};

use crate::undo::{UndoEntry, UndoTarget};
use crate::{
    is_binary_bytes, read_file_lossy, BranchInfo, CommitDetails, CommitFileStat, CommitInfo,
    ConflictBlobs, DiffScope, FileBlobs, FileEntry, FileStatus, LoadedDiff, RepoSummary,
    StageState, StashInfo,
};

fn run_git(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .map_err(|e| format!("failed to run git: {e}"))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            format!("git {:?} exited with {}", args, out.status)
        } else {
            stderr
        })
    }
}

fn run_git_str(root: &Path, args: &[&str]) -> Result<String, String> {
    let bytes = run_git(root, args)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn find_root(start: &Path) -> Result<PathBuf, String> {
    let s = run_git_str(start, &["rev-parse", "--show-toplevel"])?;
    Ok(PathBuf::from(s.trim()))
}

pub fn current_branch(root: &Path) -> Option<String> {
    if let Ok(b) = run_git_str(root, &["symbolic-ref", "--short", "HEAD"]) {
        let t = b.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    run_git_str(root, &["rev-parse", "--short", "HEAD"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn default_base_branch(root: &Path) -> String {
    if let Ok(s) = run_git_str(root, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]) {
        let t = s.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    for candidate in ["main", "master"] {
        if run_git(root, &["rev-parse", "--verify", "--quiet", candidate]).is_ok() {
            return candidate.to_string();
        }
    }
    "HEAD".to_string()
}

fn resolve_compare_base(root: &Path, base: Option<&str>, direct: bool) -> String {
    let target = base
        .map(String::from)
        .unwrap_or_else(|| default_base_branch(root));
    if direct {
        return target;
    }
    run_git_str(root, &["merge-base", &target, "HEAD"])
        .map(|s| s.trim().to_string())
        .unwrap_or(target)
}

fn status_from_char(c: char) -> FileStatus {
    match c {
        'A' => FileStatus::Added,
        'D' => FileStatus::Deleted,
        'R' | 'C' => FileStatus::Renamed,
        'U' => FileStatus::Conflicted,
        '?' => FileStatus::Untracked,
        _ => FileStatus::Modified,
    }
}

fn parse_porcelain_v1_z(bytes: &[u8], staged_only: bool) -> Vec<FileEntry> {
    let mut entries = Vec::new();
    let mut parts = bytes.split(|&b| b == 0).peekable();
    while let Some(rec) = parts.next() {
        if rec.len() < 4 {
            continue;
        }
        let x = rec[0] as char;
        let y = rec[1] as char;
        let path = String::from_utf8_lossy(&rec[3..]).into_owned();
        let old_path = if matches!(x, 'R' | 'C') {
            parts.next().map(|p| String::from_utf8_lossy(p).into_owned())
        } else {
            None
        };

        if x == '?' && y == '?' {
            if !staged_only {
                entries.push(FileEntry {
                    path,
                    old_path: None,
                    status: FileStatus::Untracked,
                    stage: StageState::Untracked,
                });
            }
            continue;
        }

        let is_unmerged = matches!((x, y), ('U', _) | (_, 'U') | ('A', 'A') | ('D', 'D'));
        let has_staged = x != ' ' && x != '?';
        let has_unstaged = y != ' ' && y != '?';

        if staged_only && !has_staged {
            continue;
        }

        let status = if is_unmerged {
            FileStatus::Conflicted
        } else if staged_only {
            status_from_char(x)
        } else if has_unstaged {
            status_from_char(y)
        } else {
            status_from_char(x)
        };

        let stage = if has_staged && has_unstaged {
            StageState::Partial
        } else if has_staged {
            StageState::Staged
        } else {
            StageState::Unstaged
        };

        entries.push(FileEntry {
            path,
            old_path,
            status,
            stage,
        });
    }
    entries
}

fn parse_name_status_z(bytes: &[u8]) -> Vec<FileEntry> {
    let mut entries = Vec::new();
    let mut parts = bytes.split(|&b| b == 0);
    while let Some(status_bytes) = parts.next() {
        if status_bytes.is_empty() {
            continue;
        }
        let status_str = String::from_utf8_lossy(status_bytes);
        let first = status_str.chars().next().unwrap_or('M');
        let status = status_from_char(first);
        if matches!(first, 'R' | 'C') {
            let Some(old_b) = parts.next() else { break };
            let Some(new_b) = parts.next() else { break };
            entries.push(FileEntry {
                path: String::from_utf8_lossy(new_b).into_owned(),
                old_path: Some(String::from_utf8_lossy(old_b).into_owned()),
                status,
                stage: StageState::ReadOnly,
            });
        } else {
            let Some(path_b) = parts.next() else { break };
            entries.push(FileEntry {
                path: String::from_utf8_lossy(path_b).into_owned(),
                old_path: None,
                status,
                stage: StageState::ReadOnly,
            });
        }
    }
    entries
}

pub fn list_entries(root: &Path, scope: &DiffScope) -> Result<Vec<FileEntry>, String> {
    match scope {
        DiffScope::WorkingTree => {
            let out = run_git(root, &["status", "--porcelain=v1", "-z", "-uall"])?;
            Ok(parse_porcelain_v1_z(&out, false))
        }
        DiffScope::Staged => {
            let out = run_git(root, &["status", "--porcelain=v1", "-z"])?;
            Ok(parse_porcelain_v1_z(&out, true))
        }
        DiffScope::Compare { base, direct } => {
            let rev = resolve_compare_base(root, base.as_deref(), *direct);
            let out = run_git(root, &["diff", "--name-status", "-z", "-M", &rev])?;
            let mut entries = parse_name_status_z(&out);
            for e in &mut entries {
                e.stage = StageState::Unstaged;
            }
            // Include untracked files as well.
            if let Ok(untracked) = run_git(root, &["ls-files", "--others", "--exclude-standard", "-z"]) {
                for p in untracked.split(|&b| b == 0) {
                    if !p.is_empty() {
                        entries.push(FileEntry {
                            path: String::from_utf8_lossy(p).into_owned(),
                            old_path: None,
                            status: FileStatus::Untracked,
                            stage: StageState::Untracked,
                        });
                    }
                }
            }
            Ok(entries)
        }
        DiffScope::Range {
            left,
            right,
            merge_base,
        } => {
            let range = if *merge_base {
                format!("{left}...{right}")
            } else {
                format!("{left}..{right}")
            };
            let out = run_git(root, &["diff", "--name-status", "-z", "-M", &range])?;
            Ok(parse_name_status_z(&out))
        }
        DiffScope::Commit(rev) => {
            let parent_spec = format!("{rev}^1");
            let out = if run_git(root, &["rev-parse", "--verify", "--quiet", &parent_spec]).is_ok()
            {
                run_git(
                    root,
                    &["diff", "--name-status", "-z", "-M", &parent_spec, rev],
                )?
            } else {
                run_git(
                    root,
                    &[
                        "diff-tree",
                        "--no-commit-id",
                        "--name-status",
                        "-r",
                        "-z",
                        "-M",
                        "--root",
                        rev,
                    ],
                )?
            };
            Ok(parse_name_status_z(&out))
        }
        DiffScope::Files { .. } => Ok(Vec::new()),
    }
}

fn read_git_object(root: &Path, spec: &str) -> (String, bool) {
    match run_git(root, &["show", spec]) {
        Ok(bytes) => {
            if is_binary_bytes(&bytes) {
                (format!("[binary blob: {} bytes]\n", bytes.len()), true)
            } else {
                (String::from_utf8_lossy(&bytes).into_owned(), false)
            }
        }
        Err(_) => (String::new(), false),
    }
}

pub fn load_diff(root: &Path, scope: &DiffScope, entry: &FileEntry) -> Result<LoadedDiff, String> {
    let left_path = entry.old_path.as_deref().unwrap_or(&entry.path);
    match scope {
        DiffScope::WorkingTree => {
            let (left_text, lb) = if entry.status == FileStatus::Untracked {
                (String::new(), false)
            } else {
                read_git_object(root, &format!("HEAD:{left_path}"))
            };
            let full = root.join(&entry.path);
            let (right_text, rb) = if entry.status == FileStatus::Deleted {
                (String::new(), false)
            } else {
                read_file_lossy(&full)
            };
            Ok(LoadedDiff {
                left_text,
                right_text,
                left_label: if entry.status == FileStatus::Untracked {
                    format!("(untracked) {}", entry.path)
                } else {
                    format!("HEAD  {left_path}")
                },
                right_label: format!("worktree  {}", entry.path),
                editable_path: full.exists().then_some(full),
                is_binary: lb || rb,
            })
        }
        DiffScope::Staged => {
            let (left_text, lb) = read_git_object(root, &format!("HEAD:{left_path}"));
            let (right_text, rb) = read_git_object(root, &format!(":{}", entry.path));
            Ok(LoadedDiff {
                left_text,
                right_text,
                left_label: format!("HEAD  {left_path}"),
                right_label: format!("index  {}", entry.path),
                editable_path: None,
                is_binary: lb || rb,
            })
        }
        DiffScope::Compare { base, direct } => {
            let rev = resolve_compare_base(root, base.as_deref(), *direct);
            let short = run_git_str(root, &["rev-parse", "--short", &rev])
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|_| rev.clone());
            let (left_text, lb) = if entry.status == FileStatus::Untracked {
                (String::new(), false)
            } else {
                read_git_object(root, &format!("{rev}:{left_path}"))
            };
            let full = root.join(&entry.path);
            let (right_text, rb) = read_file_lossy(&full);
            Ok(LoadedDiff {
                left_text,
                right_text,
                left_label: format!("{short}  {left_path}"),
                right_label: format!("worktree  {}", entry.path),
                editable_path: full.exists().then_some(full),
                is_binary: lb || rb,
            })
        }
        DiffScope::Range {
            left,
            right,
            merge_base,
        } => {
            let left_rev = if *merge_base {
                run_git_str(root, &["merge-base", left, right])
                    .map(|s| s.trim().to_string())
                    .unwrap_or_else(|_| left.clone())
            } else {
                left.clone()
            };
            let (left_text, lb) = read_git_object(root, &format!("{left_rev}:{left_path}"));
            let (right_text, rb) = read_git_object(root, &format!("{right}:{}", entry.path));
            Ok(LoadedDiff {
                left_text,
                right_text,
                left_label: format!("{left}  {left_path}"),
                right_label: format!("{right}  {}", entry.path),
                editable_path: None,
                is_binary: lb || rb,
            })
        }
        DiffScope::Commit(rev) => {
            let short = if rev.len() >= 12 && rev.bytes().all(|b| b.is_ascii_hexdigit()) {
                &rev[..8]
            } else {
                rev.as_str()
            };
            let parent = format!("{rev}^");
            let has_parent = run_git(root, &["rev-parse", "--verify", "--quiet", &parent]).is_ok();
            let (left_text, lb) = if has_parent {
                read_git_object(root, &format!("{parent}:{left_path}"))
            } else {
                (String::new(), false)
            };
            let (right_text, rb) = read_git_object(root, &format!("{rev}:{}", entry.path));
            Ok(LoadedDiff {
                left_text,
                right_text,
                left_label: if has_parent {
                    format!("{short}^  {left_path}")
                } else {
                    format!("(root)  {left_path}")
                },
                right_label: format!("{short}  {}", entry.path),
                editable_path: None,
                is_binary: lb || rb,
            })
        }
        DiffScope::Files { .. } => Err("file scope handled at repo level".to_string()),
    }
}

/// Compact age matching `diffbandit.nvim`'s `log_view.age`: "now", "4m", "3h", "4d", "2w", "5mo", "2y".
fn compact_age_from_unix(ts: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(ts);
    let secs = (now - ts).max(0);
    if secs < 60 {
        "now".to_string()
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3600)
    } else if secs < 14 * 86_400 {
        format!("{}d", secs / 86_400)
    } else if secs < 60 * 86_400 {
        format!("{}w", secs / (7 * 86_400))
    } else if secs < 365 * 86_400 {
        format!("{}mo", secs / (30 * 86_400))
    } else {
        format!("{}y", secs / (365 * 86_400))
    }
}

fn parse_refs_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

pub fn list_commits(root: &Path, limit: usize, all_branches: bool) -> Result<Vec<CommitInfo>, String> {
    let max_arg = format!("-n{limit}");
    let mut args = vec!["log"];
    if all_branches {
        args.push("--exclude=refs/stash");
        args.push("--all");
    }
    args.push("--topo-order");
    args.push(&max_arg);
    args.push("--format=%H%x1f%h%x1f%P%x1f%at%x1f%an%x1f%D%x1f%s%x1e");
    let out = run_git_str(root, &args)?;
    let mut commits = Vec::new();
    for rec in out.split('\x1e') {
        let rec = rec.trim_matches('\n');
        if rec.is_empty() {
            continue;
        }
        let parts: Vec<&str> = rec.split('\x1f').collect();
        if parts.len() < 7 {
            continue;
        }
        let parents: Vec<String> = parts[2]
            .split_whitespace()
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        let age = parts[3]
            .trim()
            .parse::<i64>()
            .map(compact_age_from_unix)
            .unwrap_or_default();
        let refs = parse_refs_list(parts[5]);
        let is_head = refs
            .iter()
            .any(|r| r == "HEAD" || r.starts_with("HEAD -> "));
        commits.push(CommitInfo {
            hash: parts[0].to_string(),
            short_hash: parts[1].to_string(),
            parents,
            age,
            author: parts[4].to_string(),
            refs,
            is_head,
            subject: parts[6].to_string(),
        });
    }
    Ok(commits)
}

pub fn commit_details(root: &Path, hash: &str) -> Result<CommitDetails, String> {
    let meta = run_git_str(
        root,
        &[
            "show",
            "--no-patch",
            "--format=%H%x1f%h%x1f%P%x1f%D%x1f%an%x1f%ae%x1f%ai%x1f%cn%x1f%ce%x1f%ci%x1f%B",
            hash,
        ],
    )?;
    let parts: Vec<&str> = meta.splitn(11, '\x1f').collect();
    if parts.len() < 11 {
        return Err(format!("unable to parse commit metadata for {hash}"));
    }
    let parents: Vec<String> = parts[2]
        .split_whitespace()
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    let refs = parse_refs_list(parts[3]);
    let message_lines: Vec<String> = parts[10]
        .trim_end_matches('\n')
        .lines()
        .map(String::from)
        .collect();

    // Changed files + per-file added/removed line counts against first parent
    // (or empty tree for root commits), matching diffbandit.nvim's details pane.
    let (status_bytes, numstat_str) = if let Some(first_parent) = parents.first() {
        let st = run_git(
            root,
            &["diff", "--name-status", "-z", "-M", first_parent, hash],
        )
        .unwrap_or_default();
        let ns = run_git_str(root, &["diff", "--numstat", "-M", first_parent, hash])
            .unwrap_or_default();
        (st, ns)
    } else {
        let st = run_git(
            root,
            &[
                "diff-tree",
                "--no-commit-id",
                "--name-status",
                "-r",
                "-z",
                "-M",
                "--root",
                hash,
            ],
        )
        .unwrap_or_default();
        let ns = run_git_str(
            root,
            &[
                "diff-tree",
                "--no-commit-id",
                "--numstat",
                "-r",
                "-M",
                "--root",
                hash,
            ],
        )
        .unwrap_or_default();
        (st, ns)
    };
    let status_entries = parse_name_status_z(&status_bytes);
    let mut num_by_path: std::collections::HashMap<String, (usize, usize, bool)> =
        std::collections::HashMap::new();
    for line in numstat_str.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() >= 3 {
            let is_bin = cols[0] == "-" || cols[1] == "-";
            let add = cols[0].parse::<usize>().unwrap_or(0);
            let del = cols[1].parse::<usize>().unwrap_or(0);
            let path = cols[2].to_string();
            num_by_path.insert(path, (add, del, is_bin));
        }
    }

    let files: Vec<CommitFileStat> = status_entries
        .into_iter()
        .map(|e| {
            let (added, removed, is_binary) =
                num_by_path.get(&e.path).copied().unwrap_or((0, 0, false));
            CommitFileStat {
                status: e.status.code(),
                path: e.path,
                old_path: e.old_path,
                added,
                removed,
                is_binary,
            }
        })
        .collect();

    Ok(CommitDetails {
        hash: parts[0].to_string(),
        short_hash: parts[1].to_string(),
        parents,
        refs,
        author: parts[4].to_string(),
        author_email: parts[5].to_string(),
        author_date: parts[6].to_string(),
        committer: parts[7].to_string(),
        committer_email: parts[8].to_string(),
        committer_date: parts[9].to_string(),
        message_lines,
        files,
    })
}

pub fn toggle_stage_file(root: &Path, entry: &FileEntry) -> Result<String, String> {
    match entry.stage {
        StageState::Staged => {
            // Unstage back to HEAD (or remove from index if repo has no commits yet).
            if run_git(root, &["restore", "--staged", "--", &entry.path]).is_err() {
                run_git(root, &["rm", "--cached", "-q", "--", &entry.path])?;
            }
            Ok(format!("Unstaged {}", entry.path))
        }
        StageState::Unstaged | StageState::Partial | StageState::Untracked => {
            run_git(root, &["add", "--", &entry.path])?;
            Ok(format!("Staged {}", entry.path))
        }
        StageState::ReadOnly => Err("read-only review: staging disabled".to_string()),
    }
}

/// Apply a single hunk patch to the Git index (`git apply --cached`).
pub fn apply_hunk_index(
    root: &Path,
    entry: &FileEntry,
    hunk: &Hunk,
    left_lines: &[String],
    right_lines: &[String],
    unstage: bool,
) -> Result<String, String> {
    if entry.stage == StageState::Untracked {
        run_git(root, &["add", "--", &entry.path])?;
        return Ok(format!("Staged untracked file {}", entry.path));
    }

    let old_start = hunk.left.start;
    let new_start = hunk.right.start;

    let mut patch = format!(
        "diff --git a/{p} b/{p}\n--- a/{p}\n+++ b/{p}\n@@ -{os},{oc} +{ns},{nc} @@\n",
        p = entry.path,
        os = old_start,
        oc = hunk.left.count,
        ns = new_start,
        nc = hunk.right.count,
    );
    for i in hunk.left.start..(hunk.left.start + hunk.left.count) {
        if let Some(line) = left_lines.get(i.saturating_sub(1)) {
            patch.push('-');
            patch.push_str(line);
            patch.push('\n');
        }
    }
    for i in hunk.right.start..(hunk.right.start + hunk.right.count) {
        if let Some(line) = right_lines.get(i.saturating_sub(1)) {
            patch.push('+');
            patch.push_str(line);
            patch.push('\n');
        }
    }

    let mut cmd = Command::new("git");
    cmd.current_dir(root)
        .arg("apply")
        .arg("--cached")
        .arg("--unidiff-zero");
    if unstage {
        cmd.arg("--reverse");
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn git apply: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(patch.as_bytes())
            .map_err(|e| format!("failed to feed patch: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("git apply failed: {e}"))?;
    if out.status.success() {
        Ok(if unstage {
            format!("Unstaged hunk #{}", hunk.index)
        } else {
            format!("Staged hunk #{}", hunk.index)
        })
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

pub fn commit(root: &Path, message: &str, amend: bool) -> Result<String, String> {
    let mut args = vec!["commit", "-m", message];
    if amend {
        args.push("--amend");
    }
    let out = run_git_str(root, &args)?;
    let first_line = out.lines().next().unwrap_or("Committed").trim();
    Ok(first_line.to_string())
}

pub fn head_commit_message(root: &Path) -> Result<String, String> {
    let msg = run_git_str(root, &["log", "-1", "--pretty=%B"])?;
    Ok(msg.trim_end_matches('\n').to_string())
}

pub fn summary(root: &Path) -> RepoSummary {
    let branch = current_branch(root).unwrap_or_else(|| "HEAD".to_string());
    let upstream = run_git_str(
        root,
        &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
    )
    .ok()
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty());

    let (ahead, behind) = if upstream.is_some() {
        run_git_str(root, &["rev-list", "--left-right", "--count", "HEAD...@{u}"])
            .ok()
            .and_then(|s| {
                let mut parts = s.split_whitespace();
                let a = parts.next()?.parse::<usize>().ok()?;
                let b = parts.next()?.parse::<usize>().ok()?;
                Some((a, b))
            })
            .unwrap_or((0, 0))
    } else {
        (0, 0)
    };

    let mut staged_count = 0;
    let mut unstaged_count = 0;
    let mut untracked_count = 0;
    let mut conflicted_count = 0;
    if let Ok(bytes) = run_git(root, &["status", "--porcelain=v1", "-z", "-uall"]) {
        for entry in parse_porcelain_v1_z(&bytes, false) {
            if entry.status == FileStatus::Conflicted {
                conflicted_count += 1;
            } else {
                match entry.stage {
                    StageState::Staged => staged_count += 1,
                    StageState::Partial => {
                        staged_count += 1;
                        unstaged_count += 1;
                    }
                    StageState::Unstaged => unstaged_count += 1,
                    StageState::Untracked => untracked_count += 1,
                    StageState::ReadOnly => {}
                }
            }
        }
    }

    let head_subject = run_git_str(root, &["log", "-1", "--format=%s"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    RepoSummary {
        branch,
        upstream,
        ahead,
        behind,
        staged_count,
        unstaged_count,
        untracked_count,
        conflicted_count,
        head_subject,
    }
}

pub fn read_index_bytes(root: &Path, path: &str) -> Option<Vec<u8>> {
    run_git(root, &["show", &format!(":{path}")]).ok()
}

pub fn index_mode(root: &Path, path: &str) -> Option<String> {
    let out = run_git_str(root, &["ls-files", "--stage", "--", path]).ok()?;
    let first = out.lines().next()?;
    let mode = first.split_whitespace().next()?;
    if mode.len() == 6 && mode.chars().all(|c| c.is_ascii_digit()) {
        Some(mode.to_string())
    } else {
        None
    }
}

pub fn write_index_blob(
    root: &Path,
    path: &str,
    content: Option<&[u8]>,
    mode: Option<&str>,
) -> Result<(), String> {
    let Some(bytes) = content else {
        run_git(root, &["update-index", "--force-remove", "--", path])?;
        return Ok(());
    };

    let mut child = Command::new("git")
        .current_dir(root)
        .args(["hash-object", "-w", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn git hash-object: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(bytes)
            .map_err(|e| format!("failed to feed git hash-object: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("git hash-object failed: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let oid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let mode_str = mode
        .map(String::from)
        .or_else(|| index_mode(root, path))
        .unwrap_or_else(|| "100644".to_string());
    let cacheinfo = format!("{mode_str},{oid},{path}");
    run_git(root, &["update-index", "--add", "--cacheinfo", &cacheinfo])?;
    Ok(())
}

pub fn read_file_blobs(root: &Path, entry: &FileEntry) -> FileBlobs {
    let left_path = entry.old_path.as_deref().unwrap_or(&entry.path);
    let head_bytes = if entry.status == FileStatus::Untracked {
        None
    } else {
        run_git(root, &["show", &format!("HEAD:{left_path}")]).ok()
    };
    let index_bytes = read_index_bytes(root, &entry.path);
    let full = root.join(&entry.path);
    let worktree_bytes = std::fs::read(&full).ok();

    let is_binary = head_bytes.as_deref().is_some_and(is_binary_bytes)
        || index_bytes.as_deref().is_some_and(is_binary_bytes)
        || worktree_bytes.as_deref().is_some_and(is_binary_bytes);

    if is_binary {
        return FileBlobs {
            head: None,
            index: None,
            worktree: None,
            is_binary: true,
        };
    }

    FileBlobs {
        head: head_bytes.map(|b| String::from_utf8_lossy(&b).into_owned()),
        index: index_bytes.map(|b| String::from_utf8_lossy(&b).into_owned()),
        worktree: worktree_bytes.map(|b| String::from_utf8_lossy(&b).into_owned()),
        is_binary: false,
    }
}

/// Stage or unstage a single hunk directly into the Git index via blob
/// hashing, returning an undo snapshot.
pub fn stage_hunk_undoable(
    root: &Path,
    entry: &FileEntry,
    hunk: &Hunk,
    unstage: bool,
    opts: DiffOptions,
) -> Result<(String, UndoEntry), String> {
    if entry.stage == StageState::ReadOnly {
        return Err("read-only review: staging disabled".to_string());
    }
    let before_index = read_index_bytes(root, &entry.path);
    let before_mode = index_mode(root, &entry.path);

    if entry.stage == StageState::Untracked {
        if unstage {
            return Err(format!("{} is untracked", entry.path));
        }
        run_git(root, &["add", "--", &entry.path])?;
        let after_index = read_index_bytes(root, &entry.path);
        let msg = format!("Staged untracked file {}", entry.path);
        return Ok((
            msg.clone(),
            UndoEntry {
                description: msg,
                target: UndoTarget::GitIndexBlob {
                    path: entry.path.clone(),
                    before: before_index,
                    after: after_index,
                    before_mode,
                },
            },
        ));
    }

    let blobs = read_file_blobs(root, entry);
    if blobs.is_binary {
        return Err("hunk staging is not supported for binary files".to_string());
    }
    let head_text = blobs.head.as_deref().unwrap_or("");
    let index_text = blobs.index.as_deref().unwrap_or("");
    let worktree_text = blobs.worktree.as_deref().unwrap_or("");

    let updated = staging::apply_hunk_to_index_text(
        head_text,
        index_text,
        worktree_text,
        hunk,
        unstage,
        opts,
    )?;

    // If unstaging removed an added file completely back to empty when HEAD had no file,
    // remove it from the index; otherwise write the new blob.
    let remove_from_index = unstage && blobs.head.is_none() && updated.is_empty();
    let after_bytes = if remove_from_index {
        write_index_blob(root, &entry.path, None, None)?;
        None
    } else {
        let bytes = updated.into_bytes();
        write_index_blob(root, &entry.path, Some(&bytes), before_mode.as_deref())?;
        Some(bytes)
    };

    let msg = if unstage {
        format!("Unstaged hunk #{} in {}", hunk.index, entry.path)
    } else {
        format!("Staged hunk #{} in {}", hunk.index, entry.path)
    };
    Ok((
        msg.clone(),
        UndoEntry {
            description: msg,
            target: UndoTarget::GitIndexBlob {
                path: entry.path.clone(),
                before: before_index,
                after: after_bytes,
                before_mode,
            },
        },
    ))
}

pub fn toggle_stage_file_undoable(
    root: &Path,
    entry: &FileEntry,
) -> Result<(String, UndoEntry), String> {
    let before = read_index_bytes(root, &entry.path);
    let before_mode = index_mode(root, &entry.path);
    let msg = toggle_stage_file(root, entry)?;
    let after = read_index_bytes(root, &entry.path);
    Ok((
        msg.clone(),
        UndoEntry {
            description: msg,
            target: UndoTarget::GitIndexBlob {
                path: entry.path.clone(),
                before,
                after,
                before_mode,
            },
        },
    ))
}

/// Discard working-tree modifications for a tracked file back to HEAD/index.
pub fn discard_file(root: &Path, entry: &FileEntry) -> Result<(String, UndoEntry), String> {
    if entry.stage == StageState::ReadOnly {
        return Err("read-only review: discard disabled".to_string());
    }
    if entry.status == FileStatus::Untracked {
        return Err(format!(
            "{} is untracked (use delete_untracked instead)",
            entry.path
        ));
    }
    let full = root.join(&entry.path);
    let worktree_before = std::fs::read(&full).ok();
    let index_before = read_index_bytes(root, &entry.path);
    let index_before_mode = index_mode(root, &entry.path);

    // Prefer restoring from HEAD if the file is staged-only, else restore worktree from index.
    let touched_index = if entry.stage == StageState::Staged {
        if run_git(root, &["restore", "--staged", "--worktree", "--", &entry.path]).is_err() {
            run_git(root, &["checkout", "HEAD", "--", &entry.path])?;
        }
        true
    } else {
        if run_git(root, &["restore", "--worktree", "--", &entry.path]).is_err() {
            run_git(root, &["checkout", "--", &entry.path])?;
        }
        false
    };

    let worktree_after = std::fs::read(&full).ok();
    let msg = format!("Discarded changes in {}", entry.path);
    let target = if touched_index {
        let index_after = read_index_bytes(root, &entry.path);
        UndoTarget::GitBoth {
            path: entry.path.clone(),
            index_before,
            index_after,
            index_before_mode,
            worktree_before,
            worktree_after,
        }
    } else {
        UndoTarget::WorktreeFile {
            path: entry.path.clone(),
            before: worktree_before,
            after: worktree_after,
        }
    };
    Ok((msg.clone(), UndoEntry { description: msg, target }))
}

fn conflict_side_labels(root: &Path) -> (String, String) {
    let git_dir = run_git_str(root, &["rev-parse", "--git-dir"])
        .map(|s| {
            let p = PathBuf::from(s.trim());
            if p.is_absolute() {
                p
            } else {
                root.join(p)
            }
        })
        .unwrap_or_else(|_| root.join(".git"));

    let local = current_branch(root)
        .map(|b| format!("LOCAL ({b})"))
        .unwrap_or_else(|| "LOCAL (HEAD)".to_string());
    let remote = if git_dir.join("MERGE_HEAD").exists() {
        "REMOTE (MERGE_HEAD)".to_string()
    } else if git_dir.join("REBASE_HEAD").exists() || git_dir.join("rebase-merge").exists() {
        "REMOTE (REBASE)".to_string()
    } else if git_dir.join("CHERRY_PICK_HEAD").exists() {
        "REMOTE (CHERRY_PICK)".to_string()
    } else {
        "REMOTE".to_string()
    };
    (local, remote)
}

pub fn load_conflict(root: &Path, entry: &FileEntry) -> Result<ConflictBlobs, String> {
    let (base, b_bin) = read_git_object(root, &format!(":1:{}", entry.path));
    let (local, l_bin) = read_git_object(root, &format!(":2:{}", entry.path));
    let (remote, r_bin) = read_git_object(root, &format!(":3:{}", entry.path));
    let (worktree, w_bin) = read_file_lossy(&root.join(&entry.path));
    let (local_label, remote_label) = conflict_side_labels(root);

    Ok(ConflictBlobs {
        path: entry.path.clone(),
        base,
        local,
        remote,
        worktree,
        local_label,
        remote_label,
        is_binary: b_bin || l_bin || r_bin || w_bin,
    })
}

pub fn save_resolved_conflict(
    root: &Path,
    path: &str,
    content: &str,
    stage: bool,
) -> Result<String, String> {
    let full = root.join(path);
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create parent dir for {}: {e}", full.display()))?;
    }
    std::fs::write(&full, content)
        .map_err(|e| format!("failed to write {}: {e}", full.display()))?;
    if stage {
        run_git(root, &["add", "--", path])?;
        Ok(format!("Resolved and staged {path}"))
    } else {
        Ok(format!("Saved resolution to {path}"))
    }
}

fn git_dir_path(root: &Path) -> PathBuf {
    run_git_str(root, &["rev-parse", "--git-dir"])
        .map(|s| {
            let p = PathBuf::from(s.trim());
            if p.is_absolute() {
                p
            } else {
                root.join(p)
            }
        })
        .unwrap_or_else(|_| root.join(".git"))
}

fn has_in_progress_operation(root: &Path) -> bool {
    let gd = git_dir_path(root);
    gd.join("MERGE_HEAD").exists()
        || gd.join("REBASE_HEAD").exists()
        || gd.join("rebase-merge").exists()
        || gd.join("rebase-apply").exists()
        || gd.join("CHERRY_PICK_HEAD").exists()
        || gd.join("REVERT_HEAD").exists()
}

fn parse_track(raw: &str) -> (String, usize, usize) {
    let trimmed = raw.trim().trim_start_matches('[').trim_end_matches(']');
    if trimmed.is_empty() {
        return (String::new(), 0, 0);
    }
    if trimmed == "gone" {
        return ("gone".to_string(), 0, 0);
    }
    let mut parts = Vec::new();
    let mut ahead = 0usize;
    let mut behind = 0usize;
    for piece in trimmed.split(',') {
        let p = piece.trim();
        if let Some(n) = p.strip_prefix("ahead ") {
            ahead = n.trim().parse().unwrap_or(0);
            parts.push(format!("↑{}", n.trim()));
        } else if let Some(n) = p.strip_prefix("behind ") {
            behind = n.trim().parse().unwrap_or(0);
            parts.push(format!("↓{}", n.trim()));
        }
    }
    (parts.join(" "), ahead, behind)
}

/// List local and remote branches (matches `diffbandit.nvim`'s `for-each-ref`
/// ordering: current branch first, then locals alphabetically, then remotes).
pub fn list_branches(root: &Path) -> Result<Vec<BranchInfo>, String> {
    let out = run_git_str(
        root,
        &[
            "for-each-ref",
            "--format=%(HEAD)%09%(refname)%09%(refname:short)%09%(objectname:short)%09%(committerdate:unix)%09%(authorname)%09%(upstream:short)%09%(upstream:track)%09%(contents:subject)",
            "refs/heads",
            "refs/remotes",
        ],
    )?;
    let mut branches = Vec::new();
    for line in out.lines() {
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 4 {
            continue;
        }
        let is_current = parts[0].trim() == "*";
        let refname = parts[1].to_string();
        let name = parts[2].to_string();
        if name.is_empty() || name.ends_with("/HEAD") {
            continue;
        }
        let is_remote = refname.starts_with("refs/remotes/");
        let short_hash = parts[3].to_string();
        let age = parts
            .get(4)
            .and_then(|s| s.trim().parse::<i64>().ok())
            .map(compact_age_from_unix)
            .unwrap_or_default();
        let author = parts.get(5).copied().unwrap_or("").trim().to_string();
        let upstream = parts
            .get(6)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(String::from);
        let (track, ahead_upstream, behind_upstream) = parts
            .get(7)
            .map(|s| parse_track(s))
            .unwrap_or_else(|| (String::new(), 0, 0));
        let subject = parts.get(8).copied().unwrap_or("").to_string();
        branches.push(BranchInfo {
            name,
            refname,
            short_hash,
            age,
            author,
            upstream,
            track,
            ahead_upstream,
            behind_upstream,
            subject,
            is_current,
            is_remote,
        });
    }
    branches.sort_by(|a, b| {
        b.is_current
            .cmp(&a.is_current)
            .then_with(|| a.is_remote.cmp(&b.is_remote))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(branches)
}

fn ref_exists(root: &Path, rev: &str) -> bool {
    run_git(root, &["rev-parse", "--verify", "--quiet", &format!("{rev}^{{commit}}")]).is_ok()
}

/// Resolve the repository's default/trunk branch (matching `diffbandit.nvim`'s
/// `git.default_branch`: prefer local `main`/`master` when present, else `origin/HEAD`).
fn default_branch_ref(root: &Path) -> String {
    if let Ok(sym) = run_git_str(root, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]) {
        let sym = sym.trim();
        if let Some(short_local) = sym.strip_prefix("origin/") {
            if ref_exists(root, short_local) {
                return short_local.to_string();
            }
        }
        if !sym.is_empty() && ref_exists(root, sym) {
            return sym.to_string();
        }
    }
    for cand in ["main", "master", "origin/main", "origin/master"] {
        if ref_exists(root, cand) {
            return cand.to_string();
        }
    }
    current_branch(root).unwrap_or_else(|| "HEAD".to_string())
}

fn parse_commit_records(out: &str) -> Vec<CommitInfo> {
    let mut commits = Vec::new();
    for rec in out.split('\x1e') {
        let rec = rec.trim_matches('\n');
        if rec.is_empty() {
            continue;
        }
        let parts: Vec<&str> = rec.split('\x1f').collect();
        if parts.len() < 7 {
            continue;
        }
        let parents: Vec<String> = parts[2]
            .split_whitespace()
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        let age = parts[3]
            .trim()
            .parse::<i64>()
            .map(compact_age_from_unix)
            .unwrap_or_default();
        let refs = parse_refs_list(parts[5]);
        let is_head = refs.iter().any(|r| r == "HEAD" || r.starts_with("HEAD -> "));
        commits.push(CommitInfo {
            hash: parts[0].to_string(),
            short_hash: parts[1].to_string(),
            parents,
            age,
            author: parts[4].to_string(),
            refs,
            is_head,
            subject: parts[6].to_string(),
        });
    }
    commits
}

/// Inspect one branch's origin (merge-base fork point), ahead/behind divergence
/// against trunk or upstream, mini-DAG commits for the Kitty Bezier fork diagram,
/// and changed files since the fork point.
pub fn branch_details(root: &Path, branch: &BranchInfo) -> Result<crate::BranchDetails, String> {
    let default_ref = default_branch_ref(root);
    let base_ref = if branch.name == default_ref {
        if let Some(ref up) = branch.upstream {
            if ref_exists(root, up) {
                up.clone()
            } else {
                default_ref.clone()
            }
        } else {
            default_ref.clone()
        }
    } else if branch.is_remote {
        // For `origin/main`, compare against local `main` if it exists; else default_ref.
        let stripped = branch
            .name
            .split_once('/')
            .map(|(_, rest)| rest)
            .unwrap_or(&branch.name);
        if stripped != branch.name && ref_exists(root, stripped) {
            stripped.to_string()
        } else {
            default_ref.clone()
        }
    } else {
        default_ref.clone()
    };

    let merge_base_hash = run_git_str(root, &["merge-base", &base_ref, &branch.name])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let (mut behind_base, mut ahead_base) = (0usize, 0usize);
    if branch.name != base_ref {
        if let Ok(lr) = run_git_str(
            root,
            &[
                "rev-list",
                "--left-right",
                "--count",
                &format!("{base_ref}...{}", branch.name),
            ],
        ) {
            let mut nums = lr.split_whitespace();
            behind_base = nums.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            ahead_base = nums.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        }
    }

    let (merge_base_short, merge_base_age, merge_base_subject) =
        if let Some(ref mb) = merge_base_hash {
            if let Ok(meta) = run_git_str(
                root,
                &["show", "--no-patch", "--format=%h%x1f%at%x1f%s", mb],
            ) {
                let parts: Vec<&str> = meta.trim_end_matches('\n').splitn(3, '\x1f').collect();
                let sh = parts.first().map(|s| s.to_string());
                let age = parts
                    .get(1)
                    .and_then(|s| s.trim().parse::<i64>().ok())
                    .map(compact_age_from_unix)
                    .unwrap_or_default();
                let subj = parts.get(2).copied().unwrap_or("").to_string();
                (sh, age, subj)
            } else {
                (None, String::new(), String::new())
            }
        } else {
            (None, String::new(), String::new())
        };

    let is_merged = branch.name != base_ref && merge_base_hash.is_some() && ahead_base == 0;

    // Mini-DAG of branch + base_ref converging cleanly into their exact
    // merge-base fork point (excluding all ancestors below merge-base via `^@`).
    let mut log_args: Vec<String> = vec![
        "log".to_string(),
        "--topo-order".to_string(),
        "-n14".to_string(),
        "--format=%H%x1f%h%x1f%P%x1f%at%x1f%an%x1f%D%x1f%s%x1e".to_string(),
        branch.name.clone(),
    ];
    if branch.name != base_ref {
        log_args.push(base_ref.clone());
        if let Some(ref mb) = merge_base_hash {
            if ref_exists(root, &format!("{mb}^1")) {
                log_args.push("--not".to_string());
                log_args.push(format!("{mb}^@"));
            }
        }
    }
    let log_arg_refs: Vec<&str> = log_args.iter().map(String::as_str).collect();
    let divergence_commits = run_git_str(root, &log_arg_refs)
        .map(|s| parse_commit_records(&s))
        .unwrap_or_default();

    // Changed files introduced on `branch` relative to `merge_base` (matches `base...branch`).
    let changed_files = if let Some(ref mb) = merge_base_hash {
        if branch.name != base_ref && ahead_base > 0 {
            let status_bytes = run_git(
                root,
                &["diff", "--name-status", "-z", "-M", mb, &branch.name],
            )
            .unwrap_or_default();
            let status_entries = parse_name_status_z(&status_bytes);
            let numstat_str =
                run_git_str(root, &["diff", "--numstat", "-M", mb, &branch.name])
                    .unwrap_or_default();
            let mut num_by_path: std::collections::HashMap<String, (usize, usize, bool)> =
                std::collections::HashMap::new();
            for line in numstat_str.lines() {
                let cols: Vec<&str> = line.split('\t').collect();
                if cols.len() >= 3 {
                    let is_bin = cols[0] == "-" || cols[1] == "-";
                    let add = cols[0].parse::<usize>().unwrap_or(0);
                    let del = cols[1].parse::<usize>().unwrap_or(0);
                    num_by_path.insert(cols[2].to_string(), (add, del, is_bin));
                }
            }
            status_entries
                .into_iter()
                .map(|e| {
                    let (added, removed, is_binary) =
                        num_by_path.get(&e.path).copied().unwrap_or((0, 0, false));
                    CommitFileStat {
                        status: e.status.code(),
                        path: e.path,
                        old_path: e.old_path,
                        added,
                        removed,
                        is_binary,
                    }
                })
                .collect()
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    Ok(crate::BranchDetails {
        name: branch.name.clone(),
        is_current: branch.is_current,
        is_remote: branch.is_remote,
        upstream: branch.upstream.clone(),
        ahead_upstream: branch.ahead_upstream,
        behind_upstream: branch.behind_upstream,
        base_ref,
        merge_base_hash,
        merge_base_short,
        merge_base_subject,
        merge_base_age,
        ahead_base,
        behind_base,
        is_merged,
        divergence_commits,
        changed_files,
    })
}

pub fn checkout_branch(root: &Path, name: &str, is_remote: bool) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("branch name is required".to_string());
    }
    if has_in_progress_operation(root) {
        return Err("cannot switch branches while a Git merge/rebase is in progress".to_string());
    }
    if is_remote {
        run_git(root, &["switch", "--track", name])?;
        Ok(format!("Switched to tracking branch for {name}"))
    } else {
        run_git(root, &["switch", name])?;
        Ok(format!("Switched to branch {name}"))
    }
}

pub fn create_branch(root: &Path, name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("branch name cannot be empty".to_string());
    }
    if has_in_progress_operation(root) {
        return Err("cannot create/switch branch while a Git merge/rebase is in progress".to_string());
    }
    run_git(root, &["switch", "-c", name])?;
    Ok(format!("Created and switched to branch {name}"))
}

pub fn delete_branch(root: &Path, name: &str, force: bool) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("branch name is required".to_string());
    }
    if current_branch(root).as_deref() == Some(name) {
        return Err(format!("cannot delete currently checked-out branch {name}"));
    }
    let flag = if force { "-D" } else { "-d" };
    run_git(root, &["branch", flag, name])?;
    Ok(format!("Deleted branch {name}"))
}

pub fn merge_branch(root: &Path, name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("branch name is required".to_string());
    }
    if current_branch(root).as_deref() == Some(name) {
        return Err(format!("cannot merge {name} into itself"));
    }
    let out = Command::new("git")
        .current_dir(root)
        .args(["merge", name])
        .output()
        .map_err(|e| format!("failed to run git merge: {e}"))?;
    if out.status.success() {
        let first = String::from_utf8_lossy(&out.stdout)
            .lines()
            .next()
            .unwrap_or("merged")
            .trim()
            .to_string();
        Ok(format!("Merged {name}: {first}"))
    } else {
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stdout.contains("CONFLICT") || stderr.contains("CONFLICT") {
            Ok(format!(
                "Merged {name} with conflicts — select conflicted file to resolve in 3-way merge"
            ))
        } else {
            let msg = stderr.trim();
            Err(if msg.is_empty() {
                stdout.trim().to_string()
            } else {
                msg.to_string()
            })
        }
    }
}

fn parse_stash_branch_and_message(raw: &str) -> (String, String) {
    let trimmed = raw.trim();
    for prefix in ["WIP on ", "On "] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            if let Some((br, msg)) = rest.split_once(": ") {
                return (br.trim().to_string(), msg.trim().to_string());
            }
        }
    }
    (String::new(), trimmed.to_string())
}

pub fn list_stashes(root: &Path) -> Result<Vec<StashInfo>, String> {
    let out = run_git_str(root, &["stash", "list", "--format=%gd%x09%H%x09%h%x09%at%x09%gs"])?;
    let mut stashes = Vec::new();
    for line in out.lines() {
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 5 {
            continue;
        }
        let age = parts[3]
            .trim()
            .parse::<i64>()
            .map(compact_age_from_unix)
            .unwrap_or_default();
        let (branch, message) = parse_stash_branch_and_message(parts[4]);
        stashes.push(StashInfo {
            reference: parts[0].to_string(),
            hash: parts[1].to_string(),
            short_hash: parts[2].to_string(),
            branch,
            age,
            message,
        });
    }
    Ok(stashes)
}

pub fn stash_details(root: &Path, stash: &StashInfo) -> Result<crate::StashDetails, String> {
    let meta = run_git_str(
        root,
        &[
            "show",
            "--no-patch",
            "--format=%H%x1f%h%x1f%an%x1f%ai",
            &stash.reference,
        ],
    )?;
    let parts: Vec<&str> = meta.trim_end_matches('\n').splitn(4, '\x1f').collect();
    let hash = parts
        .first()
        .copied()
        .unwrap_or(&stash.hash)
        .to_string();
    let short_hash = parts
        .get(1)
        .copied()
        .unwrap_or(&stash.short_hash)
        .to_string();
    let author = parts.get(2).copied().unwrap_or("").to_string();
    let date = parts.get(3).copied().unwrap_or("").to_string();

    let parent_ref = format!("{}^1", stash.reference);
    let (parent_short, parent_subject) = run_git_str(
        root,
        &["show", "--no-patch", "--format=%h%x1f%s", &parent_ref],
    )
    .ok()
    .map(|s| {
        let p: Vec<&str> = s.trim_end_matches('\n').splitn(2, '\x1f').collect();
        (
            p.first().copied().unwrap_or("").to_string(),
            p.get(1).copied().unwrap_or("").to_string(),
        )
    })
    .unwrap_or_default();

    // Tracked changes relative to base commit `stash@{N}^1`.
    let status_bytes = run_git(
        root,
        &["diff", "--name-status", "-z", "-M", &parent_ref, &stash.reference],
    )
    .unwrap_or_default();
    let status_entries = parse_name_status_z(&status_bytes);

    let numstat_str = run_git_str(
        root,
        &["diff", "--numstat", "-M", &parent_ref, &stash.reference],
    )
    .unwrap_or_default();
    let mut num_by_path: std::collections::HashMap<String, (usize, usize, bool)> =
        std::collections::HashMap::new();
    for line in numstat_str.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() >= 3 {
            let is_bin = cols[0] == "-" || cols[1] == "-";
            let add = cols[0].parse::<usize>().unwrap_or(0);
            let del = cols[1].parse::<usize>().unwrap_or(0);
            num_by_path.insert(cols[2].to_string(), (add, del, is_bin));
        }
    }

    let mut files: Vec<CommitFileStat> = status_entries
        .into_iter()
        .map(|e| {
            let (added, removed, is_binary) =
                num_by_path.get(&e.path).copied().unwrap_or((0, 0, false));
            CommitFileStat {
                status: e.status.code(),
                path: e.path,
                old_path: e.old_path,
                added,
                removed,
                is_binary,
            }
        })
        .collect();

    // Also include untracked files saved in `stash@{N}^3` when created with `-u`.
    let untracked_ref = format!("{}^3", stash.reference);
    if ref_exists(root, &untracked_ref) {
        if let Ok(u_out) = run_git_str(root, &["ls-tree", "-r", "--name-only", &untracked_ref]) {
            for upath in u_out.lines().filter(|l| !l.is_empty()) {
                if !files.iter().any(|f| f.path == upath) {
                    let (text, is_binary) =
                        read_git_object(root, &format!("{untracked_ref}:{upath}"));
                    let added = if is_binary { 0 } else { text.lines().count() };
                    files.push(CommitFileStat {
                        status: '?',
                        path: upath.to_string(),
                        old_path: None,
                        added,
                        removed: 0,
                        is_binary,
                    });
                }
            }
        }
    }

    Ok(crate::StashDetails {
        reference: stash.reference.clone(),
        hash,
        short_hash,
        branch: stash.branch.clone(),
        author,
        date,
        message: stash.message.clone(),
        parent_short,
        parent_subject,
        files,
    })
}

pub fn stash_push(root: &Path, message: &str, include_untracked: bool) -> Result<String, String> {
    let mut args = vec!["stash", "push"];
    if include_untracked {
        args.push("-u");
    }
    let msg = message.trim();
    if !msg.is_empty() {
        args.push("-m");
        args.push(msg);
    }
    let out = run_git_str(root, &args)?;
    let first = out.lines().next().unwrap_or("Saved stash").trim();
    Ok(first.to_string())
}

pub fn stash_apply(root: &Path, reference: &str) -> Result<String, String> {
    run_git(root, &["stash", "apply", reference])?;
    Ok(format!("Applied {reference}"))
}

pub fn stash_pop(root: &Path, reference: &str) -> Result<String, String> {
    run_git(root, &["stash", "pop", reference])?;
    Ok(format!("Popped {reference}"))
}

pub fn stash_drop(root: &Path, reference: &str) -> Result<String, String> {
    run_git(root, &["stash", "drop", reference])?;
    Ok(format!("Dropped {reference}"))
}

pub fn fetch(root: &Path) -> Result<String, String> {
    run_git(root, &["fetch", "--prune"])?;
    Ok("Fetched remotes (--prune)".to_string())
}

pub fn pull(root: &Path) -> Result<String, String> {
    let out = run_git_str(root, &["pull"])?;
    let first = out.lines().next().unwrap_or("Pulled from upstream").trim();
    Ok(format!("Pull: {first}"))
}

pub fn push(root: &Path) -> Result<String, String> {
    // If current branch has no upstream configured yet, set upstream to `origin`
    // automatically when an `origin` remote exists (matches lazygit ergonomics).
    let has_upstream = run_git(
        root,
        &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
    )
    .is_ok();
    if has_upstream {
        run_git(root, &["push"])?;
        Ok("Pushed to upstream".to_string())
    } else if let Some(branch) = current_branch(root) {
        let remotes = run_git_str(root, &["remote"]).unwrap_or_default();
        let target_remote = if remotes.lines().any(|r| r.trim() == "origin") {
            Some("origin".to_string())
        } else {
            remotes
                .lines()
                .map(str::trim)
                .find(|r| !r.is_empty())
                .map(String::from)
        };
        if let Some(remote) = target_remote {
            run_git(root, &["push", "-u", &remote, &branch])?;
            Ok(format!("Pushed {branch} -> {remote}/{branch} (upstream set)"))
        } else {
            Err("no Git remote configured".to_string())
        }
    } else {
        Err("cannot push from detached HEAD".to_string())
    }
}
