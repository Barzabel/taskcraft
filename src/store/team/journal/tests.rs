use super::*;

const DONE: &str = r#"{"outcome":"done","summary":"only for the manager"}"#;

fn worker() -> Worker {
    Worker {
        agent: "dev".into(),
        session: "private-session".into(),
        attempt: 1,
    }
}

fn setup(reserve: Option<u64>) -> (tempfile::TempDir, Store, Journal) {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::new(tmp.path());
    s.project_create("p").unwrap();
    if reserve.is_some() {
        s.set_team_budget("p", Some(150)).unwrap();
    }
    s.task_create("p", "card", "", Some("pending"), None, None, None)
        .unwrap();
    for (agent, session, role) in [
        ("dev", "private-session", "developer"),
        ("lead", "supervisor", "manager"),
    ] {
        let reg = s
            .agent_register("p", agent, Some(session), vec![role.into()], vec![], None)
            .unwrap();
        s.remember_local("p", &reg).unwrap();
    }
    s.agent_work(
        "p",
        "dev",
        "private-session",
        serde_json::from_value(json!({"operation":"take","id":1})).unwrap(),
    )
    .unwrap()
    .unwrap();
    let mut slot = Journal::create(&s, "p", 1, &worker(), "runner-1".into(), "coder").unwrap();
    s.reserve_call(
        "p",
        worker(),
        1,
        "runner-1".into(),
        reserve,
        Some((&slot.call, None)),
    )
    .unwrap();
    slot.admitted();
    (tmp, s, slot)
}

fn state(s: &Store) -> &'static str {
    let rows = s.recover_runs("p", Recovery::default()).unwrap();
    rows.first().map_or("none", |row| row.state)
}

fn expire(s: &Store) {
    let dir = s.project_dir("p").unwrap();
    let mut data = s.load_tasks(&dir, "p").unwrap();
    data.tasks[0].lease_until = Some("2001-01-01T00:00:00Z".into());
    project_work::save(&dir, &mut data).unwrap();
}

fn abandon() -> Recovery {
    Recovery {
        id: Some(1),
        attempt: Some(1),
        event_id: Some("runner-1".into()),
        abandon_by: Some("lead".into()),
    }
}

fn event() -> Usage {
    Usage {
        event_id: "runner-1".into(),
        model: Some("coder".into()),
        input_tokens: Some(6),
        output_tokens: Some(2),
        duration_ms: Some(20),
        cost_microusd: Some(7),
        failed: false,
        provider_requests: None,
        classifier_requests: None,
        usage_before_reconcile: None,
    }
}

fn review(confirm: Option<&str>) -> reports::Review {
    preview(confirm, None)
}

fn preview(confirm: Option<&str>, file: Option<&Path>) -> reports::Review {
    use clap::Parser;
    #[derive(Parser)]
    struct TestReview {
        #[command(flatten)]
        args: reports::Review,
    }
    let mut args = vec![
        "review",
        "--manager",
        "lead",
        "--id",
        "1",
        "--attempt",
        "1",
        "--event-id",
        "runner-1",
    ];
    if let Some(key) = confirm {
        args.extend(["--confirm", key]);
    }
    if let Some(path) = file {
        args.extend(["--from-file", path.to_str().unwrap()]);
    }
    TestReview::try_parse_from(args).unwrap().args
}

#[test]
fn original_file_is_pinned_through_replacement_and_parent_shutdown() {
    let (_tmp, s, mut slot) = setup(None);
    slot.started().unwrap();
    let path = slot.adapter_path();
    fs::remove_file(&path).unwrap();
    fs::write(&path, DONE).unwrap();
    assert_eq!(slot.adapter().metadata().unwrap().len(), 0);
    assert_eq!(state(&s), "live");
    drop(slot);
    assert_eq!(state(&s), "incomplete");
    assert!(s.recover_report("p", review(None)).is_err());
}

