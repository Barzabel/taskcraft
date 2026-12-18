//! Relation of a claim to the registry, independent of lease expiry or process health.
use super::*;

// Placement also checks an unfinished attempt after a manual change. Only
// a matching claim can establish ownership or attribute an active session.
pub(super) fn open_attempt<'a>(data: &'a TasksFile, task: &'a Task) -> Option<(&'a str, bool)> {
    if let Some(flow) = &task.workflow {
        let a = flow.attempts.last().filter(|a| a.outcome.is_none())?;
        let matches = task.status == Status::InProgress
            && a.work_type == task.work_type
            && task.claimed_by.as_ref() == Some(&a.agent);
        Some((&a.session, matches))
    } else {
        let a = data
            .work
            .assignments
            .get(&task.id)?
            .last()
            .filter(|a| a.outcome.is_none())?;
        Some((&a.session, a.matches_claim(task)))
    }
}

pub(super) fn claim_session<'a>(data: &'a TasksFile, task: &'a Task) -> Option<&'a str> {
    let (session, matches) = open_attempt(data, task)?;
    matches.then_some(session)
}

pub(super) fn binding(
    data: &TasksFile,
    agents: &AgentsFile,
    task: &Task,
    ts: &str,
) -> &'static str {
    let Some(session) = claim_session(data, task) else {
        return "unbound";
    };
    match agents
        .agents
        .iter()
        .find(|reg| Some(&reg.agent_id) == task.claimed_by.as_ref())
    {
        None => "missing",
        Some(reg) if reg.session_id != session => "replaced",
        Some(reg)
            if task.workflow.is_none()
                && data
                    .work
                    .assignments
                    .get(&task.id)
                    .and_then(|h| h.last())
                    .is_some_and(|a| !a.belongs_to(reg)) =>
        {
            "replaced"
        }
        Some(reg) if registration_expired(reg, ts) => "expired",
        Some(_) => "current",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, Store) {
        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path());
        store.project_create("p").unwrap();
        store
            .agent_register(
                "p",
                "dev",
                Some("original-session"),
                vec!["developer".into()],
                vec![],
                None,
            )
            .unwrap();
        for subject in ["ordinary", "verified", "legacy", "available"] {
            store
                .task_create("p", subject, "", Some("pending"), None, None, None)
                .unwrap();
        }
        store
            .agent_work(
                "p",
                "dev",
                "original-session",
                WorkAction::Take {
                    id: Some(1),
                    any_owner: false,
                    balanced: false,
                    accept_offers: false,
                    lease_ttl: None,
                    context_chars: None,
                    max_handoffs: None,
                },
            )
            .unwrap()
            .unwrap();
        store
            .task_workflow(
                "p",
                2,
                WorkflowAction::Start {
                    expected: "ok".into(),
                },
            )
            .unwrap();
        store
            .task_claim_with_session("p", 2, "dev", true, None, Some("original-session"))
            .unwrap();
        store.task_claim("p", 3, "dev", true, None).unwrap();
        (root, store)
    }

    fn check(store: &Store, expected: &str, expired: bool) {
        let status = store.team_status("p", None).unwrap();
        let queue = &status["queue"];
        for index in 0..2usize {
            assert_eq!(queue[index]["session_binding"], expected);
            assert_eq!(queue[index]["lease_expired"], expired);
        }
        assert_eq!(queue[2]["session_binding"], "unbound");
        assert_eq!(queue[2]["lease_expired"], false);
        assert!(queue[3].get("session_binding").is_none());
        assert!(queue[3].get("lease_expired").is_none());
        for secret in ["original-session", "new-session", "session_id"] {
            assert!(!status.to_string().contains(secret));
        }
    }

    #[test]
    fn replacing_registration_does_not_adopt_claims() {
        let (_root, store) = setup();
        check(&store, "current", false);
        store.agent_drain("p", "dev", "original-session").unwrap();
        check(&store, "current", false);
        store
            .agent_deregister("p", "dev", "original-session")
            .unwrap();
        check(&store, "missing", false);
        store
            .agent_register(
                "p",
                "dev",
                Some("new-session"),
                vec!["developer".into()],
                vec![],
                None,
            )
            .unwrap();
        assert!(matches!(
            store.agent_heartbeat("p", "dev", "original-session", None, None),
            Err(StoreError::AgentSessionMismatch(_))
        ));
        check(&store, "replaced", false);
    }

    #[test]
    fn legacy_reclaim_by_same_name_cannot_reuse_closed_attempt() {
        let (root, store) = setup();
        let dir = root.path().join("p");
        let mut data = store.load_tasks(&dir, "p").unwrap();
        data.tasks[0].lease_until = Some(now());
        project_work::save(&dir, &mut data).unwrap();
        store.task_claim("p", 1, "dev", true, None).unwrap();
        let status = store.team_status("p", None).unwrap();
        assert_eq!(status["queue"][0]["session_binding"], "unbound");
        assert_eq!(status["queue"][0]["lease_expired"], false);
    }

    #[test]
    fn independent_expiry_on_the_deadline() {
        let (root, store) = setup();
        let dir = root.path().join("p");
        let mut data = store.load_tasks(&dir, "p").unwrap();
        let mut agents = store.load_agents(&dir, "p").unwrap();
        let ts = now();
        let reg = &mut agents.agents[0];
        let original = std::mem::replace(&mut reg.registration_expires_at, ts.clone());
        assert_eq!(binding(&data, &agents, &data.tasks[0], &ts), "expired");
        write_json_atomic(&dir, "agents.json", &agents).unwrap();
        assert!(matches!(
            store.agent_heartbeat("p", "dev", "original-session", None, None),
            Err(StoreError::AgentSessionExpired(_))
        ));
        check(&store, "expired", false);
        agents.agents[0].registration_expires_at = original;
        write_json_atomic(&dir, "agents.json", &agents).unwrap();
        for task in &mut data.tasks[..2] {
            task.lease_until = Some(ts.clone());
            assert!(lease_expired(task, &ts));
        }
        project_work::save(&dir, &mut data).unwrap();
        store
            .agent_heartbeat("p", "dev", "original-session", None, None)
            .unwrap();
        check(&store, "current", true);
    }
}
