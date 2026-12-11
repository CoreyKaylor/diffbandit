//! Smart-case multi-token fuzzy matcher for live filtering across Commit Graph,
//! Branches, Stashes, and the Files panel.

/// Interactive filter prompt state shared across list/workspace views.
#[derive(Debug, Clone, Default)]
pub struct FilterBar {
    pub active: bool,
    pub query: String,
}

impl FilterBar {
    pub fn open(&mut self) {
        self.active = true;
    }

    pub fn clear(&mut self) {
        self.active = false;
        self.query.clear();
    }
}

/// Score `candidate` against space-separated `query` tokens using smart-case
/// subsequence matching (case-insensitive unless a token contains uppercase).
///
/// Returns `Some(score)` if every token matches, or `None` otherwise.
/// Higher scores indicate tighter / boundary-aligned / substring matches.
pub fn fuzzy_score(query: &str, candidate: &str) -> Option<i32> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Some(0);
    }
    let mut total = 0i32;
    for token in trimmed.split_whitespace() {
        total += score_token(token, candidate)?;
    }
    Some(total)
}

/// Convenience helper: match a query across multiple fields concatenated logically
/// (each token may match any field, e.g. `"auth src"` matches author/branch + path).
pub fn fuzzy_matches_fields(query: &str, fields: &[&str]) -> bool {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return true;
    }
    for token in trimmed.split_whitespace() {
        if !fields.iter().any(|f| score_token(token, f).is_some()) {
            return false;
        }
    }
    true
}

fn score_token(token: &str, candidate: &str) -> Option<i32> {
    if token.is_empty() {
        return Some(0);
    }
    let case_sensitive = token.chars().any(char::is_uppercase);
    let q_chars: Vec<char> = if case_sensitive {
        token.chars().collect()
    } else {
        token.chars().flat_map(char::to_lowercase).collect()
    };
    let c_chars: Vec<char> = if case_sensitive {
        candidate.chars().collect()
    } else {
        candidate.chars().flat_map(char::to_lowercase).collect()
    };

    if q_chars.len() > c_chars.len() {
        return None;
    }

    // Fast bonus for exact contiguous substring match.
    let q_str: String = q_chars.iter().collect();
    let c_str: String = c_chars.iter().collect();
    if let Some(pos) = c_str.find(&q_str) {
        let boundary_bonus = if pos == 0 {
            30
        } else {
            let prev = c_str[..pos].chars().last().unwrap_or(' ');
            if is_boundary(prev) { 20 } else { 0 }
        };
        return Some(100 + boundary_bonus - (pos as i32).min(40));
    }

    // Subsequence greedy match with boundary & consecutive-run bonuses.
    let mut qi = 0usize;
    let mut score = 0i32;
    let mut prev_match: Option<usize> = None;

    for (ci, &ch) in c_chars.iter().enumerate() {
        if ch == q_chars[qi] {
            score += 10;
            if ci == 0 || is_boundary(c_chars[ci - 1]) {
                score += 12;
            }
            if let Some(pm) = prev_match {
                if ci == pm + 1 {
                    score += 8;
                } else {
                    score -= ((ci - pm - 1) as i32).min(6);
                }
            }
            prev_match = Some(ci);
            qi += 1;
            if qi == q_chars.len() {
                return Some(score);
            }
        }
    }

    None
}

#[inline]
fn is_boundary(ch: char) -> bool {
    matches!(ch, '/' | '\\' | '-' | '_' | '.' | ':' | ' ' | '@')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smart_case_and_multi_token_fuzzy_matching() {
        assert!(fuzzy_score("", "anything").is_some());
        assert!(fuzzy_score("fbg", "feature/bezier-graph").is_some());
        assert!(fuzzy_score("bez gr", "feature/bezier-graph").is_some());
        // Smart-case: uppercase enforces exact case.
        assert!(fuzzy_score("Bezier", "feature/bezier-graph").is_none());
        assert!(fuzzy_score("Bezier", "Merge Bezier Graph").is_some());
        // Contiguous match scores higher than scattered subsequence.
        let s_contig = fuzzy_score("auth", "feature/auth").unwrap();
        let s_scatter = fuzzy_score("auth", "a_u_t_h_x").unwrap();
        assert!(s_contig > s_scatter);
        // Multi-field matching.
        assert!(fuzzy_matches_fields(
            "corey bezier",
            &["674d210", "Corey Kaylor", "feat(gfx): smoothstep bezier"]
        ));
        assert!(!fuzzy_matches_fields(
            "corey nonexistent",
            &["674d210", "Corey Kaylor", "feat(gfx): smoothstep bezier"]
        ));
    }
}
