use super::*;

fn setup() -> (tempfile::TempDir, Store) {
    setup_with_budget(None)
}

fn setup_with_budget(limit: Option<u64>) -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::new(dir.path());
    s.project_create("p").unwrap();
    s.task_create("p", "work", "", Some("pending"), None, None, None)
        .unwrap();
    register(&s, "worker", "worker-session", "developer");
    register(&s, "lead", "lead-session", "manager");
    if limit.is_some() {
        s.set_team_budget("p", limit).unwrap();
    }
    take(&s);
    (dir, s)
}

fn register(s: &Store, agent: &str, session: &str, role: &str) {
    let reg = s
        .agent_register("p", agent, Some(session), vec![role.into()], vec![], None)
        .unwrap();
    s.remember_local("p", &reg).unwrap();
}

fn take(s: &Store) {
    let action = serde_json::from_value(json!({"operation":"take","id":1})).unwrap();
    s.agent_work("p", "worker", "worker-session", action)
        .unwrap()
        .unwrap();
}

fn worker() -> Worker {
    Worker {
        agent: "worker".into(),
        session: "worker-session".into(),
        attempt: 1,
    }
}

fn event() -> Usage {
    Usage {
        event_id: "runner-1".into(),
        model: Some("test".into()),
        input_tokens: Some(10),
        output_tokens: None,
        duration_ms: Some(55),
        cost_microusd: None,
        failed: true,
        provider_requests: None,
        classifier_requests: None,
        usage_before_reconcile: None,
    }
}

fn answer() -> RunReport {
    RunReport {
        outcome: RunOutcome::Done,
        summary: "evidence".into(),
        checks: vec!["untrusted command".into()],
        risks: vec!["unchecked".into()],
    }
}

fn stage(s: &Store, w: Worker) -> Result<Option<Receipt>> {
    s.record_call(
        "p",
        w,
        1,
        event(),
        Some((ReportSource::InterruptedStream, answer())),
        None,
    )
}

fn review() -> Review {
    Review {
        manager: "lead".into(),
        id: 1,
        attempt: 1,
        event_id: "runner-1".into(),
        from_file: None,
        confirm: None,
        discard: None,
    }
}

fn project_bytes(s: &Store) -> Vec<u8> {
    fs::read(s.project_dir("p").unwrap().join("tasks.json")).unwrap()
}

fn released(s: &Store, call: Usage) {
    s.usage("p", worker(), 1, call).unwrap();
    s.agent_work(
        "p",
        "worker",
        "worker-session",
        WorkAction::Release {
            id: 1,
            attempt: 1,
            reason: "lost transport".into(),
        },
    )
    .unwrap();
}

#[test]
fn failed_writes_preserve_the_hold_and_budget_reconciliation_invalidates_the_preview() {
    let (_dir, s) = setup_with_budget(Some(100));
    s.reserve("p", worker(), 1, "runner-1".into(), Some(80))
        .unwrap();
    let before = project_bytes(&s);
    assert!(
        stage(
            &s,
            Worker {
                session: "other".into(),
                ..worker()
            }
        )
        .is_err()
    );
    assert!(
        stage(
            &s,
            Worker {
                attempt: 2,
                ..worker()
            }
        )
        .is_err()
    );
    let bad = RunReport {
        outcome: RunOutcome::Blocked,
        ..answer()
    };
    assert!(
        s.record_call(
            "p",
            worker(),
            1,
            event(),
            Some((ReportSource::InterruptedJson, bad)),
            None
        )
        .is_err()
    );
    assert_eq!(project_bytes(&s), before);
    assert_eq!(s.team_budget("p").unwrap()["pending_calls"], 1);
    stage(&s, worker()).unwrap();
    let preview = s.recover_report("p", review()).unwrap();
    let saved = project_bytes(&s);
    assert!(stage(&s, worker()).is_err());
    assert_eq!(project_bytes(&s), saved);
    assert_eq!(s.team_budget("p").unwrap()["unknown_calls"], 1);
    assert_eq!(s.team_budget("p").unwrap()["reserved_microusd"], 80);
    let key = preview["sha256"].as_str().unwrap().to_string();
    s.reconcile_budget(
        "p",
        1,
        1,
        false,
        "runner-1",
        Some(budget::ProviderReceipt {
            requests: None,
            cost_microusd: 7,
            tokens: Some((12, 6)),
        }),
    )
    .unwrap();
    let corrected = project_bytes(&s);
    assert!(
        s.recover_report(
            "p",
            Review {
                confirm: Some(key),
                ..review()
            }
        )
        .is_err()
    );
    assert_eq!(project_bytes(&s), corrected);
    let current = s.recover_report("p", review()).unwrap();
    assert_eq!(current["cost_microusd"], 7);
    assert_ne!(preview["sha256"], current["sha256"]);
}

