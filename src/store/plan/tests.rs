use super::*;
use tempfile::TempDir;

const P: &str = "shop";
const VALID: &str = "- Cart\n  Expected: 90\n- Receipt\n  After: 1\n  Ожидается: 95";

fn setup() -> (TempDir, Store) {
    let dir = TempDir::new().unwrap();
    let store = Store::new(dir.path());
    store.project_create(P).unwrap();
    store
        .task_create(
            P,
            "Review",
            "Original",
            Some("completed"),
            Some("high"),
            None,
            None,
        )
        .unwrap();
    (dir, store)
}

fn request(text: &str, verify: bool, token: Option<&str>) -> PlanInput {
    PlanInput {
        text: text.into(),
        verify,
        apply: token.map(str::to_owned),
    }
}

fn saved(dir: &TempDir) -> Vec<u8> {
    fs::read(dir.path().join(P).join("tasks.json")).unwrap()
}

#[test]
fn preview_is_read_only_and_checked_items_keep_their_ordinal() {
    let (dir, store) = setup();
    let original = saved(&dir);
    let list = "\u{feff}# Этап 1\r\n- [x] Обсудить\r\n- [ ] Цена\r\n    При скидке 10%\r\n    Ожидается: 90\r\n\
                - Доставка\r\n  Expected: 5\r\n- Итог\r\n  После: 3, 2, 2\r\n  Ожидается: 95";
    let p = store.task_plan(P, 1, request(list, true, None)).unwrap();
    assert_eq!(saved(&dir), original);
    assert_eq!(p.skipped_lines, vec![2]);
    assert_eq!(p.rows.len(), 3);
    assert_eq!(p.rows[0].number, 2);
    assert_eq!(p.rows[0].description, "При скидке 10%");
    assert_eq!(p.rows[2].id, 4);
    assert_eq!(p.rows[2].blocked_by, vec![2, 3]);
    let input = || request(list, true, p.token.as_deref());
    let receipt = store.task_plan(P, 1, input()).unwrap();
    assert!(receipt.applied && receipt.token.is_none());
    let after = saved(&dir);
    assert!(store.task_plan(P, 1, input()).is_err());
    assert_eq!(saved(&dir), after);
    let data: TasksFile = serde_json::from_slice(&after).unwrap();
    assert_eq!(data.next_id, 5);
    assert_eq!(data.tasks[0].status, Status::Completed);
    for task in &data.tasks[1..] {
        assert_eq!(data.work.parents.get(&task.id), Some(&1));
        assert_eq!(task.priority, data.tasks[0].priority);
        assert_eq!(task.work_type, WorkType::Development);
        assert_eq!(task.status, Status::Pending);
        assert!(task.owner.is_none() && !task.human_accepted && task.claimed_by.is_none());
        let flow = task.workflow.as_ref().unwrap();
        assert_eq!(flow.expected, ["90", "5", "95"][task.id as usize - 2]);
        assert!(flow.attempts.is_empty() && flow.candidate.is_none());
    }
}

#[test]
fn drafts_preserve_prose_and_do_not_activate_verification_or_hidden_metadata() {
    let (dir, store) = setup();
    let list =
        "- Review\n  Expected: condition\n    more detail\n\n  Last line\n- Note\n  После: 1";
    let p = store.task_plan(P, 1, request(list, false, None)).unwrap();
    let mut input = request(list, false, p.token.as_deref());
    input.verify = true;
    assert!(store.task_plan(P, 1, input).is_err());
    store
        .task_plan(P, 1, request(list, false, p.token.as_deref()))
        .unwrap();
    let data: TasksFile = serde_json::from_slice(&saved(&dir)).unwrap();
    let first = &data.tasks[1];
    assert_eq!(
        first.description,
        "Expected: condition\n  more detail\n\nLast line"
    );
    assert_eq!(first.status, Status::Backlog);
    assert!(first.workflow.is_none());
    assert_eq!(data.tasks[2].blocked_by, vec![2]);
    // The title check is scoped to live, direct siblings, not the whole project.
    assert!(
        store
            .task_plan(P, 2, request("- Note", false, None))
            .is_ok()
    );
    let err = store
        .task_plan(P, 1, request("- noTE", false, None))
        .unwrap_err();
    assert!(err.to_string().contains("#3"));
}

