//! Jujutsu (`jj`) CLI backend.
//!
//! Supports the full Jujutsu workflow:
//! - Working-copy diff & automatic staging-change model (`@--` / `@-` / `@`)
//!   matching `diffbandit.nvim`, including hunk-level staging via non-interactive
//!   `jj diffedit --tool` and atomic `jj op restore` undo.
//! - Rich Commit Graph (`change_id` shortest-unique-prefix, `commit_id`,
//!   `conflict`/`empty`/`immutable`/`divergent` flags, custom revsets).
//! - First-class Jujutsu operations: `new`, `edit`, `describe`, `squash`,
//!   `abandon`, `duplicate`, `revert`, `rebase` (`-r`/`-b`/`-s`), `undo`.
//! - Bookmarks workspace with real divergence vs `trunk()`, Bezier fork graph,
//!   `set`/`track`/`forget`/`push`/`merge`.
//! - Operation Log (`jj op log`, `jj op show`, `jj op restore`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use diffbandit_diff::staging;
use diffbandit_diff::{DiffOptions, Hunk};

use crate::undo::{UndoEntry, UndoTarget};
use crate::{
    is_binary_bytes, is_svg_or_image_path, read_file_lossy, read_file_with_bytes, BranchDetails,
    BranchInfo, CommitDetails, CommitFileStat,
    CommitInfo, ConflictBlobs, DiffScope, FileBlobs, FileEntry, FileStatus, JjRebaseMode,
    LoadedDiff, OpLogDetails, OpLogEntry, OperationOutcome, RepoSummary, StageState,
};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageRole {
    /// `@-` is mutable and has an empty description (active staging change).
    Staging,
    /// `@-` is a described mutable commit.
    Commit,
    /// `@-` is immutable (e.g. `root()` or on `trunk()`).
    Immutable,
    /// `@` does not have a single parent (e.g. merge working copy).
    NoSingleParent,
}

pub fn is_available() -> bool {
    Command::new("jj")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn run_jj_full(
    root: &Path,
    args: &[&str],
    ignore_wc: bool,
    envs: &[(&str, &str)],
) -> Result<(Vec<u8>, String), String> {
    let mut cmd = Command::new("jj");
    cmd.current_dir(root)
        .args(["--no-pager", "--color=never"]);
    if ignore_wc {
        cmd.arg("--ignore-working-copy");
    }
    cmd.args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("failed to run jj: {e}"))?;
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if out.status.success() {
        Ok((out.stdout, stderr))
    } else {
        Err(if stderr.is_empty() {
            format!("jj {:?} exited with {}", args, out.status)
        } else {
            stderr
        })
    }
}

fn run_jj(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    run_jj_full(root, args, false, &[]).map(|(out, _)| out)
}

fn run_jj_read(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    run_jj_full(root, args, true, &[]).map(|(out, _)| out)
}

