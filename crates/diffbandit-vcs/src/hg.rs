//! Mercurial (`hg`) backend for DiffBandit.
//!
//! Mirrors `diffbandit.nvim`'s `lua/diffbandit/hg/init.lua`:
//! - Working-copy & revision/commit/compare diffs (`hg status -C`, `hg cat`)
//! - File-level commit selection (`hg commit`, `--amend`, `hg add`, `hg revert`)
//! - Commit log & DAG (`hg log`), `hg graft` (cherry-pick), `hg backout` (revert)
//! - Branches & bookmarks (`hg bookmarks`, `hg branches`, `hg update`, `hg merge`, `hg pull`, `hg push`)
//! - 3-way merge conflict resolution (`hg resolve --list`, `ancestor(p1(), p2())`, `p1()`, `p2()`, `hg resolve -m`)

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use crate::{
    is_binary_bytes, is_svg_or_image_path, read_file_lossy, read_file_with_bytes, BranchDetails,
    BranchInfo, CommitDetails, CommitFileStat, CommitInfo, ConflictBlobs, DiffScope, FileBlobs,
    FileEntry, FileStatus, LoadedDiff, OperationOutcome, RepoSummary, StageState, UndoEntry,
    UndoTarget,
};

const NULL_NODE: &str = "0000000000000000000000000000000000000000";
const GIT_EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

