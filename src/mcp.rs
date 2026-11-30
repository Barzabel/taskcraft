//! MCP stdio server (rmcp SDK): 15 tools per docs/storage-and-tools-spec.md §12.3
//! and docs/bus-spec.md §5.1 (8 since v0.1 + task_claim/task_release/task_next (#46)
//! + task_comment_add/task_comments_read (#47) + task_wait (#49) + task_heartbeat (#50)).
//!
//! Success: isError false, structuredContent = value, content[0].text = same JSON.
//! Domain errors: isError true, text = message from the spec templates.
//! Unknown tool / schema-violating arguments: JSON-RPC -32602 (handled by rmcp).

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ProtocolVersion, ServerCapabilities, ServerConfig};
use rmcp::{ServerHandler, ServiceExt, tool, tool_handler, tool_router, transport};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::store::{Store, StoreError};

fn ok<T: serde::Serialize>(value: T) -> CallToolResult {
    CallToolResult::structured(serde_json::to_value(value).expect("serialize tool result"))
}

fn err(e: StoreError) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(e.to_string())])
}

/// Distinguishes a missing field (None) from an explicit null (Some(None)).
fn double_option<'de, D, T>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Deserialize::deserialize(de)?))
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ProjectCreateArgs {
    /// Project name: 1-100 chars, no \ / : * ? " < > | characters, not '.'/'..',
    /// no trailing dot or space.
    pub name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TaskCreateArgs {
    /// Project name (must exist).
    pub project: String,
    /// Short task subject.
    pub subject: String,
    /// Detailed description (default "").
    #[serde(default)]
    pub description: Option<String>,
    /// Initial status: backlog|refinement|pending|in_progress|testing|blocked|completed
    /// (default pending; deleted is not allowed on create).
    #[serde(default)]
    pub status: Option<String>,
    /// Priority: low|medium|high|critical (default medium).
    #[serde(default)]
    pub priority: Option<String>,
    /// Owner name (default null).
    #[serde(default)]
    pub owner: Option<String>,
    /// Ids of tasks in the same project that block this one (default []).
    #[serde(default)]
    pub blocked_by: Option<Vec<u64>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TaskUpdateArgs {
    /// Project name.
    pub project: String,
    /// Task id within the project.
    pub id: u64,
    /// New subject (absent = unchanged).
    #[serde(default)]
    pub subject: Option<String>,
    /// New description (absent = unchanged, "" = clear).
    #[serde(default)]
    pub description: Option<String>,
    /// Executor's final answer: files, evidence, commands (absent = unchanged, "" = clear)
    #[serde(default)]
    pub result: Option<String>,
    /// New status (any of the 8, including deleted).
    #[serde(default)]
    pub status: Option<String>,
    /// New priority: low|medium|high|critical (absent = unchanged).
    #[serde(default)]
    pub priority: Option<String>,
    /// New owner; explicit null unassigns, absent = unchanged.
    #[serde(default, deserialize_with = "double_option")]
    pub owner: Option<Option<String>>,
    /// Replacement blocked_by list (absent = unchanged).
    #[serde(default)]
    pub blocked_by: Option<Vec<u64>>,
    /// Human confirmation (§11) — NOT settable via MCP: any explicit value (even false)
    /// is rejected with an error; only a human sets it via the UI.
    #[serde(default)]
    pub human_accepted: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TaskListArgs {
    /// Project name.
    pub project: String,
    /// Filter by status; deleted tasks are hidden unless status="deleted".
    #[serde(default)]
    pub status: Option<String>,
    /// Filter by owner name.
    #[serde(default)]
    pub owner: Option<String>,
    /// Filter by priority: low|medium|high|critical.
    #[serde(default)]
    pub priority: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TaskGetArgs {
    /// Project name.
    pub project: String,
    /// Task id within the project.
    pub id: u64,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct JournalAppendArgs {
    /// Project name.
    pub project: String,
    /// Journal entry text (may be multiline).
    pub text: String,
    /// Optional author (agent or human name).
    #[serde(default)]
    pub author: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct JournalReadArgs {
    /// Project name.
    pub project: String,
    /// Return only the last N entries.
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TaskClaimArgs {
    /// Project name.
    pub project: String,
    /// Task id within the project.
    pub id: u64,
    /// Agent id claiming the task: 1..64 chars of A-Za-z0-9._-
    pub agent: String,
    /// Refuse a task whose owner is somebody else (default false).
    #[serde(default)]
    pub require_owner: Option<bool>,
    /// Lease length in seconds, 60..86400 (default 600 = 10 minutes).
    #[serde(default)]
    pub lease_ttl: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TaskReleaseArgs {
    /// Project name.
    pub project: String,
    /// Task id within the project.
    pub id: u64,
    /// Agent id that holds the claim.
    pub agent: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TaskHeartbeatArgs {
    /// Project name.
    pub project: String,
    /// Task id within the project.
    pub id: u64,
    /// Agent id that holds the claim.
    pub agent: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TaskNextArgs {
    /// Project name.
    pub project: String,
    /// Agent id asking for work: 1..64 chars of A-Za-z0-9._-
    pub agent: String,
    /// Author role hint (человек, leader, manager, analyst, designer, developer, tester,
    /// agent, system). Not a filter in v0.5 — informational only.
    #[serde(default)]
    pub role: Option<String>,
    /// Only tasks with no owner or owned by this agent (default false).
    #[serde(default)]
    pub require_owner: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TaskWaitArgs {
    /// Project name.
    pub project: String,
    /// Agent id waiting for work: 1..64 chars of A-Za-z0-9._-
    pub agent: String,
    /// Maximum wait time in milliseconds (1..300000, default 30000).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Poll interval in milliseconds (50..5000, default 200).
    #[serde(default)]
    pub poll_ms: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TaskCommentAddArgs {
    /// Project name.
    pub project: String,
    /// Task id the comment belongs to.
    pub id: u64,
    /// Author name: free string (who exactly, e.g. "developer2").
    pub author: String,
    /// Author role, one of the fixed set: человек, leader, manager, analyst, designer,
    /// developer, tester, agent, system.
    pub role: String,
    /// Comment text, non-empty after trim. Append-only: a correction is a NEW comment.
    pub text: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TaskCommentsReadArgs {
    /// Project name.
    pub project: String,
    /// Task id.
    pub id: u64,
    /// Return only the last N comments.
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Clone)]
pub struct TaskCraftServer {
    store: Store,
}

impl TaskCraftServer {
    pub fn new(store: Store) -> Self {
        Self { store }
    }
}

#[tool_router]
impl TaskCraftServer {
    #[tool(description = "List all projects (name and creation time).")]
    fn project_list(&self) -> CallToolResult {
        match self.store.project_list() {
            Ok(v) => ok(v),
            Err(e) => err(e),
        }
    }

    #[tool(description = "Create a new project (a directory under the data root).")]
    fn project_create(
        &self,
        Parameters(args): Parameters<ProjectCreateArgs>,
    ) -> CallToolResult {
        match self.store.project_create(&args.name) {
            Ok(v) => ok(v),
            Err(e) => err(e),
        }
    }

    #[tool(description = "Create a task. Returns the task with its new id and computed blocks.")]
    fn task_create(
        &self,
        Parameters(args): Parameters<TaskCreateArgs>,
    ) -> CallToolResult {
        match self.store.task_create(
            &args.project,
            &args.subject,
            args.description.as_deref().unwrap_or(""),
            args.status.as_deref(),
            args.priority.as_deref(),
            args.owner,
            args.blocked_by,
        ) {
            Ok(v) => ok(v),
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "Update a task: subject, description, result (executor's final answer; \"\" clears), status (8 values incl. deleted), priority (low/medium/high/critical), owner (null unassigns), blocked_by (full replacement). Absent fields are unchanged."
    )]
    fn task_update(
        &self,
        Parameters(args): Parameters<TaskUpdateArgs>,
    ) -> CallToolResult {
        // §11: the field is explicit in the schema so an agent gets a refusal
        // instead of serde silently dropping an unknown key. Nothing is applied.
        if args.human_accepted.is_some() {
            return CallToolResult::error(vec![ContentBlock::text(
                "human_accepted can only be set by human via UI",
            )]);
        }
        match self.store.task_update(
            &args.project,
            args.id,
            args.subject.as_deref(),
            args.description.as_deref(),
            args.result.as_deref(),
            args.status.as_deref(),
            args.priority.as_deref(),
            args.owner,
            args.blocked_by,
        ) {
            Ok(v) => ok(v),
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "List tasks by ascending id. Deleted tasks are hidden unless status='deleted'. Optional owner and priority filters."
    )]
    fn task_list(
        &self,
        Parameters(args): Parameters<TaskListArgs>,
    ) -> CallToolResult {
        match self.store.task_list(
            &args.project,
            args.status.as_deref(),
            args.owner.as_deref(),
            args.priority.as_deref(),
        ) {
            Ok(v) => ok(v),
            Err(e) => err(e),
        }
    }

    #[tool(description = "Get one task by id (including deleted tasks).")]
    fn task_get(&self, Parameters(args): Parameters<TaskGetArgs>) -> CallToolResult {
        match self.store.task_get(&args.project, args.id) {
            Ok(v) => ok(v),
            Err(e) => err(e),
        }
    }

    #[tool(description = "Append one entry to the project journal (JOURNAL.md, append-only).")]
    fn journal_append(
        &self,
        Parameters(args): Parameters<JournalAppendArgs>,
    ) -> CallToolResult {
        match self
            .store
            .journal_append(&args.project, &args.text, args.author.as_deref())
        {
            Ok(v) => ok(v),
            Err(e) => err(e),
        }
    }

    #[tool(description = "Read the project journal in file order; limit = last N entries.")]
    fn journal_read(
        &self,
        Parameters(args): Parameters<JournalReadArgs>,
    ) -> CallToolResult {
        match self.store.journal_read(&args.project, args.limit) {
            Ok(v) => ok(v),
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "Claim a pending task for this agent (atomic; bus-spec 3.1). Sets status=in_progress plus claimed_by/claimed_at/lease_until (now + lease_ttl, default 600 s, allowed 60..86400). Only pending tasks can be claimed, plus an in_progress task whose lease expired (re-claim, #50: the previous holder is recorded in a role=system comment and the task data is kept); claiming your own live claim is a no-op (updated_at unchanged). require_owner=true refuses a task owned by another agent. Errors: \"invalid status for claim: '<st>' (allowed: pending)\", \"task #N already claimed by '<agent>'\", \"task #N is assigned to '<owner>', not '<agent>'\", \"invalid agent: '<v>' (allowed: 1..64 chars of A-Za-z0-9._-)\", \"invalid lease_ttl: <n> (allowed: 60..86400)\"."
    )]
    fn task_claim(&self, Parameters(args): Parameters<TaskClaimArgs>) -> CallToolResult {
        match self.store.task_claim(
            &args.project,
            args.id,
            &args.agent,
            args.require_owner.unwrap_or(false),
            args.lease_ttl,
        ) {
            Ok(v) => ok(v),
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "Release a claim (bus-spec 3.2): in_progress -> pending and clears claimed_by/claimed_at/lease_until. Errors: \"task #N is not claimed by '<agent>'\", \"task #N is not in progress\". The --force variant (somebody else's claim with an expired lease) exists in the CLI only."
    )]
    fn task_release(&self, Parameters(args): Parameters<TaskReleaseArgs>) -> CallToolResult {
        match self.store.task_release(&args.project, args.id, &args.agent, false) {
            Ok(v) => ok(v),
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "Renew this agent's claim (heartbeat, bus-spec 3.4, T6/#50): sets lease_until = now + 600 s and updated_at = now; status stays in_progress and claimed_at keeps the moment of the claim. Nothing else on the task changes. Errors: \"task #N is not claimed by '<agent>'\" (another agent's claim), \"task #N is not in progress\"."
    )]
    fn task_heartbeat(&self, Parameters(args): Parameters<TaskHeartbeatArgs>) -> CallToolResult {
        match self.store.task_heartbeat(&args.project, args.id, &args.agent) {
            Ok(v) => ok(v),
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "Next work item for this agent (bus-spec 3.3): claim free (never claimed or its lease expired, #50), status pending or an abandoned in_progress, every blocked_by task completed or deleted, and (when require_owner) owner is null or this agent. Ordered by priority (critical>high>medium>low) then ascending id. Returns null when there is no work - that is NOT an error. role is an informational hint, not a filter."
    )]
    fn task_next(&self, Parameters(args): Parameters<TaskNextArgs>) -> CallToolResult {
        match self.store.task_next(
            &args.project,
            &args.agent,
            args.role.as_deref(),
            args.require_owner.unwrap_or(false),
        ) {
            Ok(Some(v)) => ok(v),
            Ok(None) => ok(serde_json::Value::Null),
            Err(e) => err(e),
        }
    }

    
    #[tool(
        description = "Long-poll wait for the next available task for an agent (bus-spec 4.1). Returns the first available task (same filter as task_next with require_owner=true) or null on timeout with waited_ms. Does not hold the lock; reads snapshots with poll_ms interval. Does not mutate files. timeout_ms (1..300000, default 30000), poll_ms (50..5000, default 200). Returns {task: Task|null, waited_ms: u64}."
    )]
    fn task_wait(&self, Parameters(args): Parameters<TaskWaitArgs>) -> CallToolResult {
        let timeout_ms = args.timeout_ms.unwrap_or(30000);
        let poll_ms = args.poll_ms.unwrap_or(200);
        match self.store.task_wait(
            &args.project,
            &args.agent,
            timeout_ms,
            poll_ms,
        ) {
            Ok((Some(v), waited_ms)) => ok(serde_json::json!({ "task": v, "waited_ms": waited_ms })),
            Ok((None, waited_ms)) => ok(serde_json::json!({ "task": null, "waited_ms": waited_ms })),
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "Add a comment to a task (append-only, bus-spec 2.5). author is a free string, role must be one of человек/leader/manager/analyst/designer/developer/tester/agent/system, text must be non-empty. Comments live in comments/<task_id>.json, never in tasks.json, and do NOT change the task's updated_at. Editing is not supported - a correction is a new comment. Errors: \"invalid role: '<r>' (allowed: человек, leader, manager, analyst, designer, developer, tester, agent, system)\", \"comment text must not be empty\", \"comment author must not be empty\", \"task not found: #<id> in project '<p>'\"."
    )]
    fn task_comment_add(
        &self,
        Parameters(args): Parameters<TaskCommentAddArgs>,
    ) -> CallToolResult {
        match self
            .store
            .comment_add(&args.project, args.id, &args.author, &args.role, &args.text)
        {
            Ok(c) => ok(c),
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "Read the comments of a task: { task_id, comments[] } ordered by created_at then id; limit returns the last N. A task without a comments file returns an empty list - that is not an error."
    )]
    fn task_comments_read(
        &self,
        Parameters(args): Parameters<TaskCommentsReadArgs>,
    ) -> CallToolResult {
        match self.store.comments_read(&args.project, args.id, args.limit) {
            Ok(v) => ok(v),
            Err(e) => err(e),
        }
    }
}

#[tool_handler]
impl ServerHandler for TaskCraftServer {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::new(ServerCapabilities::builder().enable_tools().build());
        info.protocol_version = ProtocolVersion::LATEST_WITH_INITIALIZE;
        info.server_info = Implementation::new("taskcraft", env!("CARGO_PKG_VERSION"));
        info.instructions = Some(
            "Local per-project task tracker. Create a project first (project_create), \
             then manage tasks (task_create/task_update/task_list/task_get) and keep a \
             decision log (journal_append/journal_read). Agents coordinate through the bus: \
             task_claim (atomic claim of a pending or lease-expired task, lease 600 s by \
             default), task_heartbeat (renew your lease), task_release, \
             task_next (next claimable, unblocked task; null means no work), \
             task_wait (long-poll for work). \
             Discuss work with append-only comments carrying the author role \
             (task_comment_add/task_comments_read). \
             Statuses: backlog, refinement, \
             pending, in_progress, testing, blocked, completed, deleted. Priorities: low, medium, \
             high, critical (default medium). Data is human-readable \
             under <data-root>/<project>/."
                .into(),
        );
        info
    }
}

/// Run the MCP server over stdio until the client disconnects (EOF → exit 0).
pub async fn serve_stdio(store: Store) -> anyhow::Result<()> {
    let service = TaskCraftServer::new(store)
        .serve(transport::stdio())
        .await?;
    service.waiting().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    fn server() -> (TempDir, TaskCraftServer) {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        store.project_create("p").unwrap();
        (dir, TaskCraftServer::new(store))
    }

    fn structured(r: &CallToolResult) -> Value {
        assert_eq!(r.is_error, Some(false), "unexpected tool error: {r:?}");
        let sc = r.structured_content.clone().expect("structuredContent");
        let text = r.content[0].as_text().expect("text block").text.clone();
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), sc);
        sc
    }

    fn error_text(r: &CallToolResult) -> String {
        assert_eq!(r.is_error, Some(true));
        r.content[0].as_text().expect("text block").text.clone()
    }

    #[test]
    fn router_exposes_exactly_fifteen_tools() {
        let router = TaskCraftServer::tool_router();
        let mut names: Vec<String> = router
            .list_all()
            .into_iter()
            .map(|t| t.name.to_string())
            .collect();
        names.sort();
        // Д19: 8 (v0.1) → 11 после #46 → 13 после #47 → 14 после #49 → 15 после #50 (heartbeat).
        assert_eq!(
            names,
            [
                "journal_append",
                "journal_read",
                "project_create",
                "project_list",
                "task_claim",
                "task_comment_add",
                "task_comments_read",
                "task_create",
                "task_get",
                "task_heartbeat",
                "task_list",
                "task_next",
                "task_release",
                "task_update",
                "task_wait",
            ]
        );
    }

    #[test]
    fn tool_project_list_and_create() {
        let (_dir, s) = server();
        let v = structured(&s.project_list());
        assert_eq!(v[0]["name"], "p");
        let v = structured(&s.project_create(Parameters(ProjectCreateArgs {
            name: "q".into(),
        })));
        assert_eq!(v["name"], "q");
        let r = s.project_create(Parameters(ProjectCreateArgs { name: "q".into() }));
        assert_eq!(error_text(&r), "project already exists: 'q'");
    }

    #[test]
    fn tool_task_create() {
        let (_dir, s) = server();
        let v = structured(&s.task_create(Parameters(TaskCreateArgs {
            project: "p".into(),
            subject: "Кириллица".into(),
            description: Some("описание".into()),
            status: Some("in_progress".into()),
            priority: None,
            owner: Some("dev".into()),
            blocked_by: None,
        })));
        assert_eq!(v["id"], 1);
        assert_eq!(v["subject"], "Кириллица");
        assert_eq!(v["status"], "in_progress");
        assert_eq!(v["owner"], "dev");
        assert_eq!(v["blocks"], json!([]));
        let r = s.task_create(Parameters(TaskCreateArgs {
            project: "p".into(),
            subject: " ".into(),
            description: None,
            status: None,
            priority: None,
            owner: None,
            blocked_by: None,
        }));
        assert_eq!(error_text(&r), "task subject must not be empty");
    }

    #[test]
    fn tool_task_update() {
        let (_dir, s) = server();
        s.task_create(Parameters(TaskCreateArgs {
            project: "p".into(),
            subject: "t".into(),
            description: None,
            status: None,
            priority: None,
            owner: Some("dev".into()),
            blocked_by: None,
        }));
        // explicit null unassigns owner
        let args: TaskUpdateArgs =
            serde_json::from_value(json!({"project": "p", "id": 1, "owner": null})).unwrap();
        let v = structured(&s.task_update(Parameters(args)));
        assert_eq!(v["owner"], Value::Null);
        // absent owner keeps value
        let args: TaskUpdateArgs =
            serde_json::from_value(json!({"project": "p", "id": 1, "subject": "t2"})).unwrap();
        assert!(args.owner.is_none());
        let v = structured(&s.task_update(Parameters(args)));
        assert_eq!(v["subject"], "t2");
        let args: TaskUpdateArgs =
            serde_json::from_value(json!({"project": "p", "id": 99, "subject": "x"})).unwrap();
        assert_eq!(
            error_text(&s.task_update(Parameters(args))),
            "task not found: #99 in project 'p'"
        );
    }

    #[test]
    fn tool_task_update_result_set_absent_clear() {
        let (_dir, s) = server();
        s.task_create(Parameters(TaskCreateArgs {
            project: "p".into(),
            subject: "t".into(),
            description: None,
            status: None,
            priority: None,
            owner: None,
            blocked_by: None,
        }));
        // create never accepts result: always ""
        let v = structured(&s.task_get(Parameters(TaskGetArgs {
            project: "p".into(),
            id: 1,
        })));
        assert_eq!(v["result"], "");
        // set
        let args: TaskUpdateArgs = serde_json::from_value(
            json!({"project": "p", "id": 1, "result": "итог: файлы, доказательства"}),
        )
        .unwrap();
        let v = structured(&s.task_update(Parameters(args)));
        assert_eq!(v["result"], "итог: файлы, доказательства");
        // absent = unchanged
        let args: TaskUpdateArgs =
            serde_json::from_value(json!({"project": "p", "id": 1, "subject": "t2"})).unwrap();
        assert!(args.result.is_none());
        let v = structured(&s.task_update(Parameters(args)));
        assert_eq!(v["result"], "итог: файлы, доказательства");
        // "" = clear
        let args: TaskUpdateArgs =
            serde_json::from_value(json!({"project": "p", "id": 1, "result": ""})).unwrap();
        let v = structured(&s.task_update(Parameters(args)));
        assert_eq!(v["result"], "");
        // get/list JSON expose result
        let v = structured(&s.task_get(Parameters(TaskGetArgs {
            project: "p".into(),
            id: 1,
        })));
        assert_eq!(v["result"], "");
        let lst = structured(&s.task_list(Parameters(TaskListArgs {
            project: "p".into(),
            status: None,
            owner: None,
            priority: None,
        })));
        assert_eq!(lst[0]["result"], "");
    }

    #[test]
    fn tool_task_create_ignores_extra_result_key() {
        let (_dir, s) = server();
        // serde silently ignores the unknown key; create always yields ""
        let args: TaskCreateArgs = serde_json::from_value(
            json!({"project": "p", "subject": "t", "result": "попытка"}),
        )
        .unwrap();
        let v = structured(&s.task_create(Parameters(args)));
        assert_eq!(v["result"], "");
    }

    #[test]
    fn tool_task_list_and_get() {
        let (_dir, s) = server();
        s.task_create(Parameters(TaskCreateArgs {
            project: "p".into(),
            subject: "a".into(),
            description: None,
            status: None,
            priority: None,
            owner: None,
            blocked_by: None,
        }));
        let args: TaskUpdateArgs =
            serde_json::from_value(json!({"project": "p", "id": 1, "status": "deleted"})).unwrap();
        s.task_update(Parameters(args));
        let v = structured(&s.task_list(Parameters(TaskListArgs {
            project: "p".into(),
            status: None,
            owner: None,
            priority: None,
        })));
        assert_eq!(v.as_array().unwrap().len(), 0);
        let v = structured(&s.task_list(Parameters(TaskListArgs {
            project: "p".into(),
            status: Some("deleted".into()),
            owner: None,
            priority: None,
        })));
        assert_eq!(v[0]["id"], 1);
        // task_get returns deleted too
        let v = structured(&s.task_get(Parameters(TaskGetArgs {
            project: "p".into(),
            id: 1,
        })));
        assert_eq!(v["status"], "deleted");
        let r = s.task_get(Parameters(TaskGetArgs {
            project: "p".into(),
            id: 5,
        }));
        assert_eq!(error_text(&r), "task not found: #5 in project 'p'");
    }

    #[test]
    fn tool_journal_append_and_read() {
        let (_dir, s) = server();
        let v = structured(&s.journal_read(Parameters(JournalReadArgs {
            project: "p".into(),
            limit: None,
        })));
        assert_eq!(v.as_array().unwrap().len(), 0);
        let v = structured(&s.journal_append(Parameters(JournalAppendArgs {
            project: "p".into(),
            text: "решение: делаем так".into(),
            author: Some("analyst".into()),
        })));
        assert_eq!(v["author"], "analyst");
        let v = structured(&s.journal_read(Parameters(JournalReadArgs {
            project: "p".into(),
            limit: Some(1),
        })));
        assert_eq!(v[0]["text"], "решение: делаем так");
        let r = s.journal_append(Parameters(JournalAppendArgs {
            project: "p".into(),
            text: "".into(),
            author: None,
        }));
        assert_eq!(error_text(&r), "journal text must not be empty");
    }

    #[test]
    fn tool_errors_for_missing_project() {
        let (_dir, s) = server();
        let r = s.task_list(Parameters(TaskListArgs {
            project: "ghost".into(),
            status: None,
            owner: None,
            priority: None,
        }));
        // DEF-4/#60: the tool error names the data dir that was searched plus the hint.
        let text = error_text(&r);
        assert!(
            text.starts_with("project 'ghost' not found in data dir '"),
            "{text}"
        );
        assert!(text.contains("--data-dir <path>"), "{text}");
        assert!(text.contains("TASKCRAFT_DATA_DIR"), "{text}");
    }

    #[test]
    fn tool_testing_status_create_update_filter() {
        let (_dir, s) = server();
        let args: TaskCreateArgs = serde_json::from_value(
            json!({"project": "p", "subject": "t", "status": "testing"}),
        )
        .unwrap();
        let v = structured(&s.task_create(Parameters(args)));
        assert_eq!(v["status"], "testing");
        s.task_create(Parameters(TaskCreateArgs {
            project: "p".into(),
            subject: "d".into(),
            description: None,
            status: None,
            priority: None,
            owner: None,
            blocked_by: None,
        })); // 2, pending
        let args: TaskUpdateArgs =
            serde_json::from_value(json!({"project": "p", "id": 2, "status": "testing"})).unwrap();
        let v = structured(&s.task_update(Parameters(args)));
        assert_eq!(v["status"], "testing");
        let v = structured(&s.task_list(Parameters(TaskListArgs {
            project: "p".into(),
            status: Some("testing".into()),
            owner: None,
            priority: None,
        })));
        assert_eq!(v.as_array().unwrap().len(), 2);
    }

    #[test]
    fn tool_priority_default_update_and_filter() {
        let (_dir, s) = server();
        // absent priority → medium
        let v = structured(&s.task_create(Parameters(TaskCreateArgs {
            project: "p".into(),
            subject: "a".into(),
            description: None,
            status: None,
            priority: None,
            owner: None,
            blocked_by: None,
        })));
        assert_eq!(v["priority"], "medium");
        // explicit priority on create
        let args: TaskCreateArgs = serde_json::from_value(
            json!({"project": "p", "subject": "b", "priority": "critical"}),
        )
        .unwrap();
        let v = structured(&s.task_create(Parameters(args)));
        assert_eq!(v["priority"], "critical");
        // invalid priority → domain error with the exact message
        let args: TaskCreateArgs = serde_json::from_value(
            json!({"project": "p", "subject": "c", "priority": "urgent"}),
        )
        .unwrap();
        assert_eq!(
            error_text(&s.task_create(Parameters(args))),
            "invalid priority: 'urgent' (allowed: low, medium, high, critical)"
        );
        // update priority; absent priority keeps the value
        let args: TaskUpdateArgs =
            serde_json::from_value(json!({"project": "p", "id": 1, "priority": "high"})).unwrap();
        let v = structured(&s.task_update(Parameters(args)));
        assert_eq!(v["priority"], "high");
        let args: TaskUpdateArgs =
            serde_json::from_value(json!({"project": "p", "id": 1, "subject": "a2"})).unwrap();
        assert!(args.priority.is_none());
        let v = structured(&s.task_update(Parameters(args)));
        assert_eq!(v["priority"], "high");
        // list filter by priority
        let v = structured(&s.task_list(Parameters(TaskListArgs {
            project: "p".into(),
            status: None,
            owner: None,
            priority: Some("high".into()),
        })));
        assert_eq!(v.as_array().unwrap().len(), 1);
        assert_eq!(v[0]["id"], 1);
        let args: TaskListArgs =
            serde_json::from_value(json!({"project": "p", "priority": "urgent"})).unwrap();
        assert_eq!(
            error_text(&s.task_list(Parameters(args))),
            "invalid priority: 'urgent' (allowed: low, medium, high, critical)"
        );
    }

    #[test]
    fn tool_task_update_rejects_human_accepted() {
        let (_dir, s) = server();
        s.task_create(Parameters(TaskCreateArgs {
            project: "p".into(),
            subject: "t".into(),
            description: None,
            status: Some("completed".into()),
            priority: None,
            owner: None,
            blocked_by: None,
        }));
        // explicit true (plus another field) → exact error, nothing at all changes
        let args: TaskUpdateArgs = serde_json::from_value(
            json!({"project": "p", "id": 1, "human_accepted": true, "subject": "t2"}),
        )
        .unwrap();
        assert_eq!(
            error_text(&s.task_update(Parameters(args))),
            "human_accepted can only be set by human via UI"
        );
        let v = structured(&s.task_get(Parameters(TaskGetArgs {
            project: "p".into(),
            id: 1,
        })));
        assert_eq!(v["human_accepted"], json!(false));
        assert_eq!(v["subject"], "t");
        // explicit false is rejected too
        let args: TaskUpdateArgs =
            serde_json::from_value(json!({"project": "p", "id": 1, "human_accepted": false}))
                .unwrap();
        assert_eq!(
            error_text(&s.task_update(Parameters(args))),
            "human_accepted can only be set by human via UI"
        );
        // absent → normal update path works
        let args: TaskUpdateArgs =
            serde_json::from_value(json!({"project": "p", "id": 1, "subject": "t3"})).unwrap();
        assert!(args.human_accepted.is_none());
        let v = structured(&s.task_update(Parameters(args)));
        assert_eq!(v["subject"], "t3");
        assert_eq!(v["human_accepted"], json!(false));
        // read paths expose the field as bool
        let lst = structured(&s.task_list(Parameters(TaskListArgs {
            project: "p".into(),
            status: None,
            owner: None,
            priority: None,
        })));
        assert_eq!(lst[0]["human_accepted"], json!(false));
        // create never accepts the field: extra key silently ignored, always false
        let args: TaskCreateArgs =
            serde_json::from_value(json!({"project": "p", "subject": "c", "human_accepted": true}))
                .unwrap();
        let v = structured(&s.task_create(Parameters(args)));
        assert_eq!(v["human_accepted"], json!(false));
    }
}