fn run_jj_str(root: &Path, args: &[&str]) -> Result<String, String> {
    let bytes = run_jj(root, args)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn run_jj_read_str(root: &Path, args: &[&str]) -> Result<String, String> {
    let bytes = run_jj_read(root, args)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn fileset(path: &str) -> String {
    let escaped = path.replace('\\', "\\\\").replace('"', "\\\"");
    format!("root-file:\"{escaped}\"")
}

fn toml_string(value: &str) -> String {
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

/// Compact `jj`'s `.ago()` output (e.g. `"5 minutes ago"` -> `"5m"`, `"now"` -> `"now"`).
fn compact_age(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() || s == "now" {
        return "now".to_string();
    }
    let mut parts = s.split_whitespace();
    let Some(num) = parts.next() else {
        return s.to_string();
    };
    let Some(unit) = parts.next() else {
        return s.to_string();
    };
    if !num.chars().all(|c| c.is_ascii_digit()) {
        return s.to_string();
    }
    let suffix = match unit {
        u if u.starts_with("sec") => "s",
        u if u.starts_with("min") => "m",
        u if u.starts_with("hour") => "h",
        u if u.starts_with("day") => "d",
        u if u.starts_with("week") => "w",
        u if u.starts_with("month") => "mo",
        u if u.starts_with("year") => "y",
        _ => return s.to_string(),
    };
    format!("{num}{suffix}")
}

/// Current operation ID (without snapshotting the working copy).
pub fn current_op_id(root: &Path) -> Option<String> {
    run_jj_read_str(root, &["op", "log", "-n", "1", "--no-graph", "-T", "id"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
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
            r#"change_id.shortest(8) ++ if(bookmarks, " " ++ bookmarks.join(","), "") ++ if(conflict, " [conflict]", "")"#,
        ],
    )
    .ok()
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty())
}

/// Inspect what `@-` represents for DiffBandit's staging workflow.
pub fn stage_role(root: &Path) -> StageRole {
    let tmpl = r#"if(immutable, "1", "0") ++ "\x1f" ++ description ++ "\x1e""#;
    let Ok(out) = run_jj_read_str(root, &["log", "-r", "parents(@)", "--no-graph", "-T", tmpl])
    else {
        return StageRole::NoSingleParent;
    };
    let recs: Vec<&str> = out
        .split('\x1e')
        .map(|r| r.trim_matches('\n'))
        .filter(|r| !r.is_empty())
        .collect();
    if recs.len() != 1 {
        return StageRole::NoSingleParent;
    }
    let parts: Vec<&str> = recs[0].splitn(2, '\x1f').collect();
    if parts.first().copied() == Some("1") {
        return StageRole::Immutable;
    }
    if parts.get(1).copied().unwrap_or("").trim().is_empty() {
        StageRole::Staging
    } else {
        StageRole::Commit
    }
}

fn diff_entries_template(
    root: &Path,
    from: &str,
    to: &str,
    read_only: bool,
    ignore_wc: bool,
) -> Result<Vec<FileEntry>, String> {
    let tmpl = r#"status ++ "\x1f" ++ source.path() ++ "\x1f" ++ target.path() ++ "\x1e""#;
    let args = ["diff", "--from", from, "--to", to, "-T", tmpl];
    let out = if ignore_wc {
        run_jj_read_str(root, &args)?
    } else {
        run_jj_str(root, &args)?
    };
    let mut entries = Vec::new();
    for rec in out.split('\x1e') {
        let rec = rec.trim_matches(['\n', '\r']);
        if rec.is_empty() {
            continue;
        }
        let parts: Vec<&str> = rec.split('\x1f').collect();
        if parts.len() < 3 {
            continue;
        }
        let raw_status = parts[0].trim();
        let src = parts[1].trim();
        let dst = parts[2].trim();
        let status = match raw_status {
            "added" => FileStatus::Added,
            "removed" => FileStatus::Deleted,
            "renamed" | "copied" => FileStatus::Renamed,
            _ => FileStatus::Modified,
        };
        let path = if !dst.is_empty() {
            dst.to_string()
        } else {
            src.to_string()
        };
        if path.is_empty() {
            continue;
        }
        let old_path = if matches!(status, FileStatus::Renamed) && !src.is_empty() && src != path {
            Some(src.to_string())
        } else {
            None
        };
        entries.push(FileEntry {
            path,
            old_path,
            status,
            stage: if read_only {
                StageState::ReadOnly
            } else {
                StageState::Unstaged
            },
        });
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(entries)
}

/// List paths currently conflicted in `@` (`jj resolve --list -r @`).
pub fn conflicted_paths_in_wc(root: &Path) -> Vec<(String, String)> {
    let Ok(out) = Command::new("jj")
        .current_dir(root)
        .args(["--no-pager", "--color=never", "resolve", "--list", "-r", "@"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut paths = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((path, desc)) = trimmed.split_once("  ") {
            let p = path.trim();
            if !p.is_empty() {
                paths.push((p.to_string(), desc.trim().to_string()));
            }
        } else {
            paths.push((trimmed.to_string(), String::new()));
        }
    }
    paths
}

pub fn has_conflicts_in_wc(root: &Path) -> bool {
    !conflicted_paths_in_wc(root).is_empty()
}

fn name_set(root: &Path, from: &str, to: &str) -> HashSet<String> {
    let Ok(out) = run_jj_read_str(root, &["diff", "--from", from, "--to", to, "--name-only"])
    else {
        return HashSet::new();
    };
    out.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect()
}

pub fn list_entries(root: &Path, scope: &DiffScope) -> Result<Vec<FileEntry>, String> {
    match scope {
        DiffScope::WorkingTree => {
            // Snapshot working copy once and inspect conflicts first.
            let conflicts = conflicted_paths_in_wc(root);
            let role = stage_role(root);
            let mut entries = if role == StageRole::NoSingleParent {
                Vec::new()
            } else if role == StageRole::Staging {
                // Active staging change at `@-`: diff `@--..@` and tag each file
                // as Staged / Partial / Unstaged just like Git's HEAD/index/worktree.
                let mut all = diff_entries_template(root, "@--", "@", false, true)?;
                let staged = name_set(root, "@--", "@-");
                let unstaged = name_set(root, "@-", "@");
                for e in &mut all {
                    let s = staged.contains(&e.path)
                        || e.old_path.as_ref().is_some_and(|o| staged.contains(o));
                    let u = unstaged.contains(&e.path)
                        || e.old_path.as_ref().is_some_and(|o| unstaged.contains(o));
                    e.stage = match (s, u) {
                        (true, true) => StageState::Partial,
                        (true, false) => StageState::Staged,
                        _ => StageState::Unstaged,
                    };
                }
                all
            } else {
                diff_entries_template(root, "@-", "@", false, true)?
            };

            // Merge conflicted paths in `@` as FileStatus::Conflicted so they appear
            // in `Merge Conflicts` and auto-open 3-Way Merge.
            let mut by_path: HashMap<String, usize> = entries
                .iter()
                .enumerate()
                .map(|(i, e)| (e.path.clone(), i))
                .collect();
            for (path, _) in conflicts {
                let conflict_entry = FileEntry {
                    path: path.clone(),
                    old_path: None,
                    status: FileStatus::Conflicted,
                    stage: StageState::Partial,
                };
                if let Some(&idx) = by_path.get(&path) {
                    entries[idx] = conflict_entry;
                } else {
                    by_path.insert(path, entries.len());
                    entries.push(conflict_entry);
                }
            }
            entries.sort_by(|a, b| a.path.cmp(&b.path));
            Ok(entries)
        }
        DiffScope::Staged => diff_entries_template(root, "@--", "@-", true, false),
        DiffScope::Compare { base, .. } => {
            let from = base.as_deref().unwrap_or("trunk()");
            diff_entries_template(root, from, "@", false, false)
        }
        DiffScope::Range { left, right, .. } => {
            diff_entries_template(root, left, right, true, true)
        }
        DiffScope::Commit(rev) => {
            let from = format!("{rev}-");
            diff_entries_template(root, &from, rev, true, true)
        }
        DiffScope::Files { .. } | DiffScope::Folder { .. } => Ok(Vec::new()),
    }
}

fn jj_file_show(root: &Path, rev: &str, path: &str) -> (String, bool) {
    let (text, is_bin, _) = jj_file_show_with_bytes(root, rev, path);
    (text, is_bin)
}

fn jj_file_show_with_bytes(root: &Path, rev: &str, path: &str) -> (String, bool, Option<Vec<u8>>) {
    let fs = fileset(path);
    let keep = is_svg_or_image_path(Path::new(path));
    match run_jj_read(root, &["file", "show", "-r", rev, "--", &fs]) {
        Ok(bytes) => {
            if is_binary_bytes(&bytes) {
                (format!("[binary file: {} bytes]\n", bytes.len()), true, Some(bytes))
            } else {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                (text, false, keep.then_some(bytes))
            }
        }
        Err(_) => (String::new(), false, None),
    }
}

pub fn load_diff(root: &Path, scope: &DiffScope, entry: &FileEntry) -> Result<LoadedDiff, String> {
    match scope {
        DiffScope::WorkingTree => {
            let base_rev = if stage_role(root) == StageRole::Staging {
                "@--"
            } else {
                "@-"
            };
            let left_path = entry.old_path.as_deref().unwrap_or(&entry.path);
            let (left_text, lb, left_bytes) = jj_file_show_with_bytes(root, base_rev, left_path);
            let full = root.join(&entry.path);
            let (right_text, rb, right_bytes) = if entry.status == FileStatus::Deleted {
                (String::new(), false, None)
            } else {
                read_file_with_bytes(&full)
            };
            Ok(LoadedDiff {
                left_text,
                right_text,
                left_label: format!("{base_rev}  {left_path}"),
                right_label: format!("@  {}", entry.path),
                editable_path: full.exists().then_some(full),
                is_binary: lb || rb,
                left_bytes,
                right_bytes,
            })
        }
        DiffScope::Staged => {
            let left_path = entry.old_path.as_deref().unwrap_or(&entry.path);
            let (left_text, lb, left_bytes) = jj_file_show_with_bytes(root, "@--", left_path);
            let (right_text, rb, right_bytes) = jj_file_show_with_bytes(root, "@-", &entry.path);
            Ok(LoadedDiff {
                left_text,
                right_text,
                left_label: format!("@--  {left_path}"),
                right_label: format!("@-  {}", entry.path),
                editable_path: None,
                is_binary: lb || rb,
                left_bytes,
                right_bytes,
            })
        }
        DiffScope::Compare { base, .. } => {
            let from = base.as_deref().unwrap_or("trunk()");
            let left_path = entry.old_path.as_deref().unwrap_or(&entry.path);
            let (left_text, lb, left_bytes) = jj_file_show_with_bytes(root, from, left_path);
            let full = root.join(&entry.path);
            let (right_text, rb, right_bytes) = if entry.status == FileStatus::Deleted {
                (String::new(), false, None)
            } else {
                read_file_with_bytes(&full)
            };
            Ok(LoadedDiff {
                left_text,
                right_text,
                left_label: format!("{from}  {left_path}"),
                right_label: format!("@  {}", entry.path),
                editable_path: full.exists().then_some(full),
                is_binary: lb || rb,
                left_bytes,
                right_bytes,
            })
        }
        DiffScope::Range { left, right, .. } => {
            let left_path = entry.old_path.as_deref().unwrap_or(&entry.path);
            let (left_text, lb, left_bytes) = jj_file_show_with_bytes(root, left, left_path);
            let (right_text, rb, right_bytes) = jj_file_show_with_bytes(root, right, &entry.path);
            Ok(LoadedDiff {
                left_text,
                right_text,
                left_label: format!("{left}  {left_path}"),
                right_label: format!("{right}  {}", entry.path),
                editable_path: None,
                is_binary: lb || rb,
                left_bytes,
                right_bytes,
            })
        }
        DiffScope::Commit(rev) => {
            let parent = format!("{rev}-");
            let left_path = entry.old_path.as_deref().unwrap_or(&entry.path);
            let (left_text, lb, left_bytes) = jj_file_show_with_bytes(root, &parent, left_path);
            let (right_text, rb, right_bytes) = jj_file_show_with_bytes(root, rev, &entry.path);
            Ok(LoadedDiff {
                left_text,
                right_text,
                left_label: format!("{parent}  {left_path}"),
                right_label: format!("{rev}  {}", entry.path),
                editable_path: None,
                is_binary: lb || rb,
                left_bytes,
                right_bytes,
            })
        }
        DiffScope::Files { .. } | DiffScope::Folder { .. } => {
            Err("file/folder scope handled at repo level".to_string())
        }
    }
}

const LOG_TEMPLATE: &str = concat!(
    r#"commit_id ++ "\x1f""#,
    r#" ++ change_id.shortest(8).prefix() ++ "\x1c" ++ change_id.shortest(8).rest() ++ "\x1f""#,
    r#" ++ commit_id.shortest(8) ++ "\x1f""#,
    r#" ++ parents.map(|p| p.commit_id()).join(" ") ++ "\x1f""#,
    r#" ++ committer.timestamp().ago() ++ "\x1f""#,
    r#" ++ author.name() ++ "\x1f""#,
    r#" ++ bookmarks.join(",") ++ "\x1f""#,
    r#" ++ if(current_working_copy, "1", "0") ++ "\x1f""#,
    r#" ++ if(conflict, "1", "0") ++ "\x1f""#,
    r#" ++ if(empty, "1", "0") ++ "\x1f""#,
    r#" ++ if(immutable, "1", "0") ++ "\x1f""#,
    r#" ++ if(divergent, "1", "0") ++ "\x1f""#,
    r#" ++ description.first_line() ++ "\x1e""#,
);

fn parse_log_records(out: &str) -> Vec<CommitInfo> {
    let mut commits = Vec::new();
    for rec in out.split('\x1e') {
        let rec = rec.trim_matches('\n');
        if rec.is_empty() {
            continue;
        }
        let parts: Vec<&str> = rec.split('\x1f').collect();
        if parts.len() < 13 {
            continue;
        }
        let (change_prefix, change_rest) = parts[1].split_once('\x1c').unwrap_or((parts[1], ""));
        let short_change = format!("{change_prefix}{change_rest}");
        let prefix_len = change_prefix.chars().count();
        let commit_short = parts[2].trim();
        let parents: Vec<String> = parts[3]
            .split_whitespace()
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        let age = compact_age(parts[4]);
        let author = parts[5].trim().to_string();
        let refs: Vec<String> = parts[6]
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.ends_with("@git"))
            .map(String::from)
            .collect();
        let is_head = parts[7].trim() == "1";
        let is_conflict = parts[8].trim() == "1";
        let is_empty = parts[9].trim() == "1";
        let is_immutable = parts[10].trim() == "1";
        let is_divergent = parts[11].trim() == "1";
        let subject = if parts[12].trim().is_empty() {
            "(no description set)".to_string()
        } else {
            parts[12].to_string()
        };
        commits.push(CommitInfo {
            hash: parts[0].trim().to_string(),
            short_hash: short_change,
            parents,
            age,
            author,
            refs,
            is_head,
            subject,
            change_id_prefix_len: prefix_len,
            commit_short: (!commit_short.is_empty()).then(|| commit_short.to_string()),
            is_conflict,
            is_empty,
            is_immutable,
            is_divergent,
        });
    }
    commits
}

pub fn list_commits(
    root: &Path,
    limit: usize,
    revset: Option<&str>,
    all: bool,
) -> Result<Vec<CommitInfo>, String> {
    list_commits_page(root, 0, limit, revset, all, false)
}

pub fn list_commits_page(
    root: &Path,
    skip: usize,
    limit: usize,
    revset: Option<&str>,
    all: bool,
    read_only: bool,
) -> Result<Vec<CommitInfo>, String> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let lim = skip.saturating_add(limit).to_string();
    let mut args: Vec<&str> = vec!["log", "-n", &lim, "--no-graph", "-T", LOG_TEMPLATE];
    let custom = revset.map(str::trim).filter(|s| !s.is_empty());
    if let Some(expr) = custom {
        args.push("-r");
        args.push(expr);
    } else if all {
        args.push("-r");
        args.push("all()");
    }
    let out = if read_only {
        run_jj_read_str(root, &args)?
    } else {
        run_jj_str(root, &args)?
    };
    Ok(parse_log_records(&out).into_iter().skip(skip).collect())
}

/// Parse per-file `+added/-removed` counts from `jj diff --git`.
fn parse_git_patch_counts(patch: &str) -> HashMap<String, (usize, usize, bool)> {
    let mut map: HashMap<String, (usize, usize, bool)> = HashMap::new();
    let mut cur_path: Option<String> = None;
    for line in patch.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            // `diff --git a/<old> b/<new>`
            if let Some((_, b_part)) = rest.rsplit_once(" b/") {
                cur_path = Some(b_part.trim_matches('"').to_string());
                map.entry(cur_path.clone().unwrap_or_default()).or_default();
            }
            continue;
        }
        let Some(ref path) = cur_path else { continue };
        if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
            if let Some(e) = map.get_mut(path) {
                e.2 = true;
            }
            continue;
        }
        if line.starts_with("+++ ") || line.starts_with("--- ") {
            continue;
        }
        if line.starts_with('+') {
            if let Some(e) = map.get_mut(path) {
                e.0 += 1;
            }
        } else if line.starts_with('-') {
            if let Some(e) = map.get_mut(path) {
                e.1 += 1;
            }
        }
    }
    map
}

