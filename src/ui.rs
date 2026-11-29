//! `taskcraft-cli ui`: read-only kanban board over the per-project file store.
//!
//! Binds 127.0.0.1 only, serves one embedded HTML page (no external assets)
//! and two JSON endpoints per docs/storage-and-tools-spec.md §4:
//!   GET /api/projects              -> [{"name","created_at","task_count"}]
//!   GET /api/tasks?project=<name>  -> {"project","tasks":[Task]} (deleted hidden)
//!   404/500 -> {"error": "<text>"}; anything but GET -> 405.

use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use crate::store::{Store, StoreError};

pub const DEFAULT_PORT: u16 = 7878;
const INDEX_HTML: &str = include_str!("ui/index.html");
const MAX_HEAD_BYTES: usize = 16 * 1024;

#[derive(Serialize)]
struct ProjectWithCount {
    name: String,
    created_at: String,
    task_count: usize,
}

/// Run the board server until Ctrl+C. Prints the URL on start.
pub async fn serve(store: Store, port: u16) -> anyhow::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    println!("taskcraft ui: http://127.0.0.1:{port}/");
    println!("read-only; Ctrl+C to stop");
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                eprintln!("taskcraft ui: stopped");
                return Ok(());
            }
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                let store = store.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle_conn(stream, store).await {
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
}

async fn read_request<R: tokio::io::AsyncRead + Unpin>(reader: &mut R) -> anyhow::Result<Request> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        let n = reader.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > MAX_HEAD_BYTES {
            break;
        }
    }
    let head = String::from_utf8_lossy(&buf);
    let line = head.lines().next().unwrap_or_default();
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_ascii_uppercase();
    let target = parts.next().unwrap_or("");
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.to_string(), String::new()),
    };
    Ok(Request {
        method,
        path,
        query,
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
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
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

fn html_response(body: &[u8]) -> Vec<u8> {
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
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

fn error_status(e: &StoreError) -> u16 {
    match e {
        StoreError::ProjectNotFound(_) | StoreError::InvalidProjectName(_) => 404,
        _ => 500,
    }
}

fn projects_payload(store: &Store) -> Result<Vec<u8>, StoreError> {
    let projects: Vec<ProjectWithCount> = store
        .project_list()?
        .into_iter()
        .map(|p| {
            // The selector must keep working when one project's tasks.json is broken.
            let task_count = store
                .task_list(&p.name, None, None, None)
                .map(|v| v.len())
                .unwrap_or(0);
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

fn route(req: &Request, store: &Store) -> Vec<u8> {
    if req.method != "GET" {
        return json_response(405, &error_body("method not allowed: only GET is supported"));
    }
    match req.path.as_str() {
        "/" | "/index.html" => html_response(INDEX_HTML.as_bytes()),
        "/favicon.ico" => no_content_response(),
        "/api/projects" => match projects_payload(store) {
            Ok(body) => json_response(200, &body),
            Err(e) => json_response(error_status(&e), &error_body(&e.to_string())),
        },
        "/api/tasks" => match query_param(&req.query, "project") {
            None => json_response(400, &error_body("missing query parameter: project")),
            Some(project) => match tasks_payload(store, &project) {
                Ok(body) => json_response(200, &body),
                Err((status, msg)) => json_response(status, &error_body(&msg)),
            },
        },
        _ => json_response(404, &error_body("not found")),
    }
}

async fn handle_conn(stream: TcpStream, store: Store) -> anyhow::Result<()> {
    let mut writer = stream;
    let mut reader = BufReader::new(&mut writer);
    let req = read_request(&mut reader).await?;
    let response = route(&req, &store);
    writer.write_all(&response).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn req(method: &str, path: &str, query: &str) -> Request {
        Request {
            method: method.into(),
            path: path.into(),
            query: query.into(),
        }
    }

    #[test]
    fn index_html_has_no_external_urls() {
        assert!(!INDEX_HTML.contains("http://"));
        assert!(!INDEX_HTML.contains("https://"));
        assert!(!INDEX_HTML.contains("//cdn."));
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
        for f in ["blocked_by", "created_at", "updated_at", "subject", "owner", "blocks", "priority"] {
            assert!(INDEX_HTML.contains(f), "missing field {f}");
        }
        for camel in ["blockedBy", "createdAt", "updatedAt", "taskCount"] {
            assert!(!INDEX_HTML.contains(camel), "camelCase field leaked: {camel}");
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
        assert_eq!(query_param("project=%D0%BF", "project").as_deref(), Some("п"));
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
        let s = String::from_utf8(html_response(b"<p>x</p>")).unwrap();
        assert!(s.contains("Content-Type: text/html; charset=utf-8"));
    }

    #[test]
    fn route_errors() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        let s = String::from_utf8(route(&req("POST", "/api/tasks", ""), &store)).unwrap();
        assert!(s.starts_with("HTTP/1.1 405"));
        let s = String::from_utf8(route(&req("DELETE", "/", ""), &store)).unwrap();
        assert!(s.starts_with("HTTP/1.1 405"));
        let s = String::from_utf8(route(&req("GET", "/nope", ""), &store)).unwrap();
        assert!(s.starts_with("HTTP/1.1 404"));
        let s = String::from_utf8(route(&req("GET", "/api/tasks", ""), &store)).unwrap();
        assert!(s.starts_with("HTTP/1.1 400"));
        assert!(s.contains("missing query parameter: project"));
        let s = String::from_utf8(route(&req("GET", "/api/tasks", "project=ghost"), &store)).unwrap();
        assert!(s.starts_with("HTTP/1.1 404"));
        assert!(s.contains("project not found: 'ghost'"));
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
        assert_eq!((status, msg.as_str()), (404, "project not found: 'ghost'"));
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
        store.task_create("a", "one", "", None, None, None, None).unwrap();
        store.task_create("a", "two", "", None, None, None, None).unwrap();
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
}
