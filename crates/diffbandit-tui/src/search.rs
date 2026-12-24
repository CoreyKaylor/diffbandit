//! Incremental smart-case in-diff search (`/`, `n`, `N`, `Esc`) shared across
//! 2-way diff (`Left` / `Right`) and 3-way merge (`Local` / `Result` / `Remote`).

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SearchPane {
    Left,
    Right,
    MergeLocal,
    MergeResult,
    MergeRemote,
}

/// One byte-range match inside a single 1-based line of a pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchMatch {
    pub pane: SearchPane,
    pub line: usize,       // 1-based
    pub start_byte: usize, // 0-based inclusive
    pub end_byte: usize,   // 0-based exclusive
}

/// One highlight span on a rendered line (0-based byte offsets `[start_byte, end_byte)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineMatchSpan {
    pub start_byte: usize,
    pub end_byte: usize,
    pub is_current: bool,
}

/// Snapshot of viewport + cursor state before opening `/` so `Esc` restores cleanly.
#[derive(Debug, Clone, Default)]
pub struct SearchOrigin {
    pub left_topline: usize,
    pub right_topline: usize,
    pub left_cursor: usize,
    pub right_cursor: usize,
    pub active_side_left: bool,
    pub fold_states: Option<Vec<bool>>,
    pub merge_local_topline: usize,
    pub merge_result_topline: usize,
    pub merge_remote_topline: usize,
    pub merge_local_cursor: usize,
    pub merge_result_cursor: usize,
    pub merge_remote_cursor: usize,
    pub merge_pane_idx: u8, // 0 = Local, 1 = Result, 2 = Remote
    pub merge_fold_states: Option<Vec<bool>>,
}

type LineMatchMap = HashMap<(SearchPane, usize), Vec<(usize, usize, usize)>>;

#[derive(Debug, Default)]
pub struct SearchState {
    pub input_open: bool,
    pub query: String,
    pub matches: Vec<SearchMatch>,
    pub nav_indices: Vec<usize>,
    pub current_nav: Option<usize>,
    pub origin: Option<SearchOrigin>,
    by_line: LineMatchMap,
}

impl SearchState {
    pub fn clear(&mut self) {
        self.input_open = false;
        self.query.clear();
        self.matches.clear();
        self.nav_indices.clear();
        self.current_nav = None;
        self.origin = None;
        self.by_line.clear();
    }

    #[cfg(test)]
    pub fn total_nav_matches(&self) -> usize {
        self.nav_indices.len()
    }

    pub fn current_match(&self) -> Option<SearchMatch> {
        let nav_idx = self.current_nav?;
        let match_idx = *self.nav_indices.get(nav_idx)?;
        self.matches.get(match_idx).copied()
    }

    /// 1-based position in `nav_indices` for status display (`match K/N`).
    pub fn current_nav_1based(&self) -> Option<(usize, usize)> {
        let idx = self.current_nav?;
        if self.nav_indices.is_empty() {
            return None;
        }
        Some((idx + 1, self.nav_indices.len()))
    }

    /// Lookup all match spans on `(pane, line_1based)` with active-match tagging.
    pub fn line_spans(&self, pane: SearchPane, line: usize) -> Vec<LineMatchSpan> {
        let Some(entries) = self.by_line.get(&(pane, line)) else {
            return Vec::new();
        };
        let active_global = self
            .current_nav
            .and_then(|n| self.nav_indices.get(n).copied());
        entries
            .iter()
            .map(|&(s, e, gidx)| LineMatchSpan {
                start_byte: s,
                end_byte: e,
                is_current: active_global == Some(gidx),
            })
            .collect()
    }

    /// Recompute matches across a list of `(pane, lines)` slices.
    ///
    /// Navigation order (`nav_indices`) prefers `preferred_pane` when it has at
    /// least one match, falling back to all matched panes in order so searching
    /// for a deleted or opposite-side symbol still jumps right to it.
    pub fn recompute(
        &mut self,
        panes: &[(SearchPane, &[String])],
        preferred_pane: SearchPane,
        anchor_line: usize,
    ) {
        self.matches.clear();
        self.nav_indices.clear();
        self.by_line.clear();
        self.current_nav = None;

        if self.query.is_empty() {
            return;
        }

        let case_sensitive = self.query.chars().any(|c| c.is_uppercase());
        let needle_lower = if case_sensitive {
            String::new()
        } else {
            self.query.to_lowercase()
        };

        for &(pane, lines) in panes {
            for (i, line) in lines.iter().enumerate() {
                let line_num = i + 1;
                find_line_matches(
                    line,
                    &self.query,
                    &needle_lower,
                    case_sensitive,
                    |start_byte, end_byte| {
                        let gidx = self.matches.len();
                        self.matches.push(SearchMatch {
                            pane,
                            line: line_num,
                            start_byte,
                            end_byte,
                        });
                        self.by_line
                            .entry((pane, line_num))
                            .or_default()
                            .push((start_byte, end_byte, gidx));
                    },
                );
            }
        }

        if self.matches.is_empty() {
            return;
        }

        let pref_indices: Vec<usize> = self
            .matches
            .iter()
            .enumerate()
            .filter_map(|(i, m)| (m.pane == preferred_pane).then_some(i))
            .collect();
        self.nav_indices = if !pref_indices.is_empty() {
            pref_indices
        } else {
            (0..self.matches.len()).collect()
        };

        // Pick first match at or after `anchor_line`, wrapping to index 0.
        let picked = self
            .nav_indices
            .iter()
            .position(|&gidx| self.matches[gidx].line >= anchor_line)
            .unwrap_or(0);
        self.current_nav = Some(picked);
    }

