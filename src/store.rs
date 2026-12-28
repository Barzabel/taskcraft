//! Per-project file storage per docs/storage-and-tools-spec.md (утверждена лидером).
//!
//! Layout: `<data-root>\<project>\{project.json, ABOUT.md, tasks.json, agents.json, JOURNAL.md}`.
//! UTF-8 without BOM, LF, 2-space indent, trailing newline. Writes go under a
//! `tasks.json.lock` directory lock; JSON state is replaced atomically
//! (tmp + rename), readers never lock. JOURNAL.md is append-only Markdown.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

use crate::import::ImportItem;

pub(crate) mod accounts;
pub(crate) mod assist;
mod exchange;
mod focus;
pub use exchange::Exchange;
pub mod jira;
pub mod knowledge;
mod lock;
use lock::acquire_lock;
pub mod personal;
pub mod plan;
pub mod portfolio;
pub mod pr_watch;
pub mod project_work;
mod review_packet;
pub use review_packet::ReviewPacket;
pub(crate) mod station;
pub mod team;
mod workflow;
pub mod workspace;
pub use workflow::{Report, Worker, Workflow, WorkflowAction};

pub const ALLOWED_STATUSES: &str =
    "backlog, refinement, pending, in_progress, review, testing, blocked, completed, deleted";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Backlog,
    Refinement,
    Pending,
    InProgress,
    /// #85: review stage after development, orthogonal to the verified workflow.
    Review,
    Testing,
    Blocked,
    Completed,
    Deleted,
}

impl Status {
    fn resolves_dependency(self) -> bool {
        matches!(self, Status::Completed | Status::Deleted)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Status::Backlog => "backlog",
            Status::Refinement => "refinement",
            Status::Pending => "pending",
            Status::InProgress => "in_progress",
            Status::Review => "review",
            Status::Testing => "testing",
            Status::Blocked => "blocked",
            Status::Completed => "completed",
            Status::Deleted => "deleted",
        }
    }

    pub fn parse(s: &str) -> Result<Status> {
        match s {
            "backlog" => Ok(Status::Backlog),
            "refinement" => Ok(Status::Refinement),
            "pending" => Ok(Status::Pending),
            "in_progress" => Ok(Status::InProgress),
            "review" => Ok(Status::Review),
            "testing" => Ok(Status::Testing),
            "blocked" => Ok(Status::Blocked),
            "completed" => Ok(Status::Completed),
            "deleted" => Ok(Status::Deleted),
            _ => Err(StoreError::InvalidStatus(s.to_string())),
        }
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

pub const ALLOWED_WORK_TYPES: &str =
    "general, analysis, design, development, testing, coordination, acceptance";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkType {
    #[default]
    General,
    Analysis,
    Design,
    Development,
    Testing,
    Coordination,
    Acceptance,
}

impl WorkType {
    pub fn as_str(self) -> &'static str {
        match self {
            WorkType::General => "general",
            WorkType::Analysis => "analysis",
            WorkType::Design => "design",
            WorkType::Development => "development",
            WorkType::Testing => "testing",
            WorkType::Coordination => "coordination",
            WorkType::Acceptance => "acceptance",
        }
    }

    pub fn parse(s: &str) -> Result<WorkType> {
        match s {
            "general" => Ok(WorkType::General),
            "analysis" => Ok(WorkType::Analysis),
            "design" => Ok(WorkType::Design),
            "development" => Ok(WorkType::Development),
            "testing" => Ok(WorkType::Testing),
            "coordination" => Ok(WorkType::Coordination),
            "acceptance" => Ok(WorkType::Acceptance),
            _ => Err(StoreError::InvalidWorkType(s.to_string())),
        }
    }
}

impl fmt::Display for WorkType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

pub const ALLOWED_PRIORITIES: &str = "low, medium, high, critical";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Low,
    #[default]
    Medium,
    High,
    Critical,
}

impl Priority {
    pub fn as_str(self) -> &'static str {
        match self {
            Priority::Low => "low",
            Priority::Medium => "medium",
            Priority::High => "high",
            Priority::Critical => "critical",
        }
    }

    pub fn parse(s: &str) -> Result<Priority> {
        match s {
            "low" => Ok(Priority::Low),
            "medium" => Ok(Priority::Medium),
            "high" => Ok(Priority::High),
            "critical" => Ok(Priority::Critical),
            _ => Err(StoreError::InvalidPriority(s.to_string())),
        }
    }
}

impl fmt::Display for Priority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectMeta {
    pub name: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectPage {
    pub name: String,
    pub created_at: String,
    pub description: String,
    pub links: Vec<String>,
    pub about: String,
    pub updated_at: Option<String>,
    pub author: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ProjectFile {
    name: String,
    created_at: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    links: Vec<String>,
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    author: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    Active,
    Draining,
}

impl AgentState {
    pub fn as_str(self) -> &'static str {
        match self {
            AgentState::Active => "active",
            AgentState::Draining => "draining",
        }
    }
}

/// One live or expired process registration in agents.json (key order is stable).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRegistration {
    pub agent_id: String,
    pub session_id: String,
    // Clients may reuse a session ID after deregistering, even within one
    // timestamp second. A fresh registration must not revive a previous offer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) registration_id: Option<String>,
    pub roles: Vec<String>,
    pub capabilities: Vec<String>,
    pub state: AgentState,
    pub registered_at: String,
    pub last_seen_at: String,
    pub registration_expires_at: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "team::plan::read_wait"
    )]
    pub(crate) plan_wait: Option<team::plan::PlanWait>,
}

impl AgentRegistration {
    // Managed processes remember the generation as well as the client-supplied
    // session. A deliberate re-registration may reuse the same session ID.
    fn check_instance(&self, expected: &Self) -> Result<()> {
        if self.agent_id != expected.agent_id
            || self.session_id != expected.session_id
            || self.registration_id != expected.registration_id
        {
            return Err(StoreError::AgentSessionMismatch(expected.agent_id.clone()));
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct AgentsFile {
    project: String,
    agents: Vec<AgentRegistration>,
    // Delivery belongs to the logical recipient, even between registrations.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    inbox_cursors: std::collections::BTreeMap<String, std::collections::BTreeMap<u64, u64>>,
}

/// Allowed repeat anchors (#80). Extension only via a spec delta.
pub const ALLOWED_REPEAT_ANCHORS: &str = "completion, scheduled";

/// Accepted repeat intervals, in days.
pub const REPEAT_INTERVAL_DAYS: std::ops::RangeInclusive<u32> = 1..=365;

/// What the interval counts from (#80). `completion` — from the moment the cycle was closed
/// (the event-driven default: there is no daemon); `scheduled` — from the planned slot, recorded
/// for a future scheduler and otherwise identical today.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepeatAnchor {
    #[default]
    Completion,
    Scheduled,
}

impl RepeatAnchor {
    pub fn as_str(self) -> &'static str {
        match self {
            RepeatAnchor::Completion => "completion",
            RepeatAnchor::Scheduled => "scheduled",
        }
    }

    pub fn parse(s: &str) -> Result<RepeatAnchor> {
        match s.trim().to_ascii_lowercase().as_str() {
            "completion" => Ok(RepeatAnchor::Completion),
            "scheduled" => Ok(RepeatAnchor::Scheduled),
            _ => Err(StoreError::RepeatAnchorInvalid(s.to_string())),
        }
    }
}

impl fmt::Display for RepeatAnchor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Recurrence rule of a task (#80): completing the task spawns the next instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repeat {
    pub interval_days: u32,
    #[serde(default)]
    pub anchor: RepeatAnchor,
}

impl Repeat {
    /// `7d`, `7`, `1 day` → a 7/7/1-day rule with the default anchor.
    pub fn parse_interval(raw: &str) -> Result<Repeat> {
        let cleaned = raw.trim().to_ascii_lowercase();
        let digits: String = cleaned.chars().take_while(char::is_ascii_digit).collect();
        let rest = cleaned[digits.len()..].trim();
        if digits.is_empty() || !matches!(rest, "" | "d" | "day" | "days") {
            return Err(StoreError::RepeatInvalid(raw.to_string()));
        }
        let interval_days = digits
            .parse::<u32>()
            .map_err(|_| StoreError::RepeatInvalid(raw.to_string()))?;
        let rule = Repeat {
            interval_days,
            anchor: RepeatAnchor::default(),
        };
        rule.validate()?;
        Ok(rule)
    }

    pub fn validate(self) -> Result<()> {
        if REPEAT_INTERVAL_DAYS.contains(&self.interval_days) {
            Ok(())
        } else {
            Err(StoreError::RepeatInterval(self.interval_days))
        }
    }
}

/// CLI argument of `--repeat`: `7d`/`7` sets the rule, `off`/`none` clears it (#80).
pub fn parse_repeat_arg(raw: &str) -> Result<Option<Repeat>> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" | "none" | "no" => Ok(None),
        _ => Repeat::parse_interval(raw).map(Some),
    }
}

/// CLI argument of `--repeat-anchor` (#80).
pub fn parse_repeat_anchor(raw: &str) -> Result<RepeatAnchor> {
    RepeatAnchor::parse(raw)
}

/// Allowed review actions (#85). Extension only via a spec delta.
pub const ALLOWED_REVIEW_ACTIONS: &str = "request, approve, return";

/// One review operation (#85). The store exposes them as separate methods; the enum exists for
/// the MCP/CLI/UI argument surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewAction {
    Request,
    Approve,
    Return,
}

impl ReviewAction {
    pub fn as_str(self) -> &'static str {
        match self {
            ReviewAction::Request => "request",
            ReviewAction::Approve => "approve",
            ReviewAction::Return => "return",
        }
    }

    pub fn parse(s: &str) -> Result<ReviewAction> {
        match s.trim().to_ascii_lowercase().as_str() {
            "request" => Ok(ReviewAction::Request),
            "approve" => Ok(ReviewAction::Approve),
            "return" => Ok(ReviewAction::Return),
            _ => Err(StoreError::InvalidReviewAction(s.to_string())),
        }
    }
}

impl fmt::Display for ReviewAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Task as stored in tasks.json (key order is part of the file format).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Task {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<Workflow>,
    pub id: u64,
    pub project: String,
    pub subject: String,
    pub description: String,
    /// Executor's final answer (§10). Absent in pre-v0.3 files — serde(default) reads "".
    #[serde(default)]
    pub result: String,
    /// Attached files (#79). Light records only — the binaries live in `attachments/<id>/`
    /// next to tasks.json. Absent in pre-v0.6 files — serde(default) reads an empty list; any
    /// later write adds the key as `[]` to every task of the file.
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    pub status: Status,
    /// Current kind of work. Absent in pre-workflow files — serde(default) reads general.
    #[serde(default)]
    pub work_type: WorkType,
    /// Absent in v0.1 files — serde(default) reads them as medium.
    #[serde(default)]
    pub priority: Priority,
    /// «Подтверждено человеком» (§11). Absent in pre-v0.4 files — serde(default) reads false.
    #[serde(default)]
    pub human_accepted: bool,
    pub owner: Option<String>,
    /// #85: reviewer that requested/approved/returned the current review round. Same update
    /// semantics as `owner`; the key is omitted from the file while unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    /// Agent that actually CLAIMED the task (bus-spec §2.2, Д20). Not the same as `owner`
    /// (assignment). Absent in pre-v0.5 files — serde(default) reads null.
    #[serde(default)]
    pub claimed_by: Option<String>,
    /// RFC 3339 UTC moment of the claim (§12.1).
    #[serde(default)]
    pub claimed_at: Option<String>,
    /// RFC 3339 UTC moment the claim stops being live (§12.1, Д16: default 600 s).
    /// Once passed the claim is dead: `task_next` offers the task again and `task_claim`
    /// re-claims it (T6/#50), recording the previous holder in a `role=system` comment.
    #[serde(default)]
    pub lease_until: Option<String>,
    /// #80: recurrence rule. Absent in pre-v0.7 files — serde(default) reads null; closing the
    /// cycle (status → completed) spawns the next instance.
    #[serde(default)]
    pub repeat: Option<Repeat>,
    /// #80: id of the completed instance this one was generated from (null = created by hand).
    #[serde(default)]
    pub recurring_from: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_watch: Option<pr_watch::PrWatch>,
    pub blocked_by: Vec<u64>,
    pub created_at: String,
    pub updated_at: String,
}

/// Allowed attachment kinds (#79). Extension only via a spec delta.
pub const ALLOWED_ATTACHMENT_KINDS: &str = "image, screenshot, document";

/// Cap for an inline text extract on the wire (#79): the read paths embed at most this many
/// chars. The stored `.txt` keeps the full text, `text_extract_truncated` marks the cut and
/// `text_extract_path` lets a client read the rest.
pub const ATTACHMENT_TEXT_INLINE_LIMIT: usize = 4000;

/// #98: bound free-text fields so one comment/description/result cannot bloat
/// tasks.json and slow every later save/load. Kept below jira's 2 MiB cap.
pub const MAX_COMMENT_BYTES: usize = 256 * 1024;
pub const MAX_TASK_TEXT_BYTES: usize = 1024 * 1024;
/// #112: stored check observations match the run-check output cap.
pub const MAX_CHECK_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
/// #106: attachment ceiling, aligned with the 128 MiB artifact cap.
pub const MAX_ATTACHMENT_BYTES: u64 = 128 * 1024 * 1024;

/// Kind of an attached file (#79). `screenshot` is only ever explicit — a name cannot tell a
/// screen from a photo, so the extension default yields `image` or `document`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    Image,
    Screenshot,
    Document,
}

impl AttachmentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            AttachmentKind::Image => "image",
            AttachmentKind::Screenshot => "screenshot",
            AttachmentKind::Document => "document",
        }
    }

    pub fn parse(s: &str) -> Result<AttachmentKind> {
        match s {
            "image" => Ok(AttachmentKind::Image),
            "screenshot" => Ok(AttachmentKind::Screenshot),
            "document" => Ok(AttachmentKind::Document),
            _ => Err(StoreError::AttachmentKindInvalid(s.to_string())),
        }
    }

    /// Extension-based default: known image extensions are images, everything else is a document.
    pub fn from_file_name(name: &str) -> AttachmentKind {
        let ext = Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        match ext.as_str() {
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "heic" | "avif" => {
                AttachmentKind::Image
            }
            _ => AttachmentKind::Document,
        }
    }
}

impl fmt::Display for AttachmentKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One attachment record as stored in tasks.json (#79): light metadata only, never bytes, so the
/// file stays notebook-readable and git-diffable. Paths are relative to the project dir
/// (`attachments/<task_id>/<name>`), always `/`-separated, so a copied project folder stays valid.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub file: String,
    pub kind: AttachmentKind,
    #[serde(default)]
    pub caption: String,
    /// Relative path of the UTF-8 text extract (OCR output or a written-down excerpt), if any.
    #[serde(default)]
    pub text_extract: Option<String>,
    pub sha256: String,
    #[serde(default)]
    pub added_by: Option<String>,
    pub added_at: String,
}

/// Read shape of one attachment (#79, `task_get`/`task_list`/UI): the stored record plus
/// absolute paths and the inline text extract. `path` is what a multimodal client opens itself;
/// `text_extract` is the text (capped by [`ATTACHMENT_TEXT_INLINE_LIMIT`]) and
/// `text_extract_path` the full file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AttachmentView {
    pub file: String,
    pub path: String,
    pub kind: AttachmentKind,
    pub caption: String,
    pub sha256: String,
    pub added_by: Option<String>,
    pub added_at: String,
    pub text_extract: Option<String>,
    pub text_extract_path: Option<String>,
    pub text_extract_truncated: bool,
}

/// Task as returned by MCP/UI: stored fields plus computed `blocks` and the attachment read view.
#[derive(Debug, Clone)]
pub struct TaskView {
    pub task: Task,
    pub jira: Option<jira::JiraSnapshot>,
    pub parent: Option<u64>,
    pub blocks: Vec<u64>,
    pub attachments: Vec<AttachmentView>,
}

impl Serialize for TaskView {
    /// Flattening the task would emit `attachments` twice (stored records + read view), so this
    /// impl replaces the stored key with the view (#79). Everything else behaves like the
    /// previous `#[serde(flatten)]`: task fields stay at the top level, `blocks` and
    /// `attachments` follow.
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::Error as _;
        let mut value = serde_json::to_value(&self.task).map_err(S::Error::custom)?;
        if let Some(attempts) = value
            .pointer_mut("/workflow/attempts")
            .and_then(|v| v.as_array_mut())
        {
            for attempt in attempts {
                if let Some(obj) = attempt.as_object_mut() {
                    obj.remove("session");
                    obj.remove("ttl");
                    obj.remove("usage");
                    obj.remove("progress");
                }
            }
        }
        if let Some(obj) = value.as_object_mut() {
            if let Some(jira) = &self.jira {
                obj.insert(
                    "jira".into(),
                    serde_json::to_value(jira).map_err(S::Error::custom)?,
                );
            }
            if let Some(parent) = self.parent {
                obj.insert("parent".into(), parent.into());
            }
            // #85: the FILE omits `reviewer` while unset (spec #83), but the read shape always
            // carries the key so clients can rely on `reviewer: null` (like claimed_*).
            obj.entry("reviewer".to_string())
                .or_insert(serde_json::Value::Null);
            obj.insert(
                "attachments".to_string(),
                serde_json::to_value(&self.attachments).map_err(S::Error::custom)?,
            );
            obj.insert(
                "blocks".to_string(),
                serde_json::to_value(&self.blocks).map_err(S::Error::custom)?,
            );
        }
        value.serialize(serializer)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalEntry {
    pub ts: String,
    pub author: Option<String>,
    pub text: String,
}

/// Allowed comment author roles (bus-spec §2.4). Extension only via a spec delta.
pub const ALLOWED_ROLES: &str =
    "человек, leader, manager, analyst, designer, developer, tester, agent, system";

/// One comment (bus-spec §2.5). Append-only: an edit is a NEW comment (Д15).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    pub id: u64,
    pub author: String,
    pub role: String,
    pub text: String,
    pub created_at: String,
    #[serde(flatten)]
    pub meta: CommentMeta,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exchange: Option<Exchange>,
}

/// Public identifiers passed to the runner's child MCP process. The session
/// stays in the store and is checked against the assignment on each write.
#[derive(Debug, Clone)]
pub(crate) struct RunnerScope {
    pub project: String,
    pub task: u64,
    pub agent: String,
    pub role: String,
    pub attempt: u64,
}

impl RunnerScope {
    pub fn new(
        project: String,
        task: u64,
        agent: String,
        role: String,
        attempt: u64,
    ) -> Result<Self> {
        validate_project_name(&project)?;
        validate_agent(&agent)?;
        if !AGENT_ROLES.contains(&role.as_str()) {
            return Err(StoreError::InvalidAgentRole(role));
        }
        Ok(Self {
            project,
            task,
            agent,
            role,
            attempt,
        })
    }
    fn check_current(&self, agents: &AgentsFile, data: &TasksFile, task: &Task) -> Result<()> {
        let ts = now();
        let current = agents
            .agents
            .iter()
            .find(|a| a.agent_id == self.agent)
            .is_some_and(|a| {
                !registration_expired(a, &ts)
                    && a.roles.iter().any(|r| r == &self.role)
                    && allowed_claimant_roles(task.work_type).contains(&self.role.as_str())
                    && data
                        .work
                        .assignments
                        .get(&self.task)
                        .and_then(|v| v.last())
                        .is_some_and(|w| w.is_current(task, a, self.attempt, &ts))
            });
        if !current {
            return Err(StoreError::Workflow(
                "stale or expired runner attempt".into(),
            ));
        }
        Ok(())
    }
}

/// Posting policy belongs to the request. Only CommentMeta is persisted and
/// participates in the identity of a retried message.
#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema, clap::Args)]
#[group(skip)]
pub struct CommentOptions {
    /// Parent comment id in this task.
    #[arg(long)]
    pub reply_to: Option<u64>,
    /// Public routing label. Replies do not infer it.
    #[arg(long)]
    pub recipient: Option<String>,
    /// Stable retry key per task and author (1..80 ASCII letters, digits, dot, underscore or dash).
    #[arg(long)]
    pub client_message_id: Option<String>,
    /// Optional reply chain limit (1..64). The first message has depth 0.
    #[arg(long)]
    pub max_reply_depth: Option<u8>,
    /// Request a peer's help, answer a request or withdraw your own.
    #[arg(long, value_enum, requires_all = ["recipient", "client_message_id"])]
    pub exchange: Option<Exchange>,
    /// Live author registration for a peer exchange. Never included in the comment.
    #[arg(long, requires = "exchange")]
    pub session: Option<String>,
}

/// `data/<project>/comments/<task_id>.json` (§12.5). Absent file = empty list.
#[derive(Debug, Serialize, Deserialize)]
struct CommentsFile {
    task_id: u64,
    next_id: u64,
    comments: Vec<Comment>,
}

/// Read shape for MCP/API (§5.3): `{ "task_id": n, "comments": [Comment] }`.
#[derive(Debug, Clone, Serialize)]
pub struct CommentsView {
    pub task_id: u64,
    pub comments: Vec<Comment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_id: Option<u64>,
}

/// #105: the tasks.json schema this binary understands. A file written by a
/// newer binary carries a higher version; refuse it instead of silently
/// dropping unknown fields on the next save. Legacy files default to 0.
pub(crate) const TASKS_SCHEMA_VERSION: u64 = 1;

#[derive(Debug, Serialize, Deserialize)]
struct TasksFile {
    project: String,
    next_id: u64,
    tasks: Vec<Task>,
    #[serde(default)]
    work: project_work::ProjectWork,
    #[serde(default)]
    schema_version: u64,
}

#[derive(Debug)]
pub enum StoreError {
    InvalidQuery(String),
    InvalidProcess(String),
    InvalidPrWatch,
    Workflow(String),
    /// Name + the data dir that was actually searched (DEF-4/#60): a bare
    /// «project not found» reads as «no such project» даже когда проект лежит в другом data-dir.
    ProjectNotFound {
        name: String,
        data_dir: String,
    },
    ProjectExists(String),
    ProjectCreatedWithoutPrimary {
        project: ProjectMeta,
        cause: Box<StoreError>,
    },
    WorkspaceConflict(String),
    InvalidProjectName(String),
    TaskNotFound(u64, String),
    EmptySubject,
    InvalidStatus(String),
    InvalidWorkType(String),
    InvalidPriority(String),
    DeletedOnCreate,
    BlockedByNotFound(u64, String),
    BlockedByDeleted(u64),
    SelfBlock(u64),
    /// Prebuilt message: `corrupt file: <path> — <parse error>`.
    Corrupt(String),
    /// #105: tasks.json was written by a newer schema (found, supported).
    SchemaTooNew(u64, u64),
    /// Project dir display path; message ends with a backslash per spec.
    Busy(String),
    EmptyJournalText,
    EmptyProjectAuthor,
    InvalidProjectLink(String),
    Io(std::io::Error),
    /// §13/#35: status change errors with exact messages (no ALLOWED_STATUSES suffix).
    StatusDeletedForbidden,
    StatusSame(u64, String),
    OwnerRequiredForInProgress,
    /// bus-spec §3.1: agent id is 1..64 chars of A-Za-z0-9._-
    InvalidAgent(String),
    EmptyAgentRoles,
    InvalidAgentRole(String),
    InvalidCapability(String),
    InvalidSessionId(String),
    InvalidRegistrationTtl(u64),
    AgentSessionConflict(String),
    AgentNotRegistered(String),
    AgentSessionMismatch(String),
    AgentSessionExpired(String),
    AgentSessionDraining(String),
    OwnerNotRegistered(String, WorkType),
    OwnerRoleMismatch {
        owner: String,
        roles: Vec<String>,
        work_type: WorkType,
    },
    ClaimRoleMismatch {
        agent: String,
        roles: Vec<String>,
        work_type: WorkType,
    },
    ClaimedTaskAssignmentLocked(u64),
    /// bus-spec §3.1: claim is allowed only from pending.
    InvalidStatusForClaim(String),
    /// Task id + the agent that currently holds the claim.
    AlreadyClaimed(u64, String),
    /// Task id + the agent that tried to release somebody else's claim.
    NotClaimedBy(u64, String),
    NotInProgress(u64),
    /// Task id, assigned owner, requesting agent (require_owner=true).
    AssignedToOther(u64, String, String),
    /// bus-spec §3.5: lease_ttl must be 60..86400 seconds.
    InvalidLeaseTtl(u64),
    /// bus-spec §2.4: role must come from the fixed set.
    InvalidRole(String),
    EmptyCommentText,
    EmptyCommentAuthor,
    /// bus-spec §4.1: poll_ms must be 50..5000.
    InvalidPollMs,
    /// bus-spec §4.1: timeout_ms must be 1..300000.
    InvalidTimeoutMs,
    /// #79: the source path handed to `task attach` does not exist.
    AttachmentSourceNotFound(String),
    /// #79: the source path exists but is not a regular file (e.g. a directory).
    AttachmentSourceNotFile(String),
    /// #79: kind must come from the fixed set.
    AttachmentKindInvalid(String),
    /// #79: stored name must be 1..120 chars and never `..`/separator tricks.
    AttachmentNameInvalid(String),
    /// #79: text extract must be UTF-8 (the file is stored and inlined as text).
    AttachmentTextNotUtf8(String),
    /// #79: a deleted task takes no new attachments.
    AttachmentTaskDeleted(u64),
    /// #79: no such attachment record on the task (also: recorded file vanished from disk).
    AttachmentNotFound {
        task_id: u64,
        name: String,
    },
    /// #80: repeat argument is not `<days>[d|day|days]` and not `off`/`none`.
    RepeatInvalid(String),
    /// #80: repeat interval must be within REPEAT_INTERVAL_DAYS.
    RepeatInterval(u32),
    /// #80: repeat anchor must come from ALLOWED_REPEAT_ANCHORS.
    RepeatAnchorInvalid(String),
    /// #80: a deleted task cannot become recurring (or stop being it).
    RepeatDeletedTask(u64),
    /// #85: return/approve require the task to be in `review`.
    ReviewStatusWrong {
        id: u64,
        status: Status,
    },
    /// #85: request requires the task to be `in_progress`.
    ReviewRequestStatusWrong {
        id: u64,
        status: Status,
    },
    /// #85: a return must explain itself.
    EmptyReviewReason,
    /// #85: approve target must come from the allowed set.
    InvalidReviewTarget(String),
    /// #85: review action must come from ALLOWED_REVIEW_ACTIONS.
    InvalidReviewAction(String),
    /// #85: request/return/approve must name the acting reviewer.
    EmptyReviewActor,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::ProjectNotFound { name, data_dir } => write!(
                f,
                "project '{name}' not found in data dir '{data_dir}' (set --data-dir <path> or \
                 TASKCRAFT_DATA_DIR; list projects: taskcraft-cli project list)"
            ),
            StoreError::ProjectExists(n) => write!(f, "project already exists: '{n}'"),
            StoreError::ProjectCreatedWithoutPrimary { project, cause } => write!(
                f,
                "Project '{}' was created, but the primary selection failed. Fix the problem and retry only 'project primary <name>'. {cause}",
                project.name
            ),
            StoreError::WorkspaceConflict(message) => write!(f, "{message}"),
            StoreError::InvalidProjectName(r) => write!(f, "invalid project name: {r}"),
            StoreError::TaskNotFound(id, p) => {
                write!(f, "task not found: #{id} in project '{p}'")
            }
            StoreError::InvalidQuery(message) => write!(f, "{message}"),
            StoreError::Workflow(message) => write!(f, "{message}"),
            StoreError::InvalidProcess(message) => write!(f, "{message}"),
            StoreError::InvalidPrWatch => f.write_str("Укажите ссылку https://github.com/owner/repo/pull/123 и интервал от 1 до 10080 минут"),
            StoreError::EmptySubject => write!(f, "task subject must not be empty"),
            StoreError::InvalidStatus(v) => {
                write!(f, "invalid status: '{v}' (allowed: {ALLOWED_STATUSES})")
            }
            StoreError::InvalidWorkType(v) => {
                write!(
                    f,
                    "invalid work_type: '{v}' (allowed: {ALLOWED_WORK_TYPES})"
                )
            }
            StoreError::InvalidPriority(v) => {
                write!(f, "invalid priority: '{v}' (allowed: {ALLOWED_PRIORITIES})")
            }
            StoreError::DeletedOnCreate => write!(f, "invalid status for create: 'deleted'"),
            StoreError::BlockedByNotFound(id, p) => write!(
                f,
                "invalid blocked_by: task #{id} not found in project '{p}'"
            ),
            StoreError::BlockedByDeleted(id) => {
                write!(f, "invalid blocked_by: task #{id} is deleted")
            }
            StoreError::SelfBlock(id) => write!(f, "task #{id} cannot block itself"),
            StoreError::Corrupt(msg) => write!(f, "{msg}"),
            StoreError::SchemaTooNew(found, supported) => write!(
                f,
                "tasks.json schema version {found} requires a newer taskcraft (this binary \
                 supports {supported}); upgrade before opening this project"
            ),
            StoreError::Busy(dir) => write!(f, "storage busy: lock timeout in {dir}\\"),
            StoreError::EmptyJournalText => write!(f, "journal text must not be empty"),
            StoreError::EmptyProjectAuthor => write!(f, "project author must not be empty"),
            StoreError::InvalidProjectLink(link) => write!(
                f,
                "invalid project link: '{link}' (allowed: absolute http:// or https:// URL)"
            ),
            StoreError::Io(e) => write!(f, "io error: {e}"),
            StoreError::StatusDeletedForbidden => {
                write!(f, "invalid status for manual change: 'deleted'")
            }
            StoreError::StatusSame(id, st) => write!(f, "task #{id} already has status '{st}'"),
            StoreError::OwnerRequiredForInProgress => {
                write!(f, "owner is required for in_progress")
            }
            StoreError::InvalidAgent(v) => {
                write!(
                    f,
                    "invalid agent: '{v}' (allowed: 1..64 chars of A-Za-z0-9._-)"
                )
            }
            StoreError::EmptyAgentRoles => write!(f, "agent roles must not be empty"),
            StoreError::InvalidAgentRole(role) => {
                write!(
                    f,
                    "invalid agent role: '{role}' (allowed: {ALLOWED_AGENT_ROLES})"
                )
            }
            StoreError::InvalidCapability(capability) => write!(
                f,
                "invalid capability: '{capability}' (allowed: 1..128 chars of A-Za-z0-9._:-)"
            ),
            StoreError::InvalidSessionId(session) => write!(
                f,
                "invalid session_id: '{session}' (allowed: 1..128 chars of A-Za-z0-9._-)"
            ),
            StoreError::InvalidRegistrationTtl(ttl) => write!(
                f,
                "invalid registration lease_ttl: {ttl} (allowed: 1..86400)"
            ),
            StoreError::AgentSessionConflict(agent) => {
                write!(f, "agent '{agent}' already has a live session")
            }
            StoreError::AgentNotRegistered(agent) => {
                write!(f, "agent not registered: '{agent}'")
            }
            StoreError::AgentSessionMismatch(agent) => {
                write!(f, "stale session for agent '{agent}'")
            }
            StoreError::AgentSessionExpired(agent) => {
                write!(f, "agent session expired: '{agent}'")
            }
            StoreError::AgentSessionDraining(agent) => {
                write!(f, "agent session is draining: '{agent}'")
            }
            StoreError::OwnerNotRegistered(owner, work_type) => {
                write!(
                    f,
                    "owner '{owner}' is not registered for work_type '{work_type}'"
                )
            }
            StoreError::OwnerRoleMismatch {
                owner,
                roles,
                work_type,
            } => {
                write!(
                    f,
                    "owner '{owner}' roles [{}] are not compatible with work_type '{work_type}' (allowed owner roles: {})",
                    roles.join(","),
                    format_role_list(allowed_owner_roles(*work_type))
                )
            }
            StoreError::ClaimRoleMismatch {
                agent,
                roles,
                work_type,
            } => {
                write!(
                    f,
                    "agent '{agent}' roles [{}] are not compatible with work_type '{work_type}' for claim (allowed claimant roles: {})",
                    roles.join(","),
                    format_role_list(allowed_claimant_roles(*work_type))
                )
            }
            StoreError::ClaimedTaskAssignmentLocked(id) => {
                write!(
                    f,
                    "task #{id} owner/work_type cannot change while its claim is live"
                )
            }
            StoreError::InvalidStatusForClaim(st) => {
                write!(f, "invalid status for claim: '{st}' (allowed: pending)")
            }
            StoreError::AlreadyClaimed(id, holder) => {
                write!(f, "task #{id} already claimed by '{holder}'")
            }
            StoreError::NotClaimedBy(id, agent) => {
                write!(f, "task #{id} is not claimed by '{agent}'")
            }
            StoreError::NotInProgress(id) => write!(f, "task #{id} is not in progress"),
            StoreError::AssignedToOther(id, owner, agent) => {
                write!(f, "task #{id} is assigned to '{owner}', not '{agent}'")
            }
            StoreError::InvalidLeaseTtl(n) => {
                write!(f, "invalid lease_ttl: {n} (allowed: 60..86400)")
            }
            StoreError::InvalidRole(r) => {
                write!(f, "invalid role: '{r}' (allowed: {ALLOWED_ROLES})")
            }
            StoreError::EmptyCommentText => write!(f, "comment text must not be empty"),
            StoreError::EmptyCommentAuthor => write!(f, "comment author must not be empty"),
            StoreError::InvalidPollMs => write!(f, "invalid poll_ms: must be 50..5000"),
            StoreError::InvalidTimeoutMs => write!(f, "invalid timeout_ms: must be 1..300000"),
            StoreError::AttachmentSourceNotFound(path) => {
                write!(f, "attachment file not found: {path}")
            }
            StoreError::AttachmentSourceNotFile(path) => {
                write!(f, "attachment source is not a file: {path}")
            }
            StoreError::AttachmentKindInvalid(v) => write!(
                f,
                "invalid attachment kind: '{v}' (allowed: {ALLOWED_ATTACHMENT_KINDS})"
            ),
            StoreError::AttachmentNameInvalid(name) => write!(
                f,
                "invalid attachment name: '{name}' (allowed: 1..120 chars, no path separators)"
            ),
            StoreError::AttachmentTextNotUtf8(path) => {
                write!(f, "attachment text extract must be UTF-8: {path}")
            }
            StoreError::AttachmentTaskDeleted(id) => {
                write!(f, "task #{id} is deleted: attachments are closed")
            }
            StoreError::AttachmentNotFound { task_id, name } => {
                write!(f, "attachment not found: '{name}' in task #{task_id}")
            }
            StoreError::RepeatInvalid(v) => write!(
                f,
                "invalid repeat: '{v}' (allowed: <days>d in {REPEAT_INTERVAL_DAYS:?}, or 'off')"
            ),
            StoreError::RepeatInterval(days) => {
                write!(f, "invalid repeat interval: {days} (allowed: 1..365 days)")
            }
            StoreError::RepeatAnchorInvalid(v) => {
                write!(
                    f,
                    "invalid repeat anchor: '{v}' (allowed: {ALLOWED_REPEAT_ANCHORS})"
                )
            }
            StoreError::RepeatDeletedTask(id) => {
                write!(f, "task #{id} is deleted: repeat cannot be changed")
            }
            StoreError::ReviewStatusWrong { id, status } => {
                write!(f, "task #{id} must be in review (current status: {status})")
            }
            StoreError::ReviewRequestStatusWrong { id, status } => {
                write!(
                    f,
                    "task #{id} must be in progress (current status: {status})"
                )
            }
            StoreError::EmptyReviewReason => write!(f, "review reason must not be empty"),
            StoreError::InvalidReviewTarget(v) => {
                write!(f, "invalid review target: '{v}' (allowed: testing)")
            }
            StoreError::InvalidReviewAction(v) => {
                write!(
                    f,
                    "invalid review action: '{v}' (allowed: {ALLOWED_REVIEW_ACTIONS})"
                )
            }
            StoreError::EmptyReviewActor => write!(f, "review actor must not be empty"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<std::io::Error> for StoreError {
    fn from(e: std::io::Error) -> Self {
        StoreError::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn corrupt(path: &Path, e: impl fmt::Display) -> StoreError {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    StoreError::Corrupt(format!("corrupt file: {} — {e}", absolute.display()))
}

/// IO error with operation + path context (diagnostics for Windows races).
fn io_op(op: &str, path: &Path, e: std::io::Error) -> StoreError {
    StoreError::Io(std::io::Error::new(
        e.kind(),
        format!("{op} {}: {e}", path.display()),
    ))
}

pub fn validate_project_name(name: &str) -> Result<()> {
    let reason = if name.is_empty() {
        Some("must not be empty")
    } else if name.len() > 100 {
        Some("must be at most 100 characters")
    } else if name == "." || name == ".." {
        Some("must not be '.' or '..'")
    } else if name.ends_with('.') || name.ends_with(' ') {
        Some("must not end with a dot or space")
    } else if name
        .chars()
        .any(|c| c.is_control() || "\\/:*?\"<>|".contains(c))
    {
        Some("must not contain \\ / : * ? \" < > | or control characters")
    } else {
        None
    };
    match reason {
        Some(r) => Err(StoreError::InvalidProjectName(r.to_string())),
        None => Ok(()),
    }
}

/// Lease length for a claim (bus-spec Д16): 10 minutes by default, 60..86400 s allowed.
pub const DEFAULT_LEASE_TTL_SECS: u64 = 600;
pub const MIN_LEASE_TTL_SECS: u64 = 60;
pub const MAX_LEASE_TTL_SECS: u64 = 86400;

/// Agent id rules (bus-spec Д17): free string, 1..64 chars of `A-Za-z0-9._-`.
/// Legacy claims stay independent; the additive identity registry also uses this format.
pub fn validate_agent(agent: &str) -> Result<()> {
    let ok = !agent.is_empty()
        && agent.len() <= 64
        && agent
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(StoreError::InvalidAgent(agent.to_string()))
    }
}

pub const DEFAULT_REGISTRATION_TTL_SECS: u64 = 120;
pub const MAX_REGISTRATION_TTL_SECS: u64 = 86400;
pub const ALLOWED_AGENT_ROLES: &str =
    "leader, manager, analyst, designer, developer, tester, agent";
const AGENT_ROLES: [&str; 7] = [
    "leader",
    "manager",
    "analyst",
    "designer",
    "developer",
    "tester",
    "agent",
];

fn validate_session_id(session_id: &str) -> Result<()> {
    let ok = !session_id.is_empty()
        && session_id.len() <= 128
        && session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(StoreError::InvalidSessionId(session_id.to_string()))
    }
}

fn normalize_agent_roles(mut roles: Vec<String>) -> Result<Vec<String>> {
    if roles.is_empty() {
        return Err(StoreError::EmptyAgentRoles);
    }
    for role in &roles {
        if !AGENT_ROLES.contains(&role.as_str()) {
            return Err(StoreError::InvalidAgentRole(role.clone()));
        }
    }
    roles.sort();
    roles.dedup();
    Ok(roles)
}

pub(crate) fn normalize_capabilities(mut capabilities: Vec<String>) -> Result<Vec<String>> {
    for capability in &capabilities {
        let ok = !capability.is_empty()
            && capability.len() <= 128
            && capability
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'));
        if !ok {
            return Err(StoreError::InvalidCapability(capability.clone()));
        }
    }
    capabilities.sort();
    capabilities.dedup();
    Ok(capabilities)
}

pub(crate) fn validate_registration_ttl(ttl: Option<u64>) -> Result<u64> {
    let ttl = ttl.unwrap_or(DEFAULT_REGISTRATION_TTL_SECS);
    if (1..=MAX_REGISTRATION_TTL_SECS).contains(&ttl) {
        Ok(ttl)
    } else {
        Err(StoreError::InvalidRegistrationTtl(ttl))
    }
}

fn registration_expired(agent: &AgentRegistration, now_ts: &str) -> bool {
    agent.registration_expires_at.as_str() <= now_ts
}

fn current_registration_ttl(agent: &AgentRegistration) -> u64 {
    let last_seen = chrono::DateTime::parse_from_rfc3339(&agent.last_seen_at).ok();
    let expires = chrono::DateTime::parse_from_rfc3339(&agent.registration_expires_at).ok();
    last_seen
        .zip(expires)
        .and_then(|(seen, expires)| (expires - seen).num_seconds().try_into().ok())
        .filter(|ttl| (1..=MAX_REGISTRATION_TTL_SECS).contains(ttl))
        .unwrap_or(DEFAULT_REGISTRATION_TTL_SECS)
}

/// Comment author role must come from the fixed set (bus-spec §2.4).
pub fn validate_role(role: &str) -> Result<()> {
    const ROLES: [&str; 9] = [
        "человек",
        "leader",
        "manager",
        "analyst",
        "designer",
        "developer",
        "tester",
        "agent",
        "system",
    ];
    if ROLES.contains(&role) {
        Ok(())
    } else {
        Err(StoreError::InvalidRole(role.to_string()))
    }
}

/// Explicit lease_ttl must be inside 60..86400 seconds (bus-spec §3.5).
pub fn validate_lease_ttl(secs: u64) -> Result<u64> {
    if (MIN_LEASE_TTL_SECS..=MAX_LEASE_TTL_SECS).contains(&secs) {
        Ok(secs)
    } else {
        Err(StoreError::InvalidLeaseTtl(secs))
    }
}

/// `lease_until` = claim moment + ttl. Both are RFC 3339 UTC with second precision
/// (`now()` format), so an unparsable/absent `lease_until` is treated as NOT expired —
/// conservative until T6 (#50) implements expiry-driven re-claim.
fn lease_until_from(claimed_at: &str, ttl_secs: u64) -> Option<String> {
    chrono::DateTime::parse_from_rfc3339(claimed_at)
        .ok()
        .map(|dt| {
            (dt + chrono::Duration::seconds(ttl_secs as i64))
                .to_rfc3339_opts(SecondsFormat::Secs, true)
        })
}

fn lease_expired(task: &Task, now_ts: &str) -> bool {
    match &task.lease_until {
        // Lexicographic comparison is chronological for this fixed RFC 3339 UTC format.
        Some(until) => until.as_str() <= now_ts,
        None => false,
    }
}

/// `task_next` ordering (bus-spec §3.3): critical > high > medium > low, then id ascending.
fn priority_rank(p: Priority) -> u8 {
    match p {
        Priority::Critical => 0,
        Priority::High => 1,
        Priority::Medium => 2,
        Priority::Low => 3,
    }
}

fn format_role_list(roles: &[&str]) -> String {
    if roles.is_empty() {
        "<none>".to_string()
    } else {
        roles.join(", ")
    }
}

fn allowed_owner_roles(work_type: WorkType) -> &'static [&'static str] {
    match work_type {
        WorkType::General => &AGENT_ROLES,
        WorkType::Analysis => &["analyst"],
        WorkType::Design => &["designer"],
        WorkType::Development => &["developer"],
        WorkType::Testing => &["tester"],
        WorkType::Coordination => &["leader", "manager"],
        WorkType::Acceptance => &["человек"],
    }
}

fn allowed_claimant_roles(work_type: WorkType) -> &'static [&'static str] {
    match work_type {
        WorkType::General => &AGENT_ROLES,
        WorkType::Analysis => &["analyst"],
        WorkType::Design => &["designer"],
        WorkType::Development => &["developer"],
        WorkType::Testing => &["tester"],
        WorkType::Coordination => &["leader", "manager"],
        WorkType::Acceptance => &[],
    }
}

