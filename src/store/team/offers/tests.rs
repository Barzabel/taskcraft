use super::*;

fn setup() -> (TasksFile, AgentsFile, String) {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path());
    store.project_create("p").unwrap();
    store
        .agent_register(
            "p",
            "dev",
            Some("session"),
            vec!["developer".into()],
            vec![],
            None,
        )
        .unwrap();
    for name in ["parent", "first", "second"] {
        store
            .task_create(
                "p",
                name,
                "",
                Some("pending"),
                None,
                Some("dev".into()),
                None,
            )
            .unwrap();
    }
    let take = serde_json::from_value(json!({"operation":"take","id":1})).unwrap();
    store
        .agent_work("p", "dev", "session", take)
        .unwrap()
        .unwrap();
    let dir = root.path().join("p");
    let mut data = store.load_tasks(&dir, "p").unwrap();
    data.work.parents.extend([(2, 1), (3, 1)]);
    (data, store.load_agents(&dir, "p").unwrap(), now())
}

#[test]
fn replace_and_withdraw_are_atomic_and_idempotent() {
    let (mut data, agents, ts) = setup();
    let put = |data: &mut TasksFile, children: &[u64], cap: Option<&str>| {
        publish(data, &agents, &agents.agents[0], &ts, 1, 1, children, cap)
    };
    assert!(put(&mut data, &[3, 2], Some("rust")).unwrap());
    assert!(!put(&mut data, &[2, 3], Some("rust")).unwrap());
    let published = open(&data, &agents, &ts);
    assert_eq!(published.len(), 2);
    assert_eq!(
        published[&2],
        Delegation {
            parent: 1,
            attempt: 1,
            agent: "dev".into(),
            capability: Some("rust".into())
        }
    );
    for ids in [&[2, 2][..], &[2, 99], &[1], &[2; 17]] {
        assert!(put(&mut data, ids, None).is_err());
    }
    assert!(put(&mut data, &[], Some("rust")).is_err());
    assert!(put(&mut data, &[2], Some("invalid space")).is_err());
    assert_eq!(open(&data, &agents, &ts), published);
    assert!(put(&mut data, &[2], None).unwrap());
    assert_eq!(open(&data, &agents, &ts).len(), 1);
    assert!(put(&mut data, &[], None).unwrap());
    assert!(!put(&mut data, &[], None).unwrap());
    assert!(open(&data, &agents, &ts).is_empty());
}

#[test]
fn holder_and_registration_must_still_match_the_exact_attempt() {
    let (mut data, mut agents, ts) = setup();
    let reg = agents.agents[0].clone();
    assert!(publish(&mut data, &agents, &reg, &ts, 1, 2, &[2], None).is_err());
    publish(&mut data, &agents, &reg, &ts, 1, 1, &[2], None).unwrap();
    let expired = data.tasks[0].lease_until.clone().unwrap();
    assert!(open(&data, &agents, &expired).is_empty());
    assert!(publish(&mut data, &agents, &reg, &expired, 1, 1, &[2], None).is_err());
    agents.agents[0].session_id = "replacement".into();
    assert!(open(&data, &agents, &ts).is_empty());
    assert!(publish(&mut data, &agents, &reg, &ts, 1, 1, &[2], None).is_err());
    agents.agents[0] = reg.clone();
    agents.agents[0].state = AgentState::Draining;
    assert!(open(&data, &agents, &ts).is_empty());
    agents.agents[0] = reg.clone();
    agents.agents[0].registration_expires_at = ts.clone();
    assert!(open(&data, &agents, &ts).is_empty());
    agents.agents[0] = reg;
    data.tasks[0].owner = Some("someone-else".into());
    assert!(open(&data, &agents, &ts).is_empty());
}

#[test]
fn saved_changes_revoke_only_the_changed_leaf_even_after_an_undo() {
    let (mut data, agents, ts) = setup();
    for change in ["text", "owner", "sources", "parent", "nested", "blocked"] {
        publish(
            &mut data,
            &agents,
            &agents.agents[0],
            &ts,
            1,
            1,
            &[2, 3],
            None,
        )
        .unwrap();
        let first = data.tasks[1].clone();
        match change {
            "text" => data.tasks[1].description.push_str("new scope"),
            "owner" => data.tasks[1].owner = None,
            "sources" => data.work.sources.entry(2).or_default().revision = 1,
            "parent" => {
                data.work.parents.remove(&2);
            }
            "nested" => {
                data.work.parents.insert(3, 2);
            }
            "blocked" => data.tasks[1].blocked_by.push(1),
            _ => unreachable!(),
        }
        assert!(!open(&data, &agents, &ts).contains_key(&2));
        prune(&mut data);
        data.tasks[1] = first;
        data.work.sources.remove(&2);
        data.work.parents.extend([(2, 1), (3, 1)]);
        let visible = open(&data, &agents, &ts);
        assert!(!visible.contains_key(&2), "{change}");
        assert_eq!(visible.contains_key(&3), change != "nested");
    }
}

#[test]
fn neither_claims_nor_review_or_recurring_work_can_be_offered() {
    let (mut data, agents, ts) = setup();
    let original = data.tasks[1].clone();
    let reject = |data: &mut TasksFile| {
        assert!(publish(data, &agents, &agents.agents[0], &ts, 1, 1, &[2], None).is_err())
    };
    for work_type in [
        WorkType::Testing,
        WorkType::Acceptance,
        WorkType::Coordination,
    ] {
        data.tasks[1].work_type = work_type;
        reject(&mut data);
    }
    data.tasks[1] = original.clone();
    data.tasks[1].claimed_by = Some("dev".into());
    data.tasks[1].lease_until = Some(ts.clone());
    reject(&mut data);
    data.tasks[1] = original.clone();
    data.tasks[1].reviewer = Some("reviewer".into());
    reject(&mut data);
    data.tasks[1] = original;
    data.tasks[1].recurring_from = Some(1);
    reject(&mut data);
}
