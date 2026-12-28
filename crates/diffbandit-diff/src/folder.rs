//! Recursive folder comparison model and symlink-safe filesystem utilities.
//!
//! Mirrors `diffbandit.nvim`'s `lua/diffbandit/folder/model.lua` while adding
//! zero-dependency streaming byte comparison (no external `md5sum`/`cmp`
//! subprocess overhead).

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Filesystem entry type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum FolderEntryKind {
    File = 0,
    Directory = 1,
    Link = 2,
    Other = 3,
}

impl FolderEntryKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Directory => "directory",
            Self::Link => "link",
            Self::Other => "unknown",
        }
    }
}

/// Comparison status of a folder row (direct or aggregated across descendants).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum FolderStatus {
    Same = 0,
    Pending = 1,
    Different = 2,
    TypeMismatch = 3,
    LeftOnly = 4,
    RightOnly = 5,
    Error = 6,
}

impl FolderStatus {
    pub const fn is_difference(self) -> bool {
        matches!(
            self,
            Self::Different
                | Self::TypeMismatch
                | Self::LeftOnly
                | Self::RightOnly
                | Self::Error
        )
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Same => "same",
            Self::Pending => "pending",
            Self::Different => "different",
            Self::TypeMismatch => "type_mismatch",
            Self::LeftOnly => "left_only",
            Self::RightOnly => "right_only",
            Self::Error => "error",
        }
    }

    pub const fn marker(self) -> &'static str {
        match self {
            Self::Same => "=",
            Self::Pending => "…",
            Self::Different => "≠",
            Self::TypeMismatch => "!",
            Self::LeftOnly => "←",
            Self::RightOnly => "→",
            Self::Error => "!",
        }
    }
}

/// Metadata for one side of a [`FolderRow`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderSideMeta {
    pub path: PathBuf,
    pub kind: FolderEntryKind,
    pub size: u64,
    pub mtime_secs: i64,
    pub mtime_nanos: u32,
    pub link_target: Option<String>,
    pub error: Option<String>,
}

/// One aligned row in a recursive folder comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderRow {
    pub rel: String,
    pub name: String,
    pub depth: usize,
    pub parent: Option<String>,
    pub kind: FolderEntryKind,
    pub left: Option<FolderSideMeta>,
    pub right: Option<FolderSideMeta>,
    pub direct_status: FolderStatus,
    pub status: FolderStatus,
    pub diff_count: usize,
    pub pending_count: usize,
    pub child_count: usize,
    pub sibling_last: bool,
}

/// Options controlling [`compare_folders`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderOptions {
    /// Substring patterns; when non-empty, only relative paths matching at
    /// least one pattern are included.
    pub include: Vec<String>,
    /// Substring patterns to exclude.
    pub exclude: Vec<String>,
    /// When `true` (default), same-size regular files are compared immediately
    /// via streaming byte comparison so rows resolve directly to `Same` or
    /// `Different`. When `false`, same-size files remain `Pending`.
    pub compare_contents: bool,
}

impl Default for FolderOptions {
    fn default() -> Self {
        Self {
            include: Vec::new(),
            exclude: Vec::new(),
            compare_contents: true,
        }
    }
}

/// Complete recursive folder comparison result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderComparison {
    pub left_root: PathBuf,
    pub right_root: PathBuf,
    pub left_file_count: usize,
    pub right_file_count: usize,
    pub rows: Vec<FolderRow>,
}

fn should_skip(rel: &str, opts: &FolderOptions) -> bool {
    for pat in &opts.exclude {
        if !pat.is_empty() && rel.contains(pat.as_str()) {
            return true;
        }
    }
    if opts.include.is_empty() {
        return false;
    }
    for pat in &opts.include {
        if !pat.is_empty() && rel.contains(pat.as_str()) {
            return false;
        }
    }
    true
}

fn metadata_mtime(meta: &fs::Metadata) -> (i64, u32) {
    match meta.modified() {
        Ok(st) => match st.duration_since(UNIX_EPOCH) {
            Ok(dur) => (dur.as_secs() as i64, dur.subsec_nanos()),
            Err(err) => {
                let dur = err.duration();
                (-(dur.as_secs() as i64), dur.subsec_nanos())
            }
        },
        Err(_) => (0, 0),
    }
}

