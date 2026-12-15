//! GitHub Pull Request review backend powered exclusively by the `gh` CLI
//! and local Git plumbing (zero HTTP/OAuth client reimplementation).
//!
//! Review comments, code suggestions, and thread replies are staged locally
//! in [`StagedReview`] until the reviewer explicitly submits them.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::json::JsonValue;
use crate::{FileEntry, FileStatus, StageState};

/// Preset filter tabs for the PR browser workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrFilter {
    ReviewRequested,
    Open,
    Mine,
    Drafts,
    Closed,
}

impl PrFilter {
    pub const ALL: [PrFilter; 5] = [
        PrFilter::ReviewRequested,
        PrFilter::Open,
        PrFilter::Mine,
        PrFilter::Drafts,
        PrFilter::Closed,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::ReviewRequested => "Review Req",
            Self::Open => "Open",
            Self::Mine => "Mine",
            Self::Drafts => "Drafts",
            Self::Closed => "Closed",
        }
    }

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&f| f == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    pub fn prev(self) -> Self {
        let idx = Self::ALL.iter().position(|&f| f == self).unwrap_or(0);
        Self::ALL[(idx + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// Aggregated CI check status for a PR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrCheckState {
    Success,
    Failure,
    Pending,
    #[default]
    Neutral,
}

impl PrCheckState {
    pub const fn icon(self) -> &'static str {
        match self {
            Self::Success => "●",
            Self::Failure => "✗",
            Self::Pending => "◐",
            Self::Neutral => "·",
        }
    }
}

/// One CI check run or commit status on the PR head commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrCheckItem {
    pub name: String,
    pub workflow: String,
    pub status: String,
    pub conclusion: String,
    pub state: PrCheckState,
    pub details_url: String,
    pub run_id: Option<String>,
}

/// High-level GitHub review decision on a PR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrReviewDecision {
    Approved,
    ChangesRequested,
    ReviewRequired,
    #[default]
    None,
}

impl PrReviewDecision {
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Approved => "✓",
            Self::ChangesRequested => "✗",
            Self::ReviewRequired => "○",
            Self::None => "·",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Approved => "Approved",
            Self::ChangesRequested => "Changes requested",
            Self::ReviewRequired => "Review required",
            Self::None => "No decision",
        }
    }

    fn from_str(s: &str) -> Self {
        match s {
            "APPROVED" => Self::Approved,
            "CHANGES_REQUESTED" => Self::ChangesRequested,
            "REVIEW_REQUIRED" => Self::ReviewRequired,
            _ => Self::None,
        }
    }
}

/// Summary row for one PR in the PR Browser list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrSummary {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub is_draft: bool,
    pub author: String,
    pub head_ref: String,
    pub base_ref: String,
    pub head_oid: String,
    pub base_oid: String,
    pub additions: usize,
    pub deletions: usize,
    pub changed_files: usize,
    pub review_decision: PrReviewDecision,
    pub check_state: PrCheckState,
    pub checks_passed: usize,
    pub checks_failed: usize,
    pub checks_pending: usize,
    pub checks_total: usize,
    pub updated_at: String,
    pub url: String,
    pub labels: Vec<String>,
    pub body: String,
}

/// One commit inside a PR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrCommit {
    pub oid: String,
    pub short_oid: String,
    pub headline: String,
    pub author: String,
    pub committed_date: String,
}

/// GitHub's native per-file viewed state for the current viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrFileViewedState {
    Viewed,
    #[default]
    Unviewed,
    Dismissed,
}

impl PrFileViewedState {
    pub const fn checkbox(self) -> &'static str {
        match self {
            Self::Viewed => "[✓]",
            Self::Unviewed => "[ ]",
            Self::Dismissed => "[!]",
        }
    }

    fn from_str(s: &str) -> Self {
        match s {
            "VIEWED" => Self::Viewed,
            "DISMISSED" => Self::Dismissed,
            _ => Self::Unviewed,
        }
    }
}

/// One changed file reported by GitHub for a PR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrFileInfo {
    pub path: String,
    pub status: FileStatus,
    pub additions: usize,
    pub deletions: usize,
    pub viewed_state: PrFileViewedState,
}

impl PrFileInfo {
    pub fn to_file_entry(&self) -> FileEntry {
        FileEntry {
            path: self.path.clone(),
            old_path: None,
            status: self.status,
            stage: StageState::ReadOnly,
        }
    }
}

/// Side of the diff an inline thread or staged comment attaches to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrDiffSide {
    Left,
    Right,
}

impl PrDiffSide {
    pub const fn api_str(self) -> &'static str {
        match self {
            Self::Left => "LEFT",
            Self::Right => "RIGHT",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Left => "BASE",
            Self::Right => "HEAD",
        }
    }

    fn from_str(s: &str) -> Self {
        if s.eq_ignore_ascii_case("LEFT") {
            Self::Left
        } else {
            Self::Right
        }
    }
}

/// One individual comment inside a review thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrComment {
    pub id: String,
    pub database_id: Option<u64>,
    pub author: String,
    pub author_association: String,
    pub body: String,
    pub created_at: String,
    pub is_minimized: bool,
}

/// One GitHub pull request review thread anchored to a file and line (or line range).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrReviewThread {
    pub id: String,
    pub path: String,
    pub line: Option<usize>,
    pub original_line: Option<usize>,
    pub start_line: Option<usize>,
    pub original_start_line: Option<usize>,
    pub side: PrDiffSide,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub diff_hunk: String,
    pub comments: Vec<PrComment>,
}

impl PrReviewThread {
    /// Best 1-based line number to display this thread on.
    pub fn display_line(&self) -> Option<usize> {
        self.line.or(self.original_line)
    }

    /// Best 1-based start line if this thread spans a multi-line range.
    pub fn display_start_line(&self) -> Option<usize> {
        self.start_line.or(self.original_start_line)
    }

    pub fn first_comment(&self) -> Option<&PrComment> {
        self.comments.first()
    }
}

/// One submitted review on the PR (for review history & "since last review").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrReviewEntry {
    pub id: String,
    pub author: String,
    pub state: String,
    pub body: String,
    pub submitted_at: String,
    pub commit_oid: Option<String>,
}

/// One top-level conversation comment on the PR timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrTimelineComment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub created_at: String,
}

