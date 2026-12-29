//! Local diff review comments and agent-friendly export formatters.
//!
//! Enables reviewers to annotate local diffs (working tree, staged, commits,
//! branch comparisons, or plain file/folder diffs) with single-line or
//! multi-line comments and code suggestions, then export them as Rich
//! Markdown, Compact Markdown, or structured JSON.

use crate::pr::{PrDiffSide, StagedReview};

/// Output format for exporting local (or staged PR) review comments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReviewExportFormat {
    /// Grouped Markdown with file/line headers and quoted code context.
    #[default]
    Markdown,
    /// Concise bullet list (`path:L42: comment`) without code snippets.
    Compact,
    /// Structured JSON payload for scripts, hooks, and agent tooling.
    Json,
}

impl ReviewExportFormat {
    pub const ALL: [ReviewExportFormat; 3] = [
        ReviewExportFormat::Markdown,
        ReviewExportFormat::Compact,
        ReviewExportFormat::Json,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Markdown => "Markdown",
            Self::Compact => "Compact",
            Self::Json => "JSON",
        }
    }

    pub const fn default_filename(self) -> &'static str {
        match self {
            Self::Markdown | Self::Compact => ".diffbandit-review.md",
            Self::Json => ".diffbandit-review.json",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "markdown" | "md" => Ok(Self::Markdown),
            "compact" => Ok(Self::Compact),
            "json" => Ok(Self::Json),
            other => Err(format!(
                "invalid review format {other:?} (expected markdown, compact, or json)"
            )),
        }
    }

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&f| f == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }
}

/// One captured source line attached as context to a [`LocalComment`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeContextLine {
    pub line: usize,
    pub text: String,
}

/// One inline review comment or code suggestion on a local diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalComment {
    pub id: u64,
    pub path: String,
    pub side: PrDiffSide,
    /// Inclusive 1-based start line for multi-line comments (strictly `< line`).
    pub start_line: Option<usize>,
    /// Inclusive 1-based end (or single) line.
    pub line: usize,
    pub body: String,
    pub is_suggestion: bool,
    pub code_context: Vec<CodeContextLine>,
}

impl LocalComment {
    pub fn line_range_label(&self) -> String {
        match self.start_line {
            Some(s) if s < self.line => format!("L{s}-L{}", self.line),
            _ => format!("L{}", self.line),
        }
    }

    pub fn covers_line(&self, line: usize) -> bool {
        let start = self.start_line.unwrap_or(self.line);
        line >= start && line <= self.line
    }

    pub const fn side_note(&self) -> Option<&'static str> {
        match self.side {
            PrDiffSide::Left => Some("old/deleted"),
            PrDiffSide::Right => None,
        }
    }
}

/// In-memory collection of local review comments and optional overall summary.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalReview {
    pub scope_label: String,
    pub body: String,
    pub comments: Vec<LocalComment>,
    next_id: u64,
}