fn validate_typed_owner(task: &Task, agents: &AgentsFile) -> Result<()> {
    if task.work_type == WorkType::General {
        return Ok(());
    }
    let Some(owner) = task.owner.as_deref() else {
        return Ok(());
    };
    let registration = agents
        .agents
        .iter()
        .find(|a| a.agent_id == owner)
        .ok_or_else(|| StoreError::OwnerNotRegistered(owner.to_string(), task.work_type))?;
    let roles = normalize_agent_roles(registration.roles.clone())?;
    if roles
        .iter()
        .any(|role| allowed_owner_roles(task.work_type).contains(&role.as_str()))
    {
        Ok(())
    } else {
        Err(StoreError::OwnerRoleMismatch {
            owner: owner.to_string(),
            roles,
            work_type: task.work_type,
        })
    }
}

fn active_claimant<'a>(
    agents: &'a AgentsFile,
    agent: &str,
    session_id: Option<&str>,
    now_ts: &str,
) -> Result<Option<&'a AgentRegistration>> {
    let Some(registration) = agents.agents.iter().find(|a| a.agent_id == agent) else {
        return Ok(None);
    };
    if session_id.is_some_and(|session| session != registration.session_id) {
        return Err(StoreError::AgentSessionMismatch(agent.to_string()));
    }
    if registration_expired(registration, now_ts) || registration.state == AgentState::Draining {
        return Ok(None);
    }
    normalize_agent_roles(registration.roles.clone())?;
    Ok(Some(registration))
}

fn validate_typed_claimant(
    task: &Task,
    agents: &AgentsFile,
    agent: &str,
    session_id: Option<&str>,
    now_ts: &str,
) -> Result<()> {
    if task.work_type == WorkType::General {
        return Ok(());
    }
    let registration = active_claimant(agents, agent, session_id, now_ts)?.ok_or_else(|| {
        match agents.agents.iter().find(|a| a.agent_id == agent) {
            None => StoreError::AgentNotRegistered(agent.to_string()),
            Some(registration) if registration_expired(registration, now_ts) => {
                StoreError::AgentSessionExpired(agent.to_string())
            }
            Some(_) => StoreError::AgentSessionDraining(agent.to_string()),
        }
    })?;
    let roles = registration.roles.clone();
    if roles
        .iter()
        .any(|role| allowed_claimant_roles(task.work_type).contains(&role.as_str()))
    {
        Ok(())
    } else {
        Err(StoreError::ClaimRoleMismatch {
            agent: agent.to_string(),
            roles,
            work_type: task.work_type,
        })
    }
}

fn resolved(tasks: &[Task], id: u64) -> bool {
    tasks
        .iter()
        .any(|other| other.id == id && other.status.resolves_dependency())
}

fn blockers_done(tasks: &[Task], task: &Task) -> bool {
    task.blocked_by.iter().all(|&id| resolved(tasks, id))
}

fn eligible_without_role(
    data: &TasksFile,
    task: &Task,
    agent: &str,
    require_owner: bool,
    now_ts: &str,
) -> bool {
    eligible_except_role_and_dependencies(data, task, agent, require_owner, now_ts)
        && blockers_done(&data.tasks, task)
}

fn eligible_except_role_and_dependencies(
    data: &TasksFile,
    task: &Task,
    agent: &str,
    require_owner: bool,
    now_ts: &str,
) -> bool {
    let claim_free = match &task.claimed_by {
        None => true,
        Some(_) => lease_expired(task, now_ts),
    };
    team::independent(data, task, agent, None)
        && claim_free
        && !team::has_runner_call(data, task.id)
        && (task.status == Status::Pending
            || (task.status == Status::InProgress && task.claimed_by.is_some()))
        && (!require_owner || task.owner.is_none() || task.owner.as_deref() == Some(agent))
}

fn has_eligible_typed_work(
    data: &TasksFile,
    agent: &str,
    require_owner: bool,
    now_ts: &str,
) -> bool {
    data.tasks.iter().any(|task| {
        task.work_type != WorkType::General
            && eligible_without_role(data, task, agent, require_owner, now_ts)
    })
}

/// §3.3 selection shared by `task_next` and `task_wait`. A task is available when its claim
/// is free — never claimed, or the claim's lease has expired (T6/#50: the abandoned-task case,
/// which must be handed out again, #50 AC2) — its status allows work (pending, or in_progress
/// whose lease expired), every `blocked_by` task is completed/deleted, and (with
/// `require_owner`) the owner is null or the calling agent. Typed work additionally requires an
/// active claimant with a compatible registered role; general work has no registry requirement.
/// Order: priority, then id ascending.
fn select_next<'a>(
    data: &'a TasksFile,
    agent: &str,
    claimant: Option<&AgentRegistration>,
    require_owner: bool,
    now_ts: &str,
) -> Option<&'a Task> {
    let mut candidates: Vec<&Task> = data
        .tasks
        .iter()
        .filter(|task| {
            eligible_without_role(data, task, agent, require_owner, now_ts)
                && (task.work_type == WorkType::General
                    || claimant.is_some_and(|registration| {
                        team::independent(data, task, agent, Some(&registration.session_id))
                            && registration.roles.iter().any(|role| {
                                allowed_claimant_roles(task.work_type).contains(&role.as_str())
                            })
                    }))
        })
        .collect();
    candidates.sort_by(|a, b| {
        priority_rank(a.priority)
            .cmp(&priority_rank(b.priority))
            .then(a.id.cmp(&b.id))
    });
    candidates.first().copied()
}

/// §12.2: a completed or deleted task is not claimed — clear all three fields in the same
/// write, so a finished task never keeps a stale claim (and never shows a live lease).
fn clear_claim_if_finished(task: &mut Task) {
    if task.status == Status::Completed || task.status == Status::Deleted {
        if let Some(watch) = &mut task.pr_watch {
            watch.stop();
        }
        task.claimed_by = None;
        task.claimed_at = None;
        task.lease_until = None;
    }
}

/// #85 (уточнение A5): review-операции — только для обычных (unrouted) карточек. Задача, идущая
/// по verified-workflow, сохраняет свою семантику development→testing→acceptance; смешивать две
/// модели на одной карточке нельзя (тот же отказ, что у `task_set_status`).
fn reject_routed_review(task: &Task) -> Result<()> {
    if task.workflow.is_some() {
        return Err(StoreError::Workflow(
            "use task workflow to change a routed task".into(),
        ));
    }
    Ok(())
}

/// #85: the acting reviewer must name itself (it is recorded in `reviewer` and in the reason
/// comment); empty after trim is refused.
fn validate_review_actor(actor: &str) -> Result<&str> {
    let trimmed = actor.trim();
    if trimmed.is_empty() {
        return Err(StoreError::EmptyReviewActor);
    }
    Ok(trimmed)
}

/// #80: spawn the next instance of a recurring task on the transition INTO `completed`.
///
/// Exactly once per cycle: a task with `recurring_from == source.id` already present in the file
/// (any status, deleted included) suppresses a second spawn, so reopen → re-complete never
/// duplicates. The closed cycle keeps its own history (result, comments, attachments, workflow);
/// the fresh instance gets a new id, copies subject/description/owner/priority/work_type/repeat,
/// starts `pending` and unclaimed, and deliberately does NOT copy `blocked_by` — those ids point
/// at the previous cycle and would keep the new instance blocked forever.
fn spawn_next_instance(data: &mut TasksFile, idx: usize, ts: &str) -> Option<u64> {
    let template = data.tasks[idx].clone();
    template.repeat?;
    if data
        .tasks
        .iter()
        .any(|t| t.recurring_from == Some(template.id))
    {
        return None;
    }
    let id = data.next_id;
    let mut next = template.clone();
    next.id = id;
    next.status = Status::Pending;
    next.result = String::new();
    next.attachments = Vec::new();
    next.human_accepted = false;
    next.claimed_by = None;
    next.claimed_at = None;
    next.lease_until = None;
    next.blocked_by = Vec::new();
    // A workflow belongs to one development→testing cycle: the new instance starts unrouted.
    next.workflow = None;
    next.recurring_from = Some(template.id);
    next.pr_watch = None;
    next.created_at = ts.to_string();
    next.updated_at = ts.to_string();
    data.next_id += 1;
    data.push_created(next);
    Some(id)
}

/// One journal line per generation (#80).
fn recurring_journal_entry(repeat: Option<Repeat>, source_id: u64, next_id: u64) -> String {
    match repeat {
        Some(rule) => format!(
            "recurring task #{source_id} completed: next instance #{next_id} created (every {} days, anchor {})",
            rule.interval_days, rule.anchor
        ),
        None => format!("recurring task #{source_id} completed: next instance #{next_id} created"),
    }
}

fn write_json_atomic<T: Serialize>(dir: &Path, name: &str, value: &T) -> Result<()> {
    let mut json = serde_json::to_string_pretty(value).map_err(|e| corrupt(&dir.join(name), e))?;
    json.push('\n');
    write_text_atomic(dir, name, &json)
}

fn write_text_atomic(dir: &Path, name: &str, text: &str) -> Result<()> {
    write_atomic(dir, name, |file| file.write_all(text.as_bytes()))
}

fn write_atomic(
    dir: &Path,
    name: &str,
    write: impl FnOnce(&mut fs::File) -> std::io::Result<()>,
) -> Result<()> {
    let target = dir.join(name);
    if matches!(name, "project.json" | "tasks.json") {
        // A link may have replaced a file while we were waiting for the lock.
        check_project_file(dir, &target)?;
    } else if local_entry(&target)? == LocalEntry::Other {
        return Err(unsafe_project_files());
    }

    // Never truncate an existing path, even a regular file with hard links.
    // Only a successful exclusive create gives this call ownership of the name.
    let tmp = dir.join(format!("{name}.{}.tmp", uuid::Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| io_op("create tmp", &tmp, e))?;
    // fsync before rename: a crash must never leave the renamed file empty
    // or stale (NTFS journals the rename, not the tmp file's data).
    let written = write(&mut file)
        .and_then(|_| file.flush())
        .and_then(|_| file.sync_all())
        .map_err(|e| io_op("write tmp", &tmp, e));
    drop(file);
    let result =
        written.and_then(|_| fs::rename(&tmp, &target).map_err(|e| io_op("rename", &target, e)));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// #98: reject an over-long free-text field with a clear, field-named error.
fn check_text_bytes(field: &str, text: &str, max: usize) -> Result<()> {
    if text.len() > max {
        return Err(StoreError::InvalidQuery(format!(
            "{field} exceeds the {max}-byte limit"
        )));
    }
    Ok(())
}

fn normalize_about(text: &str) -> String {
    let mut normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    if !normalized.is_empty() && !normalized.ends_with('\n') {
        normalized.push('\n');
    }
    normalized
}

fn validate_project_link(link: &str) -> Result<()> {
    let rest = link
        .strip_prefix("http://")
        .or_else(|| link.strip_prefix("https://"));
    let valid_host = rest.is_some_and(|rest| {
        rest.split(['/', '?', '#'])
            .next()
            .is_some_and(|host| !host.is_empty())
    });
    if valid_host && !link.chars().any(|c| c.is_control() || c.is_whitespace()) {
        Ok(())
    } else {
        Err(StoreError::InvalidProjectLink(link.to_string()))
    }
}

#[allow(clippy::too_many_arguments)]
fn new_task(
    id: u64,
    project: &str,
    subject: &str,
    description: &str,
    status: Status,
    work_type: WorkType,
    priority: Priority,
    owner: Option<String>,
    blocked_by: Vec<u64>,
    ts: String,
) -> Task {
    Task {
        id,
        project: project.to_string(),
        subject: subject.to_string(),
        description: description.to_string(),
        result: String::new(),
        attachments: Vec::new(),
        status,
        work_type,
        priority,
        human_accepted: false,
        owner,
        reviewer: None,
        // §12.1: a fresh task is never claimed; the keys are written as null.
        claimed_by: None,
        claimed_at: None,
        workflow: None,
        lease_until: None,
        repeat: None,
        recurring_from: None,
        pr_watch: None,
        blocked_by,
        created_at: ts.clone(),
        updated_at: ts,
    }
}

fn normalize_blocked_by(mut ids: Vec<u64>) -> Vec<u64> {
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// Text extract normalization (#79): UTF-8 without BOM, LF line endings, trailing newline —
/// the same conventions the JSON/Markdown files follow.
fn normalize_attachment_text(text: &str) -> String {
    let mut out = text
        .strip_prefix('\u{feff}')
        .unwrap_or(text)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// Stored attachment name (#79): can never leave `attachments/<task_id>/`, stays portable
/// between OSes and fits the 1..120 char limit. Windows-reserved characters and separators
/// become `_`; a name that is empty, `.` or `..` is refused.
fn sanitize_attachment_name(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return Err(StoreError::AttachmentNameInvalid(raw.to_string()));
    }
    let mut cleaned: String = trimmed
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    cleaned = cleaned
        .trim_matches(|c: char| c == ' ' || c == '.')
        .to_string();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return Err(StoreError::AttachmentNameInvalid(raw.to_string()));
    }
    if cleaned.chars().count() > 120 {
        let ext = Path::new(&cleaned)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{e}"))
            .unwrap_or_default();
        let keep = 120usize.saturating_sub(ext.chars().count());
        let stem: String = cleaned.chars().take(keep).collect();
        cleaned = format!("{stem}{ext}");
    }
    Ok(cleaned)
}

/// `menu.jpg` → `menu-2.jpg` when that name is taken: an attach never overwrites a stored file.
fn unique_attachment_name(dir: &Path, name: &str) -> String {
    if !dir.join(name).exists() {
        return name.to_string();
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem.to_string(), format!(".{ext}")),
        _ => (name.to_string(), String::new()),
    };
    for n in 2..1000 {
        let candidate = format!("{stem}-{n}{ext}");
        if !dir.join(&candidate).exists() {
            return candidate;
        }
    }
    let stamp: String = now().chars().filter(char::is_ascii_digit).collect();
    format!("{stem}-{stamp}{ext}")
}

/// Match an attachment by its stored relative path or by the bare file name (#79). Path
/// segments `.`/`..` never match, so a traversal-looking name is simply "not found".
fn find_attachment<'a>(task: &'a Task, name: &str) -> Option<&'a Attachment> {
    let normalized = name.trim().replace('\\', "/");
    if normalized.is_empty()
        || normalized
            .split('/')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return None;
    }
    let bare = normalized.rsplit('/').next().unwrap_or(&normalized);
    task.attachments
        .iter()
        .find(|a| a.file == normalized || a.file.rsplit('/').next().is_some_and(|f| f == bare))
}

/// Why one imported line was skipped (§8: duplicate subject).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportSkipTarget {
    /// The subject already exists in the project (non-deleted task) → that task's id.
    ExistingTask(u64),
    /// The subject already occurred earlier in the SAME file (§8.1 п.4): line of the first
    /// occurrence, plus its id when that occurrence was created by this very import.
    EarlierLine { line: usize, id: Option<u64> },
}

/// One skipped import line, reported as `skipped: line N → …` (§8.1 п.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportSkip {
    pub line: usize,
    pub subject: String,
    pub target: ImportSkipTarget,
}

/// Outcome of one `task import` call: created views (ascending ids) + skips.
/// Dry-run is not flagged here: the output contract is identical either way (P5).
#[derive(Debug, Clone)]
pub struct ImportReport {
    pub created: Vec<TaskView>,
    pub skipped: Vec<ImportSkip>,
}

impl ImportReport {
    pub fn first_id(&self) -> Option<u64> {
        self.created.first().map(|v| v.task.id)
    }

    pub fn last_id(&self) -> Option<u64> {
        self.created.last().map(|v| v.task.id)
    }
}

#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
    docs: Option<(String, PathBuf)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LocalEntry {
    Missing,
    Directory,
    File,
    Other,
}

impl LocalEntry {
    fn file_or_missing(self) -> bool {
        matches!(self, Self::File | Self::Missing)
    }
}

// Inspect the project directory before any of its children. The data root is
// chosen explicitly, but entries below it must not redirect automatic reads.
fn local_entry(path: &Path) -> std::io::Result<LocalEntry> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(LocalEntry::Missing),
        Err(e) => return Err(e),
    };
    #[cfg(windows)]
    {
        // Windows junctions and other reparse points can redirect a directory
        // even when a filesystem reports its type as an ordinary directory.
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Ok(LocalEntry::Other);
        }
    }
    Ok(if meta.is_dir() {
        LocalEntry::Directory
    } else if meta.is_file() {
        LocalEntry::File
    } else {
        LocalEntry::Other
    })
}

fn unsafe_project_files() -> StoreError {
    StoreError::WorkspaceConflict("Select a local project with regular data files.".into())
}

fn check_project_file(dir: &Path, path: &Path) -> Result<()> {
    if local_entry(dir)? != LocalEntry::Directory || !local_entry(path)?.file_or_missing() {
        return Err(unsafe_project_files());
    }
    Ok(())
}

struct ProjectFiles<'a> {
    dir: &'a Path,
    name: &'a str,
    regular_meta: bool,
    tasks: LocalEntry,
}

impl<'a> ProjectFiles<'a> {
    fn inspect(dir: &'a Path) -> Option<Self> {
        let name = dir.file_name()?.to_str()?;
        validate_project_name(name).ok()?;
        if local_entry(dir).ok()? != LocalEntry::Directory {
            return None;
        }
        let marker = local_entry(&dir.join("project.json")).ok()?;
        if matches!(marker, LocalEntry::Missing | LocalEntry::Directory) {
            return None;
        }
        Some(Self {
            dir,
            name,
            regular_meta: marker == LocalEntry::File,
            tasks: local_entry(&dir.join("tasks.json")).unwrap_or(LocalEntry::Other),
        })
    }

    // Older projects with metadata alone still belong in project_list.
    fn safe(&self) -> bool {
        self.regular_meta && self.tasks.file_or_missing()
    }

    fn metadata(&self) -> Result<Option<ProjectMeta>> {
        if !self.regular_meta {
            return Ok(None);
        }
        let path = self.dir.join("project.json");
        let text = fs::read_to_string(&path)?;
        let meta: ProjectMeta = serde_json::from_str(&text).map_err(|e| corrupt(&path, e))?;
        // Callers of project_list open this name later. A stale name must not
        // send them to a different project than the directory we inspected.
        Ok((meta.name == self.name).then_some(meta))
    }
}