#[test]
fn list_markers_preserve_item_numbers_and_nested_markdown() {
    let (steps, skipped) = parse(
        "1. [x] Done\n2) Product\n    * Keep this note\n* [X] Also done\n- Checkout\n  After: 2",
        false,
    )
    .unwrap();
    assert_eq!(skipped, [1, 4]);
    assert_eq!(steps[0].number, 2);
    assert_eq!(steps[0].description, "* Keep this note");
    assert_eq!(steps[1].number, 4);
    assert_eq!(steps[1].after, [2]);
    assert!(parse("1. A\n3. B", false).is_err());
    assert!(parse("1. A\n1. B", false).is_err());
    let (steps, _) = parse(
        "- Test\n  * Old example\n    Expected: 0\n    After: restart\n  Expected: 1",
        true,
    )
    .unwrap();
    assert_eq!(steps[0].expected.as_deref(), Some("1"));
    assert!(steps[0].after.is_empty());
    assert_eq!(
        steps[0].description,
        "* Old example\n  Expected: 0\n  After: restart"
    );
}

#[test]
fn malformed_plans_never_consume_ids_or_save_a_prefix() {
    let (dir, store) = setup();
    let original = saved(&dir);
    for list in [
        "",
        "# Only a heading",
        "- [X] Done",
        "body",
        "- Good\n- [ ]",
        "---",
        "- A\n  After: 0",
        "- A\n  После: 1",
        "- A\n  After: 2\n- B",
        "- A\n- B\n  After: 1, ",
        "- [X] Done\n- B\n  After: 1",
        "- One\n- Two\n  После: 1\n  After: 1",
        "- А   Б\n- а б",
        "<!-- taskcraft: {\"status\":\"pending\"} -->\n- Test",
    ] {
        assert!(
            store.task_plan(P, 1, request(list, false, None)).is_err(),
            "{list}"
        );
    }
    for list in [
        "- A\n  Expected: ok\n- B",
        "- A\n  Ожидается:   ",
        "- A\n  Expected: 0\n  Expected: 1",
    ] {
        assert!(store.task_plan(P, 1, request(list, true, None)).is_err());
    }
    assert!(
        store
            .task_plan(
                P,
                1,
                request(
                    &format!("- {}", "ю".repeat(MAX_TEXT_BYTES / 2)),
                    false,
                    None
                )
            )
            .is_err()
    );
    let mut many = (1..=MAX_STEPS)
        .map(|i| format!("- Test {i}\n"))
        .collect::<String>();
    assert_eq!(
        store
            .task_plan(P, 1, request(&many, false, None))
            .unwrap()
            .rows
            .len(),
        MAX_STEPS
    );
    many.push_str("- Extra");
    assert!(store.task_plan(P, 1, request(&many, false, None)).is_err());
    assert_eq!(saved(&dir), original);
}

#[test]
fn confirmation_binds_input_mode_project_parent_and_proposed_ids() {
    let (dir, store) = setup();
    let add = |project| {
        store
            .task_create(project, "Other", "", Some("backlog"), None, None, None)
            .unwrap()
    };
    store.project_create("elsewhere").unwrap();
    add("elsewhere");
    add(P);
    let plan = store.task_plan(P, 1, request(VALID, true, None)).unwrap();
    let token = plan.token.as_deref();
    let original = saved(&dir);
    for (project, parent, text, verify) in [
        (P, 1, VALID, false),
        (P, 1, "- Other\n  Expected: 90", true),
        (P, 2, VALID, true),
        ("elsewhere", 1, VALID, true),
        (P, 999, VALID, true),
    ] {
        assert!(
            store
                .task_plan(project, parent, request(text, verify, token))
                .is_err()
        );
    }
    assert_eq!(saved(&dir), original);
    add(P);
    let modified = saved(&dir);
    assert!(store.task_plan(P, 1, request(VALID, true, token)).is_err());
    assert_eq!(saved(&dir), modified);
}