fn entry_kind(meta: &fs::Metadata) -> FolderEntryKind {
    let ft = meta.file_type();
    if ft.is_symlink() {
        FolderEntryKind::Link
    } else if ft.is_dir() {
        FolderEntryKind::Directory
    } else if ft.is_file() {
        FolderEntryKind::File
    } else {
        FolderEntryKind::Other
    }
}

fn scan_tree(root: &Path, opts: &FolderOptions) -> BTreeMap<String, FolderSideMeta> {
    let mut entries = BTreeMap::new();

    fn walk(
        root: &Path,
        rel: &str,
        opts: &FolderOptions,
        entries: &mut BTreeMap<String, FolderSideMeta>,
    ) {
        let dir = if rel.is_empty() {
            root.to_path_buf()
        } else {
            root.join(rel)
        };
        let read_dir = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(err) => {
                if !rel.is_empty() {
                    let meta = fs::symlink_metadata(&dir).or_else(|_| fs::metadata(&dir)).ok();
                    let (secs, nanos) = meta.as_ref().map_or((0, 0), metadata_mtime);
                    entries.insert(
                        rel.to_string(),
                        FolderSideMeta {
                            path: dir,
                            kind: FolderEntryKind::Directory,
                            size: meta.as_ref().map_or(0, fs::Metadata::len),
                            mtime_secs: secs,
                            mtime_nanos: nanos,
                            link_target: None,
                            error: Some(err.to_string()),
                        },
                    );
                }
                return;
            }
        };

        for item in read_dir.flatten() {
            let name = item.file_name().to_string_lossy().into_owned();
            let child_rel = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            if should_skip(&child_rel, opts) {
                continue;
            }
            let full = item.path();
            match fs::symlink_metadata(&full) {
                Ok(meta) => {
                    let kind = entry_kind(&meta);
                    let link_target = if kind == FolderEntryKind::Link {
                        fs::read_link(&full)
                            .ok()
                            .map(|p| p.to_string_lossy().into_owned())
                    } else {
                        None
                    };
                    let (secs, nanos) = metadata_mtime(&meta);
                    let size = if kind == FolderEntryKind::File {
                        meta.len()
                    } else {
                        0
                    };
                    entries.insert(
                        child_rel.clone(),
                        FolderSideMeta {
                            path: full,
                            kind,
                            size,
                            mtime_secs: secs,
                            mtime_nanos: nanos,
                            link_target,
                            error: None,
                        },
                    );
                    if kind == FolderEntryKind::Directory {
                        walk(root, &child_rel, opts, entries);
                    }
                }
                Err(err) => {
                    entries.insert(
                        child_rel,
                        FolderSideMeta {
                            path: full,
                            kind: FolderEntryKind::Other,
                            size: 0,
                            mtime_secs: 0,
                            mtime_nanos: 0,
                            link_target: None,
                            error: Some(err.to_string()),
                        },
                    );
                }
            }
        }
    }

    walk(root, "", opts, &mut entries);
    entries
}

/// Fast streaming byte-for-byte file equality check (16 KiB chunks, zero
/// subprocesses, short-circuits on the first differing chunk).
pub fn files_equal(left: &Path, right: &Path) -> io::Result<bool> {
    let mut f1 = fs::File::open(left)?;
    let mut f2 = fs::File::open(right)?;
    let mut buf1 = [0u8; 16_384];
    let mut buf2 = [0u8; 16_384];
    loop {
        let n1 = read_chunk(&mut f1, &mut buf1)?;
        let n2 = read_chunk(&mut f2, &mut buf2)?;
        if n1 != n2 {
            return Ok(false);
        }
        if n1 == 0 {
            return Ok(true);
        }
        if buf1[..n1] != buf2[..n2] {
            return Ok(false);
        }
    }
}

