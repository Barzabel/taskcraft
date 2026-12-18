use super::*;

fn failed_calls(n: usize) -> Vec<Usage> {
    (0..n)
        .map(|i| {
            serde_json::from_value(json!({
                "event_id":format!("event-{i}"),"failed":true
            }))
            .unwrap()
        })
        .collect()
}

#[test]
fn failures_need_known_order_and_a_consecutive_tail() {
    let mut b = Boundary::default();
    let mut calls = failed_calls(6);
    let note = vec!["private checkpoint".to_owned()];
    for verified in [false, true] {
        assert_eq!(
            b.active(2, &[], &calls, verified),
            Some(signal("failed_calls", 6, 2))
        );
        assert_eq!(b.active(2, &note, &calls, verified), None);
    }
    b.checkpoint(1, 3, &now());
    assert_eq!(b.active(2, &note, &calls[..5], false), None);
    assert_eq!(
        b.active(2, &note, &calls, true),
        Some(signal("failed_calls", 3, 2))
    );
    calls[3].failed = false;
    assert_eq!(b.active(2, &note, &calls, true), None);
    b.reset(1, 6);
    assert_eq!(b.active(2, &note, &calls, false), None);
    assert_eq!(b.active(2, &note, &calls[..2], false), None);
}

#[test]
fn a_known_zero_is_not_a_legacy_record() {
    let mut b = Boundary::default();
    assert!(b.is_empty());
    b.checkpoint(1, 0, &now());
    assert!(!b.is_empty());
    let saved: Boundary = serde_json::from_value(serde_json::to_value(b).unwrap()).unwrap();
    let notes = vec!["first".into()];
    assert_eq!(
        saved.active(3, &notes, &failed_calls(3), false),
        Some(signal("failed_calls", 3, 3))
    );
}

#[test]
fn only_ordinary_attempts_count_identical_notes_after_the_boundary() {
    let mut b = Boundary::default();
    let notes = ["changed", "draft", " draft ", "draft", "draft", "draft"].map(String::from);
    b.checkpoint(2, 0, &now());
    assert_eq!(b.active(4, &notes[..3], &[], false), None);
    assert_eq!(
        b.active(4, &notes[..4], &[], false),
        Some(signal("repeated_checkpoint", 3, 4))
    );
    assert_eq!(b.active(4, &notes, &[], true), None);
    b.reset(4, 0);
    assert_eq!(b.active(4, &notes, &[], false), None);
}

fn setup() -> (tempfile::TempDir, Store) {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path());
    store.project_create("p").unwrap();
    store
        .agent_register(
            "p",
            "a",
            Some("private"),
            vec!["developer".into()],
            vec![],
            None,
        )
        .unwrap();
    store
        .task_create_with_work_type(
            "p",
            "Card",
            "",
            Some("pending"),
            None,
            None,
            None,
            Some("development"),
        )
        .unwrap();
    (root, store)
}

fn work(store: &Store, action: WorkAction) {
    store
        .agent_work("p", "a", "private", action)
        .unwrap()
        .unwrap();
}

fn take(store: &Store) {
    work(
        store,
        WorkAction::Take {
            id: Some(1),
            any_owner: false,
            balanced: false,
            accept_offers: false,
            lease_ttl: Some(90),
            context_chars: None,
            max_handoffs: None,
        },
    );
}

fn inspect(data: &TasksFile, agents: &AgentsFile) -> Option<Value> {
    let task = &data.tasks[0];
    let ts = now();
    alert(data, task, &ts, &placement(data, agents, task, &ts))
}