fn selected_store() -> &'static Mutex<HashMap<PathBuf, HashSet<String>>> {
    static STORE: OnceLock<Mutex<HashMap<PathBuf, HashSet<String>>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn hg_bin() -> String {
    std::env::var("DIFFBANDIT_HG_BIN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "hg".to_string())
}

fn normalize_path(path: &str) -> String {
    path.replace('\\', "/")
}

fn is_null_node(rev: &str) -> bool {
    let t = rev.trim();
    t.is_empty()
        || t == "null"
        || t == GIT_EMPTY_TREE
        || t == NULL_NODE
        || t.bytes().all(|b| b == b'0')
}

fn hg_rev(rev: &str) -> &str {
    let t = rev.trim();
    if t.is_empty() || t == "HEAD" {
        "."
    } else if t == GIT_EMPTY_TREE {
        "null"
    } else {
        t
    }
}

pub fn is_available() -> bool {
    Command::new(hg_bin())
        .arg("--version")
        .env("HGPLAIN", "1")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn run_hg(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new(hg_bin())
        .current_dir(root)
        .env("HGPLAIN", "1")
        .arg("--noninteractive")
        .args(args)
        .output()
        .map_err(|e| format!("failed to run hg: {e}"))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        Err(if msg.is_empty() {
            format!("hg {} failed ({})", args.first().copied().unwrap_or(""), out.status)
        } else {
            msg
        })
    }
}

fn run_hg_text(root: &Path, args: &[&str]) -> Result<String, String> {
    let bytes = run_hg(root, args)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn find_root(start: &Path) -> Result<PathBuf, String> {
    let dir = if start.is_file() {
        start.parent().unwrap_or(start)
    } else {
        start
    };
    let out = run_hg_text(dir, &["root"])?;
    let trimmed = out.trim();
    if trimmed.is_empty() {
        Err("not a Mercurial repository".to_string())
    } else {
        Ok(PathBuf::from(trimmed))
    }
}

pub fn current_branch(root: &Path) -> Option<String> {
    let out = run_hg_text(root, &["branch"]).ok()?;
    let name = out.trim();
    if name.is_empty() {
        Some("default".to_string())
    } else {
        Some(name.to_string())
    }
}

fn resolve_nodes(root: &Path, revset: &str) -> Result<Vec<String>, String> {
    let out = run_hg_text(root, &["log", "-r", hg_rev(revset), "-T", "{node}\n"])?;
    Ok(out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToString::to_string)
        .collect())
}

fn resolve_single(root: &Path, rev: &str) -> Result<String, String> {
    if is_null_node(rev) {
        return Ok(NULL_NODE.to_string());
    }
    let nodes = resolve_nodes(root, rev)?;
    if nodes.len() != 1 {
        return Err(format!(
            "revision {rev} resolves to {} changesets",
            nodes.len()
        ));
    }
    Ok(nodes.into_iter().next().unwrap())
}

fn is_revision(root: &Path, rev: &str) -> bool {
    !rev.is_empty() && !rev.starts_with('-') && resolve_single(root, rev).is_ok()
}

fn default_branch(root: &Path) -> String {
    for cand in ["main", "master", "default"] {
        if is_revision(root, cand) {
            return cand.to_string();
        }
    }
    current_branch(root).unwrap_or_else(|| "default".to_string())
}

fn merge_base(root: &Path, left: &str, right: &str) -> Result<String, String> {
    let revset = format!("ancestor({}, {})", hg_rev(left), hg_rev(right));
    resolve_single(root, &revset)
}

fn cat_rev(root: &Path, rev: &str, path: &str) -> (String, bool, Option<Vec<u8>>) {
    let rev = hg_rev(rev);
    if is_null_node(rev) {
        return (String::new(), false, None);
    }
    let norm = normalize_path(path);
    match run_hg(root, &["cat", "-r", rev, "--", &norm]) {
        Ok(bytes) => {
            if is_binary_bytes(&bytes) {
                (
                    format!("[binary blob: {} bytes]\n", bytes.len()),
                    true,
                    Some(bytes),
                )
            } else {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                let keep = is_svg_or_image_path(Path::new(&norm));
                (text, false, keep.then_some(bytes))
            }
        }
        Err(_) => (String::new(), false, None),
    }
}

// ---------------------------------------------------------------------------
// Selection store (in-memory commit selection per repo root)

pub fn is_selected(root: &Path, path: &str) -> bool {
    let norm = normalize_path(path);
    selected_store()
        .lock()
        .ok()
        .and_then(|m| m.get(root).map(|s| s.contains(&norm)))
        .unwrap_or(false)
}

pub fn set_selected(root: &Path, path: &str, selected: bool) {
    let norm = normalize_path(path);
    if let Ok(mut map) = selected_store().lock() {
        let set = map.entry(root.to_path_buf()).or_default();
        if selected {
            set.insert(norm);
        } else {
            set.remove(&norm);
        }
    }
}

fn clear_selected(root: &Path) {
    if let Ok(mut map) = selected_store().lock() {
        map.remove(root);
    }
}

// ---------------------------------------------------------------------------
// Status parsing & file entries

#[derive(Debug, Clone)]
struct RawStatusItem {
    code: char,
    path: String,
    copy_source: Option<String>,
    is_rename: bool,
}

fn parse_status(output: &str, root: Option<&Path>, read_only: bool) -> Vec<FileEntry> {
    let mut raw: Vec<RawStatusItem> = Vec::new();
    let mut removed_set: HashSet<String> = HashSet::new();
    let mut last_added: Option<usize> = None;

    for line in output.lines() {
        if let Some(rest) = line.strip_prefix("  ") {
            if let Some(idx) = last_added.take() {
                raw[idx].copy_source = Some(normalize_path(rest));
            }
            continue;
        }
        let mut chars = line.chars();
        let Some(code) = chars.next() else {
            last_added = None;
            continue;
        };
        let Some(' ') = chars.next() else {
            last_added = None;
            continue;
        };
        let rest = chars.as_str();
        if rest.is_empty() || !matches!(code, 'M' | 'A' | 'R' | '!' | '?') {
            last_added = None;
            continue;
        }
        let path = normalize_path(rest);
        let idx = raw.len();
        raw.push(RawStatusItem {
            code,
            path: path.clone(),
            copy_source: None,
            is_rename: false,
        });
        match code {
            'R' => {
                removed_set.insert(path);
                last_added = None;
            }
            'A' => {
                last_added = Some(idx);
            }
            _ => {
                last_added = None;
            }
        }
    }

    let mut folded_removed: HashSet<String> = HashSet::new();
    for item in &mut raw {
        if item.code == 'A' {
            if let Some(ref src) = item.copy_source {
                if removed_set.contains(src) {
                    item.is_rename = true;
                    folded_removed.insert(src.clone());
                }
            }
        }
    }

    let mut entries = Vec::new();
    for item in raw {
        if item.code == 'R' && folded_removed.contains(&item.path) {
            continue;
        }
        let (status, old_path) = if item.is_rename {
            (FileStatus::Renamed, item.copy_source)
        } else {
            match item.code {
                'M' => (FileStatus::Modified, None),
                'A' => (FileStatus::Added, item.copy_source),
                'R' | '!' => (FileStatus::Deleted, None),
                '?' => (FileStatus::Untracked, None),
                _ => continue,
            }
        };
        let stage = if read_only {
            StageState::ReadOnly
        } else if root.is_some_and(|r| is_selected(r, &item.path)) {
            StageState::Staged
        } else if status == FileStatus::Untracked {
            StageState::Untracked
        } else {
            StageState::Unstaged
        };
        entries.push(FileEntry {
            path: item.path,
            old_path,
            status,
            stage,
        });
    }

    entries.sort_by(|a, b| a.path.cmp(&b.path));
    entries
}

pub fn unmerged_paths(root: &Path) -> Vec<String> {
    let Ok(out) = run_hg_text(root, &["resolve", "--list"]) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for line in out.lines() {
        if let Some(rest) = line.strip_prefix("U ") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                paths.push(normalize_path(trimmed));
            }
        }
    }
    paths.sort();
    paths
}