#[test]
fn missing_local_files_do_not_erase_an_unbounded_call_or_fake_a_charge() {
    let (_tmp, s, mut slot) = setup(None);
    slot.started().unwrap();
    let path = slot.adapter_path();
    fs::write(&path, DONE).unwrap();
    drop(slot);
    let lost = path.parent().unwrap();
    fs::rename(lost, lost.with_extension("offline")).unwrap();
    assert_eq!(state(&s), "unavailable");
    assert!(s.recover_runs("p", abandon()).is_err());
    expire(&s);
    for invalid in [
        Recovery {
            attempt: Some(2),
            ..abandon()
        },
        Recovery {
            event_id: Some("runner-2".into()),
            ..abandon()
        },
        Recovery {
            abandon_by: Some("dev".into()),
            ..abandon()
        },
    ] {
        assert!(s.recover_runs("p", invalid).is_err());
    }
    let row = s.recover_runs("p", abandon()).unwrap();
    assert_eq!(row[0].state, "abandoned");
    assert!(s.recover_runs("p", abandon()).is_err());
    let b = s.team_budget("p").unwrap();
    assert_eq!(b["pending_calls"], 1);
    assert_eq!(b["unknown_calls"], 0);
    assert_eq!(b["reserved_microusd"], 0);
    assert!(b["unresolved"][0]["max_microusd"].is_null());
    assert!(s.set_team_budget("p", Some(100)).is_err());
    let receipt = budget::ProviderReceipt {
        requests: None,
        cost_microusd: 7,
        tokens: Some((13, 5)),
    };
    s.reconcile_budget("p", 1, 1, false, "runner-1", Some(receipt))
        .unwrap();
    let b = s.set_team_budget("p", Some(100)).unwrap();
    assert_eq!(b["pending_calls"], 0);
    assert_eq!(b["remaining_microusd"], 93);
    let task = s.task_get("p", 1).unwrap().task;
    assert_eq!(task.status, Status::Blocked);
    assert!(task.result.is_empty() && !task.human_accepted);
    let saved = lost.with_extension("offline").join("report.json");
    let evidence = s.recover_report("p", preview(None, Some(&saved))).unwrap();
    assert_eq!(evidence["source"], "operator_file");
    assert_eq!(evidence["cost_microusd"], 7);
    let decision = preview(evidence["sha256"].as_str(), Some(&saved));
    assert_eq!(
        s.recover_report("p", decision).unwrap()["state"],
        "confirmed"
    );
    assert_eq!(s.team_budget("p").unwrap(), b);
}

#[test]
fn damaged_binding_is_never_consumed_or_removed_by_recovery() {
    for bad in [b"short".as_slice(), &[b'x'; 64]] {
        let (_tmp, s, mut slot) = setup(Some(100));
        slot.started().unwrap();
        let path = slot.adapter_path();
        fs::write(&path, DONE).unwrap();
        drop(slot);
        fs::write(path.with_file_name("owner"), bad).unwrap();
        assert_eq!(state(&s), "unavailable");
        assert!(s.recover_runs("p", abandon()).is_err());
        expire(&s);
        let rows = s.recover_runs("p", abandon()).unwrap();
        assert_eq!(rows[0].state, "abandoned");
        assert_eq!(s.team_budget("p").unwrap()["reserved_microusd"], 100);
        assert!(s.recover_report("p", review(None)).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), DONE);
    }
}

