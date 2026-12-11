//! Jujutsu (`jj`) CLI backend.

use std::path::Path;
use std::process::Command;

use crate::undo::{UndoEntry, UndoTarget};
use crate::{
    is_binary_bytes, read_file_lossy, BranchInfo, CommitDetails, CommitFileStat, CommitInfo,
    ConflictBlobs, DiffScope, FileBlobs, FileEntry, FileStatus, LoadedDiff, RepoSummary,
    StageState,
};

pub fn is_available() -> bool {
    Command::new("jj")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn run_jj(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("jj")
        .current_dir(root)
        .args(["--no-pager", "--color=never"])
        .args(args)
        .output()
        .map_err(|e| format!("failed to run jj: {e}"))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            format!("jj {:?} exited with {}", args, out.status)
        } else {
            stderr
        })
    }
}

fn run_jj_str(root: &Path, args: &[&str]) -> Result<String, String> {
    let bytes = run_jj(root, args)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn current_summary(root: &Path) -> Option<String> {
    run_jj_str(
        root,
        &[
            "log",
            "-r",
            "@",
            "--no-graph",
            "-T",
            "change_id.shortest(8) ++ if(bookmarks, \" \" ++ bookmarks.join(\",\"), \"\")",
        ],
    )
    .ok()
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty())
}

fn parse_summary(text: &str, read_only: bool) -> Vec<FileEntry> {
    let mut entries = Vec::new();
    for line in text.lines() {
        let mut chars = line.chars();
        let Some(code) = chars.next() else { continue };
        if chars.next() != Some(' ') {
            continue;
        }
        let path = chars.as_str().trim().to_string();
        if path.is_empty() {
            continue;
        }
        let status = match code {
            'A' => FileStatus::Added,
            'D' => FileStatus::Deleted,
            'R' | 'C' => FileStatus::Renamed,
            _ => FileStatus::Modified,
        };
        entries.push(FileEntry {
            path,
            old_path: None,
            status,
            stage: if read_only {
                StageState::ReadOnly
            } else {
                StageState::Unstaged
            },
        });
    }
    entries
}

pub fn list_entries(root: &Path, scope: &DiffScope) -> Result<Vec<FileEntry>, String> {
    match scope {
        DiffScope::WorkingTree => {
            let out = run_jj_str(root, &["diff", "--summary", "-r", "@"])?;
            Ok(parse_summary(&out, false))
        }
        DiffScope::Staged => {
            let out = run_jj_str(root, &["diff", "--summary", "-r", "@-"])?;
            Ok(parse_summary(&out, true))
        }
        DiffScope::Compare { base, .. } => {
            let from = base.as_deref().unwrap_or("trunk()");
            let out = run_jj_str(root, &["diff", "--summary", "--from", from, "--to", "@"])?;
            Ok(parse_summary(&out, false))
        }
        DiffScope::Range { left, right, .. } => {
            let out = run_jj_str(root, &["diff", "--summary", "--from", left, "--to", right])?;
            Ok(parse_summary(&out, true))
        }
        DiffScope::Commit(rev) => {
            let out = run_jj_str(root, &["diff", "--summary", "-r", rev])?;
            Ok(parse_summary(&out, true))
        }
        DiffScope::Files { .. } => Ok(Vec::new()),
    }
}