pub fn commit_details(root: &Path, rev: &str) -> Result<CommitDetails, String> {
    let tmpl = concat!(
        r#"change_id.shortest(12) ++ "\x1f""#,
        r#" ++ commit_id.shortest(12) ++ "\x1f""#,
        r#" ++ parents.map(|p| p.change_id().shortest(8)).join(" ") ++ "\x1f""#,
        r#" ++ bookmarks.join(",") ++ "\x1f""#,
        r#" ++ author.name() ++ "\x1f""#,
        r#" ++ author.email() ++ "\x1f""#,
        r#" ++ author.timestamp() ++ "\x1f""#,
        r#" ++ description"#,
    );
    let meta = run_jj_read_str(root, &["log", "-r", rev, "--no-graph", "-T", tmpl])?;
    let parts: Vec<&str> = meta.splitn(8, '\x1f').collect();
    if parts.len() < 8 {
        return Err(format!("unable to parse jj commit details for {rev}"));
    }
    let entries = list_entries(root, &DiffScope::Commit(rev.to_string())).unwrap_or_default();
    let patch_counts = run_jj_read_str(root, &["diff", "--git", "-r", rev])
        .map(|p| parse_git_patch_counts(&p))
        .unwrap_or_default();
    let files = entries
        .into_iter()
        .map(|e| {
            let (added, removed, is_binary) =
                patch_counts.get(&e.path).copied().unwrap_or((0, 0, false));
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
        hash: parts[0].trim().to_string(),
        short_hash: parts[1].trim().to_string(),
        parents: parts[2]
            .split_whitespace()
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect(),
        refs: parts[3]
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.ends_with("@git"))
            .map(String::from)
            .collect(),
        author: parts[4].trim().to_string(),
        author_email: parts[5].trim().to_string(),
        author_date: parts[6].trim().to_string(),
        committer: parts[4].trim().to_string(),
        committer_email: parts[5].trim().to_string(),
        committer_date: parts[6].trim().to_string(),
        message_lines: parts[7]
            .trim_end_matches('\n')
            .lines()
            .map(String::from)
            .collect(),
        files,
    })
}