impl Store {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            docs: None,
        }
    }

    fn project_dir(&self, project: &str) -> Result<PathBuf> {
        validate_project_name(project)?;
        let dir = self.root.join(project);
        let Some(files) = ProjectFiles::inspect(&dir) else {
            return Err(StoreError::ProjectNotFound {
                name: project.to_string(),
                data_dir: self.data_dir_display(),
            });
        };
        if !files.safe() {
            return Err(unsafe_project_files());
        }
        Ok(dir)
    }

    /// Absolute display path of the data root, used in `ProjectNotFound` (DEF-4/#60): the
    /// error must name the directory that was really searched, not just «project not found».
    fn data_dir_display(&self) -> String {
        let abs = std::path::absolute(&self.root).unwrap_or_else(|_| self.root.clone());
        abs.display().to_string()
    }

    pub fn project_list(&self) -> Result<Vec<ProjectMeta>> {
        let mut out = Vec::new();
        if !self.root.exists() {
            return Ok(out);
        }
        for entry in fs::read_dir(&self.root)? {
            let path = entry?.path();
            if let Some(files) = ProjectFiles::inspect(&path)
                && files.safe()
                && let Some(meta) = files.metadata()?
            {
                out.push(meta);
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    pub fn project_create(&self, name: &str) -> Result<ProjectMeta> {
        self.create_project_with_policy(name, false, false)
    }

    fn create_project_locked(&self, name: &str) -> Result<ProjectMeta> {
        let dir = self.root.join(name);
        // Atomic: no exists-check; the loser of a race gets AlreadyExists.
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(StoreError::ProjectExists(name.to_string()));
            }
            Err(e) => return Err(StoreError::Io(e)),
        }
        let _lock = acquire_lock(&dir)?;
        let initial = TasksFile {
            project: name.to_string(),
            next_id: 1,
            tasks: Vec::new(),
            work: Default::default(),
            schema_version: TASKS_SCHEMA_VERSION,
        };
        write_json_atomic(&dir, "tasks.json", &initial)?;
        let meta = ProjectMeta {
            name: name.to_string(),
            created_at: now(),
        };
        // project.json is written last: dirs without it are not projects.
        write_json_atomic(&dir, "project.json", &meta)?;
        Ok(meta)
    }

    pub fn project_get(&self, project: &str) -> Result<ProjectPage> {
        let dir = self.project_dir(project)?;
        let meta_path = dir.join("project.json");
        let text = fs::read_to_string(&meta_path).map_err(|e| io_op("read", &meta_path, e))?;
        let meta: ProjectFile = serde_json::from_str(&text).map_err(|e| corrupt(&meta_path, e))?;
        let about_path = dir.join("ABOUT.md");
        let about = match fs::read_to_string(&about_path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(io_op("read", &about_path, e)),
        };
        Ok(ProjectPage {
            name: meta.name,
            created_at: meta.created_at,
            description: meta.description,
            links: meta.links,
            about,
            updated_at: meta.updated_at,
            author: meta.author,
        })
    }

    pub fn project_update(
        &self,
        project: &str,
        author: &str,
        description: Option<&str>,
        links: Option<Vec<String>>,
        about: Option<&str>,
    ) -> Result<ProjectPage> {
        let author = author.trim();
        if author.is_empty() {
            return Err(StoreError::EmptyProjectAuthor);
        }
        if let Some(links) = &links {
            for link in links {
                validate_project_link(link)?;
            }
        }
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let current = self.project_get(project)?;
        let description = description.unwrap_or(&current.description).to_string();
        let links = links.unwrap_or_else(|| current.links.clone());
        let about = about
            .map(normalize_about)
            .unwrap_or_else(|| current.about.clone());
        if description == current.description && links == current.links && about == current.about {
            return Ok(current);
        }
        let meta = ProjectFile {
            name: current.name.clone(),
            created_at: current.created_at.clone(),
            description,
            links,
            updated_at: Some(now()),
            author: Some(author.to_string()),
        };
        write_json_atomic(&dir, "project.json", &meta)?;
        if about != current.about {
            write_text_atomic(&dir, "ABOUT.md", &about)?;
        }
        self.project_get(project)
    }

    fn load_agents(&self, dir: &Path, project: &str) -> Result<AgentsFile> {
        let path = dir.join("agents.json");
        if !path.exists() {
            return Ok(AgentsFile {
                project: project.to_string(),
                agents: Vec::new(),
                inbox_cursors: Default::default(),
            });
        }
        let text = fs::read_to_string(&path).map_err(|e| io_op("read", &path, e))?;
        let mut data: AgentsFile = serde_json::from_str(&text).map_err(|e| corrupt(&path, e))?;
        data.project = project.to_string();
        data.agents.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));
        Ok(data)
    }

    fn agent_session_index(data: &AgentsFile, agent_id: &str, session_id: &str) -> Result<usize> {
        let idx = data
            .agents
            .iter()
            .position(|a| a.agent_id == agent_id)
            .ok_or_else(|| StoreError::AgentNotRegistered(agent_id.to_string()))?;
        if data.agents[idx].session_id != session_id {
            return Err(StoreError::AgentSessionMismatch(agent_id.to_string()));
        }
        Ok(idx)
    }

    /// #70 stage 1: create or idempotently refresh one per-project registration.
    /// A different live session conflicts; an expired record is replaced by a new UUID session.
    pub fn agent_register(
        &self,
        project: &str,
        agent_id: &str,
        session_id: Option<&str>,
        roles: Vec<String>,
        capabilities: Vec<String>,
        lease_ttl: Option<u64>,
    ) -> Result<AgentRegistration> {
        validate_agent(agent_id)?;
        if let Some(session_id) = session_id {
            validate_session_id(session_id)?;
        }
        let roles = normalize_agent_roles(roles)?;
        let capabilities = normalize_capabilities(capabilities)?;
        let ttl = validate_registration_ttl(lease_ttl)?;
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_agents(&dir, project)?;
        let ts = now();
        let existing = data.agents.iter().position(|a| a.agent_id == agent_id);
        if let Some(idx) = existing {
            let current = &data.agents[idx];
            if !registration_expired(current, &ts) {
                if Some(current.session_id.as_str()) != session_id {
                    return Err(StoreError::AgentSessionConflict(agent_id.to_string()));
                }
                let mut updated = current.clone();
                updated.roles = roles;
                updated.capabilities = capabilities;
                updated.last_seen_at = ts.clone();
                updated.registration_expires_at =
                    lease_until_from(&ts, ttl).expect("current UTC timestamp must serialize");
                data.agents[idx] = updated.clone();
                write_json_atomic(&dir, "agents.json", &data)?;
                return Ok(updated);
            }
        }
        let registration = AgentRegistration {
            agent_id: agent_id.to_string(),
            registration_id: Some(uuid::Uuid::new_v4().to_string()),
            plan_wait: None,
            session_id: session_id
                .filter(|_| existing.is_none())
                .map(str::to_string)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            roles,
            capabilities,
            state: AgentState::Active,
            registered_at: ts.clone(),
            last_seen_at: ts.clone(),
            registration_expires_at: lease_until_from(&ts, ttl)
                .expect("current UTC timestamp must serialize"),
        };
        match existing {
            Some(idx) => data.agents[idx] = registration.clone(),
            None => data.agents.push(registration.clone()),
        }
        data.agents.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));
        write_json_atomic(&dir, "agents.json", &data)?;
        Ok(registration)
    }

    /// Renew only the matching live session. Draining remains draining; capabilities may change.
    pub fn agent_heartbeat(
        &self,
        project: &str,
        agent_id: &str,
        session_id: &str,
        capabilities: Option<Vec<String>>,
        lease_ttl: Option<u64>,
    ) -> Result<AgentRegistration> {
        self.heartbeat(project, agent_id, session_id, capabilities, lease_ttl, None)
    }

    pub(crate) fn runner_heartbeat(
        &self,
        project: &str,
        worker: &AgentRegistration,
        waiting: Option<&team::plan::PlanWait>,
    ) -> Result<AgentRegistration> {
        self.heartbeat(
            project,
            &worker.agent_id,
            &worker.session_id,
            None,
            None,
            Some((worker, waiting)),
        )
    }

    fn heartbeat(
        &self,
        project: &str,
        agent_id: &str,
        session_id: &str,
        capabilities: Option<Vec<String>>,
        lease_ttl: Option<u64>,
        runner: Option<(&AgentRegistration, Option<&team::plan::PlanWait>)>,
    ) -> Result<AgentRegistration> {
        validate_agent(agent_id)?;
        validate_session_id(session_id)?;
        let capabilities = capabilities.map(normalize_capabilities).transpose()?;
        if let Some(ttl) = lease_ttl {
            validate_registration_ttl(Some(ttl))?;
        }
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_agents(&dir, project)?;
        let idx = Self::agent_session_index(&data, agent_id, session_id)?;
        let original = data.agents[idx].clone();
        let ts = now();
        if registration_expired(&original, &ts) {
            return Err(StoreError::AgentSessionExpired(agent_id.to_string()));
        }
        let ttl = match lease_ttl {
            Some(ttl) => ttl,
            None => current_registration_ttl(&original),
        };
        let mut updated = original;
        if let Some((worker, waiting)) = runner {
            updated.check_instance(worker)?;
            // Repair a hint dropped by a legacy writer using this normal
            // heartbeat. Never restore a notice to a draining registration.
            if updated.state == AgentState::Active {
                updated.plan_wait = waiting.cloned();
            }
        }
        if let Some(capabilities) = capabilities {
            updated.capabilities = capabilities;
        }
        updated.last_seen_at = ts.clone();
        updated.registration_expires_at =
            lease_until_from(&ts, ttl).expect("current UTC timestamp must serialize");
        data.agents[idx] = updated.clone();
        write_json_atomic(&dir, "agents.json", &data)?;
        Ok(updated)
    }

    /// Mark the matching live session draining. Repeating drain is a byte-for-byte no-op.
    pub fn agent_drain(
        &self,
        project: &str,
        agent_id: &str,
        session_id: &str,
    ) -> Result<AgentRegistration> {
        validate_agent(agent_id)?;
        validate_session_id(session_id)?;
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_agents(&dir, project)?;
        let idx = Self::agent_session_index(&data, agent_id, session_id)?;
        let original = data.agents[idx].clone();
        if registration_expired(&original, &now()) {
            return Err(StoreError::AgentSessionExpired(agent_id.to_string()));
        }
        if original.state == AgentState::Draining {
            return Ok(original);
        }
        let mut updated = original;
        updated.state = AgentState::Draining;
        updated.plan_wait = None;
        data.agents[idx] = updated.clone();
        write_json_atomic(&dir, "agents.json", &data)?;
        Ok(updated)
    }

    /// Remove only the matching session. Task claims and tasks.json are deliberately untouched.
    pub fn agent_deregister(
        &self,
        project: &str,
        agent_id: &str,
        session_id: &str,
    ) -> Result<AgentRegistration> {
        self.remove_registration(project, agent_id, session_id, None)
    }

    pub(crate) fn unregister_runner(
        &self,
        project: &str,
        worker: &AgentRegistration,
    ) -> Result<AgentRegistration> {
        self.remove_registration(project, &worker.agent_id, &worker.session_id, Some(worker))
    }

    fn remove_registration(
        &self,
        project: &str,
        agent_id: &str,
        session_id: &str,
        worker: Option<&AgentRegistration>,
    ) -> Result<AgentRegistration> {
        validate_agent(agent_id)?;
        validate_session_id(session_id)?;
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_agents(&dir, project)?;
        let idx = Self::agent_session_index(&data, agent_id, session_id)?;
        if let Some(expected) = worker {
            data.agents[idx].check_instance(expected)?;
        }
        let removed = data.agents.remove(idx);
        write_json_atomic(&dir, "agents.json", &data)?;
        Ok(removed)
    }

    /// Expired records remain visible for diagnostics; expiry is derived, never a registry write.
    pub fn agent_list(&self, project: &str) -> Result<Vec<AgentRegistration>> {
        let dir = self.project_dir(project)?;
        let mut agents = self.load_agents(&dir, project)?.agents;
        let ts = now();
        for reg in &mut agents {
            if registration_expired(reg, &ts) {
                reg.plan_wait = None;
            }
        }
        Ok(agents)
    }

    fn load_tasks(&self, dir: &Path, project: &str) -> Result<TasksFile> {
        let path = dir.join("tasks.json");
        check_project_file(dir, &path)?;
        let text = fs::read_to_string(&path).map_err(|e| io_op("read", &path, e))?;
        let mut data: TasksFile = serde_json::from_str(&text).map_err(|e| corrupt(&path, e))?;
        // #105: never open (and later overwrite) a file from a newer schema.
        if data.schema_version > TASKS_SCHEMA_VERSION {
            return Err(StoreError::SchemaTooNew(
                data.schema_version,
                TASKS_SCHEMA_VERSION,
            ));
        }
        // The directory name is the truth; the stored `project` is advisory.
        data.project = project.to_string();
        for t in &mut data.tasks {
            t.project = project.to_string();
        }
        data.tasks.sort_by_key(|t| t.id);
        Ok(data)
    }

    fn validate_task_owner(&self, dir: &Path, project: &str, task: &Task) -> Result<()> {
        if task.work_type == WorkType::General || task.owner.is_none() {
            return Ok(());
        }
        let agents = self.load_agents(dir, project)?;
        validate_typed_owner(task, &agents)
    }

    fn claimant_for_selection(
        &self,
        dir: &Path,
        project: &str,
        agent: &str,
        session_id: Option<&str>,
        now_ts: &str,
        typed_work: bool,
    ) -> Result<Option<AgentRegistration>> {
        if !typed_work {
            return Ok(None);
        }
        let agents = match self.load_agents(dir, project) {
            Ok(agents) => agents,
            Err(StoreError::Corrupt(_)) => return Ok(None),
            Err(e) => return Err(e),
        };
        Ok(active_claimant(&agents, agent, session_id, now_ts)?.cloned())
    }

    fn validate_assignment_change(original: &Task, updated: &Task, now_ts: &str) -> Result<()> {
        let assignment_changed =
            original.owner != updated.owner || original.work_type != updated.work_type;
        let typed =
            original.work_type != WorkType::General || updated.work_type != WorkType::General;
        if typed
            && assignment_changed
            && original.claimed_by.is_some()
            && !lease_expired(original, now_ts)
        {
            return Err(StoreError::ClaimedTaskAssignmentLocked(original.id));
        }
        Ok(())
    }

    fn validate_blocked_by(
        &self,
        data: &TasksFile,
        ids: &[u64],
        self_id: Option<u64>,
        project: &str,
    ) -> Result<()> {
        for &id in ids {
            if self_id == Some(id) {
                return Err(StoreError::SelfBlock(id));
            }
            match data.tasks.iter().find(|t| t.id == id) {
                None => return Err(StoreError::BlockedByNotFound(id, project.to_string())),
                Some(t) if t.status == Status::Deleted => {
                    return Err(StoreError::BlockedByDeleted(id));
                }
                Some(_) => {}
            }
        }
        Ok(())
    }

    fn view(&self, data: &TasksFile, task: &Task) -> TaskView {
        let blocks = data
            .tasks
            .iter()
            .filter(|t| t.blocked_by.contains(&task.id))
            .map(|t| t.id)
            .collect();
        self.view_with_blocks(data, task, blocks)
    }

    fn batch_views<'a>(
        &self,
        data: &TasksFile,
        selected: impl Iterator<Item = &'a Task>,
    ) -> Vec<TaskView> {
        // Every row contributes to blocks, even when filtered out of the list.
        // Store row indices so duplicate edges within one legacy row count
        // once, but distinct rows with the same id still count separately.
        let mut dependents = std::collections::HashMap::<u64, Vec<usize>>::new();
        for (index, task) in data.tasks.iter().enumerate() {
            for &blocker in &task.blocked_by {
                let rows = dependents.entry(blocker).or_default();
                if rows.last() != Some(&index) {
                    rows.push(index);
                }
            }
        }
        selected
            .map(|task| {
                let blocks = dependents
                    .get(&task.id)
                    .into_iter()
                    .flatten()
                    .map(|&index| data.tasks[index].id)
                    .collect();
                self.view_with_blocks(data, task, blocks)
            })
            .collect()
    }

    fn view_with_blocks(&self, data: &TasksFile, task: &Task, mut blocks: Vec<u64>) -> TaskView {
        blocks.sort_unstable();
        let attachments = task
            .attachments
            .iter()
            .map(|a| self.attachment_view(task, a, false))
            .collect();
        TaskView {
            task: task.clone(),
            jira: data.work.jira.get(&task.id).cloned(),
            parent: data.work.parents.get(&task.id).copied(),
            blocks,
            attachments,
        }
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn task_create(
        &self,
        project: &str,
        subject: &str,
        description: &str,
        status: Option<&str>,
        priority: Option<&str>,
        owner: Option<String>,
        blocked_by: Option<Vec<u64>>,
    ) -> Result<TaskView> {
        self.task_create_with_work_type(
            project,
            subject,
            description,
            status,
            priority,
            owner,
            blocked_by,
            None,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn task_create_with_work_type(
        &self,
        project: &str,
        subject: &str,
        description: &str,
        status: Option<&str>,
        priority: Option<&str>,
        owner: Option<String>,
        blocked_by: Option<Vec<u64>>,
        work_type: Option<&str>,
    ) -> Result<TaskView> {
        self.task_create_with_parent(
            project,
            subject,
            description,
            status,
            priority,
            owner,
            blocked_by,
            work_type,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn task_create_with_parent(
        &self,
        project: &str,
        subject: &str,
        description: &str,
        status: Option<&str>,
        priority: Option<&str>,
        owner: Option<String>,
        blocked_by: Option<Vec<u64>>,
        work_type: Option<&str>,
        parent: Option<u64>,
    ) -> Result<TaskView> {
        if subject.trim().is_empty() {
            return Err(StoreError::EmptySubject);
        }
        // #114: subject persists in tasks.json; comment-sized cap as #98.
        check_text_bytes("subject", subject, MAX_COMMENT_BYTES)?;
        check_text_bytes("description", description, MAX_TASK_TEXT_BYTES)?;
        let status = match status {
            None => Status::Pending,
            Some(s) => Status::parse(s)?,
        };
        if status == Status::Deleted {
            return Err(StoreError::DeletedOnCreate);
        }
        let priority = match priority {
            None => Priority::default(),
            Some(p) => Priority::parse(p)?,
        };
        let work_type = match work_type {
            None => WorkType::default(),
            Some(w) => WorkType::parse(w)?,
        };
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let blocked_by = normalize_blocked_by(blocked_by.unwrap_or_default());
        self.validate_blocked_by(&data, &blocked_by, None, project)?;
        let ts = now();
        let task = new_task(
            data.next_id,
            project,
            subject,
            description,
            status,
            work_type,
            priority,
            owner,
            blocked_by,
            ts,
        );
        self.validate_task_owner(&dir, project, &task)?;
        data.next_id += 1;
        data.push_created(task.clone());
        if let Some(parent) = parent {
            project_work::set_parent(&mut data, task.id, Some(parent))?;
        }
        project_work::save(&dir, &mut data)?;
        Ok(self.view(&data, &task))
    }

    /// Import parsed checklist items as tasks (§8, §8.1).
    ///
    /// Parsing and syntax validation happen in `crate::import` BEFORE this call (§8.1 п.2:
    /// «разбор/синтаксис — до захвата»), so a bad file never reaches the storage. Here:
    /// flags are validated, the project must already exist (§8.1 п.5), then ONE lock, ONE
    /// read of tasks.json, consecutive ids, ONE atomic write, and ONE journal entry.
    /// `dry_run` runs the whole path without writing anything (§8.1: P5, P13).
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn task_import(
        &self,
        project: &str,
        items: &[ImportItem],
        status: Option<&str>,
        owner: Option<String>,
        author: Option<&str>,
        skip_duplicates: bool,
        dry_run: bool,
    ) -> Result<ImportReport> {
        self.task_import_with_work_type(
            project,
            items,
            status,
            owner,
            author,
            skip_duplicates,
            dry_run,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn task_import_with_work_type(
        &self,
        project: &str,
        items: &[ImportItem],
        status: Option<&str>,
        owner: Option<String>,
        author: Option<&str>,
        skip_duplicates: bool,
        dry_run: bool,
        work_type: Option<&str>,
    ) -> Result<ImportReport> {
        // Import seeds the backlog by default (§8 decision в); a per-task metadata comment
        // (§8.2 as-built, #57) overrides the flags for that task only.
        let default_status = match status {
            None => Status::Backlog,
            Some(s) => Status::parse(s)?,
        };
        if default_status == Status::Deleted {
            return Err(StoreError::DeletedOnCreate);
        }
        let default_work_type = match work_type {
            None => WorkType::default(),
            Some(w) => WorkType::parse(w)?,
        };
        // Per-task statuses come from the export metadata: same rejection, before the lock.
        for item in items {
            if item.meta.status == Some(Status::Deleted) {
                return Err(StoreError::DeletedOnCreate);
            }
        }
        let dir = self.project_dir(project)?;

        let report = {
            let _lock = acquire_lock(&dir)?;
            let mut data = self.load_tasks(&dir, project)?;
            let mut agents_snapshot = None;
            let ts = now();
            let mut report = ImportReport {
                created: Vec::new(),
                skipped: Vec::new(),
            };
            // Subjects already seen in THIS file: (subject, first line, id assigned there).
            let mut in_file: Vec<(String, usize, Option<u64>)> = Vec::new();
            for item in items {
                if skip_duplicates {
                    // In-file duplicates are reported against the line of their FIRST
                    // occurrence (§8.1 п.4) — check them before the project-wide subjects,
                    // because tasks created by this very import are already in `data`.
                    if let Some((_, line, id)) = in_file.iter().find(|(s, _, _)| *s == item.subject)
                    {
                        report.skipped.push(ImportSkip {
                            line: item.line,
                            subject: item.subject.clone(),
                            target: ImportSkipTarget::EarlierLine {
                                line: *line,
                                id: *id,
                            },
                        });
                        continue;
                    }
                    if let Some(existing) = data
                        .tasks
                        .iter()
                        .find(|t| t.status != Status::Deleted && t.subject == item.subject)
                    {
                        report.skipped.push(ImportSkip {
                            line: item.line,
                            subject: item.subject.clone(),
                            target: ImportSkipTarget::ExistingTask(existing.id),
                        });
                        continue;
                    }
                }
                let status = item.meta.status.unwrap_or(default_status);
                let work_type = item.meta.work_type.unwrap_or(default_work_type);
                let priority = item.meta.priority.unwrap_or_default();
                let owner = match &item.meta.owner {
                    Some(o) => o.clone(),
                    None => owner.clone(),
                };
                let task = Task {
                    id: data.next_id,
                    project: project.to_string(),
                    subject: item.subject.clone(),
                    description: item.description.clone(),
                    result: String::new(),
                    attachments: Vec::new(),
                    status,
                    work_type,
                    priority,
                    human_accepted: false,
                    owner,
                    reviewer: None,
                    // §12.1: imported tasks are never claimed; keys are written as null.
                    claimed_by: None,
                    claimed_at: None,
                    workflow: None,
                    lease_until: None,
                    repeat: None,
                    recurring_from: None,
                    pr_watch: None,
                    blocked_by: Vec::new(),
                    created_at: ts.clone(),
                    updated_at: ts.clone(),
                };
                if task.work_type != WorkType::General && task.owner.is_some() {
                    if agents_snapshot.is_none() {
                        agents_snapshot = Some(self.load_agents(&dir, project)?);
                    }
                    validate_typed_owner(
                        &task,
                        agents_snapshot.as_ref().expect("registry snapshot loaded"),
                    )?;
                }
                data.next_id += 1;
                data.push_created(task.clone());
                in_file.push((item.subject.clone(), item.line, Some(task.id)));
                report.created.push(self.view(&data, &task));
            }
            if !dry_run && !report.created.is_empty() {
                project_work::save(&dir, &mut data)?;
            }
            report
        }; // lock dropped here: journal_append re-acquires it (the lock is not re-entrant)

        if !dry_run {
            let created = report.created.len();
            let range = match (report.first_id(), report.last_id()) {
                (Some(a), Some(b)) if created > 0 => format!(" (#{a}–#{b})"),
                _ => String::new(),
            };
            let text = format!(
                "import: created {created} task(s){range}, skipped {}",
                report.skipped.len()
            );
            self.journal_append(project, &text, author)?;
        }
        Ok(report)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn task_update(
        &self,
        project: &str,
        id: u64,
        subject: Option<&str>,
        description: Option<&str>,
        result: Option<&str>,
        status: Option<&str>,
        priority: Option<&str>,
        owner: Option<Option<String>>,
        blocked_by: Option<Vec<u64>>,
    ) -> Result<TaskView> {
        self.task_update_with_work_type(
            project,
            id,
            subject,
            description,
            result,
            status,
            priority,
            owner,
            blocked_by,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn task_update_with_work_type(
        &self,
        project: &str,
        id: u64,
        subject: Option<&str>,
        description: Option<&str>,
        result: Option<&str>,
        status: Option<&str>,
        priority: Option<&str>,
        owner: Option<Option<String>>,
        blocked_by: Option<Vec<u64>>,
        work_type: Option<&str>,
    ) -> Result<TaskView> {
        self.apply_task_update(
            project,
            id,
            subject,
            description,
            result,
            status,
            priority,
            owner,
            blocked_by,
            work_type,
            None,
        )
    }

    /// #85: the same update with the `reviewer` field (semantics of `owner`: absent field =
    /// unchanged, `Some(None)` = clear, `Some(Some(v))` = set). Kept as a separate entry point so
    /// every existing caller of `task_update` keeps its signature.
    #[allow(clippy::too_many_arguments)]
    pub fn task_update_with_reviewer(
        &self,
        project: &str,
        id: u64,
        subject: Option<&str>,
        description: Option<&str>,
        result: Option<&str>,
        status: Option<&str>,
        priority: Option<&str>,
        owner: Option<Option<String>>,
        blocked_by: Option<Vec<u64>>,
        work_type: Option<&str>,
        reviewer: Option<Option<String>>,
    ) -> Result<TaskView> {
        self.apply_task_update(
            project,
            id,
            subject,
            description,
            result,
            status,
            priority,
            owner,
            blocked_by,
            work_type,
            reviewer,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_task_update(
        &self,
        project: &str,
        id: u64,
        subject: Option<&str>,
        description: Option<&str>,
        result: Option<&str>,
        status: Option<&str>,
        priority: Option<&str>,
        owner: Option<Option<String>>,
        blocked_by: Option<Vec<u64>>,
        work_type: Option<&str>,
        reviewer: Option<Option<String>>,
    ) -> Result<TaskView> {
        if let Some(s) = subject
            && s.trim().is_empty()
        {
            return Err(StoreError::EmptySubject);
        }
        if let Some(s) = subject {
            // #114: same subject cap as task_create.
            check_text_bytes("subject", s, MAX_COMMENT_BYTES)?;
        }
        if let Some(d) = description {
            check_text_bytes("description", d, MAX_TASK_TEXT_BYTES)?;
        }
        if let Some(r) = result {
            check_text_bytes("result", r, MAX_TASK_TEXT_BYTES)?;
        }
        let new_status = match status {
            None => None,
            Some(s) => Some(Status::parse(s)?),
        };
        let new_priority = match priority {
            None => None,
            Some(p) => Some(Priority::parse(p)?),
        };
        let new_work_type = match work_type {
            None => None,
            Some(w) => Some(WorkType::parse(w)?),
        };
        let dir = self.project_dir(project)?;
        let lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let idx = data
            .tasks
            .iter()
            .position(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.to_string()))?;
        let new_blocked_by = blocked_by.map(normalize_blocked_by);
        if let Some(ids) = &new_blocked_by {
            self.validate_blocked_by(&data, ids, Some(id), project)?;
        }
        let original = data.tasks[idx].clone();
        let mut updated = original.clone();
        if let Some(s) = subject {
            updated.subject = s.to_string();
        }
        if let Some(d) = description {
            updated.description = d.to_string();
        }
        if let Some(r) = result {
            updated.result = r.to_string();
        }
        if let Some(s) = new_status {
            updated.status = s;
        }
        if let Some(w) = new_work_type {
            updated.work_type = w;
        }
        if let Some(p) = new_priority {
            updated.priority = p;
        }
        if let Some(o) = owner {
            updated.owner = o;
        }
        // #85: reviewer follows the same rules as owner — absent = unchanged.
        if let Some(r) = reviewer {
            updated.reviewer = r;
        }
        if let Some(ids) = new_blocked_by {
            updated.blocked_by = ids;
        }
        if original.status != updated.status
            || original.result != updated.result
            || original.owner != updated.owner
            || original.work_type != updated.work_type
            || original.blocked_by != updated.blocked_by
        {
            team::guard(&data, id)?;
        }
        if original.workflow.is_some()
            && ((original.status != updated.status && updated.status != Status::Deleted)
                || original.work_type != updated.work_type
                || original.result != updated.result
                || original.owner != updated.owner)
        {
            return Err(StoreError::Workflow(
                "use task workflow to change a routed task".into(),
            ));
        }
        if updated.status == Status::Deleted
            && let Some(flow) = &mut updated.workflow
        {
            flow.close(workflow::Outcome::Deleted, &now());
        }
        Self::validate_assignment_change(&original, &updated, &now())?;
        self.validate_task_owner(&dir, project, &updated)?;
        // §11: leaving completed revokes the human confirmation automatically
        // (a no-op update never reaches here with a status change).
        if original.status == Status::Completed && updated.status != Status::Completed {
            updated.human_accepted = false;
        }
        // §12.2: task_update never SETS claimed_*, but a move to completed/deleted clears them.
        clear_claim_if_finished(&mut updated);
        let task_changed = updated != original;
        // Deleting a task removes its id from every blocked_by in the same write.
        let mut cleanup_changed = false;
        if updated.status == Status::Deleted && original.status != Status::Deleted {
            for t in &mut data.tasks {
                let before = t.blocked_by.len();
                t.blocked_by.retain(|&b| b != id);
                cleanup_changed |= t.blocked_by.len() != before;
            }
        }
        if !task_changed && !cleanup_changed {
            // No-op: return the task without writing, updated_at untouched.
            return Ok(self.view(&data, &original));
        }
        let ts = now();
        if task_changed {
            updated.updated_at = ts.clone();
        }
        data.tasks[idx] = updated.clone();
        // #80: closing a recurring cycle spawns the next instance in the SAME write.
        let spawned = if task_changed
            && original.status != Status::Completed
            && updated.status == Status::Completed
        {
            spawn_next_instance(&mut data, idx, &ts)
        } else {
            None
        };
        project_work::save(&dir, &mut data)?;
        let view = self.view(&data, &updated);
        if let Some(next_id) = spawned {
            // Journal takes its own lock — release ours first.
            drop(lock);
            self.journal_append(
                project,
                &recurring_journal_entry(updated.repeat, id, next_id),
                None,
            )?;
        }
        Ok(view)
    }

    /// §13/#35: manual status change via UI (slice A). Goes through the same
    /// path as task_update to preserve auto-reset of human_accepted on leaving
    /// completed. Payload: status (required, not 'deleted', not current),
    /// owner (optional, required when transitioning to in_progress).
    /// claimed_* fields are NOT set by this route (claim lives in `task_claim`, v0.5 #46);
    /// a move to completed/deleted clears them (§12.2).
    pub fn task_set_status(
        &self,
        project: &str,
        id: u64,
        new_status: &str,
        owner: Option<String>,
    ) -> Result<TaskView> {
        let parsed_status = Status::parse(new_status)?;
        if parsed_status == Status::Deleted {
            return Err(StoreError::StatusDeletedForbidden);
        }
        self.change_board_status(project, id, |_, task| {
            task.status = parsed_status;
            if owner.is_some() {
                task.owner = owner;
            }
            Ok(())
        })
    }

    /// Two concurrent transfers must never both acknowledge different owners.
    pub fn transfer_backlog_task(&self, project: &str, id: u64, owner: &str) -> Result<TaskView> {
        self.change_board_status(project, id, |_, task| {
            if task.status != Status::Backlog {
                return Err(StoreError::Workflow(format!(
                    "task #{id} must be in backlog to transfer (current status: '{}')",
                    task.status
                )));
            }
            task.status = Status::InProgress;
            task.owner = Some(owner.trim().into());
            Ok(())
        })
    }

    /// Validate the observed card and apply the requested changes under one lock.
    /// Both board entry points share acceptance reset, persistence and recurrence.
    fn change_board_status(
        &self,
        project: &str,
        id: u64,
        change: impl FnOnce(&TasksFile, &mut Task) -> Result<()>,
    ) -> Result<TaskView> {
        let dir = self.project_dir(project)?;
        let lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let idx = data
            .tasks
            .iter()
            .position(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.to_string()))?;
        let original = &data.tasks[idx];
        team::guard(&data, id)?;
        let mut updated = original.clone();
        change(&data, &mut updated)?;
        if original.status == updated.status {
            return Err(StoreError::StatusSame(
                id,
                updated.status.as_str().to_string(),
            ));
        }
        if updated.status == Status::InProgress
            && updated.owner.as_ref().is_none_or(|o| o.trim().is_empty())
        {
            return Err(StoreError::OwnerRequiredForInProgress);
        }
        if original.workflow.is_some() {
            return Err(StoreError::Workflow(
                "use task workflow to change a routed task".into(),
            ));
        }
        Self::validate_assignment_change(original, &updated, &now())?;
        self.validate_task_owner(&dir, project, &updated)?;
        // §11: leaving completed revokes human confirmation automatically
        if original.status == Status::Completed {
            updated.human_accepted = false;
        }
        // claimed_* are never SET by this route (§13.2 — claim is task_claim, v0.5 #46),
        // but a move to completed/deleted clears them (§12.2).
        clear_claim_if_finished(&mut updated);

        let ts = now();
        updated.updated_at = ts.clone();
        data.tasks[idx] = updated.clone();
        // #80: the board route closes cycles too, so it spawns the next instance as well.
        let spawned = if updated.status == Status::Completed {
            spawn_next_instance(&mut data, idx, &ts)
        } else {
            None
        };
        project_work::save(&dir, &mut data)?;
        let view = self.view(&data, &updated);
        if let Some(next_id) = spawned {
            drop(lock);
            self.journal_append(
                project,
                &recurring_journal_entry(updated.repeat, id, next_id),
                None,
            )?;
        }
        Ok(view)
    }

    /// §11: human confirmation flag. Deliberately NOT part of `task_update` —
    /// MCP/CLI have no write path for it; only the UI accept route calls this.
    /// No-op rule: setting the current value leaves updated_at and the file untouched.
    #[cfg(test)]
    fn task_set_human_accepted(&self, project: &str, id: u64, accepted: bool) -> Result<TaskView> {
        self.accept_completion(project, id, accepted, None)
    }

    pub fn accept_completion(
        &self,
        project: &str,
        id: u64,
        accepted: bool,
        expected: Option<personal::Completion>,
    ) -> Result<TaskView> {
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let idx = data
            .tasks
            .iter()
            .position(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.to_string()))?;
        let original = data.tasks[idx].clone();
        if original.status != Status::Completed {
            return Err(StoreError::Workflow(format!(
                "task #{id} must be completed to change human_accepted (current status: '{}')",
                original.status
            )));
        }
        if expected.is_some_and(|version| !version.matches(&original)) {
            return Err(StoreError::Workflow(
                "Результат изменился. Проверьте текущую версию перед приёмкой.".into(),
            ));
        }
        if original.human_accepted == accepted {
            // No-op: return the task without writing, updated_at untouched.
            return Ok(self.view(&data, &original));
        }
        let mut updated = original;
        updated.human_accepted = accepted;
        updated.updated_at = now();
        data.tasks[idx] = updated.clone();
        project_work::save(&dir, &mut data)?;
        Ok(self.view(&data, &updated))
    }

    /// #80: set or clear the recurrence rule. Deliberately separate from `task_update` so a
    /// status change and a schedule change stay independent operations. No-op rule: the same
    /// value writes nothing and leaves `updated_at` untouched. Deleted tasks refuse the change.
    pub fn task_set_repeat(
        &self,
        project: &str,
        id: u64,
        repeat: Option<Repeat>,
    ) -> Result<TaskView> {
        if let Some(rule) = repeat {
            rule.validate()?;
        }
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let idx = data
            .tasks
            .iter()
            .position(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.to_string()))?;
        let original = data.tasks[idx].clone();
        if original.status == Status::Deleted {
            return Err(StoreError::RepeatDeletedTask(id));
        }
        if original.repeat == repeat {
            // No-op: return the task without writing, updated_at untouched.
            return Ok(self.view(&data, &original));
        }
        let mut updated = original;
        updated.repeat = repeat;
        updated.updated_at = now();
        data.tasks[idx] = updated.clone();
        project_work::save(&dir, &mut data)?;
        Ok(self.view(&data, &updated))
    }

    // ── #85 review stage ────────────────────────────────────────────────────

    /// `request`: `in_progress → review`, `reviewer` = actor. Idempotent while the task is
    /// already in review: nothing is written and `updated_at` stays.
    pub fn task_review_request(&self, project: &str, id: u64, actor: &str) -> Result<TaskView> {
        let actor = validate_review_actor(actor)?;
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let idx = data
            .tasks
            .iter()
            .position(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.to_string()))?;
        let original = data.tasks[idx].clone();
        team::guard(&data, id)?;
        reject_routed_review(&original)?;
        if original.status == Status::Review {
            return Ok(self.view(&data, &original));
        }
        if original.status != Status::InProgress {
            return Err(StoreError::ReviewRequestStatusWrong {
                id,
                status: original.status,
            });
        }
        let mut updated = original;
        updated.status = Status::Review;
        updated.reviewer = Some(actor.to_string());
        updated.updated_at = now();
        data.tasks[idx] = updated.clone();
        project_work::save(&dir, &mut data)?;
        Ok(self.view(&data, &updated))
    }

    /// `return`: `review → in_progress` with a mandatory reason. The status change and the
    /// append-only comment are TWO atomic writes under ONE project lock (not a transaction) —
    /// on any validation error neither `tasks.json` nor `comments/<id>.json` changes.
    pub fn task_review_return(
        &self,
        project: &str,
        id: u64,
        actor: &str,
        role: &str,
        reason: &str,
    ) -> Result<TaskView> {
        let actor = validate_review_actor(actor)?;
        let reason = reason.trim();
        if reason.is_empty() {
            return Err(StoreError::EmptyReviewReason);
        }
        validate_role(role)?;
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let idx = data
            .tasks
            .iter()
            .position(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.to_string()))?;
        let original = data.tasks[idx].clone();
        reject_routed_review(&original)?;
        if original.status != Status::Review {
            return Err(StoreError::ReviewStatusWrong {
                id,
                status: original.status,
            });
        }
        let mut updated = original;
        updated.status = Status::InProgress;
        updated.reviewer = Some(actor.to_string());
        updated.updated_at = now();
        // Comment first, tasks.json second: a failure of the second write leaves an orphan
        // comment, never a task without its review reason.
        self.comment_add_locked(&dir, id, actor, role, reason, CommentOptions::default())?;
        data.tasks[idx] = updated.clone();
        project_work::save(&dir, &mut data)?;
        Ok(self.view(&data, &updated))
    }

    /// `approve`: `review → completed` by default, `review → testing` with `to = "testing"`.
    /// `human_accepted` is untouched (approval is not human acceptance); closing a recurring
    /// cycle here spawns the next instance exactly like any other completion (#80).
    pub fn task_review_approve(
        &self,
        project: &str,
        id: u64,
        actor: &str,
        to: Option<&str>,
    ) -> Result<TaskView> {
        let actor = validate_review_actor(actor)?;
        let target = match to.map(str::trim) {
            None | Some("") => Status::Completed,
            Some("testing") => Status::Testing,
            Some(other) => return Err(StoreError::InvalidReviewTarget(other.to_string())),
        };
        let dir = self.project_dir(project)?;
        let lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let idx = data
            .tasks
            .iter()
            .position(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.to_string()))?;
        let original = data.tasks[idx].clone();
        reject_routed_review(&original)?;
        if original.status != Status::Review {
            return Err(StoreError::ReviewStatusWrong {
                id,
                status: original.status,
            });
        }
        let ts = now();
        let mut updated = original;
        updated.status = target;
        updated.reviewer = Some(actor.to_string());
        updated.updated_at = ts.clone();
        clear_claim_if_finished(&mut updated);
        data.tasks[idx] = updated.clone();
        let spawned = if target == Status::Completed {
            spawn_next_instance(&mut data, idx, &ts)
        } else {
            None
        };
        project_work::save(&dir, &mut data)?;
        let view = self.view(&data, &updated);
        if let Some(next_id) = spawned {
            drop(lock);
            self.journal_append(
                project,
                &recurring_journal_entry(updated.repeat, id, next_id),
                None,
            )?;
        }
        Ok(view)
    }

    /// bus-spec §3.1: atomic claim of a task by an agent (Д13 — claim is free and atomic,    /// `owner` is a separate assignment).
    ///
    /// Only from `pending`. Re-claim by the SAME agent is a no-op: the task is returned
    /// unchanged, nothing is written, `updated_at` is untouched. Another agent gets
    /// `task #N already claimed by '<holder>'` while that lease is live. An EXPIRED lease makes
    /// the task claimable again (§3.1 row 6, T6/#50): the previous holder is recorded in a
    /// `role=system` comment "lease expired, re-claimed from '<old>'" and nothing else on the
    /// task is touched. On success one atomic write sets
    /// status=in_progress + claimed_by/claimed_at/lease_until (now + lease_ttl, default
    /// 600 s) under the directory lock. §13's "owner is required for in_progress" does NOT
    /// apply here: claim never requires an owner unless `require_owner` is set.
    #[cfg(test)]
    pub fn task_claim(
        &self,
        project: &str,
        id: u64,
        agent: &str,
        require_owner: bool,
        lease_ttl: Option<u64>,
    ) -> Result<TaskView> {
        self.task_claim_with_session(project, id, agent, require_owner, lease_ttl, None)
    }

    pub fn task_claim_with_session(
        &self,
        project: &str,
        id: u64,
        agent: &str,
        require_owner: bool,
        lease_ttl: Option<u64>,
        session_id: Option<&str>,
    ) -> Result<TaskView> {
        validate_agent(agent)?;
        if let Some(session_id) = session_id {
            validate_session_id(session_id)?;
        }
        let ttl = match lease_ttl {
            Some(n) => validate_lease_ttl(n)?,
            None => DEFAULT_LEASE_TTL_SECS,
        };
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let idx = data
            .tasks
            .iter()
            .position(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.to_string()))?;
        let original = data.tasks[idx].clone();

        let ts = now();
        let holder = original.claimed_by.clone();
        let expired = lease_expired(&original, &ts);
        let own = matches!(holder.as_deref(), Some(h) if h == agent);
        if !team::independent(&data, &original, agent, session_id) {
            return Err(StoreError::Workflow(
                "the candidate requires an independent tester".into(),
            ));
        }
        // §3.1 row 4: claiming your own live claim is a no-op — no write, updated_at untouched.
        if let Some(flow) = &original.workflow {
            let session = session_id
                .ok_or_else(|| StoreError::Workflow("workflow claim requires session_id".into()))?;
            validate_typed_claimant(
                &original,
                &self.load_agents(&dir, project)?,
                agent,
                Some(session),
                &ts,
            )?;
            if own && !expired && flow.attempts.last().is_none_or(|a| a.session != session) {
                return Err(StoreError::Workflow(
                    "previous session still holds this attempt".into(),
                ));
            }
            if !(own && !expired)
                && !eligible_without_role(&data, &original, agent, require_owner, &ts)
            {
                return Err(StoreError::Workflow(
                    "workflow task is unavailable or has unresolved blockers".into(),
                ));
            }
        }
        if own && !expired {
            team::guard(&data, id)?;
            return Ok(self.view(&data, &original));
        }
        // §3.1 row 5: somebody else's live claim is still off-limits.
        if let Some(h) = holder.as_deref().filter(|h| *h != agent && !expired) {
            return Err(StoreError::AlreadyClaimed(id, h.to_string()));
        }
        // Status rules: a free claim exists only on `pending`; `in_progress` is claimable only
        // when its own lease expired — the abandoned task T6/#50 returns to the pool (row 6).
        let reclaim = holder.as_deref().is_some_and(|h| h != agent) && expired;
        let own_expired = own && expired;
        if original.status != Status::Pending
            && !(original.status == Status::InProgress && (reclaim || own_expired))
        {
            return Err(StoreError::InvalidStatusForClaim(
                original.status.as_str().to_string(),
            ));
        }
        // §3.1 row 2: require_owner refuses a task assigned to somebody else. Renewing your own
        // expired claim never trips it — the task is already yours.
        if !own_expired {
            let owner_conflict = require_owner
                .then_some(original.owner.as_deref())
                .flatten()
                .filter(|o| *o != agent);
            if let Some(owner) = owner_conflict {
                return Err(StoreError::AssignedToOther(
                    id,
                    owner.to_string(),
                    agent.to_string(),
                ));
            }
        }
        if original.work_type != WorkType::General {
            let agents = self.load_agents(&dir, project)?;
            validate_typed_claimant(&original, &agents, agent, session_id, &ts)?;
            // The legacy API can omit the session. Its effective registration
            // must still be independent of the submitter, even under an alias.
            if session_id.is_none()
                && original.work_type == WorkType::Testing
                && let Some(reg) = active_claimant(&agents, agent, None, &ts)?
                && !team::independent(&data, &original, agent, Some(&reg.session_id))
            {
                return Err(StoreError::Workflow(
                    "the candidate requires an independent tester".into(),
                ));
            }
        }
        if !blockers_done(&data.tasks, &original) {
            return Err(StoreError::Workflow("task has unresolved blockers".into()));
        }
        if expired {
            team::expire(
                &mut data.work.assignments,
                id,
                original.lease_until.as_deref().unwrap_or(&ts),
            )?;
        }

        let mut updated = original;
        updated.status = Status::InProgress;
        if let Some(flow) = &mut updated.workflow {
            if expired {
                flow.close(
                    workflow::Outcome::Expired,
                    updated.lease_until.as_deref().unwrap_or(&ts),
                );
            }
            flow.begin(
                agent,
                session_id.expect("validated workflow session"),
                updated.work_type,
                &ts,
                ttl,
            );
        }
        updated.claimed_by = Some(agent.to_string());
        updated.claimed_at = Some(ts.clone());
        updated.lease_until = lease_until_from(&ts, ttl);
        updated.updated_at = ts;
        data.tasks[idx] = updated.clone();
        project_work::save(&dir, &mut data)?;
        // §3.1 row 6: the abandoned claim is never lost silently — the previous holder goes into
        // a system comment; task fields, result and existing comments stay untouched.
        if let Some(old) = holder.as_deref().filter(|_| reclaim) {
            self.comment_add_locked(
                &dir,
                id,
                agent,
                "system",
                &format!("lease expired, re-claimed from '{old}'"),
                CommentOptions::default(),
            )?;
        }
        Ok(self.view(&data, &updated))
    }

    /// bus-spec §3.2: release a claim — back to `pending`, all three claim fields cleared.
    /// `force` (CLI only; absent from the MCP schema) releases somebody else's claim once
    /// its `lease_until` has passed, and records that in a `role=system` comment (#50).
    pub fn task_release(
        &self,
        project: &str,
        id: u64,
        agent: &str,
        force: bool,
    ) -> Result<TaskView> {
        validate_agent(agent)?;
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let idx = data
            .tasks
            .iter()
            .position(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.to_string()))?;
        let original = data.tasks[idx].clone();
        if original.workflow.is_some() {
            return Err(StoreError::Workflow(
                "use workflow release or renew with session and attempt".into(),
            ));
        }
        if original.status != Status::InProgress {
            return Err(StoreError::NotInProgress(id));
        }
        if force && lease_expired(&original, &now()) {
            team::expire(
                &mut data.work.assignments,
                id,
                original.lease_until.as_deref().unwrap_or(&now()),
            )?;
        } else {
            team::guard(&data, id)?;
        }
        // A forced release records the previous holder, just like reclaiming an expired lease.
        let mut forced_from: Option<String> = None;
        if original.claimed_by.as_deref() != Some(agent) {
            let expired = lease_expired(&original, &now());
            if !(force && expired) {
                return Err(StoreError::NotClaimedBy(id, agent.to_string()));
            }
            forced_from = original.claimed_by.clone();
        }
        let mut updated = original;
        updated.status = Status::Pending;
        updated.claimed_by = None;
        updated.claimed_at = None;
        updated.lease_until = None;
        updated.updated_at = now();
        data.tasks[idx] = updated.clone();
        project_work::save(&dir, &mut data)?;
        if let Some(old) = forced_from {
            self.comment_add_locked(
                &dir,
                id,
                agent,
                "system",
                &format!("released by force from '{old}' (lease expired)"),
                CommentOptions::default(),
            )?;
        }
        Ok(self.view(&data, &updated))
    }

    /// bus-spec §3.4 (T6/#50): a live agent renews its claim — `lease_until` = now + the default
    /// lease_ttl (600 s), `updated_at` = now. Nothing else changes: `claimed_at` keeps the moment
    /// of the claim and `status` stays in_progress. A heartbeat from an agent that does not hold
    /// the claim is refused with the exact §3.4 text; a task that is not in progress either.
    pub fn task_heartbeat(&self, project: &str, id: u64, agent: &str) -> Result<TaskView> {
        validate_agent(agent)?;
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let idx = data
            .tasks
            .iter()
            .position(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.to_string()))?;
        let original = data.tasks[idx].clone();
        if original.workflow.is_some() {
            return Err(StoreError::Workflow(
                "use workflow release or renew with session and attempt".into(),
            ));
        }
        if original.status != Status::InProgress {
            return Err(StoreError::NotInProgress(id));
        }
        if original.claimed_by.as_deref() != Some(agent) {
            return Err(StoreError::NotClaimedBy(id, agent.to_string()));
        }
        team::guard(&data, id)?;
        let ts = now();
        let mut updated = original;
        updated.claimed_at.get_or_insert_with(|| ts.clone());
        updated.lease_until = lease_until_from(&ts, DEFAULT_LEASE_TTL_SECS);
        updated.updated_at = ts;
        data.tasks[idx] = updated.clone();
        project_work::save(&dir, &mut data)?;
        Ok(self.view(&data, &updated))
    }

    /// bus-spec §3.3: pick the next work item for an agent. `None` means "no work" and is
    /// NOT an error. Read-only: readers never take the lock (§1.4).
    /// Selection is `select_next`: free claim (never claimed or lease expired), pending or
    /// abandoned in_progress, every `blocked_by` task completed or deleted, and (when
    /// `require_owner`) owner null or the agent. Typed work also requires active compatible
    /// registration; `role` remains a hint and is never an identity source. General work keeps
    /// legacy unregistered access. Order: priority (critical>high>medium>low), id asc.
    #[cfg(test)]
    pub fn task_next(
        &self,
        project: &str,
        agent: &str,
        role: Option<&str>,
        require_owner: bool,
    ) -> Result<Option<TaskView>> {
        self.task_next_with_session(project, agent, role, require_owner, None)
    }

    pub fn task_next_with_session(
        &self,
        project: &str,
        agent: &str,
        role: Option<&str>,
        require_owner: bool,
        session_id: Option<&str>,
    ) -> Result<Option<TaskView>> {
        validate_agent(agent)?;
        if let Some(session_id) = session_id {
            validate_session_id(session_id)?;
        }
        let _ = role; // hint only in v0.5 (§3.3): logged by callers, never a filter
        let dir = self.project_dir(project)?;
        let data = self.load_tasks(&dir, project)?;
        let ts = now();
        let typed_work = has_eligible_typed_work(&data, agent, require_owner, &ts);
        let claimant =
            self.claimant_for_selection(&dir, project, agent, session_id, &ts, typed_work)?;
        Ok(
            select_next(&data, agent, claimant.as_ref(), require_owner, &ts)
                .map(|t| self.view(&data, t)),
        )
    }

    /// bus-spec §4.1: long-poll wait for the next available task for an agent.
    /// Returns the first available task (same selection as `task_next` with require_owner=true)
    /// or None on timeout. Does NOT hold the lock during wait; reads snapshots with `poll_ms` interval.
    /// Does NOT mutate any files; timeout is not an error (returns None with waited_ms).
    /// Poll interval: 50..5000 ms; timeout: 1..300000 ms.
    #[allow(dead_code)]
    pub fn task_wait(
        &self,
        project: &str,
        agent: &str,
        timeout_ms: u64,
        poll_ms: u64,
    ) -> Result<(Option<TaskView>, u64)> {
        self.task_wait_with_session(project, agent, timeout_ms, poll_ms, None)
    }

    pub fn task_wait_with_session(
        &self,
        project: &str,
        agent: &str,
        timeout_ms: u64,
        poll_ms: u64,
        session_id: Option<&str>,
    ) -> Result<(Option<TaskView>, u64)> {
        validate_agent(agent)?;
        if let Some(session_id) = session_id {
            validate_session_id(session_id)?;
        }
        if !(50..=5000).contains(&poll_ms) {
            return Err(StoreError::InvalidPollMs);
        }
        if timeout_ms == 0 || timeout_ms > 300000 {
            return Err(StoreError::InvalidTimeoutMs);
        }

        let start = Instant::now();
        let deadline = start + Duration::from_millis(timeout_ms);

        loop {
            // Check if deadline passed
            if Instant::now() >= deadline {
                let waited = start.elapsed().as_millis() as u64;
                return Ok((None, waited));
            }

            // Read current snapshot (readers never lock)
            let dir = self.project_dir(project)?;
            let data = self.load_tasks(&dir, project)?;

            // Same selection logic as task_next with require_owner=true. Time and active
            // registration are recomputed on every snapshot, including during role/lease changes.
            let ts = now();
            let typed_work = has_eligible_typed_work(&data, agent, true, &ts);
            let claimant =
                self.claimant_for_selection(&dir, project, agent, session_id, &ts, typed_work)?;
            if let Some(task) = select_next(&data, agent, claimant.as_ref(), true, &ts) {
                let waited = start.elapsed().as_millis() as u64;
                return Ok((Some(self.view(&data, task)), waited));
            }

            // Sleep for poll_ms, but don't overshoot deadline
            let remaining = deadline.saturating_duration_since(Instant::now());
            let sleep = Duration::from_millis(poll_ms).min(remaining);
            if sleep.as_millis() > 0 {
                std::thread::sleep(sleep);
            }
        }
    }

    fn comments_path(dir: &Path, task_id: u64) -> PathBuf {
        dir.join("comments").join(format!("{task_id}.json"))
    }

    /// Absent file = empty list (§6.1). The file name is the truth for `task_id`.
    fn load_comments(dir: &Path, task_id: u64) -> Result<CommentsFile> {
        let path = Self::comments_path(dir, task_id);
        if !path.exists() {
            return Ok(CommentsFile {
                task_id,
                next_id: 1,
                comments: Vec::new(),
            });
        }
        let text = fs::read_to_string(&path).map_err(|e| io_op("read", &path, e))?;
        let mut file: CommentsFile = serde_json::from_str(&text).map_err(|e| corrupt(&path, e))?;
        file.task_id = task_id;
        Ok(file)
    }

    /// bus-spec §2.5/Д15: append-only comment in `comments/<task_id>.json` — never inside
    /// tasks.json, and the task's `updated_at` is NOT touched. Written under the SAME
    /// directory lock as tasks.json, atomically (tmp+rename); ids come from `next_id` and
    /// are never reused. Editing is not supported: a correction is a new comment.
    pub fn comment_add(
        &self,
        project: &str,
        task_id: u64,
        author: &str,
        role: &str,
        text: &str,
    ) -> Result<Comment> {
        self.comment_post(
            project,
            task_id,
            author,
            role,
            text,
            CommentOptions::default(),
        )
    }

    pub fn comment_post(
        &self,
        project: &str,
        task_id: u64,
        author: &str,
        role: &str,
        text: &str,
        options: CommentOptions,
    ) -> Result<Comment> {
        self.post_comment(project, task_id, (author, role), text, options, None)
    }

    pub(crate) fn runner_comment(
        &self,
        scope: &RunnerScope,
        text: &str,
        options: CommentOptions,
    ) -> Result<Comment> {
        self.post_comment(
            &scope.project,
            scope.task,
            (&scope.agent, &scope.role),
            text,
            options,
            Some(scope),
        )
    }

    fn post_comment(
        &self,
        project: &str,
        task_id: u64,
        (author, role): (&str, &str),
        text: &str,
        mut options: CommentOptions,
        runner: Option<&RunnerScope>,
    ) -> Result<Comment> {
        if options
            .max_reply_depth
            .is_some_and(|n| !(1..=64).contains(&n))
        {
            return Err(StoreError::InvalidQuery(
                "expected max_reply_depth 1..64".into(),
            ));
        }
        if let Some(name) = &mut options.recipient {
            *name = name.trim().to_owned();
            if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
                return Err(StoreError::InvalidQuery("invalid recipient".into()));
            }
        }
        if let Some(key) = &options.client_message_id
            && (key.is_empty()
                || key.len() > 80
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
        {
            return Err(StoreError::InvalidQuery("invalid client_message_id".into()));
        }
        if author.trim().is_empty() {
            return Err(StoreError::EmptyCommentAuthor);
        }
        validate_role(role)?;
        if text.trim().is_empty() {
            return Err(StoreError::EmptyCommentText);
        }
        check_text_bytes("comment text", text, MAX_COMMENT_BYTES)?;
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let data = self.load_tasks(&dir, project)?;
        let task = data
            .tasks
            .iter()
            .find(|t| t.id == task_id)
            .ok_or_else(|| StoreError::TaskNotFound(task_id, project.to_string()))?;
        if options.exchange.is_some() && task.status == Status::Deleted {
            return Err(StoreError::TaskNotFound(task_id, project.into()));
        }
        if options.session.is_some() && (runner.is_some() || options.exchange.is_none()) {
            return Err(StoreError::InvalidQuery(
                "unexpected comment session".into(),
            ));
        }
        if let Some(scope) = runner {
            // Fence even an exact retry under the same lock as the append.
            scope.check_current(&self.load_agents(&dir, project)?, &data, task)?;
        } else if options.exchange.is_some() {
            let session = options.session.as_deref().ok_or_else(|| {
                StoreError::InvalidQuery("peer exchange requires an author session".into())
            })?;
            validate_agent(author)?;
            let agents = self.load_agents(&dir, project)?;
            let registration = &agents.agents[Self::agent_session_index(&agents, author, session)?];
            if registration_expired(registration, &now()) {
                return Err(StoreError::AgentSessionExpired(author.into()));
            }
            if !registration.roles.iter().any(|r| r == role) {
                return Err(StoreError::InvalidAgentRole(role.into()));
            }
        }
        self.comment_add_locked(&dir, task_id, author, role, text, options)
    }

    /// `comment_add` body without the lock: callers that already hold the project lock (the
    /// re-claim inside `task_claim`, #50) reuse it — a nested `acquire_lock` would deadlock.
    fn comment_add_locked(
        &self,
        dir: &Path,
        task_id: u64,
        author: &str,
        role: &str,
        text: &str,
        options: CommentOptions,
    ) -> Result<Comment> {
        let mut file = Self::load_comments(dir, task_id)?;
        let meta = CommentMeta {
            reply_to: options.reply_to,
            recipient: options.recipient,
            client_message_id: options.client_message_id,
            exchange: options.exchange,
        };
        // Validate and deduplicate inside the same critical section as the append.
        if let Some(key) = &meta.client_message_id
            && let Some(old) = file
                .comments
                .iter()
                .find(|c| c.author == author && c.meta.client_message_id.as_ref() == Some(key))
        {
            if old.text == text && old.role == role && old.meta == meta {
                return Ok(old.clone());
            }
            return Err(StoreError::Workflow(
                "client_message_id already used for a different comment".into(),
            ));
        }
        if let Some(action) = meta.exchange {
            action.validate(&file.comments, author, &meta)?;
        }
        // Parents precede their children in append order. A single backwards
        // traversal also terminates on an invalid cyclic history.
        let mut history = file.comments.iter().rev();
        let mut next = meta.reply_to;
        let mut remaining = options.max_reply_depth;
        while let Some(id) = next {
            let parent = history
                .find(|c| c.id == id)
                .ok_or_else(|| StoreError::InvalidQuery(format!("unknown reply_to: {id}")))?;
            let Some(left) = &mut remaining else { break };
            *left = left
                .checked_sub(1)
                .ok_or_else(|| StoreError::Workflow("reply depth limit reached".into()))?;
            next = parent.meta.reply_to;
        }
        let comment = Comment {
            id: file.next_id,
            meta,
            author: author.to_string(),
            role: role.to_string(),
            text: text.to_string(),
            created_at: now(),
        };
        file.next_id += 1;
        file.comments.push(comment.clone());
        let cdir = dir.join("comments");
        fs::create_dir_all(&cdir).map_err(|e| io_op("create comments dir", &cdir, e))?;
        write_json_atomic(&cdir, &format!("{task_id}.json"), &file)?;
        Ok(comment)
    }

    /// Comments ordered by created_at then id (ids are monotonic, timestamps have second
    /// resolution); `limit` returns the LAST N entries. Readers never take the lock.
    pub fn comments_read(
        &self,
        project: &str,
        task_id: u64,
        limit: Option<usize>,
    ) -> Result<CommentsView> {
        let dir = self.project_dir(project)?;
        let data = self.load_tasks(&dir, project)?;
        if !data.tasks.iter().any(|t| t.id == task_id) {
            return Err(StoreError::TaskNotFound(task_id, project.to_string()));
        }
        let mut file = Self::load_comments(&dir, task_id)?;
        file.comments
            .sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
        if let Some(n) = limit.filter(|n| *n < file.comments.len()) {
            let cut = file.comments.len() - n;
            file.comments = file.comments.split_off(cut);
        }
        Ok(CommentsView {
            task_id,
            comments: file.comments,
            after_id: None,
        })
    }

    // A feed is ordered by append ID, independent of clock changes. Advance only
    // through scanned entries, including entries skipped by the recipient filter.
    pub fn comment_page(
        &self,
        project: &str,
        task_id: u64,
        after: u64,
        limit: Option<usize>,
        recipient: Option<&str>,
    ) -> Result<CommentsView> {
        let limit = limit.unwrap_or(100);
        if !(1..=500).contains(&limit) || recipient.is_some_and(|s| s.trim().is_empty()) {
            return Err(StoreError::InvalidQuery(
                "expected limit 1..500 and a non-empty recipient".into(),
            ));
        }
        let dir = self.project_dir(project)?;
        let data = self.load_tasks(&dir, project)?;
        if !data.tasks.iter().any(|t| t.id == task_id) {
            return Err(StoreError::TaskNotFound(task_id, project.to_string()));
        }
        let file = Self::load_comments(&dir, task_id)?;
        if after >= file.next_id {
            return Err(StoreError::InvalidQuery(
                "after_id beyond end of this task's comments".into(),
            ));
        }
        let mut cursor = after;
        let mut comments = Vec::new();
        for c in file.comments.into_iter().filter(|c| c.id > after) {
            cursor = c.id;
            if recipient.is_none_or(|name| c.meta.recipient.as_deref() == Some(name.trim())) {
                comments.push(c);
                if comments.len() == limit {
                    break;
                }
            }
        }
        Ok(CommentsView {
            task_id,
            comments,
            after_id: Some(cursor),
        })
    }

    pub async fn read_comment_feed(
        &self,
        project: &str,
        task_id: u64,
        after: Option<u64>,
        limit: Option<usize>,
        recipient: Option<&str>,
        wait_ms: u64,
    ) -> Result<CommentsView> {
        let Some(mut cursor) = after else {
            if recipient.is_some() || wait_ms != 0 {
                return Err(StoreError::InvalidQuery(
                    "recipient and wait_ms require after_id".into(),
                ));
            }
            return self.comments_read(project, task_id, limit);
        };
        if wait_ms > 30000 {
            return Err(StoreError::InvalidQuery("wait_ms must be 0..30000".into()));
        }
        let deadline = Instant::now() + Duration::from_millis(wait_ms);
        let path = Self::comments_path(&self.project_dir(project)?, task_id);
        let size = || fs::metadata(&path).ok().map(|m| m.len());
        loop {
            // Sample before reading so a concurrent append cannot be missed.
            // Idle waiters only stat the append-only file. Always read at timeout.
            let before = size();
            let page = self.comment_page(project, task_id, cursor, limit, recipient)?;
            if !page.comments.is_empty() || Instant::now() >= deadline {
                return Ok(page);
            }
            cursor = page.after_id.unwrap_or(cursor);
            while Instant::now() < deadline && size() == before {
                let left = deadline.saturating_duration_since(Instant::now());
                tokio::time::sleep(left.min(Duration::from_millis(250))).await;
            }
        }
    }

    pub fn task_list(
        &self,
        project: &str,
        status: Option<&str>,
        owner: Option<&str>,
        priority: Option<&str>,
    ) -> Result<Vec<TaskView>> {
        let filter = match status {
            None => None,
            Some(s) => Some(Status::parse(s)?),
        };
        let priority_filter = match priority {
            None => None,
            Some(p) => Some(Priority::parse(p)?),
        };
        let dir = self.project_dir(project)?;
        let data = self.load_tasks(&dir, project)?;
        let selected = data
            .tasks
            .iter()
            .filter(|t| match filter {
                None => t.status != Status::Deleted,
                Some(s) => t.status == s,
            })
            .filter(|t| match owner {
                None => true,
                Some(o) => t.owner.as_deref() == Some(o),
            })
            .filter(|t| match priority_filter {
                None => true,
                Some(p) => t.priority == p,
            });
        Ok(self.batch_views(&data, selected))
    }

    /// Tasks for a Markdown export (§8, as-built §8.2, #57): optional status filter (several
    /// statuses allowed, e.g. `--status pending --status testing`), ids ascending. Deleted
    /// tasks are hidden unless `--status deleted` asks for them explicitly.
    pub fn task_export(&self, project: &str, statuses: &[String]) -> Result<Vec<TaskView>> {
        let filters = statuses
            .iter()
            .map(|s| Status::parse(s))
            .collect::<Result<Vec<Status>>>()?;
        let dir = self.project_dir(project)?;
        let data = self.load_tasks(&dir, project)?;
        let mut out: Vec<TaskView> = data
            .tasks
            .iter()
            .filter(|t| {
                if filters.is_empty() {
                    t.status != Status::Deleted
                } else {
                    filters.contains(&t.status)
                }
            })
            .map(|t| self.view(&data, t))
            .collect();
        out.sort_by_key(|v| v.task.id);
        Ok(out)
    }

    pub fn task_get(&self, project: &str, id: u64) -> Result<TaskView> {
        let dir = self.project_dir(project)?;
        let data = self.load_tasks(&dir, project)?;
        let task = data
            .tasks
            .iter()
            .find(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.to_string()))?;
        Ok(self.view(&data, task))
    }

    // ── #79 attachments ─────────────────────────────────────────────────────

    fn attachments_dir(dir: &Path, task_id: u64) -> PathBuf {
        dir.join("attachments").join(task_id.to_string())
    }

    /// Stored attachment record → read view (#79): absolute archive path for the client, plus
    /// the inline text extract capped by [`ATTACHMENT_TEXT_INLINE_LIMIT`] unless `full_text`.
    fn attachment_view(&self, task: &Task, att: &Attachment, full_text: bool) -> AttachmentView {
        let project_dir = self.root.join(&task.project);
        let absolute = |relative: &str| {
            let joined = project_dir.join(relative.replace('/', std::path::MAIN_SEPARATOR_STR));
            std::path::absolute(&joined).unwrap_or(joined)
        };
        let text_extract_path = att
            .text_extract
            .as_deref()
            .map(|relative| absolute(relative).display().to_string());
        let mut inline = None;
        let mut truncated = false;
        if let Some(path) = &text_extract_path {
            // A vanished text file is not fatal: the record still names the original.
            if let Ok(text) = fs::read_to_string(path) {
                if full_text || text.chars().count() <= ATTACHMENT_TEXT_INLINE_LIMIT {
                    inline = Some(text);
                } else {
                    inline = Some(text.chars().take(ATTACHMENT_TEXT_INLINE_LIMIT).collect());
                    truncated = true;
                }
            }
        }
        AttachmentView {
            file: att.file.clone(),
            path: absolute(&att.file).display().to_string(),
            kind: att.kind,
            caption: att.caption.clone(),
            sha256: att.sha256.clone(),
            added_by: att.added_by.clone(),
            added_at: att.added_at.clone(),
            text_extract: inline,
            text_extract_path,
            text_extract_truncated: truncated,
        }
    }

    /// Attach one file to a task (#79): copies the original into
    /// `<project>/attachments/<task_id>/`, optionally stores a UTF-8 text extract beside it, and
    /// appends the light record (relative path, kind, caption, sha256, author, time) to
    /// tasks.json. No bytes ever enter tasks.json.
    #[allow(clippy::too_many_arguments)]
    pub fn task_attach(
        &self,
        project: &str,
        id: u64,
        file: &Path,
        text: Option<&Path>,
        caption: &str,
        kind: Option<&str>,
        author: Option<&str>,
    ) -> Result<AttachmentView> {
        let kind = match kind {
            Some(raw) => AttachmentKind::parse(raw)?,
            None => AttachmentKind::from_file_name(&file.to_string_lossy()),
        };
        let dir = self.project_dir(project)?;
        // Source checks happen before the lock: a bad path never touches the project dir.
        if !file.exists() {
            return Err(StoreError::AttachmentSourceNotFound(
                file.display().to_string(),
            ));
        }
        if !file.is_file() {
            return Err(StoreError::AttachmentSourceNotFile(
                file.display().to_string(),
            ));
        }
        // #106: reject an oversized source before reading it into memory.
        let len = file
            .metadata()
            .map_err(|e| io_op("stat attachment", file, e))?
            .len();
        if len > MAX_ATTACHMENT_BYTES {
            return Err(StoreError::InvalidQuery(format!(
                "attachment exceeds the 128 MiB limit ({len} bytes)"
            )));
        }
        let raw_name = file
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .ok_or_else(|| StoreError::AttachmentSourceNotFound(file.display().to_string()))?;
        let name = sanitize_attachment_name(&raw_name)?;
        let bytes = fs::read(file).map_err(|e| io_op("read attachment", file, e))?;
        let text_body = match text {
            None => None,
            Some(path) => {
                let raw = fs::read(path).map_err(|e| io_op("read attachment text", path, e))?;
                let decoded = String::from_utf8(raw)
                    .map_err(|_| StoreError::AttachmentTextNotUtf8(path.display().to_string()))?;
                Some(normalize_attachment_text(&decoded))
            }
        };
        let sha256 = crate::sha256::hex(&bytes);
        let (record, view) = {
            let _lock = acquire_lock(&dir)?;
            let mut data = self.load_tasks(&dir, project)?;
            let idx = data
                .tasks
                .iter()
                .position(|t| t.id == id)
                .ok_or_else(|| StoreError::TaskNotFound(id, project.to_string()))?;
            if data.tasks[idx].status == Status::Deleted {
                return Err(StoreError::AttachmentTaskDeleted(id));
            }
            let adir = Self::attachments_dir(&dir, id);
            fs::create_dir_all(&adir).map_err(|e| io_op("create attachments dir", &adir, e))?;
            let stored_name = unique_attachment_name(&adir, &name);
            // #106: tmp+rename+fsync so a crash never leaves a partial file
            // under the name already recorded (with its sha256) in tasks.json.
            write_atomic(&adir, &stored_name, |f| f.write_all(&bytes))?;
            let text_rel = match &text_body {
                None => None,
                Some(body) => {
                    // `<original stem>.txt` beside the original: the pair is easy to read.
                    let stem = name
                        .rsplit_once('.')
                        .map(|(stem, _)| stem)
                        .unwrap_or(&name)
                        .to_string();
                    let text_name = unique_attachment_name(&adir, &format!("{stem}.txt"));
                    write_atomic(&adir, &text_name, |f| f.write_all(body.as_bytes()))?;
                    Some(format!("attachments/{id}/{text_name}"))
                }
            };
            let record = Attachment {
                file: format!("attachments/{id}/{stored_name}"),
                kind,
                caption: caption.to_string(),
                text_extract: text_rel,
                sha256,
                added_by: author.map(str::to_string),
                added_at: now(),
            };
            let updated_at = now();
            let task = &mut data.tasks[idx];
            task.attachments.push(record.clone());
            task.updated_at = updated_at;
            project_work::save(&dir, &mut data)?;
            let view = self.attachment_view(&data.tasks[idx], &record, false);
            (record, view)
        };
        // One append-only journal line per attach (journal takes its own lock — after the write).
        let entry = format!(
            "attachment added to task #{id}: {} ({}, {} bytes, sha256 {})",
            record.file,
            record.kind,
            bytes.len(),
            record.sha256
        );
        self.journal_append(project, &entry, author)?;
        Ok(view)
    }

    /// All attachments of one task, in attach order (#79).
    pub fn task_attachments(&self, project: &str, id: u64) -> Result<Vec<AttachmentView>> {
        let dir = self.project_dir(project)?;
        let data = self.load_tasks(&dir, project)?;
        let task = data
            .tasks
            .iter()
            .find(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.to_string()))?;
        Ok(task
            .attachments
            .iter()
            .map(|att| self.attachment_view(task, att, false))
            .collect())
    }

    /// One attachment by stored path or bare file name (#79). `full_text` lifts the inline cap
    /// so the CLI can print the whole extract.
    pub fn attachment_read(
        &self,
        project: &str,
        id: u64,
        name: &str,
        full_text: bool,
    ) -> Result<AttachmentView> {
        let dir = self.project_dir(project)?;
        let data = self.load_tasks(&dir, project)?;
        let task = data
            .tasks
            .iter()
            .find(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.to_string()))?;
        let att = find_attachment(task, name).ok_or_else(|| StoreError::AttachmentNotFound {
            task_id: id,
            name: name.to_string(),
        })?;
        Ok(self.attachment_view(task, att, full_text))
    }

    /// Absolute path of a RECORDED attachment file, for the board preview route (#79): only
    /// files named by a task record are reachable — no traversal, no other project file. A
    /// record whose file vanished is `AttachmentNotFound` (the UI answers 404).
    pub fn attachment_path(&self, project: &str, id: u64, name: &str) -> Result<PathBuf> {
        let dir = self.project_dir(project)?;
        let data = self.load_tasks(&dir, project)?;
        let task = data
            .tasks
            .iter()
            .find(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.to_string()))?;
        let not_found = || StoreError::AttachmentNotFound {
            task_id: id,
            name: name.to_string(),
        };
        let att = find_attachment(task, name).ok_or_else(not_found)?;
        if !att.file.starts_with(&format!("attachments/{id}/")) {
            return Err(not_found());
        }
        let path = dir.join(att.file.replace('/', std::path::MAIN_SEPARATOR_STR));
        if !path.is_file() {
            return Err(not_found());
        }
        Ok(std::path::absolute(&path).unwrap_or(path))
    }

    pub fn journal_append(
        &self,
        project: &str,
        text: &str,
        author: Option<&str>,
    ) -> Result<JournalEntry> {
        if text.trim().is_empty() {
            return Err(StoreError::EmptyJournalText);
        }
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let path = dir.join("JOURNAL.md");
        let entry = JournalEntry {
            ts: now(),
            author: author.map(str::to_string),
            text: text.to_string(),
        };
        let mut chunk = String::new();
        if path.exists() {
            let existing = fs::read(&path)?;
            if !existing.is_empty() && !existing.ends_with(b"\n") {
                chunk.push('\n');
            }
        }
        chunk.push_str(&format!("## {}", entry.ts));
        if let Some(a) = &entry.author {
            chunk.push_str(&format!(" — {a}"));
        }
        chunk.push_str("\n\n");
        chunk.push_str(&entry.text);
        chunk.push_str("\n\n");
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| io_op("journal open", &path, e))?;
        file.write_all(chunk.as_bytes())
            .and_then(|_| file.sync_all())
            .map_err(|e| io_op("journal write", &path, e))?;
        Ok(entry)
    }

    pub fn journal_read(&self, project: &str, limit: Option<usize>) -> Result<Vec<JournalEntry>> {
        let dir = self.project_dir(project)?;
        let path = dir.join("JOURNAL.md");
        if !path.exists() {
            return Ok(Vec::new());
        }
        let content = fs::read_to_string(&path)?;
        let mut entries: Vec<JournalEntry> = Vec::new();
        let mut current: Option<(String, Option<String>, Vec<String>)> = None;
        for line in content.lines() {
            if let Some((ts, author)) = parse_journal_header(line) {
                if let Some((ts, author, body)) = current.take() {
                    entries.push(JournalEntry {
                        ts,
                        author,
                        text: body.join("\n").trim_matches('\n').to_string(),
                    });
                }
                current = Some((ts, author, Vec::new()));
            } else if let Some((_, _, body)) = &mut current {
                body.push(line.to_string());
            }
            // Lines before the first header (file preamble) are ignored.
        }
        if let Some((ts, author, body)) = current {
            entries.push(JournalEntry {
                ts,
                author,
                text: body.join("\n").trim_matches('\n').to_string(),
            });
        }
        if let Some(n) = limit {
            let skip = entries.len().saturating_sub(n);
            entries = entries.split_off(skip);
        }
        Ok(entries)
    }
}

