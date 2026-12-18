use super::*;

const SESSION: &str = "private-session";
const NONCE: &str = "private-nonce";
const EXPIRED: &str = "2001-01-01T00:00:00Z";

fn setup(expired: bool) -> (tempfile::TempDir, Store) {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path());
    store.project_create("p").unwrap();
    for (agent, session) in [("dev", SESSION), ("peer", "other")] {
        let reg = store
            .agent_register(
                "p",
                agent,
                Some(session),
                vec!["developer".into()],
                vec![],
                None,
            )
            .unwrap();
        store.remember_local("p", &reg).unwrap();
    }
    for subject in ["running", "free"] {
        store
            .task_create_with_work_type(
                "p",
                subject,
                "",
                Some("pending"),
                None,
                None,
                None,
                Some("development"),
            )
            .unwrap();
    }
    store
        .agent_work("p", "dev", SESSION, take(Some(1)))
        .unwrap()
        .unwrap();
    let dir = root.path().join("p");
    let mut data = store.load_tasks(&dir, "p").unwrap();
    data.work.assignments.get_mut(&1).unwrap()[0].runner_call = Some(journal::PendingCall {
        event_id: "runner-1".into(),
        model: "coder".into(),
        nonce: NONCE.into(),
    });
    if expired {
        data.tasks[0].lease_until = Some(EXPIRED.into());
    }
    project_work::save(&dir, &mut data).unwrap();
    (root, store)
}

fn take(id: Option<u64>) -> WorkAction {
    serde_json::from_value(json!({"operation":"take","id":id})).unwrap()
}

fn work(store: &Store, action: Value, capture: Capture<'_>) -> Result<Option<Receipt>> {
    let mut action = action;
    action["id"] = json!(1);
    action["attempt"] = json!(1);
    store.work_excluding(
        "p",
        "dev",
        SESSION,
        serde_json::from_value(action).unwrap(),
        &HashSet::new(),
        capture,
    )
}

#[test]
fn pending_call_survives_expiry_and_does_not_hide_other_work() {
    for expired in [false, true] {
        let (root, s) = setup(expired);
        let bytes = || fs::read(root.path().join("p/tasks.json")).unwrap();
        let before = bytes();
        let queue = s.team_status("p", None).unwrap();
        let entry = &queue["queue"][0];
        let public = json!({"event_id":"runner-1","model":"coder"});
        assert_eq!(entry["runner_call"], public);
        assert_eq!(entry["available"], json!([]));
        assert!(entry["suggested_agent"].is_null() && entry["recovery"].is_null());
        assert_eq!(entry["lease_expired"], expired);
        let history = s.team_status("p", Some(1)).unwrap();
        assert_eq!(history["attempts"][0]["runner_call"], public);
        let preview = s.resume_preview("p", Some("dev"), Some(1)).unwrap();
        assert_eq!(preview["work"][0]["can_resume"], false);
        let summary = s.agent_sync_local("p", "dev", Some(3)).unwrap();
        let current = if expired { "attention" } else { "held" };
        assert_eq!(summary[current][0]["runner_call"], public);
        assert_eq!(summary[current][0]["attempt"], 1);
        for view in [history, queue, preview, summary] {
            let text = view.to_string();
            assert!(!text.contains(NONCE) && !text.contains(SESSION));
        }
        assert!(s.resume_attempt("p", "dev", 1, 1, None, None).is_err());
        assert!(s.task_release("p", 1, "peer", true).is_err());
        assert!(s.task_release("p", 1, "dev", true).is_err());
        assert!(
            s.task_update(
                "p",
                1,
                None,
                None,
                None,
                Some("completed"),
                None,
                None,
                None
            )
            .is_err()
        );
        assert!(s.task_review_request("p", 1, "dev").is_err());
        let req = serde_json::from_value(json!({"previous_status":"in_progress","previous_type":"development","previous_owner":null,"work_type":"development","owner":null,"recover":{"agent":"dev","attempt":1,"lease_until":EXPIRED}})).unwrap();
        assert!(s.queue_for_team("p", 1, req).is_err());
        for (agent, session) in [("dev", SESSION), ("peer", "other")] {
            assert!(s.agent_work("p", agent, session, take(Some(1))).is_err());
            assert!(
                s.task_claim_with_session("p", 1, agent, false, None, Some(session))
                    .is_err()
            );
        }
        assert_eq!(
            s.task_next_with_session("p", "peer", None, true, Some("other"))
                .unwrap()
                .unwrap()
                .task
                .id,
            2
        );
        assert_eq!(
            s.task_wait_with_session("p", "peer", 1000, 50, Some("other"))
                .unwrap()
                .0
                .unwrap()
                .task
                .id,
            2
        );
        assert_eq!(bytes(), before);
        assert_eq!(
            s.agent_work("p", "peer", "other", take(None))
                .unwrap()
                .unwrap()
                .id,
            2
        );
    }
}