/// Read the full commit description of any jj revision.
pub fn rev_description(root: &Path, rev: &str) -> Result<String, String> {
    let msg = run_jj_read_str(root, &["log", "-r", rev, "--no-graph", "-T", "description"])?;
    Ok(msg.trim_end_matches('\n').to_string())
}

// ---------------------------------------------------------------------------
// Staging (file-level & hunk-level via non-interactive `jj diffedit --tool`)

fn ensure_write_tool() -> Result<PathBuf, String> {
    let path = std::env::temp_dir().join("diffbandit-jj-write-tool.sh");
    let script = concat!(
        "#!/bin/sh\n",
        "# Written by diffbandit: non-interactive jj diff editor.\n",
        "target=\"$1/$DIFFBANDIT_JJ_PATH\"\n",
        "if [ -n \"$DIFFBANDIT_JJ_SRC\" ]; then\n",
        "  mkdir -p \"$(dirname \"$target\")\" && cp \"$DIFFBANDIT_JJ_SRC\" \"$target\"\n",
        "else\n",
        "  rm -f \"$target\"\n",
        "fi\n",
    );
    std::fs::write(&path, script)
        .map_err(|e| format!("failed to write jj helper {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755));
    }
    Ok(path)
}

/// Set `path`'s contents inside revision `to` to `value` (`None` deletes it),
/// preserving all descendant trees (`--restore-descendants`).
fn write_rev_file(
    root: &Path,
    to: &str,
    path: &str,
    value: Option<&[u8]>,
    from: &str,
) -> Result<(), String> {
    let tool = ensure_write_tool()?;
    let mut src_path: Option<PathBuf> = None;
    let src_env = if let Some(bytes) = value {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "diffbandit-jj-src-{}-{seq}",
            std::process::id()
        ));
        std::fs::write(&p, bytes)
            .map_err(|e| format!("failed to write temp blob {}: {e}", p.display()))?;
        let s = p.to_string_lossy().into_owned();
        src_path = Some(p);
        s
    } else {
        String::new()
    };

    let cfg_prog = format!(
        "merge-tools.diffbandit-write.program={}",
        toml_string(&tool.to_string_lossy())
    );
    let fs = fileset(path);
    let res = run_jj_full(
        root,
        &[
            "diffedit",
            "--from",
            from,
            "--to",
            to,
            "--restore-descendants",
            "--tool",
            "diffbandit-write",
            "--config",
            &cfg_prog,
            "--config",
            r#"merge-tools.diffbandit-write.edit-args=["$right"]"#,
            "--config",
            "ui.diff-instructions=false",
            "--",
            &fs,
        ],
        false,
        &[
            ("DIFFBANDIT_JJ_SRC", &src_env),
            ("DIFFBANDIT_JJ_PATH", path),
        ],
    );
    if let Some(p) = src_path {
        let _ = std::fs::remove_file(p);
    }
    res.map(|_| ())
}

fn prepare_stage(root: &Path, unstage: bool) -> Result<bool, String> {
    match stage_role(root) {
        StageRole::Staging => Ok(false),
        StageRole::NoSingleParent => {
            Err("working copy @ has no single parent to stage into".to_string())
        }
        StageRole::Immutable | StageRole::Commit => {
            if unstage {
                return Err("no active jj staging change at @- to unstage from".to_string());
            }
            run_jj(root, &["new", "--insert-before", "@", "--no-edit"])?;
            Ok(true)
        }
    }
}

pub fn toggle_stage_file(root: &Path, entry: &FileEntry) -> Result<String, String> {
    toggle_stage_file_undoable(root, entry).map(|(msg, _)| msg)
}

pub fn toggle_stage_file_undoable(
    root: &Path,
    entry: &FileEntry,
) -> Result<(String, UndoEntry), String> {
    let op_before = current_op_id(root).unwrap_or_default();
    let unstage = matches!(entry.stage, StageState::Staged | StageState::Partial);
    let created_staging = prepare_stage(root, unstage)?;
    let fs = fileset(&entry.path);
    let old_fs = entry.old_path.as_deref().map(fileset);

    let msg = if unstage {
        let mut args = vec![
            "restore",
            "--from",
            "@--",
            "--into",
            "@-",
            "--restore-descendants",
            "--",
        ];
        if let Some(ref o) = old_fs {
            args.push(o.as_str());
        }
        args.push(&fs);
        run_jj(root, &args)?;
        format!("Unstaged {} from @- back into @", entry.path)
    } else {
        let mut args = vec![
            "squash",
            "--from",
            "@",
            "--into",
            "@-",
            "--keep-emptied",
            "--use-destination-message",
            "--",
        ];
        if let Some(ref o) = old_fs {
            args.push(o.as_str());
        }
        args.push(&fs);
        run_jj(root, &args)?;
        if created_staging {
            format!("Started staging change @- and squashed {}", entry.path)
        } else {
            format!("Squashed {} into @-", entry.path)
        }
    };

    let op_after = current_op_id(root).unwrap_or_default();
    Ok((
        msg.clone(),
        UndoEntry {
            description: msg,
            target: UndoTarget::JjOp {
                path: entry.path.clone(),
                op_before,
                op_after,
            },
        },
    ))
}