fn read_chunk(file: &mut fs::File, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

fn compare_direct(
    left: Option<&FolderSideMeta>,
    right: Option<&FolderSideMeta>,
    compare_contents: bool,
) -> FolderStatus {
    if left.is_some_and(|m| m.error.is_some()) || right.is_some_and(|m| m.error.is_some()) {
        return FolderStatus::Error;
    }
    let (Some(l), Some(r)) = (left, right) else {
        return if left.is_some() {
            FolderStatus::LeftOnly
        } else if right.is_some() {
            FolderStatus::RightOnly
        } else {
            FolderStatus::Same
        };
    };
    if l.kind != r.kind {
        return FolderStatus::TypeMismatch;
    }
    match l.kind {
        FolderEntryKind::Directory | FolderEntryKind::Other => FolderStatus::Same,
        FolderEntryKind::Link => {
            if l.link_target == r.link_target {
                FolderStatus::Same
            } else {
                FolderStatus::Different
            }
        }
        FolderEntryKind::File => {
            if l.size != r.size {
                return FolderStatus::Different;
            }
            if !compare_contents {
                return FolderStatus::Pending;
            }
            if l.size == 0 {
                return FolderStatus::Same;
            }
            match files_equal(&l.path, &r.path) {
                Ok(true) => FolderStatus::Same,
                Ok(false) => FolderStatus::Different,
                Err(_) => FolderStatus::Error,
            }
        }
    }
}

fn cmp_rel_paths(a: &str, b: &str) -> Ordering {
    let mut ia = a.split('/');
    let mut ib = b.split('/');
    loop {
        match (ia.next(), ib.next()) {
            (Some(pa), Some(pb)) => match pa.cmp(pb) {
                Ordering::Equal => continue,
                ord => return ord,
            },
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
        }
    }
}

pub fn parent_rel(rel: &str) -> Option<String> {
    let (parent, _) = rel.rsplit_once('/')?;
    if parent.is_empty() {
        None
    } else {
        Some(parent.to_string())
    }
}

fn basename(rel: &str) -> String {
    rel.rsplit_once('/')
        .map_or_else(|| rel.to_string(), |(_, name)| name.to_string())
}

/// Scan and compare two directories recursively.
pub fn compare_folders(
    left_root: &Path,
    right_root: &Path,
    opts: &FolderOptions,
) -> Result<FolderComparison, String> {
    if !left_root.is_dir() {
        return Err(format!("not a directory: {}", left_root.display()));
    }
    if !right_root.is_dir() {
        return Err(format!("not a directory: {}", right_root.display()));
    }

    let left_entries = scan_tree(left_root, opts);
    let right_entries = scan_tree(right_root, opts);
    let left_file_count = left_entries
        .values()
        .filter(|e| e.kind == FolderEntryKind::File)
        .count();
    let right_file_count = right_entries
        .values()
        .filter(|e| e.kind == FolderEntryKind::File)
        .count();

    let mut all_rels: BTreeSet<String> = BTreeSet::new();
    all_rels.extend(left_entries.keys().cloned());
    all_rels.extend(right_entries.keys().cloned());

    let mut rel_list: Vec<String> = all_rels.into_iter().collect();
    rel_list.sort_by(|a, b| cmp_rel_paths(a, b));

    let mut rows = Vec::with_capacity(rel_list.len());
    let mut index_by_rel: BTreeMap<String, usize> = BTreeMap::new();

    for rel in rel_list {
        let left = left_entries.get(&rel).cloned();
        let right = right_entries.get(&rel).cloned();
        let kind = left
            .as_ref()
            .or(right.as_ref())
            .map_or(FolderEntryKind::Other, |m| m.kind);
        let direct = compare_direct(left.as_ref(), right.as_ref(), opts.compare_contents);
        let depth = rel.bytes().filter(|&b| b == b'/').count();
        let parent = parent_rel(&rel);
        let name = basename(&rel);
        let idx = rows.len();
        index_by_rel.insert(rel.clone(), idx);
        rows.push(FolderRow {
            rel,
            name,
            depth,
            parent,
            kind,
            left,
            right,
            direct_status: direct,
            status: direct,
            diff_count: usize::from(direct.is_difference()),
            pending_count: usize::from(direct == FolderStatus::Pending),
            child_count: 0,
            sibling_last: false,
        });
    }

    // Track sibling ordering and child counts per parent.
    let mut last_child_by_parent: BTreeMap<Option<String>, usize> = BTreeMap::new();
    for idx in 0..rows.len() {
        let parent = rows[idx].parent.clone();
        if let Some(ref p) = parent {
            if let Some(&pidx) = index_by_rel.get(p) {
                rows[pidx].child_count += 1;
            }
        }
        last_child_by_parent.insert(parent, idx);
    }
    for last_idx in last_child_by_parent.values() {
        rows[*last_idx].sibling_last = true;
    }

    // Bottom-up diff & pending aggregation into parent directories.
    for idx in (0..rows.len()).rev() {
        let (dc, pc, parent) = (
            rows[idx].diff_count,
            rows[idx].pending_count,
            rows[idx].parent.clone(),
        );
        if let Some(ref p) = parent {
            if let Some(&pidx) = index_by_rel.get(p) {
                rows[pidx].diff_count += dc;
                rows[pidx].pending_count += pc;
            }
        }
    }

    for row in &mut rows {
        if row.kind == FolderEntryKind::Directory && row.direct_status == FolderStatus::Same {
            if row.diff_count > 0 {
                row.status = FolderStatus::Different;
            } else if row.pending_count > 0 {
                row.status = FolderStatus::Pending;
            }
        }
    }

    Ok(FolderComparison {
        left_root: left_root.to_path_buf(),
        right_root: right_root.to_path_buf(),
        left_file_count,
        right_file_count,
        rows,
    })
}

/// Remove a file, symlink, or directory tree without following symlinks.
pub fn remove_path_recursive(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if meta.file_type().is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Copy a file, symlink, or directory tree without following symlinks.
pub fn copy_path_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        let target = fs::read_link(src)?;
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, dst)?;
            return Ok(());
        }
        #[cfg(not(unix))]
        {
            let _ = target;
            fs::copy(src, dst)?;
            return Ok(());
        }
    }
    if ft.is_dir() {
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_path_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
        return Ok(());
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(src, dst)?;
    let _ = fs::set_permissions(dst, meta.permissions());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "diffbandit-folder-test-{}-{tag}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn compare_folders_detects_same_diff_left_right_and_nested() {
        let root = temp_dir("basic");
        let left = root.join("left");
        let right = root.join("right");
        fs::create_dir_all(left.join("nested")).unwrap();
        fs::create_dir_all(right.join("nested")).unwrap();

        fs::write(left.join("same.txt"), b"equal\n").unwrap();
        fs::write(right.join("same.txt"), b"equal\n").unwrap();
        // Same byte length, different content -> must compare bytes!
        fs::write(left.join("diff.txt"), b"abcd\n").unwrap();
        fs::write(right.join("diff.txt"), b"abce\n").unwrap();
        fs::write(left.join("left_only.txt"), b"L").unwrap();
        fs::write(right.join("right_only.txt"), b"R").unwrap();
        fs::write(left.join("nested/inner.txt"), b"one").unwrap();
        fs::write(right.join("nested/inner.txt"), b"two").unwrap();

        let cmp = compare_folders(&left, &right, &FolderOptions::default()).unwrap();
        assert_eq!(cmp.left_file_count, 4);
        assert_eq!(cmp.right_file_count, 4);

        let by_rel: BTreeMap<&str, &FolderRow> =
            cmp.rows.iter().map(|r| (r.rel.as_str(), r)).collect();
        assert_eq!(by_rel["same.txt"].status, FolderStatus::Same);
        assert_eq!(by_rel["diff.txt"].status, FolderStatus::Different);
        assert_eq!(by_rel["left_only.txt"].status, FolderStatus::LeftOnly);
        assert_eq!(by_rel["right_only.txt"].status, FolderStatus::RightOnly);
        assert_eq!(by_rel["nested"].status, FolderStatus::Different);
        assert_eq!(by_rel["nested"].diff_count, 1);
        assert_eq!(by_rel["nested/inner.txt"].status, FolderStatus::Different);
        assert_eq!(by_rel["nested/inner.txt"].depth, 1);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn compare_folders_respects_filters_and_pending_mode() {
        let root = temp_dir("filters");
        let left = root.join("left");
        let right = root.join("right");
        fs::create_dir_all(&left).unwrap();
        fs::create_dir_all(&right).unwrap();
        fs::write(left.join("keep.rs"), b"1234").unwrap();
        fs::write(right.join("keep.rs"), b"1234").unwrap();
        fs::write(left.join("skip.log"), b"log").unwrap();
        fs::write(right.join("skip.log"), b"log").unwrap();

        let cmp = compare_folders(
            &left,
            &right,
            &FolderOptions {
                include: vec![],
                exclude: vec![".log".to_string()],
                compare_contents: false,
            },
        )
        .unwrap();
        assert_eq!(cmp.rows.len(), 1);
        assert_eq!(cmp.rows[0].rel, "keep.rs");
        assert_eq!(cmp.rows[0].status, FolderStatus::Pending);

        let _ = fs::remove_dir_all(&root);
    }
}