#[test]
fn wait_renew_resume_and_registration_do_not_create_progress_signals() {
    let (root, store) = setup();
    let dir = root.path().join("p");
    let mut agents = store.load_agents(&dir, "p").unwrap();
    take(&store);
    let note = || {
        work(
            &store,
            WorkAction::Checkpoint {
                id: 1,
                attempt: 1,
                note: "private note".into(),
                client_checkpoint_id: None,
                details: Default::default(),
            },
        )
    };
    for _ in 0..3 {
        note();
    }
    work(&store, WorkAction::Renew { id: 1, attempt: 1 });
    let mut data = store.load_tasks(&dir, "p").unwrap();
    assert_eq!(
        inspect(&data, &agents),
        Some(json!({"kind":"repeated_checkpoint","count":3,"attempt":1}))
    );
    agents.agents[0].session_id = "different".into();
    assert_eq!(inspect(&data, &agents), None);
    agents.agents[0].session_id = "private".into();
    data.tasks[0].blocked_by.push(2);
    assert_eq!(inspect(&data, &agents), None);
    data.tasks[0].blocked_by.clear();
    let a = data
        .work
        .assignments
        .get_mut(&1)
        .unwrap()
        .last_mut()
        .unwrap();
    a.intent =
        Some(serde_json::from_value(json!({"summary":"help","help_role":"tester"})).unwrap());
    assert_eq!(inspect(&data, &agents), None);
    let wait = |reason: &str| {
        work(
            &store,
            WorkAction::Wait {
                id: 1,
                attempt: 1,
                reason: reason.into(),
            },
        )
    };
    wait("external");
    for _ in 0..3 {
        note();
    }
    assert_eq!(
        inspect(&store.load_tasks(&dir, "p").unwrap(), &agents),
        None
    );
    wait("resume");
    note();
    assert_eq!(
        inspect(&store.load_tasks(&dir, "p").unwrap(), &agents),
        None
    );
}

#[test]
fn legacy_notes_only_count_new_receipts_and_ignore_reconciliation_placeholders() {
    let (root, store) = setup();
    take(&store);
    let dir = root.path().join("p");
    let mut data = store.load_tasks(&dir, "p").unwrap();
    let calls = failed_calls(6);
    let a = &mut data.work.assignments.get_mut(&1).unwrap()[0];
    a.notes.push("legacy".into());
    a.usage = calls[..3].to_vec();
    assert!(a.progress.is_empty());
    write_json_atomic(&dir, "tasks.json", &data).unwrap();
    let alert = || store.team_status("p", Some(1)).unwrap()["progress_alert"].clone();
    assert!(alert().is_null());
    for (i, call) in calls[2..].iter().enumerate() {
        work(
            &store,
            WorkAction::Usage {
                id: 1,
                attempt: 1,
                event: call.clone(),
            },
        );
        assert_eq!(
            alert(),
            if i < 3 {
                Value::Null
            } else {
                signal("failed_calls", 3, 1)
            }
        );
    }
    let mut restored = store.load_tasks(&dir, "p").unwrap();
    let a = &mut restored.work.assignments.get_mut(&1).unwrap()[0];
    a.usage[4].usage_before_reconcile =
        Some(serde_json::from_value(json!({"pending":true})).unwrap());
    assert_eq!(
        inspect(&restored, &store.load_agents(&dir, "p").unwrap()),
        None
    );
}

#[test]
fn answering_a_question_clears_waiting_activity_and_never_breaks_board_access() {
    let (root, store) = setup();
    take(&store);
    let snapshot = || store.board_snapshot("p").unwrap();
    let note = || {
        work(
            &store,
            WorkAction::Checkpoint {
                id: 1,
                attempt: 1,
                note: "waiting".into(),
                client_checkpoint_id: None,
                details: Default::default(),
            },
        )
    };
    let process = |v| {
        store
            .process_action("p", serde_json::from_value(v).unwrap())
            .unwrap()
    };
    let id =
        process(json!({"action":"ask","task":1,"assignee":"Ed","question":"Ready?"}))["id"].clone();
    for _ in 0..3 {
        note();
    }
    assert!(snapshot()["activity"]["1"]["progress_alert"].is_null());
    process(json!({"action":"answer","decision":id,"actor":"Ed","text":"Yes"}));
    for _ in 0..2 {
        note();
    }
    assert!(snapshot()["activity"]["1"]["progress_alert"].is_null());
    note();
    assert_eq!(
        snapshot()["activity"]["1"]["progress_alert"],
        signal("repeated_checkpoint", 3, 1)
    );
    std::fs::write(root.path().join("p/agents.json"), b"{").unwrap();
    let board = snapshot();
    assert!(board["activity"]["1"]["progress_alert"].is_null());
    assert_eq!(board["tasks"][0]["id"], 1);
    assert_eq!(
        store.team_status("p", Some(1)).unwrap()["attempts"][0]["note_count"],
        6
    );
}