/// Full details for a Pull Request fetched via `gh api graphql`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrDetails {
    pub owner: String,
    pub repo_name: String,
    pub node_id: String,
    pub viewer_login: String,
    pub summary: PrSummary,
    pub commits: Vec<PrCommit>,
    pub files: Vec<PrFileInfo>,
    pub checks: Vec<PrCheckItem>,
    pub threads: Vec<PrReviewThread>,
    pub reviews: Vec<PrReviewEntry>,
    pub timeline_comments: Vec<PrTimelineComment>,
    /// Commit OID from the viewer's most recent submitted review (if any),
    /// enabling "Since My Last Review" incremental diffing.
    pub last_viewer_review_oid: Option<String>,
}

impl PrDetails {
    pub fn unresolved_thread_count(&self) -> usize {
        self.threads.iter().filter(|t| !t.is_resolved).count()
    }

    pub fn unresolved_threads_for_file(&self, path: &str) -> usize {
        self.threads
            .iter()
            .filter(|t| t.path == path && !t.is_resolved)
            .count()
    }

    pub fn viewed_file_count(&self) -> usize {
        self.files
            .iter()
            .filter(|f| f.viewed_state == PrFileViewedState::Viewed)
            .count()
    }

    pub fn file_viewed_state(&self, path: &str) -> PrFileViewedState {
        self.files
            .iter()
            .find(|f| f.path == path)
            .map(|f| f.viewed_state)
            .unwrap_or(PrFileViewedState::Unviewed)
    }

    pub fn set_file_viewed_state(&mut self, path: &str, state: PrFileViewedState) {
        if let Some(f) = self.files.iter_mut().find(|f| f.path == path) {
            f.viewed_state = state;
        }
    }

    pub fn set_thread_resolved(&mut self, thread_id: &str, resolved: bool) {
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            t.is_resolved = resolved;
        }
    }
}

/// Diff scope mode inside a PR Review session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrDiffScopeMode {
    /// Full PR diff (`base_oid...head_oid`, 3-dot merge-base).
    FullPr,
    /// Single commit inside the PR (`commits[idx]`).
    SingleCommit(usize),
    /// Only changes since the viewer's last submitted review (`oid..head_oid`).
    SinceLastReview(String),
}

impl PrDiffScopeMode {
    pub fn label(&self, commits: &[PrCommit]) -> String {
        match self {
            Self::FullPr => "Full PR".to_string(),
            Self::SingleCommit(idx) => {
                if let Some(c) = commits.get(*idx) {
                    format!("Commit {}/{} ({})", idx + 1, commits.len(), c.short_oid)
                } else {
                    format!("Commit {}", idx + 1)
                }
            }
            Self::SinceLastReview(oid) => {
                let short = if oid.len() >= 7 { &oid[..7] } else { oid };
                format!("Since review ({short}..HEAD)")
            }
        }
    }
}

/// Review submission verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReviewEvent {
    #[default]
    Comment,
    Approve,
    RequestChanges,
}

impl ReviewEvent {
    pub const ALL: [ReviewEvent; 3] = [
        ReviewEvent::Comment,
        ReviewEvent::Approve,
        ReviewEvent::RequestChanges,
    ];

    pub const fn api_str(self) -> &'static str {
        match self {
            Self::Comment => "COMMENT",
            Self::Approve => "APPROVE",
            Self::RequestChanges => "REQUEST_CHANGES",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Comment => "Comment",
            Self::Approve => "Approve",
            Self::RequestChanges => "Request Changes",
        }
    }
}

/// A locally staged inline comment, code suggestion, or thread reply waiting
/// to be submitted atomically with the review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedComment {
    pub id: u64,
    pub path: String,
    pub side: PrDiffSide,
    /// Inclusive 1-based start line for multi-line comments (strictly `< line`).
    pub start_line: Option<usize>,
    /// Inclusive 1-based end (or single) line.
    pub line: usize,
    pub body: String,
    pub is_suggestion: bool,
    /// If `Some(thread_id)`, staged as a reply to an existing GitHub thread.
    pub reply_to_thread_id: Option<String>,
}

impl StagedComment {
    pub fn line_range_label(&self) -> String {
        match self.start_line {
            Some(s) if s < self.line => format!("L{s}-L{}", self.line),
            _ => format!("L{}", self.line),
        }
    }
}

/// Locally staged review state for an open PR review session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StagedReview {
    pub pr_number: u64,
    pub head_oid: String,
    pub body: String,
    pub event: ReviewEvent,
    pub comments: Vec<StagedComment>,
    next_id: u64,
}

impl StagedReview {
    pub fn new(pr_number: u64, head_oid: String) -> Self {
        Self {
            pr_number,
            head_oid,
            body: String::new(),
            event: ReviewEvent::Comment,
            comments: Vec::new(),
            next_id: 1,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stage_comment(
        &mut self,
        path: String,
        side: PrDiffSide,
        start_line: Option<usize>,
        line: usize,
        body: String,
        is_suggestion: bool,
        reply_to_thread_id: Option<String>,
    ) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let normalized_start = start_line.filter(|&s| s < line);
        self.comments.push(StagedComment {
            id,
            path,
            side,
            start_line: normalized_start,
            line,
            body,
            is_suggestion,
            reply_to_thread_id,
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

    pub fn has_unsent_work(&self) -> bool {
        !self.comments.is_empty() || !self.body.trim().is_empty()
    }

    pub fn clear_submitted(&mut self) {
        self.comments.clear();
        self.body.clear();
        self.event = ReviewEvent::Comment;
    }
}

/// Outcome returned after submitting a staged review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitReviewOutcome {
    pub review_submitted: bool,
    pub inline_comments_posted: usize,
    pub replies_posted: usize,
    pub event: ReviewEvent,
}

impl SubmitReviewOutcome {
    pub fn summary_message(&self, pr_number: u64) -> String {
        let mut parts = Vec::new();
        if self.review_submitted {
            parts.push(self.event.label().to_string());
        }
        if self.inline_comments_posted > 0 {
            parts.push(format!(
                "{} inline comment{}",
                self.inline_comments_posted,
                if self.inline_comments_posted == 1 { "" } else { "s" }
            ));
        }
        if self.replies_posted > 0 {
            parts.push(format!(
                "{} repl{}",
                self.replies_posted,
                if self.replies_posted == 1 { "y" } else { "ies" }
            ));
        }
        if parts.is_empty() {
            format!("PR #{pr_number}: nothing to submit")
        } else {
            format!("Submitted PR #{pr_number} review: {}", parts.join(", "))
        }
    }
}

// ---------------------------------------------------------------------------
// `gh` CLI invocation helpers
// ---------------------------------------------------------------------------

fn gh_program() -> String {
    std::env::var("DIFFBANDIT_GH_BIN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "gh".to_string())
}

fn run_gh(root: &Path, args: &[&str], stdin_data: Option<&str>) -> Result<String, String> {
    let bin = gh_program();
    let mut cmd = Command::new(&bin);
    cmd.args(args)
        .current_dir(root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if stdin_data.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }

    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            format!(
                "`{bin}` CLI not found on PATH — install GitHub CLI (https://cli.github.com) and run `gh auth login`"
            )
        } else {
            format!("failed to invoke `{bin}`: {e}")
        }
    })?;

    if let Some(input) = stdin_data {
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(input.as_bytes())
                .map_err(|e| format!("failed writing stdin to `{bin}`: {e}"))?;
        }
    }