    pub fn step_next(&mut self) -> Option<SearchMatch> {
        if self.nav_indices.is_empty() {
            return None;
        }
        let next = match self.current_nav {
            Some(i) => (i + 1) % self.nav_indices.len(),
            None => 0,
        };
        self.current_nav = Some(next);
        self.current_match()
    }

    pub fn step_prev(&mut self) -> Option<SearchMatch> {
        if self.nav_indices.is_empty() {
            return None;
        }
        let prev = match self.current_nav {
            Some(0) | None => self.nav_indices.len() - 1,
            Some(i) => i - 1,
        };
        self.current_nav = Some(prev);
        self.current_match()
    }
}

/// Find all non-overlapping matches of `query` in `line`, returning exact UTF-8
/// byte offsets in `line` (safe even when `to_lowercase()` changes byte lengths
/// for non-ASCII characters).
fn find_line_matches<F: FnMut(usize, usize)>(
    line: &str,
    query: &str,
    needle_lower: &str,
    case_sensitive: bool,
    mut on_match: F,
) {
    if query.is_empty() || line.is_empty() {
        return;
    }
    if case_sensitive {
        let mut offset = 0usize;
        while let Some(pos) = line[offset..].find(query) {
            let s = offset + pos;
            let e = s + query.len();
            on_match(s, e);
            offset = e;
        }
        return;
    }

    // Fast ASCII path (zero char-index remapping when line is ASCII).
    if line.is_ascii() && needle_lower.is_ascii() {
        let lower = line.to_ascii_lowercase();
        let mut offset = 0usize;
        while let Some(pos) = lower[offset..].find(needle_lower) {
            let s = offset + pos;
            let e = s + needle_lower.len();
            on_match(s, e);
            offset = e;
        }
        return;
    }

    // General Unicode-safe case-insensitive search mapping lowercase byte indices
    // back to original `line` byte offsets.
    let mut lower = String::with_capacity(line.len());
    let mut map: Vec<(usize, usize)> = Vec::new(); // (lower_byte_start, orig_byte_start)
    for (orig_b, ch) in line.char_indices() {
        let lb = lower.len();
        for lc in ch.to_lowercase() {
            lower.push(lc);
        }
        map.push((lb, orig_b));
    }
    map.push((lower.len(), line.len()));

    let map_offset = |lb: usize| -> usize {
        match map.binary_search_by_key(&lb, |&(l, _)| l) {
            Ok(i) => map[i].1,
            Err(i) => map[i.min(map.len() - 1)].1,
        }
    };

    let mut offset = 0usize;
    while let Some(pos) = lower[offset..].find(needle_lower) {
        let ls = offset + pos;
        let le = ls + needle_lower.len();
        let os = map_offset(ls);
        let oe = map_offset(le);
        if oe > os {
            on_match(os, oe);
        }
        offset = le;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smart_case_and_multi_pane_stepping() {
        let left = vec![
            "fn alpha() {}".to_string(),
            "let deleted_only = 1;".to_string(),
        ];
        let right = vec![
            "fn Alpha() {}".to_string(),
            "let alpha_two = 2;".to_string(),
        ];
        let mut st = SearchState {
            query: "alpha".to_string(),
            ..Default::default()
        };
        st.recompute(
            &[(SearchPane::Left, &left), (SearchPane::Right, &right)],
            SearchPane::Right,
            1,
        );
        // Lowercase query matches both "Alpha" and "alpha_two" on preferred Right pane.
        assert_eq!(st.total_nav_matches(), 2);
        assert_eq!(st.current_match().unwrap().line, 1);
        assert_eq!(st.step_next().unwrap().line, 2);
        assert_eq!(st.step_next().unwrap().line, 1); // wraps around
        assert_eq!(st.step_prev().unwrap().line, 2);

        // Uppercase letter triggers case-sensitive match ("Alpha" only).
        st.query = "Alpha".to_string();
        st.recompute(
            &[(SearchPane::Left, &left), (SearchPane::Right, &right)],
            SearchPane::Right,
            1,
        );
        assert_eq!(st.total_nav_matches(), 1);
        assert_eq!(st.current_match().unwrap().pane, SearchPane::Right);

        // Query existing only on Left falls back to Left automatically.
        st.query = "deleted_only".to_string();
        st.recompute(
            &[(SearchPane::Left, &left), (SearchPane::Right, &right)],
            SearchPane::Right,
            1,
        );
        assert_eq!(st.total_nav_matches(), 1);
        assert_eq!(st.current_match().unwrap().pane, SearchPane::Left);
        assert_eq!(st.current_match().unwrap().line, 2);
    }
}