pub fn list_entries(root: &Path, scope: &DiffScope) -> Result<Vec<FileEntry>, String> {
    match scope {
        DiffScope::WorkingTree | DiffScope::Staged => {
            let out = run_hg_text(root, &["status", "-mardu", "-C"])?;
            let mut entries = parse_status(&out, Some(root), false);
            let conflicts = unmerged_paths(root);
            if !conflicts.is_empty() {
                let mut by_path: HashMap<String, usize> = entries
                    .iter()
                    .enumerate()
                    .map(|(i, e)| (e.path.clone(), i))
                    .collect();
                for path in conflicts {
                    let conflict_entry = FileEntry {
                        path: path.clone(),
                        old_path: None,
                        status: FileStatus::Conflicted,
                        stage: StageState::Unstaged,
                    };
                    if let Some(&idx) = by_path.get(&path) {
                        entries[idx] = conflict_entry;
                    } else {
                        by_path.insert(path, entries.len());
                        entries.push(conflict_entry);
                    }
                }
                entries.sort_by(|a, b| a.path.cmp(&b.path));
            }
            if matches!(scope, DiffScope::Staged) {
                entries.retain(|e| e.stage == StageState::Staged);
            }
            Ok(entries)
        }
        DiffScope::Compare { base, direct } => {
            let base_ref = base
                .as_deref()
                .map(str::to_string)
                .unwrap_or_else(|| default_branch(root));
            let resolved_base = if *direct {
                resolve_single(root, &base_ref)?
            } else {
                merge_base(root, &base_ref, ".")?
            };
            let out = run_hg_text(root, &["status", "--rev", &resolved_base, "-mardu", "-C"])?;
            Ok(parse_status(&out, Some(root), false))
        }
        DiffScope::Range {
            left,
            right,
            merge_base: use_mb,
        } => {
            let left_rev = if *use_mb {
                merge_base(root, left, right)?
            } else {
                resolve_single(root, left)?
            };
            let right_rev = resolve_single(root, right)?;
            let out = if is_null_node(&left_rev) {
                run_hg_text(root, &["status", "--change", &right_rev, "-mard", "-C"])?
            } else {
                run_hg_text(
                    root,
                    &["status", "--rev", &left_rev, "--rev", &right_rev, "-mard", "-C"],
                )?
            };
            Ok(parse_status(&out, None, true))
        }
        DiffScope::Commit(rev) => {
            let resolved = resolve_single(root, rev)?;
            let out = run_hg_text(root, &["status", "--change", &resolved, "-mard", "-C"])?;
            Ok(parse_status(&out, None, true))
        }
        DiffScope::Files { .. } | DiffScope::Folder { .. } => Ok(Vec::new()),
    }
}