    let output = child
        .wait_with_output()
        .map_err(|e| format!("failed waiting on `{bin}`: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        return Err(if msg.is_empty() {
            format!("`{bin} {}` exited with {}", args.join(" "), output.status)
        } else {
            msg
        });
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Resolve GitHub `(owner, repo)` for `root` using `gh repo view`.
pub fn detect_github_repo(root: &Path) -> Result<(String, String), String> {
    let out = run_gh(root, &["repo", "view", "--json", "nameWithOwner"], None)?;
    let val = JsonValue::parse(&out)?;
    let full = val
        .get("nameWithOwner")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "gh repo view did not return nameWithOwner".to_string())?;
    let (owner, name) = full
        .split_once('/')
        .ok_or_else(|| format!("unexpected nameWithOwner: {full:?}"))?;
    Ok((owner.to_string(), name.to_string()))
}

const PR_LIST_JSON_FIELDS: &str = "number,title,state,isDraft,author,headRefName,baseRefName,headRefOid,baseRefOid,additions,deletions,changedFiles,reviewDecision,statusCheckRollup,updatedAt,url,labels,body";

/// List pull requests matching `filter` via `gh pr list`.
pub fn list_prs(root: &Path, filter: PrFilter) -> Result<Vec<PrSummary>, String> {
    let mut args = vec!["pr", "list", "--limit", "50", "--json", PR_LIST_JSON_FIELDS];
    match filter {
        PrFilter::ReviewRequested => {
            args.extend(["--state", "open", "--search", "review-requested:@me"]);
        }
        PrFilter::Open => {
            args.extend(["--state", "open"]);
        }
        PrFilter::Mine => {
            args.extend(["--state", "open", "--author", "@me"]);
        }
        PrFilter::Drafts => {
            args.extend(["--state", "open", "--draft"]);
        }
        PrFilter::Closed => {
            args.extend(["--state", "closed"]);
        }
    }

    let out = run_gh(root, &args, None)?;
    parse_pr_list_json(&out)
}

const PR_DETAILS_GRAPHQL: &str = r#"
query($owner: String!, $name: String!, $number: Int!) {
  viewer { login }
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      id
      number
      title
      body
      state
      isDraft
      url
      updatedAt
      additions
      deletions
      changedFiles
      reviewDecision
      baseRefName
      baseRefOid
      headRefName
      headRefOid
      author { login }
      labels(first: 20) { nodes { name } }
      commits(first: 100) {
        nodes {
          commit {
            oid
            abbreviatedOid
            messageHeadline
            committedDate
            author { name user { login } }
          }
        }
      }
      files(first: 100) {
        nodes {
          path
          additions
          deletions
          changeType
          viewerViewedState
        }
      }
      reviews(last: 50) {
        nodes {
          id
          state
          body
          submittedAt
          author { login }
          commit { oid }
        }
      }
      comments(last: 50) {
        nodes {
          id
          body
          createdAt
          author { login }
        }
      }
      reviewThreads(first: 100) {
        nodes {
          id
          isResolved
          isOutdated
          path
          line
          originalLine
          startLine
          originalStartLine
          diffSide
          comments(first: 50) {
            nodes {
              id
              databaseId
              body
              createdAt
              authorAssociation
              diffHunk
              isMinimized
              author { login }
            }
          }
        }
      }
      latestCommit: commits(last: 1) {
        nodes {
          commit {
            statusCheckRollup {
              state
              contexts(first: 50) {
                nodes {
                  __typename
                  ... on CheckRun {
                    name
                    status
                    conclusion
                    detailsUrl
                    checkSuite { workflowRun { databaseId workflow { name } } }
                  }
                  ... on StatusContext {
                    context
                    state
                    targetUrl
                    description
                  }
                }
              }
            }
          }
        }
      }
    }
  }
}
"#;

/// Fetch complete PR details (files + viewed states, commits, review threads,
/// reviews, timeline comments, and CI checks) in one `gh api graphql` call.
pub fn fetch_pr_details(root: &Path, number: u64) -> Result<PrDetails, String> {
    let (owner, repo_name) = detect_github_repo(root)?;
    let num_str = number.to_string();
    let out = run_gh(
        root,
        &[
            "api",
            "graphql",
            "-f",
            &format!("query={PR_DETAILS_GRAPHQL}"),
            "-f",
            &format!("owner={owner}"),
            "-f",
            &format!("name={repo_name}"),
            "-F",
            &format!("number={num_str}"),
        ],
        None,
    )?;
    parse_pr_details_graphql(&out, &owner, &repo_name)
}

/// Sync a file's Viewed / Unviewed checkbox to GitHub via `gh api graphql`.
pub fn set_file_viewed(
    root: &Path,
    pr_node_id: &str,
    path: &str,
    viewed: bool,
) -> Result<(), String> {
    let mutation = if viewed {
        "mutation($prId: ID!, $path: String!) { markFileAsViewed(input: { pullRequestId: $prId, path: $path }) { pullRequest { id } } }"
    } else {
        "mutation($prId: ID!, $path: String!) { unmarkFileAsViewed(input: { pullRequestId: $prId, path: $path }) { pullRequest { id } } }"
    };
    let out = run_gh(
        root,
        &[
            "api",
            "graphql",
            "-f",
            &format!("query={mutation}"),
            "-f",
            &format!("prId={pr_node_id}"),
            "-f",
            &format!("path={path}"),
        ],
        None,
    )?;
    check_graphql_errors(&out)
}

