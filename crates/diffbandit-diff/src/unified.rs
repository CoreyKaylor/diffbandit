//! Unified diff parser for `diffbandit pager` (`git diff`, `git show`,
//! `git log -p`, `git stash show -p`, or plain `diff -u`).
//!
//! Strips incoming ANSI escape sequences, tracks exact hunk line counts from
//! `@@ -l,lc +r,rc @@` headers so deleted lines beginning with `--- ` or
//! `diff --git ` are never misread as headers, unquotes C-style git paths, and
//! preserves combined (`diff --cc` / `diff --combined`) blocks cleanly.

/// File-level change status parsed from unified diff headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnifiedFileStatus {
    #[default]
    Modified,
    Added,
    Deleted,
    Renamed,
    Copied,
}

/// One unified hunk (`@@ -l,lc +r,rc @@`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnifiedHunk {
    pub left_start: usize,
    pub left_count: usize,
    pub right_start: usize,
    pub right_count: usize,
    pub heading: Option<String>,
    pub left_lines: Vec<String>,
    pub right_lines: Vec<String>,
    pub left_eol: bool,
    pub right_eol: bool,
}

/// One 2-way file entry parsed from a unified diff stream.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UnifiedFile {
    pub old_path: Option<String>,
    pub new_path: Option<String>,
    pub status: UnifiedFileStatus,
    pub old_mode: Option<String>,
    pub new_mode: Option<String>,
    pub similarity: Option<u8>,
    pub binary: bool,
    pub binary_notice: Option<String>,
    pub hunks: Vec<UnifiedHunk>,
}

/// Top-level block in a parsed unified diff stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnifiedBlock {
    /// Commit metadata, message, or diffstat lines outside file sections.
    Preamble(Vec<String>),
    /// Standard 2-way unified diff file with hunks (or rename/mode/binary notice).
    File(UnifiedFile),
    /// Combined merge diff (`diff --cc` / `diff --combined`) preserved verbatim.
    RawFile {
        header: String,
        path: String,
        lines: Vec<String>,
    },
}