pub fn load_diff(root: &Path, scope: &DiffScope, entry: &FileEntry) -> Result<LoadedDiff, String> {
    let left_path = entry.old_path.as_deref().unwrap_or(&entry.path);
    match scope {
        DiffScope::WorkingTree | DiffScope::Staged => {
            let (left_text, lb, left_bytes) = if entry.status == FileStatus::Untracked {
                (String::new(), false, None)
            } else {
                cat_rev(root, ".", left_path)
            };
            let full = root.join(&entry.path);
            let (right_text, rb, right_bytes) = if entry.status == FileStatus::Deleted {
                (String::new(), false, None)
            } else {
                read_file_with_bytes(&full)
            };
            Ok(LoadedDiff {
                left_text,
                right_text,
                left_label: format!("{left_path} (.)"),
                right_label: format!("{} (working copy)", entry.path),
                editable_path: (entry.status != FileStatus::Deleted).then_some(full),
                is_binary: lb || rb,
                left_bytes,
                right_bytes,
            })
        }
        DiffScope::Compare { base, direct } => {
            let base_ref = base
                .as_deref()
                .map(str::to_string)
                .unwrap_or_else(|| default_branch(root));
            let resolved_base = if *direct {
                resolve_single(root, &base_ref)?
            } else {
                merge_base(root, &base_ref, ".")?
            };
            let short = &resolved_base[..resolved_base.len().min(12)];
            let (left_text, lb, left_bytes) = cat_rev(root, &resolved_base, left_path);
            let full = root.join(&entry.path);
            let (right_text, rb, right_bytes) = if entry.status == FileStatus::Deleted {
                (String::new(), false, None)
            } else {
                read_file_with_bytes(&full)
            };
            Ok(LoadedDiff {
                left_text,
                right_text,
                left_label: format!("{left_path} ({short})"),
                right_label: format!("{} (working copy)", entry.path),
                editable_path: (entry.status != FileStatus::Deleted).then_some(full),
                is_binary: lb || rb,
                left_bytes,
                right_bytes,
            })
        }
        DiffScope::Range {
            left,
            right,
            merge_base: use_mb,
        } => {
            let left_rev = if *use_mb {
                merge_base(root, left, right)?
            } else {
                resolve_single(root, left)?
            };
            let right_rev = resolve_single(root, right)?;
            let short_l = &left_rev[..left_rev.len().min(12)];
            let short_r = &right_rev[..right_rev.len().min(12)];
            let (left_text, lb, left_bytes) = cat_rev(root, &left_rev, left_path);
            let (right_text, rb, right_bytes) = cat_rev(root, &right_rev, &entry.path);
            Ok(LoadedDiff {
                left_text,
                right_text,
                left_label: format!("{left_path} ({short_l})"),
                right_label: format!("{} ({short_r})", entry.path),
                editable_path: None,
                is_binary: lb || rb,
                left_bytes,
                right_bytes,
            })
        }
        DiffScope::Commit(rev) => {
            let resolved = resolve_single(root, rev)?;
            let p1 = resolve_single(root, &format!("p1({resolved})")).unwrap_or_else(|_| NULL_NODE.to_string());
            let short_l = if is_null_node(&p1) {
                "null"
            } else {
                &p1[..p1.len().min(12)]
            };
            let short_r = &resolved[..resolved.len().min(12)];
            let (left_text, lb, left_bytes) = cat_rev(root, &p1, left_path);
            let (right_text, rb, right_bytes) = cat_rev(root, &resolved, &entry.path);
            Ok(LoadedDiff {
                left_text,
                right_text,
                left_label: format!("{left_path} ({short_l})"),
                right_label: format!("{} ({short_r})", entry.path),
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

pub fn summary(root: &Path) -> RepoSummary {
    let branch = current_branch(root).unwrap_or_else(|| "default".to_string());
    let entries = list_entries(root, &DiffScope::WorkingTree).unwrap_or_default();
    let mut staged = 0usize;
    let mut unstaged = 0usize;
    let mut untracked = 0usize;
    let mut conflicted = 0usize;
    for e in &entries {
        if e.status == FileStatus::Conflicted {
            conflicted += 1;
        } else if e.stage == StageState::Staged {
            staged += 1;
        } else if e.status == FileStatus::Untracked {
            untracked += 1;
        } else {
            unstaged += 1;
        }
    }
    let head_subject = run_hg_text(root, &["log", "-r", ".", "-T", "{desc|firstline}"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    RepoSummary {
        branch,
        upstream: None,
        ahead: 0,
        behind: 0,
        staged_count: staged,
        unstaged_count: unstaged,
        untracked_count: untracked,
        conflicted_count: conflicted,
        head_subject,
    }
}

pub fn read_file_blobs(root: &Path, entry: &FileEntry) -> FileBlobs {
    let (head_text, hb, _) = cat_rev(root, ".", entry.old_path.as_deref().unwrap_or(&entry.path));
    let full = root.join(&entry.path);
    let (wt_text, wb) = read_file_lossy(&full);
    FileBlobs {
        head: (!head_text.is_empty()).then_some(head_text.clone()),
        index: (!head_text.is_empty()).then_some(head_text),
        worktree: full.exists().then_some(wt_text),
        is_binary: hb || wb,
    }
}

// ---------------------------------------------------------------------------
// Log & Commit Details

const LOG_TEMPLATE: &str = concat!(
    "{node}\\x1f",
    "{node|short}\\x1f",
    "{p1node} {p2node}\\x1f",
    "{author|person}\\x1f",
    "{date|shortdate}\\x1f",
    "{desc|firstline}\\x1f",
    "{branch}\\x1f",
    "{bookmarks}\\x1f",
    "{tags}\\x1f",
    "{phase}\\x1e"
);

fn split_parents(raw: &str) -> Vec<String> {
    raw.split_whitespace()
        .filter(|p| !is_null_node(p))
        .map(ToString::to_string)
        .collect()
}

fn build_refs(branch: &str, bookmarks: &str, tags: &str, is_wc: bool) -> Vec<String> {
    let mut refs = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |label: String| {
        if !label.is_empty() && seen.insert(label.clone()) {
            refs.push(label);
        }
    };
    if is_wc {
        if !branch.is_empty() {
            add(format!("@ -> {branch}"));
        } else {
            add("@".to_string());
        }
    } else if !branch.is_empty() && branch != "default" {
        add(branch.to_string());
    }
    for bm in bookmarks.split_whitespace() {
        add(bm.to_string());
    }
    for tag in tags.split_whitespace() {
        if tag != "tip" {
            add(format!("tag: {tag}"));
        }
    }
    refs
}

fn parse_log(output: &str, wc_node: Option<&str>) -> Vec<CommitInfo> {
    let mut commits = Vec::new();
    for raw_rec in output.split('\x1e') {
        let rec = raw_rec.trim_start_matches('\n');
        if rec.is_empty() {
            continue;
        }
        let fields: Vec<&str> = rec.split('\x1f').collect();
        let hash = fields.first().copied().unwrap_or("");
        if hash.is_empty() {
            continue;
        }
        let short_hash = fields
            .get(1)
            .copied()
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| hash[..hash.len().min(12)].to_string());
        let parents = split_parents(fields.get(2).copied().unwrap_or(""));
        let author = fields.get(3).copied().unwrap_or("").to_string();
        let age = fields.get(4).copied().unwrap_or("").to_string();
        let subject = fields
            .get(5)
            .copied()
            .filter(|s| !s.is_empty())
            .unwrap_or("(no description)")
            .to_string();
        let branch = fields.get(6).copied().unwrap_or("");
        let bookmarks = fields.get(7).copied().unwrap_or("");
        let tags = fields.get(8).copied().unwrap_or("");
        let phase = fields.get(9).copied().unwrap_or("");
        let is_head = wc_node.is_some_and(|wc| wc == hash);
        commits.push(CommitInfo {
            hash: hash.to_string(),
            short_hash,
            parents,
            age,
            author,
            refs: build_refs(branch, bookmarks, tags, is_head),
            is_head,
            subject,
            change_id_prefix_len: 0,
            commit_short: None,
            is_conflict: false,
            is_empty: false,
            is_immutable: phase == "public",
            is_divergent: false,
        });
    }
    commits
}

pub fn list_commits(root: &Path, limit: usize, all_branches: bool) -> Result<Vec<CommitInfo>, String> {
    list_commits_page(root, 0, limit, all_branches)
}

pub fn list_commits_page(
    root: &Path,
    skip: usize,
    limit: usize,
    all_branches: bool,
) -> Result<Vec<CommitInfo>, String> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let revset = if all_branches {
        "reverse(all())"
    } else {
        "reverse(ancestors(.))"
    };
    let limit_str = skip.saturating_add(limit).max(1).to_string();
    let out = run_hg_text(
        root,
        &["log", "-r", revset, "-l", &limit_str, "-T", LOG_TEMPLATE],
    )?;
    let wc = resolve_single(root, ".").ok();
    Ok(parse_log(&out, wc.as_deref())
        .into_iter()
        .skip(skip)
        .collect())
}

pub fn commit_details(root: &Path, hash: &str) -> Result<CommitDetails, String> {
    const DETAILS_TEMPLATE: &str = concat!(
        "{node}\\x1f",
        "{node|short}\\x1f",
        "{author|person}\\x1f",
        "{author|email}\\x1f",
        "{date|isodate}\\x1f",
        "{branch}\\x1f",
        "{bookmarks}\\x1f",
        "{tags}\\x1f",
        "{p1node} {p2node}\\x1f",
        "{desc}"
    );
    let out = run_hg_text(root, &["log", "-r", hg_rev(hash), "-T", DETAILS_TEMPLATE])?;
    let f: Vec<&str> = out.split('\x1f').collect();
    let full_hash = f.first().copied().unwrap_or(hash).to_string();
    let short_hash = f
        .get(1)
        .copied()
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| full_hash[..full_hash.len().min(12)].to_string());
    let author = f.get(2).copied().unwrap_or("").to_string();
    let email = f.get(3).copied().unwrap_or("").to_string();
    let date = f.get(4).copied().unwrap_or("").to_string();
    let refs = build_refs(
        f.get(5).copied().unwrap_or(""),
        f.get(6).copied().unwrap_or(""),
        f.get(7).copied().unwrap_or(""),
        false,
    );
    let parents = split_parents(f.get(8).copied().unwrap_or(""));
    let message_lines = f
        .get(9)
        .copied()
        .unwrap_or("")
        .trim_end()
        .lines()
        .map(ToString::to_string)
        .collect();

    let mut files = Vec::new();
    if let Ok(st_out) = run_hg_text(root, &["status", "--change", &full_hash, "-mard", "-C"]) {
        for entry in parse_status(&st_out, None, true) {
            files.push(CommitFileStat {
                status: entry.status.code(),
                path: entry.path,
                old_path: entry.old_path,
                added: 0,
                removed: 0,
                is_binary: false,
            });
        }
    }

    Ok(CommitDetails {
        hash: full_hash,
        short_hash,
        parents,
        refs,
        author: author.clone(),
        author_email: email.clone(),
        author_date: date.clone(),
        committer: author,
        committer_email: email,
        committer_date: date,
        message_lines,
        files,
    })
}

// ---------------------------------------------------------------------------
// File selection, commit, amend, discard

pub fn toggle_stage_file(root: &Path, entry: &FileEntry) -> Result<String, String> {
    let (msg, _) = toggle_stage_file_undoable(root, entry)?;
    Ok(msg)
}

pub fn toggle_stage_file_undoable(
    root: &Path,
    entry: &FileEntry,
) -> Result<(String, UndoEntry), String> {
    let was_selected = is_selected(root, &entry.path);
    let now_selected = !was_selected;
    set_selected(root, &entry.path, now_selected);
    let verb = if now_selected { "Selected" } else { "Deselected" };
    let msg = format!("{verb} {} for hg commit", entry.path);
    Ok((
        msg.clone(),
        UndoEntry {
            description: msg,
            target: UndoTarget::HgFileSelect {
                path: entry.path.clone(),
                before: was_selected,
                after: now_selected,
            },
        },
    ))
}

pub fn discard_file(root: &Path, entry: &FileEntry) -> Result<(String, UndoEntry), String> {
    let full = root.join(&entry.path);
    let before = std::fs::read(&full).ok();
    let norm = normalize_path(&entry.path);
    run_hg_text(root, &["revert", "--no-backup", "--", &norm])?;
    set_selected(root, &entry.path, false);
    let after = std::fs::read(&full).ok();
    let msg = format!("Reverted {}", entry.path);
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

pub fn head_commit_message(root: &Path) -> Result<String, String> {
    let out = run_hg_text(root, &["log", "-r", ".", "-T", "{desc}"])?;
    Ok(out.trim_end_matches('\n').to_string())
}

pub fn commit(root: &Path, message: &str, amend: bool) -> Result<String, String> {
    if !unmerged_paths(root).is_empty() {
        return Err("merge conflicts must be resolved before committing".to_string());
    }
    let out = run_hg_text(root, &["status", "-mardu", "-C"])?;
    let entries = parse_status(&out, Some(root), false);
    let merging = run_hg_text(root, &["log", "-r", "p2()", "-T", "{node}"])
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);

    let mut paths: Vec<String> = Vec::new();
    let mut to_add: Vec<String> = Vec::new();
    let mut partial = false;
    for entry in &entries {
        if is_selected(root, &entry.path) {
            paths.push(entry.path.clone());
            if entry.status == FileStatus::Renamed {
                if let Some(ref old) = entry.old_path {
                    paths.push(old.clone());
                }
            }
            if entry.status == FileStatus::Untracked {
                to_add.push(entry.path.clone());
            }
        } else if entry.status != FileStatus::Untracked {
            partial = true;
        }
    }

    if merging && partial {
        return Err(
            "Mercurial cannot partially commit a merge; select every changed file".to_string(),
        );
    }
    if !merging && !amend && paths.is_empty() {
        return Err(if entries.is_empty() {
            "nothing to commit".to_string()
        } else {
            "no files selected; select files with Space first".to_string()
        });
    }

    if !to_add.is_empty() {
        let mut add_args = vec!["add", "--"];
        for p in &to_add {
            add_args.push(p.as_str());
        }
        run_hg_text(root, &add_args)?;
    }

    let mut args = vec!["commit", "-m", message];
    if amend {
        args.push("--amend");
    }
    if partial {
        if paths.is_empty() {
            args.push("-X");
            args.push("glob:**");
        } else {
            args.push("--");
            for p in &paths {
                args.push(p.as_str());
            }
        }
    }
    run_hg_text(root, &args)?;
    clear_selected(root);
    Ok(if amend {
        "Amended Mercurial changeset".to_string()
    } else {
        "Committed Mercurial changeset".to_string()
    })
}

pub fn ignore_pattern(root: &Path, pattern: &str) -> Result<(String, UndoEntry), String> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return Err("ignore pattern cannot be empty".to_string());
    }
    let hgignore = root.join(".hgignore");
    let before = std::fs::read(&hgignore).ok();
    let mut lines: Vec<String> = before
        .as_ref()
        .map(|b| {
            String::from_utf8_lossy(b)
                .lines()
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    if lines.iter().any(|l| l.trim() == trimmed) {
        return Err(format!("{trimmed} is already in .hgignore"));
    }
    if !lines.iter().any(|l| l.trim() == "syntax: glob") {
        lines.push("syntax: glob".to_string());
    }
    lines.push(trimmed.to_string());
    let mut content = lines.join("\n");
    content.push('\n');
    let after = content.into_bytes();
    std::fs::write(&hgignore, &after)
        .map_err(|e| format!("failed to write .hgignore: {e}"))?;
    let msg = format!("Added {trimmed} to .hgignore");
    Ok((
        msg.clone(),
        UndoEntry {
            description: msg,
            target: UndoTarget::WorktreeFile {
                path: ".hgignore".to_string(),
                before,
                after: Some(after),
            },
        },
    ))
}

// ---------------------------------------------------------------------------
// Branches & Bookmarks

pub fn list_branches(root: &Path) -> Result<Vec<BranchInfo>, String> {
    let mut branches = Vec::new();
    let mut seen = HashSet::new();
    let cur_branch = current_branch(root).unwrap_or_else(|| "default".to_string());

    if let Ok(bm_out) = run_hg_text(
        root,
        &[
            "bookmarks",
            "-T",
            "{bookmark}\\x1f{node|short}\\x1f{if(active, 'true', '')}\\n",
        ],
    ) {
        for line in bm_out.lines() {
            let mut parts = line.split('\x1f');
            let name = parts.next().unwrap_or("").trim();
            let oid = parts.next().unwrap_or("").trim();
            let active = parts.next().unwrap_or("").trim();
            if !name.is_empty() && seen.insert(name.to_string()) {
                branches.push(BranchInfo {
                    name: name.to_string(),
                    refname: name.to_string(),
                    short_hash: oid.to_string(),
                    age: String::new(),
                    author: String::new(),
                    upstream: None,
                    track: String::new(),
                    ahead_upstream: 0,
                    behind_upstream: 0,
                    subject: String::new(),
                    is_current: matches!(active, "true" | "True" | "*") || active == name,
                    is_remote: false,
                });
            }
        }
    }

    if let Ok(br_out) = run_hg_text(root, &["branches", "-T", "{branch}\\x1f{node|short}\\n"]) {
        for line in br_out.lines() {
            let mut parts = line.split('\x1f');
            let name = parts.next().unwrap_or("").trim();
            let oid = parts.next().unwrap_or("").trim();
            if !name.is_empty() && seen.insert(name.to_string()) {
                branches.push(BranchInfo {
                    name: name.to_string(),
                    refname: name.to_string(),
                    short_hash: oid.to_string(),
                    age: String::new(),
                    author: String::new(),
                    upstream: None,
                    track: String::new(),
                    ahead_upstream: 0,
                    behind_upstream: 0,
                    subject: String::new(),
                    is_current: name == cur_branch,
                    is_remote: false,
                });
            }
        }
    }

    branches.sort_by(|a, b| b.is_current.cmp(&a.is_current).then_with(|| a.name.cmp(&b.name)));
    Ok(branches)
}

pub fn branch_details(root: &Path, branch: &BranchInfo) -> Result<BranchDetails, String> {
    let base_ref = default_branch(root);
    let mb = merge_base(root, &base_ref, &branch.name).ok();
    let ahead_nodes = resolve_nodes(root, &format!("only({}, {})", branch.name, base_ref))
        .unwrap_or_default();
    let behind_nodes = resolve_nodes(root, &format!("only({}, {})", base_ref, branch.name))
        .unwrap_or_default();
    let div_rev = if let Some(ref m) = mb {
        format!("reverse(({m}::{}) + ({m}::{base_ref}))", branch.name)
    } else {
        format!("reverse(ancestors({}))", branch.name)
    };
    let wc = resolve_single(root, ".").ok();
    let divergence_commits = run_hg_text(root, &["log", "-r", &div_rev, "-l", "14", "-T", LOG_TEMPLATE])
        .map(|o| parse_log(&o, wc.as_deref()))
        .unwrap_or_default();

    let mut changed_files = Vec::new();
    if let Some(ref m) = mb {
        if branch.name != base_ref {
            if let Ok(st_out) =
                run_hg_text(root, &["status", "--rev", m, "--rev", &branch.name, "-mard", "-C"])
            {
                for e in parse_status(&st_out, None, true) {
                    changed_files.push(CommitFileStat {
                        status: e.status.code(),
                        path: e.path,
                        old_path: e.old_path,
                        added: 0,
                        removed: 0,
                        is_binary: false,
                    });
                }
            }
        }
    }

    let (mb_short, mb_subject, mb_age) = mb
        .as_deref()
        .and_then(|m| {
            run_hg_text(root, &["log", "-r", m, "-T", "{node|short}\\x1f{desc|firstline}\\x1f{date|shortdate}"])
                .ok()
        })
        .map(|s| {
            let p: Vec<&str> = s.split('\x1f').collect();
            (
                p.first().copied().map(ToString::to_string),
                p.get(1).copied().unwrap_or("").to_string(),
                p.get(2).copied().unwrap_or("").to_string(),
            )
        })
        .unwrap_or((None, String::new(), String::new()));

    Ok(BranchDetails {
        name: branch.name.clone(),
        is_current: branch.is_current,
        is_remote: false,
        upstream: None,
        ahead_upstream: 0,
        behind_upstream: 0,
        base_ref,
        merge_base_hash: mb.clone(),
        merge_base_short: mb_short,
        merge_base_subject: mb_subject,
        merge_base_age: mb_age,
        ahead_base: ahead_nodes.len(),
        behind_base: behind_nodes.len(),
        is_merged: mb.is_some() && ahead_nodes.is_empty(),
        divergence_commits,
        changed_files,
    })
}

pub fn checkout_branch(root: &Path, name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("branch or bookmark name is required".to_string());
    }
    run_hg_text(root, &["update", "--", trimmed])?;
    Ok(format!("Updated to {trimmed}"))
}

pub fn create_branch(root: &Path, name: &str, rev: Option<&str>) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("bookmark name is required".to_string());
    }
    let mut args = vec!["bookmark"];
    if let Some(r) = rev.filter(|s| !s.trim().is_empty()) {
        args.push("-r");
        args.push(hg_rev(r));
    }
    args.push("--");
    args.push(trimmed);
    run_hg_text(root, &args)?;
    Ok(format!("Created bookmark {trimmed}"))
}

pub fn delete_branch(root: &Path, name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("bookmark name is required".to_string());
    }
    run_hg_text(root, &["bookmark", "-d", "--", trimmed])?;
    Ok(format!("Deleted bookmark {trimmed}"))
}

