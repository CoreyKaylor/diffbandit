//! Grouped flat-list and collapsible directory-tree model for the Files sidebar.
//!
//! Mirrors `diffbandit.nvim`'s commit panel grouping (`Merge Conflicts`,
//! `Changes`, `Unversioned Files`) with single-child directory compaction
//! (`crates/diffbandit-tui/src`) and pure navigation helpers.

use std::collections::{BTreeMap, HashSet};

use diffbandit_vcs::{FileEntry, FileStatus};

/// Display layout for the Files sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelViewMode {
    Tree,
    List,
}

impl PanelViewMode {
    pub const fn toggle(self) -> Self {
        match self {
            Self::Tree => Self::List,
            Self::List => Self::Tree,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Tree => "tree",
            Self::List => "list",
        }
    }
}

/// Visual row in the Files sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelRow {
    Section {
        title: &'static str,
        count: usize,
    },
    Dir {
        key: String,
        name: String,
        depth: usize,
        collapsed: bool,
        file_count: usize,
    },
    File {
        entry_index: usize,
        name: String,
        dir_hint: String,
        depth: usize,
    },
}

impl PanelRow {
    #[inline]
    pub const fn is_selectable(&self) -> bool {
        !matches!(self, Self::Section { .. })
    }

    #[inline]
    pub const fn entry_index(&self) -> Option<usize> {
        match self {
            Self::File { entry_index, .. } => Some(*entry_index),
            _ => None,
        }
    }

    #[inline]
    pub fn dir_key(&self) -> Option<&str> {
        match self {
            Self::Dir { key, .. } => Some(key.as_str()),
            _ => None,
        }
    }

    #[inline]
    pub const fn depth(&self) -> usize {
        match self {
            Self::Section { .. } => 0,
            Self::Dir { depth, .. } | Self::File { depth, .. } => *depth,
        }
    }
}

#[derive(Default)]
struct DirNode {
    dirs: BTreeMap<String, DirNode>,
    files: Vec<(String, usize)>,
}

impl DirNode {
    fn insert(&mut self, path: &str, entry_index: usize) {
        let normalized = path.replace('\\', "/");
        let parts: Vec<&str> = normalized.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            self.files.push((path.to_string(), entry_index));
            return;
        }
        let mut node = self;
        for dir in &parts[..parts.len() - 1] {
            node = node.dirs.entry((*dir).to_string()).or_default();
        }
        node.files
            .push((parts[parts.len() - 1].to_string(), entry_index));
    }

    fn total_files(&self) -> usize {
        self.files.len()
            + self
                .dirs
                .values()
                .map(DirNode::total_files)
                .sum::<usize>()
    }

    fn append_rows(
        &self,
        group_prefix: &str,
        parent_key: &str,
        depth: usize,
        collapsed: &HashSet<String>,
        out: &mut Vec<PanelRow>,
    ) {
        for (dir_name, child) in &self.dirs {
            // Compact single-child directory chains that contain no direct files.
            let mut label = dir_name.clone();
            let mut cur = child;
            while cur.files.is_empty() && cur.dirs.len() == 1 {
                let (next_name, next_node) = cur.dirs.iter().next().unwrap();
                label.push('/');
                label.push_str(next_name);
                cur = next_node;
            }
            let key = if parent_key.is_empty() {
                format!("{group_prefix}:{label}")
            } else {
                format!("{parent_key}/{label}")
            };
            let is_collapsed = collapsed.contains(&key);
            let file_count = cur.total_files();
            out.push(PanelRow::Dir {
                key: key.clone(),
                name: label,
                depth,
                collapsed: is_collapsed,
                file_count,
            });
            if !is_collapsed {
                cur.append_rows(group_prefix, &key, depth + 1, collapsed, out);
            }
        }

        let mut sorted_files = self.files.clone();
        sorted_files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (name, entry_index) in sorted_files {
            out.push(PanelRow::File {
                entry_index,
                name,
                dir_hint: String::new(),
                depth,
            });
        }
    }
}

fn split_name_and_dir(path: &str) -> (String, String) {
    let normalized = path.replace('\\', "/");
    match normalized.rsplit_once('/') {
        Some((dir, name)) if !name.is_empty() => (name.to_string(), dir.to_string()),
        _ => (normalized, String::new()),
    }
}

/// Build the grouped sidebar row list for `entries`.
#[cfg(test)]
pub fn build_rows(
    entries: &[FileEntry],
    mode: PanelViewMode,
    collapsed: &HashSet<String>,
) -> Vec<PanelRow> {
    build_rows_filtered(entries, mode, collapsed, "")
}