pub fn stage_hunk_undoable(
    root: &Path,
    entry: &FileEntry,
    hunk: &Hunk,
    unstage: bool,
    opts: DiffOptions,
) -> Result<(String, UndoEntry), String> {
    let op_before = current_op_id(root).unwrap_or_default();
    let created_staging = prepare_stage(root, unstage)?;

    let blobs = read_file_blobs(root, entry);
    if blobs.is_binary {
        return Err(format!("cannot stage individual hunks in binary file {}", entry.path));
    }
    let head = blobs.head.as_deref().unwrap_or("");
    let index = blobs.index.as_deref().unwrap_or("");
    let worktree = blobs.worktree.as_deref().unwrap_or("");

    let next_index = staging::apply_hunk_to_index_text(head, index, worktree, hunk, unstage, opts)?;

    // Pick a `from` revision that differs from `@-` at `entry.path` so jj diffedit
    // materializes the path for our non-interactive write tool.
    let from = if unstage || index == worktree {
        "@--"
    } else {
        "@"
    };
    let next_bytes = if next_index.is_empty() && unstage && blobs.head.is_none() {
        None
    } else {
        Some(next_index.as_bytes())
    };
    write_rev_file(root, "@-", &entry.path, next_bytes, from)?;

    let op_after = current_op_id(root).unwrap_or_default();
    let msg = if unstage {
        format!("Unstaged hunk #{} of {} from @-", hunk.index, entry.path)
    } else if created_staging {
        format!("Started staging change @- and staged hunk #{} of {}", hunk.index, entry.path)
    } else {
        format!("Staged hunk #{} of {} into @-", hunk.index, entry.path)
    };
    Ok((
        msg.clone(),
        UndoEntry {
            description: msg,
            target: UndoTarget::JjOp {
                path: entry.path.clone(),
                op_before,
                op_after,
            },
        },
    ))
}

pub fn commit(root: &Path, message: &str, amend: bool) -> Result<String, String> {
    if has_conflicts_in_wc(root) {
        return Err("resolve conflicts in @ before committing".to_string());
    }
    let role = stage_role(root);
    if amend {
        if role == StageRole::Immutable {
            return Err("@- is immutable and cannot be amended".to_string());
        }
        run_jj(root, &["describe", "-r", "@-", "-m", message])?;
        return Ok("Updated @- description".to_string());
    }
    if role == StageRole::Staging {
        let staged = name_set(root, "@--", "@-");
        let unstaged = name_set(root, "@-", "@");
        if staged.is_empty() {
            if unstaged.is_empty() {
                return Err("nothing to commit".to_string());
            }
            run_jj(
                root,
                &[
                    "squash",
                    "--from",
                    "@",
                    "--into",
                    "@-",
                    "--keep-emptied",
                    "--use-destination-message",
                ],
            )?;
        }
        run_jj(root, &["describe", "-r", "@-", "-m", message])?;
        if !unstaged.is_empty() {
            run_jj(root, &["new", "--insert-after", "@-", "--no-edit"])?;
        }
        return Ok("Committed staged changes in @-".to_string());
    }
    run_jj(root, &["commit", "-m", message])?;
    Ok("Committed @ with jj".to_string())
}

pub fn head_commit_message(root: &Path) -> Result<String, String> {
    rev_description(root, "@-")
}