impl LocalReview {
    pub fn new(scope_label: impl Into<String>) -> Self {
        Self {
            scope_label: scope_label.into(),
            body: String::new(),
            comments: Vec::new(),
            next_id: 1,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_comment(
        &mut self,
        path: String,
        side: PrDiffSide,
        start_line: Option<usize>,
        line: usize,
        body: String,
        is_suggestion: bool,
        code_context: Vec<CodeContextLine>,
    ) -> u64 {
        let id = self.next_id.max(1);
        self.next_id = id + 1;
        let normalized_start = start_line.filter(|&s| s < line);
        self.comments.push(LocalComment {
            id,
            path,
            side,
            start_line: normalized_start,
            line,
            body,
            is_suggestion,
            code_context,
        });
        id
    }

    pub fn update_comment(&mut self, id: u64, new_body: String) -> bool {
        if let Some(c) = self.comments.iter_mut().find(|c| c.id == id) {
            c.body = new_body;
            true
        } else {
            false
        }
    }

    pub fn remove_comment(&mut self, id: u64) -> bool {
        let before = self.comments.len();
        self.comments.retain(|c| c.id != id);
        self.comments.len() != before
    }

    pub fn count_for_file(&self, path: &str) -> usize {
        self.comments.iter().filter(|c| c.path == path).count()
    }

    pub fn commented_lines_for_file(&self, path: &str, side: PrDiffSide) -> Vec<usize> {
        let mut out = Vec::new();
        for c in &self.comments {
            if c.path == path && c.side == side {
                let start = c.start_line.unwrap_or(c.line);
                for ln in start..=c.line {
                    out.push(ln);
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    pub fn items_at_line(&self, path: &str, side: PrDiffSide, line: usize) -> Vec<&LocalComment> {
        self.comments
            .iter()
            .filter(|c| c.path == path && c.side == side && c.covers_line(line))
            .collect()
    }

    pub fn jump_targets(&self) -> Vec<(String, PrDiffSide, usize)> {
        let mut out: Vec<(String, PrDiffSide, usize)> = Vec::new();
        for c in &self.comments {
            let key = (c.path.clone(), c.side, c.line);
            if !out.contains(&key) {
                out.push(key);
            }
        }
        out.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then(a.2.cmp(&b.2))
                .then(a.1.api_str().cmp(b.1.api_str()))
        });
        out
    }

    pub fn has_content(&self) -> bool {
        !self.comments.is_empty() || !self.body.trim().is_empty()
    }

    pub fn clear(&mut self) {
        self.comments.clear();
        self.body.clear();
    }

    /// Format the full review (summary + all inline comments) for clipboard,
    /// file export, or stdout handoff to a coding agent.
    pub fn format_export(&self, format: ReviewExportFormat) -> String {
        match format {
            ReviewExportFormat::Markdown => self.format_markdown(),
            ReviewExportFormat::Compact => self.format_compact(),
            ReviewExportFormat::Json => self.format_json(),
        }
    }

    fn grouped_by_file(&self) -> Vec<(&str, Vec<&LocalComment>)> {
        let mut order: Vec<&str> = Vec::new();
        for c in &self.comments {
            if !order.contains(&c.path.as_str()) {
                order.push(c.path.as_str());
            }
        }
        let mut groups = Vec::with_capacity(order.len());
        for path in order {
            let mut items: Vec<&LocalComment> =
                self.comments.iter().filter(|c| c.path == path).collect();
            items.sort_by(|a, b| {
                a.start_line
                    .unwrap_or(a.line)
                    .cmp(&b.start_line.unwrap_or(b.line))
                    .then(a.line.cmp(&b.line))
                    .then(a.id.cmp(&b.id))
            });
            groups.push((path, items));
        }
        groups
    }

    fn format_markdown(&self) -> String {
        let mut out = String::new();
        let summary = self.body.trim();
        if !summary.is_empty() {
            out.push_str("## Review Summary\n\n");
            out.push_str(summary);
            out.push('\n');
        }

        let groups = self.grouped_by_file();
        for (path, items) in groups {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str("### ");
            out.push_str(path);
            out.push('\n');
            for c in items {
                out.push('\n');
                append_markdown_comment(&mut out, c);
            }
        }

        out
    }

    fn format_compact(&self) -> String {
        let mut out = String::new();
        let summary = self.body.trim();
        if !summary.is_empty() {
            out.push_str(summary);
            out.push('\n');
            if !self.comments.is_empty() {
                out.push('\n');
            }
        }

        for (_path, items) in self.grouped_by_file() {
            for c in items {
                append_compact_comment(&mut out, c);
            }
        }

        out
    }

    fn format_json(&self) -> String {
        let mut out = String::from("{\n");
        out.push_str("  \"scope\": ");
        out.push_str(&json_string(&self.scope_label));
        out.push_str(",\n  \"summary\": ");
        out.push_str(&json_string(self.body.trim()));
        out.push_str(",\n  \"comments\": [");
        if !self.comments.is_empty() {
            out.push('\n');
            for (i, c) in self.comments.iter().enumerate() {
                if i > 0 {
                    out.push_str(",\n");
                }
                append_json_comment(&mut out, c, "    ");
            }
            out.push_str("\n  ");
        }
        out.push_str("]\n}\n");
        out
    }
}

/// Format a single comment using `format`.
pub fn format_single_comment(comment: &LocalComment, format: ReviewExportFormat) -> String {
    match format {
        ReviewExportFormat::Markdown => {
            let mut out = String::new();
            append_markdown_comment(&mut out, comment);
            out
        }
        ReviewExportFormat::Compact => {
            let mut out = String::new();
            append_compact_comment(&mut out, comment);
            out
        }
        ReviewExportFormat::Json => {
            let mut out = String::new();
            append_json_comment(&mut out, comment, "");
            out.push('\n');
            out
        }
    }
}

/// Export a PR Review's [`StagedReview`] using the same agent-friendly formats.
pub fn format_staged_pr_review(
    pr_number: u64,
    staged: &StagedReview,
    format: ReviewExportFormat,
) -> String {
    let mut local = LocalReview::new(format!("PR #{pr_number}"));
    local.body = staged.body.clone();
    for c in &staged.comments {
        local.add_comment(
            c.path.clone(),
            c.side,
            c.start_line,
            c.line,
            c.body.clone(),
            c.is_suggestion,
            Vec::new(),
        );
    }
    local.format_export(format)
}

fn append_markdown_comment(out: &mut String, c: &LocalComment) {
    out.push_str("#### `");
    out.push_str(&c.path);
    out.push(':');
    out.push_str(&c.line_range_label());
    out.push('`');
    if let Some(side_note) = c.side_note() {
        out.push_str(" (");
        out.push_str(side_note);
        out.push(')');
    }
    out.push('\n');

    if !c.code_context.is_empty() {
        let lang = lang_for_path(&c.path);
        let max_line = c
            .code_context
            .iter()
            .map(|l| l.line)
            .max()
            .unwrap_or(1);
        let width = max_line.to_string().len();
        let fence = safe_fence_for_lines(c.code_context.iter().map(|l| l.text.as_str()));
        out.push_str(&fence);
        out.push_str(lang);
        out.push('\n');
        for ctx in &c.code_context {
            out.push_str(&format!("{:>width$} | {}\n", ctx.line, ctx.text));
        }
        out.push_str(&fence);
        out.push('\n');
    }

    out.push_str(c.body.trim());
    out.push('\n');
}

fn append_compact_comment(out: &mut String, c: &LocalComment) {
    out.push_str("- `");
    out.push_str(&c.path);
    out.push(':');
    out.push_str(&c.line_range_label());
    out.push('`');
    if let Some(side_note) = c.side_note() {
        out.push_str(" (");
        out.push_str(side_note);
        out.push(')');
    }
    out.push_str(": ");
    let mut lines = c.body.trim().lines();
    if let Some(first) = lines.next() {
        out.push_str(first);
    }
    out.push('\n');
    for rest in lines {
        out.push_str("  ");
        out.push_str(rest);
        out.push('\n');
    }
}

fn append_json_comment(out: &mut String, c: &LocalComment, indent: &str) {
    let inner = format!("{indent}  ");
    out.push_str(indent);
    out.push_str("{\n");
    out.push_str(&format!("{inner}\"id\": {},\n", c.id));
    out.push_str(&format!("{inner}\"path\": {},\n", json_string(&c.path)));
    out.push_str(&format!(
        "{inner}\"side\": {},\n",
        json_string(c.side.api_str())
    ));
    match c.start_line {
        Some(s) => out.push_str(&format!("{inner}\"start_line\": {s},\n")),
        None => out.push_str(&format!("{inner}\"start_line\": null,\n")),
    }
    out.push_str(&format!("{inner}\"line\": {},\n", c.line));
    out.push_str(&format!("{inner}\"is_suggestion\": {},\n", c.is_suggestion));
    out.push_str(&format!("{inner}\"code_context\": ["));
    if !c.code_context.is_empty() {
        out.push('\n');
        for (i, ctx) in c.code_context.iter().enumerate() {
            if i > 0 {
                out.push_str(",\n");
            }
            out.push_str(&format!(
                "{inner}  {{\"line\": {}, \"text\": {}}}",
                ctx.line,
                json_string(&ctx.text)
            ));
        }
        out.push_str(&format!("\n{inner}"));
    }
    out.push_str("],\n");
    out.push_str(&format!(
        "{inner}\"body\": {}\n",
        json_string(c.body.trim())
    ));
    out.push_str(indent);
    out.push('}');
}

pub fn safe_fence_for_lines<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    let mut max_ticks = 2usize;
    for l in lines {
        let mut run = 0usize;
        for ch in l.chars() {
            if ch == '`' {
                run += 1;
                max_ticks = max_ticks.max(run);
            } else {
                run = 0;
            }
        }
    }
    "`".repeat(max_ticks + 1)
}

/// Infer a Markdown code-fence language identifier from a file path.
pub fn lang_for_path(path: &str) -> &'static str {
    let file = path.rsplit('/').next().unwrap_or(path);
    let lower = file.to_ascii_lowercase();
    match lower.as_str() {
        "dockerfile" => return "dockerfile",
        "makefile" | "gnumakefile" => return "makefile",
        "cmakelists.txt" => return "cmake",
        "cargo.lock" => return "toml",
        _ => {}
    }
    let ext = lower.rsplit('.').next().unwrap_or("");
    match ext {
        "rs" => "rust",
        "lua" => "lua",
        "ts" => "ts",
        "tsx" => "tsx",
        "js" | "mjs" | "cjs" => "js",
        "jsx" => "jsx",
        "py" | "pyi" => "python",
        "go" => "go",
        "rb" => "ruby",
        "sh" | "bash" => "bash",
        "zsh" => "zsh",
        "fish" => "fish",
        "json" | "jsonc" => "json",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "md" | "markdown" => "markdown",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => "cpp",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "swift" => "swift",
        "zig" => "zig",
        "css" => "css",
        "scss" => "scss",
        "html" | "htm" => "html",
        "xml" | "svg" => "xml",
        "sql" => "sql",
        "kdl" => "kdl",
        "vim" => "vim",
        "nix" => "nix",
        "tf" => "hcl",
        _ => "",
    }
}

fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::JsonValue;

    #[test]
    fn markdown_compact_and_json_export_roundtrip() {
        let mut review = LocalReview::new("working tree");
        review.body = "Please address these edge cases.".to_string();
        review.add_comment(
            "src/auth.rs".to_string(),
            PrDiffSide::Right,
            Some(42),
            44,
            "Empty token should return 401 instead of None.".to_string(),
            false,
            vec![
                CodeContextLine {
                    line: 42,
                    text: "if token.is_empty() {".to_string(),
                },
                CodeContextLine {
                    line: 43,
                    text: "    return Ok(None);".to_string(),
                },
                CodeContextLine {
                    line: 44,
                    text: "}".to_string(),
                },
            ],
        );
        review.add_comment(
            "src/auth.rs".to_string(),
            PrDiffSide::Left,
            None,
            10,
            "Why was the rate-limit check removed here?".to_string(),
            false,
            vec![CodeContextLine {
                line: 10,
                text: "check_rate_limit(req)?;".to_string(),
            }],
        );
        review.add_comment(
            "README.md".to_string(),
            PrDiffSide::Right,
            None,
            5,
            "Fix typo.".to_string(),
            false,
            vec![CodeContextLine {
                line: 5,
                text: "```bash".to_string(),
            }],
        );

        let md = review.format_export(ReviewExportFormat::Markdown);
        assert!(md.contains("## Review Summary\n\nPlease address these edge cases."));
        assert!(md.contains("### src/auth.rs"));
        assert!(md.contains("#### `src/auth.rs:L10` (old/deleted)"));
        assert!(md.contains("#### `src/auth.rs:L42-L44`\n```rust\n42 | if token.is_empty() {"));
        // Nested backticks in README.md snippet should widen the fence to ````
        assert!(md.contains("````markdown\n5 | ```bash\n````"));

        let compact = review.format_export(ReviewExportFormat::Compact);
        assert!(compact.contains("- `src/auth.rs:L10` (old/deleted): Why was the rate-limit check removed here?"));
        assert!(compact.contains("- `src/auth.rs:L42-L44`: Empty token should return 401 instead of None."));

        let json_str = review.format_export(ReviewExportFormat::Json);
        let parsed = JsonValue::parse(&json_str).expect("valid JSON output");
        assert_eq!(parsed.get("scope").and_then(JsonValue::as_str), Some("working tree"));
        assert_eq!(
            parsed.get("summary").and_then(JsonValue::as_str),
            Some("Please address these edge cases.")
        );
        let comments = parsed
            .get("comments")
            .and_then(JsonValue::as_array)
            .expect("comments array");
        assert_eq!(comments.len(), 3);
        assert_eq!(
            comments[0].get("start_line").and_then(JsonValue::as_u64),
            Some(42)
        );
        assert_eq!(
            comments[0].get("line").and_then(JsonValue::as_u64),
            Some(44)
        );
        assert_eq!(
            comments[1].get("side").and_then(JsonValue::as_str),
            Some("LEFT")
        );
    }

    #[test]
    fn commented_lines_and_items_cover_multiline_ranges() {
        let mut review = LocalReview::new("working tree");
        let id = review.add_comment(
            "a.rs".to_string(),
            PrDiffSide::Right,
            Some(10),
            12,
            "check range".to_string(),
            false,
            vec![],
        );
        assert_eq!(review.commented_lines_for_file("a.rs", PrDiffSide::Right), vec![10, 11, 12]);
        assert_eq!(review.items_at_line("a.rs", PrDiffSide::Right, 11).len(), 1);
        assert!(review.update_comment(id, "updated".to_string()));
        assert_eq!(review.comments[0].body, "updated");
        assert!(review.remove_comment(id));
        assert!(review.comments.is_empty());
    }
}
