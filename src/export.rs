//! Markdown checklist export (§8, as-built §8.2, task #57).
//!
//! The output is exactly what `crate::import::parse_checklist` reads back, so
//! `task export --markdown` → `task import` keeps subject / status / work_type / priority / owner /
//! description (ids are reassigned by the import; the `"id"` key in the metadata comment is
//! informational and ignored on import).

use crate::store::{Status, TaskView};

/// Heading + one-line comment: both `#` headings and HTML comments are ignored by the
/// importer (§8), so the header never turns into a task.
fn header(project: &str, count: usize) -> String {
    format!(
        "# {project} — task export ({count} task(s))\n\n\
         <!-- taskcraft export: import back with `taskcraft-cli task import <project> <file>`; \
         status/work_type/priority/owner of every task follow in the `taskcraft:` comment above it. -->\n\n"
    )
}

/// A task line must stay one line: newlines in a subject become spaces (the import trims
/// the subject anyway).
fn single_line(s: &str) -> String {
    s.replace(['\r', '\n'], " ")
}

/// Render tasks as a Markdown checklist (§8); order is by id, regardless of the input order.
pub fn render_checklist(project: &str, views: &[TaskView]) -> String {
    let mut ordered: Vec<&TaskView> = views.iter().collect();
    ordered.sort_by_key(|v| v.task.id);

    let mut out = header(project, ordered.len());
    for v in ordered {
        let t = &v.task;
        let meta = serde_json::json!({
            "id": t.id,
            "status": t.status.as_str(),
            "work_type": t.work_type.as_str(),
            "priority": t.priority.as_str(),
            "owner": t.owner,
        });
        out.push_str(&format!("<!-- taskcraft: {meta} -->\n"));
        let mark = if t.status == Status::Completed {
            "x"
        } else {
            " "
        };
        out.push_str(&format!("- [{mark}] {}\n", single_line(&t.subject)));
        // The description is the indented block; the 4-space prefix is the common indent
        // the parser strips again, inner indentation and empty lines survive as is.
        if !t.description.is_empty() {
            for line in t.description.split('\n') {
                if line.is_empty() {
                    out.push('\n');
                } else {
                    out.push_str("    ");
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::parse_checklist;
    use crate::store::{Priority, Store, Task};
    use tempfile::TempDir;

    fn view(
        id: u64,
        subject: &str,
        description: &str,
        status: Status,
        priority: Priority,
        owner: Option<&str>,
    ) -> TaskView {
        TaskView {
            jira: None,
            parent: None,
            task: Task {
                id,
                project: "p".into(),
                subject: subject.into(),
                description: description.into(),
                result: String::new(),
                attachments: Vec::new(),
                status,
                work_type: crate::store::WorkType::General,
                priority,
                human_accepted: false,
                owner: owner.map(str::to_string),
                reviewer: None,
                claimed_by: None,
                claimed_at: None,
                workflow: None,
                lease_until: None,
                repeat: None,
                recurring_from: None,
                pr_watch: None,
                blocked_by: vec![],
                created_at: "2026-11-30T00:00:00Z".into(),
                updated_at: "2026-11-30T00:00:00Z".into(),
            },
            blocks: vec![],
            attachments: vec![],
        }
    }

    #[test]
    fn renders_checklist_with_metadata_and_parses_back() {
        let views = [
            view(
                2,
                "Вторая",
                "строка 1\n\n    вложенный отступ",
                Status::Completed,
                Priority::Low,
                None,
            ),
            view(
                1,
                "Первая",
                "",
                Status::Pending,
                Priority::High,
                Some("developer3"),
            ),
        ];
        let text = render_checklist("p", &views);
        assert!(
            text.starts_with("# p — task export (2 task(s))\n"),
            "{text}"
        );
        // order by id, checkbox only for completed, metadata above every task
        let first = text.find("- [ ] Первая").unwrap();
        let second = text.find("- [x] Вторая").unwrap();
        assert!(first < second, "{text}");
        assert!(
            text.contains(
                "<!-- taskcraft: {\"id\":1,\"owner\":\"developer3\",\"priority\":\"high\",\"status\":\"pending\",\"work_type\":\"general\"} -->"
            ),
            "{text}"
        );

        let items = parse_checklist(&text).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].subject, "Первая");
        assert_eq!(items[0].description, "");
        assert_eq!(items[0].meta.status, Some(Status::Pending));
        assert_eq!(items[0].meta.priority, Some(Priority::High));
        assert_eq!(
            items[0].meta.work_type,
            Some(crate::store::WorkType::General)
        );
        assert_eq!(items[0].meta.owner, Some(Some("developer3".into())));
        assert_eq!(items[1].subject, "Вторая");
        assert_eq!(items[1].description, "строка 1\n\n    вложенный отступ");
        assert_eq!(items[1].meta.status, Some(Status::Completed));
        assert_eq!(items[1].meta.owner, Some(None));
    }

    #[test]
    fn empty_project_renders_header_only() {
        let text = render_checklist("empty", &[]);
        assert!(text.contains("(0 task(s))"), "{text}");
        assert!(parse_checklist(&text).unwrap().is_empty(), "{text}");
    }

    /// §8.2 as-built (#57): export → import in a second data dir keeps subject / status /
    /// priority / owner / description; ids may differ.
    #[test]
    fn export_import_roundtrip_keeps_fields() {
        let src_dir = TempDir::new().unwrap();
        let src = Store::new(src_dir.path());
        src.project_create("p").unwrap();
        src.task_create(
            "p",
            "Схема хранения",
            "Первая строка\n  вложенный отступ",
            Some("testing"),
            Some("high"),
            Some("tester2".into()),
            None,
        )
        .unwrap();
        src.task_create("p", "Без owner", "", None, Some("low"), None, None)
            .unwrap();
        src.task_create(
            "p",
            "Готово",
            "desc",
            Some("pending"),
            None,
            Some("dev".into()),
            None,
        )
        .unwrap();
        src.task_update(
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

        let text = render_checklist("p", &src.task_export("p", &[]).unwrap());
        let items = parse_checklist(&text).unwrap();

        let dst_dir = TempDir::new().unwrap();
        let dst = Store::new(dst_dir.path());
        dst.project_create("q").unwrap();
        let report = dst
            .task_import("q", &items, None, None, None, true, false)
            .unwrap();
        assert_eq!(report.created.len(), 3);

        let out = dst.task_list("q", None, None, None).unwrap();
        assert_eq!(out.len(), 3);
        let (a, b, c) = (&out[0].task, &out[1].task, &out[2].task);
        assert_eq!(a.subject, "Схема хранения");
        assert_eq!(a.description, "Первая строка\n  вложенный отступ");
        assert_eq!(a.status, Status::Testing);
        assert_eq!(a.priority, Priority::High);
        assert_eq!(a.owner.as_deref(), Some("tester2"));
        assert_eq!(b.subject, "Без owner");
        assert_eq!(b.description, "");
        assert_eq!(b.status, Status::Pending);
        assert_eq!(b.priority, Priority::Low);
        assert_eq!(b.owner, None);
        assert_eq!(c.subject, "Готово");
        assert_eq!(c.status, Status::Completed);
        assert_eq!(c.owner.as_deref(), Some("dev"));
    }

    /// `--status` filter on export (§8: several statuses allowed).
    #[test]
    fn export_filters_by_status() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        store.project_create("p").unwrap();
        store
            .task_create("p", "a", "", Some("pending"), None, None, None)
            .unwrap();
        store
            .task_create("p", "b", "", Some("testing"), None, None, None)
            .unwrap();
        store
            .task_create("p", "c", "", Some("completed"), None, None, None)
            .unwrap();
        let want = ["pending".to_string(), "testing".to_string()];
        let views = store.task_export("p", &want).unwrap();
        let subjects: Vec<&str> = views.iter().map(|v| v.task.subject.as_str()).collect();
        assert_eq!(subjects, ["a", "b"]);
        // no filter = every non-deleted task
        assert_eq!(store.task_export("p", &[]).unwrap().len(), 3);
        // a bad status is a user error, same message as everywhere else
        let err = store.task_export("p", &["nope".to_string()]).unwrap_err();
        assert_eq!(
            err.to_string(),
            "invalid status: 'nope' (allowed: backlog, refinement, pending, in_progress, review, testing, blocked, completed, deleted)"
        );
    }
}
