//! `taskcraft-cli ui`: kanban board over the per-project file store.
//!
//! Binds 127.0.0.1 only, serves one embedded HTML page (no external assets),
//! JSON read endpoints per docs/storage-and-tools-spec.md §4/§17 and human write routes:
//!   GET  /api/projects                         -> [{"name","created_at","task_count"}]
//!   POST /api/projects                         -> create {name} through Store::project_create
//!   GET/POST /api/workspace                    -> read catalog or change primary with expected
//!   POST /api/jira?project=<n>                 -> preview or confirm an offline import
//!   POST /api/tasks/{id}/plan?project=<n>      -> preview or create children from a checklist
//!   POST /api/tasks/{id}/personal?project=<n>  -> take, finish, reopen ordinary work
//!   GET  /api/project?project=<name>           -> editable metadata + ABOUT.md
//!   POST /api/project/edit?project=<name>      -> human edit {author, description?, links?, about?}
//!   GET  /api/tasks?project=<name>             -> {"project","tasks":[Task]} (deleted hidden)
//!   POST /api/tasks                            -> create (payload {project,subject,description?,priority?})
//!   POST /api/tasks/{id}/transfer?project=<n>  -> backlog -> in_progress + owner
//!   POST /api/tasks/{id}/accept?project=<n>    -> set/unset human_accepted (completed only)
//!   POST /api/tasks/{id}/status?project=<n>    -> manual status change (payload {status, owner?})
//!   POST /api/tasks/{id}/edit?project=<n>      -> edit subject/description/priority/owner/blocked_by
//!   GET/POST /api/tasks/{id}/comments?project=<n> -> read/append comments
//!   GET  /attachments/{id}/{name}?project=<n>  -> original bytes of a recorded attachment (#79)
//! Write security (checked BEFORE the payload is parsed): Content-Type must be
//! application/json (else 415); Origin (if present) and Host must match the ACTUAL
//! bind port — `127.0.0.1:<port>` / `localhost:<port>` (else 403). Since #59/DEF-10
//! the allowlist is derived from `--port`, not hardcoded to 7878, so an independent
//! UI acceptance run on a temp port needs no header spoofing. Rejected requests
//! never mutate files.
//!   404/500 -> {"error": "<text>"}; anything but GET/POST-on-write-routes -> 405.

use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use crate::board_manager::Board;
use crate::store::{Store, StoreError, TaskView};

pub const DEFAULT_PORT: u16 = 7878;
/// Console hint printed on start (§8.1: «read-only» is misleading since v0.4).
pub const START_HINT: &str = "write: human via UI; Ctrl+C to stop";
const INDEX_HTML: &str = include_str!("ui/index.html");
const MAX_HEAD_BYTES: usize = 16 * 1024;
/// #98: a general ceiling on any request body, enforced before allocation so a
/// local script cannot exhaust the UI server's memory with a huge Content-Length.
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

/// Exact §11 write-security and validation error texts (tests/probes assert them).
const ERR_MEDIA_TYPE: &str = "unsupported media type: Content-Type must be application/json";
const ERR_EMPTY_OWNER: &str = "transfer owner must not be empty";

/// §11 Origin/Host allowlist texts, parameterised by the ACTUAL bind port (#59/DEF-10).
/// For the default port the wording is byte-identical to the previous constants.
fn err_origin(port: u16) -> String {
    format!(
        "forbidden Origin: only http://127.0.0.1:{port} and http://localhost:{port} are allowed"
    )
}

fn err_host(port: u16) -> String {
    format!("forbidden Host: only 127.0.0.1:{port} and localhost:{port} are allowed")
}

#[derive(Serialize)]
struct ProjectWithCount {
    name: String,
    created_at: String,
    task_count: usize,
}

/// Run the board server until Ctrl+C. Prints the URL on start.
pub async fn serve(store: Store, port: u16, manager: Option<Arc<Board>>) -> anyhow::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    let monitor = tokio::spawn(crate::store::pr_watch::monitor(store.clone()));
    let processes = tokio::spawn(crate::store::project_work::scheduler(store.clone()));
    println!("taskcraft ui: http://127.0.0.1:{port}/");
    println!("{START_HINT}");
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                monitor.abort();
                processes.abort();
                if let Some(board) = manager {
                    tokio::task::spawn_blocking(move || board.shutdown(&store)).await?;
                }
                eprintln!("taskcraft ui: stopped");
                return Ok(());
            }
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                let store = store.clone();
                let manager = manager.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle_conn(stream, store, port, manager).await {
                        eprintln!("taskcraft ui: connection error: {e}");
                    }
                });
            }
        }
    }
}

struct Request {
    method: String,
    path: String,
    query: String,
    /// Header names lowercased, values trimmed; duplicates preserved in order.
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    /// Port this request arrived on — NOT parsed from the wire, set by `read_request`
    /// from the listener. Drives the §11 Host/Origin allowlist (#59/DEF-10).
    server_port: u16,
}

/// Idle/hanging clients are dropped after READ_TIMEOUT; every connection is
/// served in its own spawned task, so one hanging client never blocks others.
const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

async fn read_request<R, W>(
    reader: &mut BufReader<R>,
    writer: &mut W,
    server_port: u16,
) -> anyhow::Result<Request>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let mut head_end;
    loop {
        head_end = buf.windows(4).position(|w| w == b"\r\n\r\n");
        if head_end.is_some() || buf.len() > MAX_HEAD_BYTES {
            break;
        }
        let n = reader.read(&mut chunk).await?;
        if n == 0 {
            break; // EOF before head end: parse whatever arrived
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    if head_end.is_none() && buf.len() > MAX_HEAD_BYTES {
        anyhow::bail!("request head exceeds {MAX_HEAD_BYTES} bytes");
    }
    let head_end = head_end.unwrap_or(buf.len());
    let head = String::from_utf8_lossy(&buf[..head_end]);
    let mut lines = head.lines();
    let line = lines.next().unwrap_or_default();
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_ascii_uppercase();
    let target = parts.next().unwrap_or("");
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.to_string(), String::new()),
    };
    let mut headers = Vec::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    // Body: exactly Content-Length bytes (anything over-read is truncated).
    let mut body = Vec::new();
    let content_length = headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .map(|(_, v)| {
            v.trim()
                .parse::<usize>()
                .map_err(|_| anyhow::anyhow!("invalid Content-Length header"))
        })
        .transpose()?;
    if let Some(len) = content_length {
        // #98: reject an oversized body before reading or allocating it.
        if len > MAX_BODY_BYTES {
            writer
                .write_all(&json_response(
                    413,
                    &error_body("Тело запроса больше 8 МиБ."),
                ))
                .await?;
            writer.flush().await?;
            anyhow::bail!("request body too large");
        }
        // JSON can encode one input byte in six characters. Never wait for an
        // oversized upload or announce Continue for a body we will reject.
        if path == "/api/jira" && len > 6 * crate::store::jira::MAX_TEXT_BYTES + 65536 {
            writer
                .write_all(&json_response(
                    413,
                    &error_body("Импортируйте до 2 МиБ текста за раз."),
                ))
                .await?;
            writer.flush().await?;
            anyhow::bail!("Jira request body too large");
        }
        // curl sends Expect: 100-continue for bodies >1 KB: answer it before
        // (possibly waiting for) the body so the client never stalls.
        if headers
            .iter()
            .any(|(k, v)| k == "expect" && v.to_ascii_lowercase().contains("100-continue"))
        {
            writer.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await?;
            writer.flush().await?;
        }
        body.extend_from_slice(buf.get(head_end + 4..).unwrap_or(&[]));
        while body.len() < len {
            let n = reader.read(&mut chunk).await?;
            if n == 0 {
                anyhow::bail!("connection closed before the full body arrived");
            }
            body.extend_from_slice(&chunk[..n]);
        }
        body.truncate(len);
    }
    Ok(Request {
        method,
        path,
        query,
        headers,
        body,
        server_port,
    })
}

/// Minimal percent-decoding for query values (encodeURIComponent output;
/// `+` is a literal — encodeURIComponent never emits it as a space).
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let decoded = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok());
            if let Some(v) = decoded {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key).then(|| percent_decode(v))
    })
}

fn error_body(msg: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({ "error": msg })).expect("serialize error body")
}

fn json_response(status: u16, body: &[u8]) -> Vec<u8> {
    let reason = match status {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    };
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json; charset=utf-8\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n",
        body.len()
    );
    if status == 405 {
        head.push_str("Allow: GET\r\n");
    }
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    out.extend_from_slice(body);
    out
}

fn html_response(body: &[u8], manager_enabled: bool) -> Vec<u8> {
    let framing = if manager_enabled {
        "Content-Security-Policy: frame-ancestors 'none'\r\nX-Frame-Options: DENY\r\n"
    } else {
        ""
    };
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
         {framing}Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut out = head.into_bytes();
    out.extend_from_slice(body);
    out
}

fn no_content_response() -> Vec<u8> {
    b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"
        .to_vec()
}

