//! MCP stdio server (rmcp SDK): 8 tools per docs/storage-and-tools-spec.md.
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
             decision log (journal_append/journal_read). Statuses: backlog, refinement, \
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
    fn router_exposes_exactly_the_eight_tools() {
        let router = TaskCraftServer::tool_router();
        let mut names: Vec<String> = router
            .list_all()
            .into_iter()
            .map(|t| t.name.to_string())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "journal_append",
                "journal_read",
                "project_create",
                "project_list",
                "task_create",
                "task_get",
                "task_list",
                "task_update",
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
        assert_eq!(error_text(&r), "project not found: 'ghost'");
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