/// `## YYYY-MM-DDTHH:MM:SSZ` optionally followed by ` — author` or ` - author`.
fn parse_journal_header(line: &str) -> Option<(String, Option<String>)> {
    let rest = line.strip_prefix("## ")?;
    if rest.len() < 20 {
        return None;
    }
    let ts = &rest[..20];
    let b = ts.as_bytes();
    let digit = |i: usize| b[i].is_ascii_digit();
    let ok = digit(0)
        && digit(1)
        && digit(2)
        && digit(3)
        && b[4] == b'-'
        && digit(5)
        && digit(6)
        && b[7] == b'-'
        && digit(8)
        && digit(9)
        && b[10] == b'T'
        && digit(11)
        && digit(12)
        && b[13] == b':'
        && digit(14)
        && digit(15)
        && b[16] == b':'
        && digit(17)
        && digit(18)
        && b[19] == b'Z';
    if !ok {
        return None;
    }
    let tail = rest[20..].trim_start();
    let author = tail
        .strip_prefix('—')
        .or_else(|| tail.strip_prefix('-'))
        .map(|a| a.trim().to_string())
        .filter(|a| !a.is_empty());
    Some((ts.to_string(), author))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn setup() -> (TempDir, Store) {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        (dir, store)
    }

    fn create_task(store: &Store, p: &str, subject: &str) -> TaskView {
        store
            .task_create(p, subject, "", None, None, None, None)
            .unwrap()
    }

    #[test]
    fn project_create_and_list() {
        let (_dir, store) = setup();
        assert!(store.project_list().unwrap().is_empty());
        store.project_create("beta").unwrap();
        store.project_create("alpha").unwrap();
        let names: Vec<_> = store
            .project_list()
            .unwrap()
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert_eq!(names, ["alpha", "beta"]);
        assert!(matches!(
            store.project_create("alpha"),
            Err(StoreError::ProjectExists(_))
        ));
    }

    #[test]
    fn project_page_legacy_read_and_update_roundtrip() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "не трогать");
        let meta_path = dir.path().join("p/project.json");
        let tasks_path = dir.path().join("p/tasks.json");
        let meta_before = fs::read(&meta_path).unwrap();
        let tasks_before = fs::read(&tasks_path).unwrap();

        let legacy = store.project_get("p").unwrap();
        assert_eq!(legacy.name, "p");
        assert_eq!(legacy.description, "");
        assert_eq!(legacy.links, Vec::<String>::new());
        assert_eq!(legacy.about, "");
        assert_eq!(legacy.updated_at, None);
        assert_eq!(legacy.author, None);
        assert_eq!(fs::read(&meta_path).unwrap(), meta_before);
        assert!(!dir.path().join("p/ABOUT.md").exists());

        let page = store
            .project_update(
                "p",
                "  manager-a  ",
                Some("Короткое описание"),
                Some(vec!["https://example.com/docs".into()]),
                Some("# Цели\r\n\r\n- первая\r\n- вторая"),
            )
            .unwrap();
        assert_eq!(page.description, "Короткое описание");
        assert_eq!(page.links, ["https://example.com/docs"]);
        assert_eq!(page.about, "# Цели\n\n- первая\n- вторая\n");
        assert_eq!(page.author.as_deref(), Some("manager-a"));
        assert!(page.updated_at.is_some());
        assert_eq!(store.project_get("p").unwrap().about, page.about);
        assert_eq!(fs::read(&tasks_path).unwrap(), tasks_before);
        let about = fs::read(dir.path().join("p/ABOUT.md")).unwrap();
        assert!(!about.starts_with(b"\xef\xbb\xbf"));
        assert!(!about.contains(&b'\r'));
        let listed = serde_json::to_value(store.project_list().unwrap()).unwrap();
        assert_eq!(
            listed[0].as_object().unwrap().keys().collect::<Vec<_>>(),
            ["created_at", "name"]
        );
    }

    #[test]
    fn project_page_noop_and_validation_do_not_mutate_files() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        store
            .project_update(
                "p",
                "manager-a",
                Some("d"),
                Some(vec!["https://example.com".into()]),
                Some("# About"),
            )
            .unwrap();
        let before = store.project_get("p").unwrap();
        let meta_path = dir.path().join("p/project.json");
        let about_path = dir.path().join("p/ABOUT.md");
        let meta_before = fs::read(&meta_path).unwrap();
        let about_before = fs::read(&about_path).unwrap();
        let same = store
            .project_update(
                "p",
                "another-author",
                Some("d"),
                Some(vec!["https://example.com".into()]),
                Some("# About\n"),
            )
            .unwrap();
        assert_eq!(same.updated_at, before.updated_at);
        assert_eq!(same.author, before.author);
        assert_eq!(fs::read(&meta_path).unwrap(), meta_before);
        assert_eq!(fs::read(&about_path).unwrap(), about_before);

        assert_eq!(
            store
                .project_update("p", " ", Some("changed"), None, None)
                .unwrap_err()
                .to_string(),
            "project author must not be empty"
        );
        assert_eq!(
            store
                .project_update(
                    "p",
                    "m",
                    None,
                    Some(vec!["file:///etc/passwd".into()]),
                    None
                )
                .unwrap_err()
                .to_string(),
            "invalid project link: 'file:///etc/passwd' (allowed: absolute http:// or https:// URL)"
        );
        assert_eq!(fs::read(&meta_path).unwrap(), meta_before);
        assert_eq!(fs::read(&about_path).unwrap(), about_before);
    }

    #[test]
    fn invalid_project_names_rejected() {
        let (_dir, store) = setup();
        for name in ["", "..", ".", "a/b", "a\\b", "c:d", "x*", "name.", "a b "] {
            assert!(
                matches!(
                    store.project_create(name),
                    Err(StoreError::InvalidProjectName(_))
                ),
                "name {name:?} should be rejected"
            );
        }
        assert_eq!(
            StoreError::ProjectNotFound {
                name: "ghost".into(),
                data_dir: "C:\\cwd\\data".into()
            }
            .to_string(),
            "project 'ghost' not found in data dir 'C:\\cwd\\data' (set --data-dir <path> or \
             TASKCRAFT_DATA_DIR; list projects: taskcraft-cli project list)"
        );
    }

    /// DEF-4/#60: a missing project must name the data dir that was actually searched
    /// (absolute, so a relative default `data` is not mistaken for «nowhere»).
    #[test]
    fn project_not_found_names_the_data_dir_and_the_hint() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("no-such-data");
        let store = Store::new(&root);
        let err = store.task_list("taskcraft", None, None, None).unwrap_err();
        let text = err.to_string();
        assert!(
            text.starts_with(&format!(
                "project 'taskcraft' not found in data dir '{}'",
                root.display()
            )),
            "{text}"
        );
        assert!(text.contains("--data-dir <path>"), "{text}");
        assert!(text.contains("TASKCRAFT_DATA_DIR"), "{text}");
        assert!(text.contains("taskcraft-cli project list"), "{text}");
        // Read paths only: the lookup behaviour itself is unchanged (no dir created).
        assert!(!root.exists(), "lookup must not create the data dir");
        // A project that does exist in the same store is still found.
        store.project_create("taskcraft").unwrap();
        assert!(store.task_list("taskcraft", None, None, None).is_ok());
    }

    #[test]
    fn task_create_defaults_and_fields() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        let v = store
            .task_create("p", "Схема хранения", "desc", None, None, None, None)
            .unwrap();
        assert_eq!(v.task.id, 1);
        assert_eq!(v.task.project, "p");
        assert_eq!(v.task.subject, "Схема хранения");
        assert_eq!(v.task.status, Status::Pending);
        assert_eq!(v.task.owner, None);
        assert_eq!(v.task.blocked_by, Vec::<u64>::new());
        assert_eq!(v.blocks, Vec::<u64>::new());
        assert!(v.task.created_at.ends_with('Z'));
        let v2 = create_task(&store, "p", "second");
        assert_eq!(v2.task.id, 2);
    }

    #[test]
    fn create_subtask_checks_the_tree_before_allocating_an_id() {
        let (root, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "parent");
        create_task(&store, "p", "removed");
        store
            .task_update("p", 2, None, None, None, Some("deleted"), None, None, None)
            .unwrap();
        let create = |id| {
            store.task_create_with_parent(
                "p",
                "child",
                "",
                None,
                None,
                None,
                None,
                Some("development"),
                Some(id),
            )
        };
        let bytes = || fs::read(root.path().join("p/tasks.json")).unwrap();
        let before = bytes();
        for invalid in [2, 3, 99] {
            assert!(create(invalid).is_err());
            assert_eq!(bytes(), before);
        }
        let child = create(1).unwrap();
        assert_eq!(child.task.id, 3);
        assert!(child.task.blocked_by.is_empty());
        assert_eq!(child.parent, Some(1));
        assert_eq!(store.task_get("p", 3).unwrap().parent, Some(1));
        let list = store.board_snapshot("p").unwrap();
        assert!(list["tasks"][0].get("parent").is_none());
        assert_eq!(list["tasks"][1]["parent"], 1);
    }

    #[test]
    fn status_rules() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        for s in [
            "backlog",
            "refinement",
            "pending",
            "in_progress",
            "testing",
            "blocked",
            "completed",
        ] {
            let v = store
                .task_create("p", "t", "", Some(s), None, None, None)
                .unwrap();
            assert_eq!(v.task.status.as_str(), s);
        }
        assert!(matches!(
            store.task_create("p", "t", "", Some("deleted"), None, None, None),
            Err(StoreError::DeletedOnCreate)
        ));
        assert_eq!(
            store
                .task_create("p", "t", "", Some("done"), None, None, None)
                .unwrap_err()
                .to_string(),
            "invalid status: 'done' (allowed: backlog, refinement, pending, in_progress, review, testing, blocked, completed, deleted)"
        );
        assert_eq!(
            store
                .task_create("p", "  ", "", None, None, None, None)
                .unwrap_err()
                .to_string(),
            "task subject must not be empty"
        );
    }

    // #114: subject persists in tasks.json; comment-sized cap as #98.
    #[test]
    fn subject_is_bounded() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        store
            .task_create("p", "ok", "", None, None, None, None)
            .unwrap();
        let path = dir.path().join("p/tasks.json");
        let before = std::fs::read(&path).unwrap();
        let big = "x".repeat(MAX_COMMENT_BYTES + 1);
        let err = store
            .task_create("p", &big, "", None, None, None, None)
            .unwrap_err();
        assert!(err.to_string().contains("subject"), "{err}");
        let err = store
            .task_update("p", 1, Some(&big), None, None, None, None, None, None)
            .unwrap_err();
        assert!(err.to_string().contains("subject"), "{err}");
        assert_eq!(before, std::fs::read(&path).unwrap());
        // A subject exactly at the limit is accepted on create and update.
        let at_limit = "x".repeat(MAX_COMMENT_BYTES);
        let created = store
            .task_create("p", &at_limit, "", None, None, None, None)
            .unwrap();
        assert_eq!(created.task.subject.len(), MAX_COMMENT_BYTES);
        store
            .task_update("p", 1, Some(&at_limit), None, None, None, None, None, None)
            .unwrap();
        assert_eq!(
            store.task_get("p", 1).unwrap().task.subject.len(),
            MAX_COMMENT_BYTES
        );
    }

    #[test]
    fn blocked_by_validation_and_blocks() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "a"); // 1
        create_task(&store, "p", "b"); // 2
        // sorted + deduped
        let v = store
            .task_create("p", "c", "", None, None, None, Some(vec![2, 1, 2]))
            .unwrap();
        assert_eq!(v.task.blocked_by, [1, 2]);
        assert_eq!(store.task_get("p", 1).unwrap().blocks, [3]);
        assert_eq!(store.task_get("p", 2).unwrap().blocks, [3]);
        // self-block
        assert!(matches!(
            store.task_update("p", 1, None, None, None, None, None, None, Some(vec![1])),
            Err(StoreError::SelfBlock(1))
        ));
        // missing referent
        assert!(matches!(
            store.task_create("p", "d", "", None, None, None, Some(vec![99])),
            Err(StoreError::BlockedByNotFound(99, _))
        ));
        // deleted referent
        store
            .task_update("p", 2, None, None, None, Some("deleted"), None, None, None)
            .unwrap();
        assert!(matches!(
            store.task_create("p", "e", "", None, None, None, Some(vec![2])),
            Err(StoreError::BlockedByDeleted(2))
        ));
    }

    #[test]
    fn batch_views_match_individual_reads_with_filters_and_legacy_dependencies() {
        let (root, store) = setup();
        store.project_create("p").unwrap();
        let dir = root.path().join("p");
        let mut data = store.load_tasks(&dir, "p").unwrap();
        let row = |id, status, dependencies| {
            new_task(
                id,
                "p",
                "task",
                "",
                status,
                WorkType::General,
                Priority::default(),
                None,
                dependencies,
                now(),
            )
        };
        // Older files may contain repeated edges, sparse or duplicate ids,
        // and references that would no longer pass write-time validation.
        data.tasks = vec![
            row(90, Status::Deleted, vec![5, 8, 5, u64::MAX]),
            row(5, Status::Pending, vec![8]),
            row(8, Status::Blocked, vec![5, 5, 8]),
            row(11, Status::Completed, vec![5, 5]),
            row(11, Status::Completed, vec![8, 5]),
            row(5, Status::Pending, vec![90]),
            row(4000, Status::Backlog, Vec::new()),
        ];
        data.next_id = 4001;
        data.tasks[1].owner = Some("alice".into());
        data.tasks[1].priority = Priority::High;
        data.work.parents.insert(8, 5);
        data.work.jira.insert(
            8,
            jira::JiraSnapshot {
                base_url: "https://jira.example.test".into(),
                key: "TASK-8".into(),
                summary: "Source summary".into(),
                status: "Open".into(),
            },
        );
        write_json_atomic(&dir, "tasks.json", &data).unwrap();
        let before = fs::read(dir.join("tasks.json")).unwrap();
        let data = store.load_tasks(&dir, "p").unwrap();
        let reference: Vec<_> = data
            .tasks
            .iter()
            .filter(|t| t.status != Status::Deleted)
            .map(|task| store.view(&data, task))
            .collect();
        let expected = serde_json::to_value(&reference).unwrap();
        let listed = store.task_list("p", None, None, None).unwrap();
        assert_eq!(serde_json::to_value(&listed).unwrap(), expected);
        assert_eq!(store.board_snapshot("p").unwrap()["tasks"], expected);
        assert_eq!(listed[0].blocks, [8, 11, 11, 90]);
        assert_eq!(listed[1].blocks, listed[0].blocks);
        assert_eq!(listed[2].blocks, [5, 8, 11, 90]);
        assert!(listed.last().unwrap().blocks.is_empty());
        let filtered = store
            .task_list("p", Some("pending"), Some("alice"), Some("high"))
            .unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].blocks, listed[0].blocks);
        let deleted = store.task_list("p", Some("deleted"), None, None).unwrap();
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted[0].blocks, [5]);
        assert_eq!(fs::read(dir.join("tasks.json")).unwrap(), before);
    }

    #[test]
    fn batch_views_recompute_blocks_on_each_snapshot() {
        let (_root, store) = setup();
        store.project_create("p").unwrap();
        assert!(store.task_list("p", None, None, None).unwrap().is_empty());
        create_task(&store, "p", "blocker");
        store
            .task_create("p", "dependent", "", None, None, None, Some(vec![1]))
            .unwrap();
        let check = |expected: &[u64]| {
            let list = store.task_list("p", None, None, None).unwrap();
            assert_eq!(list[0].blocks, expected);
            assert_eq!(list[0].blocks, store.task_get("p", 1).unwrap().blocks);
            assert_eq!(
                store.board_snapshot("p").unwrap()["tasks"][0]["blocks"],
                serde_json::json!(expected)
            );
        };
        check(&[2]);
        store
            .task_update("p", 2, None, None, None, None, None, None, Some(vec![]))
            .unwrap();
        check(&[]);
    }

    #[test]
    fn delete_cleans_blocked_by_and_hides_from_list() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "a"); // 1
        store
            .task_create("p", "b", "", None, None, None, Some(vec![1]))
            .unwrap(); // 2 blocked_by [1]
        store
            .task_update("p", 1, None, None, None, Some("deleted"), None, None, None)
            .unwrap();
        assert_eq!(
            store.task_get("p", 2).unwrap().task.blocked_by,
            Vec::<u64>::new()
        );
        // deleted hidden by default, visible via task_get and explicit filter
        let list = store.task_list("p", None, None, None).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].task.id, 2);
        assert_eq!(store.task_get("p", 1).unwrap().task.status, Status::Deleted);
        let deleted = store.task_list("p", Some("deleted"), None, None).unwrap();
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted[0].task.id, 1);
        // ids are never reused
        let v = create_task(&store, "p", "c");
        assert_eq!(v.task.id, 3);
    }

    #[test]
    fn update_semantics() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        store
            .task_create("p", "t", "d", None, None, Some("analyst".into()), None)
            .unwrap();
        // owner null clears
        let v = store
            .task_update("p", 1, None, None, None, None, None, Some(None), None)
            .unwrap();
        assert_eq!(v.task.owner, None);
        // description "" clears
        let v = store
            .task_update("p", 1, None, Some(""), None, None, None, None, None)
            .unwrap();
        assert_eq!(v.task.description, "");
        // no-op: updated_at unchanged, file bytes unchanged
        let before = fs::read(_dir.path().join("p/tasks.json")).unwrap();
        let ts_before = store.task_get("p", 1).unwrap().task.updated_at;
        let v = store
            .task_update("p", 1, None, None, None, None, None, None, None)
            .unwrap();
        assert_eq!(v.task.updated_at, ts_before);
        assert_eq!(fs::read(_dir.path().join("p/tasks.json")).unwrap(), before);
        // missing task
        assert_eq!(
            store
                .task_update("p", 42, Some("x"), None, None, None, None, None, None)
                .unwrap_err()
                .to_string(),
            "task not found: #42 in project 'p'"
        );
        // owner filter
        store
            .task_update(
                "p",
                1,
                None,
                None,
                None,
                None,
                None,
                Some(Some("dev".into())),
                None,
            )
            .unwrap();
        create_task(&store, "p", "other");
        assert_eq!(
            store.task_list("p", None, Some("dev"), None).unwrap().len(),
            1
        );
        assert_eq!(
            store
                .task_list("p", None, Some("nobody"), None)
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn journal_markdown_append_and_read() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        assert!(store.journal_read("p", None).unwrap().is_empty());
        store
            .journal_append("p", "первая запись", Some("analyst"))
            .unwrap();
        store
            .journal_append("p", "многострочная\nвторая строка", None)
            .unwrap();
        store.journal_append("p", "третья", Some("dev")).unwrap();
        let all = store.journal_read("p", None).unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].author.as_deref(), Some("analyst"));
        assert_eq!(all[0].text, "первая запись");
        assert_eq!(all[1].author, None);
        assert_eq!(all[1].text, "многострочная\nвторая строка");
        let last2 = store.journal_read("p", Some(2)).unwrap();
        assert_eq!(last2[0].text, "многострочная\nвторая строка");
        assert_eq!(last2[1].text, "третья");
        // append-only: earlier bytes preserved
        let path = dir.path().join("p/JOURNAL.md");
        let prefix = fs::read(&path).unwrap();
        store.journal_append("p", "четвёртая", None).unwrap();
        let after = fs::read(&path).unwrap();
        assert!(after.starts_with(&prefix));
        let text = String::from_utf8(after).unwrap();
        assert!(text.contains(" — analyst"));
        assert!(!text.contains('\r'));
        assert!(matches!(
            store.journal_append("p", " ", None),
            Err(StoreError::EmptyJournalText)
        ));
    }

    #[test]
    fn journal_parser_accepts_dash_and_ignores_preamble() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        fs::write(
            dir.path().join("p/JOURNAL.md"),
            "# шапка файла\n\n## 2026-11-29T12:00:00Z - dev\n\nтело\n\n## 2026-11-29T12:01:00Z — analyst\n\nещё\n\n",
        )
        .unwrap();
        let entries = store.journal_read("p", None).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].author.as_deref(), Some("dev"));
        assert_eq!(entries[0].text, "тело");
        assert_eq!(entries[1].author.as_deref(), Some("analyst"));
    }

    #[test]
    fn persistence_and_project_truth() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        store
            .task_create(
                "p",
                "Задача",
                "описание",
                Some("in_progress"),
                None,
                Some("dev".into()),
                None,
            )
            .unwrap();
        store.journal_append("p", "запись", None).unwrap();
        let reopened = Store::new(dir.path());
        let v = reopened.task_get("p", 1).unwrap();
        assert_eq!(v.task.subject, "Задача");
        assert_eq!(v.task.status, Status::InProgress);
        assert_eq!(reopened.journal_read("p", None).unwrap().len(), 1);
        // stored project field is advisory: directory name wins on read
        let path = dir.path().join("p/tasks.json");
        let mut data: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        data["tasks"][0]["project"] = serde_json::json!("wrong");
        fs::write(&path, serde_json::to_string_pretty(&data).unwrap()).unwrap();
        assert_eq!(reopened.task_get("p", 1).unwrap().task.project, "p");
    }

    #[test]
    fn file_format_lf_indent_no_bom() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        store
            .task_create("p", "Кириллица", "", None, None, None, None)
            .unwrap();
        let bytes = fs::read(dir.path().join("p/tasks.json")).unwrap();
        assert_ne!(&bytes[..3], b"\xef\xbb\xbf");
        let text = String::from_utf8(bytes).unwrap();
        assert!(!text.contains('\r'));
        assert!(text.ends_with('\n'));
        assert!(text.contains("\n  \"next_id\": 2"));
        assert!(text.contains("\"subject\": \"Кириллица\""));
        // file key order: project, next_id, tasks; task key order: id, project, subject
        let file_proj = text.find("\"project\"").unwrap();
        let next_id = text.find("\"next_id\"").unwrap();
        let tasks_pos = text.find("\"tasks\"").unwrap();
        assert!(file_proj < next_id && next_id < tasks_pos);
        let id_pos = text[tasks_pos..].find("\"id\"").unwrap();
        let proj_pos = text[tasks_pos..].find("\"project\"").unwrap();
        let subj_pos = text[tasks_pos..].find("\"subject\"").unwrap();
        assert!(id_pos < proj_pos && proj_pos < subj_pos);
    }

    #[test]
    fn corrupt_tasks_json_error_and_file_untouched() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "t");
        let path = dir.path().join("p/tasks.json");
        let broken = b"{ not json at all".to_vec();
        fs::write(&path, &broken).unwrap();
        let err = store.task_list("p", None, None, None).unwrap_err();
        assert!(err.to_string().starts_with("corrupt file: "), "{err}");
        assert!(matches!(
            store.task_create("p", "x", "", None, None, None, None),
            Err(StoreError::Corrupt(_))
        ));
        assert_eq!(fs::read(&path).unwrap(), broken);
    }

    #[test]
    fn corrupt_error_uses_absolute_path_for_relative_data_dir() {
        let relative = Path::new("relative-project/tasks.json");
        let absolute = std::path::absolute(relative).unwrap();
        let err = corrupt(relative, "bad json").to_string();
        assert_eq!(
            err,
            format!("corrupt file: {} — bad json", absolute.display())
        );
    }

    #[test]
    fn lock_released_after_write_and_busy_timeout() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "t");
        assert!(!dir.path().join("p/tasks.json.lock").exists());
        // a fresh foreign lock makes writes time out with the exact message
        let lock = dir.path().join("p/tasks.json.lock");
        fs::write(&lock, "pid=99999 time=now").unwrap();
        let err = store
            .task_create("p", "x", "", None, None, None, None)
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "storage busy: lock timeout in {}\\",
                dir.path().join("p").display()
            )
        );
        fs::remove_file(&lock).unwrap();
    }

    #[test]
    fn newer_schema_version_is_refused_without_silent_field_loss() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "t");
        let path = dir.path().join("p/tasks.json");
        // The current binary stamps its schema version on every save.
        let stamped: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(stamped["schema_version"], TASKS_SCHEMA_VERSION);
        // Simulate a file written by a newer binary: bumped version + a field
        // this binary does not know about.
        let mut newer = stamped.clone();
        newer["schema_version"] = serde_json::json!(TASKS_SCHEMA_VERSION + 1);
        newer["future_field"] = serde_json::json!({"keep": true});
        fs::write(&path, serde_json::to_vec_pretty(&newer).unwrap()).unwrap();
        let before = fs::read(&path).unwrap();
        let err = store.task_get("p", 1).unwrap_err();
        assert!(matches!(err, StoreError::SchemaTooNew(..)), "{err}");
        // A write attempt must fail without dropping the newer fields.
        assert!(
            store
                .task_update("p", 1, Some("X"), None, None, None, None, None, None)
                .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        // A legacy file without the version still reads as before.
        let mut legacy = stamped;
        legacy.as_object_mut().unwrap().remove("schema_version");
        fs::write(&path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();
        store.task_get("p", 1).unwrap();
    }

    #[test]
    fn concurrent_threads_get_unique_ids() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        let root = dir.path().to_path_buf();
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let root = root.clone();
                std::thread::spawn(move || {
                    Store::new(root)
                        .task_create("p", &format!("task {i}"), "", None, None, None, None)
                        .unwrap()
                        .task
                        .id
                })
            })
            .collect();
        let mut ids: Vec<u64> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        ids.sort_unstable();
        assert_eq!(ids, (1..=8).collect::<Vec<u64>>());
        assert_eq!(store.task_list("p", None, None, None).unwrap().len(), 8);
    }

    #[test]
    fn project_isolation() {
        let (_dir, store) = setup();
        store.project_create("a").unwrap();
        store.project_create("b").unwrap();
        create_task(&store, "a", "only-a");
        let b = store.task_list("b", None, None, None).unwrap();
        assert!(b.is_empty());
        assert_eq!(store.task_list("a", None, None, None).unwrap().len(), 1);
        assert_eq!(store.project_list().unwrap().len(), 2);
    }

    #[test]
    fn testing_status_create_update_list() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        let v = store
            .task_create("p", "t", "", Some("testing"), None, None, None)
            .unwrap();
        assert_eq!(v.task.status, Status::Testing);
        assert_eq!(v.task.status.as_str(), "testing");
        // update into and out of testing
        create_task(&store, "p", "u"); // 2, pending
        let v = store
            .task_update("p", 2, None, None, None, Some("testing"), None, None, None)
            .unwrap();
        assert_eq!(v.task.status, Status::Testing);
        let v = store
            .task_update(
                "p",
                2,
                None,
                None,
                None,
                Some("completed"),
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(v.task.status, Status::Completed);
        // list filter
        let list = store.task_list("p", Some("testing"), None, None).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].task.id, 1);
    }

    #[test]
    fn priority_default_and_explicit_create() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        let v = create_task(&store, "p", "default");
        assert_eq!(v.task.priority, Priority::Medium);
        for p in ["low", "medium", "high", "critical"] {
            let v = store
                .task_create("p", "t", "", None, Some(p), None, None)
                .unwrap();
            assert_eq!(v.task.priority.as_str(), p);
        }
        assert_eq!(
            store
                .task_create("p", "t", "", None, Some("urgent"), None, None)
                .unwrap_err()
                .to_string(),
            "invalid priority: 'urgent' (allowed: low, medium, high, critical)"
        );
    }

    #[test]
    fn priority_update_and_noop() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "t"); // 1, medium
        let path = _dir.path().join("p/tasks.json");
        let ts_before = store.task_get("p", 1).unwrap().task.updated_at;
        let before = fs::read(&path).unwrap();
        // same value → no-op: file bytes and updated_at unchanged
        let v = store
            .task_update("p", 1, None, None, None, None, Some("medium"), None, None)
            .unwrap();
        assert_eq!(v.task.priority, Priority::Medium);
        assert_eq!(v.task.updated_at, ts_before);
        assert_eq!(fs::read(&path).unwrap(), before);
        // change → new value persisted
        let v = store
            .task_update("p", 1, None, None, None, None, Some("critical"), None, None)
            .unwrap();
        assert_eq!(v.task.priority, Priority::Critical);
        assert!(fs::read(&path).unwrap() != before);
        // absent priority → unchanged
        let v = store
            .task_update("p", 1, Some("t2"), None, None, None, None, None, None)
            .unwrap();
        assert_eq!(v.task.priority, Priority::Critical);
        assert_eq!(
            store
                .task_update("p", 1, None, None, None, None, Some("urgent"), None, None)
                .unwrap_err()
                .to_string(),
            "invalid priority: 'urgent' (allowed: low, medium, high, critical)"
        );
    }

    #[test]
    fn priority_filter_and_combinations() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        store
            .task_create("p", "a", "", None, Some("high"), Some("dev".into()), None)
            .unwrap(); // 1
        store
            .task_create("p", "b", "", None, Some("low"), Some("dev".into()), None)
            .unwrap(); // 2
        store
            .task_create("p", "c", "", None, Some("high"), None, None)
            .unwrap(); // 3
        create_task(&store, "p", "d"); // 4, medium
        let ids = |list: Vec<TaskView>| list.iter().map(|v| v.task.id).collect::<Vec<_>>();
        assert_eq!(
            ids(store.task_list("p", None, None, Some("high")).unwrap()),
            [1, 3]
        );
        // combined with status and owner filters (AND)
        assert_eq!(
            ids(store
                .task_list("p", Some("pending"), Some("dev"), Some("high"))
                .unwrap()),
            [1]
        );
        assert!(
            store
                .task_list("p", None, None, Some("critical"))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .task_list("p", None, None, Some("urgent"))
                .unwrap_err()
                .to_string(),
            "invalid priority: 'urgent' (allowed: low, medium, high, critical)"
        );
    }

    #[test]
    fn old_file_without_priority_reads_as_medium() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        // v0.1 file: no priority key at all
        fs::write(
            dir.path().join("p/tasks.json"),
            "{\"project\":\"p\",\"next_id\":2,\"tasks\":[{\"id\":1,\"project\":\"p\",\
             \"subject\":\"старая\",\"description\":\"\",\"status\":\"pending\",\"owner\":null,\
             \"blocked_by\":[],\"created_at\":\"2026-11-29T12:00:00Z\",\
             \"updated_at\":\"2026-11-29T12:00:00Z\"}]}\n",
        )
        .unwrap();
        let v = store.task_get("p", 1).unwrap();
        assert_eq!(v.task.priority, Priority::Medium);
        assert_eq!(
            store
                .task_list("p", None, None, Some("medium"))
                .unwrap()
                .len(),
            1
        );
        // a write persists the field explicitly; reopen reads it back
        store
            .task_update("p", 1, None, None, None, None, Some("high"), None, None)
            .unwrap();
        let text = fs::read_to_string(dir.path().join("p/tasks.json")).unwrap();
        assert!(text.contains("\"priority\": \"high\""));
        let reopened = Store::new(dir.path());
        assert_eq!(
            reopened.task_get("p", 1).unwrap().task.priority,
            Priority::High
        );
    }

    #[test]
    fn result_create_default_empty_and_key_order() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        let v = create_task(&store, "p", "t");
        assert_eq!(v.task.result, "");
        // key order is part of the file format: result strictly after description
        let text = fs::read_to_string(_dir.path().join("p/tasks.json")).unwrap();
        let d = text.find("\"description\"").unwrap();
        let r = text.find("\"result\"").unwrap();
        let s = text.find("\"status\"").unwrap();
        assert!(d < r && r < s, "key order violated: {text}");
    }

    #[test]
    fn result_update_set_bump_and_persist() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "t"); // 1
        let path = _dir.path().join("p/tasks.json");
        let before = store.task_get("p", 1).unwrap().task.updated_at;
        // now() has second resolution — cross a second boundary to assert the bump
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let v = store
            .task_update(
                "p",
                1,
                None,
                None,
                Some("итог: src/store.rs, cargo test"),
                None,
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(v.task.result, "итог: src/store.rs, cargo test");
        assert!(
            v.task.updated_at > before,
            "updated_at must bump on result change"
        );
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"result\": \"итог: src/store.rs, cargo test\""));
        let reopened = Store::new(_dir.path());
        assert_eq!(
            reopened.task_get("p", 1).unwrap().task.result,
            "итог: src/store.rs, cargo test"
        );
    }

    #[test]
    fn result_update_absent_unchanged_and_clear() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "t"); // 1
        store
            .task_update("p", 1, None, None, Some("итог"), None, None, None, None)
            .unwrap();
        let path = _dir.path().join("p/tasks.json");
        let bytes = fs::read(&path).unwrap();
        // absent result in a full no-op update → file bytes untouched
        let v = store
            .task_update("p", 1, None, None, None, None, None, None, None)
            .unwrap();
        assert_eq!(v.task.result, "итог");
        assert_eq!(fs::read(&path).unwrap(), bytes);
        // "" clears
        let v = store
            .task_update("p", 1, None, None, Some(""), None, None, None, None)
            .unwrap();
        assert_eq!(v.task.result, "");
        assert!(fs::read(&path).unwrap() != bytes);
        // absent after clear keeps ""
        let v = store
            .task_update("p", 1, Some("t2"), None, None, None, None, None, None)
            .unwrap();
        assert_eq!(v.task.result, "");
    }

    #[test]
    fn result_update_equal_value_is_noop() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "t"); // 1
        store
            .task_update("p", 1, None, None, Some("итог"), None, None, None, None)
            .unwrap();
        let path = _dir.path().join("p/tasks.json");
        let ts = store.task_get("p", 1).unwrap().task.updated_at;
        let bytes = fs::read(&path).unwrap();
        let v = store
            .task_update("p", 1, None, None, Some("итог"), None, None, None, None)
            .unwrap();
        assert_eq!(v.task.updated_at, ts);
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn old_file_without_result_reads_empty_and_write_adds_to_all() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        // v0.2 file: two tasks, no result key at all
        fs::write(
            dir.path().join("p/tasks.json"),
            "{\"project\":\"p\",\"next_id\":3,\"tasks\":[\
             {\"id\":1,\"project\":\"p\",\"subject\":\"старая\",\"description\":\"описание\",\"status\":\"pending\",\"priority\":\"high\",\"owner\":null,\"blocked_by\":[],\"created_at\":\"2026-11-29T12:00:00Z\",\"updated_at\":\"2026-11-29T12:00:00Z\"},\
             {\"id\":2,\"project\":\"p\",\"subject\":\"ещё\",\"description\":\"\",\"status\":\"completed\",\"priority\":\"low\",\"owner\":\"dev\",\"blocked_by\":[1],\"created_at\":\"2026-11-29T12:00:00Z\",\"updated_at\":\"2026-11-29T12:00:00Z\"}]}\n",
        )
        .unwrap();
        assert_eq!(store.task_get("p", 1).unwrap().task.result, "");
        assert_eq!(store.task_get("p", 2).unwrap().task.result, "");
        // any write persists result on ALL tasks; key order; no field loss
        store
            .task_update("p", 1, None, None, Some("итог"), None, None, None, None)
            .unwrap();
        let text = fs::read_to_string(dir.path().join("p/tasks.json")).unwrap();
        assert_eq!(text.matches("\"result\"").count(), 2);
        for seg in text.split("\"id\":").skip(1) {
            let d = seg.find("\"description\"").unwrap();
            let r = seg.find("\"result\"").unwrap();
            let s = seg.find("\"status\"").unwrap();
            assert!(d < r && r < s, "key order violated: {seg}");
        }
        let reopened = Store::new(dir.path());
        let t1 = reopened.task_get("p", 1).unwrap();
        let t2 = reopened.task_get("p", 2).unwrap();
        assert_eq!(t1.task.result, "итог");
        assert_eq!(t2.task.result, "");
        assert_eq!(t1.task.subject, "старая");
        assert_eq!(t1.task.description, "описание");
        assert_eq!(t1.task.priority, Priority::High);
        assert_eq!(t2.task.owner.as_deref(), Some("dev"));
        assert_eq!(t2.task.blocked_by, vec![1]);
        assert_eq!(t2.task.status, Status::Completed);
    }

    #[test]
    fn old_file_without_human_accepted_reads_false_and_not_rewritten() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        // v0.3 file: no human_accepted key at all
        let path = dir.path().join("p/tasks.json");
        fs::write(
            &path,
            "{\"project\":\"p\",\"next_id\":2,\"tasks\":[{\"id\":1,\"project\":\"p\",\
             \"subject\":\"старая\",\"description\":\"\",\"result\":\"\",\"status\":\"completed\",\
             \"priority\":\"high\",\"owner\":null,\"blocked_by\":[],\
             \"created_at\":\"2026-11-29T12:00:00Z\",\"updated_at\":\"2026-11-29T12:00:00Z\"}]}\n",
        )
        .unwrap();
        let before = fs::read(&path).unwrap();
        let v = store.task_get("p", 1).unwrap();
        assert!(!v.task.human_accepted);
        let list = store.task_list("p", None, None, None).unwrap();
        assert!(!list[0].task.human_accepted);
        // reads never rewrite the file: bytes (hence sha256) identical before/after
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn write_adds_human_accepted_to_all_tasks_with_key_order() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        // v0.3 fixture: two tasks without the field, different statuses/owners
        fs::write(
            dir.path().join("p/tasks.json"),
            "{\"project\":\"p\",\"next_id\":3,\"tasks\":[\
             {\"id\":1,\"project\":\"p\",\"subject\":\"старая\",\"description\":\"описание\",\"result\":\"\",\"status\":\"pending\",\"priority\":\"high\",\"owner\":null,\"blocked_by\":[],\"created_at\":\"2026-11-29T12:00:00Z\",\"updated_at\":\"2026-11-29T12:00:00Z\"},\
             {\"id\":2,\"project\":\"p\",\"subject\":\"вторая\",\"description\":\"\",\"result\":\"итог\",\"status\":\"completed\",\"priority\":\"low\",\"owner\":\"dev\",\"blocked_by\":[1],\"created_at\":\"2026-11-29T12:00:00Z\",\"updated_at\":\"2026-11-29T12:00:00Z\"}]}\n",
        )
        .unwrap();
        // any write persists human_accepted on ALL tasks
        store
            .task_update("p", 1, Some("старая2"), None, None, None, None, None, None)
            .unwrap();
        let text = fs::read_to_string(dir.path().join("p/tasks.json")).unwrap();
        assert_eq!(text.matches("\"human_accepted\"").count(), 2);
        // key order is part of the file format: after priority, before owner
        for seg in text.split("\"id\":").skip(1) {
            let p = seg.find("\"priority\"").unwrap();
            let h = seg.find("\"human_accepted\"").unwrap();
            let o = seg.find("\"owner\"").unwrap();
            assert!(p < h && h < o, "key order violated: {seg}");
        }
        // no field loss on the untouched task
        let reopened = Store::new(dir.path());
        let t2 = reopened.task_get("p", 2).unwrap();
        assert!(!t2.task.human_accepted);
        assert_eq!(t2.task.subject, "вторая");
        assert_eq!(t2.task.result, "итог");
        assert_eq!(t2.task.status, Status::Completed);
        assert_eq!(t2.task.priority, Priority::Low);
        assert_eq!(t2.task.owner.as_deref(), Some("dev"));
        assert_eq!(t2.task.blocked_by, vec![1]);
        assert_eq!(t2.task.updated_at, "2026-11-29T12:00:00Z");
    }

    #[test]
    fn task_set_human_accepted_set_unset_noop() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        store
            .task_create("p", "t", "", Some("completed"), None, None, None)
            .unwrap();
        let path = _dir.path().join("p/tasks.json");
        let ts0 = store.task_get("p", 1).unwrap().task.updated_at;
        let bytes0 = fs::read(&path).unwrap();
        // cross a second boundary so an erroneous bump is observable on the no-op
        std::thread::sleep(std::time::Duration::from_millis(1100));
        // no-op (false == false): updated_at and file bytes untouched
        let v = store.task_set_human_accepted("p", 1, false).unwrap();
        assert!(!v.task.human_accepted);
        assert_eq!(v.task.updated_at, ts0);
        assert_eq!(fs::read(&path).unwrap(), bytes0);
        // set → true; updated_at bumps (now() has second resolution)
        let v = store.task_set_human_accepted("p", 1, true).unwrap();
        assert!(v.task.human_accepted);
        assert!(
            v.task.updated_at > ts0,
            "updated_at must bump on real change"
        );
        let ts1 = v.task.updated_at.clone();
        let bytes1 = fs::read(&path).unwrap();
        // persisted
        assert!(
            Store::new(_dir.path())
                .task_get("p", 1)
                .unwrap()
                .task
                .human_accepted
        );
        // cross the boundary again so an erroneous bump is observable on the second no-op
        std::thread::sleep(std::time::Duration::from_millis(1100));
        // no-op (true == true): updated_at and file bytes untouched
        let v = store.task_set_human_accepted("p", 1, true).unwrap();
        assert_eq!(v.task.updated_at, ts1);
        assert_eq!(fs::read(&path).unwrap(), bytes1);
        // unset → false, persisted
        let v = store.task_set_human_accepted("p", 1, false).unwrap();
        assert!(!v.task.human_accepted);
        assert!(fs::read(&path).unwrap() != bytes1);
        assert!(
            !Store::new(_dir.path())
                .task_get("p", 1)
                .unwrap()
                .task
                .human_accepted
        );
        // missing task
        assert_eq!(
            store
                .task_set_human_accepted("p", 42, true)
                .unwrap_err()
                .to_string(),
            "task not found: #42 in project 'p'"
        );
    }

    #[test]
    fn task_update_resets_human_accepted_on_leaving_completed() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        store
            .task_create("p", "t", "", Some("completed"), None, None, None)
            .unwrap();
        store.task_set_human_accepted("p", 1, true).unwrap();
        // full no-op update does NOT reset
        let v = store
            .task_update("p", 1, None, None, None, None, None, None, None)
            .unwrap();
        assert!(v.task.human_accepted);
        // update without status change does NOT reset
        let v = store
            .task_update("p", 1, Some("t2"), None, None, None, None, None, None)
            .unwrap();
        assert!(v.task.human_accepted);
        // explicit same status is not a transition: no reset
        let v = store
            .task_update(
                "p",
                1,
                None,
                None,
                None,
                Some("completed"),
                None,
                None,
                None,
            )
            .unwrap();
        assert!(v.task.human_accepted);
        // completed → in_progress resets and persists
        let v = store
            .task_update(
                "p",
                1,
                None,
                None,
                None,
                Some("in_progress"),
                None,
                None,
                None,
            )
            .unwrap();
        assert!(!v.task.human_accepted);
        assert_eq!(v.task.status, Status::InProgress);
        assert!(
            !Store::new(_dir.path())
                .task_get("p", 1)
                .unwrap()
                .task
                .human_accepted
        );
        // completed → deleted resets too
        store
            .task_update(
                "p",
                1,
                None,
                None,
                None,
                Some("completed"),
                None,
                None,
                None,
            )
            .unwrap();
        store.task_set_human_accepted("p", 1, true).unwrap();
        let v = store
            .task_update("p", 1, None, None, None, Some("deleted"), None, None, None)
            .unwrap();
        assert!(!v.task.human_accepted);
    }

    // ---- §8/§8.1 import (task_import) ----

    fn items(text: &str) -> Vec<crate::import::ImportItem> {
        crate::import::parse_checklist(text).unwrap()
    }

    fn tasks_bytes(dir: &TempDir, p: &str) -> Vec<u8> {
        fs::read(dir.path().join(p).join("tasks.json")).unwrap()
    }

    #[test]
    fn import_creates_consecutive_ids_with_backlog_defaults() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        let r = store
            .task_import(
                "p",
                &items("- Первая\n    Описание\n- Вторая\n"),
                None,
                None,
                Some("dev"),
                true,
                false,
            )
            .unwrap();
        assert_eq!(r.created.len(), 2);
        assert!(r.skipped.is_empty());
        assert_eq!((r.first_id(), r.last_id()), (Some(1), Some(2)));
        let t = &r.created[0].task;
        assert_eq!(t.subject, "Первая");
        assert_eq!(t.description, "Описание");
        assert_eq!(t.status, Status::Backlog, "§8: умолчание импорта — backlog");
        assert_eq!(t.priority, Priority::default());
        assert_eq!(t.owner, None);
        assert_eq!(t.result, "");
        assert!(t.blocked_by.is_empty());
        assert!(!t.human_accepted);
        assert_eq!(t.created_at, t.updated_at);
        assert_eq!(store.task_list("p", None, None, None).unwrap().len(), 2);
    }

    #[test]
    fn import_ids_continue_after_existing_tasks() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "one");
        create_task(&store, "p", "two");
        let r = store
            .task_import(
                "p",
                &items("- three\n- four\n"),
                None,
                None,
                None,
                true,
                false,
            )
            .unwrap();
        assert_eq!((r.first_id(), r.last_id()), (Some(3), Some(4)));
    }

    #[test]
    fn import_skips_existing_and_in_file_duplicates() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "Уже есть");
        let r = store
            .task_import(
                "p",
                &items("- Уже есть\n- Новая\n- Новая\n"),
                None,
                None,
                None,
                true,
                false,
            )
            .unwrap();
        assert_eq!(r.created.len(), 1);
        assert_eq!(r.created[0].task.subject, "Новая");
        assert_eq!(r.skipped.len(), 2);
        assert_eq!(r.skipped[0].line, 1);
        assert_eq!(r.skipped[0].target, ImportSkipTarget::ExistingTask(1));
        assert_eq!(r.skipped[1].line, 3);
        match r.skipped[1].target {
            ImportSkipTarget::EarlierLine { line, id } => {
                assert_eq!(line, 2, "ссылка на строку первого вхождения (§8.1 п.4)");
                assert_eq!(id, Some(2), "id первой вхожденческой записи этого импорта");
            }
            ref other => panic!("unexpected skip target: {other:?}"),
        }
    }

    #[test]
    fn import_no_skip_duplicates_creates_twins() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        let r = store
            .task_import(
                "p",
                &items("- Одна\n- Одна\n"),
                None,
                None,
                None,
                false,
                false,
            )
            .unwrap();
        assert_eq!(r.created.len(), 2);
        assert!(r.skipped.is_empty());
    }

    #[test]
    fn import_dry_run_writes_nothing() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        let before = tasks_bytes(&dir, "p");
        let journal = dir.path().join("p").join("JOURNAL.md");
        assert!(!journal.exists());
        let r = store
            .task_import(
                "p",
                &items("- Проба\n"),
                None,
                None,
                Some("dev"),
                true,
                true,
            )
            .unwrap();
        assert_eq!(r.created.len(), 1);
        assert_eq!(r.created[0].task.id, 1, "dry-run показывает те же id");
        assert_eq!(
            tasks_bytes(&dir, "p"),
            before,
            "tasks.json байт-в-байт прежний"
        );
        assert!(!journal.exists(), "dry-run не пишет журнал");
        assert!(store.task_list("p", None, None, None).unwrap().is_empty());
    }

    #[test]
    fn import_all_skipped_keeps_tasks_json_and_logs_once() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "a");
        let before = tasks_bytes(&dir, "p");
        let r = store
            .task_import("p", &items("- a\n"), None, None, None, true, false)
            .unwrap();
        assert!(r.created.is_empty());
        assert_eq!(r.first_id(), None);
        assert_eq!(r.skipped.len(), 1);
        assert_eq!(tasks_bytes(&dir, "p"), before, "P2: файл не расширился");
        assert_eq!(store.journal_read("p", None).unwrap().len(), 1);
    }

    #[test]
    fn import_missing_project_errors_and_creates_nothing() {
        let (dir, store) = setup();
        let err = store
            .task_import("nope", &items("- x\n"), None, None, None, true, false)
            .unwrap_err();
        assert!(matches!(err, StoreError::ProjectNotFound { .. }), "{err}");
        assert!(
            !dir.path().join("nope").exists(),
            "§8.1 п.5: каталог не создаётся"
        );
    }

    #[test]
    fn import_writes_exactly_one_journal_entry() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        store
            .task_import(
                "p",
                &items("- a\n- b\n- a\n"),
                None,
                None,
                Some("developer2"),
                true,
                false,
            )
            .unwrap();
        let entries = store.journal_read("p", None).unwrap();
        assert_eq!(entries.len(), 1, "P13: одна запись на импорт");
        assert_eq!(entries[0].author.as_deref(), Some("developer2"));
        assert!(
            entries[0].text.contains("created 2 task(s) (#1–#2)"),
            "{}",
            entries[0].text
        );
        assert!(entries[0].text.contains("skipped 1"), "{}", entries[0].text);
    }

    #[test]
    fn import_honours_status_and_owner_and_rejects_bad_status() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        let r = store
            .task_import(
                "p",
                &items("- x\n"),
                Some("pending"),
                Some("developer2".to_string()),
                None,
                true,
                false,
            )
            .unwrap();
        assert_eq!(r.created[0].task.status, Status::Pending);
        assert_eq!(r.created[0].task.owner.as_deref(), Some("developer2"));
        let err = store
            .task_import(
                "p",
                &items("- y\n"),
                Some("deleted"),
                None,
                None,
                true,
                false,
            )
            .unwrap_err();
        assert!(matches!(err, StoreError::DeletedOnCreate), "{err}");
        let err = store
            .task_import("p", &items("- y\n"), Some("nope"), None, None, true, false)
            .unwrap_err();
        assert!(matches!(err, StoreError::InvalidStatus(_)), "{err}");
        assert_eq!(store.task_list("p", None, None, None).unwrap().len(), 1);
    }

    // ---- v0.5 шина (#46): claim / release / next, миграция Д20 ----

    fn bus_setup() -> (TempDir, Store) {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        (dir, store)
    }

    #[test]
    fn ordinary_testing_claim_explains_why_run_check_is_unavailable() {
        let (_dir, store) = bus_setup();
        create_typed(&store, "check the handoff", "testing", None).unwrap();
        register_worker(&store, "qa", "tester");
        store
            .task_claim_with_session("p", 1, "qa", false, None, Some("session-qa"))
            .unwrap();
        let tester = Worker {
            agent: "qa".into(),
            session: "session-qa".into(),
            attempt: 1,
        };
        let error = store.check_candidate("p", 1, &tester, "rev").unwrap_err();
        assert!(matches!(error, StoreError::Workflow(message)
            if message.contains("no verified workflow") && message.contains("run-check")));
    }

    #[test]
    fn routed_claim_expiry_preserves_checkpoints_and_fences_old_attempt() {
        let (dir, store) = bus_setup();
        store
            .task_create("p", "race", "", Some("pending"), None, None, None)
            .unwrap();
        store
            .task_workflow(
                "p",
                1,
                WorkflowAction::Start {
                    expected: "ok".into(),
                },
            )
            .unwrap();
        store
            .agent_register(
                "p",
                "dev",
                Some("s1"),
                vec!["developer".into()],
                vec![],
                None,
            )
            .unwrap();
        let claim = || store.task_claim_with_session("p", 1, "dev", false, None, Some("s1"));
        claim().unwrap();
        let first = Worker {
            agent: "dev".into(),
            session: "s1".into(),
            attempt: 1,
        };
        let checkpoint = || WorkflowAction::Checkpoint {
            worker: first.clone(),
            note: "resume at test".into(),
        };
        store.task_workflow("p", 1, checkpoint()).unwrap();
        claim().unwrap();
        assert_eq!(
            store
                .task_get("p", 1)
                .unwrap()
                .task
                .workflow
                .unwrap()
                .attempts
                .len(),
            1
        );
        assert!(store.task_heartbeat("p", 1, "dev").is_err());
        assert!(store.task_release("p", 1, "dev", false).is_err());
        assert!(store.task_set_status("p", 1, "completed", None).is_err());
        assert!(store.task_set_human_accepted("p", 1, true).is_err());
        expire_claim(&dir, 1);
        assert!(store.task_workflow("p", 1, checkpoint()).is_err());
        let attempts = claim().unwrap().task.workflow.unwrap().attempts;
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0].outcome, Some(workflow::Outcome::Expired));
        assert_eq!(attempts[0].checkpoints, ["resume at test"]);
        assert!(matches!(
            store.task_workflow("p", 1, checkpoint()),
            Err(StoreError::Workflow(message)) if message == "stale workflow attempt"
        ));
        let second = Worker {
            attempt: 2,
            ..first
        };
        store
            .task_workflow(
                "p",
                1,
                WorkflowAction::Renew {
                    worker: second.clone(),
                },
            )
            .unwrap();
        store
            .task_workflow("p", 1, WorkflowAction::Release { worker: second })
            .unwrap();
        assert_eq!(claim().unwrap().task.workflow.unwrap().attempts.len(), 3);
    }

    fn task_with_lease(lease: Option<&str>) -> Task {
        Task {
            id: 1,
            project: "p".to_string(),
            subject: "s".to_string(),
            description: String::new(),
            result: String::new(),
            attachments: Vec::new(),
            status: Status::InProgress,
            work_type: WorkType::General,
            priority: Priority::default(),
            human_accepted: false,
            owner: None,
            reviewer: None,
            claimed_by: Some("dev-a".to_string()),
            claimed_at: Some("2026-01-01T00:00:00Z".to_string()),
            workflow: None,
            lease_until: lease.map(str::to_string),
            repeat: None,
            recurring_from: None,
            pr_watch: None,
            blocked_by: Vec::new(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn claim_sets_in_progress_and_all_three_fields_with_default_lease() {
        let (_dir, store) = bus_setup();
        create_task(&store, "p", "работа");
        let before = store.task_get("p", 1).unwrap();
        assert!(before.task.claimed_by.is_none());
        let v = store.task_claim("p", 1, "dev-a", false, None).unwrap();
        assert_eq!(v.task.status, Status::InProgress);
        assert_eq!(v.task.claimed_by.as_deref(), Some("dev-a"));
        let claimed_at = v.task.claimed_at.clone().expect("claimed_at");
        let lease = v.task.lease_until.clone().expect("lease_until");
        assert!(claimed_at >= before.task.created_at);
        assert!(lease > claimed_at, "{lease} vs {claimed_at}");
        let a = chrono::DateTime::parse_from_rfc3339(&claimed_at).unwrap();
        let b = chrono::DateTime::parse_from_rfc3339(&lease).unwrap();
        assert_eq!((b - a).num_seconds(), 600, "Д16: дефолт 10 минут");
        assert!(v.task.updated_at >= before.task.updated_at);
    }

    #[test]
    fn claim_lease_ttl_is_configurable_and_validated() {
        let (_dir, store) = bus_setup();
        create_task(&store, "p", "работа");
        let v = store.task_claim("p", 1, "dev-a", false, Some(120)).unwrap();
        let a = chrono::DateTime::parse_from_rfc3339(v.task.claimed_at.as_ref().unwrap()).unwrap();
        let b = chrono::DateTime::parse_from_rfc3339(v.task.lease_until.as_ref().unwrap()).unwrap();
        assert_eq!((b - a).num_seconds(), 120);
        let err = store
            .task_claim("p", 1, "dev-a", false, Some(5))
            .unwrap_err();
        assert_eq!(err.to_string(), "invalid lease_ttl: 5 (allowed: 60..86400)");
        let err = store
            .task_claim("p", 1, "dev-a", false, Some(86_401))
            .unwrap_err();
        assert!(matches!(err, StoreError::InvalidLeaseTtl(86_401)), "{err}");
        assert_eq!(MIN_LEASE_TTL_SECS, 60);
        assert_eq!(MAX_LEASE_TTL_SECS, 86_400);
        assert_eq!(DEFAULT_LEASE_TTL_SECS, 600);
    }

    #[test]
    fn claim_by_same_agent_is_noop_without_write() {
        let (dir, store) = bus_setup();
        create_task(&store, "p", "работа");
        store.task_claim("p", 1, "dev-a", false, None).unwrap();
        let bytes = tasks_bytes(&dir, "p");
        let again = store.task_claim("p", 1, "dev-a", false, None).unwrap();
        assert_eq!(again.task.claimed_by.as_deref(), Some("dev-a"));
        assert_eq!(
            tasks_bytes(&dir, "p"),
            bytes,
            "§3.1 no-op: файл не переписывается, updated_at не меняется"
        );
    }

    #[test]
    fn claim_by_another_agent_names_the_holder_and_writes_nothing() {
        let (dir, store) = bus_setup();
        create_task(&store, "p", "работа");
        store.task_claim("p", 1, "dev-a", false, None).unwrap();
        let bytes = tasks_bytes(&dir, "p");
        let err = store.task_claim("p", 1, "dev-b", false, None).unwrap_err();
        assert_eq!(err.to_string(), "task #1 already claimed by 'dev-a'");
        assert_eq!(tasks_bytes(&dir, "p"), bytes);
    }

    #[test]
    fn claim_rejects_non_pending_bad_agent_and_missing_task() {
        let (_dir, store) = bus_setup();
        store
            .task_create("p", "из бэклога", "", Some("backlog"), None, None, None)
            .unwrap();
        let err = store.task_claim("p", 1, "dev-a", false, None).unwrap_err();
        assert_eq!(
            err.to_string(),
            "invalid status for claim: 'backlog' (allowed: pending)"
        );
        create_task(&store, "p", "работа");
        let too_long = "x".repeat(65);
        for bad in ["", "dev b", "dev@a", "юзер", too_long.as_str()] {
            let err = store.task_claim("p", 2, bad, false, None).unwrap_err();
            assert!(matches!(err, StoreError::InvalidAgent(_)), "{bad}: {err}");
        }
        for good in ["dev-a", "dev.a", "dev_a", "dev-1", "A1"] {
            assert!(validate_agent(good).is_ok(), "{good}");
        }
        let err = store.task_claim("p", 99, "dev-a", false, None).unwrap_err();
        assert_eq!(err.to_string(), "task not found: #99 in project 'p'");
        let err = store
            .task_claim("ghost", 1, "dev-a", false, None)
            .unwrap_err();
        assert!(matches!(err, StoreError::ProjectNotFound { .. }), "{err}");
    }

    #[test]
    fn claim_require_owner_rules() {
        let (_dir, store) = bus_setup();
        store
            .task_create(
                "p",
                "назначена",
                "",
                None,
                None,
                Some("dev-b".to_string()),
                None,
            )
            .unwrap();
        let err = store.task_claim("p", 1, "dev-a", true, None).unwrap_err();
        assert_eq!(
            err.to_string(),
            "task #1 is assigned to 'dev-b', not 'dev-a'"
        );
        let v = store.task_claim("p", 1, "dev-b", true, None).unwrap();
        assert_eq!(v.task.claimed_by.as_deref(), Some("dev-b"));
        assert_eq!(v.task.owner.as_deref(), Some("dev-b"), "owner сохраняется");
        // require_owner=false: owner остаётся, захват разрешён (§3.1 строка 3)
        create_task(&store, "p", "вторая");
        store
            .task_update(
                "p",
                2,
                None,
                None,
                None,
                None,
                None,
                Some(Some("dev-c".into())),
                None,
            )
            .unwrap();
        let v = store.task_claim("p", 2, "dev-a", false, None).unwrap();
        assert_eq!(v.task.owner.as_deref(), Some("dev-c"));
        assert_eq!(v.task.claimed_by.as_deref(), Some("dev-a"));
    }

    #[test]
    fn claim_does_not_require_owner_for_in_progress() {
        // §13 «owner is required for in_progress» к claim НЕ применяется (ответ лидера 4)
        let (_dir, store) = bus_setup();
        create_task(&store, "p", "работа");
        let v = store.task_claim("p", 1, "dev-a", false, None).unwrap();
        assert_eq!(v.task.status, Status::InProgress);
        assert!(v.task.owner.is_none());
        // а ручной UI-маршрут правило сохраняет
        create_task(&store, "p", "вторая");
        let err = store
            .task_set_status("p", 2, "in_progress", None)
            .unwrap_err();
        assert!(
            matches!(err, StoreError::OwnerRequiredForInProgress),
            "{err}"
        );
    }

    #[test]
    fn release_returns_pending_and_clears_all_three_fields() {
        let (_dir, store) = bus_setup();
        create_task(&store, "p", "работа");
        store.task_claim("p", 1, "dev-a", false, None).unwrap();
        let v = store.task_release("p", 1, "dev-a", false).unwrap();
        assert_eq!(v.task.status, Status::Pending);
        assert!(v.task.claimed_by.is_none());
        assert!(v.task.claimed_at.is_none());
        assert!(v.task.lease_until.is_none());
        let err = store.task_release("p", 1, "dev-a", false).unwrap_err();
        assert_eq!(err.to_string(), "task #1 is not in progress");
    }

    #[test]
    fn release_by_another_agent_needs_force_plus_expired_lease() {
        let (dir, store) = bus_setup();
        create_task(&store, "p", "работа");
        store.task_claim("p", 1, "dev-a", false, None).unwrap();
        let err = store.task_release("p", 1, "dev-b", false).unwrap_err();
        assert_eq!(err.to_string(), "task #1 is not claimed by 'dev-b'");
        // lease живой: force не помогает (перезахват — T6/#50)
        let err = store.task_release("p", 1, "dev-b", true).unwrap_err();
        assert_eq!(err.to_string(), "task #1 is not claimed by 'dev-b'");
        // состариваем lease в файле и проверяем ветку force (§3.2 строка 3)
        let path = dir.path().join("p").join("tasks.json");
        let mut v: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        v["tasks"][0]["lease_until"] = "2000-01-01T00:00:00Z".into();
        fs::write(&path, serde_json::to_string_pretty(&v).unwrap() + "\n").unwrap();
        let err = store.task_release("p", 1, "dev-b", false).unwrap_err();
        assert_eq!(err.to_string(), "task #1 is not claimed by 'dev-b'");
        let v2 = store.task_release("p", 1, "dev-b", true).unwrap();
        assert_eq!(v2.task.status, Status::Pending);
        assert!(v2.task.claimed_by.is_none() && v2.task.lease_until.is_none());
        // forced release is audited (#50): прежний держатель зафиксирован
        let comments = store.comments_read("p", 1, None).unwrap();
        assert_eq!(comments.comments.len(), 1);
        assert_eq!(comments.comments[0].role, "system");
        assert_eq!(
            comments.comments[0].text,
            "released by force from 'dev-a' (lease expired)"
        );
        // обычный release своего claim комментариев не пишет
        create_task(&store, "p", "вторая");
        store.task_claim("p", 2, "dev-a", false, None).unwrap();
        store.task_release("p", 2, "dev-a", false).unwrap();
        assert!(
            store
                .comments_read("p", 2, None)
                .unwrap()
                .comments
                .is_empty()
        );
    }

    #[test]
    fn lease_expiry_compare_is_lexicographic_and_conservative() {
        let t = task_with_lease(Some("2026-01-01T00:10:00Z"));
        assert!(lease_expired(&t, "2026-01-01T00:10:01Z"));
        assert!(
            lease_expired(&t, "2026-01-01T00:10:00Z"),
            "граница включительно"
        );
        assert!(!lease_expired(&t, "2026-01-01T00:09:59Z"));
        let none = task_with_lease(None);
        assert!(
            !lease_expired(&none, "2030-01-01T00:00:00Z"),
            "нет lease_until → не истёк (консервативно до T6)"
        );
    }

    #[test]
    fn next_orders_by_priority_then_id_and_skips_claimed_blocked_foreign() {
        let (_dir, store) = bus_setup();
        store
            .task_create("p", "low", "", None, Some("low"), None, None)
            .unwrap();
        store
            .task_create("p", "high", "", None, Some("high"), None, None)
            .unwrap();
        store
            .task_create("p", "blocked", "", None, None, None, Some(vec![1]))
            .unwrap();
        store
            .task_create(
                "p",
                "чужая",
                "",
                None,
                None,
                Some("dev-b".to_string()),
                None,
            )
            .unwrap();
        store
            .task_create("p", "backlog", "", Some("backlog"), None, None, None)
            .unwrap();
        assert_eq!(
            store
                .task_next("p", "dev-a", None, false)
                .unwrap()
                .unwrap()
                .task
                .id,
            2,
            "сначала high"
        );
        store.task_claim("p", 2, "dev-a", false, None).unwrap();
        assert_eq!(
            store
                .task_next("p", "dev-a", None, false)
                .unwrap()
                .unwrap()
                .task
                .id,
            4,
            "захваченная #2 и заблокированная #3 пропускаются; medium #4 раньше low #1"
        );
        assert_eq!(
            store
                .task_next("p", "dev-b", None, true)
                .unwrap()
                .unwrap()
                .task
                .id,
            4,
            "require_owner: своя #4"
        );
        assert_eq!(
            store
                .task_next("p", "dev-a", None, true)
                .unwrap()
                .unwrap()
                .task
                .id,
            1,
            "require_owner: задача без owner доступна"
        );
        // после completed у блокатора #3 становится доступной (medium, id 3 < 4)
        store
            .task_update(
                "p",
                1,
                None,
                None,
                None,
                Some("completed"),
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(
            store
                .task_next("p", "dev-a", None, false)
                .unwrap()
                .unwrap()
                .task
                .id,
            3
        );
        // deleted у блокатора тоже разблокирует (§3.3)
        store
            .task_update("p", 3, None, None, None, Some("deleted"), None, None, None)
            .unwrap();
        assert!(
            store.task_next("p", "dev-a", None, true).unwrap().is_none(),
            "с require_owner чужая #4 не выдаётся — работы нет (None, не ошибка)"
        );
        assert_eq!(
            store
                .task_next("p", "dev-a", None, false)
                .unwrap()
                .unwrap()
                .task
                .id,
            4,
            "Д13: без require_owner claim свободный — чужая задача видна"
        );
    }

    #[test]
    fn next_returns_none_when_there_is_no_work() {
        let (_dir, store) = bus_setup();
        assert!(
            store
                .task_next("p", "dev-a", None, false)
                .unwrap()
                .is_none()
        );
        create_task(&store, "p", "работа");
        store.task_claim("p", 1, "dev-a", false, None).unwrap();
        assert!(
            store
                .task_next("p", "dev-b", None, false)
                .unwrap()
                .is_none()
        );
        // role — только подсказка: результат не меняется
        assert!(
            store
                .task_next("p", "dev-b", Some("developer"), false)
                .unwrap()
                .is_none()
        );
        let err = store
            .task_next("p", "не валидный!", None, false)
            .unwrap_err();
        assert!(matches!(err, StoreError::InvalidAgent(_)), "{err}");
    }

    #[test]
    fn update_and_manual_status_clear_claim_only_on_completed_or_deleted() {
        let (_dir, store) = bus_setup();
        create_task(&store, "p", "работа");
        store.task_claim("p", 1, "dev-a", false, None).unwrap();
        let v = store
            .task_update(
                "p",
                1,
                Some("новая формулировка"),
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(
            v.task.claimed_by.as_deref(),
            Some("dev-a"),
            "§12.2: update не трогает claim"
        );
        assert!(v.task.lease_until.is_some());
        let v = store
            .task_update(
                "p",
                1,
                None,
                None,
                None,
                Some("completed"),
                None,
                None,
                None,
            )
            .unwrap();
        assert!(
            v.task.claimed_by.is_none()
                && v.task.claimed_at.is_none()
                && v.task.lease_until.is_none()
        );
        // то же через UI-маршрут ручной смены статуса
        create_task(&store, "p", "вторая");
        store.task_claim("p", 2, "dev-a", false, None).unwrap();
        let v = store.task_set_status("p", 2, "completed", None).unwrap();
        assert!(v.task.claimed_by.is_none() && v.task.lease_until.is_none());
    }

    #[test]
    fn migration_old_file_without_claim_fields_reads_and_regains_null_keys() {
        let (dir, store) = bus_setup();
        create_task(&store, "p", "старая задача");
        let path = dir.path().join("p").join("tasks.json");
        let mut v: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        for t in v["tasks"].as_array_mut().unwrap() {
            for k in ["claimed_by", "claimed_at", "lease_until"] {
                t.as_object_mut().unwrap().remove(k);
            }
        }
        fs::write(&path, serde_json::to_string_pretty(&v).unwrap() + "\n").unwrap();
        let got = store.task_get("p", 1).unwrap();
        assert!(
            got.task.claimed_by.is_none() && got.task.lease_until.is_none(),
            "AC 5: старый файл читается"
        );
        store
            .task_update(
                "p",
                1,
                Some("обновлено"),
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(
            raw.contains("\"claimed_by\": null"),
            "ключи пишутся как null: {raw}"
        );
        // §2.3 key order: ищем каждый следующий ключ ПОСЛЕ предыдущего (в файле есть
        // ещё и верхнеуровневые "project"/"next_id", поэтому сквозной поиск обязателен).
        let mut pos = 0usize;
        for key in [
            "id",
            "project",
            "subject",
            "description",
            "result",
            "status",
            "priority",
            "human_accepted",
            "owner",
            "claimed_by",
            "claimed_at",
            "lease_until",
            "blocked_by",
            "created_at",
            "updated_at",
        ] {
            let needle = format!("\"{key}\":");
            let found = raw[pos..].find(&needle);
            let offset = found.unwrap_or_else(|| panic!("key {key} missing after position {pos}"));
            pos += offset + needle.len();
        }
    }

    #[test]
    fn partial_migration_mixed_file_stays_valid() {
        let (dir, store) = bus_setup();
        create_task(&store, "p", "a");
        create_task(&store, "p", "b");
        let path = dir.path().join("p").join("tasks.json");
        let mut v: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        for k in ["claimed_by", "claimed_at", "lease_until"] {
            v["tasks"][0].as_object_mut().unwrap().remove(k);
        }
        fs::write(&path, serde_json::to_string_pretty(&v).unwrap() + "\n").unwrap();
        assert_eq!(
            store.task_list("p", None, None, None).unwrap().len(),
            2,
            "R5: смешанный файл читается"
        );
        store.task_claim("p", 1, "dev-a", false, None).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert_eq!(
            raw.matches("\"lease_until\":").count(),
            2,
            "после записи ключи у всех задач"
        );
    }

    #[test]
    fn concurrent_claims_exactly_one_wins() {
        let (dir, store) = bus_setup();
        create_task(&store, "p", "гонка");
        let (s1, s2) = (store.clone(), store.clone());
        let h1 = std::thread::spawn(move || s1.task_claim("p", 1, "dev-a", false, None));
        let h2 = std::thread::spawn(move || s2.task_claim("p", 1, "dev-b", false, None));
        let results = [h1.join().unwrap(), h2.join().unwrap()];
        let winners: Vec<String> = results
            .iter()
            .filter_map(|r| r.as_ref().ok())
            .filter_map(|v| v.task.claimed_by.clone())
            .collect();
        let losers: Vec<String> = results
            .iter()
            .filter_map(|r| r.as_ref().err())
            .map(|e| e.to_string())
            .collect();
        assert_eq!(
            winners.len(),
            1,
            "ровно один успех: {winners:?} / {losers:?}"
        );
        assert_eq!(losers.len(), 1);
        assert_eq!(
            losers[0],
            format!("task #1 already claimed by '{}'", winners[0])
        );
        let listed = store.task_list("p", None, None, None).unwrap();
        assert_eq!(listed.len(), 1, "tasks.json валиден и задача одна");
        assert_eq!(listed[0].task.status, Status::InProgress);
        assert_eq!(
            listed[0].task.claimed_by.as_deref(),
            Some(winners[0].as_str())
        );
        let raw = fs::read_to_string(dir.path().join("p").join("tasks.json")).unwrap();
        assert_eq!(
            raw.matches("\"claimed_by\":").count(),
            1,
            "одна запись в файле"
        );
    }

    // ---- T6 (#50): истечение lease, перезахват брошенной задачи, heartbeat ----

    /// Состарить claim в файле: lease в прошлом (2026-01-01) — «агент умер, держа claim».
    fn expire_claim(dir: &TempDir, task_id: u64) {
        let path = dir.path().join("p").join("tasks.json");
        let mut v: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let t = v["tasks"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|t| t["id"] == serde_json::json!(task_id))
            .expect("task in file");
        t["claimed_at"] = "2026-01-01T00:00:00Z".into();
        t["lease_until"] = "2026-01-01T00:10:00Z".into();
        fs::write(&path, serde_json::to_string_pretty(&v).unwrap() + "\n").unwrap();
    }

    #[test]
    fn live_lease_is_not_offered_by_next_but_expired_lease_is() {
        let (dir, store) = bus_setup();
        create_task(&store, "p", "брошенная");
        store.task_claim("p", 1, "dev-a", false, None).unwrap();
        // AC3: lease живой — задача недоступна другому агенту
        assert!(
            store
                .task_next("p", "dev-b", None, false)
                .unwrap()
                .is_none()
        );
        // AC2: lease истёк — задача снова в пуле (next ничего не пишет)
        expire_claim(&dir, 1);
        let v = store
            .task_next("p", "dev-b", None, false)
            .unwrap()
            .expect("брошенная задача доступна");
        assert_eq!(v.task.id, 1);
        assert_eq!(
            v.task.claimed_by.as_deref(),
            Some("dev-a"),
            "next read-only"
        );
    }

    #[test]
    fn reclaim_after_expiry_records_previous_holder_and_keeps_data() {
        let (dir, store) = bus_setup();
        create_task(&store, "p", "работа");
        store.task_claim("p", 1, "dev-a", false, None).unwrap();
        store
            .task_update(
                "p",
                1,
                None,
                None,
                Some("результат dev-a"),
                None,
                None,
                None,
                None,
            )
            .unwrap();
        store
            .comment_add("p", 1, "dev-a", "developer", "взял в работу")
            .unwrap();
        expire_claim(&dir, 1);
        // AC6: перезахват истёкшего lease другим агентом
        let v = store.task_claim("p", 1, "dev-b", false, None).unwrap();
        assert_eq!(v.task.claimed_by.as_deref(), Some("dev-b"));
        assert_eq!(v.task.status, Status::InProgress);
        assert_eq!(
            v.task.result, "результат dev-a",
            "данные задачи не потеряны"
        );
        let comments = store.comments_read("p", 1, None).unwrap();
        assert_eq!(comments.comments.len(), 2, "старый коммент + системный");
        assert_eq!(comments.comments[0].text, "взял в работу");
        assert_eq!(comments.comments[1].role, "system");
        assert_eq!(
            comments.comments[1].text,
            "lease expired, re-claimed from 'dev-a'"
        );
    }

    #[test]
    fn own_expired_claim_is_renewed_without_a_system_comment() {
        let (dir, store) = bus_setup();
        create_task(&store, "p", "работа");
        store.task_claim("p", 1, "dev-a", false, None).unwrap();
        expire_claim(&dir, 1);
        let v = store.task_claim("p", 1, "dev-a", false, None).unwrap();
        assert_eq!(v.task.claimed_by.as_deref(), Some("dev-a"));
        assert!(
            v.task.lease_until.as_deref().unwrap() > "2026-01-01T00:10:00Z",
            "lease обновлён"
        );
        assert!(
            store
                .comments_read("p", 1, None)
                .unwrap()
                .comments
                .is_empty()
        );
    }

    #[test]
    fn heartbeat_extends_the_lease_of_the_holder() {
        let (_dir, store) = bus_setup();
        create_task(&store, "p", "работа");
        let claimed = store.task_claim("p", 1, "dev-a", false, Some(60)).unwrap();
        let before = claimed.task.lease_until.clone().unwrap();
        let hb = store.task_heartbeat("p", 1, "dev-a").unwrap();
        let after = hb.task.lease_until.clone().unwrap();
        // AC4: heartbeat продлевает lease до now + 600 c (default lease_ttl)
        assert!(after > before, "lease продлён: {after} > {before}");
        let lease = chrono::DateTime::parse_from_rfc3339(&after).unwrap();
        let updated = chrono::DateTime::parse_from_rfc3339(&hb.task.updated_at).unwrap();
        assert_eq!((lease - updated).num_seconds(), 600);
        assert_eq!(
            hb.task.claimed_at, claimed.task.claimed_at,
            "claimed_at не двигается"
        );
        assert_eq!(hb.task.claimed_by.as_deref(), Some("dev-a"));
        assert_eq!(hb.task.status, Status::InProgress);
    }

    #[test]
    fn heartbeat_foreign_or_non_in_progress_errors() {
        let (_dir, store) = bus_setup();
        create_task(&store, "p", "работа");
        let err = store.task_heartbeat("p", 1, "dev-a").unwrap_err();
        assert_eq!(err.to_string(), "task #1 is not in progress");
        store.task_claim("p", 1, "dev-a", false, None).unwrap();
        // AC5: чужой heartbeat — точная ошибка §3.4
        let err = store.task_heartbeat("p", 1, "dev-b").unwrap_err();
        assert_eq!(err.to_string(), "task #1 is not claimed by 'dev-b'");
        let err = store.task_heartbeat("p", 99, "dev-a").unwrap_err();
        assert_eq!(err.to_string(), "task not found: #99 in project 'p'");
        let err = store.task_heartbeat("p", 1, "не валидный!").unwrap_err();
        assert_eq!(
            err.to_string(),
            "invalid agent: 'не валидный!' (allowed: 1..64 chars of A-Za-z0-9._-)"
        );
    }

    // ---- v0.5 шина (#47): комментарии (append-only, отдельный файл на задачу) ----

    fn comments_file(dir: &TempDir, project: &str, task_id: u64) -> PathBuf {
        dir.path()
            .join(project)
            .join("comments")
            .join(format!("{task_id}.json"))
    }

    #[test]
    fn comment_add_validates_role_author_and_text_without_creating_a_file() {
        let (dir, store) = bus_setup();
        create_task(&store, "p", "задача");
        let err = store
            .comment_add("p", 1, "developer2", "Dev", "текст")
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "invalid role: 'Dev' (allowed: человек, leader, manager, analyst, designer, developer, tester, agent, system)"
        );
        assert!(
            !comments_file(&dir, "p", 1).exists(),
            "AC 2: файл не создан"
        );
        let err = store
            .comment_add("p", 1, "developer2", "developer", "   ")
            .unwrap_err();
        assert_eq!(err.to_string(), "comment text must not be empty");
        let err = store
            .comment_add("p", 1, "  ", "developer", "текст")
            .unwrap_err();
        assert_eq!(err.to_string(), "comment author must not be empty");
        assert!(!comments_file(&dir, "p", 1).exists());
        assert!(
            !dir.path().join("p").join("comments").exists(),
            "каталог не создаётся при отказе"
        );
        // все девять ролей набора §2.4 принимаются
        for role in [
            "человек",
            "leader",
            "manager",
            "analyst",
            "designer",
            "developer",
            "tester",
            "agent",
            "system",
        ] {
            assert!(validate_role(role).is_ok(), "{role}");
        }
    }

    #[test]
    fn comment_add_requires_an_existing_task() {
        let (dir, store) = bus_setup();
        let err = store
            .comment_add("p", 42, "developer2", "developer", "текст")
            .unwrap_err();
        assert_eq!(err.to_string(), "task not found: #42 in project 'p'");
        assert!(!comments_file(&dir, "p", 42).exists());
        let err = store.comments_read("ghost", 1, None).unwrap_err();
        assert!(matches!(err, StoreError::ProjectNotFound { .. }), "{err}");
    }

    #[test]
    fn comments_missing_file_is_an_empty_list() {
        let (_dir, store) = bus_setup();
        create_task(&store, "p", "задача");
        let v = store.comments_read("p", 1, None).unwrap();
        assert_eq!(v.task_id, 1);
        assert!(
            v.comments.is_empty(),
            "§6.1: нет файла = пустой список, не ошибка"
        );
    }

    #[test]
    fn runner_comments_recheck_role_session_and_both_expirations_before_retry() {
        let (dir, store) = bus_setup();
        create_typed(&store, "work", "development", None).unwrap();
        store
            .agent_register(
                "p",
                "dev",
                Some("original"),
                vec!["developer".into(), "tester".into()],
                vec![],
                None,
            )
            .unwrap();
        store
            .agent_work(
                "p",
                "dev",
                "original",
                team::WorkAction::Take {
                    id: Some(1),
                    any_owner: false,
                    balanced: false,
                    accept_offers: false,
                    lease_ttl: None,
                    context_chars: None,
                    max_handoffs: None,
                },
            )
            .unwrap()
            .unwrap();
        let scope = |role: &str| RunnerScope::new("p".into(), 1, "dev".into(), role.into(), 1);
        let post = |role: &str, key: &str| {
            store.runner_comment(
                &scope(role).unwrap(),
                "progress",
                CommentOptions {
                    client_message_id: Some(key.into()),
                    ..Default::default()
                },
            )
        };
        assert!(scope("system").is_err());
        assert!(scope("человек").is_err());
        assert!(post("tester", "wrong-role").is_err());
        assert!(post("manager", "not-registered").is_err());
        let first = post("developer", "once").unwrap();
        assert_eq!(post("developer", "once").unwrap(), first);
        let path = comments_file(&dir, "p", 1);
        let before = fs::read(&path).unwrap();
        let refused = || {
            for key in ["once", "new"] {
                assert!(matches!(
                    post("developer", key),
                    Err(StoreError::Workflow(_))
                ));
            }
            assert_eq!(fs::read(&path).unwrap(), before);
        };

        let tasks = dir.path().join("p/tasks.json");
        let live = fs::read(&tasks).unwrap();
        expire_claim(&dir, 1);
        refused();
        fs::write(tasks, live).unwrap();
        assert_eq!(post("developer", "once").unwrap(), first);
        let registry = dir.path().join("p/agents.json");
        let mut agents: AgentsFile = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
        agents.agents[0].registration_expires_at = "2000-01-01T00:00:00Z".into();
        fs::write(registry, serde_json::to_vec(&agents).unwrap()).unwrap();
        refused();
        register(&store, "p", "dev", Some("replacement")).unwrap();
        refused();
    }

    #[test]
    fn comment_replies_are_local_and_retries_are_atomic() {
        let (_dir, s) = bus_setup();
        create_task(&s, "p", "one");
        create_task(&s, "p", "two");
        let first = s.comment_add("p", 1, "a", "agent", "question").unwrap();
        let meta = CommentOptions {
            reply_to: Some(first.id),
            recipient: Some("a".into()),
            client_message_id: Some("attempt-1".into()),
            max_reply_depth: Some(1),
            ..Default::default()
        };
        let post = |task, text| s.comment_post("p", task, "b", "agent", text, meta.clone());
        assert!(post(2, "reply").is_err());
        std::thread::scope(|scope| {
            let a = scope.spawn(|| post(1, "reply").unwrap());
            let b = scope.spawn(|| post(1, "reply").unwrap());
            assert_eq!(a.join().unwrap(), b.join().unwrap());
        });
        assert!(matches!(post(1, "changed"), Err(StoreError::Workflow(_))));
        let history = s.comments_read("p", 1, None).unwrap();
        assert_eq!(history.comments.len(), 2);
        assert_eq!(history.comments[1].meta.reply_to, meta.reply_to);
        assert_eq!(history.comments[1].meta.recipient, meta.recipient);
        assert_eq!(
            history.comments[1].meta.client_message_id,
            meta.client_message_id
        );
        let legacy = serde_json::to_value(history).unwrap();
        assert!(legacy.get("after_id").is_none());
        assert!(legacy["comments"][0].get("reply_to").is_none());
    }

    #[test]
    fn reply_limit_applies_to_the_chain_only_and_never_changes_a_retry() {
        let (dir, s) = bus_setup();
        create_task(&s, "p", "one");
        let post = |reply_to, max_reply_depth, key: &str| {
            s.comment_post(
                "p",
                1,
                "bot",
                "agent",
                "status",
                CommentOptions {
                    reply_to,
                    max_reply_depth,
                    client_message_id: Some(key.into()),
                    recipient: Some("peer".into()),
                    ..Default::default()
                },
            )
        };
        post(None, None, "root").unwrap();
        post(Some(1), Some(1), "reply").unwrap();
        post(None, None, "unrelated").unwrap();
        let reply = post(Some(2), Some(2), "second").unwrap();
        let file = dir.path().join("p/comments/1.json");
        let before = fs::read(&file).unwrap();
        assert!(!String::from_utf8_lossy(&before).contains("max_reply_depth"));
        assert_eq!(post(Some(2), Some(1), "second").unwrap(), reply);
        for limit in [0, 1, 2, 65] {
            assert!(post(Some(reply.id), Some(limit), "deeper").is_err());
        }
        assert_eq!(fs::read(&file).unwrap(), before);
        assert_eq!(post(Some(1), Some(1), "sibling").unwrap().id, 5);
        assert_eq!(post(Some(reply.id), None, "deeper").unwrap().id, 6);
    }

    #[tokio::test]
    async fn comment_cursor_never_skips_unread_or_blocks_writers() {
        let (_dir, s) = bus_setup();
        create_task(&s, "p", "one");
        for i in 1..=4 {
            let meta = CommentOptions {
                recipient: (i % 2 == 0).then(|| "dev".into()),
                ..Default::default()
            };
            s.comment_post("p", 1, "tester", "tester", &i.to_string(), meta)
                .unwrap();
        }
        let page = s.comment_page("p", 1, 0, Some(1), Some("dev")).unwrap();
        assert_eq!(page.after_id, Some(2));
        assert_eq!(page.comments[0].id, 2);
        let next = s.comment_page("p", 1, 2, Some(1), Some("dev")).unwrap();
        assert_eq!(next.comments[0].id, 4);
        let empty = s
            .read_comment_feed("p", 1, Some(0), None, Some("other"), 5)
            .await
            .unwrap();
        assert!(empty.comments.is_empty());
        assert_eq!(empty.after_id, Some(4));
        let (page, posted) = tokio::join!(
            s.read_comment_feed("p", 1, Some(4), None, None, 2000),
            async {
                tokio::time::sleep(Duration::from_millis(20)).await;
                s.comment_add("p", 1, "a", "agent", "live").unwrap()
            }
        );
        assert_eq!(page.unwrap().comments, vec![posted]);
        assert!(s.comment_page("p", 1, 0, Some(0), None).is_err());
        assert!(s.comment_page("p", 1, 999, None, None).is_err());
        assert!(
            s.read_comment_feed("p", 1, None, None, None, 1)
                .await
                .is_err()
        );
        assert!(
            s.read_comment_feed("p", 1, Some(0), None, None, 30001)
                .await
                .is_err()
        );
    }

    #[test]
    fn comments_keep_order_ids_and_limit() {
        let (dir, store) = bus_setup();
        create_task(&store, "p", "задача");
        for i in 1..=3 {
            let c = store
                .comment_add(
                    "p",
                    1,
                    "developer2",
                    "developer",
                    &format!("комментарий {i}"),
                )
                .unwrap();
            assert_eq!(c.id, i as u64, "id монотонны из next_id");
        }
        let v = store.comments_read("p", 1, None).unwrap();
        assert_eq!(v.comments.len(), 3);
        assert_eq!(
            v.comments
                .iter()
                .map(|c| c.text.as_str())
                .collect::<Vec<_>>(),
            ["комментарий 1", "комментарий 2", "комментарий 3"],
            "AC 4: порядок добавления"
        );
        let last2 = store.comments_read("p", 1, Some(2)).unwrap();
        assert_eq!(
            last2.comments.iter().map(|c| c.id).collect::<Vec<_>>(),
            [2, 3],
            "limit = последние N"
        );
        let all = store.comments_read("p", 1, Some(99)).unwrap();
        assert_eq!(all.comments.len(), 3, "limit больше списка = весь список");
        // форма файла: {task_id, next_id, comments[]}, отдельный файл, не tasks.json
        let raw = fs::read_to_string(comments_file(&dir, "p", 1)).unwrap();
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["task_id"], 1);
        assert_eq!(v["next_id"], 4, "next_id не переиспользуется");
        assert_eq!(v["comments"].as_array().unwrap().len(), 3);
        let tasks_raw = fs::read_to_string(dir.path().join("p").join("tasks.json")).unwrap();
        assert!(
            !tasks_raw.contains("комментарий"),
            "§12.5: комментарии не пишутся в tasks.json"
        );
    }

    #[test]
    fn comments_preserve_cyrillic_and_do_not_touch_task_updated_at() {
        let (dir, store) = bus_setup();
        create_task(&store, "p", "Задача с кириллицей — ёжик");
        let before = tasks_bytes(&dir, "p");
        let task_before = store.task_get("p", 1).unwrap();
        let text = "Итог: «ёлочки» — проверка UTF-8, строка 1\nстрока 2";
        let c = store
            .comment_add("p", 1, "Андрей", "человек", text)
            .unwrap();
        assert_eq!(c.text, text);
        assert_eq!(c.author, "Андрей");
        assert_eq!(c.role, "человек");
        let v = store.comments_read("p", 1, None).unwrap();
        assert_eq!(v.comments[0].text, text, "AC 5: кириллица без искажений");
        assert_eq!(
            tasks_bytes(&dir, "p"),
            before,
            "AC 6: tasks.json байт-в-байт прежний"
        );
        let task_after = store.task_get("p", 1).unwrap();
        assert_eq!(
            task_after.task.updated_at, task_before.task.updated_at,
            "updated_at задачи не меняется"
        );
        // UTF-8 без BOM, LF, отступ 2, пустая строка в конце (§6.3)
        let raw = fs::read(comments_file(&dir, "p", 1)).unwrap();
        assert!(!raw.starts_with(&[0xEF, 0xBB, 0xBF]), "без BOM");
        assert!(!raw.windows(2).any(|w| w == b"\r\n"), "LF, не CRLF");
        assert!(raw.ends_with(b"\n"), "пустая строка в конце");
        assert!(raw.windows(4).any(|w| w == b"\n  \""), "отступ 2 пробела");
    }

    #[test]
    fn comments_are_per_task_and_append_only() {
        let (dir, store) = bus_setup();
        create_task(&store, "p", "первая");
        create_task(&store, "p", "вторая");
        store
            .comment_add("p", 1, "dev-a", "developer", "в первую")
            .unwrap();
        store
            .comment_add("p", 2, "dev-b", "developer", "во вторую")
            .unwrap();
        store
            .comment_add("p", 1, "tester2", "tester", "и ещё в первую")
            .unwrap();
        assert_eq!(store.comments_read("p", 1, None).unwrap().comments.len(), 2);
        assert_eq!(store.comments_read("p", 2, None).unwrap().comments.len(), 1);
        assert!(comments_file(&dir, "p", 1).exists() && comments_file(&dir, "p", 2).exists());
        // правки/удаления нет: повторная запись того же текста — новый комментарий с новым id
        let c = store
            .comment_add("p", 1, "dev-a", "developer", "в первую")
            .unwrap();
        assert_eq!(c.id, 3);
        assert_eq!(store.comments_read("p", 1, None).unwrap().comments.len(), 3);
    }

    // ---- #70, этап 1 (#73): per-project identity registry ----

    fn register(
        store: &Store,
        project: &str,
        agent: &str,
        session: Option<&str>,
    ) -> Result<AgentRegistration> {
        store.agent_register(
            project,
            agent,
            session,
            vec!["developer".into()],
            vec!["rust.test".into()],
            Some(60),
        )
    }

    fn registration_ttl(agent: &AgentRegistration) -> u64 {
        let last_seen = chrono::DateTime::parse_from_rfc3339(&agent.last_seen_at).unwrap();
        let expires = chrono::DateTime::parse_from_rfc3339(&agent.registration_expires_at).unwrap();
        (expires - last_seen).num_seconds().try_into().unwrap()
    }

    #[test]
    fn agent_registration_ttl_default_and_allowed_boundaries() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        let default = store
            .agent_register(
                "p",
                "dev-default",
                Some("default-session"),
                vec!["developer".into()],
                vec![],
                None,
            )
            .unwrap();
        assert_eq!(registration_ttl(&default), 120);

        for (agent_id, session_id, ttl) in [
            ("dev-min", "min-session", 1),
            ("dev-max", "max-session", 86_400),
        ] {
            let registered = store
                .agent_register(
                    "p",
                    agent_id,
                    Some(session_id),
                    vec!["developer".into()],
                    vec![],
                    Some(ttl),
                )
                .unwrap();
            assert_eq!(registration_ttl(&registered), ttl);
        }
    }

    #[test]
    fn agent_heartbeat_without_lease_ttl_preserves_custom_ttl() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        let registered = store
            .agent_register(
                "p",
                "dev-a",
                Some("custom-ttl-session"),
                vec!["developer".into()],
                vec![],
                Some(37),
            )
            .unwrap();
        assert_eq!(registration_ttl(&registered), 37);

        let heartbeat = store
            .agent_heartbeat("p", "dev-a", "custom-ttl-session", None, None)
            .unwrap();
        assert_eq!(registration_ttl(&heartbeat), 37);
        assert_eq!(heartbeat.registered_at, registered.registered_at);
    }

    #[test]
    fn agent_register_list_and_idempotent_reregister() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        assert!(store.agent_list("p").unwrap().is_empty());
        assert!(!dir.path().join("p/agents.json").exists());

        let first = store
            .agent_register(
                "p",
                "dev-a",
                None,
                vec!["developer".into(), "developer".into()],
                vec!["ui".into(), "rust.test".into(), "ui".into()],
                Some(60),
            )
            .unwrap();
        assert_eq!(first.agent_id, "dev-a");
        assert_eq!(first.session_id.len(), 36);
        assert_eq!(first.roles, ["developer"]);
        assert_eq!(first.capabilities, ["rust.test", "ui"]);
        assert_eq!(first.state, AgentState::Active);
        assert_eq!(first.registered_at, first.last_seen_at);
        assert!(first.registration_expires_at > first.registered_at);

        let repeated = store
            .agent_register(
                "p",
                "dev-a",
                Some(&first.session_id),
                vec!["tester".into()],
                vec!["cli".into()],
                None,
            )
            .unwrap();
        assert_eq!(repeated.session_id, first.session_id);
        assert_eq!(repeated.registered_at, first.registered_at);
        assert_eq!(repeated.roles, ["tester"]);
        assert_eq!(repeated.capabilities, ["cli"]);

        let before = fs::read(dir.path().join("p/agents.json")).unwrap();
        let err = register(&store, "p", "dev-a", Some("another-session")).unwrap_err();
        assert!(matches!(err, StoreError::AgentSessionConflict(_)), "{err}");
        assert_eq!(fs::read(dir.path().join("p/agents.json")).unwrap(), before);

        store.project_create("p2").unwrap();
        register(&store, "p2", "dev-a", Some("other-project-session")).unwrap();
        assert_eq!(store.agent_list("p").unwrap().len(), 1);
        assert_eq!(store.agent_list("p2").unwrap().len(), 1);

        let raw = fs::read(dir.path().join("p/agents.json")).unwrap();
        assert!(!raw.starts_with(&[0xEF, 0xBB, 0xBF]));
        let text = String::from_utf8(raw).unwrap();
        assert!(!text.contains('\r'));
        assert!(text.ends_with('\n'));
        assert!(text.contains("\n  \"agents\": ["));
        assert!(text.contains("\n      \"agent_id\": \"dev-a\""));
    }

    #[test]
    fn agent_heartbeat_drain_deregister_and_stale_session() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        register(&store, "p", "dev-a", Some("session-a")).unwrap();
        let path = dir.path().join("p/agents.json");

        let before = fs::read(&path).unwrap();
        let err = store
            .agent_heartbeat("p", "dev-a", "old-session", None, None)
            .unwrap_err();
        assert!(matches!(err, StoreError::AgentSessionMismatch(_)), "{err}");
        assert_eq!(fs::read(&path).unwrap(), before);

        let hb = store
            .agent_heartbeat(
                "p",
                "dev-a",
                "session-a",
                Some(vec!["cli".into(), "cli".into()]),
                Some(120),
            )
            .unwrap();
        assert_eq!(hb.capabilities, ["cli"]);
        assert_eq!(hb.state, AgentState::Active);
        assert!(hb.last_seen_at >= hb.registered_at);

        let drained = store.agent_drain("p", "dev-a", "session-a").unwrap();
        assert_eq!(drained.state, AgentState::Draining);
        let before = fs::read(&path).unwrap();
        let repeated = store.agent_drain("p", "dev-a", "session-a").unwrap();
        assert_eq!(repeated, drained);
        assert_eq!(fs::read(&path).unwrap(), before);
        let reregistered = store
            .agent_register(
                "p",
                "dev-a",
                Some("session-a"),
                vec!["developer".into(), "tester".into()],
                vec!["cli".into()],
                None,
            )
            .unwrap();
        assert_eq!(reregistered.state, AgentState::Draining);
        let hb = store
            .agent_heartbeat("p", "dev-a", "session-a", None, None)
            .unwrap();
        assert_eq!(hb.state, AgentState::Draining);

        let before = fs::read(&path).unwrap();
        let err = store
            .agent_deregister("p", "dev-a", "old-session")
            .unwrap_err();
        assert!(matches!(err, StoreError::AgentSessionMismatch(_)), "{err}");
        assert_eq!(fs::read(&path).unwrap(), before);
        store.agent_deregister("p", "dev-a", "session-a").unwrap();
        assert!(store.agent_list("p").unwrap().is_empty());
        let err = store
            .agent_heartbeat("p", "dev-a", "session-a", None, None)
            .unwrap_err();
        assert!(matches!(err, StoreError::AgentNotRegistered(_)), "{err}");
    }

    #[test]
    fn concurrent_agent_register_has_one_winner_and_project_lock() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        let root = dir.path().to_path_buf();
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let root = root.clone();
                std::thread::spawn(move || {
                    register(
                        &Store::new(root),
                        "p",
                        "dev-race",
                        Some(&format!("session-{i}")),
                    )
                })
            })
            .collect();
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|r| matches!(r, Err(StoreError::AgentSessionConflict(_))))
                .count(),
            7
        );
        assert_eq!(store.agent_list("p").unwrap().len(), 1);

        let handles: Vec<_> = (0..4)
            .map(|i| {
                let root = root.clone();
                std::thread::spawn(move || {
                    register(
                        &Store::new(root),
                        "p",
                        &format!("dev-{i}"),
                        Some(&format!("independent-{i}")),
                    )
                    .unwrap()
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(store.agent_list("p").unwrap().len(), 5);
    }

    #[test]
    fn registration_expiry_replaces_session_without_touching_task_claims() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "legacy work");
        store.task_claim("p", 1, "dev-a", false, Some(600)).unwrap();
        register(&store, "p", "dev-a", Some("old-session")).unwrap();
        let tasks_before = tasks_bytes(&dir, "p");
        let path = dir.path().join("p/agents.json");
        let mut registry: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        registry["agents"][0]["registration_expires_at"] =
            serde_json::json!("2000-01-01T00:00:00Z");
        fs::write(
            &path,
            serde_json::to_string_pretty(&registry).unwrap() + "\n",
        )
        .unwrap();
        let expired_bytes = fs::read(&path).unwrap();

        let listed = store.agent_list("p").unwrap();
        assert_eq!(listed[0].session_id, "old-session");
        assert_eq!(fs::read(&path).unwrap(), expired_bytes, "list is read-only");
        assert_eq!(tasks_bytes(&dir, "p"), tasks_before);
        let err = store
            .agent_heartbeat("p", "dev-a", "old-session", None, None)
            .unwrap_err();
        assert!(matches!(err, StoreError::AgentSessionExpired(_)), "{err}");
        assert_eq!(fs::read(&path).unwrap(), expired_bytes);
        assert_eq!(tasks_bytes(&dir, "p"), tasks_before);

        let replacement = register(&store, "p", "dev-a", Some("old-session")).unwrap();
        assert_ne!(replacement.session_id, "old-session");
        assert_eq!(store.agent_list("p").unwrap().len(), 1);
        let err = store.agent_drain("p", "dev-a", "old-session").unwrap_err();
        assert!(matches!(err, StoreError::AgentSessionMismatch(_)), "{err}");
        store
            .agent_deregister("p", "dev-a", &replacement.session_id)
            .unwrap();
        assert_eq!(tasks_bytes(&dir, "p"), tasks_before);
        assert_eq!(
            store.task_get("p", 1).unwrap().task.claimed_by.as_deref(),
            Some("dev-a")
        );
    }

    #[test]
    fn corrupt_agents_registry_is_not_overwritten_and_legacy_tasks_work() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "legacy");
        let path = dir.path().join("p/agents.json");
        let broken = b"{ not json".to_vec();
        fs::write(&path, &broken).unwrap();
        assert!(matches!(store.agent_list("p"), Err(StoreError::Corrupt(_))));
        assert!(matches!(
            register(&store, "p", "dev-a", Some("session-a")),
            Err(StoreError::Corrupt(_))
        ));
        assert_eq!(fs::read(&path).unwrap(), broken);
        assert_eq!(
            store
                .task_next("p", "dev-a", None, false)
                .unwrap()
                .unwrap()
                .task
                .id,
            1
        );
        create_task(&store, "p", "still writable");
        assert_eq!(store.task_list("p", None, None, None).unwrap().len(), 2);
        assert_eq!(fs::read(&path).unwrap(), broken);
    }

    #[test]
    fn agent_registration_validates_roles_capabilities_session_and_ttl() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        for roles in [
            vec![],
            vec!["system".into()],
            vec!["человек".into()],
            vec!["Dev".into()],
        ] {
            let err = store
                .agent_register("p", "dev-a", None, roles, vec![], Some(60))
                .unwrap_err();
            assert!(
                matches!(
                    err,
                    StoreError::EmptyAgentRoles | StoreError::InvalidAgentRole(_)
                ),
                "{err}"
            );
        }
        for capability in ["", "has space", "bad/slash"] {
            let err = store
                .agent_register(
                    "p",
                    "dev-a",
                    None,
                    vec!["developer".into()],
                    vec![capability.into()],
                    Some(60),
                )
                .unwrap_err();
            assert!(matches!(err, StoreError::InvalidCapability(_)), "{err}");
        }
        assert!(matches!(
            register(&store, "p", "dev-a", Some("bad session")),
            Err(StoreError::InvalidSessionId(_))
        ));
        for ttl in [Some(0), Some(86_401)] {
            let err = store
                .agent_register("p", "dev-a", None, vec!["developer".into()], vec![], ttl)
                .unwrap_err();
            assert!(
                matches!(err, StoreError::InvalidRegistrationTtl(_)),
                "{err}"
            );
        }
        assert!(!dir.path().join("p/agents.json").exists());
    }

    fn register_worker(store: &Store, agent: &str, role: &str) -> AgentRegistration {
        store
            .agent_register(
                "p",
                agent,
                Some(&format!("session-{agent}")),
                vec![role.to_string()],
                vec![],
                Some(600),
            )
            .unwrap()
    }

    fn create_typed(
        store: &Store,
        subject: &str,
        work_type: &str,
        owner: Option<&str>,
    ) -> Result<TaskView> {
        store.task_create_with_work_type(
            "p",
            subject,
            "",
            Some("pending"),
            None,
            owner.map(str::to_string),
            None,
            Some(work_type),
        )
    }

    #[test]
    fn work_type_legacy_default_read_is_lazy_and_write_preserves_key_order() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "legacy");
        let path = dir.path().join("p/tasks.json");
        let mut data: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        data["tasks"][0]
            .as_object_mut()
            .unwrap()
            .remove("work_type");
        fs::write(&path, serde_json::to_vec_pretty(&data).unwrap()).unwrap();
        let before = fs::read(&path).unwrap();

        let legacy = store.task_get("p", 1).unwrap();
        assert_eq!(legacy.task.work_type, WorkType::General);
        assert_eq!(fs::read(&path).unwrap(), before);

        create_task(&store, "p", "second");
        let text = fs::read_to_string(&path).unwrap();
        let first = text.split("        },").next().unwrap();
        let status = first.find("\"status\"").unwrap();
        let work_type = first.find("\"work_type\"").unwrap();
        let priority = first.find("\"priority\"").unwrap();
        assert!(status < work_type && work_type < priority, "{first}");
        let data: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(
            data["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .all(|task| { task["work_type"] == "general" })
        );
    }

    #[test]
    fn typed_owner_matrix_is_enforced_without_mutation() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        let workers = [
            "leader",
            "manager",
            "analyst",
            "designer",
            "developer",
            "tester",
            "agent",
        ];
        for role in workers {
            register_worker(&store, role, role);
        }
        let matrix: [(&str, &[&str]); 7] = [
            ("general", &workers),
            ("analysis", &["analyst"]),
            ("design", &["designer"]),
            ("development", &["developer"]),
            ("testing", &["tester"]),
            ("coordination", &["leader", "manager"]),
            ("acceptance", &[]),
        ];
        for (work_type, allowed) in matrix {
            for role in workers {
                let path = dir.path().join("p/tasks.json");
                let before = fs::read(&path).unwrap();
                let result = create_typed(
                    &store,
                    &format!("{work_type}-{role}"),
                    work_type,
                    Some(role),
                );
                if allowed.contains(&role) {
                    assert_eq!(result.unwrap().task.work_type.as_str(), work_type);
                } else {
                    assert!(matches!(result, Err(StoreError::OwnerRoleMismatch { .. })));
                    assert_eq!(fs::read(&path).unwrap(), before);
                }
            }
        }

        let legacy = create_typed(&store, "legacy names", "general", Some("system")).unwrap();
        assert_eq!(legacy.task.owner.as_deref(), Some("system"));
        for work_type in ["analysis", "coordination", "acceptance"] {
            let before = tasks_bytes(&dir, "p");
            let err = create_typed(&store, "unknown", work_type, Some("developer2")).unwrap_err();
            assert!(matches!(err, StoreError::OwnerNotRegistered(_, _)), "{err}");
            assert_eq!(tasks_bytes(&dir, "p"), before);
        }
        let err = create_typed(&store, "bad type", "research", Some("developer")).unwrap_err();
        assert!(matches!(err, StoreError::InvalidWorkType(_)), "{err}");
    }

    #[test]
    fn update_checks_final_work_type_owner_pair_atomically() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        register_worker(&store, "dev-a", "developer");
        register_worker(&store, "qa-a", "tester");
        create_task(&store, "p", "change discipline");

        let updated = store
            .task_update_with_work_type(
                "p",
                1,
                None,
                None,
                None,
                None,
                None,
                Some(Some("dev-a".into())),
                None,
                Some("development"),
            )
            .unwrap();
        assert_eq!(updated.task.work_type, WorkType::Development);
        assert_eq!(updated.task.owner.as_deref(), Some("dev-a"));

        let before = tasks_bytes(&dir, "p");
        let err = store
            .task_update_with_work_type(
                "p",
                1,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some("testing"),
            )
            .unwrap_err();
        assert!(matches!(err, StoreError::OwnerRoleMismatch { .. }), "{err}");
        assert_eq!(tasks_bytes(&dir, "p"), before);

        let updated = store
            .task_update_with_work_type(
                "p",
                1,
                None,
                None,
                None,
                None,
                None,
                Some(Some("qa-a".into())),
                None,
                Some("testing"),
            )
            .unwrap();
        assert_eq!(updated.task.work_type, WorkType::Testing);
        assert_eq!(updated.task.owner.as_deref(), Some("qa-a"));

        let unassigned = store
            .task_update_with_work_type(
                "p",
                1,
                None,
                None,
                None,
                None,
                None,
                Some(None),
                None,
                Some("analysis"),
            )
            .unwrap();
        assert_eq!(unassigned.task.work_type, WorkType::Analysis);
        assert_eq!(unassigned.task.owner, None);
    }

    #[test]
    fn claimant_matrix_requires_compatible_active_worker_and_preserves_general() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        let workers = [
            "leader",
            "manager",
            "analyst",
            "designer",
            "developer",
            "tester",
            "agent",
        ];
        for role in workers {
            register_worker(&store, role, role);
        }
        let matrix: [(&str, &[&str]); 7] = [
            ("general", &workers),
            ("analysis", &["analyst"]),
            ("design", &["designer"]),
            ("development", &["developer"]),
            ("testing", &["tester"]),
            ("coordination", &["leader", "manager"]),
            ("acceptance", &[]),
        ];
        for (work_type, allowed) in matrix {
            for role in workers {
                let task = create_typed(
                    &store,
                    &format!("claim-{work_type}-{role}"),
                    work_type,
                    None,
                )
                .unwrap();
                let before = tasks_bytes(&dir, "p");
                let result = store.task_claim_with_session(
                    "p",
                    task.task.id,
                    role,
                    false,
                    None,
                    Some(&format!("session-{role}")),
                );
                if allowed.contains(&role) {
                    assert_eq!(result.unwrap().task.claimed_by.as_deref(), Some(role));
                } else {
                    assert!(matches!(result, Err(StoreError::ClaimRoleMismatch { .. })));
                    assert_eq!(tasks_bytes(&dir, "p"), before);
                }
            }
        }
        let legacy = create_task(&store, "p", "unregistered legacy");
        assert_eq!(
            store
                .task_claim("p", legacy.task.id, "developer2", false, None)
                .unwrap()
                .task
                .work_type,
            WorkType::General
        );
    }

    #[test]
    fn typed_claim_checks_session_state_and_live_noop_survives_deregistration() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_typed(&store, "development", "development", None).unwrap();
        let before = tasks_bytes(&dir, "p");
        let err = store
            .task_claim_with_session("p", 1, "dev-a", false, None, Some("session-dev-a"))
            .unwrap_err();
        assert!(matches!(err, StoreError::AgentNotRegistered(_)), "{err}");
        assert_eq!(tasks_bytes(&dir, "p"), before);

        register_worker(&store, "dev-a", "developer");
        let err = store
            .task_claim_with_session("p", 1, "dev-a", false, None, Some("old-session"))
            .unwrap_err();
        assert!(matches!(err, StoreError::AgentSessionMismatch(_)), "{err}");
        assert_eq!(tasks_bytes(&dir, "p"), before);
        store
            .task_claim_with_session("p", 1, "dev-a", false, None, None)
            .unwrap();

        store
            .agent_deregister("p", "dev-a", "session-dev-a")
            .unwrap();
        let before = tasks_bytes(&dir, "p");
        let own = store
            .task_claim_with_session("p", 1, "dev-a", false, None, Some("session-dev-a"))
            .unwrap();
        assert_eq!(own.task.status, Status::InProgress);
        assert_eq!(tasks_bytes(&dir, "p"), before);

        create_typed(&store, "draining", "development", None).unwrap();
        register_worker(&store, "dev-a", "developer");
        store.agent_drain("p", "dev-a", "session-dev-a").unwrap();
        let before = tasks_bytes(&dir, "p");
        let err = store.task_claim("p", 2, "dev-a", false, None).unwrap_err();
        assert!(matches!(err, StoreError::AgentSessionDraining(_)), "{err}");
        assert_eq!(tasks_bytes(&dir, "p"), before);

        store
            .agent_deregister("p", "dev-a", "session-dev-a")
            .unwrap();
        register_worker(&store, "dev-a", "developer");
        create_typed(&store, "expired", "development", None).unwrap();
        let path = dir.path().join("p/agents.json");
        let mut registry: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        registry["agents"][0]["registration_expires_at"] =
            serde_json::json!("2000-01-01T00:00:00Z");
        fs::write(&path, serde_json::to_vec_pretty(&registry).unwrap()).unwrap();
        let before = tasks_bytes(&dir, "p");
        let err = store.task_claim("p", 3, "dev-a", false, None).unwrap_err();
        assert!(matches!(err, StoreError::AgentSessionExpired(_)), "{err}");
        assert_eq!(tasks_bytes(&dir, "p"), before);
    }

    #[test]
    fn next_and_wait_share_role_and_session_eligibility() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        create_typed(&store, "code", "development", None).unwrap();
        create_typed(&store, "verify", "testing", None).unwrap();
        create_task(&store, "p", "legacy");
        register_worker(&store, "dev-a", "developer");
        register_worker(&store, "qa-a", "tester");
        register_worker(&store, "generic", "agent");

        for (agent, expected) in [("dev-a", 1), ("qa-a", 2), ("generic", 3), ("unknown", 3)] {
            let task = store.task_next("p", agent, None, false).unwrap().unwrap();
            assert_eq!(task.task.id, expected, "agent {agent}");
        }
        let (task, _) = store
            .task_wait_with_session("p", "qa-a", 1000, 50, Some("session-qa-a"))
            .unwrap();
        assert_eq!(task.unwrap().task.id, 2);
        let (task, _) = store.task_wait("p", "generic", 1000, 50).unwrap();
        assert_eq!(task.unwrap().task.id, 3);

        let err = store
            .task_next_with_session("p", "dev-a", None, false, Some("stale"))
            .unwrap_err();
        assert!(matches!(err, StoreError::AgentSessionMismatch(_)), "{err}");
        create_typed(&store, "human acceptance", "acceptance", None).unwrap();
        store.task_claim("p", 1, "dev-a", false, None).unwrap();
        store.task_claim("p", 2, "qa-a", false, None).unwrap();
        store.task_claim("p", 3, "generic", false, None).unwrap();
        let (task, _) = store.task_wait("p", "dev-a", 60, 50).unwrap();
        assert!(task.is_none());
    }

    #[test]
    fn corrupt_registry_fails_typed_closed_but_preserves_general_next_and_wait() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_typed(&store, "typed", "development", None).unwrap();
        create_task(&store, "p", "general");
        register_worker(&store, "dev-a", "developer");
        store.task_claim("p", 1, "dev-a", false, None).unwrap();

        let registry_path = dir.path().join("p/agents.json");
        let broken = b"{ not json".to_vec();
        fs::write(&registry_path, &broken).unwrap();
        for _ in 0..2 {
            let tasks_before = tasks_bytes(&dir, "p");
            let next = store
                .task_next("p", "generic", None, false)
                .unwrap()
                .unwrap();
            assert_eq!(next.task.id, 2);
            assert_eq!(next.task.work_type, WorkType::General);
            let (waited, _) = store.task_wait("p", "generic", 1000, 50).unwrap();
            assert_eq!(waited.unwrap().task.id, 2);
            assert_eq!(tasks_bytes(&dir, "p"), tasks_before);
            assert_eq!(fs::read(&registry_path).unwrap(), broken);

            if store.task_get("p", 1).unwrap().task.status == Status::InProgress {
                store.task_release("p", 1, "dev-a", false).unwrap();
            }
        }
        assert_eq!(store.task_get("p", 1).unwrap().task.status, Status::Pending);

        store
            .task_update(
                "p",
                2,
                None,
                None,
                None,
                Some("completed"),
                None,
                None,
                None,
            )
            .unwrap();
        assert!(
            store
                .task_next("p", "generic", None, false)
                .unwrap()
                .is_none()
        );
        let (waited, _) = store.task_wait("p", "generic", 60, 50).unwrap();
        assert!(waited.is_none());
        assert_eq!(fs::read(&registry_path).unwrap(), broken);
    }

    #[test]
    fn expired_typed_claim_rejects_incompatible_reclaim_without_audit() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_typed(&store, "recover", "development", None).unwrap();
        register_worker(&store, "dev-a", "developer");
        register_worker(&store, "dev-b", "developer");
        register_worker(&store, "analyst-a", "analyst");
        store.task_claim("p", 1, "dev-a", false, None).unwrap();
        let path = dir.path().join("p/tasks.json");
        let mut data: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        data["tasks"][0]["lease_until"] = serde_json::json!("2000-01-01T00:00:00Z");
        fs::write(&path, serde_json::to_vec_pretty(&data).unwrap()).unwrap();
        assert!(
            store
                .task_next("p", "analyst-a", None, false)
                .unwrap()
                .is_none()
        );

        let before = tasks_bytes(&dir, "p");
        let err = store
            .task_claim("p", 1, "analyst-a", false, None)
            .unwrap_err();
        assert!(matches!(err, StoreError::ClaimRoleMismatch { .. }), "{err}");
        assert_eq!(tasks_bytes(&dir, "p"), before);
        assert_eq!(store.comments_read("p", 1, None).unwrap().comments.len(), 0);

        assert_eq!(
            store
                .task_next("p", "dev-b", None, false)
                .unwrap()
                .unwrap()
                .task
                .id,
            1
        );
        store.task_claim("p", 1, "dev-b", false, None).unwrap();
        let comments = store.comments_read("p", 1, None).unwrap().comments;
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].role, "system");
    }

    #[test]
    fn typed_assignment_is_locked_during_live_claim_but_general_is_legacy() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        register_worker(&store, "dev-a", "developer");
        register_worker(&store, "qa-a", "tester");
        create_typed(&store, "locked", "development", Some("dev-a")).unwrap();
        store.task_claim("p", 1, "dev-a", false, None).unwrap();
        let before = tasks_bytes(&dir, "p");
        for (owner, work_type) in [(Some(Some("qa-a".into())), None), (None, Some("testing"))] {
            let err = store
                .task_update_with_work_type(
                    "p", 1, None, None, None, None, None, owner, None, work_type,
                )
                .unwrap_err();
            assert!(
                matches!(err, StoreError::ClaimedTaskAssignmentLocked(1)),
                "{err}"
            );
            assert_eq!(tasks_bytes(&dir, "p"), before);
        }

        create_task(&store, "p", "general");
        store.task_claim("p", 2, "dev-a", false, None).unwrap();
        store
            .task_update(
                "p",
                2,
                None,
                None,
                None,
                None,
                None,
                Some(Some("anyone".into())),
                None,
            )
            .unwrap();
        store.task_release("p", 1, "dev-a", false).unwrap();
        let handed_off = store
            .task_update_with_work_type(
                "p",
                1,
                None,
                None,
                None,
                None,
                None,
                Some(Some("qa-a".into())),
                None,
                Some("testing"),
            )
            .unwrap();
        assert_eq!(handed_off.task.work_type, WorkType::Testing);
        assert_eq!(handed_off.task.owner.as_deref(), Some("qa-a"));
    }

    #[test]
    fn typed_import_is_all_or_nothing_and_export_roundtrips_work_type() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        register_worker(&store, "dev-a", "developer");
        let items = crate::import::parse_checklist(
            "<!-- taskcraft: {\"work_type\":\"development\",\"owner\":\"dev-a\"} -->\n- typed\n",
        )
        .unwrap();
        let report = store
            .task_import("p", &items, None, None, None, true, false)
            .unwrap();
        assert_eq!(report.created[0].task.work_type, WorkType::Development);

        let invalid = crate::import::parse_checklist(
            "<!-- taskcraft: {\"work_type\":\"testing\",\"owner\":\"dev-a\"} -->\n- invalid\n- later\n",
        )
        .unwrap();
        let before = tasks_bytes(&dir, "p");
        let journal = dir.path().join("p/JOURNAL.md");
        let journal_before = fs::read(&journal).ok();
        let err = store
            .task_import("p", &invalid, None, None, None, true, false)
            .unwrap_err();
        assert!(matches!(err, StoreError::OwnerRoleMismatch { .. }), "{err}");
        assert_eq!(tasks_bytes(&dir, "p"), before);
        assert_eq!(fs::read(&journal).ok(), journal_before);

        let defaults = crate::import::parse_checklist("- default typed\n").unwrap();
        store
            .task_import_with_work_type(
                "p",
                &defaults,
                None,
                Some("dev-a".into()),
                None,
                true,
                false,
                Some("development"),
            )
            .unwrap();
        let exported = crate::export::render_checklist("p", &store.task_export("p", &[]).unwrap());
        assert!(exported.contains("\"work_type\":\"development\""));

        let destination_dir = TempDir::new().unwrap();
        let destination = Store::new(destination_dir.path());
        destination.project_create("p").unwrap();
        register_worker(&destination, "dev-a", "developer");
        let imported = destination
            .task_import(
                "p",
                &crate::import::parse_checklist(&exported).unwrap(),
                None,
                None,
                None,
                true,
                false,
            )
            .unwrap();
        assert_eq!(imported.created.len(), 2);
        assert!(imported.created.iter().all(|view| {
            view.task.work_type == WorkType::Development
                && view.task.owner.as_deref() == Some("dev-a")
        }));
    }

    // ── #79 attachments: файл + text_extract + read-view ────────────────────

    const MENU_BYTES: &[u8] = b"\xFF\xD8\xFF\xE0 fake jpeg payload";

    /// Source file OUTSIDE the project (a human points at a photo on disk).
    fn source_file(dir: &TempDir, name: &str, bytes: &[u8]) -> PathBuf {
        let src = dir.path().join("_src");
        fs::create_dir_all(&src).unwrap();
        let path = src.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    fn absolute(path: PathBuf) -> PathBuf {
        std::path::absolute(path).unwrap()
    }

    #[test]
    fn attach_copies_file_and_keeps_tasks_json_light() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "t");
        let before = store.task_get("p", 1).unwrap().task.updated_at;
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let src = source_file(&dir, "menu.jpg", MENU_BYTES);

        let v = store
            .task_attach("p", 1, &src, None, "меню на неделю", None, Some("human"))
            .unwrap();
        // light record: relative path, kind by extension, caption, sha256, author, time
        assert_eq!(v.file, "attachments/1/menu.jpg");
        assert_eq!(v.kind, AttachmentKind::Image);
        assert_eq!(v.caption, "меню на неделю");
        assert_eq!(v.sha256, crate::sha256::hex(MENU_BYTES));
        assert_eq!(v.sha256.len(), 64);
        assert_eq!(v.added_by.as_deref(), Some("human"));
        assert!(!v.added_at.is_empty());
        assert!(v.text_extract.is_none() && v.text_extract_path.is_none());
        assert!(!v.text_extract_truncated);
        // absolute path for multimodal clients + byte-for-byte round-trip
        assert_eq!(
            PathBuf::from(&v.path),
            absolute(dir.path().join("p/attachments/1/menu.jpg"))
        );
        assert_eq!(fs::read(&v.path).unwrap(), MENU_BYTES);
        // tasks.json stays notebook-readable and git-diffable: no binary payload inside
        let json = fs::read_to_string(dir.path().join("p/tasks.json")).unwrap();
        assert!(!json.contains("fake jpeg payload"), "{json}");
        assert!(json.contains("\"attachments\": ["));
        assert!(json.contains("\"sha256\": "));
        // read paths: task_get / task_list carry the same view, updated_at bumped
        let got = store.task_get("p", 1).unwrap();
        assert_eq!(got.task.attachments.len(), 1);
        assert_eq!(got.attachments.len(), 1);
        assert_eq!(got.attachments[0].file, "attachments/1/menu.jpg");
        assert!(got.task.updated_at > before, "updated_at must bump");
        assert_eq!(
            store.task_list("p", None, None, None).unwrap()[0]
                .attachments
                .len(),
            1
        );
        // serialized view carries the absolute path once, not the stored twin
        let view_json = serde_json::to_value(&got).unwrap();
        assert_eq!(
            view_json["attachments"][0]["path"],
            v.path.as_str(),
            "{view_json}"
        );
        assert!(view_json["attachments"][0]["text_extract"].is_null());
    }

    #[test]
    fn attach_rejects_oversized_source_and_writes_atomically() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "t");
        // A sparse file just over the ceiling: rejected before any read/write.
        let huge = dir.path().join("huge.bin");
        let f = fs::File::create(&huge).unwrap();
        f.set_len(MAX_ATTACHMENT_BYTES + 1).unwrap();
        drop(f);
        let before = fs::read(dir.path().join("p/tasks.json")).unwrap();
        let err = store
            .task_attach("p", 1, &huge, None, "", None, None)
            .unwrap_err();
        assert!(err.to_string().contains("128 MiB"), "{err}");
        assert_eq!(fs::read(dir.path().join("p/tasks.json")).unwrap(), before);
        assert!(!dir.path().join("p/attachments/1").exists());
        // A normal attach lands a complete file with no leftover temporary twin.
        let payload = b"\x89PNG\r\n\x1a\n payload";
        let src = source_file(&dir, "ok.png", payload);
        let v = store.task_attach("p", 1, &src, None, "", None, None).unwrap();
        assert_eq!(fs::read(&v.path).unwrap(), payload);
        let adir = dir.path().join("p/attachments/1");
        let leftover: Vec<_> = fs::read_dir(&adir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftover.is_empty(), "temporary file leaked: {leftover:?}");
    }

    #[test]
    fn attach_text_extract_is_normalized_and_inlined_with_limit() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "t");
        let img = source_file(&dir, "screen.png", b"\x89PNG\r\n\x1a\n fake");
        let long = "х".repeat(ATTACHMENT_TEXT_INLINE_LIMIT + 100);
        let txt = source_file(
            &dir,
            "screen.txt",
            format!("\u{feff}меню:\r\n- борщ\r\n- {long}").as_bytes(),
        );

        let v = store
            .task_attach("p", 1, &img, Some(&txt), "", None, None)
            .unwrap();
        assert_eq!(v.kind, AttachmentKind::Image);
        assert_eq!(v.added_by, None);
        // text lives in its own UTF-8 file next to the original: BOM stripped, LF, trailing newline
        let text_path = v.text_extract_path.clone().unwrap();
        assert_eq!(
            PathBuf::from(&text_path),
            absolute(dir.path().join("p/attachments/1/screen.txt"))
        );
        assert_eq!(v.file, "attachments/1/screen.png");
        let stored = fs::read_to_string(&text_path).unwrap();
        assert!(stored.starts_with("меню:\n- борщ\n- "), "{stored:.40}");
        assert!(stored.ends_with('\n'));
        assert!(!stored.contains('\r'));
        // inline copy is capped for the wire, the stored file keeps everything
        let inline = v.text_extract.as_deref().unwrap();
        assert_eq!(inline.chars().count(), ATTACHMENT_TEXT_INLINE_LIMIT);
        assert!(v.text_extract_truncated);
        // explicit full read returns the whole extract
        let full = store.attachment_read("p", 1, "screen.png", true).unwrap();
        assert_eq!(
            full.text_extract.as_deref().unwrap().chars().count(),
            stored.chars().count()
        );
        assert!(!full.text_extract_truncated);
        // default read is capped like the view
        let capped = store.attachment_read("p", 1, "screen.png", false).unwrap();
        assert!(capped.text_extract_truncated);
        assert_eq!(
            capped.text_extract.as_deref().unwrap().chars().count(),
            ATTACHMENT_TEXT_INLINE_LIMIT
        );
    }

    #[test]
    fn attach_kind_and_name_rules() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "t");
        let img = source_file(&dir, "shot.png", b"png");
        // explicit kind wins over the extension
        let shot = store
            .task_attach("p", 1, &img, None, "", Some("screenshot"), None)
            .unwrap();
        assert_eq!(shot.kind, AttachmentKind::Screenshot);
        // invalid kind: exact error, nothing written
        let before = fs::read(dir.path().join("p/tasks.json")).unwrap();
        assert!(matches!(
            store.task_attach("p", 1, &img, None, "", Some("photo"), None),
            Err(StoreError::AttachmentKindInvalid(k)) if k == "photo"
        ));
        assert_eq!(fs::read(dir.path().join("p/tasks.json")).unwrap(), before);
        // documents by extension; unknown extensions fall back to document
        let doc = source_file(&dir, "report.pdf", b"%PDF-1.7");
        assert_eq!(
            store
                .task_attach("p", 1, &doc, None, "", None, None)
                .unwrap()
                .kind,
            AttachmentKind::Document
        );
        let weird = source_file(&dir, "raw.bin", b"\x00\x01");
        assert_eq!(
            store
                .task_attach("p", 1, &weird, None, "", None, None)
                .unwrap()
                .kind,
            AttachmentKind::Document
        );
        // the same name twice does not overwrite the first file
        let second = store
            .task_attach("p", 1, &img, None, "", None, None)
            .unwrap();
        assert_ne!(second.file, shot.file);
        assert!(second.file.ends_with("shot-2.png"), "{}", second.file);
        assert_eq!(fs::read(&shot.path).unwrap(), b"png");
        // name sanitizing: separators and reserved characters never escape the dir
        assert_eq!(
            sanitize_attachment_name("a?b:c*.png").unwrap(),
            "a_b_c_.png"
        );
        assert_eq!(
            sanitize_attachment_name("  меню 1.png ").unwrap(),
            "меню 1.png"
        );
        assert!(sanitize_attachment_name("..").is_err());
        assert!(sanitize_attachment_name("").is_err());
        let long = format!("{}.png", "я".repeat(200));
        assert!(sanitize_attachment_name(&long).unwrap().chars().count() <= 120);
    }

    #[test]
    fn attachments_read_by_name_and_missing_errors() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "t");
        let src = source_file(&dir, "menu.jpg", MENU_BYTES);
        store
            .task_attach("p", 1, &src, None, "обед", None, Some("human"))
            .unwrap();
        // by file name and by stored relative path — same record
        let by_name = store.attachment_read("p", 1, "menu.jpg", false).unwrap();
        let by_rel = store
            .attachment_read("p", 1, "attachments/1/menu.jpg", false)
            .unwrap();
        assert_eq!(by_name.file, by_rel.file);
        assert_eq!(by_name.caption, "обед");
        assert!(matches!(
            store.attachment_read("p", 1, "ghost.jpg", false),
            Err(StoreError::AttachmentNotFound { .. })
        ));
        assert!(matches!(
            store.attachment_read("p", 99, "menu.jpg", false),
            Err(StoreError::TaskNotFound(99, _))
        ));
        assert_eq!(store.task_attachments("p", 1).unwrap().len(), 1);
        assert!(store.task_attachments("p", 2).is_err());
    }

    #[test]
    fn attachment_path_only_serves_recorded_files() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "t");
        let src = source_file(&dir, "menu.jpg", MENU_BYTES);
        store
            .task_attach("p", 1, &src, None, "", None, None)
            .unwrap();

        let ok = store.attachment_path("p", 1, "menu.jpg").unwrap();
        assert_eq!(ok, absolute(dir.path().join("p/attachments/1/menu.jpg")));
        // only files that a task record names are reachable: no traversal, no other project file
        for attack in [
            "..",
            "../project.json",
            "..\\project.json",
            "attachments/../project.json",
        ] {
            assert!(
                store.attachment_path("p", 1, attack).is_err(),
                "traversal must be refused: {attack}"
            );
        }
        // a record whose file vanished from disk is not served
        fs::remove_file(&ok).unwrap();
        assert!(store.attachment_path("p", 1, "menu.jpg").is_err());
    }

    #[test]
    fn attach_errors_do_not_mutate() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "t");
        let before = fs::read(dir.path().join("p/tasks.json")).unwrap();
        let missing = dir.path().join("_src/nope.jpg");
        assert!(matches!(
            store.task_attach("p", 1, &missing, None, "", None, None),
            Err(StoreError::AttachmentSourceNotFound(_))
        ));
        // directory instead of a file
        let img = source_file(&dir, "menu.jpg", MENU_BYTES);
        assert!(matches!(
            store.task_attach("p", 1, &dir.path().join("_src"), None, "", None, None),
            Err(StoreError::AttachmentSourceNotFile(_))
        ));
        // non-UTF-8 text extract
        let bad = source_file(&dir, "ocr.txt", &[0xFF, 0xFE, 0x00]);
        assert!(matches!(
            store.task_attach("p", 1, &img, Some(&bad), "", None, None),
            Err(StoreError::AttachmentTextNotUtf8(_))
        ));
        assert_eq!(fs::read(dir.path().join("p/tasks.json")).unwrap(), before);
        // deleted tasks take no attachments
        store
            .task_update("p", 1, None, None, None, Some("deleted"), None, None, None)
            .unwrap();
        assert!(matches!(
            store.task_attach("p", 1, &img, None, "", None, None),
            Err(StoreError::AttachmentTaskDeleted(1))
        ));
        // unknown task id
        assert!(matches!(
            store.task_attach("p", 42, &img, None, "", None, None),
            Err(StoreError::TaskNotFound(42, _))
        ));
    }

    #[test]
    fn legacy_file_without_attachments_reads_empty_and_is_not_rewritten() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "legacy");
        let path = dir.path().join("p/tasks.json");
        let mut data: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        data["tasks"][0]
            .as_object_mut()
            .unwrap()
            .remove("attachments");
        fs::write(&path, serde_json::to_vec_pretty(&data).unwrap()).unwrap();
        let before = fs::read(&path).unwrap();

        let view = store.task_get("p", 1).unwrap();
        assert!(view.task.attachments.is_empty());
        assert!(view.attachments.is_empty());
        assert_eq!(fs::read(&path).unwrap(), before, "read must not rewrite");
        // any later write migrates the file: every task carries the key
        create_task(&store, "p", "second");
        let text = fs::read_to_string(&path).unwrap();
        let data: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(
            data["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .all(|t| t["attachments"] == serde_json::json!([]))
        );
    }

    // ── #80 повторяющиеся таски: repeat + генерация следующего инстанса ─────

    fn weekly() -> Repeat {
        Repeat {
            interval_days: 7,
            anchor: RepeatAnchor::Completion,
        }
    }

    #[test]
    fn repeat_argument_parsing() {
        assert_eq!(parse_repeat_arg("7d").unwrap(), Some(weekly()));
        assert_eq!(parse_repeat_arg("7").unwrap(), Some(weekly()));
        assert_eq!(
            parse_repeat_arg(" 1 DAY ").unwrap().unwrap().interval_days,
            1
        );
        assert_eq!(parse_repeat_arg("30d").unwrap().unwrap().interval_days, 30);
        assert_eq!(parse_repeat_arg("off").unwrap(), None);
        assert_eq!(parse_repeat_arg("none").unwrap(), None);
        assert!(matches!(
            parse_repeat_arg("0d"),
            Err(StoreError::RepeatInterval(0))
        ));
        assert!(matches!(
            parse_repeat_arg("366d"),
            Err(StoreError::RepeatInterval(366))
        ));
        assert!(matches!(
            parse_repeat_arg("неделя"),
            Err(StoreError::RepeatInvalid(_))
        ));
        assert_eq!(
            parse_repeat_anchor("scheduled").unwrap(),
            RepeatAnchor::Scheduled
        );
        assert_eq!(
            parse_repeat_anchor("completion").unwrap(),
            RepeatAnchor::Completion
        );
        assert!(matches!(
            parse_repeat_anchor("weekly"),
            Err(StoreError::RepeatAnchorInvalid(_))
        ));
    }

    #[test]
    fn repeat_set_clear_noop_and_legacy_read() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "weekly audit");
        let path = dir.path().join("p/tasks.json");
        // legacy file without the field reads null and is not rewritten
        let mut data: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        data["tasks"][0].as_object_mut().unwrap().remove("repeat");
        fs::write(&path, serde_json::to_vec_pretty(&data).unwrap()).unwrap();
        let before = fs::read(&path).unwrap();
        let legacy = store.task_get("p", 1).unwrap();
        assert_eq!(legacy.task.repeat, None);
        assert_eq!(legacy.task.recurring_from, None);
        assert_eq!(fs::read(&path).unwrap(), before, "read must not rewrite");
        // set → persisted, key order lease_until < repeat < blocked_by
        let set = store.task_set_repeat("p", 1, Some(weekly())).unwrap();
        assert_eq!(set.task.repeat, Some(weekly()));
        let text = fs::read_to_string(&path).unwrap();
        let lease = text.find("\"lease_until\"").unwrap();
        let repeat = text.find("\"repeat\"").unwrap();
        let blocked = text.find("\"blocked_by\"").unwrap();
        assert!(lease < repeat && repeat < blocked, "{text}");
        assert!(text.contains("\"recurring_from\": null"));
        // no-op: same value writes nothing and does not bump updated_at
        let bytes = fs::read(&path).unwrap();
        let same = store.task_set_repeat("p", 1, Some(weekly())).unwrap();
        assert_eq!(same.task.updated_at, set.task.updated_at);
        assert_eq!(fs::read(&path).unwrap(), bytes, "no-op must not write");
        // off → null, and a completion no longer spawns
        let off = store.task_set_repeat("p", 1, None).unwrap();
        assert_eq!(off.task.repeat, None);
        store
            .task_update(
                "p",
                1,
                None,
                None,
                None,
                Some("completed"),
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(store.task_list("p", None, None, None).unwrap().len(), 1);
        // deleted tasks refuse the change
        store
            .task_create("p", "gone", "", None, None, None, None)
            .unwrap();
        store
            .task_update("p", 2, None, None, None, Some("deleted"), None, None, None)
            .unwrap();
        assert!(matches!(
            store.task_set_repeat("p", 2, Some(weekly())),
            Err(StoreError::RepeatDeletedTask(2))
        ));
    }

    #[test]
    fn completion_spawns_exactly_one_next_instance() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        store
            .task_create(
                "p",
                "weekly audit",
                "сверить логи",
                Some("pending"),
                Some("high"),
                None,
                None,
            )
            .unwrap();
        store.task_set_repeat("p", 1, Some(weekly())).unwrap();
        store
            .comment_add("p", 1, "human", "человек", "цикл 1 закрыт вручную")
            .unwrap();
        store
            .task_update(
                "p",
                1,
                None,
                None,
                Some("итог цикла 1"),
                None,
                None,
                None,
                None,
            )
            .unwrap();
        store
            .task_update(
                "p",
                1,
                None,
                None,
                None,
                Some("completed"),
                None,
                None,
                None,
            )
            .unwrap();

        let tasks = store.task_list("p", None, None, None).unwrap();
        assert_eq!(tasks.len(), 2, "exactly one next instance");
        let next = tasks.iter().find(|t| t.task.id == 2).unwrap();
        assert_eq!(next.task.status, Status::Pending);
        assert_eq!(next.task.subject, "weekly audit");
        assert_eq!(next.task.description, "сверить логи");
        assert_eq!(next.task.priority, Priority::High);
        assert_eq!(next.task.repeat, Some(weekly()));
        assert_eq!(next.task.recurring_from, Some(1));
        assert_eq!(next.task.result, "");
        assert!(next.task.blocked_by.is_empty());
        assert!(next.task.claimed_by.is_none());
        assert!(next.task.claimed_at.is_none());
        assert!(next.task.lease_until.is_none());
        assert!(!next.task.human_accepted);
        // the closed cycle keeps its history: result, comments, attachments list
        let old = store.task_get("p", 1).unwrap();
        assert_eq!(old.task.status, Status::Completed);
        assert_eq!(old.task.result, "итог цикла 1");
        assert_eq!(old.task.repeat, Some(weekly()));
        assert_eq!(store.comments_read("p", 1, None).unwrap().comments.len(), 1);
        // the generation is journaled, the file stays valid and is written once
        let journal = store.journal_read("p", None).unwrap();
        assert!(
            journal.iter().any(|e| e.text.contains("next instance #2")),
            "{journal:?}"
        );
        let persisted: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.path().join("p/tasks.json")).unwrap()).unwrap();
        assert_eq!(persisted["tasks"].as_array().unwrap().len(), 2);
        assert_eq!(persisted["next_id"], 3);
    }

    #[test]
    fn reopen_and_recomplete_does_not_duplicate() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "weekly audit");
        store.task_set_repeat("p", 1, Some(weekly())).unwrap();
        let complete = |status: &str| {
            store
                .task_update("p", 1, None, None, None, Some(status), None, None, None)
                .unwrap();
        };
        complete("completed");
        assert_eq!(store.task_list("p", None, None, None).unwrap().len(), 2);
        // reopen the closed cycle and close it again: the link already exists → no dup
        complete("pending");
        complete("in_progress");
        complete("completed");
        let tasks = store.task_list("p", None, None, None).unwrap();
        assert_eq!(tasks.len(), 2, "reopen must not duplicate the instance");
        assert_eq!(
            tasks
                .iter()
                .filter(|t| t.task.recurring_from == Some(1))
                .count(),
            1
        );
        // a hand-created task never spawns anything
        store
            .task_create("p", "one-off", "", None, None, None, None)
            .unwrap();
        store
            .task_update(
                "p",
                3,
                None,
                None,
                None,
                Some("completed"),
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(store.task_list("p", None, None, None).unwrap().len(), 3);
    }

    #[test]
    fn next_instance_drops_blocked_by_and_attachment_records() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "blocker");
        store
            .task_create(
                "p",
                "recurring with links",
                "",
                None,
                None,
                None,
                Some(vec![1]),
            )
            .unwrap();
        store.task_set_repeat("p", 2, Some(weekly())).unwrap();
        let src = dir.path().join("menu.jpg");
        fs::write(&src, b"\xff\xd8 fake").unwrap();
        store
            .task_attach("p", 2, &src, None, "цикл 1", None, None)
            .unwrap();
        store
            .task_update(
                "p",
                2,
                None,
                None,
                None,
                Some("completed"),
                None,
                None,
                None,
            )
            .unwrap();

        let next = store.task_get("p", 3).unwrap();
        assert_eq!(next.task.recurring_from, Some(2));
        assert!(
            next.task.blocked_by.is_empty(),
            "closed-cycle links are not copied: {:?}",
            next.task.blocked_by
        );
        assert!(
            next.task.attachments.is_empty() && next.attachments.is_empty(),
            "attachment records belong to the closed cycle"
        );
        // the closed cycle keeps its own attachment and files
        let old = store.task_get("p", 2).unwrap();
        assert_eq!(old.task.attachments.len(), 1);
        assert!(Path::new(&old.attachments[0].path).is_file());
    }

    #[test]
    fn status_route_completion_spawns_next_instance() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "board route audit");
        store.task_set_repeat("p", 1, Some(weekly())).unwrap();
        store.task_set_status("p", 1, "completed", None).unwrap();
        let tasks = store.task_list("p", None, None, None).unwrap();
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[1].task.recurring_from, Some(1));
    }

    #[test]
    fn workflow_passed_completion_spawns_next_instance() {
        let (_dir, store) = bus_setup();
        store
            .task_create("p", "release audit", "", Some("pending"), None, None, None)
            .unwrap();
        store.task_set_repeat("p", 1, Some(weekly())).unwrap();
        store
            .task_workflow(
                "p",
                1,
                WorkflowAction::Start {
                    expected: "ok".into(),
                },
            )
            .unwrap();
        register_worker(&store, "dev", "developer");
        register_worker(&store, "tester", "tester");
        store
            .task_claim_with_session("p", 1, "dev", false, None, Some("session-dev"))
            .unwrap();
        store
            .task_workflow(
                "p",
                1,
                WorkflowAction::Submit {
                    worker: Worker {
                        agent: "dev".into(),
                        session: "session-dev".into(),
                        attempt: 1,
                    },
                    revision: "rev-1".into(),
                    summary: "готово".into(),
                },
            )
            .unwrap();
        store
            .task_claim_with_session("p", 1, "tester", false, None, Some("session-tester"))
            .unwrap();
        store
            .task_workflow(
                "p",
                1,
                WorkflowAction::Verify {
                    worker: Worker {
                        agent: "tester".into(),
                        session: "session-tester".into(),
                        attempt: 2,
                    },
                    report: Report {
                        revision: "rev-1".into(),
                        check: "cargo test".into(),
                        observed: "ok".into(),
                        exit_code: 0,
                    },
                },
            )
            .unwrap();
        let tasks = store.task_list("p", None, None, None).unwrap();
        assert_eq!(
            tasks.len(),
            2,
            "verified completion spawns the next instance"
        );
        assert_eq!(tasks[0].task.status, Status::Completed);
        assert_eq!(tasks[1].task.recurring_from, Some(1));
        assert_eq!(tasks[1].task.status, Status::Pending);
        assert_eq!(tasks[1].task.repeat, Some(weekly()));
    }

    // #112: operator verified-workflow texts carry the same caps as #98/#108.
    #[test]
    fn workflow_operator_text_is_bounded() {
        let (dir, store) = bus_setup();
        let path = dir.path().join("p/tasks.json");
        store
            .task_create("p", "caps", "", Some("pending"), None, None, None)
            .unwrap();
        store
            .task_workflow(
                "p",
                1,
                WorkflowAction::Start {
                    expected: "ok".into(),
                },
            )
            .unwrap();
        register_worker(&store, "dev", "developer");
        register_worker(&store, "tester", "tester");
        store
            .task_claim_with_session("p", 1, "dev", false, None, Some("session-dev"))
            .unwrap();
        let dev = Worker {
            agent: "dev".into(),
            session: "session-dev".into(),
            attempt: 1,
        };
        let before = std::fs::read(&path).unwrap();
        let err = store
            .task_workflow(
                "p",
                1,
                WorkflowAction::Checkpoint {
                    worker: dev.clone(),
                    note: "x".repeat(MAX_COMMENT_BYTES + 1),
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("checkpoint note"), "{err}");
        let err = store
            .task_workflow(
                "p",
                1,
                WorkflowAction::Submit {
                    worker: dev.clone(),
                    revision: "rev-1".into(),
                    summary: "x".repeat(MAX_TASK_TEXT_BYTES + 1),
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("result"), "{err}");
        assert_eq!(before, std::fs::read(&path).unwrap());
        // Texts exactly at the limits are accepted.
        store
            .task_workflow(
                "p",
                1,
                WorkflowAction::Checkpoint {
                    worker: dev.clone(),
                    note: "x".repeat(MAX_COMMENT_BYTES),
                },
            )
            .unwrap();
        store
            .task_workflow(
                "p",
                1,
                WorkflowAction::Submit {
                    worker: dev,
                    revision: "rev-1".into(),
                    summary: "x".repeat(MAX_TASK_TEXT_BYTES),
                },
            )
            .unwrap();
        store
            .task_claim_with_session("p", 1, "tester", false, None, Some("session-tester"))
            .unwrap();
        let tester = Worker {
            agent: "tester".into(),
            session: "session-tester".into(),
            attempt: 2,
        };
        let before = std::fs::read(&path).unwrap();
        let err = store
            .task_workflow(
                "p",
                1,
                WorkflowAction::Reject {
                    worker: tester.clone(),
                    reason: "x".repeat(MAX_COMMENT_BYTES + 1),
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("reject reason"), "{err}");
        let err = store
            .task_workflow(
                "p",
                1,
                WorkflowAction::Verify {
                    worker: tester.clone(),
                    report: Report {
                        revision: "rev-1".into(),
                        check: "x".repeat(MAX_COMMENT_BYTES + 1),
                        observed: "ok".into(),
                        exit_code: 0,
                    },
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("check"), "{err}");
        let err = store
            .task_workflow(
                "p",
                1,
                WorkflowAction::Verify {
                    worker: tester.clone(),
                    report: Report {
                        revision: "rev-1".into(),
                        check: "cargo test".into(),
                        observed: "x".repeat(MAX_CHECK_OUTPUT_BYTES + 1),
                        exit_code: 0,
                    },
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("observed"), "{err}");
        assert_eq!(before, std::fs::read(&path).unwrap());
        // An observation exactly at the run-check output cap is accepted.
        store
            .task_workflow(
                "p",
                1,
                WorkflowAction::Verify {
                    worker: tester,
                    report: Report {
                        revision: "rev-1".into(),
                        check: "cargo test".into(),
                        observed: "x".repeat(MAX_CHECK_OUTPUT_BYTES),
                        exit_code: 0,
                    },
                },
            )
            .unwrap();
    }

    // #114: Start.expected persists in tasks.json; comment-sized cap as #98.
    #[test]
    fn workflow_start_expected_is_bounded() {
        let (dir, store) = bus_setup();
        let path = dir.path().join("p/tasks.json");
        store
            .task_create("p", "caps", "", Some("pending"), None, None, None)
            .unwrap();
        let before = std::fs::read(&path).unwrap();
        let err = store
            .task_workflow(
                "p",
                1,
                WorkflowAction::Start {
                    expected: "x".repeat(MAX_COMMENT_BYTES + 1),
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("expected"), "{err}");
        assert_eq!(before, std::fs::read(&path).unwrap());
        // Expected exactly at the limit is accepted and persisted.
        store
            .task_workflow(
                "p",
                1,
                WorkflowAction::Start {
                    expected: "x".repeat(MAX_COMMENT_BYTES),
                },
            )
            .unwrap();
        let flow = store.task_get("p", 1).unwrap().task.workflow.unwrap();
        assert_eq!(flow.expected.len(), MAX_COMMENT_BYTES);
    }

    // ── #85 стадия ревью: статус review, reviewer, request/return/approve ───

    fn in_review(store: &Store) -> TaskView {
        store
            .task_update(
                "p",
                1,
                None,
                None,
                None,
                Some("in_progress"),
                None,
                Some(Some("dev".into())),
                None,
            )
            .unwrap();
        store.task_review_request("p", 1, "lead").unwrap()
    }

    #[test]
    fn review_status_parse_and_allowed_list() {
        assert_eq!(Status::Review.as_str(), "review");
        assert_eq!(Status::parse("review").unwrap(), Status::Review);
        assert_eq!(Status::Review.to_string(), "review");
        assert!(ALLOWED_STATUSES.contains("in_progress, review, testing"));
        // the exact error text lists the 9th status as well
        assert_eq!(
            StoreError::InvalidStatus("done".into()).to_string(),
            "invalid status: 'done' (allowed: backlog, refinement, pending, in_progress, review, testing, blocked, completed, deleted)"
        );
    }

    #[test]
    fn reviewer_field_is_additive_and_skipped_when_absent() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "t");
        let path = dir.path().join("p/tasks.json");
        // legacy file without the key reads as None and is not rewritten
        let mut data: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        data["tasks"][0].as_object_mut().unwrap().remove("reviewer");
        fs::write(&path, serde_json::to_vec_pretty(&data).unwrap()).unwrap();
        let before = fs::read(&path).unwrap();
        assert_eq!(store.task_get("p", 1).unwrap().task.reviewer, None);
        assert_eq!(fs::read(&path).unwrap(), before, "read must not rewrite");
        // an unrelated write leaves the key absent (skip_serializing_if none)
        store
            .task_update("p", 1, None, Some("desc"), None, None, None, None, None)
            .unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("\"reviewer\""), "{text}");
        // set → key present right after owner; clear → key gone again
        let set = store
            .task_update_with_reviewer(
                "p",
                1,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(Some("lead".into())),
            )
            .unwrap();
        assert_eq!(set.task.reviewer.as_deref(), Some("lead"));
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            text.find("\"owner\"").unwrap() < text.find("\"reviewer\"").unwrap(),
            "{text}"
        );
        let cleared = store
            .task_update_with_reviewer(
                "p",
                1,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(None),
            )
            .unwrap();
        assert_eq!(cleared.task.reviewer, None);
        assert!(!fs::read_to_string(&path).unwrap().contains("\"reviewer\""));
        // absent field = unchanged (semantics of owner)
        store
            .task_update_with_reviewer(
                "p",
                1,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(Some("qa".into())),
            )
            .unwrap();
        let same = store
            .task_update_with_reviewer("p", 1, None, None, None, None, None, None, None, None, None)
            .unwrap();
        assert_eq!(same.task.reviewer.as_deref(), Some("qa"));
        // no-op on the same value does not bump updated_at
        let bytes = fs::read(&path).unwrap();
        let noop = store
            .task_update_with_reviewer(
                "p",
                1,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(Some("qa".into())),
            )
            .unwrap();
        assert_eq!(noop.task.updated_at, same.task.updated_at);
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn review_request_is_idempotent_and_records_the_actor() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "dev work");
        // request needs in_progress
        assert_eq!(
            store
                .task_review_request("p", 1, "lead")
                .unwrap_err()
                .to_string(),
            "task #1 must be in progress (current status: pending)"
        );
        store
            .task_update(
                "p",
                1,
                None,
                None,
                None,
                Some("in_progress"),
                None,
                None,
                None,
            )
            .unwrap();
        let review = store.task_review_request("p", 1, "lead").unwrap();
        assert_eq!(review.task.status, Status::Review);
        assert_eq!(review.task.reviewer.as_deref(), Some("lead"));
        // idempotent: the second request writes nothing and keeps updated_at
        let bytes = fs::read(dir.path().join("p/tasks.json")).unwrap();
        let again = store.task_review_request("p", 1, "lead").unwrap();
        assert_eq!(again.task.status, Status::Review);
        assert_eq!(again.task.updated_at, review.task.updated_at);
        assert_eq!(fs::read(dir.path().join("p/tasks.json")).unwrap(), bytes);
        // review is neither claimable nor offered by next
        assert!(store.task_claim("p", 1, "dev-a", false, None).is_err());
        assert!(
            store
                .task_next("p", "dev-a", None, false)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn review_return_needs_a_reason_and_appends_exactly_one_comment() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "dev work");
        in_review(&store);
        store
            .comment_add("p", 1, "human", "человек", "прошлый комментарий")
            .unwrap();
        let tasks_path = dir.path().join("p/tasks.json");
        let comments_path = dir.path().join("p/comments/1.json");
        let tasks_before = fs::read(&tasks_path).unwrap();
        let comments_before = fs::read(&comments_path).unwrap();

        for empty in ["", "   "] {
            assert_eq!(
                store
                    .task_review_return("p", 1, "lead", "agent", empty)
                    .unwrap_err()
                    .to_string(),
                "review reason must not be empty"
            );
            assert_eq!(fs::read(&tasks_path).unwrap(), tasks_before);
            assert_eq!(fs::read(&comments_path).unwrap(), comments_before);
        }
        // wrong status → exact text, nothing mutated
        store
            .task_update(
                "p",
                1,
                None,
                None,
                None,
                Some("in_progress"),
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(
            store
                .task_review_return("p", 1, "lead", "agent", "почему-то")
                .unwrap_err()
                .to_string(),
            "task #1 must be in review (current status: in_progress)"
        );
        store.task_review_request("p", 1, "lead").unwrap();
        let commented = store
            .task_review_return("p", 1, "lead", "agent", "  нужен тест на пустой ответ  ")
            .unwrap();
        assert_eq!(commented.task.status, Status::InProgress);
        assert_eq!(commented.task.reviewer.as_deref(), Some("lead"));
        let comments = store.comments_read("p", 1, None).unwrap().comments;
        assert_eq!(comments.len(), 2, "exactly one new comment");
        let last = comments.last().unwrap();
        assert_eq!(last.author, "lead");
        assert_eq!(last.role, "agent");
        assert_eq!(last.text, "нужен тест на пустой ответ", "reason is trimmed");
        assert_eq!(comments[0].text, "прошлый комментарий");
        // next_id advanced, both files valid JSON
        let raw: serde_json::Value =
            serde_json::from_slice(&fs::read(&comments_path).unwrap()).unwrap();
        assert_eq!(raw["next_id"], 3);
    }

    #[test]
    fn review_approve_goes_to_completed_or_testing() {
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "dev work");
        // wrong status → exact text
        assert_eq!(
            store
                .task_review_approve("p", 1, "lead", None)
                .unwrap_err()
                .to_string(),
            "task #1 must be in review (current status: pending)"
        );
        in_review(&store);
        let approved = store.task_review_approve("p", 1, "qa", None).unwrap();
        assert_eq!(approved.task.status, Status::Completed);
        assert_eq!(approved.task.reviewer.as_deref(), Some("qa"));
        assert!(
            !approved.task.human_accepted,
            "approval is not human acceptance"
        );
        // --to testing
        store
            .task_update(
                "p",
                1,
                None,
                None,
                None,
                Some("in_progress"),
                None,
                None,
                None,
            )
            .unwrap();
        store.task_review_request("p", 1, "lead").unwrap();
        let testing = store
            .task_review_approve("p", 1, "lead", Some("testing"))
            .unwrap();
        assert_eq!(testing.task.status, Status::Testing);
        // invalid target refused without mutation
        store.task_review_request("p", 1, "lead").ok();
        store
            .task_update(
                "p",
                1,
                None,
                None,
                None,
                Some("in_progress"),
                None,
                None,
                None,
            )
            .unwrap();
        store.task_review_request("p", 1, "lead").unwrap();
        let before = fs::read(dir.path().join("p/tasks.json")).unwrap();
        assert_eq!(
            store
                .task_review_approve("p", 1, "lead", Some("done"))
                .unwrap_err()
                .to_string(),
            "invalid review target: 'done' (allowed: testing)"
        );
        assert_eq!(fs::read(dir.path().join("p/tasks.json")).unwrap(), before);
    }

    #[test]
    fn review_approve_to_completed_spawns_the_recurring_instance() {
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "routine");
        store.task_set_repeat("p", 1, Some(weekly())).unwrap();
        in_review(&store);
        store.task_review_approve("p", 1, "lead", None).unwrap();
        let tasks = store.task_list("p", None, None, None).unwrap();
        assert_eq!(tasks.len(), 2, "approval closes the cycle → next instance");
        assert_eq!(tasks[1].task.recurring_from, Some(1));
    }

    #[test]
    fn reviewer_read_shape_always_has_the_key() {
        // #84: the board reads `reviewer` from the view, so the JSON carries null while the
        // file stays clean (skip_serializing_if none, §83).
        let (dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "t");
        let view = store.task_get("p", 1).unwrap();
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(json["reviewer"], serde_json::Value::Null);
        assert!(
            !fs::read_to_string(dir.path().join("p/tasks.json"))
                .unwrap()
                .contains("\"reviewer\"")
        );
        // after a review round the same key carries the value in both shapes
        store
            .task_update(
                "p",
                1,
                None,
                None,
                None,
                Some("in_progress"),
                None,
                None,
                None,
            )
            .unwrap();
        store.task_review_request("p", 1, "lead").unwrap();
        let json = serde_json::to_value(store.task_get("p", 1).unwrap()).unwrap();
        assert_eq!(json["reviewer"], "lead");
        assert!(
            fs::read_to_string(dir.path().join("p/tasks.json"))
                .unwrap()
                .contains("\"reviewer\": \"lead\"")
        );
    }

    #[test]
    fn review_operations_refuse_routed_tasks() {
        // A5: a verified-workflow card keeps its own semantics — review ops must refuse it.
        let (_dir, store) = bus_setup();
        store
            .task_create("p", "routed", "", Some("pending"), None, None, None)
            .unwrap();
        store
            .task_workflow(
                "p",
                1,
                WorkflowAction::Start {
                    expected: "ok".into(),
                },
            )
            .unwrap();
        let refused = "use task workflow to change a routed task";
        for result in [
            store.task_review_request("p", 1, "lead").map(|_| ()),
            store
                .task_review_return("p", 1, "lead", "agent", "причина")
                .map(|_| ()),
            store.task_review_approve("p", 1, "lead", None).map(|_| ()),
        ] {
            assert_eq!(result.unwrap_err().to_string(), refused);
        }
        // the routed task is untouched: still queued for development with no review fields
        let routed = store.task_get("p", 1).unwrap();
        assert!(routed.task.workflow.is_some());
        assert_eq!(routed.task.status, Status::Pending);
        assert_eq!(routed.task.reviewer, None);
        // an unrouted card with the same subject keeps working
        store
            .task_create("p", "plain", "", Some("in_progress"), None, None, None)
            .unwrap();
        let plain = store.task_review_request("p", 2, "lead").unwrap();
        assert_eq!(plain.task.status, Status::Review);
    }

    #[test]
    fn any_to_any_transitions_stay_allowed() {
        // AC12: the review stage adds no gate — in_progress → completed still works.
        let (_dir, store) = setup();
        store.project_create("p").unwrap();
        create_task(&store, "p", "direct close");
        let via_update = store
            .task_update(
                "p",
                1,
                None,
                None,
                None,
                Some("completed"),
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(via_update.task.status, Status::Completed);
        create_task(&store, "p", "direct close via board");
        let via_route = store.task_set_status("p", 2, "completed", None).unwrap();
        assert_eq!(via_route.task.status, Status::Completed);
        // review itself is reachable from any status through the plain update path
        create_task(&store, "p", "manual review");
        let manual = store
            .task_update("p", 3, None, None, None, Some("review"), None, None, None)
            .unwrap();
        assert_eq!(manual.task.status, Status::Review);
    }
}