pub fn merge_branch(root: &Path, name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("branch or bookmark name is required".to_string());
    }
    let res = run_hg_text(root, &["merge", "--", trimmed]);
    if !unmerged_paths(root).is_empty() {
        return Ok(format!("Merge of {trimmed} paused with conflicts"));
    }
    res?;
    Ok(format!("Merged {trimmed}"))
}

// ---------------------------------------------------------------------------
// History actions & Remotes

pub fn cherry_pick(root: &Path, rev: &str) -> Result<OperationOutcome, String> {
    let res = run_hg_text(root, &["graft", "--", hg_rev(rev)]);
    let conflicted = !unmerged_paths(root).is_empty();
    if conflicted {
        return Ok(OperationOutcome {
            message: format!("Graft of {rev} paused with conflicts"),
            conflicted: true,
        });
    }
    res?;
    Ok(OperationOutcome {
        message: format!("Grafted {}", &rev[..rev.len().min(12)]),
        conflicted: false,
    })
}

pub fn revert_commit(root: &Path, rev: &str, no_commit: bool) -> Result<OperationOutcome, String> {
    let mut args = vec!["backout", "-r", hg_rev(rev)];
    if no_commit {
        args.push("--no-commit");
    }
    let res = run_hg_text(root, &args);
    let conflicted = !unmerged_paths(root).is_empty();
    if conflicted {
        return Ok(OperationOutcome {
            message: format!("Backout of {rev} paused with conflicts"),
            conflicted: true,
        });
    }
    res?;
    Ok(OperationOutcome {
        message: format!("Backed out {}", &rev[..rev.len().min(12)]),
        conflicted: false,
    })
}