pub fn summary(root: &Path) -> RepoSummary {
    let branch = current_summary(root).unwrap_or_else(|| "@".to_string());
    let head_subject = run_jj_read_str(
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

    let mut staged_count = 0;
    let mut unstaged_count = 0;
    let mut conflicted_count = 0;
    if let Ok(entries) = list_entries(root, &DiffScope::WorkingTree) {
        for e in &entries {
            if e.status == FileStatus::Conflicted {
                conflicted_count += 1;
            } else {
                match e.stage {
                    StageState::Staged => staged_count += 1,
                    StageState::Partial => {
                        staged_count += 1;
                        unstaged_count += 1;
                    }
                    _ => unstaged_count += 1,
                }
            }
        }
    }

    RepoSummary {
        branch,
        upstream: None,
        ahead: 0,
        behind: 0,
        staged_count,
        unstaged_count,
        untracked_count: 0,
        conflicted_count,
        head_subject,
    }
}

pub fn read_file_blobs(root: &Path, entry: &FileEntry) -> FileBlobs {
    let role = stage_role(root);
    let left_path = entry.old_path.as_deref().unwrap_or(&entry.path);
    let (head_text, h_bin) = if role == StageRole::Staging {
        jj_file_show(root, "@--", left_path)
    } else {
        jj_file_show(root, "@-", left_path)
    };
    let (index_text, i_bin) = if role == StageRole::Staging {
        jj_file_show(root, "@-", &entry.path)
    } else {
        (head_text.clone(), h_bin)
    };
    let full = root.join(&entry.path);
    let (wt_text, w_bin) = read_file_lossy(&full);
    if h_bin || i_bin || w_bin {
        return FileBlobs {
            head: None,
            index: None,
            worktree: None,
            is_binary: true,
        };
    }
    let head_opt = (!head_text.is_empty() || entry.status != FileStatus::Added).then_some(head_text);
    let idx_opt = (!index_text.is_empty() || entry.stage != StageState::Unstaged).then_some(index_text);
    FileBlobs {
        head: head_opt,
        index: idx_opt,
        worktree: full.exists().then_some(wt_text),
        is_binary: false,
    }
}

pub fn discard_file(root: &Path, entry: &FileEntry) -> Result<(String, UndoEntry), String> {
    let full = root.join(&entry.path);
    let before = std::fs::read(&full).ok();
    let fs = fileset(&entry.path);
    run_jj(root, &["restore", "--from", "@-", "--into", "@", "--", &fs])?;
    let after = std::fs::read(&full).ok();
    let msg = format!("Restored {} from @- with jj", entry.path);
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

// ---------------------------------------------------------------------------
// Conflicts (3-way merge via `ui.conflict-marker-style=git` + fallback parser)

struct ParsedGitConflict {
    base: String,
    local: String,
    remote: String,
    local_label: Option<String>,
    remote_label: Option<String>,
}

fn parse_git_style_conflict_with_labels(content: &str) -> Option<ParsedGitConflict> {
    let mut base = String::new();
    let mut local = String::new();
    let mut remote = String::new();
    let mut local_label: Option<String> = None;
    let mut remote_label: Option<String> = None;
    let mut saw_conflict = false;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Sec {
        Common,
        Left,
        Base,
        Right,
    }

    let mut sec = Sec::Common;
    let mut marker_len = 7usize;

    for raw in content.split_inclusive('\n') {
        let trimmed = raw.trim_end_matches(['\r', '\n']);
        if sec == Sec::Common && trimmed.starts_with("<<<<<<<") {
            let n = trimmed.bytes().take_while(|&b| b == b'<').count();
            marker_len = n;
            sec = Sec::Left;
            saw_conflict = true;
            let lbl = trimmed[n..].trim();
            if !lbl.is_empty() && local_label.is_none() {
                local_label = Some(lbl.to_string());
            }
            continue;
        }
        if sec != Sec::Common {
            if trimmed.starts_with(&"|".repeat(marker_len)) {
                sec = Sec::Base;
                continue;
            }
            if trimmed == "=".repeat(marker_len) {
                sec = Sec::Right;
                continue;
            }
            if trimmed.starts_with(&">".repeat(marker_len)) && sec == Sec::Right {
                let lbl = trimmed[marker_len..].trim();
                if !lbl.is_empty() && remote_label.is_none() {
                    remote_label = Some(lbl.to_string());
                }
                sec = Sec::Common;
                continue;
            }
        }
        match sec {
            Sec::Common => {
                base.push_str(raw);
                local.push_str(raw);
                remote.push_str(raw);
            }
            Sec::Left => local.push_str(raw),
            Sec::Base => base.push_str(raw),
            Sec::Right => remote.push_str(raw),
        }
    }

    (saw_conflict && sec == Sec::Common).then_some(ParsedGitConflict {
        base,
        local,
        remote,
        local_label,
        remote_label,
    })
}

/// Parse standard jj diff-style or git-style conflict markers in `worktree`
/// into `(base, local, remote)` strings.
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
            mode = if trimmed.contains("Conflict") || trimmed.contains("conflict") {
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
                    mode = Mode::JjSide(99);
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
            local_label: "LOCAL (side 1)".to_string(),
            remote_label: "REMOTE (side 2)".to_string(),
            is_binary: true,
        });
    }

    // Prefer jj's canonical git-style materialization so we get exact base/left/right
    // texts + real jj commit labels regardless of user's ui.conflict-marker-style.
    let fs = fileset(&entry.path);
    if let Ok(git_marked) = run_jj_read_str(
        root,
        &[
            "file",
            "show",
            "-r",
            "@",
            "--config",
            "ui.conflict-marker-style=git",
            "--",
            &fs,
        ],
    ) {
        if let Some(parsed) = parse_git_style_conflict_with_labels(&git_marked) {
            return Ok(ConflictBlobs {
                path: entry.path.clone(),
                base: parsed.base,
                local: parsed.local,
                remote: parsed.remote,
                worktree,
                local_label: parsed
                    .local_label
                    .unwrap_or_else(|| "LOCAL (side 1)".to_string()),
                remote_label: parsed
                    .remote_label
                    .unwrap_or_else(|| "REMOTE (side 2)".to_string()),
                is_binary: false,
            });
        }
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
    // Trigger jj snapshot immediately so `jj resolve --list` reflects the resolution.
    let _ = conflicted_paths_in_wc(root);
    Ok(format!("Resolved {path} (snapshotted by jj)"))
}

// ---------------------------------------------------------------------------
// First-Class Jujutsu Change & History Mutations

fn outcome_checking_conflicts(root: &Path, ok_msg: String, stderr: &str) -> OperationOutcome {
    let wc_conflicted = has_conflicts_in_wc(root);
    let any_new = stderr.contains("New conflicts appeared") || stderr.contains("conflict");
    if wc_conflicted {
        OperationOutcome {
            message: format!("{ok_msg} — conflict in @ (opened 3-way merge)"),
            conflicted: true,
        }
    } else if any_new {
        OperationOutcome {
            message: format!("{ok_msg} — conflicts created in a revision (press e on [conflict] to resolve)"),
            conflicted: false,
        }
    } else {
        OperationOutcome {
            message: ok_msg,
            conflicted: false,
        }
    }
}

pub fn jj_new(
    root: &Path,
    revs: &[&str],
    insert_before: Option<&str>,
    insert_after: Option<&str>,
) -> Result<String, String> {
    let mut args = vec!["new"];
    if let Some(b) = insert_before {
        args.push("--insert-before");
        args.push(b);
    }
    if let Some(a) = insert_after {
        args.push("--insert-after");
        args.push(a);
    }
    for r in revs {
        args.push(r);
    }
    run_jj(root, &args)?;
    if let Some(b) = insert_before {
        Ok(format!("Inserted new change before {b}"))
    } else if let Some(a) = insert_after {
        Ok(format!("Inserted new change after {a}"))
    } else if revs.len() > 1 {
        Ok(format!("Created merge change on {}", revs.join(" + ")))
    } else if let Some(r) = revs.first() {
        Ok(format!("Created new change on {r}"))
    } else {
        Ok("Created new change on @".to_string())
    }
}

fn display_rev(root: &Path, rev: &str) -> String {
    if rev.len() >= 16 && rev.bytes().all(|b| b.is_ascii_hexdigit()) {
        short_commit(root, rev).unwrap_or_else(|| rev[..8].to_string())
    } else {
        rev.to_string()
    }
}

pub fn jj_edit(root: &Path, rev: &str) -> Result<OperationOutcome, String> {
    let label = display_rev(root, rev);
    let _ = run_jj_full(root, &["edit", rev], false, &[])?;
    let wc_conflicted = has_conflicts_in_wc(root);
    Ok(if wc_conflicted {
        OperationOutcome {
            message: format!("Editing {label} — conflict detected (opened 3-way merge)"),
            conflicted: true,
        }
    } else {
        OperationOutcome {
            message: format!("Now editing {label}"),
            conflicted: false,
        }
    })
}

pub fn jj_describe(root: &Path, rev: &str, message: &str) -> Result<String, String> {
    let label = display_rev(root, rev);
    run_jj(root, &["describe", "-r", rev, "-m", message])?;
    Ok(format!("Updated description for {label}"))
}

pub fn jj_squash(
    root: &Path,
    from_rev: &str,
    into_rev: Option<&str>,
) -> Result<OperationOutcome, String> {
    let from_lbl = display_rev(root, from_rev);
    let mut args = vec!["squash", "--from", from_rev, "--use-destination-message"];
    if let Some(into) = into_rev {
        args.push("--into");
        args.push(into);
    }
    let (_, stderr) = run_jj_full(root, &args, false, &[])?;
    let label = match into_rev {
        Some(into) => format!("Squashed {from_lbl} into {}", display_rev(root, into)),
        None => format!("Squashed {from_lbl} into its parent"),
    };
    Ok(outcome_checking_conflicts(root, label, &stderr))
}

