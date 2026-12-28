use super::*;

fn setup(parent: bool) -> (tempfile::TempDir, Store, Manager) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path());
    store.project_create("p").unwrap();
    let models = json!({"version":1,"providers":{"local":{"kind":"openai","base_url":"http://127.0.0.1/v1"}},
        "models":{"m":{"provider":"local","model":"offline","tier":"local"}},
        "defaults":{"chain":["m"],"max_attempts":1}});
    fs::write(dir.path().join("models.json"), models.to_string()).unwrap();
    let mut policy = json!({"version":1,"project":"p","manager":"boss",
        "profiles":{"dev":{"role":"developer","client":"codex","workdir":".",
            "model_config":"models.json","reserve_microusd":10}}});
    if parent {
        policy["parent"] = 1.into()
    } else {
        policy["tasks"] = json!([2, 4, 5])
    }
    let path = dir.path().join("dispatch.json");
    fs::write(&path, policy.to_string()).unwrap();
    for (name, kind, parent, block) in [
        ("board", "coordination", None, None),
        ("one", "development", Some(1), None),
        ("two", "development", None, None),
        ("wait", "development", Some(1), Some(vec![2])),
        ("design", "design", Some(1), None),
    ] {
        store
            .task_create_with_parent(
                "p",
                name,
                "",
                Some("pending"),
                None,
                None,
                block,
                Some(kind),
                parent,
            )
            .unwrap();
    }
    if parent {
        let reg = store
            .agent_register(
                "p",
                "boss",
                Some("session"),
                vec!["manager".into()],
                vec![],
                None,
            )
            .unwrap();
        store.remember_local("p", &reg).unwrap();
        let take = serde_json::from_value(json!({"operation":"take","id":1})).unwrap();
        store
            .agent_work("p", "boss", "session", take)
            .unwrap()
            .unwrap();
    }
    let manager = store
        .bind_dispatch(Config::load(&path).unwrap(), None)
        .unwrap();
    (dir, store, manager)
}