fn jj_file_show(root: &Path, rev: &str, path: &str) -> (String, bool) {
    match run_jj(root, &["file", "show", "-r", rev, path]) {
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

pub fn load_diff(root: &Path, scope: &DiffScope, entry: &FileEntry) -> Result<LoadedDiff, String> {
    match scope {
        DiffScope::WorkingTree => {
            let (left_text, lb) = jj_file_show(root, "@-", &entry.path);
            let full = root.join(&entry.path);
            let (right_text, rb) = if entry.status == FileStatus::Deleted {
                (String::new(), false)
            } else {
                read_file_lossy(&full)
            };
            Ok(LoadedDiff {
                left_text,
                right_text,
                left_label: format!("@-  {}", entry.path),
                right_label: format!("@  {}", entry.path),
                editable_path: full.exists().then_some(full),
                is_binary: lb || rb,
            })
        }
        DiffScope::Staged => {
            let (left_text, lb) = jj_file_show(root, "@--", &entry.path);
            let (right_text, rb) = jj_file_show(root, "@-", &entry.path);
            Ok(LoadedDiff {
                left_text,
                right_text,
                left_label: format!("@--  {}", entry.path),
                right_label: format!("@-  {}", entry.path),
                editable_path: None,
                is_binary: lb || rb,
            })
        }
        DiffScope::Compare { base, .. } => {
            let from = base.as_deref().unwrap_or("trunk()");
            let (left_text, lb) = jj_file_show(root, from, &entry.path);
            let full = root.join(&entry.path);
            let (right_text, rb) = read_file_lossy(&full);
            Ok(LoadedDiff {
                left_text,
                right_text,
                left_label: format!("{from}  {}", entry.path),
                right_label: format!("@  {}", entry.path),
                editable_path: full.exists().then_some(full),
                is_binary: lb || rb,
            })
        }
        DiffScope::Range { left, right, .. } => {
            let (left_text, lb) = jj_file_show(root, left, &entry.path);
            let (right_text, rb) = jj_file_show(root, right, &entry.path);
            Ok(LoadedDiff {
                left_text,
                right_text,
                left_label: format!("{left}  {}", entry.path),
                right_label: format!("{right}  {}", entry.path),
                editable_path: None,
                is_binary: lb || rb,
            })
        }
        DiffScope::Commit(rev) => {
            let parent = format!("{rev}-");
            let (left_text, lb) = jj_file_show(root, &parent, &entry.path);
            let (right_text, rb) = jj_file_show(root, rev, &entry.path);
            Ok(LoadedDiff {
                left_text,
                right_text,
                left_label: format!("{parent}  {}", entry.path),
                right_label: format!("{rev}  {}", entry.path),
                editable_path: None,
                is_binary: lb || rb,
            })
        }
        DiffScope::Files { .. } => Err("file scope handled at repo level".to_string()),
    }
}

pub fn list_commits(root: &Path, limit: usize) -> Result<Vec<CommitInfo>, String> {
    let lim = limit.to_string();
    let tmpl = r#"change_id.shortest(8) ++ "\x1f" ++ commit_id.shortest(8) ++ "\x1f" ++ parents.map(|p| p.change_id().shortest(8)).join(" ") ++ "\x1f" ++ committer.timestamp().ago() ++ "\x1f" ++ author.name() ++ "\x1f" ++ bookmarks.join(",") ++ "\x1f" ++ if(current_working_copy, "1", "0") ++ "\x1f" ++ description.first_line() ++ "\x1e""#;
    let out = run_jj_str(root, &["log", "-n", &lim, "--no-graph", "-T", tmpl])?;
    let mut commits = Vec::new();
    for rec in out.split('\x1e') {
        let rec = rec.trim_matches('\n');
        if rec.is_empty() {
            continue;
        }
        let parts: Vec<&str> = rec.split('\x1f').collect();
        if parts.len() < 8 {
            continue;
        }
        let parents: Vec<String> = parts[2]
            .split_whitespace()
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        let refs: Vec<String> = parts[5]
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        let is_head = parts[6].trim() == "1";
        commits.push(CommitInfo {
            hash: parts[0].to_string(),
            short_hash: parts[0].to_string(),
            parents,
            age: parts[3].to_string(),
            author: parts[4].to_string(),
            refs,
            is_head,
            subject: if parts[7].is_empty() {
                "(no description)".to_string()
            } else {
                parts[7].to_string()
            },
        });
    }
    Ok(commits)
}

pub fn commit_details(root: &Path, rev: &str) -> Result<CommitDetails, String> {
    let tmpl = r#"change_id.shortest(12) ++ "\x1f" ++ commit_id.shortest(12) ++ "\x1f" ++ parents.map(|p| p.change_id().shortest(8)).join(" ") ++ "\x1f" ++ bookmarks.join(",") ++ "\x1f" ++ author.name() ++ "\x1f" ++ author.email() ++ "\x1f" ++ author.timestamp() ++ "\x1f" ++ description"#;
    let meta = run_jj_str(root, &["log", "-r", rev, "--no-graph", "-T", tmpl])?;
    let parts: Vec<&str> = meta.splitn(8, '\x1f').collect();
    if parts.len() < 8 {
        return Err(format!("unable to parse jj commit details for {rev}"));
    }
    let entries = list_entries(root, &DiffScope::Commit(rev.to_string())).unwrap_or_default();
    let files = entries
        .into_iter()
        .map(|e| CommitFileStat {
            status: e.status.code(),
            path: e.path,
            old_path: e.old_path,
            added: 0,
            removed: 0,
            is_binary: false,
        })
        .collect();
    Ok(CommitDetails {
        hash: parts[0].to_string(),
        short_hash: parts[1].to_string(),
        parents: parts[2]
            .split_whitespace()
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect(),
        refs: parts[3]
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect(),
        author: parts[4].to_string(),
        author_email: parts[5].to_string(),
        author_date: parts[6].to_string(),
        committer: parts[4].to_string(),
        committer_email: parts[5].to_string(),
        committer_date: parts[6].to_string(),
        message_lines: parts[7]
            .trim_end_matches('\n')
            .lines()
            .map(String::from)
            .collect(),
        files,
    })
}

pub fn toggle_stage_file(root: &Path, entry: &FileEntry) -> Result<String, String> {
    run_jj(root, &["squash", &entry.path])?;
    Ok(format!("Squashed {} into @-", entry.path))
}

pub fn commit(root: &Path, message: &str, amend: bool) -> Result<String, String> {
    if amend {
        run_jj(root, &["describe", "-r", "@-", "-m", message])?;
        Ok("Updated @- description".to_string())
    } else {
        run_jj(root, &["commit", "-m", message])?;
        Ok("Committed @ with jj".to_string())
    }
}

pub fn head_commit_message(root: &Path) -> Result<String, String> {
    let msg = run_jj_str(root, &["log", "-r", "@-", "--no-graph", "-T", "description"])?;
    Ok(msg.trim_end_matches('\n').to_string())
}

pub fn summary(root: &Path) -> RepoSummary {
    let branch = current_summary(root).unwrap_or_else(|| "@".to_string());
    let head_subject = run_jj_str(
        root,
        &[
            "log",
            "-r",
            "@",
            "--no-graph",
            "-T",
            "description.first_line()",
        ],
    )
    .ok()
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty());

    let mut unstaged_count = 0;
    let mut conflicted_count = 0;
    if let Ok(entries) = list_entries(root, &DiffScope::WorkingTree) {
        unstaged_count = entries.len();
    }
    if let Ok(out) = run_jj_str(root, &["resolve", "--list"]) {
        conflicted_count = out.lines().filter(|l| !l.trim().is_empty()).count();
    }

    RepoSummary {
        branch,
        upstream: None,
        ahead: 0,
        behind: 0,
        staged_count: 0,
        unstaged_count,
        untracked_count: 0,
        conflicted_count,
        head_subject,
    }
}

pub fn read_file_blobs(root: &Path, entry: &FileEntry) -> FileBlobs {
    let (parent_text, p_bin) = jj_file_show(root, "@-", &entry.path);
    let full = root.join(&entry.path);
    let (wt_text, w_bin) = read_file_lossy(&full);
    if p_bin || w_bin {
        return FileBlobs {
            head: None,
            index: None,
            worktree: None,
            is_binary: true,
        };
    }
    let parent_opt = (!parent_text.is_empty() || entry.status != FileStatus::Added).then_some(parent_text);
    FileBlobs {
        head: parent_opt.clone(),
        index: parent_opt,
        worktree: full.exists().then_some(wt_text),
        is_binary: false,
    }
}

pub fn discard_file(root: &Path, entry: &FileEntry) -> Result<(String, UndoEntry), String> {
    let full = root.join(&entry.path);
    let before = std::fs::read(&full).ok();
    run_jj(root, &["restore", &entry.path])?;
    let after = std::fs::read(&full).ok();
    let msg = format!("Restored {} with jj", entry.path);
    Ok((
        msg.clone(),
        UndoEntry {
            description: msg,
            target: UndoTarget::WorktreeFile {
                path: entry.path.clone(),
                before,
                after,
            },
        },
    ))
}

/// Parse standard jj diff-style or git-style conflict markers in `worktree`
/// into `(base, local, remote)` strings. Falls back to `(parent, worktree, worktree)`
/// if no markers are recognized.
pub fn parse_conflict_markers(text: &str) -> Option<(String, String, String)> {
    let mut base = String::new();
    let mut local = String::new();
    let mut remote = String::new();
    let mut found = false;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        Common,
        JjDiff,
        JjSide(usize),
        GitLocal,
        GitBase,
        GitRemote,
    }

    let mut mode = Mode::Common;
    let mut jj_side_idx = 0usize;

    for raw_line in text.split_inclusive('\n') {
        let trimmed = raw_line.trim_end_matches(['\r', '\n']);
        if trimmed.starts_with("<<<<<<<") {
            found = true;
            jj_side_idx = 0;
            mode = if trimmed.contains("Conflict") {
                Mode::JjSide(0)
            } else {
                Mode::GitLocal
            };
            continue;
        }
        if trimmed.starts_with(">>>>>>>") && mode != Mode::Common {
            mode = Mode::Common;
            continue;
        }
        match mode {
            Mode::Common => {
                base.push_str(raw_line);
                local.push_str(raw_line);
                remote.push_str(raw_line);
            }
            Mode::GitLocal => {
                if trimmed.starts_with("|||||||") {
                    mode = Mode::GitBase;
                } else if trimmed.starts_with("=======") {
                    mode = Mode::GitRemote;
                } else {
                    local.push_str(raw_line);
                }
            }
            Mode::GitBase => {
                if trimmed.starts_with("=======") {
                    mode = Mode::GitRemote;
                } else {
                    base.push_str(raw_line);
                }
            }
            Mode::GitRemote => {
                remote.push_str(raw_line);
            }
            Mode::JjSide(side) => {
                if trimmed.starts_with("%%%%%%%") {
                    mode = Mode::JjDiff;
                } else if trimmed.starts_with("+++++++") {
                    jj_side_idx += 1;
                    mode = Mode::JjSide(jj_side_idx);
                } else if trimmed.starts_with("-------") {
                    mode = Mode::JjSide(99); // base snapshot
                } else if side == 99 {
                    base.push_str(raw_line);
                } else if side <= 1 {
                    local.push_str(raw_line);
                } else {
                    remote.push_str(raw_line);
                }
            }
            Mode::JjDiff => {
                if trimmed.starts_with("+++++++") {
                    jj_side_idx += 1;
                    mode = Mode::JjSide(jj_side_idx);
                } else if trimmed.starts_with("-------") {
                    mode = Mode::JjSide(99);
                } else if let Some(rest) = raw_line.strip_prefix('-') {
                    base.push_str(rest);
                    remote.push_str(rest);
                } else if let Some(rest) = raw_line.strip_prefix('+') {
                    local.push_str(rest);
                } else if let Some(rest) = raw_line.strip_prefix(' ') {
                    base.push_str(rest);
                    local.push_str(rest);
                    remote.push_str(rest);
                }
            }
        }
    }

    found.then_some((base, local, remote))
}