pub fn jj_abandon(root: &Path, rev: &str) -> Result<String, String> {
    let label = display_rev(root, rev);
    run_jj(root, &["abandon", rev])?;
    Ok(format!("Abandoned {label} (use u to undo)"))
}

pub fn jj_duplicate(root: &Path, rev: &str, onto: Option<&str>) -> Result<String, String> {
    let label = display_rev(root, rev);
    let mut args = vec!["duplicate", rev];
    if let Some(dest) = onto {
        args.push("--onto");
        args.push(dest);
    }
    run_jj(root, &args)?;
    Ok(match onto {
        Some(dest) => format!("Duplicated {label} onto {}", display_rev(root, dest)),
        None => format!("Duplicated {label}"),
    })
}

pub fn jj_revert(root: &Path, rev: &str, onto: &str) -> Result<OperationOutcome, String> {
    let label = display_rev(root, rev);
    let (_, stderr) = run_jj_full(root, &["revert", "-r", rev, "--onto", onto], false, &[])?;
    Ok(outcome_checking_conflicts(
        root,
        format!("Reverted {label} onto {}", display_rev(root, onto)),
        &stderr,
    ))
}

pub fn jj_rebase(
    root: &Path,
    mode: JjRebaseMode,
    rev: &str,
    onto: &str,
) -> Result<OperationOutcome, String> {
    let label = display_rev(root, rev);
    let flag = match mode {
        JjRebaseMode::Revision => "-r",
        JjRebaseMode::Branch => "-b",
        JjRebaseMode::Source => "-s",
    };
    let (_, stderr) = run_jj_full(root, &["rebase", flag, rev, "--onto", onto], false, &[])?;
    let mode_label = match mode {
        JjRebaseMode::Revision => "revision",
        JjRebaseMode::Branch => "branch",
        JjRebaseMode::Source => "subtree",
    };
    Ok(outcome_checking_conflicts(
        root,
        format!("Rebased {mode_label} {label} onto {}", display_rev(root, onto)),
        &stderr,
    ))
}

pub fn jj_undo(root: &Path) -> Result<String, String> {
    let (_, stderr) = run_jj_full(root, &["undo"], false, &[])?;
    let first = stderr
        .lines()
        .find(|l| !l.trim().is_empty() && !l.starts_with("Warning:"))
        .map(str::trim)
        .unwrap_or("Undid last jj operation");
    Ok(first.to_string())
}

pub fn is_ancestor(root: &Path, rev: &str, descendant: &str) -> bool {
    let expr = format!("({rev}) & ::({descendant})");
    run_jj_read_str(root, &["log", "-r", &expr, "--no-graph", "-T", "commit_id"])
        .is_ok_and(|s| !s.trim().is_empty())
}

pub fn short_commit(root: &Path, rev: &str) -> Option<String> {
    run_jj_read_str(
        root,
        &["log", "-r", rev, "--no-graph", "-T", "change_id.shortest(8)"],
    )
    .ok()
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty())
}

// ---------------------------------------------------------------------------
// Bookmarks Workspace (real divergence vs trunk() + Bezier fork graph)