fn board_setup() -> (tempfile::TempDir, Store, Config) {
    let (dir, store, _) = setup(false);
    let path = dir.path().join("dispatch.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    policy["parent"] = 1.into();
    fs::write(&path, policy.to_string()).unwrap();
    let config = Config::load(&path).unwrap();
    (dir, store, config)
}

#[test]
fn board_manager_routes_only_eligible_direct_children() {
    let (dir, store, mut config) = board_setup();
    let plan = store.board_plan(&config, None, &BTreeMap::new()).unwrap();
    assert!(plan.ready());
    assert_eq!(
        plan.steps.iter().map(|r| r.id).collect::<Vec<_>>(),
        [2, 4, 5]
    );
    assert_eq!(plan.steps[0].profile.as_deref(), Some("dev"));
    assert!(plan.steps[1].reason.unwrap().contains("зависимости"));
    assert!(plan.steps[2].reason.unwrap().contains("профиля"));
    config.tasks = vec![3];
    assert!(
        !store
            .board_plan(&config, None, &BTreeMap::new())
            .unwrap()
            .ready()
    );
    let path = dir.path().join("dispatch.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    policy["profiles"]["another"] = policy["profiles"]["dev"].clone();
    fs::write(&path, policy.to_string()).unwrap();
    let config = Config::load(&path).unwrap();
    let ambiguous = store.board_plan(&config, None, &BTreeMap::new()).unwrap();
    assert!(!ambiguous.ready());
    assert!(ambiguous.steps[0].reason.unwrap().contains("несколько"));
    let project = store.project_dir("p").unwrap();
    {
        let _lock = acquire_lock(&project).unwrap();
        let mut data = store.load_tasks(&project, "p").unwrap();
        data.tasks[1].owner = Some("dev".into());
        project_work::save(&project, &mut data).unwrap();
    }
    let owned = store.board_plan(&config, None, &BTreeMap::new()).unwrap();
    assert!(owned.ready());
    assert_eq!(owned.steps[0].profile.as_deref(), Some("dev"));
    assert_ne!(owned, plan);
    store.set_team_budget("p", Some(9)).unwrap();
    assert!(
        !store
            .board_plan(&config, Some(1), &BTreeMap::new())
            .unwrap()
            .ready()
    );
    store.set_team_budget("p", Some(11)).unwrap();
    assert!(
        !store
            .board_plan(&config, None, &BTreeMap::new())
            .unwrap()
            .ready()
    );
    assert!(
        store
            .board_plan(&config, Some(1), &BTreeMap::new())
            .unwrap()
            .ready()
    );
}

#[test]
fn board_manager_rechecks_both_generations_and_never_uses_an_unapproved_ticket() {
    for changed in [None, Some(0), Some(1)] {
        let (_dir, store, config) = board_setup();
        let plan = store.board_plan(&config, None, &BTreeMap::new()).unwrap();
        let reg = store
            .agent_register(
                "p",
                "boss",
                Some("session"),
                vec!["manager".into()],
                vec![],
                None,
            )
            .unwrap();
        store.remember_local("p", &reg).unwrap();
        let project = store.project_dir("p").unwrap();
        if let Some(idx) = changed {
            let _lock = acquire_lock(&project).unwrap();
            let mut data = store.load_tasks(&project, "p").unwrap();
            data.tasks[idx].description.push_str("same timestamp");
            project_work::save(&project, &mut data).unwrap();
        }
        let skip = HashSet::new();
        let mut filter = plan::PickupFilter::new(&skip, None).for_runner(&reg);
        filter.board = Some(&plan);
        let take = serde_json::from_value(json!({"operation":"take","id":1})).unwrap();
        let receipt =
            store.work_filtered("p", "boss", "session", take, &mut filter, Capture::Current);
        if changed == Some(0) {
            assert!(receipt.is_err());
            assert_eq!(store.task_get("p", 1).unwrap().task.status, Status::Pending);
            continue;
        }
        receipt.unwrap().unwrap();
        let manager = store.bind_dispatch(config, None).unwrap();
        let start = || store.start_board_job(&manager, &plan, &plan.steps[0], "abc", None);
        assert!(
            store
                .start_board_job(&manager, &plan, &plan.steps[1], "abc", None)
                .is_err()
        );
        if changed == Some(1) {
            assert!(start().is_err());
            assert!(store.jobs("p").unwrap().is_empty());
        } else {
            let job = start().unwrap();
            assert_eq!(job.task_id, 2);
            assert!(
                store
                    .next_dispatch(manager.config.clone())
                    .unwrap()
                    .is_none()
            );
            assert!(start().is_err());
            assert!(pickup(&store, &job).unwrap().is_some());
        }
    }
}

#[test]
fn board_manager_requires_explicit_roles_and_a_closed_selection() {
    let (_dir, s, mut config) = board_setup();
    s.task_create_with_parent(
        "p",
        "general",
        "",
        Some("pending"),
        None,
        None,
        Some(vec![4]),
        Some("general"),
        Some(1),
    )
    .unwrap();
    config.tasks.push(6);
    let default = s.board_plan(&config, None, &BTreeMap::new()).unwrap();
    assert!(default.steps[3].profile.is_none());
    assert_eq!(
        json!(default.steps[3])["role_options"],
        json!(["development"])
    );
    for (id, kind) in [
        (2, WorkType::Development),
        (6, WorkType::Testing),
        (3, WorkType::Development),
    ] {
        assert!(
            s.board_plan(&config, None, &BTreeMap::from([(id, kind)]))
                .is_err()
        );
    }
    let mut plan = s
        .board_plan(&config, None, &BTreeMap::from([(6, WorkType::Development)]))
        .unwrap();
    assert_eq!(plan.order, [0, 1, 3]);
    for ids in [&[6][..], &[2], &[4, 4], &[4, 5], &[3]] {
        assert!(!plan.select(ids));
    }
    assert!(plan.select(&[6, 4]));
    assert!(plan.same_selection(&[4, 6]));
    assert!(!plan.same_selection(&[4, 4]));
    assert!(!plan.same_selection(&[6]));
    assert_eq!(
        s.task_get("p", 6).unwrap().task.work_type,
        WorkType::General
    );
    assert!(s.jobs("p").unwrap().is_empty());
}

fn board_chain() -> (tempfile::TempDir, Store, Manager, BoardPlan) {
    let (dir, s, mut config) = board_setup();
    s.set_team_budget("p", Some(20)).unwrap();
    s.task_create_with_parent(
        "p",
        "last",
        "",
        Some("pending"),
        None,
        None,
        Some(vec![4]),
        Some("development"),
        Some(1),
    )
    .unwrap();
    config.tasks.push(6);
    let mut plan = s.board_plan(&config, Some(1), &BTreeMap::new()).unwrap();
    assert!(plan.select(&[4, 6]));
    let reg = s
        .agent_register(
            "p",
            "boss",
            Some("session"),
            vec!["manager".into()],
            vec![],
            None,
        )
        .unwrap();
    s.remember_local("p", &reg).unwrap();
    let take = serde_json::from_value(json!({"operation":"take","id":1})).unwrap();
    s.agent_work("p", "boss", "session", take).unwrap().unwrap();
    let manager = s.bind_dispatch(config, None).unwrap();
    (dir, s, manager, plan)
}

fn deliver_step(s: &Store, ticket: &Ticket) {
    let attempt = pickup(s, ticket).unwrap().unwrap().attempt;
    let skip = HashSet::new();
    let mut filter = plan::PickupFilter::new(&skip, None);
    filter.ticket = Some(ticket);
    let done = WorkAction::Finish {
        id: ticket.task_id,
        attempt,
        result: "saved".into(),
    };
    s.work_filtered(
        "p",
        "dev",
        "worker",
        done,
        &mut filter,
        Capture::Delivery(None, None),
    )
    .unwrap()
    .unwrap();
    s.agent_deregister("p", "dev", "worker").unwrap();
}

fn edit_first(s: &Store, change: impl FnOnce(&mut Task)) {
    let project = s.project_dir("p").unwrap();
    let _lock = acquire_lock(&project).unwrap();
    let mut data = s.load_tasks(&project, "p").unwrap();
    change(&mut data.tasks[1]);
    project_work::save(&project, &mut data).unwrap();
}

#[test]
fn board_manager_accepts_only_the_recorded_delivery_from_this_run() {
    for change in ["edited", "reopened", "deleted", "budget", "none"] {
        let (_dir, s, m, plan) = board_chain();
        let start = |i: usize, run: &str| s.start_board_job(&m, &plan, &plan.steps[i], run, None);
        assert!(
            s.start_board_job(&m, &plan, &plan.steps[0], "r", Some(Instant::now()))
                .is_err()
        );
        assert!(start(1, "r").is_err());
        let first = start(0, "r").unwrap();
        deliver_step(&s, &first);
        if change == "edited" {
            edit_first(&s, |t| t.result.push('!'));
        }
        assert_eq!(
            s.finish_dispatch(&first, None).unwrap()["state"],
            "completed"
        );
        assert!(start(1, "other").is_err());
        if change == "reopened" {
            edit_first(&s, |t| t.status = Status::Pending);
            edit_first(&s, |t| t.status = Status::Completed);
        } else if change == "deleted" {
            edit_first(&s, |t| t.status = Status::Deleted);
        } else if change == "budget" {
            s.set_team_budget("p", Some(9)).unwrap();
        }
        if change != "none" {
            assert!(start(1, "r").is_err());
            assert_eq!(s.jobs("p").unwrap().len(), 1);
            continue;
        }
        let second = start(1, "r").unwrap();
        assert!(start(1, "r").is_err());
        deliver_step(&s, &second);
        s.finish_dispatch(&second, None).unwrap();
        let history = s.board_history(&m.config).unwrap().unwrap();
        assert_eq!(
            history,
            json!([{"id":2,"state":"completed"},{"id":4,"state":"completed"}])
        );
        edit_first(&s, |t| t.result.push('!'));
        assert!(start(3, "r").is_err(), "transitive revision changed");
    }
}

#[test]
fn board_manager_excludes_cycles_external_waits_deleted_inputs_and_handoffs() {
    let (dir, s, config) = board_setup();
    for dep in [3, 4] {
        edit_first(&s, |t| t.blocked_by = vec![dep]);
        let mut plan = s.board_plan(&config, None, &BTreeMap::new()).unwrap();
        assert!(plan.order.is_empty());
        assert!(!plan.select(&[2, 4]));
    }
    edit_first(&s, |t| t.blocked_by.clear());
    let path = dir.path().join("dispatch.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    policy["profiles"]["dev"]["handoff_to"] = "testing".into();
    fs::write(&path, policy.to_string()).unwrap();
    let handoff = Config::load(&path).unwrap();
    let mut plan = s.board_plan(&handoff, None, &BTreeMap::new()).unwrap();
    assert_eq!(plan.order, [0]);
    assert!(!plan.select(&[4]));
    edit_first(&s, |t| t.status = Status::Deleted);
    assert!(
        !s.board_plan(&config, None, &BTreeMap::new())
            .unwrap()
            .ready()
    );
}

#[test]
fn board_manager_checks_dependencies_again_at_claim_and_at_budget_hold() {
    for before_pickup in [true, false] {
        let (_dir, s, m, plan) = board_chain();
        let start = |i: usize| {
            s.start_board_job(&m, &plan, &plan.steps[i], "r", None)
                .unwrap()
        };
        let first = start(0);
        deliver_step(&s, &first);
        s.finish_dispatch(&first, None).unwrap();
        let next = start(1);
        if before_pickup {
            edit_first(&s, |t| t.status = Status::Deleted);
            assert!(pickup(&s, &next).is_err());
        } else {
            let attempt = pickup(&s, &next).unwrap().unwrap().attempt;
            edit_first(&s, |t| t.result.push('!'));
            let worker = Worker {
                agent: "dev".into(),
                session: "worker".into(),
                attempt,
            };
            let slot =
                journal::Journal::create(&s, "p", 4, &worker, "runner-2".into(), "m").unwrap();
            assert!(
                s.reserve_call(
                    "p",
                    worker,
                    4,
                    "runner-2".into(),
                    Some(10),
                    Some((&slot.call, Some(&next)))
                )
                .is_err()
            );
        }
        let data = s.load_tasks(&s.project_dir("p").unwrap(), "p").unwrap();
        assert!(!has_runner_call(&data, 4));
        assert!(data.work.budget.reservations().next().is_none());
        if before_pickup {
            assert!(!data.work.assignments.contains_key(&4));
        }
    }
}

#[test]
fn concurrent_idempotent_intents_and_cancellation() {
    let (_dir, s, m) = setup(false);
    let answers = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| s.enqueue(&m, 2, "dev", "same").unwrap()))
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    let job = &answers[0];
    assert!(answers.iter().all(|answer| answer == job));
    assert_eq!(job["state"], "queued");
    assert_eq!(s.jobs("p").unwrap().len(), 1);
    assert!(s.enqueue(&m, 2, "dev", "different").is_err());
    assert!(s.enqueue(&m, 3, "dev", "same").is_err());
    let id = job["dispatch_id"].as_str();
    assert_eq!(
        s.dispatch_status(&m, id, true).unwrap()["state"],
        "cancelled"
    );
    assert!(s.next_dispatch(m.config.clone()).unwrap().is_none());
    assert_eq!(
        s.enqueue(&m, 2, "dev", "same").unwrap()["state"],
        "cancelled"
    );
    assert_eq!(s.task_get("p", 2).unwrap().task.status, Status::Pending);
}

#[test]
fn enforces_scope_budget_dependencies_and_role_before_pickup() {
    for parent in [false, true] {
        let (_dir, s, m) = setup(parent);
        for id in [1, 3, 4, 5] {
            assert!(s.enqueue(&m, id, "dev", "one").is_err());
        }
        assert!(s.enqueue(&m, 2, "boss", "one").is_err());
        assert!(s.enqueue(&m, 2, "dev", "../agent").is_err());
        if parent {
            // A project cannot enable a new budget while the parent is claimed.
            assert_eq!(s.enqueue(&m, 2, "dev", "one").unwrap()["state"], "queued");
            continue;
        }
        s.set_team_budget("p", Some(9)).unwrap();
        assert!(s.enqueue(&m, 2, "dev", "one").is_err());
        s.set_team_budget("p", Some(10)).unwrap();
        s.enqueue(&m, 2, "dev", "one").unwrap();
        s.set_team_budget("p", Some(9)).unwrap();
        assert!(s.next_dispatch(m.config.clone()).unwrap().is_none());
        assert_eq!(s.enqueue(&m, 2, "dev", "one").unwrap()["state"], "failed");
    }
}

#[test]
fn manager_replacement_does_not_inherit_intents_even_with_same_session_id() {
    let (_dir, s, m) = setup(true);
    s.enqueue(&m, 2, "dev", "one").unwrap();
    s.agent_deregister("p", "boss", "session").unwrap();
    let replacement = s
        .agent_register(
            "p",
            "boss",
            Some("session"),
            vec!["manager".into()],
            vec![],
            None,
        )
        .unwrap();
    s.remember_local("p", &replacement).unwrap();
    assert!(s.dispatch_status(&m, None, false).is_err());
    assert!(s.next_dispatch(m.config.clone()).unwrap().is_none());
    assert!(s.jobs("p").unwrap()[0].state == State::Failed);
}

fn pickup(store: &Store, ticket: &Ticket) -> Result<Option<Receipt>> {
    let reg = store.agent_register(
        "p",
        "dev",
        Some("worker"),
        vec!["developer".into()],
        vec![],
        None,
    )?;
    let skip = HashSet::new();
    let mut filter = plan::PickupFilter::new(&skip, None).for_runner(&reg);
    filter.ticket = Some(ticket);
    let take = serde_json::from_value(json!({"operation":"take","id":ticket.task_id})).unwrap();
    store.work_filtered("p", "dev", "worker", take, &mut filter, Capture::Current)
}

#[test]
fn pickup_revalidates_task_and_cancellation_under_project_lock() {
    for cancel in [false, true] {
        let (_dir, s, m) = setup(false);
        s.enqueue(&m, 2, "dev", "one").unwrap();
        let ticket = s.next_dispatch(m.config.clone()).unwrap().unwrap();
        if cancel {
            s.dispatch_status(&m, Some(&ticket.id), true).unwrap();
        } else {
            let dir = s.project_dir("p").unwrap();
            let _lock = acquire_lock(&dir).unwrap();
            let mut data = s.load_tasks(&dir, "p").unwrap();
            data.tasks[1].subject = "changed in the same timestamp".into();
            project_work::save(&dir, &mut data).unwrap();
        }
        assert!(pickup(&s, &ticket).is_err());
        assert_eq!(s.task_get("p", 2).unwrap().task.status, Status::Pending);
        let receipt = s.finish_dispatch(&ticket, None).unwrap();
        assert_eq!(
            receipt["state"],
            if cancel { "cancelled" } else { "failed" }
        );
    }
}

#[test]
fn interrupted_worker_is_not_replayed_or_mistaken_for_success() {
    let (_dir, s, m) = setup(false);
    let guard = s.dispatch_lock("p").unwrap();
    assert!(s.dispatch_lock("p").is_err());
    s.enqueue(&m, 2, "dev", "one").unwrap();
    let ticket = s.next_dispatch(m.config.clone()).unwrap().unwrap();
    assert_eq!(pickup(&s, &ticket).unwrap().unwrap().attempt, 1);
    drop(guard);
    let _next = s.dispatch_lock("p").unwrap();
    s.recover_dispatches("p").unwrap();
    assert!(s.next_dispatch(m.config.clone()).unwrap().is_none());
    assert_eq!(
        s.enqueue(&m, 2, "dev", "one").unwrap()["state"],
        "needs_review"
    );
}

#[test]
fn a_new_profile_cannot_read_or_cancel_jobs_from_another_scope() {
    let (dir, s, m) = setup(false);
    let response = s.enqueue(&m, 2, "dev", "one").unwrap();
    let file = dir.path().join("dispatch.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    policy["tasks"] = json!([3]);
    fs::write(&file, policy.to_string()).unwrap();
    let other = s.bind_dispatch(Config::load(&file).unwrap(), None).unwrap();
    assert!(
        s.dispatch_status(&other, response["dispatch_id"].as_str(), true)
            .is_err()
    );
    assert_eq!(
        s.dispatch_status(&other, None, false).unwrap()["recent"],
        json!([])
    );
    assert!(s.next_dispatch(other.config).unwrap().is_none());
    assert_eq!(s.enqueue(&m, 2, "dev", "one").unwrap()["state"], "failed");
}

#[test]
fn manager_loss_after_claim_prevents_budget_admission() {
    let (_dir, s, m) = setup(true);
    s.enqueue(&m, 2, "dev", "one").unwrap();
    let ticket = s.next_dispatch(m.config.clone()).unwrap().unwrap();
    let receipt = pickup(&s, &ticket).unwrap().unwrap();
    let worker = Worker {
        agent: "dev".into(),
        session: "worker".into(),
        attempt: receipt.attempt,
    };
    let slot = journal::Journal::create(&s, "p", 2, &worker, "runner-1".into(), "m").unwrap();
    s.agent_deregister("p", "boss", "session").unwrap();
    let result = s.reserve_call(
        "p",
        worker,
        2,
        "runner-1".into(),
        Some(10),
        Some((&slot.call, Some(&ticket))),
    );
    assert!(result.is_err());
    let data = s.load_tasks(&s.project_dir("p").unwrap(), "p").unwrap();
    assert!(!has_runner_call(&data, 2));
    assert!(data.work.budget.reservations().next().is_none());
}

// #107: a torn or unreadable dispatch journal is not proof of cancellation.
// Only an authoritative read showing the job no longer running counts.
#[test]
fn transient_journal_reads_are_not_cancellation_but_real_cancel_is() {
    let (_dir, s, m) = setup(false);
    s.enqueue(&m, 2, "dev", "one").unwrap();
    let ticket = s.next_dispatch(m.config.clone()).unwrap().unwrap();
    let receipt = pickup(&s, &ticket).unwrap().unwrap();
    assert!(!s.dispatch_cancelled(&ticket, receipt.attempt));
    let journal = s.local_dir("p").unwrap().join("dispatch.json");
    let good = fs::read(&journal).unwrap();
    // A read racing the atomic replace can see torn JSON.
    fs::write(&journal, b"{\"jobs\": [torn").unwrap();
    assert!(s.jobs("p").is_err());
    assert!(!s.dispatch_cancelled(&ticket, receipt.attempt));
    fs::write(&journal, &good).unwrap();
    assert!(!s.dispatch_cancelled(&ticket, receipt.attempt));
    // A real cancellation still interrupts the attempt.
    s.dispatch_status(&m, Some(&ticket.id), true).unwrap();
    assert!(s.dispatch_cancelled(&ticket, receipt.attempt));
    // A stale attempt number is no longer current either.
    assert!(s.dispatch_cancelled(&ticket, receipt.attempt + 1));
}

#[cfg(windows)]
#[test]
fn sharing_violation_on_the_journal_is_not_cancellation() {
    use std::os::windows::fs::OpenOptionsExt;
    let (_dir, s, m) = setup(false);
    s.enqueue(&m, 2, "dev", "one").unwrap();
    let ticket = s.next_dispatch(m.config.clone()).unwrap().unwrap();
    let receipt = pickup(&s, &ticket).unwrap().unwrap();
    let journal = s.local_dir("p").unwrap().join("dispatch.json");
    // No sharing: every concurrent fs::read fails with a sharing violation,
    // exactly the transient Io the MoveFileExW replace window produces.
    let hold = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&journal)
        .unwrap();
    assert!(matches!(s.jobs("p"), Err(StoreError::Io(_))));
    assert!(!s.dispatch_cancelled(&ticket, receipt.attempt));
    drop(hold);
    assert!(!s.dispatch_cancelled(&ticket, receipt.attempt));
}

// #113: the daemon's lock-free probe tolerates the same transient journal I/O
// as #107's dispatch_cancelled — a probe error is "nothing ready this poll",
// not a daemon exit. Once the journal is readable the queued job is picked up.
#[cfg(windows)]
#[test]
fn sharing_violation_on_the_journal_does_not_kill_the_dispatch_probe() {
    use std::os::windows::fs::OpenOptionsExt;
    let (_dir, s, m) = setup(false);
    s.enqueue(&m, 2, "dev", "one").unwrap();
    let journal = s.local_dir("p").unwrap().join("dispatch.json");
    let hold = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&journal)
        .unwrap();
    assert!(matches!(s.jobs("p"), Err(StoreError::Io(_))));
    assert!(s.next_dispatch(m.config.clone()).unwrap().is_none());
    drop(hold);
    let ticket = s.next_dispatch(m.config.clone()).unwrap().unwrap();
    assert_eq!(ticket.task_id, 2);
}