/// Resolve or unresolve a GitHub review thread via `gh api graphql`.
pub fn set_thread_resolved(root: &Path, thread_id: &str, resolve: bool) -> Result<(), String> {
    let mutation = if resolve {
        "mutation($tid: ID!) { resolveReviewThread(input: { threadId: $tid }) { thread { id isResolved } } }"
    } else {
        "mutation($tid: ID!) { unresolveReviewThread(input: { threadId: $tid }) { thread { id isResolved } } }"
    };
    let out = run_gh(
        root,
        &[
            "api",
            "graphql",
            "-f",
            &format!("query={mutation}"),
            "-f",
            &format!("tid={thread_id}"),
        ],
        None,
    )?;
    check_graphql_errors(&out)
}

/// Post a top-level PR conversation comment via `gh pr comment`.
pub fn add_pr_comment(root: &Path, number: u64, body: &str) -> Result<(), String> {
    if body.trim().is_empty() {
        return Err("comment body cannot be empty".to_string());
    }
    let num = number.to_string();
    run_gh(root, &["pr", "comment", &num, "--body-file", "-"], Some(body))?;
    Ok(())
}

/// Post a reply to an existing GitHub review thread via `gh api graphql`.
pub fn reply_to_thread(root: &Path, thread_id: &str, body: &str) -> Result<(), String> {
    let mutation = "mutation($tid: ID!, $body: String!) { addPullRequestReviewThreadReply(input: { pullRequestReviewThreadId: $tid, body: $body }) { comment { id } } }";
    let out = run_gh(
        root,
        &[
            "api",
            "graphql",
            "-f",
            &format!("query={mutation}"),
            "-f",
            &format!("tid={thread_id}"),
            "-f",
            &format!("body={body}"),
        ],
        None,
    )?;
    check_graphql_errors(&out)
}

/// Submit the locally staged review (overall verdict + summary + all staged
/// inline comments/suggestions + all staged thread replies) via `gh`.
pub fn submit_staged_review(
    root: &Path,
    details: &PrDetails,
    staged: &StagedReview,
) -> Result<SubmitReviewOutcome, String> {
    let mut inline_items: Vec<&StagedComment> = Vec::new();
    let mut reply_items: Vec<&StagedComment> = Vec::new();
    for c in &staged.comments {
        if c.reply_to_thread_id.is_some() {
            reply_items.push(c);
        } else {
            inline_items.push(c);
        }
    }

    let need_review_post = staged.event != ReviewEvent::Comment
        || !staged.body.trim().is_empty()
        || !inline_items.is_empty();

    let mut review_submitted = false;
    let mut inline_posted = 0usize;

    if need_review_post {
        let payload = build_review_submission_json(staged, &inline_items);
        let endpoint = format!(
            "repos/{}/{}/pulls/{}/reviews",
            details.owner, details.repo_name, details.summary.number
        );
        run_gh(
            root,
            &["api", &endpoint, "--method", "POST", "--input", "-"],
            Some(&payload),
        )?;
        review_submitted = true;
        inline_posted = inline_items.len();
    }

    let mut replies_posted = 0usize;
    for reply in reply_items {
        if let Some(tid) = reply.reply_to_thread_id.as_deref() {
            reply_to_thread(root, tid, &reply.body)?;
            replies_posted += 1;
        }
    }

    Ok(SubmitReviewOutcome {
        review_submitted,
        inline_comments_posted: inline_posted,
        replies_posted,
        event: staged.event,
    })
}

/// Encode the REST payload for `POST repos/{owner}/{repo}/pulls/{number}/reviews`.
pub fn build_review_submission_json(
    staged: &StagedReview,
    inline_items: &[&StagedComment],
) -> String {
    let comments_json: Vec<JsonValue> = inline_items
        .iter()
        .map(|c| {
            let mut fields = vec![
                ("path".to_string(), JsonValue::String(c.path.clone())),
                ("line".to_string(), JsonValue::Int(c.line as i64)),
                (
                    "side".to_string(),
                    JsonValue::String(c.side.api_str().to_string()),
                ),
                ("body".to_string(), JsonValue::String(c.body.clone())),
            ];
            if let Some(start) = c.start_line {
                if start < c.line {
                    fields.push(("start_line".to_string(), JsonValue::Int(start as i64)));
                    fields.push((
                        "start_side".to_string(),
                        JsonValue::String(c.side.api_str().to_string()),
                    ));
                }
            }
            JsonValue::Object(fields)
        })
        .collect();

    let mut root_fields = vec![
        ("body".to_string(), JsonValue::String(staged.body.clone())),
        (
            "event".to_string(),
            JsonValue::String(staged.event.api_str().to_string()),
        ),
    ];
    if !staged.head_oid.is_empty() {
        root_fields.push((
            "commit_id".to_string(),
            JsonValue::String(staged.head_oid.clone()),
        ));
    }
    if !comments_json.is_empty() {
        root_fields.push(("comments".to_string(), JsonValue::Array(comments_json)));
    }
    JsonValue::Object(root_fields).to_json_string()
}

/// Fetch failed CI check logs for a GitHub Actions workflow run via `gh run view`.
pub fn fetch_failed_check_log(root: &Path, run_id: &str) -> Result<String, String> {
    let out = run_gh(root, &["run", "view", run_id, "--log-failed"], None)?;
    if out.trim().is_empty() {
        // Fallback to general run log if no step was tagged failed yet.
        run_gh(root, &["run", "view", run_id], None)
    } else {
        Ok(out)
    }
}

/// Check out a PR locally via `gh pr checkout`.
pub fn checkout_pr(root: &Path, number: u64) -> Result<String, String> {
    let num = number.to_string();
    let out = run_gh(root, &["pr", "checkout", &num], None)?;
    let trimmed = out.trim();
    if trimmed.is_empty() {
        Ok(format!("Checked out PR #{number}"))
    } else {
        Ok(trimmed.to_string())
    }
}

/// Open a PR in the user's browser via `gh pr view --web`.
pub fn open_pr_in_browser(root: &Path, number: u64) -> Result<(), String> {
    let num = number.to_string();
    run_gh(root, &["pr", "view", &num, "--web"], None)?;
    Ok(())
}