pub fn fetch(root: &Path) -> Result<String, String> {
    let out = run_hg_text(root, &["pull"])?;
    let trimmed = out.trim();
    Ok(if trimmed.is_empty() {
        "Pulled changes".to_string()
    } else {
        trimmed.lines().last().unwrap_or(trimmed).to_string()
    })
}

pub fn pull(root: &Path) -> Result<String, String> {
    let out = run_hg_text(root, &["pull", "-u"])?;
    let trimmed = out.trim();
    Ok(if trimmed.is_empty() {
        "Pulled and updated".to_string()
    } else {
        trimmed.lines().last().unwrap_or(trimmed).to_string()
    })
}

pub fn push(root: &Path) -> Result<String, String> {
    let out = run_hg_text(root, &["push"])?;
    let trimmed = out.trim();
    Ok(if trimmed.is_empty() {
        "Pushed changes".to_string()
    } else {
        trimmed.lines().last().unwrap_or(trimmed).to_string()
    })
}

pub fn is_ancestor(root: &Path, rev: &str, descendant: &str) -> bool {
    let revset = format!("{} and ancestors({})", hg_rev(rev), hg_rev(descendant));
    resolve_nodes(root, &revset).is_ok_and(|n| !n.is_empty())
}

pub fn is_worktree_dirty(root: &Path) -> bool {
    run_hg_text(root, &["status", "-mard"]).is_ok_and(|s| !s.trim().is_empty())
}