pub fn load_conflict(root: &Path, entry: &FileEntry) -> Result<ConflictBlobs, String> {
    let full = root.join(&entry.path);
    let (worktree, is_binary) = read_file_lossy(&full);
    if is_binary {
        return Ok(ConflictBlobs {
            path: entry.path.clone(),
            base: String::new(),
            local: String::new(),
            remote: String::new(),
            worktree,
            local_label: "LOCAL (@)".to_string(),
            remote_label: "REMOTE".to_string(),
            is_binary: true,
        });
    }
    let (base, local, remote) = parse_conflict_markers(&worktree).unwrap_or_else(|| {
        let (parent, _) = jj_file_show(root, "@-", &entry.path);
        (parent, worktree.clone(), worktree.clone())
    });
    Ok(ConflictBlobs {
        path: entry.path.clone(),
        base,
        local,
        remote,
        worktree,
        local_label: "LOCAL (side 1)".to_string(),
        remote_label: "REMOTE (side 2)".to_string(),
        is_binary: false,
    })
}

pub fn save_resolved_conflict(root: &Path, path: &str, content: &str) -> Result<String, String> {
    let full = root.join(path);
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create parent dir for {}: {e}", full.display()))?;
    }
    std::fs::write(&full, content)
        .map_err(|e| format!("failed to write {}: {e}", full.display()))?;
    Ok(format!("Saved resolution to {path}"))
}

