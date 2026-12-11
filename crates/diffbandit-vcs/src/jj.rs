//! Jujutsu (`jj`) CLI backend.

use std::path::Path;
use std::process::Command;

use crate::{
    is_binary_bytes, read_file_lossy, CommitInfo, DiffScope, FileEntry, FileStatus, LoadedDiff,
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
    let tmpl = r#"change_id.shortest(8) ++ "\x1f" ++ commit_id.shortest(8) ++ "\x1f" ++ committer.timestamp().ago() ++ "\x1f" ++ author.name() ++ "\x1f" ++ bookmarks.join(",") ++ "\x1f" ++ description.first_line() ++ "\x1e""#;
    let out = run_jj_str(root, &["log", "-n", &lim, "--no-graph", "-T", tmpl])?;
    let mut commits = Vec::new();
    for rec in out.split('\x1e') {
        let rec = rec.trim_matches('\n');
        if rec.is_empty() {
            continue;
        }
        let parts: Vec<&str> = rec.split('\x1f').collect();
        if parts.len() < 6 {
            continue;
        }
        commits.push(CommitInfo {
            hash: parts[0].to_string(),
            short_hash: parts[0].to_string(),
            age: parts[2].to_string(),
            author: parts[3].to_string(),
            refs: parts[4].to_string(),
            subject: if parts[5].is_empty() {
                "(no description)".to_string()
            } else {
                parts[5].to_string()
            },
        });
    }
    Ok(commits)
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