#[test]
fn provider_replay_and_unresolved_delivery_do_not_inflate_alerts() {
    let (root, store) = setup();
    let dir = root.path().join("p");
    let agents = store.load_agents(&dir, "p").unwrap();
    take(&store);
    let calls = failed_calls(3);
    for i in [0, 1, 1, 2] {
        work(
            &store,
            WorkAction::Usage {
                id: 1,
                attempt: 1,
                event: calls[i].clone(),
            },
        );
    }
    let mut data = store.load_tasks(&dir, "p").unwrap();
    assert_eq!(inspect(&data, &agents), Some(signal("failed_calls", 3, 1)));
    data.work.assignments.get_mut(&1).unwrap()[0].runner_call = Some(
        serde_json::from_value(json!({"event_id":"runner-4","model":"local","nonce":"private"}))
            .unwrap(),
    );
    assert_eq!(inspect(&data, &agents), None);
    let a = &mut data.work.assignments.get_mut(&1).unwrap()[0];
    a.runner_call = None;
    a.report_recovery = Some(reports::ReportRecovery::new(
        "runner-4".into(),
        reports::ReportSource::Adapter,
        serde_json::from_value(json!({"outcome":"done","summary":"private"})).unwrap(),
    ));
    assert_eq!(inspect(&data, &agents), None);
    work(
        &store,
        WorkAction::Checkpoint {
            id: 1,
            attempt: 1,
            note: "new work".into(),
            client_checkpoint_id: None,
            details: Default::default(),
        },
    );
    assert_eq!(
        inspect(&store.load_tasks(&dir, "p").unwrap(), &agents),
        None
    );
}

#[test]
fn queue_returns_require_same_stage_reason_and_no_intervening_note() {
    let (root, store) = setup();
    let dir = root.path().join("p");
    let agents = store.load_agents(&dir, "p").unwrap();
    for attempt in 1..=3 {
        take(&store);
        work(
            &store,
            WorkAction::Release {
                id: 1,
                attempt,
                reason: "private reason".into(),
            },
        );
    }
    let mut data = store.load_tasks(&dir, "p").unwrap();
    assert_eq!(
        inspect(&data, &agents),
        Some(signal("repeated_release", 3, 3))
    );
    let h = data.work.assignments.get_mut(&1).unwrap();
    h[0].work_type = WorkType::Analysis;
    assert_eq!(repeated_release(h, WorkType::Development), None);
    h[0].work_type = WorkType::Development;
    h[1].notes.insert(0, "private reason".into());
    assert_eq!(repeated_release(h, WorkType::Development), None);
    h[1].notes.remove(0);
    h[2].notes[0] = "different".into();
    assert_eq!(repeated_release(h, WorkType::Development), None);
}

#[test]
fn verified_rejections_require_two_actual_identical_measurements() {
    use workflow::Outcome;
    let mut flow = Workflow {
        expected: "ok".into(),
        candidate: None,
        attempts: vec![],
    };
    let ts = now();
    for _ in 0..2 {
        flow.begin(
            "dev",
            "a",
            WorkType::Development,
            &ts,
            DEFAULT_LEASE_TTL_SECS,
        );
        flow.attempts.last_mut().unwrap().revision = Some("rev".into());
        flow.close(Outcome::Submitted, &ts);
        flow.begin(
            "tester",
            "b",
            WorkType::Testing,
            &ts,
            DEFAULT_LEASE_TTL_SECS,
        );
        flow.attempts.last_mut().unwrap().report = Some(workflow::Report {
            revision: "rev".into(),
            check: "test".into(),
            observed: "private observation".into(),
            exit_code: 1,
        });
        flow.close(Outcome::Failed, &ts);
    }
    flow.attempts[0].from_team = true;
    assert_eq!(repeated_check(&flow), Some(signal("repeated_check", 2, 4)));
    flow.attempts[0].revision = Some("earlier".into());
    assert_eq!(repeated_check(&flow), None);
    flow.attempts[0].revision = Some("rev".into());
    flow.attempts[1].report.as_mut().unwrap().exit_code = 2;
    assert_eq!(repeated_check(&flow), None);
    flow.attempts[1].report = None;
    assert_eq!(repeated_check(&flow), None);
}