pub fn list_bookmarks(root: &Path) -> Result<Vec<BranchInfo>, String> {
    let out = run_jj_str(
        root,
        &[
            "bookmark",
            "list",
            "-T",
            "name ++ \"\\t\" ++ if(remote, remote, \"\") ++ \"\\t\" ++ if(normal_target, normal_target.change_id().shortest(8), \"\") ++ \"\\t\" ++ if(normal_target, normal_target.description().first_line(), \"\") ++ \"\\n\"",
        ],
    )?;
    let mut out_list = Vec::new();
    for line in out.lines() {
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.is_empty() || parts[0].is_empty() {
            continue;
        }
        let remote = parts.get(1).copied().unwrap_or("").trim();
        let is_remote = !remote.is_empty();
        let name = if is_remote {
            format!("{}@{remote}", parts[0])
        } else {
            parts[0].to_string()
        };
        out_list.push(BranchInfo {
            refname: name.clone(),
            name,
            short_hash: parts.get(2).copied().unwrap_or("").to_string(),
            age: String::new(),
            author: String::new(),
            upstream: None,
            track: String::new(),
            ahead_upstream: 0,
            behind_upstream: 0,
            subject: parts.get(3).copied().unwrap_or("").to_string(),
            is_current: false,
            is_remote,
        });
    }
    Ok(out_list)
}