#[test]
fn invalid_project_marker_cannot_hide_an_independent_answer_or_print_arbitrary_ids() {
    let (_tmp, s, mut slot) = setup(None);
    slot.started().unwrap();
    fs::write(slot.adapter_path(), DONE).unwrap();
    drop(slot);
    s.task_create("p", "other", "", Some("pending"), None, None, None)
        .unwrap();
    s.agent_work(
        "p",
        "dev",
        "private-session",
        serde_json::from_value(json!({"operation":"take","id":2})).unwrap(),
    )
    .unwrap()
    .unwrap();
    let dir = s.project_dir("p").unwrap();
    let mut data = s.load_tasks(&dir, "p").unwrap();
    let mut broken = data.work.assignments[&1][0].runner_call.clone().unwrap();
    broken.event_id = "\u{1b}[red".into();
    data.work.assignments.get_mut(&2).unwrap()[0].runner_call = Some(broken);
    project_work::save(&dir, &mut data).unwrap();
    let rows = s.recover_runs("p", Recovery::default()).unwrap();
    assert_eq!(rows[0].state, "pending");
    assert_eq!(rows[1].state, "inconsistent");
    assert!(rows[1].event_id.is_empty());
    assert_eq!(state(&s), "inconsistent");
    assert_eq!(
        s.recover_report("p", review(None)).unwrap()["source"],
        "recovered_adapter"
    );
}

#[test]
fn a_guarded_call_keeps_its_own_session_busy_until_recovery_even_after_expiry() {
    let (_tmp, s, mut slot) = setup(None);
    slot.started().unwrap();
    fs::write(slot.adapter_path(), DONE).unwrap();
    expire(&s);
    s.task_create_with_work_type(
        "p",
        "other",
        "",
        Some("pending"),
        None,
        None,
        None,
        Some("development"),
    )
    .unwrap();
    for (name, session) in [("alias", "private-session"), ("peer", "free-session")] {
        s.agent_register(
            "p",
            name,
            Some(session),
            vec!["developer".into()],
            vec![],
            None,
        )
        .unwrap();
    }
    let take = || serde_json::from_value(json!({"operation":"take","balanced":true})).unwrap();
    for name in ["dev", "alias"] {
        assert!(
            s.agent_work("p", name, "private-session", take())
                .unwrap()
                .is_none()
        );
    }
    let team = s.team_status("p", None).unwrap();
    assert_eq!(team["queue"][1]["suggested_agent"], "peer");
    let sync = s.agent_sync_local("p", "dev", None).unwrap();
    assert!(sync["held"].as_array().unwrap().is_empty());
    assert_eq!(sync["counts"]["busy"], 1);
    assert_eq!(sync["attention"][0]["runner_call"]["event_id"], "runner-1");
    s.agent_deregister("p", "dev", "private-session").unwrap();
    s.agent_register(
        "p",
        "dev",
        Some("replacement"),
        vec!["developer".into()],
        vec![],
        None,
    )
    .unwrap();
    let other = s
        .agent_work("p", "dev", "replacement", take())
        .unwrap()
        .unwrap();
    assert_eq!(other.id, 2);
    let release =
        json!({"operation":"release", "id":2, "attempt":other.attempt, "reason":"reassign"});
    s.agent_work(
        "p",
        "dev",
        "replacement",
        serde_json::from_value(release).unwrap(),
    )
    .unwrap();
    assert!(
        s.agent_work("p", "alias", "private-session", take())
            .unwrap()
            .is_none()
    );
    drop(slot);
    assert_eq!(state(&s), "pending");
    assert_eq!(
        s.agent_work("p", "alias", "private-session", take())
            .unwrap()
            .unwrap()
            .id,
        2
    );
}

#[test]
fn a_live_lock_outlasts_the_lease_and_reservation_is_not_a_launch() {
    let (_tmp, s, slot) = setup(Some(100));
    expire(&s);
    assert_eq!(state(&s), "live");
    assert!(s.recover_runs("p", abandon()).is_err());
    assert_eq!(s.team_budget("p").unwrap()["reserved_microusd"], 100);
    drop(slot);
    assert_eq!(state(&s), "incomplete");
    s.recover_runs("p", abandon()).unwrap();
    let b = s.team_budget("p").unwrap();
    assert_eq!(b["pending_calls"], 1);
    assert_eq!(b["unknown_calls"], 0);
    for _ in 0..2 {
        let b = s
            .reconcile_budget("p", 1, 1, false, "runner-1", None)
            .unwrap();
        assert_eq!(b["remaining_microusd"], 150);
    }
    assert_eq!(
        s.team_status("p", Some(1)).unwrap()["attempts"][0]["calls"],
        0
    );
}