/// Build the grouped sidebar row list for `entries`, applying an optional
/// smart-case fuzzy path filter while preserving original `entry_index` values.
pub fn build_rows_filtered(
    entries: &[FileEntry],
    mode: PanelViewMode,
    collapsed: &HashSet<String>,
    filter: &str,
) -> Vec<PanelRow> {
    let mut conflicts: Vec<usize> = Vec::new();
    let mut changes: Vec<usize> = Vec::new();
    let mut untracked: Vec<usize> = Vec::new();

    for (idx, entry) in entries.iter().enumerate() {
        if !filter.trim().is_empty() && crate::fuzzy::fuzzy_score(filter, &entry.path).is_none() {
            continue;
        }
        match entry.status {
            FileStatus::Conflicted => conflicts.push(idx),
            FileStatus::Untracked => untracked.push(idx),
            _ => changes.push(idx),
        }
    }

    let groups: [(&'static str, &[usize]); 3] = [
        ("Merge Conflicts", &conflicts),
        ("Changes", &changes),
        ("Unversioned Files", &untracked),
    ];

    let mut rows = Vec::new();
    for (title, indices) in groups {
        if indices.is_empty() {
            continue;
        }
        rows.push(PanelRow::Section {
            title,
            count: indices.len(),
        });
        match mode {
            PanelViewMode::List => {
                for &idx in indices {
                    let (name, dir_hint) = split_name_and_dir(&entries[idx].path);
                    rows.push(PanelRow::File {
                        entry_index: idx,
                        name,
                        dir_hint,
                        depth: 0,
                    });
                }
            }
            PanelViewMode::Tree => {
                let mut root = DirNode::default();
                for &idx in indices {
                    root.insert(&entries[idx].path, idx);
                }
                root.append_rows(title, "", 0, collapsed, &mut rows);
            }
        }
    }

    rows
}

pub fn find_row_for_entry(rows: &[PanelRow], entry_index: usize) -> Option<usize> {
    rows.iter()
        .position(|r| r.entry_index() == Some(entry_index))
}

pub fn first_selectable_row(rows: &[PanelRow]) -> Option<usize> {
    rows.iter().position(PanelRow::is_selectable)
}

pub fn last_selectable_row(rows: &[PanelRow]) -> Option<usize> {
    rows.iter().rposition(PanelRow::is_selectable)
}

pub fn next_selectable_row(rows: &[PanelRow], current: usize, delta: isize) -> Option<usize> {
    if rows.is_empty() || delta == 0 {
        return None;
    }
    let step = if delta > 0 { 1isize } else { -1isize };
    let mut i = current as isize + step;
    while i >= 0 && (i as usize) < rows.len() {
        if rows[i as usize].is_selectable() {
            return Some(i as usize);
        }
        i += step;
    }
    None
}

/// Find the enclosing `PanelRow::Dir` row index for a nested file or subdir row.
pub fn parent_dir_row(rows: &[PanelRow], row_idx: usize) -> Option<usize> {
    let cur = rows.get(row_idx)?;
    let depth = cur.depth();
    if depth == 0 {
        return None;
    }
    for i in (0..row_idx).rev() {
        match &rows[i] {
            PanelRow::Section { .. } => return None,
            PanelRow::Dir { depth: d, .. } if *d == depth - 1 => return Some(i),
            _ => {}
        }
    }
    None
}

/// Collect visible file entry indices in sidebar display order.
pub fn visible_file_indices(rows: &[PanelRow]) -> Vec<usize> {
    rows.iter().filter_map(PanelRow::entry_index).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use diffbandit_vcs::StageState;

    fn mk(path: &str, status: FileStatus) -> FileEntry {
        FileEntry {
            path: path.to_string(),
            old_path: None,
            status,
            stage: StageState::Unstaged,
        }
    }

    #[test]
    fn groups_and_compacts_single_child_dirs() {
        let entries = vec![
            mk("crates/diffbandit-tui/src/app.rs", FileStatus::Modified),
            mk("crates/diffbandit-tui/src/main.rs", FileStatus::Modified),
            mk("conflict.rs", FileStatus::Conflicted),
            mk("notes/todo.md", FileStatus::Untracked),
        ];

        let rows = build_rows(&entries, PanelViewMode::Tree, &HashSet::new());
        // Section order: Merge Conflicts -> Changes -> Unversioned Files.
        assert!(matches!(
            rows[0],
            PanelRow::Section {
                title: "Merge Conflicts",
                count: 1
            }
        ));
        assert!(matches!(
            rows[1],
            PanelRow::File {
                entry_index: 2,
                depth: 0,
                ..
            }
        ));
        assert!(matches!(
            rows[2],
            PanelRow::Section {
                title: "Changes",
                count: 2
            }
        ));
        assert!(matches!(
            &rows[3],
            PanelRow::Dir {
                name,
                depth: 0,
                collapsed: false,
                file_count: 2,
                ..
            } if name == "crates/diffbandit-tui/src"
        ));
        assert!(matches!(
            &rows[4],
            PanelRow::File {
                entry_index: 0,
                name,
                depth: 1,
                ..
            } if name == "app.rs"
        ));
        assert_eq!(parent_dir_row(&rows, 4), Some(3));

        // Collapsing the compacted dir hides its files.
        let dir_key = rows[3].dir_key().unwrap().to_string();
        let mut collapsed = HashSet::new();
        collapsed.insert(dir_key);
        let rows2 = build_rows(&entries, PanelViewMode::Tree, &collapsed);
        assert!(find_row_for_entry(&rows2, 0).is_none());
        assert!(find_row_for_entry(&rows2, 1).is_none());
    }

    #[test]
    fn list_mode_splits_name_and_dir_hint() {
        let entries = vec![mk("src/ui/sidebar.rs", FileStatus::Modified)];
        let rows = build_rows(&entries, PanelViewMode::List, &HashSet::new());
        assert_eq!(rows.len(), 2);
        assert!(matches!(
            &rows[1],
            PanelRow::File {
                name,
                dir_hint,
                depth: 0,
                ..
            } if name == "sidebar.rs" && dir_hint == "src/ui"
        ));
    }
}