pub fn branch_details(root: &Path, branch: &BranchInfo) -> Result<crate::BranchDetails, String> {
    let divergence_commits = list_commits(root, 12).unwrap_or_default();
    Ok(crate::BranchDetails {
        name: branch.name.clone(),
        is_current: branch.is_current,
        is_remote: branch.is_remote,
        upstream: branch.upstream.clone(),
        ahead_upstream: 0,
        behind_upstream: 0,
        base_ref: "trunk()".to_string(),
        merge_base_hash: None,
        merge_base_short: None,
        merge_base_subject: String::new(),
        merge_base_age: String::new(),
        ahead_base: 0,
        behind_base: 0,
        is_merged: false,
        divergence_commits,
        changed_files: Vec::new(),
    })
}

pub fn checkout_bookmark(root: &Path, name: &str) -> Result<String, String> {
    run_jj(root, &["new", name])?;
    Ok(format!("Created new jj change on {name}"))
}

pub fn create_bookmark(root: &Path, name: &str) -> Result<String, String> {
    run_jj(root, &["bookmark", "create", name])?;
    Ok(format!("Created jj bookmark {name}"))
}

pub fn delete_bookmark(root: &Path, name: &str) -> Result<String, String> {
    run_jj(root, &["bookmark", "delete", name])?;
    Ok(format!("Deleted jj bookmark {name}"))
}

pub fn fetch(root: &Path) -> Result<String, String> {
    run_jj(root, &["git", "fetch"])?;
    Ok("Fetched jj git remotes".to_string())
}

pub fn push(root: &Path) -> Result<String, String> {
    run_jj(root, &["git", "push"])?;
    Ok("Pushed jj bookmarks to git remote".to_string())
}