fn commit_ids_for(root: &Path, revset: &str) -> Vec<String> {
    run_jj_read_str(
        root,
        &["log", "-r", revset, "--no-graph", "-T", r#"commit_id ++ "\n""#],
    )
    .map(|out| {
        out.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect()
    })
    .unwrap_or_default()
}

pub fn list_bookmarks(root: &Path) -> Result<Vec<BranchInfo>, String> {
    let tmpl = concat!(
        r#"name ++ "\x1f""#,
        r#" ++ if(remote, remote, "") ++ "\x1f""#,
        r#" ++ if(normal_target, normal_target.change_id().shortest(8), "") ++ "\x1f""#,
        r#" ++ if(normal_target, normal_target.commit_id(), "") ++ "\x1f""#,
        r#" ++ if(normal_target, normal_target.committer().timestamp().ago(), "") ++ "\x1f""#,
        r#" ++ if(normal_target, normal_target.author().name(), "") ++ "\x1f""#,
        r#" ++ if(normal_target, normal_target.description().first_line(), "") ++ "\x1f""#,
        r#" ++ if(tracked, "1", "0") ++ "\x1e""#,
    );
    let out = run_jj_read_str(root, &["bookmark", "list", "--all-remotes", "-T", tmpl])?;

    // Mark bookmarks pointing at `@` or `@-` as current.
    let near: HashSet<String> = commit_ids_for(root, "@ | @-").into_iter().collect();

    let mut out_list = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for rec in out.split('\x1e') {
        let rec = rec.trim_matches('\n');
        if rec.is_empty() {
            continue;
        }
        let parts: Vec<&str> = rec.split('\x1f').collect();
        if parts.len() < 8 || parts[0].trim().is_empty() {
            continue;
        }
        let base_name = parts[0].trim();
        let remote = parts[1].trim();
        if remote == "git" {
            // Skip colocated internal `@git` tracking bookmarks.
            continue;
        }
        let is_remote = !remote.is_empty();
        let name = if is_remote {
            format!("{base_name}@{remote}")
        } else {
            base_name.to_string()
        };
        if !seen.insert(name.clone()) {
            continue;
        }
        let commit_id = parts[3].trim();
        let is_current = !is_remote && !commit_id.is_empty() && near.contains(commit_id);
        let tracked = parts[7].trim() == "1";
        let track = if is_remote {
            if tracked {
                "[tracked]".to_string()
            } else {
                "[untracked]".to_string()
            }
        } else {
            String::new()
        };
        out_list.push(BranchInfo {
            refname: name.clone(),
            name,
            short_hash: parts[2].trim().to_string(),
            age: compact_age(parts[4]),
            author: parts[5].trim().to_string(),
            upstream: None,
            track,
            ahead_upstream: 0,
            behind_upstream: 0,
            subject: if parts[6].trim().is_empty() {
                "(no description set)".to_string()
            } else {
                parts[6].to_string()
            },
            is_current,
            is_remote,
        });
    }
    out_list.sort_by(|a, b| {
        b.is_current
            .cmp(&a.is_current)
            .then(a.is_remote.cmp(&b.is_remote))
            .then(a.name.cmp(&b.name))
    });
    Ok(out_list)
}

fn default_trunk_ref(root: &Path) -> String {
    let trunk_ids = commit_ids_for(root, "trunk()");
    let trunk_is_root = trunk_ids
        .first()
        .map_or(true, |id| id.bytes().all(|b| b == b'0'));
    if !trunk_is_root {
        return "trunk()".to_string();
    }
    for cand in ["main", "master", "trunk"] {
        if !commit_ids_for(root, cand).is_empty() {
            return cand.to_string();
        }
    }
    "trunk()".to_string()
}

pub fn branch_details(root: &Path, branch: &BranchInfo) -> Result<BranchDetails, String> {
    let base_ref = default_trunk_ref(root);
    let rev = &branch.name;
    let mb_expr = format!("heads(::({base_ref}) & ::({rev}))");
    let mb_commits = list_commits(root, 1, Some(&mb_expr), false).unwrap_or_default();
    let mb = mb_commits.first();

    let ahead_base = commit_ids_for(root, &format!("({base_ref})..({rev})")).len();
    let behind_base = commit_ids_for(root, &format!("({rev})..({base_ref})")).len();

    let fork_expr = if let Some(m) = mb {
        format!("(({rev}) | ({base_ref})) ~ ancestors({}-)", m.hash)
    } else {
        format!("ancestors({rev}, 12)")
    };
    let divergence_commits = list_commits(root, 14, Some(&fork_expr), false)
        .or_else(|_| list_commits(root, 12, None, false))
        .unwrap_or_default();

    let changed_files = if let Some(m) = mb {
        let entries = diff_entries_template(root, &m.hash, rev, true, true).unwrap_or_default();
        let patch_counts = run_jj_read_str(root, &["diff", "--git", "--from", &m.hash, "--to", rev])
            .map(|p| parse_git_patch_counts(&p))
            .unwrap_or_default();
        entries
            .into_iter()
            .map(|e| {
                let (added, removed, is_binary) =
                    patch_counts.get(&e.path).copied().unwrap_or((0, 0, false));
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
    };

    Ok(BranchDetails {
        name: branch.name.clone(),
        is_current: branch.is_current,
        is_remote: branch.is_remote,
        upstream: branch.upstream.clone(),
        ahead_upstream: 0,
        behind_upstream: 0,
        base_ref,
        merge_base_hash: mb.map(|m| m.hash.clone()),
        merge_base_short: mb.map(|m| m.short_hash.clone()),
        merge_base_subject: mb.map(|m| m.subject.clone()).unwrap_or_default(),
        merge_base_age: mb.map(|m| m.age.clone()).unwrap_or_default(),
        ahead_base,
        behind_base,
        is_merged: mb.is_some() && ahead_base == 0,
        divergence_commits,
        changed_files,
    })
}

pub fn checkout_bookmark(root: &Path, name: &str) -> Result<String, String> {
    run_jj(root, &["new", name])?;
    Ok(format!("Created new jj change on {name}"))
}

pub fn create_bookmark(root: &Path, name: &str) -> Result<String, String> {
    run_jj(root, &["bookmark", "create", name, "-r", "@"])?;
    Ok(format!("Created jj bookmark {name} at @"))
}

pub fn set_bookmark(root: &Path, name: &str, rev: &str) -> Result<String, String> {
    run_jj(root, &["bookmark", "set", name, "-r", rev, "--allow-backwards"])?;
    Ok(format!("Moved bookmark {name} -> {rev}"))
}

pub fn track_bookmark(root: &Path, name_at_remote: &str) -> Result<String, String> {
    run_jj(root, &["bookmark", "track", name_at_remote])?;
    Ok(format!("Tracking remote bookmark {name_at_remote}"))
}

pub fn delete_bookmark(root: &Path, name: &str) -> Result<String, String> {
    run_jj(root, &["bookmark", "delete", name])?;
    Ok(format!("Deleted jj bookmark {name}"))
}

pub fn forget_bookmark(root: &Path, name: &str) -> Result<String, String> {
    run_jj(root, &["bookmark", "forget", name])?;
    Ok(format!("Forgot jj bookmark {name}"))
}

pub fn merge_bookmark(root: &Path, name: &str) -> Result<OperationOutcome, String> {
    let (_, stderr) = run_jj_full(root, &["new", "@", name], false, &[])?;
    Ok(outcome_checking_conflicts(
        root,
        format!("Created merge change on @ + {name}"),
        &stderr,
    ))
}

pub fn fetch(root: &Path) -> Result<String, String> {
    run_jj(root, &["git", "fetch"])?;
    Ok("Fetched jj git remotes".to_string())
}

pub fn push(root: &Path) -> Result<String, String> {
    run_jj(root, &["git", "push"])?;
    Ok("Pushed jj bookmarks to git remote".to_string())
}

pub fn push_bookmark(root: &Path, name: &str) -> Result<String, String> {
    run_jj(root, &["git", "push", "-b", name])?;
    Ok(format!("Pushed bookmark {name} to git remote"))
}

// ---------------------------------------------------------------------------
// Operation Log (`jj op log` / `jj op show` / `jj op restore`)

pub fn list_ops(root: &Path, limit: usize) -> Result<Vec<OpLogEntry>, String> {
    let lim = limit.to_string();
    let tmpl = concat!(
        r#"id ++ "\x1f""#,
        r#" ++ id.short(12) ++ "\x1f""#,
        r#" ++ if(current_operation, "1", "0") ++ "\x1f""#,
        r#" ++ time.start().ago() ++ "\x1f""#,
        r#" ++ user ++ "\x1f""#,
        r#" ++ description.first_line() ++ "\x1e""#,
    );
    let out = run_jj_read_str(root, &["op", "log", "-n", &lim, "--no-graph", "-T", tmpl])?;
    let mut ops = Vec::new();
    for rec in out.split('\x1e') {
        let rec = rec.trim_matches('\n');
        if rec.is_empty() {
            continue;
        }
        let parts: Vec<&str> = rec.split('\x1f').collect();
        if parts.len() < 6 {
            continue;
        }
        ops.push(OpLogEntry {
            id: parts[0].trim().to_string(),
            short_id: parts[1].trim().to_string(),
            is_current: parts[2].trim() == "1",
            age: compact_age(parts[3]),
            user: parts[4].trim().to_string(),
            description: if parts[5].trim().is_empty() {
                "(operation)".to_string()
            } else {
                parts[5].trim().to_string()
            },
        });
    }
    Ok(ops)
}

pub fn op_details(root: &Path, op_id: &str) -> Result<OpLogDetails, String> {
    let out = run_jj_read_str(root, &["op", "show", "--no-graph", op_id])?;
    Ok(OpLogDetails {
        id: op_id.to_string(),
        lines: out.lines().map(String::from).collect(),
    })
}

pub fn op_restore(root: &Path, op_id: &str) -> Result<String, String> {
    run_jj(root, &["op", "restore", op_id])?;
    let short = &op_id[..op_id.len().min(12)];
    Ok(format!("Restored repo to operation {short} (use u to undo)"))
}