// #113: a torn journal is "nothing ready" for the lock-free probe, but the
// authoritative read under the project lock still reports real corruption.
#[test]
fn a_corrupt_journal_still_errors_under_the_project_lock() {
    let (_dir, s, m) = setup(false);
    s.enqueue(&m, 2, "dev", "one").unwrap();
    let journal = s.local_dir("p").unwrap().join("dispatch.json");
    let good = fs::read(&journal).unwrap();
    fs::write(&journal, b"{\"jobs\": [torn").unwrap();
    // The probe cannot prove readiness from a torn read; it reports nothing.
    assert!(s.next_dispatch(m.config.clone()).unwrap().is_none());
    fs::write(&journal, &good).unwrap();
    // Restore a queued job, then corrupt the journal while a poll is blocked
    // on the project lock: the authoritative read under the lock must error.
    let dir = s.project_dir("p").unwrap();
    let lock = acquire_lock(&dir).unwrap();
    let probe = std::thread::scope(|scope| {
        let handle = scope.spawn(|| s.next_dispatch(m.config.clone()));
        // Let the poll pass the lock-free probe and block on the project lock.
        std::thread::sleep(std::time::Duration::from_millis(500));
        fs::write(&journal, b"{\"jobs\": [torn").unwrap();
        drop(lock);
        handle.join().unwrap()
    });
    assert!(matches!(probe, Err(StoreError::Workflow(message))
        if message.contains("invalid local dispatch journal")));
}