#[test]
fn partial_or_superseded_answers_cannot_fall_back_to_the_adapter() {
    let (_tmp, s, mut slot) = setup(Some(100));
    slot.started().unwrap();
    fs::write(slot.adapter_path(), DONE).unwrap();
    let original = RunReport::read_saved(DONE.as_bytes()).unwrap();
    slot.snapshot(Evidence::Report(&original)).unwrap();
    slot.snapshot(Evidence::Reject).unwrap();
    drop(slot);
    assert_eq!(state(&s), "incomplete");
    expire(&s);
    s.recover_runs("p", abandon()).unwrap();
    let b = s.team_budget("p").unwrap();
    assert_eq!(b["unknown_calls"], 1);
    assert_eq!(b["reserved_microusd"], 100);
    assert!(
        s.reconcile_budget("p", 1, 1, false, "runner-1", None)
            .is_err()
    );
    assert!(s.recover_report("p", review(None)).is_err());
}

#[test]
fn late_adapter_reply_works_without_budget_or_relaunch() {
    let (_tmp, s, mut slot) = setup(None);
    slot.started().unwrap();
    let path = slot.adapter_path();
    fs::write(&path, b"{").unwrap();
    drop(slot);
    assert_eq!(state(&s), "incomplete");
    fs::write(&path, DONE).unwrap();
    assert_eq!(state(&s), "pending");
    assert_eq!(state(&s), "none");
    assert!(!path.exists());
    let sync = s.agent_sync_local("p", "lead", None).unwrap();
    assert_eq!(sync["attention"][0]["report_recovery"]["state"], "pending");
    assert!(!sync.to_string().contains("only for the manager"));
    assert_eq!(s.team_budget("p").unwrap()["unknown_calls"], 1);
    assert_eq!(
        s.recover_report("p", review(None)).unwrap()["source"],
        "recovered_adapter"
    );
}

#[test]
fn crash_after_usage_preserves_actuals_and_rejects_foreign_cancellation() {
    let (_tmp, s, mut slot) = setup(Some(100));
    slot.started().unwrap();
    let report = RunReport::read_saved(DONE.as_bytes()).unwrap();
    slot.snapshot(Evidence::Report(&report)).unwrap();
    let key = &slot.call.nonce;
    let before = s.team_budget("p").unwrap();
    assert!(s.usage("p", worker(), 1, event()).is_err());
    assert!(
        s.reserve("p", worker(), 1, "other".into(), Some(1))
            .is_err()
    );
    assert!(
        s.record_call("p", worker(), 1, event(), None, Some("wrong"))
            .is_err()
    );
    assert!(s.cancel_spawn("p", 1, &worker(), "wrong").is_err());
    assert!(
        s.reconcile_budget("p", 1, 1, false, "runner-1", None)
            .is_err()
    );
    assert_eq!(s.team_budget("p").unwrap(), before);
    s.record_call("p", worker(), 1, event(), None, Some(key))
        .unwrap();
    assert!(s.cancel_spawn("p", 1, &worker(), key).is_err());
    assert_eq!(state(&s), "live");
    let paid = s.team_budget("p").unwrap();
    assert_eq!(paid["known_microusd"], 7);
    assert_eq!(paid["reserved_microusd"], 0);
    drop(slot);
    assert_eq!(state(&s), "pending");
    let preview = s.recover_report("p", review(None)).unwrap();
    assert_eq!(preview["source"], "recovered_stream");
    assert_eq!(preview["cost_microusd"], 7);
    assert_eq!(preview["report"]["summary"], report.summary);
    let approved = s
        .recover_report("p", review(preview["sha256"].as_str()))
        .unwrap();
    assert_eq!(approved["state"], "confirmed");
    assert_eq!(s.team_budget("p").unwrap(), paid);
    assert_eq!(
        s.team_status("p", Some(1)).unwrap()["attempts"][0]["calls"],
        1
    );
}