/// Strip ANSI CSI and OSC escape sequences from a string.
pub fn strip_ansi(s: &str) -> String {
    if !s.as_bytes().contains(&0x1b) {
        return s.to_string();
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            if i + 1 < bytes.len() && bytes[i + 1] == b'[' {
                // CSI: ESC [ params intermediates final (@..=~)
                i += 2;
                while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
                continue;
            } else if i + 1 < bytes.len() && bytes[i + 1] == b']' {
                // OSC: ESC ] ... (BEL | ST)
                i += 2;
                while i < bytes.len() {
                    if bytes[i] == 0x07 {
                        i += 1;
                        break;
                    }
                    if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Unquote a C-style git quoted path (`"a/foo bar.rs"` -> `a/foo bar.rs`).
fn unquote_git_path(path: &str) -> String {
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"' {
        let inner = &bytes[1..bytes.len() - 1];
        let mut out = Vec::with_capacity(inner.len());
        let mut i = 0;
        while i < inner.len() {
            if inner[i] == b'\\' && i + 1 < inner.len() {
                let next = inner[i + 1];
                if (b'0'..=b'7').contains(&next) && i + 3 < inner.len() {
                    let d1 = inner[i + 1] - b'0';
                    let d2 = inner[i + 2].saturating_sub(b'0');
                    let d3 = inner[i + 3].saturating_sub(b'0');
                    if inner[i + 2] >= b'0'
                        && inner[i + 2] <= b'7'
                        && inner[i + 3] >= b'0'
                        && inner[i + 3] <= b'7'
                    {
                        let val = ((d1 as u16) * 64 + (d2 as u16) * 8 + (d3 as u16)) as u8;
                        out.push(val);
                        i += 4;
                        continue;
                    }
                }
                let mapped = match next {
                    b'"' => b'"',
                    b'\\' => b'\\',
                    b'n' => b'\n',
                    b't' => b'\t',
                    b'r' => b'\r',
                    b'b' => 0x08,
                    b'f' => 0x0c,
                    b'a' => 0x07,
                    b'v' => 0x0b,
                    other => other,
                };
                out.push(mapped);
                i += 2;
            } else {
                out.push(inner[i]);
                i += 1;
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    } else {
        path.to_string()
    }
}

fn strip_git_prefix(path: String) -> String {
    if path == "/dev/null" {
        return path;
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 2
        && matches!(bytes[0], b'a' | b'b' | b'c' | b'i' | b'w' | b'o')
        && bytes[1] == b'/'
    {
        path[2..].to_string()
    } else {
        path
    }
}

fn read_git_token(s: &str, start: usize) -> (Option<String>, usize) {
    let bytes = s.as_bytes();
    let mut pos = start;
    while pos < bytes.len() && bytes[pos] == b' ' {
        pos += 1;
    }
    if pos >= bytes.len() {
        return (None, pos);
    }
    if bytes[pos] == b'"' {
        let mut i = pos + 1;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                i += 2;
            } else if bytes[i] == b'"' {
                return (Some(unquote_git_path(&s[pos..=i])), i + 1);
            } else {
                i += 1;
            }
        }
        return (Some(unquote_git_path(&s[pos..])), bytes.len());
    }
    // Look for ` b/` (or ` w/`/` c/`/` i/`/` o/`) boundary for unquoted paths with spaces.
    for j in pos..bytes.len().saturating_sub(2) {
        if bytes[j] == b' '
            && matches!(bytes[j + 1], b'b' | b'w' | b'c' | b'i' | b'o')
            && bytes[j + 2] == b'/'
        {
            return (Some(s[pos..j].to_string()), j + 1);
        }
    }
    if let Some(rel) = s[pos..].find(' ') {
        let end = pos + rel;
        return (Some(s[pos..end].to_string()), end + 1);
    }
    (Some(s[pos..].to_string()), bytes.len())
}

fn parse_diff_git_line(line: &str) -> (Option<String>, Option<String>) {
    let Some(rest) = line.strip_prefix("diff --git ") else {
        return (None, None);
    };
    let (left, pos) = read_git_token(rest, 0);
    let (right, _) = read_git_token(rest, pos);
    (left.map(strip_git_prefix), right.map(strip_git_prefix))
}

fn parse_file_marker(line: &str, prefix: &str) -> Option<String> {
    let rest = line.strip_prefix(prefix)?;
    let before_tab = rest.split('\t').next().unwrap_or(rest);
    let unquoted = unquote_git_path(before_tab);
    Some(strip_git_prefix(unquoted))
}

fn parse_hunk_header(line: &str) -> Option<UnifiedHunk> {
    let rest = line.strip_prefix("@@ -")?;
    let (ranges, heading_raw) = rest.split_once(" @@")?;
    let (left_part, right_part) = ranges.split_once(" +")?;

    let (ls, lc) = match left_part.split_once(',') {
        Some((s, c)) => (s.parse::<usize>().ok()?, c.parse::<usize>().ok()?),
        None => (left_part.parse::<usize>().ok()?, 1),
    };
    let (rs, rc) = match right_part.split_once(',') {
        Some((s, c)) => (s.parse::<usize>().ok()?, c.parse::<usize>().ok()?),
        None => (right_part.parse::<usize>().ok()?, 1),
    };
    let heading = heading_raw.strip_prefix(' ').unwrap_or(heading_raw);
    let heading = if heading.is_empty() {
        None
    } else {
        Some(heading.to_string())
    };

    Some(UnifiedHunk {
        left_start: ls,
        left_count: lc,
        right_start: rs,
        right_count: rc,
        heading,
        left_lines: Vec::new(),
        right_lines: Vec::new(),
        left_eol: true,
        right_eol: true,
    })
}

fn is_commit_header(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("commit ") else {
        return false;
    };
    let hash = rest.split_whitespace().next().unwrap_or("");
    hash.len() >= 7 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_new_file_start(lines: &[String], idx: usize, allow_bare_markers: bool) -> bool {
    let Some(line) = lines.get(idx) else {
        return false;
    };
    if line.starts_with("diff --git ")
        || line.starts_with("diff --cc ")
        || line.starts_with("diff --combined ")
        || is_commit_header(line)
    {
        return true;
    }
    if allow_bare_markers
        && line.starts_with("--- ")
        && lines.get(idx + 1).is_some_and(|n| n.starts_with("+++ "))
    {
        return true;
    }
    false
}

/// Parse unified diff text into an ordered list of [`UnifiedBlock`]s.
pub fn parse_unified_diff(input: &str) -> Vec<UnifiedBlock> {
    let clean_lines: Vec<String> = input
        .split('\n')
        .map(|l| strip_ansi(l.strip_suffix('\r').unwrap_or(l)))
        .collect();
    // Drop the trailing empty element produced by a final `\n`.
    let n = if input.ends_with('\n') && !clean_lines.is_empty() {
        clean_lines.len() - 1
    } else {
        clean_lines.len()
    };

    let mut blocks: Vec<UnifiedBlock> = Vec::new();
    let mut i = 0;

    while i < n {
        let line = &clean_lines[i];

        if line.starts_with("diff --cc ") || line.starts_with("diff --combined ") {
            let path = line
                .split_once(' ')
                .and_then(|(_, r)| r.split_once(' '))
                .map(|(_, p)| p.to_string())
                .unwrap_or_else(|| line.clone());
            let header = line.clone();
            let mut raw_lines = Vec::new();
            i += 1;
            while i < n && !is_new_file_start(&clean_lines[..n], i, false) {
                raw_lines.push(clean_lines[i].clone());
                i += 1;
            }
            blocks.push(UnifiedBlock::RawFile {
                header,
                path,
                lines: raw_lines,
            });
        } else if line.starts_with("diff --git ")
            || (line.starts_with("--- ")
                && i + 1 < n
                && clean_lines[i + 1].starts_with("+++ "))
        {
            let mut file = UnifiedFile::default();
            if line.starts_with("diff --git ") {
                let (l, r) = parse_diff_git_line(line);
                file.old_path = l;
                file.new_path = r;
                i += 1;
            }

            while i < n {
                let cur = &clean_lines[i];
                if cur.starts_with("@@ ")
                    || cur.starts_with("diff --git ")
                    || cur.starts_with("diff --cc ")
                    || cur.starts_with("diff --combined ")
                    || is_commit_header(cur)
                {
                    break;
                } else if let Some(mode) = cur.strip_prefix("new file mode ") {
                    file.status = UnifiedFileStatus::Added;
                    file.new_mode = Some(mode.to_string());
                    i += 1;
                } else if let Some(mode) = cur.strip_prefix("deleted file mode ") {
                    file.status = UnifiedFileStatus::Deleted;
                    file.old_mode = Some(mode.to_string());
                    i += 1;
                } else if let Some(mode) = cur.strip_prefix("old mode ") {
                    file.old_mode = Some(mode.to_string());
                    i += 1;
                } else if let Some(mode) = cur.strip_prefix("new mode ") {
                    file.new_mode = Some(mode.to_string());
                    i += 1;
                } else if let Some(p) = cur.strip_prefix("rename from ") {
                    file.status = UnifiedFileStatus::Renamed;
                    file.old_path = Some(unquote_git_path(p));
                    i += 1;
                } else if let Some(p) = cur.strip_prefix("rename to ") {
                    file.status = UnifiedFileStatus::Renamed;
                    file.new_path = Some(unquote_git_path(p));
                    i += 1;
                } else if let Some(p) = cur.strip_prefix("copy from ") {
                    file.status = UnifiedFileStatus::Copied;
                    file.old_path = Some(unquote_git_path(p));
                    i += 1;
                } else if let Some(p) = cur.strip_prefix("copy to ") {
                    file.status = UnifiedFileStatus::Copied;
                    file.new_path = Some(unquote_git_path(p));
                    i += 1;
                } else if let Some(rest) = cur.strip_prefix("similarity index ") {
                    if let Some(pct) = rest.strip_suffix('%').and_then(|s| s.parse::<u8>().ok()) {
                        file.similarity = Some(pct);
                    }
                    i += 1;
                } else if cur.starts_with("index ") || cur.starts_with("dissimilarity index ") {
                    i += 1;
                } else if cur.starts_with("Binary files ") || cur == "GIT binary patch" {
                    file.binary = true;
                    file.binary_notice = Some(cur.clone());
                    let is_patch = cur == "GIT binary patch";
                    i += 1;
                    if is_patch {
                        while i < n && !is_new_file_start(&clean_lines[..n], i, true) {
                            i += 1;
                        }
                    }
                    break;
                } else if let Some(p) = parse_file_marker(cur, "--- ") {
                    if p == "/dev/null" {
                        file.status = UnifiedFileStatus::Added;
                    } else {
                        file.old_path = Some(p);
                    }
                    i += 1;
                } else if let Some(p) = parse_file_marker(cur, "+++ ") {
                    if p == "/dev/null" {
                        file.status = UnifiedFileStatus::Deleted;
                    } else {
                        file.new_path = Some(p);
                    }
                    i += 1;
                } else {
                    break;
                }
            }

            while i < n {
                let Some(mut hunk) = parse_hunk_header(&clean_lines[i]) else {
                    break;
                };
                i += 1;
                let mut left_rem = hunk.left_count;
                let mut right_rem = hunk.right_count;
                let mut last_side: u8 = 0; // 1=left, 2=right, 3=both

                while i < n && (left_rem > 0 || right_rem > 0) {
                    let hl = &clean_lines[i];
                    if hl.is_empty() || hl.starts_with(' ') {
                        let content = hl.strip_prefix(' ').unwrap_or("").to_string();
                        hunk.left_lines.push(content.clone());
                        hunk.right_lines.push(content);
                        left_rem = left_rem.saturating_sub(1);
                        right_rem = right_rem.saturating_sub(1);
                        last_side = 3;
                        i += 1;
                    } else if let Some(content) = hl.strip_prefix('-') {
                        hunk.left_lines.push(content.to_string());
                        left_rem = left_rem.saturating_sub(1);
                        last_side = 1;
                        i += 1;
                    } else if let Some(content) = hl.strip_prefix('+') {
                        hunk.right_lines.push(content.to_string());
                        right_rem = right_rem.saturating_sub(1);
                        last_side = 2;
                        i += 1;
                    } else if hl.starts_with('\\') {
                        if last_side == 1 {
                            hunk.left_eol = false;
                        } else if last_side == 2 {
                            hunk.right_eol = false;
                        } else if last_side == 3 {
                            hunk.left_eol = false;
                            hunk.right_eol = false;
                        }
                        i += 1;
                    } else {
                        break;
                    }
                }

                while i < n && clean_lines[i].starts_with('\\') {
                    if last_side == 1 {
                        hunk.left_eol = false;
                    } else if last_side == 2 {
                        hunk.right_eol = false;
                    } else if last_side == 3 {
                        hunk.left_eol = false;
                        hunk.right_eol = false;
                    }
                    i += 1;
                }

                file.hunks.push(hunk);
            }

            blocks.push(UnifiedBlock::File(file));
        } else {
            if let Some(UnifiedBlock::Preamble(lines)) = blocks.last_mut() {
                lines.push(line.clone());
            } else {
                blocks.push(UnifiedBlock::Preamble(vec![line.clone()]));
            }
            i += 1;
        }
    }

    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ansi_quoted_paths_tricky_dashes_and_combined() {
        let sample = concat!(
            "\x1b[33mcommit 1234567890abcdef1234567890abcdef12345678 (HEAD -> main)\x1b[m\n",
            "Author: Test User <test@example.com>\n",
            "\n",
            "diff --git \"a/dir with spaces/a.rs\" \"b/dir with spaces/a.rs\"\n",
            "index 1111111..2222222 100644\n",
            "--- \"a/dir with spaces/a.rs\"\n",
            "+++ \"b/dir with spaces/a.rs\"\n",
            "\x1b[36m@@ -1,3 +1,3 @@\x1b[m fn demo()\n",
            " let x = 1;\n",
            "\x1b[31m---- deleted dashed line\x1b[m\n",
            "\x1b[32m+let y = 2;\x1b[m\n",
            " x\n",
            "\\ No newline at end of file\n",
            "diff --git a/old.txt b/new.txt\n",
            "similarity index 100%\n",
            "rename from old.txt\n",
            "rename to new.txt\n",
            "diff --cc merged.rs\n",
            "@@@ -1,1 -1,1 +1,2 @@@\n",
            "+ let both = true;\n",
        );

        let blocks = parse_unified_diff(sample);
        assert_eq!(blocks.len(), 4);
        assert!(matches!(blocks[0], UnifiedBlock::Preamble(_)));
        match &blocks[1] {
            UnifiedBlock::File(f) => {
                assert_eq!(f.old_path.as_deref(), Some("dir with spaces/a.rs"));
                assert_eq!(f.new_path.as_deref(), Some("dir with spaces/a.rs"));
                assert_eq!(f.hunks.len(), 1);
                assert_eq!(f.hunks[0].left_lines[1], "--- deleted dashed line");
                assert!(!f.hunks[0].left_eol);
                assert!(!f.hunks[0].right_eol);
            }
            other => panic!("expected file block, got {other:?}"),
        }
        match &blocks[2] {
            UnifiedBlock::File(f) => {
                assert_eq!(f.status, UnifiedFileStatus::Renamed);
                assert_eq!(f.similarity, Some(100));
            }
            other => panic!("expected rename block, got {other:?}"),
        }
        assert!(matches!(blocks[3], UnifiedBlock::RawFile { .. }));
    }
}
