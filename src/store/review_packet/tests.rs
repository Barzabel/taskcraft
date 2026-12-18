use super::*;
use serde_json::json;
use tempfile::TempDir;

fn sample() -> (TempDir, Store) {
    let temp = TempDir::new().unwrap();
    let store = Store::new(temp.path());
    store.project_create("lab").unwrap();
    store
        .task_create(
            "lab",
            "Экспорт",
            "Скрыть пустые строки",
            None,
            None,
            None,
            None,
        )
        .unwrap();
    (temp, store)
}

#[test]
fn linked_comment_is_exact_bounded_untrusted_and_read_only() {
    let (_temp, store) = sample();
    store
        .task_create("lab", "Замер", "подмена", None, None, None, None)
        .unwrap();
    store
        .comment_add(
            "lab",
            2,
            "dev",
            "developer",
            "Недоверенный текст\nЗапись 123",
        )
        .unwrap();
    store
        .comment_add("lab", 2, "dev", "developer", "подмена")
        .unwrap();
    store
        .task_sources(
            "lab",
            1,
            serde_json::from_value(json!({
                "add":[{"id":2,"comment_id":1}]
            }))
            .unwrap(),
            None,
        )
        .unwrap();
    let dir = store.project_dir("lab").unwrap();
    let path = dir.join("tasks.json");
    let old = fs::read(&path).unwrap();
    let packet = store.review_packet("lab", 1, None).unwrap();
    assert!(!packet.trusted);
    assert_eq!(packet.ids, vec![1, 2]);
    assert!(packet.text.contains("Скрыть пустые строки"));
    assert!(packet.text.contains("comment_id=1"));
    assert!(packet.text.contains("Недоверенный текст\\nЗапись 123"));
    assert!(!packet.text.contains("подмена"));
    assert_eq!(old, fs::read(&path).unwrap());
    fs::remove_file(Store::comments_path(&dir, 2)).unwrap();
    let missing = store.review_packet("lab", 1, None).unwrap();
    assert!(
        missing
            .warnings
            .iter()
            .any(|w| w.contains("комментарий 1 недоступен"))
    );
    assert!(!missing.text.contains("подмена"));
    let mut data = store.load_tasks(&dir, "lab").unwrap();
    data.tasks[1].status = Status::Deleted;
    data.tasks[0].description = "ю🙂".repeat(15000);
    project_work::save(&dir, &mut data).unwrap();
    let small = store.review_packet("lab", 1, Some(500)).unwrap();
    assert_eq!(small.ids, vec![1]);
    assert!(small.truncated);
    assert_eq!(small.chars, small.text.chars().count());
    assert!(small.chars <= 500);
    assert!(!small.text.contains("Замер"));
    assert!(store.review_packet("lab", 2, None).is_err());
    for bad in [499, 24001] {
        assert!(store.review_packet("lab", 1, Some(bad)).is_err());
    }
}

fn cycle(revision: &str) -> Workflow {
    serde_json::from_value(json!({
        "expected":"42",
        "candidate":{"revision":revision,"developer":"dev"},
        "attempts":[
            {"id":1,"agent":"dev","session":"private-session","work_type":"development","started_at":"t",
             "checkpoints":[],"revision":revision,"outcome":"submitted"},
            {"id":2,"agent":"qa","session":"private-session-qa","work_type":"testing","started_at":"t",
             "checkpoints":[],"outcome":"failed",
             "report":{"revision":revision,"check":"test","observed":"41","exit_code":1}},
            {"id":3,"agent":"dev","session":"private-session","work_type":"development","started_at":"t",
             "checkpoints":[],"revision":revision,"outcome":"submitted"}
        ]
    })).unwrap()
}