/// Ensure the PR's base & head commit objects exist in the local Git object
/// database **without switching branches or touching the working tree**.
///
/// Returns `Ok(true)` if both commits are available locally in git, or `Ok(false)`
/// if one or both are still missing (caller can fall back to `fetch_blob_via_gh`).
pub fn ensure_pr_objects_local(root: &Path, details: &PrDetails) -> Result<bool, String> {
    let has_obj = |oid: &str| -> bool {
        if oid.is_empty() {
            return false;
        }
        Command::new("git")
            .args(["cat-file", "-e", &format!("{oid}^{{commit}}")])
            .current_dir(root)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    };

    let base_ok = has_obj(&details.summary.base_oid);
    let head_ok = has_obj(&details.summary.head_oid);
    if base_ok && head_ok {
        return Ok(true);
    }

    // Fetch PR head ref without modifying any local branch or working tree.
    if !head_ok {
        let refspec = format!("pull/{}/head", details.summary.number);
        let _ = Command::new("git")
            .args(["fetch", "--no-tags", "origin", &refspec])
            .current_dir(root)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    if !base_ok && !details.summary.base_ref.is_empty() {
        let _ = Command::new("git")
            .args(["fetch", "--no-tags", "origin", &details.summary.base_ref])
            .current_dir(root)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    Ok(has_obj(&details.summary.base_oid) && has_obj(&details.summary.head_oid))
}

/// Fallback blob loader via `gh api repos/{owner}/{repo}/contents/{path}?ref={oid}`
/// for shallow clones or deleted forks where local `git` does not have the commit.
pub fn fetch_blob_via_gh(
    root: &Path,
    owner: &str,
    repo_name: &str,
    path: &str,
    git_ref: &str,
) -> Result<Option<String>, String> {
    let endpoint = format!("repos/{owner}/{repo_name}/contents/{path}?ref={git_ref}");
    let out = match run_gh(root, &["api", &endpoint], None) {
        Ok(s) => s,
        Err(e) if e.contains("404") || e.contains("Not Found") => return Ok(None),
        Err(e) => return Err(e),
    };
    let val = JsonValue::parse(&out)?;
    if let Some(b64) = val.get("content").and_then(JsonValue::as_str) {
        let decoded = decode_base64_lossy(b64);
        Ok(Some(decoded))
    } else {
        Ok(None)
    }
}

// ---------------------------------------------------------------------------
// JSON & GraphQL Parsers
// ---------------------------------------------------------------------------

fn check_graphql_errors(raw: &str) -> Result<(), String> {
    let val = JsonValue::parse(raw)?;
    if let Some(errs) = val.get("errors").and_then(JsonValue::as_array) {
        if !errs.is_empty() {
            let msgs: Vec<String> = errs
                .iter()
                .filter_map(|e| e.get("message").and_then(JsonValue::as_str).map(String::from))
                .collect();
            return Err(if msgs.is_empty() {
                "GraphQL mutation failed".to_string()
            } else {
                msgs.join("; ")
            });
        }
    }
    Ok(())
}

pub fn parse_pr_list_json(raw: &str) -> Result<Vec<PrSummary>, String> {
    let val = JsonValue::parse(raw)?;
    let arr = val
        .as_array()
        .ok_or_else(|| "expected JSON array from gh pr list".to_string())?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let mut s = PrSummary {
            number: item.get("number").and_then(JsonValue::as_u64).unwrap_or(0),
            title: str_field(item, "title"),
            state: str_field(item, "state"),
            is_draft: item
                .get("isDraft")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
            author: item
                .path(&["author", "login"])
                .and_then(JsonValue::as_str)
                .unwrap_or("ghost")
                .to_string(),
            head_ref: str_field(item, "headRefName"),
            base_ref: str_field(item, "baseRefName"),
            head_oid: str_field(item, "headRefOid"),
            base_oid: str_field(item, "baseRefOid"),
            additions: item
                .get("additions")
                .and_then(JsonValue::as_usize)
                .unwrap_or(0),
            deletions: item
                .get("deletions")
                .and_then(JsonValue::as_usize)
                .unwrap_or(0),
            changed_files: item
                .get("changedFiles")
                .and_then(JsonValue::as_usize)
                .unwrap_or(0),
            review_decision: PrReviewDecision::from_str(&str_field(item, "reviewDecision")),
            updated_at: str_field(item, "updatedAt"),
            url: str_field(item, "url"),
            body: str_field(item, "body"),
            labels: item
                .get("labels")
                .and_then(JsonValue::as_array)
                .map(|ls| {
                    ls.iter()
                        .filter_map(|l| l.get("name").and_then(JsonValue::as_str).map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
            ..PrSummary::default()
        };

        if let Some(checks) = item.get("statusCheckRollup").and_then(JsonValue::as_array) {
            let parsed = parse_rest_checks(checks);
            apply_check_counts(&mut s, &parsed);
        }
        out.push(s);
    }
    Ok(out)
}

pub fn parse_pr_details_graphql(
    raw: &str,
    owner: &str,
    repo_name: &str,
) -> Result<PrDetails, String> {
    check_graphql_errors(raw)?;
    let val = JsonValue::parse(raw)?;
    let viewer_login = val
        .path(&["data", "viewer", "login"])
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_string();
    let pr = val
        .path(&["data", "repository", "pullRequest"])
        .filter(|v| !v.is_null())
        .ok_or_else(|| "pull request not found in GraphQL response".to_string())?;

    let mut summary = PrSummary {
        number: pr.get("number").and_then(JsonValue::as_u64).unwrap_or(0),
        title: str_field(pr, "title"),
        state: str_field(pr, "state"),
        is_draft: pr
            .get("isDraft")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
        author: pr
            .path(&["author", "login"])
            .and_then(JsonValue::as_str)
            .unwrap_or("ghost")
            .to_string(),
        head_ref: str_field(pr, "headRefName"),
        base_ref: str_field(pr, "baseRefName"),
        head_oid: str_field(pr, "headRefOid"),
        base_oid: str_field(pr, "baseRefOid"),
        additions: pr
            .get("additions")
            .and_then(JsonValue::as_usize)
            .unwrap_or(0),
        deletions: pr
            .get("deletions")
            .and_then(JsonValue::as_usize)
            .unwrap_or(0),
        changed_files: pr
            .get("changedFiles")
            .and_then(JsonValue::as_usize)
            .unwrap_or(0),
        review_decision: PrReviewDecision::from_str(&str_field(pr, "reviewDecision")),
        updated_at: str_field(pr, "updatedAt"),
        url: str_field(pr, "url"),
        body: str_field(pr, "body"),
        labels: pr
            .path(&["labels", "nodes"])
            .and_then(JsonValue::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|l| l.get("name").and_then(JsonValue::as_str).map(String::from))
                    .collect()
            })
            .unwrap_or_default(),
        ..PrSummary::default()
    };

    let commits: Vec<PrCommit> = pr
        .path(&["commits", "nodes"])
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|node| {
                    let c = node.get("commit")?;
                    let oid = str_field(c, "oid");
                    let short_oid = str_field(c, "abbreviatedOid");
                    let author = c
                        .path(&["author", "user", "login"])
                        .and_then(JsonValue::as_str)
                        .or_else(|| c.path(&["author", "name"]).and_then(JsonValue::as_str))
                        .unwrap_or("unknown")
                        .to_string();
                    Some(PrCommit {
                        short_oid: if short_oid.is_empty() && oid.len() >= 7 {
                            oid[..7].to_string()
                        } else {
                            short_oid
                        },
                        oid,
                        headline: str_field(c, "messageHeadline"),
                        author,
                        committed_date: str_field(c, "committedDate"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let files: Vec<PrFileInfo> = pr
        .path(&["files", "nodes"])
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .map(|f| PrFileInfo {
                    path: str_field(f, "path"),
                    status: match str_field(f, "changeType").as_str() {
                        "ADDED" => FileStatus::Added,
                        "DELETED" => FileStatus::Deleted,
                        "RENAMED" => FileStatus::Renamed,
                        _ => FileStatus::Modified,
                    },
                    additions: f.get("additions").and_then(JsonValue::as_usize).unwrap_or(0),
                    deletions: f.get("deletions").and_then(JsonValue::as_usize).unwrap_or(0),
                    viewed_state: PrFileViewedState::from_str(&str_field(f, "viewerViewedState")),
                })
                .collect()
        })
        .unwrap_or_default();

    let reviews: Vec<PrReviewEntry> = pr
        .path(&["reviews", "nodes"])
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .map(|r| PrReviewEntry {
                    id: str_field(r, "id"),
                    author: r
                        .path(&["author", "login"])
                        .and_then(JsonValue::as_str)
                        .unwrap_or("ghost")
                        .to_string(),
                    state: str_field(r, "state"),
                    body: str_field(r, "body"),
                    submitted_at: str_field(r, "submittedAt"),
                    commit_oid: r
                        .path(&["commit", "oid"])
                        .and_then(JsonValue::as_str)
                        .map(String::from),
                })
                .collect()
        })
        .unwrap_or_default();

    // Find the viewer's most recent submitted review commit OID (when it differs
    // from current head_oid, "Since My Last Review" is immediately actionable).
    let last_viewer_review_oid = if viewer_login.is_empty() {
        None
    } else {
        reviews
            .iter()
            .rev()
            .find(|r| {
                r.author.eq_ignore_ascii_case(&viewer_login)
                    && r.state != "PENDING"
                    && r.commit_oid.as_deref().is_some_and(|oid| !oid.is_empty())
            })
            .and_then(|r| r.commit_oid.clone())
    };

    let timeline_comments: Vec<PrTimelineComment> = pr
        .path(&["comments", "nodes"])
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .map(|c| PrTimelineComment {
                    id: str_field(c, "id"),
                    author: c
                        .path(&["author", "login"])
                        .and_then(JsonValue::as_str)
                        .unwrap_or("ghost")
                        .to_string(),
                    body: str_field(c, "body"),
                    created_at: str_field(c, "createdAt"),
                })
                .collect()
        })
        .unwrap_or_default();

    let threads: Vec<PrReviewThread> = pr
        .path(&["reviewThreads", "nodes"])
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .map(|t| {
                    let comments = t
                        .path(&["comments", "nodes"])
                        .and_then(JsonValue::as_array)
                        .map(|carr| {
                            carr.iter()
                                .map(|c| PrComment {
                                    id: str_field(c, "id"),
                                    database_id: c.get("databaseId").and_then(JsonValue::as_u64),
                                    author: c
                                        .path(&["author", "login"])
                                        .and_then(JsonValue::as_str)
                                        .unwrap_or("ghost")
                                        .to_string(),
                                    author_association: str_field(c, "authorAssociation"),
                                    body: str_field(c, "body"),
                                    created_at: str_field(c, "createdAt"),
                                    is_minimized: c
                                        .get("isMinimized")
                                        .and_then(JsonValue::as_bool)
                                        .unwrap_or(false),
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let diff_hunk = t
                        .path(&["comments", "nodes"])
                        .and_then(JsonValue::as_array)
                        .and_then(|carr| carr.first())
                        .map(|c| str_field(c, "diffHunk"))
                        .unwrap_or_default();
                    PrReviewThread {
                        id: str_field(t, "id"),
                        path: str_field(t, "path"),
                        line: t.get("line").and_then(JsonValue::as_usize),
                        original_line: t.get("originalLine").and_then(JsonValue::as_usize),
                        start_line: t.get("startLine").and_then(JsonValue::as_usize),
                        original_start_line: t
                            .get("originalStartLine")
                            .and_then(JsonValue::as_usize),
                        side: PrDiffSide::from_str(&str_field(t, "diffSide")),
                        is_resolved: t
                            .get("isResolved")
                            .and_then(JsonValue::as_bool)
                            .unwrap_or(false),
                        is_outdated: t
                            .get("isOutdated")
                            .and_then(JsonValue::as_bool)
                            .unwrap_or(false),
                        diff_hunk,
                        comments,
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    let checks = pr
        .path(&["latestCommit", "nodes"])
        .and_then(JsonValue::as_array)
        .and_then(|nodes| nodes.first())
        .and_then(|n| n.path(&["commit", "statusCheckRollup", "contexts", "nodes"]))
        .and_then(JsonValue::as_array)
        .map(parse_graphql_checks)
        .unwrap_or_default();

    apply_check_counts(&mut summary, &checks);

    Ok(PrDetails {
        owner: owner.to_string(),
        repo_name: repo_name.to_string(),
        node_id: str_field(pr, "id"),
        viewer_login,
        summary,
        commits,
        files,
        checks,
        threads,
        reviews,
        timeline_comments,
        last_viewer_review_oid,
    })
}

fn str_field(v: &JsonValue, key: &str) -> String {
    v.get(key)
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_string()
}

fn classify_check(status: &str, conclusion: &str) -> PrCheckState {
    let st = status.to_ascii_uppercase();
    let conc = conclusion.to_ascii_uppercase();
    if matches!(
        conc.as_str(),
        "FAILURE" | "TIMED_OUT" | "STARTUP_FAILURE" | "ACTION_REQUIRED" | "ERROR"
    ) || matches!(st.as_str(), "FAILURE" | "ERROR")
    {
        PrCheckState::Failure
    } else if matches!(st.as_str(), "QUEUED" | "IN_PROGRESS" | "PENDING" | "EXPECTED" | "WAITING")
        || (conc.is_empty() && st != "COMPLETED" && st != "SUCCESS")
    {
        PrCheckState::Pending
    } else if matches!(conc.as_str(), "SUCCESS") || st == "SUCCESS" {
        PrCheckState::Success
    } else {
        PrCheckState::Neutral
    }
}

fn extract_run_id_from_url(url: &str) -> Option<String> {
    let idx = url.find("/actions/runs/")?;
    let rest = &url[idx + "/actions/runs/".len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        Some(digits)
    }
}

fn parse_rest_checks(arr: &[JsonValue]) -> Vec<PrCheckItem> {
    arr.iter()
        .map(|c| {
            let name = c
                .get("name")
                .or_else(|| c.get("context"))
                .and_then(JsonValue::as_str)
                .unwrap_or("check")
                .to_string();
            let workflow = str_field(c, "workflowName");
            let status = c
                .get("status")
                .or_else(|| c.get("state"))
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string();
            let conclusion = str_field(c, "conclusion");
            let details_url = c
                .get("detailsUrl")
                .or_else(|| c.get("targetUrl"))
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string();
            let run_id = extract_run_id_from_url(&details_url);
            let state = classify_check(&status, &conclusion);
            PrCheckItem {
                name,
                workflow,
                status,
                conclusion,
                state,
                details_url,
                run_id,
            }
        })
        .collect()
}

fn parse_graphql_checks(arr: &[JsonValue]) -> Vec<PrCheckItem> {
    arr.iter()
        .map(|c| {
            let typename = str_field(c, "__typename");
            if typename == "StatusContext" {
                let name = str_field(c, "context");
                let status = str_field(c, "state");
                let details_url = str_field(c, "targetUrl");
                let run_id = extract_run_id_from_url(&details_url);
                let state = classify_check(&status, "");
                PrCheckItem {
                    name,
                    workflow: String::new(),
                    status: status.clone(),
                    conclusion: status,
                    state,
                    details_url,
                    run_id,
                }
            } else {
                let name = str_field(c, "name");
                let status = str_field(c, "status");
                let conclusion = str_field(c, "conclusion");
                let details_url = str_field(c, "detailsUrl");
                let workflow = c
                    .path(&["checkSuite", "workflowRun", "workflow", "name"])
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_string();
                let run_id = c
                    .path(&["checkSuite", "workflowRun", "databaseId"])
                    .and_then(JsonValue::as_u64)
                    .map(|id| id.to_string())
                    .or_else(|| extract_run_id_from_url(&details_url));
                let state = classify_check(&status, &conclusion);
                PrCheckItem {
                    name,
                    workflow,
                    status,
                    conclusion,
                    state,
                    details_url,
                    run_id,
                }
            }
        })
        .collect()
}

fn apply_check_counts(summary: &mut PrSummary, checks: &[PrCheckItem]) {
    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut pending = 0usize;
    for ch in checks {
        match ch.state {
            PrCheckState::Success => passed += 1,
            PrCheckState::Failure => failed += 1,
            PrCheckState::Pending => pending += 1,
            PrCheckState::Neutral => {}
        }
    }
    summary.checks_total = checks.len();
    summary.checks_passed = passed;
    summary.checks_failed = failed;
    summary.checks_pending = pending;
    summary.check_state = if failed > 0 {
        PrCheckState::Failure
    } else if pending > 0 {
        PrCheckState::Pending
    } else if passed > 0 {
        PrCheckState::Success
    } else {
        PrCheckState::Neutral
    };
}

/// Format an ISO-8601 GitHub timestamp (e.g. `"2026-12-14T16:20:00Z"`) compactly.
pub fn format_short_timestamp(iso: &str) -> String {
    if iso.len() >= 16 && iso.as_bytes().get(10) == Some(&b'T') {
        format!("{} {}", &iso[..10], &iso[11..16])
    } else {
        iso.to_string()
    }
}

/// Pure-Rust base64 decoder for `gh api repos/.../contents/...` fallback blobs.
fn decode_base64_lossy(input: &str) -> String {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for &b in input.as_bytes() {
        if b == b'=' {
            break;
        }
        if let Some(v) = val(b) {
            buf = (buf << 6) | (v as u32);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push(((buf >> bits) & 0xFF) as u8);
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pr_list_and_checks() {
        let raw = r#"[
            {
                "number": 42,
                "title": "Add Bezier connector smoothing",
                "state": "OPEN",
                "isDraft": false,
                "author": { "login": "alice" },
                "headRefName": "feat/bezier",
                "baseRefName": "main",
                "headRefOid": "1111111111111111",
                "baseRefOid": "0000000000000000",
                "additions": 120,
                "deletions": 15,
                "changedFiles": 3,
                "reviewDecision": "REVIEW_REQUIRED",
                "updatedAt": "2026-12-14T15:30:00Z",
                "url": "https://github.com/org/repo/pull/42",
                "labels": [{"name": "enhancement"}, {"name": "ui"}],
                "body": "Improves curve rendering.",
                "statusCheckRollup": [
                    {"name": "clippy", "status": "COMPLETED", "conclusion": "SUCCESS", "detailsUrl": "https://github.com/org/repo/actions/runs/998877/job/1"},
                    {"name": "test-windows", "status": "COMPLETED", "conclusion": "FAILURE", "detailsUrl": "https://github.com/org/repo/actions/runs/998877/job/2"}
                ]
            }
        ]"#;
        let prs = parse_pr_list_json(raw).expect("parse list");
        assert_eq!(prs.len(), 1);
        let p = &prs[0];
        assert_eq!(p.number, 42);
        assert_eq!(p.author, "alice");
        assert_eq!(p.check_state, PrCheckState::Failure);
        assert_eq!(p.checks_passed, 1);
        assert_eq!(p.checks_failed, 1);
        assert_eq!(p.checks_total, 2);
        assert_eq!(p.labels, vec!["enhancement", "ui"]);
        assert_eq!(p.review_decision, PrReviewDecision::ReviewRequired);
    }

    #[test]
    fn parses_graphql_details_and_last_viewer_review() {
        let raw = r#"{
          "data": {
            "viewer": { "login": "corey" },
            "repository": {
              "pullRequest": {
                "id": "PR_kwDO123",
                "number": 7,
                "title": "Refactor VCS",
                "body": "Body text",
                "state": "OPEN",
                "isDraft": false,
                "url": "https://github.com/org/repo/pull/7",
                "updatedAt": "2026-12-14T16:00:00Z",
                "additions": 40,
                "deletions": 10,
                "changedFiles": 2,
                "reviewDecision": "CHANGES_REQUESTED",
                "baseRefName": "main",
                "baseRefOid": "aaaa111",
                "headRefName": "refactor-vcs",
                "headRefOid": "cccc333",
                "author": { "login": "bob" },
                "labels": { "nodes": [{ "name": "refactor" }] },
                "commits": { "nodes": [
                  { "commit": { "oid": "bbbb222", "abbreviatedOid": "bbbb222", "messageHeadline": "step 1", "committedDate": "2026-12-13T10:00:00Z", "author": { "name": "Bob", "user": { "login": "bob" } } } },
                  { "commit": { "oid": "cccc333", "abbreviatedOid": "cccc333", "messageHeadline": "address feedback", "committedDate": "2026-12-14T10:00:00Z", "author": { "name": "Bob", "user": { "login": "bob" } } } }
                ] },
                "files": { "nodes": [
                  { "path": "src/lib.rs", "additions": 30, "deletions": 5, "changeType": "MODIFIED", "viewerViewedState": "VIEWED" },
                  { "path": "src/pr.rs", "additions": 10, "deletions": 5, "changeType": "ADDED", "viewerViewedState": "DISMISSED" }
                ] },
                "reviews": { "nodes": [
                  { "id": "R1", "state": "CHANGES_REQUESTED", "body": "Please fix nil check", "submittedAt": "2026-12-13T12:00:00Z", "author": { "login": "corey" }, "commit": { "oid": "bbbb222" } }
                ] },
                "comments": { "nodes": [
                  { "id": "C1", "body": "Ready for another pass!", "createdAt": "2026-12-14T11:00:00Z", "author": { "login": "bob" } }
                ] },
                "reviewThreads": { "nodes": [
                  {
                    "id": "T1",
                    "isResolved": false,
                    "isOutdated": false,
                    "path": "src/lib.rs",
                    "line": 24,
                    "originalLine": 24,
                    "startLine": 22,
                    "originalStartLine": 22,
                    "diffSide": "RIGHT",
                    "comments": { "nodes": [
                      { "id": "RC1", "databaseId": 55, "body": "Handle empty slice?", "createdAt": "2026-12-13T12:00:00Z", "authorAssociation": "OWNER", "diffHunk": "@@ -20,5 +20,6 @@", "isMinimized": false, "author": { "login": "corey" } }
                    ] }
                  }
                ] },
                "latestCommit": { "nodes": [
                  { "commit": { "statusCheckRollup": { "state": "FAILURE", "contexts": { "nodes": [
                    { "__typename": "CheckRun", "name": "cargo test", "status": "COMPLETED", "conclusion": "FAILURE", "detailsUrl": "https://github.com/org/repo/actions/runs/12345/job/9", "checkSuite": { "workflowRun": { "databaseId": 12345, "workflow": { "name": "CI" } } } }
                  ] } } } }
                ] }
              }
            }
          }
        }"#;
        let det = parse_pr_details_graphql(raw, "org", "repo").expect("parse details");
        assert_eq!(det.viewer_login, "corey");
        assert_eq!(det.last_viewer_review_oid.as_deref(), Some("bbbb222"));
        assert_eq!(det.viewed_file_count(), 1);
        assert_eq!(det.files[1].viewed_state, PrFileViewedState::Dismissed);
        assert_eq!(det.unresolved_thread_count(), 1);
        assert_eq!(det.threads[0].start_line, Some(22));
        assert_eq!(det.threads[0].line, Some(24));
        assert_eq!(det.checks[0].run_id.as_deref(), Some("12345"));
        assert_eq!(det.checks[0].workflow, "CI");
    }

    #[test]
    fn builds_review_submission_payload_with_single_and_multiline_comments() {
        let mut staged = StagedReview::new(42, "deadbeef".to_string());
        staged.event = ReviewEvent::RequestChanges;
        staged.body = "Two small nits".to_string();
        staged.stage_comment(
            "src/a.rs".into(),
            PrDiffSide::Right,
            None,
            10,
            "Rename var".into(),
            false,
            None,
        );
        staged.stage_comment(
            "src/b.rs".into(),
            PrDiffSide::Left,
            Some(5),
            8,
            "```suggestion\nfoo()\n```".into(),
            true,
            None,
        );
        let inline: Vec<&StagedComment> = staged.comments.iter().collect();
        let encoded = build_review_submission_json(&staged, &inline);
        let parsed = JsonValue::parse(&encoded).expect("valid json");
        assert_eq!(parsed.get("event").and_then(JsonValue::as_str), Some("REQUEST_CHANGES"));
        assert_eq!(parsed.get("commit_id").and_then(JsonValue::as_str), Some("deadbeef"));
        let comments = parsed.get("comments").and_then(JsonValue::as_array).unwrap();
        assert_eq!(comments.len(), 2);
        assert!(comments[0].get("start_line").is_none());
        assert_eq!(comments[1].get("start_line").and_then(JsonValue::as_i64), Some(5));
        assert_eq!(comments[1].get("start_side").and_then(JsonValue::as_str), Some("LEFT"));
    }

    #[test]
    fn decodes_base64_blob() {
        assert_eq!(decode_base64_lossy("aGVsbG8gd29ybGQK\n"), "hello world\n");
    }
}