pub fn short_commit(root: &Path, rev: &str) -> Option<String> {
    run_hg_text(root, &["log", "-r", hg_rev(rev), "-T", "{node|short}"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

// ---------------------------------------------------------------------------
// 3-Way Merge Conflicts

fn parent_label(root: &Path, rev: &str, fallback: &str) -> String {
    run_hg_text(root, &["log", "-r", rev, "-T", "{branch} ({node|short})"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

pub fn load_conflict(root: &Path, entry: &FileEntry) -> Result<ConflictBlobs, String> {
    let norm = normalize_path(&entry.path);
    let (base, bb, _) = cat_rev(root, "ancestor(p1(), p2())", &norm);
    let (local, lb, _) = cat_rev(root, "p1()", &norm);
    let (remote, rb, _) = cat_rev(root, "p2()", &norm);
    let (worktree, wb) = read_file_lossy(&root.join(&norm));
    Ok(ConflictBlobs {
        path: norm,
        base,
        local,
        remote,
        worktree,
        local_label: parent_label(root, "p1()", "p1 (local)"),
        remote_label: parent_label(root, "p2()", "p2 (other)"),
        is_binary: bb || lb || rb || wb,
    })
}

pub fn save_resolved_conflict(root: &Path, path: &str, content: &str) -> Result<String, String> {
    let norm = normalize_path(path);
    let full = root.join(&norm);
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory: {e}"))?;
    }
    std::fs::write(&full, content.as_bytes())
        .map_err(|e| format!("failed to write {}: {e}", full.display()))?;
    run_hg_text(root, &["resolve", "-m", "--", &norm])?;
    Ok(format!("Resolved {norm}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_status_folds_renames_and_classifies_codes() {
        let sample = "M src/main.rs\nA src/new.rs\n  src/old.rs\nR src/old.rs\n! missing.txt\n? untracked.txt\n";
        let entries = parse_status(sample, None, false);
        assert_eq!(entries.len(), 4);
        let by_path: HashMap<&str, &FileEntry> =
            entries.iter().map(|e| (e.path.as_str(), e)).collect();
        assert_eq!(by_path["src/main.rs"].status, FileStatus::Modified);
        assert_eq!(by_path["src/new.rs"].status, FileStatus::Renamed);
        assert_eq!(
            by_path["src/new.rs"].old_path.as_deref(),
            Some("src/old.rs")
        );
        assert_eq!(by_path["missing.txt"].status, FileStatus::Deleted);
        assert_eq!(by_path["untracked.txt"].status, FileStatus::Untracked);
    }

    #[test]
    fn parse_log_extracts_commits_parents_and_refs() {
        let sample = concat!(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\x1f",
            "aaaaaaaaaaaa\x1f",
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb 0000000000000000000000000000000000000000\x1f",
            "Alice\x1f",
            "2026-01-01\x1f",
            "Initial commit\x1f",
            "default\x1f",
            "main\x1f",
            "tip v1.0\x1f",
            "draft\x1e"
        );
        let commits = parse_log(sample, Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
        assert_eq!(commits.len(), 1);
        let c = &commits[0];
        assert!(c.is_head);
        assert_eq!(c.parents, vec!["bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"]);
        assert_eq!(c.refs, vec!["@ -> default", "main", "tag: v1.0"]);
        assert_eq!(c.subject, "Initial commit");
    }
}