#[test]
fn only_a_distinct_active_local_manager_can_review_the_latest_call() {
    let (_dir, s) = setup();
    stage(&s, worker()).unwrap();
    register(&s, "reader", "reader-session", "tester");
    register(&s, "alias", "worker-session", "manager");
    s.agent_register(
        "p",
        "remote",
        Some("remote-session"),
        vec!["manager".into()],
        vec![],
        None,
    )
    .unwrap();
    s.agent_deregister("p", "worker", "worker-session").unwrap();
    register(&s, "worker", "other-session", "manager");
    let before = project_bytes(&s);
    for manager in ["reader", "worker", "alias", "remote", "unknown"] {
        assert!(
            s.recover_report(
                "p",
                Review {
                    manager: manager.into(),
                    ..review()
                }
            )
            .is_err(),
            "{manager}"
        );
    }
    assert!(s.recover_report("p", Review { id: 2, ..review() }).is_err());
    assert!(
        s.recover_report(
            "p",
            Review {
                attempt: 2,
                ..review()
            }
        )
        .is_err()
    );
    assert!(
        s.recover_report(
            "p",
            Review {
                event_id: "runner-2".into(),
                ..review()
            }
        )
        .is_err()
    );
    let preview = s.recover_report("p", review()).unwrap();
    let key = preview["sha256"].as_str().unwrap();
    assert!(!preview.to_string().contains("-session"));
    s.agent_drain("p", "lead", "lead-session").unwrap();
    assert!(s.recover_report("p", review()).is_err());
    s.agent_deregister("p", "lead", "lead-session").unwrap();
    register(&s, "lead", "new-session", "manager");
    assert!(
        s.recover_report(
            "p",
            Review {
                confirm: Some(key.into()),
                ..review()
            }
        )
        .is_err()
    );
    assert_eq!(project_bytes(&s), before);
}

#[test]
fn explicit_relay_import_is_bound_to_contents_and_keeps_the_old_budget_and_task() {
    let (dir, s) = setup();
    released(&s, event());
    let path = dir.path().join("external.json");
    let request = || Review {
        from_file: Some(path.clone()),
        ..review()
    };
    let before = project_bytes(&s);
    let cost = s.team_budget("p").unwrap();
    let card = s.task_get("p", 1).unwrap();
    assert!(s.recover_report("p", review()).is_err());
    for invalid in [
        r#"{"checks":[{"outcome":"done","summary":"forged"}"#,
        r#"{"outcome":"failed","summary":"stop"}"#,
        r#"{"outcome":"done","summary":" "}"#,
        r#"{"outcome":"done","summary":"x"}{}"#,
    ] {
        fs::write(&path, invalid).unwrap();
        assert!(s.recover_report("p", request()).is_err());
    }
    fs::write(&path, vec![b' '; MAX_REPORT_BYTES + 1]).unwrap();
    assert!(s.recover_report("p", request()).is_err());
    let raw = serde_json::to_vec(&answer()).unwrap();
    fs::write(&path, &raw).unwrap();
    let preview = s.recover_report("p", request()).unwrap();
    assert_eq!(preview["source"], "operator_file");
    assert_eq!(preview["trusted"], false);
    let confirm = || Review {
        confirm: Some(preview["sha256"].as_str().unwrap().into()),
        ..request()
    };
    fs::write(&path, r#"{"outcome":"done","summary":"other"}"#).unwrap();
    assert!(s.recover_report("p", confirm()).is_err());
    assert_eq!(project_bytes(&s), before);
    fs::write(&path, &raw).unwrap();
    let receipt = s.recover_report("p", confirm()).unwrap();
    assert_eq!(receipt["state"], "confirmed");
    assert_eq!(receipt["report"]["summary"], "evidence");
    let committed = project_bytes(&s);
    assert_eq!(s.recover_report("p", confirm()).unwrap(), receipt);
    assert_eq!(project_bytes(&s), committed);
    assert!(
        !String::from_utf8(committed)
            .unwrap()
            .contains("external.json")
    );
    assert_eq!(s.team_budget("p").unwrap(), cost);
    assert_eq!(json!(s.task_get("p", 1).unwrap()), json!(card));
    take(&s);
    let reclaimed = project_bytes(&s);
    assert!(s.recover_report("p", confirm()).is_err());
    assert_eq!(project_bytes(&s), reclaimed);
}

#[test]
fn a_pending_report_must_be_resolved_before_requeue_or_reassignment() {
    let (_dir, s) = setup();
    stage(&s, worker()).unwrap();
    let before = project_bytes(&s);
    assert!(s.task_set_status("p", 1, "pending", None).is_err());
    let claim: WorkAction = serde_json::from_value(json!({"operation":"take","id":1})).unwrap();
    assert!(
        s.agent_work("p", "worker", "worker-session", claim)
            .is_err()
    );
    assert_eq!(project_bytes(&s), before);
    let preview = s.recover_report("p", review()).unwrap();
    let key = preview["sha256"].as_str().unwrap().to_owned();
    s.recover_report(
        "p",
        Review {
            discard: Some(key),
            ..review()
        },
    )
    .unwrap();
    assert!(
        !String::from_utf8(project_bytes(&s))
            .unwrap()
            .contains("untrusted command")
    );
    s.task_set_status("p", 1, "pending", None).unwrap();
    take(&s);
}

#[test]
fn no_import_on_a_successful_or_unrelated_call() {
    for call in [
        Usage {
            failed: false,
            ..event()
        },
        Usage {
            event_id: "manual".into(),
            ..event()
        },
    ] {
        let (dir, s) = setup();
        let mut req = review();
        req.event_id = call.event_id.clone();
        released(&s, call);
        let path = dir.path().join("relay.json");
        fs::write(&path, serde_json::to_vec(&answer()).unwrap()).unwrap();
        req.from_file = Some(path);
        let before = project_bytes(&s);
        assert!(s.recover_report("p", req).is_err());
        assert_eq!(project_bytes(&s), before);
    }
}