/// 405 with an explicit Allow list (write routes advertise GET, POST).
fn method_not_allowed_response(allow: &str, msg: &str) -> Vec<u8> {
    let body = error_body(msg);
    let head = format!(
        "HTTP/1.1 405 Method Not Allowed\r\nContent-Type: application/json; charset=utf-8\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\nAllow: {allow}\r\n\r\n",
        body.len()
    );
    let mut out = head.into_bytes();
    out.extend_from_slice(&body);
    out
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectCreatePayload {
    name: String,
    #[serde(default)]
    first: bool,
    #[serde(default)]
    separate: bool,
    #[serde(default)]
    primary: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrimaryPayload {
    primary: String,
    expected: String,
}

/// Strict v0.4 write payloads (§11): unknown keys are rejected by serde.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreatePayload {
    project: String,
    subject: String,
    #[serde(default)]
    parent: Option<u64>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    priority: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TransferPayload {
    owner: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AcceptPayload {
    accepted: bool,
    expected: Option<crate::store::personal::Completion>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusPayload {
    status: String,
    #[serde(default)]
    owner: Option<String>,
}

fn deserialize_edit_owner<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditPayload {
    #[serde(default)]
    subject: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    priority: Option<String>,
    #[serde(default, deserialize_with = "deserialize_edit_owner")]
    owner: Option<Option<String>>,
    #[serde(default)]
    blocked_by: Option<Vec<u64>>,
}

/// POST /api/tasks/{id}/comments (bus-spec §5.3).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommentPayload {
    author: String,
    role: String,
    text: String,
    reply_to: Option<u64>,
    recipient: Option<String>,
    client_message_id: Option<String>,
    max_reply_depth: Option<u8>,
}

/// POST /api/tasks/{id}/review (#85): strictly {action, reason?, to?, author?, role?}.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewPayload {
    /// request | approve | return
    action: String,
    /// Mandatory for `return`: the reason appended as a comment.
    #[serde(default)]
    reason: Option<String>,
    /// approve target: absent = completed, testing = testing.
    #[serde(default)]
    to: Option<String>,
    /// Reviewer recorded on the task (default: человек — the only UI actor).
    #[serde(default)]
    author: Option<String>,
    /// Comment author role for the reason (default: человек).
    #[serde(default)]
    role: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectEditPayload {
    author: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    links: Option<Vec<String>>,
    #[serde(default)]
    about: Option<String>,
}

enum WriteRoute<'a> {
    Assist,
    Station,
    Brief,
    // Read-only POST for five separately focused, potentially long Unicode queries.
    Context,
    Processes,
    Queue(&'a str),
    Sources(&'a str),
    Create,
    ProjectCreate,
    Primary,
    Jira,
    Plan(&'a str),
    Manager(&'a str),
    Personal(&'a str),
    ProjectEdit,
    Workflow(&'a str),
    Transfer(&'a str),
    Accept(&'a str),
    Status(&'a str),
    Edit(&'a str),
    /// v0.5 #47: append-only comment.
    Comment(&'a str),
    /// #85: review stage transitions (request/approve/return).
    Review(&'a str),
    PrWatch(&'a str),
}

/// Human write routes (§11, §5.3, #2); anything else is not a write route.
fn write_route_for(path: &str) -> Option<WriteRoute<'_>> {
    if path == "/api/assist" {
        return Some(WriteRoute::Assist);
    }
    if path == "/api/station" {
        return Some(WriteRoute::Station);
    }
    if path == "/api/brief" {
        return Some(WriteRoute::Brief);
    }
    if path == "/api/context" {
        return Some(WriteRoute::Context);
    }
    if path == "/api/processes" {
        return Some(WriteRoute::Processes);
    }
    if path == "/api/projects" {
        return Some(WriteRoute::ProjectCreate);
    }
    if path == "/api/workspace" {
        return Some(WriteRoute::Primary);
    }
    if path == "/api/jira" {
        return Some(WriteRoute::Jira);
    }
    if path == "/api/project/edit" {
        return Some(WriteRoute::ProjectEdit);
    }
    if path == "/api/tasks" {
        return Some(WriteRoute::Create);
    }
    let mut parts = path.split('/');
    if parts.next() == Some("")
        && parts.next() == Some("api")
        && parts.next() == Some("tasks")
        && let (Some(id), Some(action), None) = (parts.next(), parts.next(), parts.next())
    {
        return match action {
            "queue" => Some(WriteRoute::Queue(id)),
            "sources" => Some(WriteRoute::Sources(id)),
            "workflow" => Some(WriteRoute::Workflow(id)),
            "plan" => Some(WriteRoute::Plan(id)),
            "manager" => Some(WriteRoute::Manager(id)),
            "transfer" => Some(WriteRoute::Transfer(id)),
            "personal" => Some(WriteRoute::Personal(id)),
            "accept" => Some(WriteRoute::Accept(id)),
            "status" => Some(WriteRoute::Status(id)),
            "edit" => Some(WriteRoute::Edit(id)),
            "comments" => Some(WriteRoute::Comment(id)),
            "review" => Some(WriteRoute::Review(id)),
            "pr-watch" => Some(WriteRoute::PrWatch(id)),
            _ => None,
        };
    }
    None
}

/// Raw id segment of GET /api/tasks/{id}/comments (bus-spec §5.3).
fn comments_id_from_path(path: &str) -> Option<&str> {
    let mut parts = path.split('/');
    match (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) {
        (Some(""), Some("api"), Some("tasks"), Some(id), Some("comments"), None) => Some(id),
        _ => None,
    }
}

fn header_value<'a>(req: &'a Request, name: &str) -> Option<&'a str> {
    req.headers
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

/// §11 write security, checked BEFORE payload parsing: media type (415), then
/// Origin if present (403), then Host (403). Rejections never touch the store.
/// The allowlist is derived from the port the request arrived on (#59/DEF-10).
fn write_security(req: &Request) -> Option<Vec<u8>> {
    let media = header_value(req, "content-type")
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if media != "application/json" {
        return Some(json_response(415, &error_body(ERR_MEDIA_TYPE)));
    }
    local_origin_error(req)
}

fn local_origin_error(req: &Request) -> Option<Vec<u8>> {
    let port = req.server_port;
    if let Some(origin) = header_value(req, "origin")
        && origin != format!("http://127.0.0.1:{port}")
        && origin != format!("http://localhost:{port}")
    {
        return Some(json_response(403, &error_body(&err_origin(port))));
    }
    let host = header_value(req, "host").unwrap_or("");
    if host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}") {
        None
    } else {
        Some(json_response(403, &error_body(&err_host(port))))
    }
}

fn task_json_response(v: &TaskView) -> Vec<u8> {
    json_response(200, &serde_json::to_vec(v).expect("serialize task"))
}

fn handle_project_create(req: &Request, store: &Store) -> Vec<u8> {
    let payload: ProjectCreatePayload = match serde_json::from_slice(&req.body) {
        Ok(p) => p,
        Err(e) => return json_response(400, &error_body(&e.to_string())),
    };
    let result = if payload.first {
        if payload.separate {
            return json_response(
                400,
                &error_body("Нельзя одновременно создать первый и отдельный проект."),
            );
        }
        store.create_first_project(&payload.name, payload.primary)
    } else {
        store.create_project_with_policy(&payload.name, payload.separate, payload.primary)
    };
    project_create_response(result)
}

fn project_create_response(result: Result<crate::store::ProjectMeta, StoreError>) -> Vec<u8> {
    match result {
        Ok(project) => json_response(
            201,
            &serde_json::to_vec(&project).expect("serialize created project"),
        ),
        Err(StoreError::ProjectCreatedWithoutPrimary { project, .. }) => json_response(
            201,
            &serde_json::to_vec(&serde_json::json!({
                "name": project.name,
                "created_at": project.created_at,
                "primary_warning": "not_set",
            }))
            .expect("serialize created project with warning"),
        ),
        Err(e) => {
            let status = match e {
                StoreError::ProjectExists(_) => 409,
                StoreError::InvalidProjectName(_) => 400,
                _ => error_status(&e),
            };
            json_response(status, &error_body(&e.to_string()))
        }
    }
}

fn handle_primary(req: &Request, store: &Store) -> Vec<u8> {
    let payload: PrimaryPayload = match serde_json::from_slice(&req.body) {
        Ok(p) => p,
        Err(e) => return json_response(400, &error_body(&e.to_string())),
    };
    match store.set_primary_project(&payload.primary, &payload.expected) {
        Ok(()) => json_response(200, br#"{"ok":true}"#),
        Err(e) => json_response(error_status(&e), &error_body(&e.to_string())),
    }
}

fn handle_personal(req: &Request, store: &Store, id: &str) -> Vec<u8> {
    let (Some(project), Ok(id)) = (query_param(&req.query, "project"), id.parse::<u64>()) else {
        return json_response(400, &error_body("Укажите проект и номер задачи."));
    };
    let request = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(e) => return json_response(400, &error_body(&e.to_string())),
    };
    match store.personal_work(&project, id, request) {
        Ok(task) => task_json_response(&task),
        Err(e) => json_response(error_status(&e), &error_body(&e.to_string())),
    }
}

fn handle_create(req: &Request, store: &Store) -> Vec<u8> {
    let payload: CreatePayload = match serde_json::from_slice(&req.body) {
        Ok(p) => p,
        Err(e) => return json_response(400, &error_body(&e.to_string())),
    };
    // The server forces status=backlog, owner=None, human_accepted=false (§11).
    match store.task_create_with_parent(
        &payload.project,
        &payload.subject,
        payload.description.as_deref().unwrap_or(""),
        Some("backlog"),
        payload.priority.as_deref(),
        None,
        None,
        None,
        payload.parent,
    ) {
        Ok(v) => task_json_response(&v),
        Err(e) => json_response(error_status(&e), &error_body(&e.to_string())),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct StartWorkflowPayload {
    expected: String,
}

fn handle_start_workflow(req: &Request, store: &Store, id: &str) -> Vec<u8> {
    let Some(project) = query_param(&req.query, "project") else {
        return json_response(400, &error_body("missing query parameter: project"));
    };
    let Ok(id) = id.parse() else {
        return json_response(400, &error_body("invalid task id"));
    };
    let payload: StartWorkflowPayload = match serde_json::from_slice(&req.body) {
        Ok(value) => value,
        Err(error) => return json_response(400, &error_body(&error.to_string())),
    };
    match store.task_workflow(
        &project,
        id,
        crate::store::WorkflowAction::Start {
            expected: payload.expected,
        },
    ) {
        Ok(view) => task_json_response(&view),
        Err(error) => json_response(error_status(&error), &error_body(&error.to_string())),
    }
}

fn handle_transfer(req: &Request, store: &Store, id: u64) -> Vec<u8> {
    let Some(project) = query_param(&req.query, "project") else {
        return json_response(400, &error_body("missing query parameter: project"));
    };
    let payload: TransferPayload = match serde_json::from_slice(&req.body) {
        Ok(p) => p,
        Err(e) => return json_response(400, &error_body(&e.to_string())),
    };
    let owner = payload.owner.trim();
    if owner.is_empty() {
        return json_response(400, &error_body(ERR_EMPTY_OWNER));
    }
    match store.transfer_backlog_task(&project, id, owner) {
        Ok(v) => task_json_response(&v),
        Err(e) => json_response(error_status(&e), &error_body(&e.to_string())),
    }
}

fn handle_accept(req: &Request, store: &Store, id: u64) -> Vec<u8> {
    let Some(project) = query_param(&req.query, "project") else {
        return json_response(400, &error_body("missing query parameter: project"));
    };
    let payload: AcceptPayload = match serde_json::from_slice(&req.body) {
        Ok(p) => p,
        Err(e) => return json_response(400, &error_body(&e.to_string())),
    };
    match store.accept_completion(&project, id, payload.accepted, payload.expected) {
        Ok(v) => task_json_response(&v),
        Err(e) => json_response(error_status(&e), &error_body(&e.to_string())),
    }
}

fn handle_status(req: &Request, store: &Store, id: u64) -> Vec<u8> {
    let Some(project) = query_param(&req.query, "project") else {
        return json_response(400, &error_body("missing query parameter: project"));
    };
    let payload: StatusPayload = match serde_json::from_slice(&req.body) {
        Ok(p) => p,
        Err(e) => return json_response(400, &error_body(&e.to_string())),
    };
    match store.task_set_status(&project, id, &payload.status, payload.owner) {
        Ok(v) => task_json_response(&v),
        Err(e) => json_response(error_status(&e), &error_body(&e.to_string())),
    }
}

/// POST /api/tasks/{id}/review?project=<p> (#85): one human write route for the review stage.
/// Security (§11) already ran; an unknown action is `400`, a wrong task status is `409`, and a
/// refused request never mutates `tasks.json` or the comments file.
fn handle_review(req: &Request, store: &Store, id: u64) -> Vec<u8> {
    let Some(project) = query_param(&req.query, "project") else {
        return json_response(400, &error_body("missing query parameter: project"));
    };
    let payload: ReviewPayload = match serde_json::from_slice(&req.body) {
        Ok(p) => p,
        Err(e) => return json_response(400, &error_body(&e.to_string())),
    };
    let author = payload.author.as_deref().unwrap_or("человек");
    let role = payload.role.as_deref().unwrap_or("человек");
    let result = match crate::store::ReviewAction::parse(&payload.action) {
        Ok(crate::store::ReviewAction::Request) => store.task_review_request(&project, id, author),
        Ok(crate::store::ReviewAction::Approve) => {
            store.task_review_approve(&project, id, author, payload.to.as_deref())
        }
        Ok(crate::store::ReviewAction::Return) => store.task_review_return(
            &project,
            id,
            author,
            role,
            payload.reason.as_deref().unwrap_or(""),
        ),
        Err(e) => Err(e),
    };
    match result {
        Ok(v) => task_json_response(&v),
        Err(e) => json_response(error_status(&e), &error_body(&e.to_string())),
    }
}

fn handle_pr_watch(req: &Request, store: &Store, id: &str) -> Vec<u8> {
    let Ok(id) = id.parse::<u64>() else {
        return json_response(400, &error_body("invalid task id"));
    };
    let Some(project) = query_param(&req.query, "project") else {
        return json_response(400, &error_body("missing query parameter: project"));
    };
    let command = match serde_json::from_slice(&req.body) {
        Ok(value) => value,
        Err(e) => return json_response(400, &error_body(&e.to_string())),
    };
    match store.edit_pr_watch(&project, id, command) {
        Ok(view) => task_json_response(&view),
        Err(e) => json_response(error_status(&e), &error_body(&e.to_string())),
    }
}

fn handle_edit(req: &Request, store: &Store, id: u64) -> Vec<u8> {
    let Some(project) = query_param(&req.query, "project") else {
        return json_response(400, &error_body("missing query parameter: project"));
    };
    let payload: EditPayload = match serde_json::from_slice(&req.body) {
        Ok(p) => p,
        Err(e) => return json_response(400, &error_body(&e.to_string())),
    };
    let owner = payload.owner.map(|owner| {
        owner.and_then(|owner| {
            let owner = owner.trim();
            (!owner.is_empty()).then(|| owner.to_string())
        })
    });
    match store.task_update(
        &project,
        id,
        payload.subject.as_deref(),
        payload.description.as_deref(),
        None,
        None,
        payload.priority.as_deref(),
        owner,
        payload.blocked_by,
    ) {
        Ok(v) => task_json_response(&v),
        Err(e) => json_response(error_status(&e), &error_body(&e.to_string())),
    }
}

/// POST /api/tasks/{id}/comments?project=<p> → 201 with the created comment (§5.3).
/// Security (§11 pattern) is checked by the caller BEFORE parsing; on refusal nothing mutates.
fn handle_comment_post(req: &Request, store: &Store, id: u64) -> Vec<u8> {
    let Some(project) = query_param(&req.query, "project") else {
        return json_response(400, &error_body("missing query parameter: project"));
    };
    let payload: CommentPayload = match serde_json::from_slice(&req.body) {
        Ok(p) => p,
        Err(e) => return json_response(400, &error_body(&e.to_string())),
    };
    match store.comment_post(
        &project,
        id,
        &payload.author,
        &payload.role,
        &payload.text,
        crate::store::CommentOptions {
            reply_to: payload.reply_to,
            recipient: payload.recipient,
            client_message_id: payload.client_message_id,
            max_reply_depth: payload.max_reply_depth,
            ..Default::default()
        },
    ) {
        Ok(c) => json_response(201, &serde_json::to_vec(&c).expect("serialize comment")),
        Err(e) => json_response(error_status(&e), &error_body(&e.to_string())),
    }
}

/// GET /api/tasks/{id}/comments?project=<p> → 200 { task_id, comments[] }, 404 if no such task.
fn handle_comments_get(req: &Request, store: &Store, id: u64) -> Vec<u8> {
    let Some(project) = query_param(&req.query, "project") else {
        return json_response(400, &error_body("missing query parameter: project"));
    };
    let result = if let Some(after) = query_param(&req.query, "after_id") {
        let Ok(cursor) = after.parse() else {
            return json_response(400, &error_body("invalid after_id"));
        };
        store.comment_page(&project, id, cursor, None, None)
    } else {
        store.comments_read(&project, id, None)
    };
    match result {
        Ok(v) => json_response(200, &serde_json::to_vec(&v).expect("serialize comments")),
        Err(e) => json_response(error_status(&e), &error_body(&e.to_string())),
    }
}

fn handle_project_edit(req: &Request, store: &Store) -> Vec<u8> {
    let Some(project) = query_param(&req.query, "project") else {
        return json_response(400, &error_body("missing query parameter: project"));
    };
    let payload: ProjectEditPayload = match serde_json::from_slice(&req.body) {
        Ok(p) => p,
        Err(e) => return json_response(400, &error_body(&e.to_string())),
    };
    match store.project_update(
        &project,
        &payload.author,
        payload.description.as_deref(),
        payload.links,
        payload.about.as_deref(),
    ) {
        Ok(v) => json_response(
            200,
            &serde_json::to_vec(&v).expect("serialize project page"),
        ),
        Err(e) => json_response(error_status(&e), &error_body(&e.to_string())),
    }
}

fn handle_project_get(req: &Request, store: &Store) -> Vec<u8> {
    let Some(project) = query_param(&req.query, "project") else {
        return json_response(400, &error_body("missing query parameter: project"));
    };
    match store.project_get(&project) {
        Ok(v) => json_response(
            200,
            &serde_json::to_vec(&v).expect("serialize project page"),
        ),
        Err(e) => json_response(error_status(&e), &error_body(&e.to_string())),
    }
}

fn error_status(e: &StoreError) -> u16 {
    match e {
        StoreError::ProjectNotFound { .. }
        | StoreError::InvalidProjectName(_)
        | StoreError::TaskNotFound(_, _)
        | StoreError::AttachmentNotFound { .. } => 404,
        StoreError::Workflow(_) | StoreError::WorkspaceConflict(_) => 409,
        // #85: a review action on a task in the wrong status is a conflict, not bad input.
        StoreError::ReviewStatusWrong { .. } | StoreError::ReviewRequestStatusWrong { .. } => 409,
        StoreError::Corrupt(_) | StoreError::Busy(_) | StoreError::Io(_) => 500,
        // User input errors (empty subject, invalid status/priority, blocked_by, ...).
        _ => 400,
    }
}

/// Content type of a served attachment by extension (#79). Images get their real type so the
/// board can show a preview; anything unknown is offered as a download.
fn attachment_content_type(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "txt" | "md" | "csv" | "json" | "log" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// 200 with raw bytes (the board's attachment preview, #79).
fn binary_response(content_type: &str, body: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\
         X-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body);
    out
}

/// GET /attachments/{task_id}/{name}?project=<p> (#79): the original bytes of an attachment for
/// the drawer preview. Only files named by a task record are reachable — the store resolves the
/// record, so path traversal and other project files answer 404. The project travels in the
/// query because one board serves several projects.
fn handle_attachment(req: &Request, store: &Store) -> Vec<u8> {
    let rest = req
        .path
        .strip_prefix("/attachments/")
        .expect("route checked by caller");
    let Some((id, name)) = rest.split_once('/') else {
        return json_response(404, &error_body("not found"));
    };
    let id = match id.parse::<u64>() {
        Ok(id) => id,
        Err(_) => return json_response(400, &error_body(&format!("invalid task id: '{id}'"))),
    };
    let name = percent_decode(name);
    let Some(project) = query_param(&req.query, "project") else {
        return json_response(400, &error_body("missing query parameter: project"));
    };
    match store.attachment_path(&project, id, &name) {
        Ok(path) => {
            // #106: bound the read with the same ceiling attach enforces, so a
            // legacy oversized file cannot exhaust the UI server's memory.
            match std::fs::metadata(&path) {
                Ok(meta) if meta.len() > crate::store::MAX_ATTACHMENT_BYTES => {
                    return json_response(413, &error_body("attachment exceeds the 128 MiB limit"));
                }
                Err(e) => {
                    return json_response(500, &error_body(&format!("read attachment: {e}")));
                }
                Ok(_) => {}
            }
            match std::fs::read(&path) {
                Ok(bytes) => binary_response(attachment_content_type(&name), &bytes),
                Err(e) => json_response(500, &error_body(&format!("read attachment: {e}"))),
            }
        }
        Err(e) => json_response(error_status(&e), &error_body(&e.to_string())),
    }
}

fn projects_payload(store: &Store) -> Result<Vec<u8>, StoreError> {
    let projects: Vec<ProjectWithCount> = store
        .project_list()?
        .into_iter()
        .map(|p| {
            // The selector must keep working when one project's tasks.json is
            // broken. #100: the count is cached by mtime, not re-parsed per hit.
            let task_count = store.cached_task_count(&p.name);
            ProjectWithCount {
                name: p.name,
                created_at: p.created_at,
                task_count,
            }
        })
        .collect();
    Ok(serde_json::to_vec(&projects).expect("serialize projects"))
}

fn tasks_payload(store: &Store, project: &str) -> Result<Vec<u8>, (u16, String)> {
    let tasks = store
        .task_list(project, None, None, None)
        .map_err(|e| (error_status(&e), e.to_string()))?;
    let body = serde_json::json!({ "project": project, "tasks": tasks });
    Ok(serde_json::to_vec(&body).expect("serialize tasks"))
}

#[cfg(test)]
fn route(req: &Request, store: &Store) -> Vec<u8> {
    route_with_manager(req, store, None)
}

fn handle_manager(req: &Request, store: &Store, board: Option<&Board>, id: &str) -> Vec<u8> {
    let Some(board) = board else {
        return json_response(404, &error_body("Менеджер не настроен."));
    };
    // Stronger than the legacy write routes. Require a single exact local
    // origin and reject ambiguous requests before looking at any action.
    let once = |key| req.headers.iter().filter(|(k, _)| k == key).count() == 1;
    if !once("host")
        || !once("origin")
        || !once("content-type")
        || header_value(req, "origin").unwrap_or("")
            != format!("http://{}", header_value(req, "host").unwrap_or(""))
    {
        return json_response(403, &error_body("Откройте доску по её локальному адресу."));
    }
    let (Some(project), Ok(id), Ok(action)) = (
        query_param(&req.query, "project"),
        id.parse(),
        serde_json::from_slice(&req.body),
    ) else {
        return json_response(400, &error_body("Проверьте параметры запроса."));
    };
    match board.handle(store, &project, id, action) {
        Ok(body) => process_json(Ok(body)),
        Err((status, error)) => json_response(status, &error_body(error)),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StationRequest {
    paused: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BriefRequest {
    project: String,
    id: u64,
    expect: Option<String>,
}

fn station_response(store: &Store, paused: Option<bool>) -> Vec<u8> {
    let status = std::env::current_dir()
        .map_err(anyhow::Error::from)
        .and_then(|path| store.station_status(&path, paused));
    match status {
        Ok(v) => process_json(Ok(v)),
        Err(_) => json_response(
            503,
            &error_body("Очередь недоступна. Проверьте station.json и права на локальный каталог."),
        ),
    }
}

fn route_with_manager(req: &Request, store: &Store, manager: Option<&Board>) -> Vec<u8> {
    if req.method == "POST"
        && let Some(wr) = write_route_for(&req.path)
    {
        // §11 security runs before any payload parsing; on refusal no file mutates.
        if let Some(denied) = write_security(req) {
            return denied;
        }
        return match wr {
            WriteRoute::Assist => {
                #[derive(Deserialize)]
                struct Input {
                    project: String,
                    id: u64,
                    #[serde(flatten)]
                    request: crate::store::assist::Request,
                }
                match serde_json::from_slice::<Input>(&req.body) {
                    Ok(q) => process_json(store.assist(&q.project, q.id, q.request)),
                    Err(_) => json_response(400, &error_body("Проверьте поля запроса и ответа.")),
                }
            }
            WriteRoute::Station => match serde_json::from_slice::<StationRequest>(&req.body) {
                Ok(s) => station_response(store, Some(s.paused)),
                Err(_) => json_response(400, &error_body("Укажите состояние паузы.")),
            },
            WriteRoute::Brief => match serde_json::from_slice::<BriefRequest>(&req.body) {
                Ok(q) => process_json(store.brief(&q.project, q.id, q.expect.as_deref())),
                Err(_) => json_response(400, &error_body("Укажите проект и задачу.")),
            },
            WriteRoute::Context => match serde_json::from_slice(&req.body) {
                Ok(query) => {
                    process_json(store.collect_context(query).map(|v| serde_json::json!(v)))
                }
                Err(e) => json_response(400, &error_body(&e.to_string())),
            },
            WriteRoute::Processes => process_response(req, store, true),
            WriteRoute::Queue(id) => handle_queue(req, store, id),
            WriteRoute::Sources(id) => handle_sources(req, store, id),
            WriteRoute::Create => handle_create(req, store),
            WriteRoute::ProjectCreate => handle_project_create(req, store),
            WriteRoute::Primary => handle_primary(req, store),
            WriteRoute::Personal(id) => handle_personal(req, store, id),
            WriteRoute::Jira => {
                let Some(project) = query_param(&req.query, "project") else {
                    return json_response(400, &error_body("Укажите проект."));
                };
                let Ok(request) = serde_json::from_slice(&req.body) else {
                    return json_response(400, &error_body("Проверьте поля импорта."));
                };
                process_json(
                    store
                        .jira_import(&project, request)
                        .map(|p| serde_json::json!(p)),
                )
            }
            WriteRoute::ProjectEdit => handle_project_edit(req, store),
            WriteRoute::Manager(id) => handle_manager(req, store, manager, id),
            WriteRoute::Plan(id) => {
                let Some(project) = query_param(&req.query, "project") else {
                    return json_response(400, &error_body("Укажите проект."));
                };
                let Ok(id) = id.parse() else {
                    return json_response(400, &error_body("Укажите номер задачи."));
                };
                let Ok(input) = serde_json::from_slice(&req.body) else {
                    return json_response(400, &error_body("Проверьте поля плана."));
                };
                process_json(
                    store
                        .task_plan(&project, id, input)
                        .map(|p| serde_json::json!(p)),
                )
            }
            WriteRoute::Workflow(id) => handle_start_workflow(req, store, id),
            WriteRoute::PrWatch(id) => handle_pr_watch(req, store, id),
            WriteRoute::Transfer(id) => match id.parse::<u64>() {
                Ok(n) => handle_transfer(req, store, n),
                Err(_) => json_response(400, &error_body(&format!("invalid task id: '{id}'"))),
            },
            WriteRoute::Accept(id) => match id.parse::<u64>() {
                Ok(n) => handle_accept(req, store, n),
                Err(_) => json_response(400, &error_body(&format!("invalid task id: '{id}'"))),
            },
            WriteRoute::Status(id) => match id.parse::<u64>() {
                Ok(n) => handle_status(req, store, n),
                Err(_) => json_response(400, &error_body(&format!("invalid task id: '{id}'"))),
            },
            WriteRoute::Edit(id) => match id.parse::<u64>() {
                Ok(n) => handle_edit(req, store, n),
                Err(_) => json_response(400, &error_body(&format!("invalid task id: '{id}'"))),
            },
            WriteRoute::Comment(id) => match id.parse::<u64>() {
                Ok(n) => handle_comment_post(req, store, n),
                Err(_) => json_response(400, &error_body(&format!("invalid task id: '{id}'"))),
            },
            WriteRoute::Review(id) => match id.parse::<u64>() {
                Ok(n) => handle_review(req, store, n),
                Err(_) => json_response(400, &error_body(&format!("invalid task id: '{id}'"))),
            },
        };
    }
    if req.method != "GET" {
        if write_route_for(&req.path).is_some() {
            return method_not_allowed_response(
                "GET, POST",
                "method not allowed: only GET and POST are supported",
            );
        }
        return json_response(
            405,
            &error_body("method not allowed: only GET is supported"),
        );
    }
    if req.path == "/api/processes" {
        return process_response(req, store, false);
    }
    if req.path == "/api/decisions" {
        let materials = query_param(&req.query, "materials").as_deref() == Some("1");
        return process_json(store.decisions_inbox(materials));
    }
    if req.path == "/api/team" {
        let Ok(id) = query_param(&req.query, "id")
            .map(|s| s.parse::<u64>())
            .transpose()
        else {
            return json_response(400, &error_body("invalid id"));
        };
        let Ok(brief_chars) = query_param(&req.query, "brief_chars")
            .map(|s| s.parse::<usize>())
            .transpose()
        else {
            return json_response(400, &error_body("invalid brief_chars"));
        };
        let Some(project) = query_param(&req.query, "project") else {
            return json_response(400, &error_body("missing query parameter: project"));
        };
        let Ok(risk_chars) = query_param(&req.query, "risk_chars")
            .map(|s| s.parse::<usize>())
            .transpose()
        else {
            return json_response(400, &error_body("invalid risk_chars"));
        };
        let Ok(risk_since) = query_param(&req.query, "risk_since")
            .map(|s| s.parse::<i64>())
            .transpose()
        else {
            return json_response(400, &error_body("invalid risk_since"));
        };
        if risk_chars.is_some() && (id.is_some() || brief_chars.is_some())
            || risk_since.is_some() && risk_chars.is_none()
        {
            return json_response(400, &error_body("invalid combination of team views"));
        }
        let mut mode = risk_chars.map(|_| "risks");
        for field in ["stats", "timeline", "critical_path", "budget"] {
            if let Some(flag) = query_param(&req.query, field) {
                if flag != "1"
                    || mode.is_some()
                    || brief_chars.is_some()
                    || (id.is_some() && matches!(field, "stats" | "budget"))
                {
                    return json_response(400, &error_body("invalid combination of team views"));
                }
                mode = Some(field);
            }
        }
        if let Some(before) = query_param(&req.query, "before") {
            if mode != Some("timeline") {
                return json_response(400, &error_body("before requires timeline=1"));
            }
            return process_json(store.team_timeline_page(&project, id, Some(&before)));
        }
        if let Some(limit) = risk_chars {
            return process_json(store.team_risks(&project, limit, risk_since));
        }
        return match mode {
            Some("timeline") => process_json(store.team_timeline(&project, id)),
            Some("critical_path") => process_json(store.critical_path(&project, id)),
            Some("stats") => process_json(store.team_stats(&project)),
            Some("budget") => process_json(store.team_budget(&project)),
            _ => process_json(store.team_view(&project, id, brief_chars)),
        };
    }
    // The packet may consult a locally bound Git revision. Keep that read
    // on the same loopback allowlist as the board's JSON actions.
    if req.path == "/api/review-packet" {
        return local_origin_error(req).unwrap_or_else(|| knowledge_response(req, store));
    }
    if matches!(
        req.path.as_str(),
        "/api/search" | "/api/context" | "/api/sources" | "/api/source-preview" | "/api/conflicts"
    ) {
        return knowledge_response(req, store);
    }
    if req.path == "/project-work.js" {
        return js_response(include_bytes!("ui/project-work.js"));
    }
    if req.path == "/knowledge.js" {
        return js_response(include_bytes!("ui/knowledge.js"));
    }
    if req.path == "/sources.js" {
        return js_response(include_bytes!("ui/sources.js"));
    }
    if req.path == "/team.js" {
        return js_response(include_bytes!("ui/team.js"));
    }
    if req.path == "/workspace.js" {
        return js_response(include_bytes!("ui/workspace.js"));
    }
    if req.path == "/focus.js" {
        return js_response(include_bytes!("ui/focus.js"));
    }
    if req.path == "/advice.js" {
        return js_response(include_bytes!("ui/advice.js"));
    }
    if req.path == "/personal.js" {
        return js_response(include_bytes!("ui/personal.js"));
    }
    if req.path == "/jira.js" {
        return js_response(include_bytes!("ui/jira.js"));
    }
    if req.path == "/plan.js" {
        return js_response(include_bytes!("ui/plan.js"));
    }
    if req.path == "/manager.js" {
        return js_response(include_bytes!("ui/manager.js"));
    }
    if req.path == "/workspace.css" {
        return asset_response("text/css", include_bytes!("ui/workspace.css"));
    }
    // GET /api/tasks/{id}/comments (§5.3) — path-parameter route, checked before the
    // exact-path table below.
    if let Some(id) = comments_id_from_path(&req.path) {
        return match id.parse::<u64>() {
            Ok(n) => handle_comments_get(req, store, n),
            Err(_) => json_response(400, &error_body(&format!("invalid task id: '{id}'"))),
        };
    }
    // GET /attachments/{task_id}/{name} (#79) — the drawer preview; a path-parameter route.
    if req.path.starts_with("/attachments/") {
        return handle_attachment(req, store);
    }
    match req.path.as_str() {
        "/" | "/index.html" => html_response(INDEX_HTML.as_bytes(), manager.is_some()),
        "/favicon.ico" => no_content_response(),
        "/api/station" => station_response(store, None),
        "/api/workspace" => {
            let with_tasks = query_param(&req.query, "tasks").as_deref() == Some("1");
            let with_focus = query_param(&req.query, "focus").as_deref() == Some("1");
            match store.workspace_catalog(with_tasks, with_focus) {
                Ok(v) => json_response(200, &serde_json::to_vec(&v).expect("serialize workspace")),
                Err(e) => json_response(error_status(&e), &error_body(&e.to_string())),
            }
        }
        "/api/projects" => match projects_payload(store) {
            Ok(body) => json_response(200, &body),
            Err(e) => json_response(error_status(&e), &error_body(&e.to_string())),
        },
        "/api/project" => handle_project_get(req, store),
        "/api/tasks" => match query_param(&req.query, "project") {
            None => json_response(400, &error_body("missing query parameter: project")),
            Some(project) if query_param(&req.query, "attention").as_deref() == Some("1") => {
                process_json(store.board_snapshot(&project).map(|mut body| {
                    if let Some(board) = manager.filter(|b| b.project() == project) {
                        body["manager"] = board.status();
                    }
                    body
                }))
            }
            Some(project) => match tasks_payload(store, &project) {
                Ok(body) => json_response(200, &body),
                Err((status, msg)) => json_response(status, &error_body(&msg)),
            },
        },
        _ => json_response(404, &error_body("not found")),
    }
}

fn process_json(result: Result<serde_json::Value, StoreError>) -> Vec<u8> {
    match result {
        Ok(v) => json_response(200, &serde_json::to_vec(&v).expect("json value")),
        Err(e) => json_response(error_status(&e), &error_body(&e.to_string())),
    }
}
fn process_response(req: &Request, store: &Store, write: bool) -> Vec<u8> {
    let Some(project) = query_param(&req.query, "project") else {
        return json_response(400, &error_body("missing project"));
    };
    if !write {
        return process_json(store.process_overview(&project));
    }
    match serde_json::from_slice(&req.body) {
        Ok(action) => process_json(store.process_action(&project, action)),
        Err(e) => json_response(400, &error_body(&e.to_string())),
    }
}
fn handle_queue(req: &Request, store: &Store, id: &str) -> Vec<u8> {
    let (Some(project), Ok(id)) = (query_param(&req.query, "project"), id.parse::<u64>()) else {
        return json_response(400, &error_body("missing project or invalid task id"));
    };
    let payload = match serde_json::from_slice(&req.body) {
        Ok(p) => p,
        Err(e) => return json_response(400, &error_body(&e.to_string())),
    };
    match store.queue_for_team(&project, id, payload) {
        Ok(task) => task_json_response(&task),
        Err(e) => json_response(error_status(&e), &error_body(&e.to_string())),
    }
}

fn handle_sources(req: &Request, store: &Store, id: &str) -> Vec<u8> {
    let (Some(project), Ok(id)) = (query_param(&req.query, "project"), id.parse::<u64>()) else {
        return json_response(400, &error_body("missing project or invalid task id"));
    };
    match serde_json::from_slice(&req.body) {
        Ok(edit) => process_json(
            store
                .task_sources(&project, id, edit, None)
                .map(|v| serde_json::json!(v)),
        ),
        Err(e) => json_response(400, &error_body(&e.to_string())),
    }
}

fn knowledge_response(req: &Request, store: &Store) -> Vec<u8> {
    let param = |name| query_param(&req.query, name);
    let Some(project) = param("project") else {
        return json_response(400, &error_body("missing query parameter: project"));
    };
    let number = |name| {
        param(name)
            .map(|s| s.parse::<usize>())
            .transpose()
            .map_err(|_| StoreError::InvalidQuery(format!("invalid {name}")))
    };
    process_json((|| {
        if matches!(
            req.path.as_str(),
            "/api/context"
                | "/api/sources"
                | "/api/source-preview"
                | "/api/conflicts"
                | "/api/review-packet"
        ) {
            let id = param("id")
                .and_then(|n| n.parse().ok())
                .ok_or_else(|| StoreError::InvalidQuery("invalid id".into()))?;
            if req.path == "/api/review-packet" {
                return Ok(serde_json::json!(store.review_packet(&project, id, None)?));
            }
            if req.path == "/api/sources" {
                return Ok(serde_json::json!(store.task_sources(
                    &project,
                    id,
                    Default::default(),
                    None
                )?));
            }
            if req.path == "/api/source-preview" {
                let link = crate::store::knowledge::SourceInput {
                    id,
                    comment_id: number("comment_id")?.map(|n| n as u64),
                    source: param("source"),
                    focus: param("focus").unwrap_or_default(),
                    note: String::new(),
                };
                return Ok(serde_json::json!(store.source_preview(&project, link)?));
            }
            let include = param("include")
                .filter(|s| !s.is_empty())
                .map(|s| {
                    s.split(',')
                        .map(str::parse::<u64>)
                        .collect::<Result<Vec<_>, _>>()
                })
                .transpose()
                .map_err(|_| StoreError::InvalidQuery("invalid include".into()))?
                .unwrap_or_default();
            if req.path == "/api/conflicts" {
                return store.task_conflicts(&project, id, &include, number("limit")?);
            }
            let brief = store.focused_context(
                &project,
                id,
                number("max_chars")?,
                param("focus").as_deref(),
                &include,
            )?;
            return Ok(serde_json::json!(brief));
        }
        let filters = crate::store::knowledge::SearchOptions {
            status: param("status"),
            research: param("research")
                .map(|s| s.parse::<bool>())
                .transpose()
                .map_err(|_| StoreError::InvalidQuery("research: true / false".into()))?
                .unwrap_or(false),
            work_type: param("work_type"),
            owner: param("owner"),
            priority: param("priority"),
            source: param("source"),
            limit: number("limit")?,
            offset: number("offset")?,
        };
        Ok(serde_json::json!(store.task_search(
            &project,
            &param("q").unwrap_or_default(),
            &filters
        )?))
    })())
}

fn js_response(body: &[u8]) -> Vec<u8> {
    asset_response("text/javascript", body)
}

fn asset_response(content_type: &str, body: &[u8]) -> Vec<u8> {
    let mut response=format!("HTTP/1.1 200 OK\r\nContent-Type: {content_type}; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",body.len()).into_bytes();
    response.extend_from_slice(body);
    response
}

async fn handle_conn(
    stream: TcpStream,
    store: Store,
    port: u16,
    manager: Option<Arc<Board>>,
) -> anyhow::Result<()> {
    let (rd, mut wr) = stream.into_split();
    let mut reader = BufReader::new(rd);
    let req =
        tokio::time::timeout(READ_TIMEOUT, read_request(&mut reader, &mut wr, port)).await??;
    // #96: route() runs synchronous store calls that take the project lock with
    // a blocking busy-wait. Keep them off the tokio worker threads.
    let response =
        tokio::task::spawn_blocking(move || route_with_manager(&req, &store, manager.as_deref()))
            .await
            .map_err(|e| anyhow::anyhow!("UI route worker: {e}"))?;
    wr.write_all(&response).await?;
    wr.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Bind port used by the test helpers: the default one, so the existing
    /// Host/Origin fixtures (`127.0.0.1:7878`) stay valid. #59 is covered by
    /// `security_allowlist_follows_the_bind_port` below.
    const TEST_PORT: u16 = DEFAULT_PORT;

    fn req(method: &str, path: &str, query: &str) -> Request {
        Request {
            method: method.into(),
            path: path.into(),
            query: query.into(),
            headers: Vec::new(),
            body: Vec::new(),
            server_port: TEST_PORT,
        }
    }

    const OK_HEADERS: &[(&str, &str)] = &[
        ("content-type", "application/json"),
        ("host", "127.0.0.1:7878"),
    ];

    fn write_store() -> (TempDir, Store) {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        store.project_create("p").unwrap();
        (dir, store)
    }

    fn write_req(path: &str, query: &str, headers: &[(&str, &str)], body: &[u8]) -> Request {
        Request {
            method: "POST".into(),
            path: path.into(),
            query: query.into(),
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_ascii_lowercase(), v.to_string()))
                .collect(),
            body: body.to_vec(),
            server_port: TEST_PORT,
        }
    }

    fn post_json(path: &str, query: &str, body: serde_json::Value) -> Request {
        write_req(path, query, OK_HEADERS, &serde_json::to_vec(&body).unwrap())
    }

    /// (status, full response text, parsed JSON body or Null)
    fn resp_parts(resp: &[u8]) -> (u16, String, serde_json::Value) {
        let text = String::from_utf8(resp.to_vec()).unwrap();
        let status = text.split_whitespace().nth(1).unwrap().parse().unwrap();
        let body = text
            .split_once("\r\n\r\n")
            .map(|(_, b)| b)
            .unwrap_or("")
            .to_string();
        let value = serde_json::from_str(&body).unwrap_or(serde_json::Value::Null);
        (status, text, value)
    }

    #[test]
    fn review_packet_is_a_local_read_and_agent_exchanges_cannot_be_posted() {
        let (dir, store) = write_store();
        store
            .task_create("p", "Metrics", "Budget", None, None, None, None)
            .unwrap();
        let path = dir.path().join("p/tasks.json");
        let before = std::fs::read(&path).unwrap();
        let url = "/api/review-packet";
        let query = "project=p&id=1";
        let get = |q, headers| {
            let mut request = write_req(url, q, headers, &[]);
            request.method = "GET".into();
            resp_parts(&route(&request, &store))
        };
        let local = &[("host", "127.0.0.1:7878")][..];
        let (status, _, packet) = get(query, local);
        assert_eq!(status, 200);
        assert_eq!(packet["trusted"], false);
        assert_eq!(
            packet,
            serde_json::json!(store.review_packet("p", 1, None).unwrap())
        );
        assert_eq!(get("id=1", local).0, 400);
        assert_eq!(get("project=p&id=bad", local).0, 400);
        assert_eq!(get("project=p&id=2", local).0, 404);
        assert_eq!(get(query, &[("host", "outside.example")]).0, 403);
        assert_eq!(
            get(query, &[local[0], ("origin", "http://outside.example")]).0,
            403
        );
        assert_eq!(resp_parts(&route(&req("POST", url, query), &store)).0, 405);
        for action in ["request", "answer", "withdraw"] {
            let body = serde_json::json!({
                "author":"alex", "role":"developer", "recipient":"den", "text":"hello",
                "client_message_id":"id-1", "exchange":action
            });
            let request = post_json("/api/tasks/1/comments", "project=p", body);
            let (status, _, error) = resp_parts(&route(&request, &store));
            assert_eq!(status, 400);
            assert!(
                error["error"]
                    .as_str()
                    .unwrap()
                    .contains("unknown field `exchange`")
            );
        }
        assert_eq!(std::fs::read(path).unwrap(), before);
    }

    #[test]
    fn team_timeline_before_is_exclusive_and_scoped() {
        let (_dir, store) = write_store();
        for name in ["First", "Second"] {
            store
                .task_create("p", name, "", Some("pending"), None, None, None)
                .unwrap();
        }
        store
            .agent_register(
                "p",
                "dev",
                Some("s"),
                vec!["developer".into()],
                vec![],
                None,
            )
            .unwrap();
        let take = serde_json::from_value(serde_json::json!({"operation":"take","id":1})).unwrap();
        store.agent_work("p", "dev", "s", take).unwrap();
        let get = |q| resp_parts(&route(&req("GET", "/api/team", q), &store));
        let (code, _, page) = get("project=p&timeline=1&before=1%3Ao%3A1");
        assert_eq!(code, 200);
        assert_eq!(page["entries"], serde_json::json!([]));
        assert_eq!(page["totals"]["attempts"], 1);
        assert_eq!(page["omitted_active"], 0);
        assert_eq!(get("project=p&timeline=1&id=2&before=1:o:1").0, 409);
        assert_eq!(get("project=p&before=1:o:1").0, 400);
        assert_eq!(get("project=p&stats=1&before=1:o:1").0, 400);
    }

    #[test]
    fn knowledge_routes_validate_parameters_and_queue_writes() {
        let (_dir, s) = write_store();
        s.task_create("p", "Metrics", "Budget", Some("backlog"), None, None, None)
            .unwrap();
        let get = |url, q| resp_parts(&route(&req("GET", url, q), &s));
        let summary = get("/api/team", "project=p&brief_chars=500");
        assert_eq!(summary.0, 200);
        assert_eq!(summary.2["ids"], serde_json::json!([1]));
        assert!(summary.2["text"].as_str().unwrap().contains("Metrics"));
        let risks = get("/api/team", "project=p&risk_chars=500&risk_since=0");
        assert_eq!(risks.0, 200);
        assert_eq!(risks.2["counts"]["affected"], 0);
        assert_eq!(risks.2["trusted"], false);
        let timeline = get("/api/team", "project=p&timeline=1&id=1");
        assert_eq!(timeline.0, 200);
        assert_eq!(timeline.2["entries"], serde_json::json!([]));
        assert_eq!(timeline.2["id"], 1);
        assert_eq!(get("/api/team", "project=p&timeline=1&id=999").0, 404);
        assert_eq!(
            get("/api/team", "project=p&critical_path=1&id=1").2["id"],
            1
        );
        assert_eq!(get("/api/team", "project=p&critical_path=1&id=999").0, 404);
        assert_eq!(get("/api/team", "project=p&budget=1").2["pending_calls"], 0);
        assert_eq!(
            get("/api/conflicts", "project=p&id=1").2["human_review"],
            true
        );
        assert_eq!(get("/api/conflicts", "project=p&id=1&limit=0").0, 400);
        assert_eq!(get("/api/conflicts", "project=p&id=1&include=bad").0, 400);
        for invalid in [
            "project=p&critical_path=1&budget=1",
            "project=p&critical_path=1&timeline=1",
            "project=p&budget=1&id=1",
            "project=p&timeline=0",
            "project=p&timeline=1&stats=1",
            "project=p&timeline=1&brief_chars=500",
            "project=p&brief_chars=499",
            "project=p&brief_chars=oops",
            "project=p&brief_chars=24001",
            "project=p&brief_chars=6000&id=1",
            "project=p&risk_chars=499",
            "project=p&risk_chars=24001",
            "project=p&risk_chars=x",
            "project=p&risk_since=0",
            "project=p&risk_chars=6000&risk_since=invalid",
            "project=p&risk_chars=6000&risk_since=-1",
            "project=p&risk_chars=6000&risk_since=999999999999",
            "project=p&risk_chars=6000&brief_chars=6000",
            "project=p&risk_chars=6000&budget=1",
            "project=p&risk_chars=6000&timeline=1",
            "project=p&risk_chars=6000&id=1",
            "project=p&risk_chars=6000&before=1:o:1",
        ] {
            assert_eq!(get("/api/team", invalid).0, 400);
        }
        assert_eq!(
            get("/api/search", "project=p&q=budget").2["hits"][0]["id"],
            1
        );
        assert_eq!(get("/api/search", "project=p&q=test&limit=oops").0, 400);
        assert_eq!(get("/api/search", "project=p&research=oops").0, 400);
        assert_eq!(get("/api/search", "project=p&research=true").2["total"], 0);
        assert_eq!(get("/api/search", "project=p&q=test&offset=-1").0, 400);
        assert_eq!(get("/api/context", "project=p&id=1&max_chars=10").0, 400);
        assert_eq!(get("/api/context", "project=p&id=1&include=2").0, 404);
        assert_eq!(get("/api/context", "project=p&id=1&include=bad").0, 400);
        assert_eq!(get("/api/context", "project=p&id=1").2["id"], 1);
        let payload = serde_json::json!({"work_type":"analysis","previous_type":"general","previous_status":"backlog"});
        let mut bad = post_json("/api/tasks/1/queue", "project=p", payload.clone());
        bad.headers
            .push(("origin".into(), "https://example.org".into()));
        assert_eq!(resp_parts(&route(&bad, &s)).0, 403);
        assert_eq!(
            s.task_get("p", 1).unwrap().task.status,
            crate::store::Status::Backlog
        );
        let post = post_json("/api/tasks/1/queue", "project=p", payload);
        assert_eq!(resp_parts(&route(&post, &s)).2["work_type"], "analysis");
        assert_eq!(get("/api/search", "project=p&research=true").2["total"], 1);
        assert_eq!(resp_parts(&route(&post, &s)).0, 409);
        assert_eq!(
            get("/api/team", "project=p").2["queue"][0]["reason"],
            "unstaffed"
        );
    }

    #[test]
    fn recovery_route_requires_expired_work_and_a_current_attempt() {
        let (root, store) = write_store();
        store
            .task_create("p", "Investigate", "", Some("pending"), None, None, None)
            .unwrap();
        store
            .agent_register(
                "p",
                "ana",
                Some("private-session"),
                vec!["analyst".into()],
                vec![],
                None,
            )
            .unwrap();
        let receipt = store
            .agent_work(
                "p",
                "ana",
                "private-session",
                crate::store::team::WorkAction::Take {
                    id: Some(1),
                    lease_ttl: None,
                    any_owner: false,
                    balanced: false,
                    accept_offers: false,
                    context_chars: None,
                    max_handoffs: None,
                },
            )
            .unwrap()
            .unwrap();
        let path = root.path().join("p/tasks.json");
        let before = std::fs::read(&path).unwrap();
        let submit = |data: &serde_json::Value| {
            let request = post_json("/api/tasks/1/queue", "project=p", data.clone());
            resp_parts(&route(&request, &store))
        };
        let mut data = serde_json::json!({
            "previous_status":"in_progress","previous_type":"general","previous_owner":null,
            "work_type":"general","owner":null,"recover":{"attempt":1,"agent":"ana"}
        });
        assert_eq!(submit(&data).0, 400);
        data["recover"]["lease_until"] = serde_json::json!(receipt.lease_until);
        assert_eq!(submit(&data).0, 409);
        store
            .agent_deregister("p", "ana", "private-session")
            .unwrap();
        assert_eq!(submit(&data).0, 409);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let mut file: serde_json::Value = serde_json::from_slice(&before).unwrap();
        file["tasks"][0]["lease_until"] = serde_json::json!("2001-01-01T00:00:00Z");
        std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
        assert_eq!(submit(&data).0, 409);
        let queue = resp_parts(&route(&req("GET", "/api/team", "project=p"), &store)).2;
        assert_eq!(
            queue["queue"][0]["recovery_candidates"],
            serde_json::json!([])
        );
        data["recover"] = queue["queue"][0]["recovery"].clone();
        let mut cross_origin = post_json("/api/tasks/1/queue", "project=p", data.clone());
        cross_origin
            .headers
            .push(("origin".into(), "https://example.org".into()));
        assert_eq!(resp_parts(&route(&cross_origin, &store)).0, 403);
        let (status, _, returned) = submit(&data);
        assert_eq!(status, 200);
        assert_eq!(returned["status"], "pending");
        assert_eq!(submit(&data).0, 409);
    }

    #[test]
    fn combined_brief_keeps_each_query_inside_one_budget_without_writing() {
        let (root, s) = write_store();
        for (i, word) in ["цена", "ставка"].iter().enumerate() {
            s.task_create(
                "p",
                word,
                &"основной текст ".repeat(600),
                None,
                None,
                None,
                None,
            )
            .unwrap();
            s.comment_add(
                "p",
                i as u64 + 1,
                "Нина",
                "analyst",
                &format!("{} {word} проверена", "архив ".repeat(600)),
            )
            .unwrap();
            s.comment_add("p", i as u64 + 1, "Нина", "analyst", &"другое ".repeat(700))
                .unwrap();
        }
        let path = root.path().join("p/tasks.json");
        let before = std::fs::read(&path).unwrap();
        let request = |picks| {
            post_json(
                "/api/context",
                "",
                serde_json::json!({
                    "project":"p","id":1,"picks":picks,"max_chars":1000
                }),
            )
        };
        let body = request(serde_json::json!([
            {"id":1,"source":"comment","focus":"цена"},{"id":2,"focus":"ставка"}
        ]));
        let (status, _, doc) = resp_parts(&route(&body, &s));
        assert_eq!(status, 200);
        assert_eq!(doc["ids"], serde_json::json!([1, 2]));
        let text = doc["text"].as_str().unwrap();
        assert!(
            text.contains("цена проверена") && text.contains("ставка проверена"),
            "{text}"
        );
        assert!(text.chars().count() <= 1000);
        let mut bad = body;
        bad.headers
            .push(("origin".into(), "https://example.org".into()));
        assert_eq!(resp_parts(&route(&bad, &s)).0, 403);
        for picks in [
            serde_json::json!([{"id":1,"source":"other"}]),
            serde_json::json!([{"id":1},{"id":1}]),
            serde_json::json!([{"id":2,"focus":"\""}]),
        ] {
            assert_eq!(resp_parts(&route(&request(picks), &s)).0, 400);
        }
        assert_eq!(std::fs::read(path).unwrap(), before);
    }

    #[test]
    fn preview_and_saved_source_follow_the_same_filter_and_latest_text() {
        let (_dir, s) = write_store();
        s.task_create("p", "Main", "", None, None, None, None)
            .unwrap();
        s.task_create("p", "Evidence", "Тариф старый", None, None, None, None)
            .unwrap();
        s.comment_add("p", 2, "Анна", "analyst", "Тариф новый")
            .unwrap();
        let preview = |extra: &str| {
            resp_parts(&route(
                &req(
                    "GET",
                    "/api/source-preview",
                    &format!("project=p&id=2&{extra}"),
                ),
                &s,
            ))
        };
        assert_eq!(preview("source=unknown").0, 400);
        assert_eq!(preview("focus=%22").0, 400);
        let (status, _, body) = preview("source=comment&focus=Тариф");
        assert_eq!(status, 200);
        assert_eq!(body["passage"]["text"], "Тариф новый");
        assert!(body["warnings"].as_array().unwrap().is_empty());
        assert_eq!(
            s.task_sources("p", 1, Default::default(), None)
                .unwrap()
                .revision,
            0
        );
        let edit = |source| {
            resp_parts(&route(
                &post_json(
                    "/api/tasks/1/sources",
                    "project=p",
                    serde_json::json!({"add":[{"id":2,"focus":"Тариф","source":source}]}),
                ),
                &s,
            ))
        };
        assert_eq!(edit("unknown").0, 400);
        assert_eq!(edit("comment").0, 200);
        s.comment_add("p", 2, "Анна", "analyst", "Тариф подтверждён")
            .unwrap();
        let context = s.task_context("p", 1, None).unwrap();
        assert!(context.text.contains("Тариф подтверждён"));
        assert!(!context.text.contains("Тариф старый"));
        let empty = preview("source=comment&focus=missing").2;
        assert!(empty["passage"].is_null() && !empty["warnings"].as_array().unwrap().is_empty());
    }

    #[test]
    fn saved_sources_require_local_json_and_guard_stale_removal() {
        let (_dir, s) = write_store();
        for subject in ["Main", "Evidence"] {
            s.task_create("p", subject, "", None, None, None, None)
                .unwrap();
        }
        let payload = serde_json::json!({"add":[{"id":2,"note":"Read first"}]});
        let request = |body| post_json("/api/tasks/1/sources", "project=p", body);
        let mut bad = request(payload.clone());
        bad.headers
            .push(("origin".into(), "https://example.org".into()));
        assert_eq!(resp_parts(&route(&bad, &s)).0, 403);
        let list = || resp_parts(&route(&req("GET", "/api/sources", "project=p&id=1"), &s)).2;
        assert_eq!(list()["revision"], 0);
        assert_eq!(resp_parts(&route(&request(payload), &s)).0, 200);
        assert_eq!(list()["items"][0]["note"], "Read first");
        let remove = |revision| {
            resp_parts(&route(
                &request(serde_json::json!({"remove":[2],"revision":revision})),
                &s,
            ))
            .0
        };
        assert_eq!(remove(0), 409);
        assert_eq!(list()["revision"], 1);
        assert_eq!(remove(1), 200);
        assert_eq!(list()["items"], serde_json::json!([]));
    }

    #[test]
    fn index_html_has_no_external_urls() {
        assert!(!INDEX_HTML.contains("http://"));
        assert!(!INDEX_HTML.contains("https://"));
        assert!(!INDEX_HTML.contains("//cdn."));
    }

    #[test]
    fn pr_watch_route_validates_and_preserves_task_stage() {
        let (_dir, store) = write_store();
        store
            .task_create("p", "PR", "", Some("review"), None, None, None)
            .unwrap();
        let post = |body| {
            resp_parts(&route(
                &post_json("/api/tasks/1/pr-watch", "project=p", body),
                &store,
            ))
        };
        let valid = serde_json::json!({"action":"schedule","url":"https://github.com/acme/demo/pull/42","minutes":2});
        for (key, value) in [
            ("minutes", serde_json::json!(0)),
            (
                "url",
                serde_json::json!("https://example.com/acme/demo/pull/42"),
            ),
            ("extra", serde_json::json!(true)),
        ] {
            let mut bad = valid.clone();
            bad[key] = value;
            assert_eq!(post(bad).0, 400);
        }
        let (code, _, v) = post(valid.clone());
        assert_eq!(code, 200);
        assert_eq!(v["status"], "review");
        assert_eq!(post(valid).0, 409);
        let (code, _, stopped) =
            post(serde_json::json!({"action":"stop","version":v["pr_watch"]["version"]}));
        assert_eq!(code, 200);
        assert!(stopped["pr_watch"]["next_at"].is_null());
    }

    #[test]
    fn review_route_transitions_and_status_codes() {
        let (dir, store) = write_store();
        store
            .task_create("p", "dev work", "", Some("in_progress"), None, None, None)
            .unwrap();
        let route_json = |action: serde_json::Value| {
            let r = post_json("/api/tasks/1/review", "project=p", action);
            resp_parts(&route(&r, &store))
        };

        let (status, _, view) = route_json(serde_json::json!({"action": "request"}));
        assert_eq!(status, 200);
        assert_eq!(view["status"], "review");
        assert_eq!(view["reviewer"], "человек");

        // return without a reason: 400, nothing mutates
        let tasks_before = std::fs::read(dir.path().join("p/tasks.json")).unwrap();
        let (status, _, body) = route_json(serde_json::json!({"action": "return"}));
        assert_eq!(status, 400);
        assert_eq!(body["error"], "review reason must not be empty");
        assert_eq!(
            std::fs::read(dir.path().join("p/tasks.json")).unwrap(),
            tasks_before
        );

        let (status, _, view) = route_json(
            serde_json::json!({"action": "return", "reason": "нужен тест на пустой ответ"}),
        );
        assert_eq!(status, 200);
        assert_eq!(view["status"], "in_progress");
        let comments = store.comments_read("p", 1, None).unwrap().comments;
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].text, "нужен тест на пустой ответ");
        assert_eq!(comments[0].role, "человек");

        // approve on a task that is not in review → 409 with the exact text
        let (status, _, body) = route_json(serde_json::json!({"action": "approve"}));
        assert_eq!(status, 409);
        assert_eq!(
            body["error"],
            "task #1 must be in review (current status: in_progress)"
        );

        route_json(serde_json::json!({"action": "request"}));
        let (status, _, view) = route_json(serde_json::json!({"action": "approve"}));
        assert_eq!(status, 200);
        assert_eq!(view["status"], "completed");
        assert_eq!(view["human_accepted"], false);

        // unknown action is bad input (400), before any status check
        let (status, _, body) = route_json(serde_json::json!({"action": "ship"}));
        assert_eq!(status, 400);
        assert_eq!(
            body["error"],
            "invalid review action: 'ship' (allowed: request, approve, return)"
        );
        let (status, _, body) = route_json(serde_json::json!({"action": "ship", "extra": 1}));
        assert_eq!(status, 400);
        assert!(body["error"].as_str().unwrap().contains("unknown field"));

        // security: JSON content-type is mandatory, a foreign Origin is refused
        let no_type = write_req(
            "/api/tasks/1/review",
            "project=p",
            &[("host", "127.0.0.1:7878")],
            br#"{"action":"request"}"#,
        );
        assert_eq!(resp_parts(&route(&no_type, &store)).0, 415);
        let bad_origin = write_req(
            "/api/tasks/1/review",
            "project=p",
            &[
                ("content-type", "application/json"),
                ("host", "127.0.0.1:7878"),
                ("origin", "http://evil.example"),
            ],
            br#"{"action":"request"}"#,
        );
        assert_eq!(resp_parts(&route(&bad_origin, &store)).0, 403);
        // missing project
        let (status, _, body) = resp_parts(&route(
            &post_json(
                "/api/tasks/1/review",
                "",
                serde_json::json!({"action": "request"}),
            ),
            &store,
        ));
        assert_eq!(status, 400);
        assert_eq!(body["error"], "missing query parameter: project");
    }

    /// #79: the drawer preview reads bytes from a recorded attachment only.
    #[test]
    fn attachment_route_serves_recorded_bytes_and_refuses_traversal() {
        let (dir, store) = write_store();
        store
            .task_create("p", "t", "", None, None, None, None)
            .unwrap();
        let src = dir.path().join("menu.png");
        std::fs::write(&src, b"\x89PNG\r\n\x1a\nbytes").unwrap();
        store
            .task_attach("p", 1, &src, None, "меню", None, None)
            .unwrap();

        let resp = route(&req("GET", "/attachments/1/menu.png", "project=p"), &store);
        let head = String::from_utf8_lossy(&resp[..resp.len() - 12]).to_string();
        assert!(head.starts_with("HTTP/1.1 200 OK"), "{head}");
        assert!(head.contains("Content-Type: image/png"), "{head}");
        assert!(resp.ends_with(b"\x89PNG\r\n\x1a\nbytes"));
        // beyond the recorded set nothing is reachable: traversal, other project files, other ids
        for attack in [
            "/attachments/1/..%2Fproject.json",
            "/attachments/1/project.json",
            "/attachments/9/menu.png",
        ] {
            let (status, _, _) = resp_parts(&route(&req("GET", attack, "project=p"), &store));
            assert_eq!(status, 404, "{attack}");
        }
        assert_eq!(
            resp_parts(&route(&req("GET", "/attachments/1/menu.png", ""), &store)).0,
            400,
            "project is required"
        );
        assert_eq!(
            resp_parts(&route(
                &req("GET", "/attachments/1/menu.png", "project=ghost"),
                &store
            ))
            .0,
            404
        );
    }

    #[test]
    fn index_html_embeds_seven_columns_and_cli_hint() {
        for label in [
            "Бэклог",
            "В проработке",
            "Очередь",
            "В разработке",
            "На тестировании",
            "Заблокированы",
            "Готово",
        ] {
            assert!(INDEX_HTML.contains(label), "missing column label {label}");
        }
        assert!(INDEX_HTML.contains("taskcraft-cli project create"));
        assert!(INDEX_HTML.contains("taskcraft.ui.project"));
        assert!(!INDEX_HTML.contains("criteria"));
        assert!(!INDEX_HTML.contains("skipped"));
    }

    #[test]
    fn index_html_uses_snake_case_fields_only() {
        for f in [
            "blocked_by",
            "created_at",
            "updated_at",
            "subject",
            "owner",
            "blocks",
            "priority",
        ] {
            assert!(INDEX_HTML.contains(f), "missing field {f}");
        }
        for camel in ["blockedBy", "createdAt", "updatedAt", "taskCount"] {
            assert!(
                !INDEX_HTML.contains(camel),
                "camelCase field leaked: {camel}"
            );
        }
    }

    #[test]
    fn percent_decode_handles_utf8_and_literals() {
        assert_eq!(percent_decode("probe"), "probe");
        assert_eq!(percent_decode("a%20b"), "a b");
        assert_eq!(percent_decode("%D0%BF%D1%80%D0%BE"), "про");
        assert_eq!(percent_decode("a+b"), "a+b");
        assert_eq!(percent_decode("bad%zz"), "bad%zz");
    }

    #[test]
    fn query_param_extracts_project() {
        assert_eq!(
            query_param("project=probe&x=1", "project").as_deref(),
            Some("probe")
        );
        assert_eq!(query_param("x=1", "project"), None);
        assert_eq!(
            query_param("project=%D0%BF", "project").as_deref(),
            Some("п")
        );
    }

    #[test]
    fn response_headers_follow_spec() {
        let s = String::from_utf8(json_response(405, b"{}")).unwrap();
        assert!(s.starts_with("HTTP/1.1 405 Method Not Allowed"));
        assert!(s.contains("Allow: GET"));
        let s = String::from_utf8(json_response(200, b"[]")).unwrap();
        assert!(s.starts_with("HTTP/1.1 200 OK"));
        assert!(s.contains("Content-Type: application/json; charset=utf-8"));
        assert!(s.contains("Content-Length: 2"));
        let s = String::from_utf8(html_response(b"<p>x</p>", false)).unwrap();
        assert!(!s.contains("frame-ancestors"));
        let guarded = String::from_utf8(html_response(b"<p>x</p>", true)).unwrap();
        assert!(guarded.contains("Content-Security-Policy: frame-ancestors 'none'\r\n"));
        assert!(guarded.contains("X-Frame-Options: DENY\r\n"));
        assert!(s.contains("Content-Type: text/html; charset=utf-8"));
    }

    #[test]
    fn route_errors() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        let s = String::from_utf8(route(&req("POST", "/api/projects", ""), &store)).unwrap();
        assert!(s.starts_with("HTTP/1.1 415"));
        // POST /api/tasks is a write route since v0.4: no Content-Type -> 415
        let s = String::from_utf8(route(&req("POST", "/api/tasks", ""), &store)).unwrap();
        assert!(s.starts_with("HTTP/1.1 415"));
        let s = String::from_utf8(route(&req("DELETE", "/", ""), &store)).unwrap();
        assert!(s.starts_with("HTTP/1.1 405"));
        let s = String::from_utf8(route(&req("GET", "/nope", ""), &store)).unwrap();
        assert!(s.starts_with("HTTP/1.1 404"));
        let s = String::from_utf8(route(&req("GET", "/api/tasks", ""), &store)).unwrap();
        assert!(s.starts_with("HTTP/1.1 400"));
        assert!(s.contains("missing query parameter: project"));
        let s =
            String::from_utf8(route(&req("GET", "/api/tasks", "project=ghost"), &store)).unwrap();
        assert!(s.starts_with("HTTP/1.1 404"));
        assert!(s.contains("project 'ghost' not found in data dir '"));
        let s = String::from_utf8(route(&req("GET", "/", ""), &store)).unwrap();
        assert!(s.starts_with("HTTP/1.1 200"));
        assert!(s.contains("<!doctype html>"));
    }

    #[test]
    fn tasks_payload_ok_and_errors() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        store.project_create("p").unwrap();
        store
            .task_create("p", "Схема", "", None, None, Some("dev".into()), None)
            .unwrap();
        let body = tasks_payload(&store, "p").unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["project"], "p");
        assert_eq!(v["tasks"][0]["subject"], "Схема");
        assert_eq!(v["tasks"][0]["owner"], "dev");
        assert_eq!(v["tasks"][0]["priority"], "medium");
        assert_eq!(v["tasks"][0]["human_accepted"].as_bool(), Some(false));
        assert!(v["tasks"][0]["blocks"].is_array());
        assert!(v.get("skipped").is_none());
        store
            .task_update("p", 1, None, None, None, Some("deleted"), None, None, None)
            .unwrap();
        let body = tasks_payload(&store, "p").unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["tasks"].as_array().unwrap().len(), 0);
        let (status, msg) = tasks_payload(&store, "ghost").unwrap_err();
        assert_eq!(status, 404);
        assert!(
            msg.starts_with("project 'ghost' not found in data dir '"),
            "{msg}"
        );
        let (status, _) = tasks_payload(&store, "../x").unwrap_err();
        assert_eq!(status, 404);
        store.project_create("broken").unwrap();
        std::fs::write(dir.path().join("broken/tasks.json"), "{ nope").unwrap();
        let (status, msg) = tasks_payload(&store, "broken").unwrap_err();
        assert_eq!(status, 500);
        assert!(msg.starts_with("corrupt file:"), "{msg}");
    }

    #[test]
    fn projects_payload_counts_non_deleted_and_survives_broken_project() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        store.project_create("a").unwrap();
        store.project_create("broken").unwrap();
        store
            .task_create("a", "one", "", None, None, None, None)
            .unwrap();
        store
            .task_create("a", "two", "", None, None, None, None)
            .unwrap();
        store
            .task_update("a", 2, None, None, None, Some("deleted"), None, None, None)
            .unwrap();
        std::fs::write(dir.path().join("broken/tasks.json"), "{ nope").unwrap();
        let body = projects_payload(&store).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let arr = v.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["name"], "a");
        assert_eq!(arr[0]["task_count"], 1);
        assert!(arr[0]["created_at"].is_string());
        assert_eq!(arr[1]["name"], "broken");
        assert_eq!(arr[1]["task_count"], 0);
    }

    #[test]
    fn primary_and_child_routes_are_strict_and_project_scoped() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        let post = |path, value| resp_parts(&route(&post_json(path, "", value), &store));
        let policy = serde_json::json!({"primary":"app","expected":""});
        assert_eq!(
            post("/api/projects", serde_json::json!({"name":"app"})).0,
            201
        );
        let bad = write_req(
            "/api/workspace",
            "",
            &[
                ("content-type", "application/json"),
                ("host", "127.0.0.1:7878"),
                ("origin", "http://other.example"),
            ],
            policy.to_string().as_bytes(),
        );
        assert_eq!(resp_parts(&route(&bad, &store)).0, 403);
        assert_eq!(
            post("/api/workspace", serde_json::json!({"primary":"app"})).0,
            400
        );
        assert_eq!(post("/api/workspace", policy.clone()).0, 200);
        assert_eq!(post("/api/workspace", policy).0, 409);
        assert_eq!(
            post("/api/projects", serde_json::json!({"name":"sprint"})).0,
            409
        );
        assert_eq!(
            post(
                "/api/projects",
                serde_json::json!({"name":"other","separate":true})
            )
            .0,
            201
        );
        assert_eq!(
            post(
                "/api/tasks",
                serde_json::json!({"project":"app","subject":"parent"})
            )
            .0,
            200
        );
        let (_, _, child) = post(
            "/api/tasks",
            serde_json::json!({"project":"app","subject":"unit","parent":1}),
        );
        assert_eq!(child["parent"], 1);
        assert_eq!(child["status"], "backlog");
        assert_eq!(child["blocked_by"], serde_json::json!([]));
        assert_ne!(
            post(
                "/api/tasks",
                serde_json::json!({"project":"other","subject":"unit","parent":1})
            )
            .0,
            200
        );
        let (status, _, view) =
            resp_parts(&route(&req("GET", "/api/workspace", "tasks=1"), &store));
        assert_eq!(status, 200);
        assert_eq!(view["primary"], "app");
        assert_eq!(view["projects"][0]["tasks"][1]["parent"], 1);
        assert_eq!(view["projects"][1]["open_count"], 0);
    }

    #[test]
    fn write_project_create_reports_partial_success_without_local_error_details() {
        let response = project_create_response(Err(StoreError::ProjectCreatedWithoutPrimary {
            project: crate::store::ProjectMeta {
                name: "shop".into(),
                created_at: "2026-01-02T12:00:00Z".into(),
            },
            cause: Box::new(StoreError::WorkspaceConflict("details for the CLI".into())),
        }));
        let (status, _, created) = resp_parts(&response);
        assert_eq!(status, 201);
        assert_eq!(
            created,
            serde_json::json!({
                "name": "shop", "created_at": "2026-01-02T12:00:00Z", "primary_warning": "not_set",
            })
        );
    }

    #[test]
    fn write_project_create_persists_and_lists_empty_project() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        let r = post_json(
            "/api/projects",
            "",
            serde_json::json!({"name": "новый-проект"}),
        );
        let (status, _, created) = resp_parts(&route(&r, &store));
        assert_eq!(status, 201, "{created}");
        assert_eq!(created["name"], "новый-проект");
        assert!(created["created_at"].is_string());
        assert_eq!(created.as_object().unwrap().len(), 2);
        assert!(dir.path().join("новый-проект/project.json").is_file());
        assert!(dir.path().join("новый-проект/tasks.json").is_file());
        assert!(
            store
                .task_list("новый-проект", None, None, None)
                .unwrap()
                .is_empty()
        );

        let projects: serde_json::Value =
            serde_json::from_slice(&projects_payload(&store).unwrap()).unwrap();
        assert_eq!(
            projects,
            serde_json::json!([{
                "name": "новый-проект",
                "created_at": created["created_at"],
                "task_count": 0,
            }])
        );
    }

    #[test]
    fn write_project_create_rejects_duplicate_invalid_and_non_strict_payloads() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        store.project_create("existing").unwrap();
        let before = std::fs::read(dir.path().join("existing/project.json")).unwrap();

        let r = post_json("/api/projects", "", serde_json::json!({"name": "existing"}));
        let (status, _, error) = resp_parts(&route(&r, &store));
        assert_eq!(
            (status, error["error"].as_str()),
            (409, Some("project already exists: 'existing'"))
        );
        assert_eq!(
            std::fs::read(dir.path().join("existing/project.json")).unwrap(),
            before
        );

        for (name, reason) in [
            ("", "must not be empty"),
            (
                "../escape",
                "must not contain \\ / : * ? \" < > | or control characters",
            ),
            ("name.", "must not end with a dot or space"),
        ] {
            let r = post_json("/api/projects", "", serde_json::json!({"name": name}));
            let (status, _, error) = resp_parts(&route(&r, &store));
            assert_eq!(status, 400, "{error}");
            assert_eq!(
                error["error"].as_str(),
                Some(format!("invalid project name: {reason}").as_str())
            );
            assert_eq!(store.project_list().unwrap().len(), 1);
        }
        for body in [
            serde_json::json!({}),
            serde_json::json!({"name": "new", "description": "not accepted"}),
            serde_json::json!({"name": 42}),
        ] {
            let (status, _, error) =
                resp_parts(&route(&post_json("/api/projects", "", body), &store));
            assert_eq!(status, 400, "{error}");
        }
        let malformed = write_req("/api/projects", "", OK_HEADERS, b"{ nope");
        assert_eq!(resp_parts(&route(&malformed, &store)).0, 400);
        assert_eq!(store.project_list().unwrap().len(), 1);
    }

    #[test]
    fn write_project_create_uses_security_before_store() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        let body = serde_json::to_vec(&serde_json::json!({"name": "refused"})).unwrap();
        for (headers, expected_status, expected_error) in [
            (
                vec![("host", "127.0.0.1:7878")],
                415,
                ERR_MEDIA_TYPE.to_string(),
            ),
            (
                vec![
                    ("content-type", "application/json"),
                    ("host", "127.0.0.1:7878"),
                    ("origin", "http://evil.example"),
                ],
                403,
                err_origin(TEST_PORT),
            ),
            (
                vec![
                    ("content-type", "application/json"),
                    ("host", "evil.example:7878"),
                ],
                403,
                err_host(TEST_PORT),
            ),
        ] {
            let r = write_req("/api/projects", "", &headers, &body);
            let (status, _, error) = resp_parts(&route(&r, &store));
            assert_eq!(status, expected_status);
            assert_eq!(error["error"], expected_error);
            assert!(!dir.path().join("refused").exists());
        }
        let r = write_req(
            "/api/projects",
            "",
            &[
                ("content-type", "application/json; charset=utf-8"),
                ("host", "localhost:7878"),
                ("origin", "http://localhost:7878"),
            ],
            &body,
        );
        assert_eq!(resp_parts(&route(&r, &store)).0, 201);
        assert!(dir.path().join("refused/project.json").is_file());
    }

    #[test]
    fn index_html_has_project_create_contract() {
        for id in [
            "new-project-btn",
            "project-create-root",
            "project-create-form",
            "project-create-name",
            "project-create-submit",
            "project-create-cancel",
            "project-create-close",
            "project-create-error",
        ] {
            assert!(
                INDEX_HTML.contains(&format!("id=\"{id}\"")),
                "missing #{id}"
            );
        }
        assert!(
            INDEX_HTML.contains(
                "postJson('/api/projects', { name, first: !separate, separate, primary })"
            )
        );
        assert!(INDEX_HTML.contains("Создать первую задачу"));
        assert!(INDEX_HTML.contains("function openProjectCreate("));
        assert!(INDEX_HTML.contains("function closeProjectCreate("));
        assert!(INDEX_HTML.contains("projectCreateReturnFocus"));
        assert!(INDEX_HTML.contains("projectCreateGeneration"));
        assert!(INDEX_HTML.contains("el.projectCreateRoot.addEventListener('keydown'"));
        assert!(INDEX_HTML.contains("el.projectCreateClose.focus();"));
        assert!(INDEX_HTML.contains("if (e.key === 'Escape')"));
        assert!(!INDEX_HTML.contains("method: 'DELETE'"));
    }

    #[test]
    fn index_html_sequences_and_polls_project_list() {
        assert!(INDEX_HTML.contains("let projectsRequestSequence = 0;"));
        assert!(INDEX_HTML.contains("const sequence = ++projectsRequestSequence;"));
        assert!(INDEX_HTML.contains("if (sequence !== projectsRequestSequence) return;"));
        assert!(INDEX_HTML.contains("projectsRequestSequence += 1;"));
        let tick = INDEX_HTML
            .split("async function tick()")
            .nth(1)
            .and_then(|tail| tail.split("// ---------- drawer ----------").next())
            .expect("tick body");
        assert!(tick.contains("await loadProjects(!state.started || state.projects.length === 0)"));
    }

    #[test]
    fn write_create_forces_backlog_owner_and_defaults() {
        let (_dir, store) = write_store();
        let r = post_json(
            "/api/tasks",
            "",
            serde_json::json!({"project": "p", "subject": "новая", "description": "d", "priority": "high"}),
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(status, 200);
        assert_eq!(v["id"], 1);
        assert_eq!(v["status"], "backlog");
        assert_eq!(v["owner"], serde_json::Value::Null);
        assert_eq!(v["human_accepted"], serde_json::json!(false));
        assert_eq!(v["priority"], "high");
        assert_eq!(v["description"], "d");
        // absent priority -> medium; absent description -> ""
        let r = post_json(
            "/api/tasks",
            "",
            serde_json::json!({"project": "p", "subject": "вторая"}),
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!((status, v["priority"].as_str()), (200, Some("medium")));
        assert_eq!(v["description"], "");
        assert_eq!(v["human_accepted"], serde_json::json!(false));
        // both tasks are in the store
        assert_eq!(store.task_list("p", None, None, None).unwrap().len(), 2);
    }

    #[test]
    fn write_create_rejects_unknown_keys_without_mutation() {
        let (dir, store) = write_store();
        let path = dir.path().join("p/tasks.json");
        let before = std::fs::read(&path).unwrap();
        for key in [
            "status",
            "owner",
            "blocked_by",
            "human_accepted",
            "result",
            "id",
        ] {
            let mut body = serde_json::json!({"project": "p", "subject": "x"});
            body[key] = serde_json::json!("anything");
            let (status, _, v) = resp_parts(&route(&post_json("/api/tasks", "", body), &store));
            assert_eq!(status, 400, "key {key} must be rejected");
            let err = v["error"].as_str().unwrap();
            assert!(err.contains(&format!("unknown field `{key}`")), "{err}");
            assert!(
                err.contains(
                    "expected one of `project`, `subject`, `parent`, `description`, `priority`"
                ),
                "{err}"
            );
        }
        // nothing created; file byte-identical (hence sha256 equal)
        assert!(store.task_list("p", None, None, None).unwrap().is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn write_create_store_errors_exact() {
        let (dir, store) = write_store();
        let path = dir.path().join("p/tasks.json");
        let before = std::fs::read(&path).unwrap();
        let cases = [
            (
                serde_json::json!({"project": "p", "subject": "   "}),
                400u16,
                "task subject must not be empty",
            ),
            (
                serde_json::json!({"project": "p", "subject": "x", "priority": "urgent"}),
                400,
                "invalid priority: 'urgent' (allowed: low, medium, high, critical)",
            ),
            (
                serde_json::json!({"project": "ghost", "subject": "x"}),
                404,
                // DEF-4/#60: the message now names the searched data dir, so prefix-match.
                "project 'ghost' not found in data dir '",
            ),
        ];
        for (body, want_status, want_err) in cases {
            let (status, _, v) = resp_parts(&route(&post_json("/api/tasks", "", body), &store));
            let got = v["error"].as_str().unwrap_or_default();
            assert_eq!(status, want_status);
            assert!(
                got.starts_with(want_err),
                "want prefix {want_err:?}, got {got:?}"
            );
            assert_eq!(
                std::fs::read(&path).unwrap(),
                before,
                "file mutated on reject"
            );
        }
        // missing required key -> 400 serde error
        let r = post_json("/api/tasks", "", serde_json::json!({"project": "p"}));
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(status, 400);
        assert!(
            v["error"]
                .as_str()
                .unwrap()
                .contains("missing field `subject`"),
            "{v}"
        );
        // malformed JSON -> 400
        let r = write_req("/api/tasks", "", OK_HEADERS, b"{ nope");
        let (status, _, _) = resp_parts(&route(&r, &store));
        assert_eq!(status, 400);
    }

    /// #59/DEF-10: the Host/Origin allowlist is derived from the ACTUAL bind port, so an
    /// independent probe on a temp port passes WITHOUT spoofing `127.0.0.1:7878`, while a
    /// request carrying the default-port headers against a temp-port server is rejected.
    #[test]
    fn security_allowlist_follows_the_bind_port() {
        let (_dir, store) = write_store();
        let body =
            serde_json::to_vec(&serde_json::json!({"project": "p", "subject": "x"})).unwrap();

        fn on_port(port: u16, headers: &[(&str, &str)], body: &[u8]) -> Request {
            let mut r = write_req("/api/tasks", "", headers, body);
            r.server_port = port;
            r
        }

        // свой порт принимается без подмены заголовков
        let r = on_port(
            7919,
            &[
                ("content-type", "application/json"),
                ("host", "127.0.0.1:7919"),
            ],
            &body,
        );
        assert_eq!(resp_parts(&route(&r, &store)).0, 200);

        // localhost-вариант своего порта и совпадающий Origin — тоже
        let r = on_port(
            7919,
            &[
                ("content-type", "application/json"),
                ("host", "localhost:7919"),
                ("origin", "http://localhost:7919"),
            ],
            &body,
        );
        assert_eq!(resp_parts(&route(&r, &store)).0, 200);

        // заголовок дефолтного порта на сервере 7919 — чужой, текст называет фактический порт
        let r = on_port(
            7919,
            &[
                ("content-type", "application/json"),
                ("host", "127.0.0.1:7878"),
            ],
            &body,
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(
            (status, v["error"].as_str()),
            (403, Some(err_host(7919).as_str()))
        );

        let r = on_port(
            7919,
            &[
                ("content-type", "application/json"),
                ("host", "127.0.0.1:7919"),
                ("origin", "http://127.0.0.1:7878"),
            ],
            &body,
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(
            (status, v["error"].as_str()),
            (403, Some(err_origin(7919).as_str()))
        );

        // для дефолтного порта тексты байт-в-байт прежние (обратная совместимость §11)
        assert_eq!(
            err_host(DEFAULT_PORT),
            "forbidden Host: only 127.0.0.1:7878 and localhost:7878 are allowed"
        );
        assert_eq!(
            err_origin(DEFAULT_PORT),
            "forbidden Origin: only http://127.0.0.1:7878 and http://localhost:7878 are allowed"
        );
    }

    #[test]
    fn write_security_415_403_without_mutation() {
        let (dir, store) = write_store();
        let path = dir.path().join("p/tasks.json");
        let before = std::fs::read(&path).unwrap();
        let body =
            serde_json::to_vec(&serde_json::json!({"project": "p", "subject": "x"})).unwrap();
        // missing Content-Type -> 415
        let r = write_req("/api/tasks", "", &[("host", "127.0.0.1:7878")], &body);
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!((status, v["error"].as_str()), (415, Some(ERR_MEDIA_TYPE)));
        // wrong media type -> 415
        let r = write_req(
            "/api/tasks",
            "",
            &[("content-type", "text/plain"), ("host", "127.0.0.1:7878")],
            &body,
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!((status, v["error"].as_str()), (415, Some(ERR_MEDIA_TYPE)));
        // foreign Origin -> 403 (Host valid)
        let r = write_req(
            "/api/tasks",
            "",
            &[
                ("content-type", "application/json"),
                ("host", "127.0.0.1:7878"),
                ("origin", "http://evil.example"),
            ],
            &body,
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(
            (status, v["error"].as_str()),
            (403, Some(err_origin(TEST_PORT).as_str()))
        );
        // foreign Host -> 403
        let r = write_req(
            "/api/tasks",
            "",
            &[
                ("content-type", "application/json"),
                ("host", "evil.com:7878"),
            ],
            &body,
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(
            (status, v["error"].as_str()),
            (403, Some(err_host(TEST_PORT).as_str()))
        );
        // missing Host -> 403
        let r = write_req(
            "/api/tasks",
            "",
            &[("content-type", "application/json")],
            &body,
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(
            (status, v["error"].as_str()),
            (403, Some(err_host(TEST_PORT).as_str()))
        );
        // security checks run before payload parsing: bad CT + bad JSON still 415
        let r = write_req("/api/tasks", "", &[("host", "127.0.0.1:7878")], b"{ nope");
        let (status, _, _) = resp_parts(&route(&r, &store));
        assert_eq!(status, 415);
        // all rejections left the file untouched and no task created
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(store.task_list("p", None, None, None).unwrap().is_empty());
        // allowed variants: localhost Host + allowlisted Origin + charset parameter -> 200
        let r = write_req(
            "/api/tasks",
            "",
            &[
                ("content-type", "application/json; charset=utf-8"),
                ("host", "localhost:7878"),
                ("origin", "http://localhost:7878"),
            ],
            &body,
        );
        let (status, _, _) = resp_parts(&route(&r, &store));
        assert_eq!(status, 200);
    }

    #[test]
    fn write_transfer_only_backlog_and_owner_rules() {
        let (dir, store) = write_store();
        store
            .task_create("p", "t", "", Some("backlog"), None, None, None)
            .unwrap();
        store
            .task_create("p", "done", "", Some("completed"), None, None, None)
            .unwrap();
        let path = dir.path().join("p/tasks.json");
        // cross a second boundary so the updated_at bump is observable
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let ts_before = store.task_get("p", 1).unwrap().task.updated_at;
        let r = post_json(
            "/api/tasks/1/transfer",
            "project=p",
            serde_json::json!({"owner": "  dev  "}),
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(status, 200);
        assert_eq!(v["status"], "in_progress");
        assert_eq!(v["owner"], "dev"); // trimmed
        assert!(v["updated_at"].as_str().unwrap() > ts_before.as_str());
        let bytes = std::fs::read(&path).unwrap();
        // not backlog anymore -> 409 exact, file unchanged
        let r = post_json(
            "/api/tasks/1/transfer",
            "project=p",
            serde_json::json!({"owner": "x"}),
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(
            (status, v["error"].as_str()),
            (
                409,
                Some("task #1 must be in backlog to transfer (current status: 'in_progress')")
            )
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        // empty owner after trim -> 400 exact (payload checked before task state)
        let r = post_json(
            "/api/tasks/2/transfer",
            "project=p",
            serde_json::json!({"owner": "   "}),
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!((status, v["error"].as_str()), (400, Some(ERR_EMPTY_OWNER)));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        // missing task -> 404; missing project param -> 400; non-numeric id -> 400
        let r = post_json(
            "/api/tasks/9/transfer",
            "project=p",
            serde_json::json!({"owner": "x"}),
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(
            (status, v["error"].as_str()),
            (404, Some("task not found: #9 in project 'p'"))
        );
        let r = post_json(
            "/api/tasks/1/transfer",
            "",
            serde_json::json!({"owner": "x"}),
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(
            (status, v["error"].as_str()),
            (400, Some("missing query parameter: project"))
        );
        let r = post_json(
            "/api/tasks/abc/transfer",
            "project=p",
            serde_json::json!({"owner": "x"}),
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(
            (status, v["error"].as_str()),
            (400, Some("invalid task id: 'abc'"))
        );
        // none of the rejections mutated the file
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn acceptance_rejects_a_different_result_or_revision_even_with_the_same_timestamp() {
        let (dir, store) = write_store();
        let task = store
            .task_create("p", "done", "", Some("completed"), None, None, None)
            .unwrap()
            .task;
        let path = dir.path().join("p/tasks.json");
        let before = std::fs::read(&path).unwrap();
        let confirm = |result: &str, revision: Option<&str>, time: &str| {
            let request = post_json(
                "/api/tasks/1/accept",
                "project=p",
                serde_json::json!({
                    "accepted":true, "expected":{"updated_at":time, "result":result, "revision":revision}
                }),
            );
            resp_parts(&route(&request, &store)).0
        };
        assert_eq!(confirm("old result", None, &task.updated_at), 409);
        assert_eq!(
            confirm("", Some("previous revision"), &task.updated_at),
            409
        );
        assert_eq!(confirm("", None, "stale"), 409);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(confirm("", None, &task.updated_at), 200);
        assert!(store.task_get("p", 1).unwrap().task.human_accepted);
        store.task_set_status("p", 1, "backlog", None).unwrap();
        assert!(store.accept_completion("p", 1, true, None).is_err());
        assert!(!store.task_get("p", 1).unwrap().task.human_accepted);
    }

    #[test]
    fn write_accept_only_completed_and_noop() {
        let (dir, store) = write_store();
        store
            .task_create("p", "done", "", Some("completed"), None, None, None)
            .unwrap(); // 1
        store
            .task_create("p", "back", "", Some("backlog"), None, None, None)
            .unwrap(); // 2
        let path = dir.path().join("p/tasks.json");
        // set
        let r = post_json(
            "/api/tasks/1/accept",
            "project=p",
            serde_json::json!({"accepted": true}),
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(status, 200);
        assert_eq!(v["human_accepted"], serde_json::json!(true));
        // no-op: same value -> 200, updated_at and file bytes unchanged
        let ts = store.task_get("p", 1).unwrap().task.updated_at;
        let bytes = std::fs::read(&path).unwrap();
        let r = post_json(
            "/api/tasks/1/accept",
            "project=p",
            serde_json::json!({"accepted": true}),
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(status, 200);
        assert_eq!(v["human_accepted"], serde_json::json!(true));
        assert_eq!(v["updated_at"].as_str().unwrap(), ts.as_str());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        // unset
        let r = post_json(
            "/api/tasks/1/accept",
            "project=p",
            serde_json::json!({"accepted": false}),
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(status, 200);
        assert_eq!(v["human_accepted"], serde_json::json!(false));
        // not completed -> 409 exact, file unchanged
        let bytes = std::fs::read(&path).unwrap();
        let r = post_json(
            "/api/tasks/2/accept",
            "project=p",
            serde_json::json!({"accepted": true}),
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(
            (status, v["error"].as_str()),
            (
                409,
                Some(
                    "task #2 must be completed to change human_accepted (current status: 'backlog')"
                )
            )
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        // missing task -> 404
        let r = post_json(
            "/api/tasks/9/accept",
            "project=p",
            serde_json::json!({"accepted": true}),
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(
            (status, v["error"].as_str()),
            (404, Some("task not found: #9 in project 'p'"))
        );
        // payload: missing field / unknown key -> 400
        let r = post_json("/api/tasks/1/accept", "project=p", serde_json::json!({}));
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(status, 400);
        assert!(
            v["error"]
                .as_str()
                .unwrap()
                .contains("missing field `accepted`"),
            "{v}"
        );
        let r = post_json(
            "/api/tasks/1/accept",
            "project=p",
            serde_json::json!({"accepted": true, "owner": "x"}),
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(status, 400);
        assert!(
            v["error"]
                .as_str()
                .unwrap()
                .contains("unknown field `owner`"),
            "{v}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn project_page_read_write_strict_security_and_noop() {
        let (dir, store) = write_store();
        let meta_path = dir.path().join("p/project.json");
        let tasks_path = dir.path().join("p/tasks.json");
        let tasks_before = std::fs::read(&tasks_path).unwrap();
        let legacy_meta = std::fs::read(&meta_path).unwrap();

        let r = req("GET", "/api/project", "project=p");
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(status, 200);
        assert_eq!(v["name"], "p");
        assert_eq!(v["description"], "");
        assert_eq!(v["links"], serde_json::json!([]));
        assert_eq!(v["about"], "");
        assert_eq!(v["author"], serde_json::Value::Null);
        assert_eq!(std::fs::read(&meta_path).unwrap(), legacy_meta);

        let r = post_json(
            "/api/project/edit",
            "project=p",
            serde_json::json!({
                "author": "Человек",
                "description": "Описание проекта",
                "links": ["https://example.com/docs"],
                "about": "# Цели\n\n- первая"
            }),
        );
        let (status, _, saved) = resp_parts(&route(&r, &store));
        assert_eq!(status, 200, "{saved}");
        assert_eq!(saved["author"], "Человек");
        assert_eq!(saved["description"], "Описание проекта");
        assert!(saved["updated_at"].is_string());
        assert_eq!(std::fs::read(&tasks_path).unwrap(), tasks_before);
        let meta_saved = std::fs::read(&meta_path).unwrap();
        let about_saved = std::fs::read(dir.path().join("p/ABOUT.md")).unwrap();

        let r = req("GET", "/api/project", "project=p");
        assert_eq!(resp_parts(&route(&r, &store)).2, saved);
        let r = post_json(
            "/api/project/edit",
            "project=p",
            serde_json::json!({
                "author": "другой",
                "description": "Описание проекта",
                "links": ["https://example.com/docs"],
                "about": "# Цели\n\n- первая\n"
            }),
        );
        let (status, _, noop) = resp_parts(&route(&r, &store));
        assert_eq!(status, 200);
        assert_eq!(noop["updated_at"], saved["updated_at"]);
        assert_eq!(noop["author"], saved["author"]);
        assert_eq!(std::fs::read(&meta_path).unwrap(), meta_saved);
        assert_eq!(
            std::fs::read(dir.path().join("p/ABOUT.md")).unwrap(),
            about_saved
        );

        for body in [
            serde_json::json!({"author": "h", "path": "../tasks.json"}),
            serde_json::json!({"author": "h", "links": ["file:///etc/passwd"]}),
            serde_json::json!({"author": " ", "description": "x"}),
        ] {
            let r = post_json("/api/project/edit", "project=p", body);
            assert_eq!(resp_parts(&route(&r, &store)).0, 400);
            assert_eq!(std::fs::read(&meta_path).unwrap(), meta_saved);
            assert_eq!(
                std::fs::read(dir.path().join("p/ABOUT.md")).unwrap(),
                about_saved
            );
        }
        let body =
            serde_json::to_vec(&serde_json::json!({"author": "h", "description": "x"})).unwrap();
        let r = write_req(
            "/api/project/edit",
            "project=p",
            &[
                ("content-type", "application/json"),
                ("host", "127.0.0.1:7878"),
                ("origin", "http://evil.example"),
            ],
            &body,
        );
        assert_eq!(resp_parts(&route(&r, &store)).0, 403);
        assert_eq!(std::fs::read(&meta_path).unwrap(), meta_saved);
        let r = req("GET", "/api/project", "");
        assert_eq!(resp_parts(&route(&r, &store)).0, 400);
        let r = req("GET", "/api/project", "project=ghost");
        assert_eq!(resp_parts(&route(&r, &store)).0, 404);
    }

    #[test]
    fn index_html_has_project_page_contract() {
        for id in [
            "project-page-btn",
            "project-page",
            "project-back",
            "project-edit",
            "project-form",
            "project-author",
            "project-description-input",
            "project-links-input",
            "project-about-input",
            "project-save",
            "project-cancel",
            "project-form-error",
        ] {
            assert!(
                INDEX_HTML.contains(&format!("id=\"{id}\"")),
                "missing #{id}"
            );
        }
        assert!(
            INDEX_HTML.contains("GET /api/project")
                || INDEX_HTML.contains("'/api/project?project='")
        );
        assert!(INDEX_HTML.contains("'/api/project/edit?project='"));
        assert!(INDEX_HTML.contains("noreferrer noopener"));
        assert!(INDEX_HTML.contains("function safeProjectLink(value)"));
        assert!(INDEX_HTML.contains("new URL(value)"));
        assert!(INDEX_HTML.contains("url.protocol === 'http:'"));
        assert!(INDEX_HTML.contains("url.protocol === 'https:'"));
        assert!(INDEX_HTML.contains("url.hostname"));
        assert!(INDEX_HTML.contains(".map(safeProjectLink).filter(Boolean)"));
        let load = INDEX_HTML
            .split("async function loadProjectPage()")
            .nth(1)
            .and_then(|tail| tail.split("function openProjectPage()").next())
            .expect("loadProjectPage body");
        assert!(load.contains("const generation = projectEditGeneration"));
        assert_eq!(
            load.matches("generation !== projectEditGeneration").count(),
            2
        );
        assert!(!INDEX_HTML.contains("method: 'DELETE'"));
    }

    #[test]
    fn write_routes_405_404_matrix() {
        let (_dir, store) = write_store();
        // non-GET/POST on write paths -> 405, Allow: GET, POST
        for m in ["PUT", "DELETE", "PATCH"] {
            for p in [
                "/api/tasks",
                "/api/projects",
                "/api/tasks/1/transfer",
                "/api/tasks/1/accept",
                "/api/tasks/1/edit",
                "/api/project/edit",
            ] {
                let s = String::from_utf8(route(&req(m, p, ""), &store)).unwrap();
                assert!(s.starts_with("HTTP/1.1 405"), "{m} {p}: {s}");
                assert!(s.contains("Allow: GET, POST"), "{m} {p}: {s}");
                assert!(
                    s.contains("method not allowed: only GET and POST are supported"),
                    "{m} {p}: {s}"
                );
            }
        }
        // POST on non-write paths -> 405 Allow: GET exactly as before
        for p in ["/nope", "/api/tasks/5/other", "/"] {
            let s = String::from_utf8(route(&req("POST", p, ""), &store)).unwrap();
            assert!(s.starts_with("HTTP/1.1 405"), "POST {p}: {s}");
            assert!(s.contains("Allow: GET\r\n"), "POST {p}: {s}");
            assert!(
                s.contains("method not allowed: only GET is supported"),
                "POST {p}: {s}"
            );
        }
        // GET read paths unchanged
        let s = String::from_utf8(route(&req("GET", "/nope", ""), &store)).unwrap();
        assert!(s.starts_with("HTTP/1.1 404"), "{s}");
        let s = String::from_utf8(route(&req("GET", "/api/tasks", ""), &store)).unwrap();
        assert!(s.starts_with("HTTP/1.1 400"), "{s}");
    }

    #[test]
    fn start_hint_has_no_read_only_wording() {
        assert!(!START_HINT.contains("read-only"), "{START_HINT}");
        assert!(START_HINT.contains("human"), "{START_HINT}");
        assert!(START_HINT.contains("Ctrl+C"), "{START_HINT}");
    }

    #[test]
    fn index_html_has_create_form_and_mode_label() {
        // §8.1: entry point + mode label; misleading «read-only» is gone
        assert!(INDEX_HTML.contains("Новая задача"), "create button missing");
        assert!(INDEX_HTML.contains("запись: человек"), "mode label missing");
        assert!(
            INDEX_HTML.contains(
                "Через доску пишет человек: создание и редактирование таски, смена статуса выбором или \
                 перетаскиванием, передача в разработку, подтверждение приёмки. \
                 Агенты редактируют через CLI/MCP"
            ),
            "mode title (§3/§11) missing"
        );
        assert!(
            !INDEX_HTML.contains("read-only"),
            "misleading read-only left"
        );
        assert!(
            INDEX_HTML.contains("Сначала создайте проект"),
            "disabled title missing"
        );
        // §8.2: form dialog contract
        assert!(INDEX_HTML.contains("aria-labelledby=\"form-title\""));
        assert!(INDEX_HTML.contains("aria-modal=\"true\""));
        for id in [
            "form-subject",
            "form-description",
            "form-priority",
            "form-submit",
            "form-error",
        ] {
            assert!(
                INDEX_HTML.contains(&format!("id=\"{id}\"")),
                "missing #{id}"
            );
        }
        assert!(INDEX_HTML.contains("Заполните название"));
        assert!(
            INDEX_HTML.contains("<option value=\"medium\" selected>Средний</option>"),
            "priority default medium missing"
        );
        // §8.2 CSS verbatim
        assert!(INDEX_HTML.contains(
            ".input { width: 100%; height: 36px; padding: 0 12px; background: var(--surface); \
             border: 1px solid var(--border); border-radius: 6px; font: 400 14px/1.4 var(--font); \
             color: var(--text); transition: border-color 120ms ease, background-color 120ms ease; }"
        ));
        assert!(INDEX_HTML.contains(
            ".form-error { margin-top: 8px; font-size: 13px; line-height: 1.5; color: var(--err); overflow-wrap: anywhere; }"
        ));
        assert!(
            INDEX_HTML.contains(
                ".input:focus { outline: 2px solid var(--accent); outline-offset: 1px; }"
            ),
            "input focus ring missing"
        );
        assert!(
            INDEX_HTML.contains("min-height: 96px"),
            "textarea min-height missing"
        );
        assert!(
            INDEX_HTML.contains("resize: vertical"),
            "textarea resize missing"
        );
        // write contract in JS
        assert!(
            INDEX_HTML.contains("postJson('/api/tasks'"),
            "create POST missing"
        );
        assert!(
            INDEX_HTML.contains("Сервер taskcraft ui не отвечает"),
            "network fallback text missing"
        );
    }

    #[test]
    fn write_edit_updates_allowed_fields_without_touching_acceptance_or_result() {
        let (_dir, store) = write_store();
        store
            .task_create("p", "blocker", "", Some("pending"), None, None, None)
            .unwrap();
        store
            .task_create(
                "p",
                "old",
                "old description",
                Some("completed"),
                Some("low"),
                Some("old-owner".into()),
                None,
            )
            .unwrap();
        store
            .task_update(
                "p",
                2,
                None,
                None,
                Some("agent result"),
                None,
                None,
                None,
                None,
            )
            .unwrap();
        store.accept_completion("p", 2, true, None).unwrap();

        let r = post_json(
            "/api/tasks/2/edit",
            "project=p",
            serde_json::json!({
                "subject": "new subject",
                "description": "line 1\nline 2",
                "priority": "critical",
                "owner": "  new-owner  ",
                "blocked_by": [1, 1]
            }),
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(status, 200, "{v}");
        assert_eq!(v["subject"], "new subject");
        assert_eq!(v["description"], "line 1\nline 2");
        assert_eq!(v["priority"], "critical");
        assert_eq!(v["owner"], "new-owner");
        assert_eq!(v["blocked_by"], serde_json::json!([1]));
        assert_eq!(v["status"], "completed");
        assert_eq!(v["human_accepted"], true);
        assert_eq!(v["result"], "agent result");
        assert_eq!(store.task_get("p", 2).unwrap().task.subject, "new subject");
    }

    #[test]
    fn write_edit_partial_clear_and_claim_preservation() {
        let (dir, store) = write_store();
        store
            .task_create("p", "claimed", "keep", Some("pending"), None, None, None)
            .unwrap();
        let claimed = store.task_claim("p", 1, "dev-a", false, None).unwrap();

        let r = post_json(
            "/api/tasks/1/edit",
            "project=p",
            serde_json::json!({"owner": "human"}),
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(status, 200, "{v}");
        assert_eq!(v["subject"], "claimed");
        assert_eq!(v["description"], "keep");
        assert_eq!(v["status"], "in_progress");
        assert_eq!(v["claimed_by"], "dev-a");
        assert_eq!(v["claimed_at"], serde_json::json!(claimed.task.claimed_at));
        assert_eq!(
            v["lease_until"],
            serde_json::json!(claimed.task.lease_until)
        );

        let r = post_json(
            "/api/tasks/1/edit",
            "project=p",
            serde_json::json!({"owner": null, "blocked_by": []}),
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(status, 200, "{v}");
        assert_eq!(v["owner"], serde_json::Value::Null);
        assert_eq!(v["claimed_by"], "dev-a");

        let path = dir.path().join("p/tasks.json");
        let before = std::fs::read(&path).unwrap();
        let r = post_json("/api/tasks/1/edit", "project=p", serde_json::json!({}));
        let (status, _, _) = resp_parts(&route(&r, &store));
        assert_eq!(status, 200);
        assert_eq!(
            std::fs::read(&path).unwrap(),
            before,
            "empty edit must be a no-op"
        );
    }

    #[test]
    fn write_edit_rejects_unknown_and_invalid_fields_without_mutation() {
        let (dir, store) = write_store();
        store
            .task_create("p", "one", "", None, None, None, None)
            .unwrap();
        store
            .task_create("p", "two", "", None, None, None, None)
            .unwrap();
        store
            .task_create("p", "deleted", "", None, None, None, None)
            .unwrap();
        store
            .task_update("p", 3, None, None, None, Some("deleted"), None, None, None)
            .unwrap();
        let path = dir.path().join("p/tasks.json");
        let before = std::fs::read(&path).unwrap();

        for key in [
            "id",
            "project",
            "status",
            "result",
            "human_accepted",
            "claimed_by",
            "claimed_at",
            "lease_until",
            "blocks",
        ] {
            let mut body = serde_json::json!({"subject": "changed"});
            body[key] = serde_json::json!("forbidden");
            let r = post_json("/api/tasks/1/edit", "project=p", body);
            let (status, _, v) = resp_parts(&route(&r, &store));
            assert_eq!(status, 400, "key {key}: {v}");
            assert!(
                v["error"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("unknown field `{key}`")),
                "{v}"
            );
            assert_eq!(
                std::fs::read(&path).unwrap(),
                before,
                "key {key} mutated file"
            );
        }

        let cases = [
            (
                serde_json::json!({"subject": "  "}),
                "task subject must not be empty",
            ),
            (
                serde_json::json!({"priority": "urgent"}),
                "invalid priority: 'urgent' (allowed: low, medium, high, critical)",
            ),
            (
                serde_json::json!({"blocked_by": [1]}),
                "task #1 cannot block itself",
            ),
            (
                serde_json::json!({"blocked_by": [99]}),
                "invalid blocked_by: task #99 not found in project 'p'",
            ),
            (
                serde_json::json!({"blocked_by": [3]}),
                "invalid blocked_by: task #3 is deleted",
            ),
        ];
        for (body, expected) in cases {
            let r = post_json("/api/tasks/1/edit", "project=p", body);
            let (status, _, v) = resp_parts(&route(&r, &store));
            assert_eq!((status, v["error"].as_str()), (400, Some(expected)), "{v}");
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }

        let r = post_json(
            "/api/tasks/1/edit",
            "project=p",
            serde_json::json!({"blocked_by": ["2"]}),
        );
        assert_eq!(resp_parts(&route(&r, &store)).0, 400);
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn write_edit_uses_security_and_route_validation() {
        let (dir, store) = write_store();
        store
            .task_create("p", "one", "", None, None, None, None)
            .unwrap();
        let path = dir.path().join("p/tasks.json");
        let before = std::fs::read(&path).unwrap();
        let body = serde_json::to_vec(&serde_json::json!({"subject": "changed"})).unwrap();
        let cases = [
            (
                vec![("host", "127.0.0.1:7878")],
                415,
                ERR_MEDIA_TYPE.to_string(),
            ),
            (
                vec![
                    ("content-type", "application/json"),
                    ("host", "127.0.0.1:7878"),
                    ("origin", "http://evil.example"),
                ],
                403,
                err_origin(TEST_PORT),
            ),
            (
                vec![
                    ("content-type", "application/json"),
                    ("host", "evil.example:7878"),
                ],
                403,
                err_host(TEST_PORT),
            ),
        ];
        for (headers, expected_status, expected_error) in cases {
            let r = write_req("/api/tasks/1/edit", "project=p", &headers, &body);
            let (status, _, v) = resp_parts(&route(&r, &store));
            assert_eq!(status, expected_status);
            assert_eq!(v["error"], expected_error);
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
        let r = post_json("/api/tasks/1/edit", "", serde_json::json!({"subject": "x"}));
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(
            (status, v["error"].as_str()),
            (400, Some("missing query parameter: project"))
        );
        let r = post_json(
            "/api/tasks/nope/edit",
            "project=p",
            serde_json::json!({"subject": "x"}),
        );
        let (status, _, v) = resp_parts(&route(&r, &store));
        assert_eq!(
            (status, v["error"].as_str()),
            (400, Some("invalid task id: 'nope'"))
        );
        let r = post_json(
            "/api/tasks/99/edit",
            "project=p",
            serde_json::json!({"subject": "x"}),
        );
        assert_eq!(resp_parts(&route(&r, &store)).0, 404);
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn index_html_has_drawer_edit_contract() {
        for id in [
            "drawer-edit",
            "edit-form",
            "edit-subject",
            "edit-description",
            "edit-priority",
            "edit-owner",
            "edit-blocked-by",
            "edit-submit",
            "edit-cancel",
            "edit-error",
        ] {
            assert!(INDEX_HTML.contains(id), "missing {id}");
        }
        assert!(INDEX_HTML.contains("'/edit?project='"));
        assert!(INDEX_HTML.contains("owner: owner.value.trim() || null"));
        assert!(
            INDEX_HTML.contains("blocked_by_ids = parseBlockedByInput(blocked_by_input.value)")
        );
        assert!(INDEX_HTML.contains("blocked_by: blocked_by_ids"));
        assert!(INDEX_HTML.contains("editingTaskId === id"));
        assert!(INDEX_HTML.contains("function invalidateEditSession()"));
        assert!(INDEX_HTML.contains("const activeEdit = editSessionGeneration === session"));
        assert!(INDEX_HTML.contains("syncTasks(state.tasks.map((task) => task.id === t.id ? updated : task), true, !activeEdit)"));
        assert!(INDEX_HTML.contains("renderDrawer(updated);"));
        assert!(!INDEX_HTML.contains("method: 'DELETE'"));
    }

    #[test]
    fn drawer_filters_absent_optional_sections() {
        assert!(INDEX_HTML.contains("function replaceDrawerChildren(...children)"));
        assert!(INDEX_HTML.contains(
            "children.flat(Infinity).filter((c) => c !== null && c !== undefined && c !== false)"
        ));
        assert_eq!(
            INDEX_HTML.matches("el.drawerBody.replaceChildren(").count(),
            1
        );
    }

    #[test]
    fn index_html_has_human_actions_and_keyboard_contract() {
        // The agent queue and a manual assignment must be distinguishable.
        assert!(
            INDEX_HTML.contains("card-action"),
            "card action button missing"
        );
        assert!(
            INDEX_HTML.contains("Назначить человеку") && INDEX_HTML.contains("В очередь"),
            "transfer label missing"
        );
        assert!(
            INDEX_HTML.contains("/transfer?project="),
            "transfer POST missing"
        );
        assert!(INDEX_HTML.contains(
            ".card-action { display: block; margin-top: 8px; text-align: left; \
             font: 400 12px/1.4 var(--font); color: var(--text-2); }"
        ));
        assert!(
            INDEX_HTML
                .contains(".card-action:hover { color: var(--text); text-decoration: underline; }")
        );
        assert!(INDEX_HTML.contains(
            ".card-action:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }"
        ));
        assert!(
            INDEX_HTML.contains(".transfer { margin-top: 24px; padding-top: 20px; border-top: 1px solid var(--border); }"),
            "transfer block spacing (§8.3) missing"
        );
        // §8.4 чекбокс «Подтверждено человеком» (только completed) + бейдж на карточке
        assert!(INDEX_HTML.contains("accept-label"), "accept label missing");
        assert!(
            INDEX_HTML.contains("Подтверждено человеком"),
            "accept checkbox text missing"
        );
        assert!(
            INDEX_HTML.contains("/accept?project="),
            "accept POST missing"
        );
        assert!(INDEX_HTML.contains(
            ".accept-label { display: flex; align-items: center; gap: 8px; min-height: 32px; cursor: pointer; }"
        ));
        assert!(INDEX_HTML.contains(
            ".accept-box { display: inline-flex; width: 18px; height: 18px; \
             flex-shrink: 0; align-items: center; justify-content: center; \
             border-radius: var(--radius-chip); border: 1.5px solid var(--border); \
             background: var(--surface); transition: border-color 120ms ease, \
             background-color 120ms ease; }"
        ));
        assert!(INDEX_HTML.contains(
            ".accept-flag:checked + .accept-box { border-color: var(--accent); \
             background: var(--accent); }"
        ));
        assert!(INDEX_HTML.contains(
            ".accept-flag:focus-visible + .accept-box { outline: 2px solid var(--accent); \
             outline-offset: 2px; }"
        ));
        assert!(
            INDEX_HTML
                .contains(".accept-flag:disabled + .accept-box { opacity: .55; cursor: default; }")
        );
        assert!(
            INDEX_HTML.contains("card-accepted"),
            "accepted badge class missing"
        );
        assert!(
            INDEX_HTML.contains("подтверждено человеком"),
            "accepted badge text missing"
        );
        assert!(INDEX_HTML.contains(
            ".card-accepted { display: inline-block; margin-top: 8px; margin-right: 4px; padding: 1px 6px 2px; border-radius: 4px; \
             border: 1px solid var(--border); background: transparent; \
             font-family: var(--mono); font-variant-numeric: tabular-nums; \
             font-size: 12px; color: var(--text-2); }"
        ));
        assert!(
            INDEX_HTML.contains("t.human_accepted !== true"),
            "badge must render only when human_accepted is exactly true"
        );
        // §4.1/§8.5 клавиатурный контракт v0.4: карточка — не кнопка, цель — subject-кнопка
        assert!(
            !INDEX_HTML.contains("role: 'button'"),
            "card must not be role=button anymore"
        );
        assert!(
            !INDEX_HTML.contains("role=\"button\""),
            "card must not be role=button anymore"
        );
        assert!(
            !INDEX_HTML.contains("tabindex: '0'"),
            "card container must not be focusable"
        );
        assert!(
            INDEX_HTML.contains("h('button', { type: 'button', class: 'card-subject'"),
            "subject must be a real button"
        );
        assert!(
            INDEX_HTML.contains("subject.setAttribute('aria-label'"),
            "card aria-label must move to the subject button"
        );
        assert!(INDEX_HTML.contains(
            ".card:focus-within { outline: 2px solid var(--accent); outline-offset: 2px; }"
        ));
        assert!(
            INDEX_HTML
                .contains(".card-subject:focus, .card-subject:focus-visible { outline: none; }")
        );
        assert!(
            INDEX_HTML.contains("querySelector('.card-subject')"),
            "focus origin/return must target the subject button"
        );
    }

    #[test]
    fn index_html_has_design_polish_contract() {
        assert!(INDEX_HTML.contains("--text-3: #65707A;"));
        assert!(INDEX_HTML.contains("width: min(520px, 100%);"));
        for id in ["stage-nav", "stage-select", "show-empty", "done-progress"] {
            assert!(
                INDEX_HTML.contains(&format!("id=\"{id}\"")),
                "missing #{id}"
            );
        }
        assert!(INDEX_HTML.contains("grid-template-columns: auto minmax(0, 1fr) auto;"));
        assert!(INDEX_HTML.contains("class: 'card-claim'"));
        assert!(INDEX_HTML.contains("text: 'взято агентом'"));
        assert!(INDEX_HTML.contains("text: 'Взял в работу ' + t.claimed_by"));
        assert!(INDEX_HTML.contains("class=\"drawer-time project-meta\""));
        assert!(INDEX_HTML.contains(".drawer-time.project-meta"));
        assert!(INDEX_HTML.contains(".card:focus-within"));
        assert!(INDEX_HTML.contains("@media (prefers-reduced-motion: reduce)"));
    }

    #[tokio::test]
    async fn oversized_request_body_is_rejected_with_413_before_reading() {
        let head = format!(
            "POST /api/tasks HTTP/1.1\r\nHost: 127.0.0.1:7878\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY_BYTES + 1
        );
        let (mut client, server) = tokio::io::duplex(4096);
        tokio::io::AsyncWriteExt::write_all(&mut client, head.as_bytes())
            .await
            .unwrap();
        drop(client); // EOF: only the head arrives, the body must never be read.
        let mut reader = BufReader::new(server);
        let mut writer = Vec::new();
        assert!(
            read_request(&mut reader, &mut writer, TEST_PORT)
                .await
                .is_err()
        );
        let (status, _, body) = resp_parts(&writer);
        assert_eq!(status, 413);
        assert!(body["error"].as_str().unwrap().contains("8 МиБ"));
    }

    #[test]
    fn comment_and_task_text_fields_are_bounded() {
        let (_dir, store) = write_store();
        store
            .task_create("p", "T", "", None, None, None, None)
            .unwrap();
        let long_comment = "x".repeat(crate::store::MAX_COMMENT_BYTES + 1);
        let err = store
            .comment_add("p", 1, "a", "developer", &long_comment)
            .unwrap_err();
        assert!(err.to_string().contains("comment text"), "{err}");
        // A comment exactly at the limit is still accepted.
        let at_limit = "x".repeat(crate::store::MAX_COMMENT_BYTES);
        store
            .comment_add("p", 1, "a", "developer", &at_limit)
            .unwrap();
        let long_text = "x".repeat(crate::store::MAX_TASK_TEXT_BYTES + 1);
        assert!(
            store
                .task_create("p", "Big", &long_text, None, None, None, None)
                .is_err()
        );
        assert!(
            store
                .task_update("p", 1, None, Some(&long_text), None, None, None, None, None)
                .is_err()
        );
        assert!(
            store
                .task_update("p", 1, None, None, Some(&long_text), None, None, None, None)
                .is_err()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_ui_writes_and_lock_contention_do_not_starve_workers() {
        let (_dir, store) = write_store();
        store
            .task_create("p", "T", "", None, None, None, None)
            .unwrap();
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server_store = store.clone();
        let server = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let store = server_store.clone();
                tokio::spawn(async move {
                    let _ = handle_conn(stream, store, port, None).await;
                });
            }
        });
        // #96: route() now runs on the blocking pool, so concurrent UI writes
        // contending on the project lock must not saturate the two tokio workers
        // nor surface a Busy error.
        let mut clients = Vec::new();
        for i in 0..12 {
            let store = store.clone();
            clients.push(tokio::spawn(async move {
                let _ = store.comment_add("p", 1, "b", "developer", &format!("w{i}"));
                let body = serde_json::json!({"author":"a","role":"developer","text":format!("c{i}")});
                let payload = serde_json::to_string(&body).unwrap();
                let raw = format!(
                    "POST /api/tasks/1/comments?project=p HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                    .await
                    .unwrap();
                tokio::io::AsyncWriteExt::write_all(&mut stream, raw.as_bytes())
                    .await
                    .unwrap();
                let mut resp = Vec::new();
                tokio::io::AsyncReadExt::read_to_end(&mut stream, &mut resp)
                    .await
                    .unwrap();
                resp
            }));
        }
        for client in clients {
            let resp = tokio::time::timeout(std::time::Duration::from_secs(20), client)
                .await
                .expect("UI request timed out (worker starvation?)")
                .unwrap();
            let (status, _, body) = resp_parts(&resp);
            assert!((200..300).contains(&status), "response: {body}");
            assert!(body.get("error").is_none(), "Busy/error response: {body}");
        }
        server.abort();
    }
}