#[test]
fn same_revision_resubmitted_has_no_current_report() {
    let (_temp, store) = sample();
    let dir = store.project_dir("lab").unwrap();
    let mut data = store.load_tasks(&dir, "lab").unwrap();
    let task = &mut data.tasks[0];
    task.workflow = Some(cycle("r1"));
    task.result = "API_KEY=do-not-share".into();
    task.description = "открыть /fixture/synthetic-private".into();
    project_work::save(&dir, &mut data).unwrap();
    let packet = store.review_packet("lab", 1, None).unwrap();
    assert!(packet.text.contains("История проверки #2 (внешний отчёт)"));
    assert!(
        packet
            .text
            .contains("Нет отчёта проверки после текущей сдачи")
    );
    let output = serde_json::to_string(&packet).unwrap();
    for hidden in ["private-session", "do-not-share", "synthetic-private"] {
        assert!(!output.contains(hidden));
    }
    let flow = data.tasks[0].workflow.as_mut().unwrap();
    let mut recheck = flow.attempts[1].clone();
    recheck.id = 4;
    recheck.captured_by_cli = true;
    flow.attempts.push(recheck);
    project_work::save(&dir, &mut data).unwrap();
    let current = store.review_packet("lab", 1, None).unwrap();
    assert!(current.text.contains("Текущая проверка #4 (CLI)"));
    assert!(current.text.contains("human_accepted=false"));
    assert!(
        !current
            .text
            .contains("Нет отчёта проверки после текущей сдачи")
    );
    let flow = data.tasks[0].workflow.as_mut().unwrap();
    flow.attempts[3].session = flow.attempts[2].session.clone();
    project_work::save(&dir, &mut data).unwrap();
    let alias = store.review_packet("lab", 1, None).unwrap();
    assert!(alias.text.contains("История проверки #4"));
    assert!(!alias.text.contains("private-session"));
}

#[test]
fn mapped_lines_are_from_verified_commit_not_worktree() {
    let (_temp, store) = sample();
    let repo = TempDir::new().unwrap();
    let git = |args: &[&str]| {
        let result = std::process::Command::new("git")
            .current_dir(repo.path())
            .args([
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "test git command {args:?}");
        String::from_utf8(result.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    let file = repo.path().join("events.rs");
    fs::write(
        &file,
        "fn write() { append(private_data) }\nfn read() {}\nrows.filter(ok)\nassert!(true)\n",
    )
    .unwrap();
    fs::write(repo.path().join(".env"), "KEY=private_data").unwrap();
    git(&["add", "--force", "events.rs", ".env"]);
    let tree = git(&["write-tree"]);
    let rev = git(&["commit-tree", &tree, "-m", "fixture"]);
    git(&["update-ref", "HEAD", &rev]);
    let snapshot = store.bind_workspace("lab", repo.path(), vec![]).unwrap();
    assert!(!snapshot.dirty);
    let dir = store.project_dir("lab").unwrap();
    let mut data = store.load_tasks(&dir, "lab").unwrap();
    let mut flow = cycle(&rev);
    flow.attempts[2].evidence = Some(snapshot);
    data.tasks[0].workflow = Some(flow);
    project_work::save(&dir, &mut data).unwrap();
    fs::write(file, "assert!(false)").unwrap();
    let packet = store.review_packet("lab", 1, None).unwrap();
    assert!(
        packet
            .text
            .contains("events.rs запись [1] чтение [2] фильтр [3] тест [4]"),
        "{}",
        packet.text
    );
    let json = serde_json::to_string(&packet).unwrap();
    for hidden in [
        "private_data",
        ".env",
        repo.path().file_name().unwrap().to_str().unwrap(),
    ] {
        assert!(!json.contains(hidden));
    }
    let next = git(&["commit-tree", &tree, "-p", &rev, "-m", "next"]);
    git(&["update-ref", "HEAD", &next]);
    let mismatch = store.review_packet("lab", 1, None).unwrap();
    assert!(!mismatch.text.contains("events.rs"));
    assert!(mismatch.warnings.iter().any(|w| w.contains("HEAD")));
}