#[test]
fn only_matching_delivery_can_clear_the_call() {
    let (root, s) = setup(false);
    let note = json!({"operation":"checkpoint","note":"progress"});
    let finish = json!({"operation":"finish","result":"done"});
    let handoff = json!({"operation":"handoff","to":"testing","summary":"ready"});
    for action in [
        note.clone(),
        json!({"operation":"renew"}),
        json!({"operation":"wait","reason":"answer"}),
        json!({"operation":"intent","summary":"working"}),
    ] {
        work(&s, action, Capture::Current).unwrap();
    }
    assert!(has_runner_call(
        &s.load_tasks(&root.path().join("p"), "p").unwrap(),
        1
    ));
    let bytes = || fs::read(root.path().join("p/tasks.json")).unwrap();
    let before = bytes();
    for action in [
        finish.clone(),
        handoff.clone(),
        json!({"operation":"release","reason":"stop"}),
        json!({"operation":"submit","summary":"ok","expected":"checks"}),
    ] {
        assert!(work(&s, action, Capture::Current).is_err());
    }
    for token in [None, Some("stale")] {
        assert!(work(&s, finish.clone(), Capture::Delivery(None, token)).is_err());
        assert!(work(&s, note.clone(), Capture::ReportDraft(token)).is_err());
    }
    assert!(
        work(
            &s,
            json!({"operation":"finish","result":""}),
            Capture::Delivery(None, Some(NONCE))
        )
        .is_err()
    );
    assert_eq!(bytes(), before);
    work(&s, handoff, Capture::Delivery(None, Some(NONCE))).unwrap();
    assert!(!has_runner_call(
        &s.load_tasks(&root.path().join("p"), "p").unwrap(),
        1
    ));
}

#[test]
fn competing_deliveries_cannot_complete_twice_or_clear_a_different_attempt() {
    let (_root, s) = setup(false);
    let finish = json!({"operation":"finish","result":"ok"});
    let delivery = || Capture::Delivery(None, Some(NONCE));
    let forged = serde_json::from_value(json!({
        "operation":"finish","id":1,"attempt":1,"result":"peer"
    }))
    .unwrap();
    assert!(
        s.work_excluding("p", "peer", "other", forged, &HashSet::new(), delivery())
            .is_err()
    );
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let race = || {
            barrier.wait();
            work(&s, finish.clone(), delivery()).is_ok()
        };
        let other = scope.spawn(race);
        assert_ne!(race(), other.join().unwrap());
    });
    assert_eq!(s.task_get("p", 1).unwrap().task.result, "ok");
    let history = s.team_status("p", Some(1)).unwrap();
    assert_eq!(history["attempts"][0]["state"], "completed");
    assert!(history["attempts"][0].get("runner_call").is_none());
}

#[test]
fn draft_consumes_authority_once_without_closing_the_attempt() {
    let (root, s) = setup(false);
    let note = json!({"operation":"checkpoint","note":"draft"});
    work(&s, note.clone(), Capture::ReportDraft(Some(NONCE))).unwrap();
    assert!(!has_runner_call(
        &s.load_tasks(&root.path().join("p"), "p").unwrap(),
        1
    ));
    assert!(work(&s, note, Capture::ReportDraft(Some(NONCE))).is_err());
    let finish = json!({"operation":"finish","result":"ok"});
    assert!(work(&s, finish.clone(), Capture::Delivery(None, Some(NONCE))).is_err());
    work(&s, finish, Capture::Delivery(None, None)).unwrap();
}
