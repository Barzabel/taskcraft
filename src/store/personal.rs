//! Direct work by the local board user. No registration or lease is created.
use super::*;

const LOCAL_OWNER: &str = "Я";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Take,
    Finish,
    Reopen,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalAction {
    pub action: Action,
    pub expected_status: Status,
    // An unassigned card must be explicitly acknowledged with JSON null.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub expected_owner: Option<String>,
    pub expected_updated_at: String,
    pub expected_result: String,
    pub result: Option<String>,
}

/// The UI sends the exact result the person saw. A timestamp alone can match
/// different changes in the same second. Old clients still check status under lock.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Completion {
    result: String,
    updated_at: String,
    revision: Option<String>,
}

impl Completion {
    pub(super) fn matches(&self, task: &Task) -> bool {
        self.updated_at == task.updated_at
            && self.result == task.result
            && self.revision.as_deref()
                == task
                    .workflow
                    .as_ref()
                    .and_then(|flow| flow.candidate.as_ref())
                    .map(|candidate| candidate.revision.as_str())
    }
}

impl Store {
    pub fn personal_work(
        &self,
        project: &str,
        id: u64,
        request: PersonalAction,
    ) -> Result<TaskView> {
        if request.action != Action::Finish && request.result.is_some() {
            return Err(StoreError::InvalidProcess(
                "Результат можно указать только при завершении задачи.".into(),
            ));
        }
        self.change_board_status(project, id, |data, task| request.apply(data, task))
    }
}

impl PersonalAction {
    fn apply(self, data: &TasksFile, task: &mut Task) -> Result<()> {
        let changed = || StoreError::Workflow("Задача изменилась. Откройте её заново.".into());
        // Timestamps have second precision. Compare the fields we can replace too.
        if task.updated_at != self.expected_updated_at
            || task.status != self.expected_status
            || task.owner != self.expected_owner
            || task.result != self.expected_result
        {
            return Err(changed());
        }
        check_execution(data, task)?;

        let mine = task.owner.as_deref() == Some(LOCAL_OWNER);
        match self.action {
            Action::Take => {
                // The standard recurrence generator carries the owner's name forward.
                let next_cycle = task.status == Status::Pending
                    && mine
                    && task.recurring_from.is_some()
                    && task.result.is_empty();
                if !matches!(task.status, Status::Backlog | Status::Pending)
                    || (task.owner.is_some() && !next_cycle)
                {
                    return Err(changed());
                }
                task.owner = Some(LOCAL_OWNER.into());
                task.status = Status::InProgress;
            }
            Action::Finish if mine && task.status == Status::InProgress => {
                if let Some(result) = self.result.filter(|s| !s.trim().is_empty()) {
                    // #108: the UI "Завершить" path carries the same result cap.
                    check_text_bytes("result", &result, MAX_TASK_TEXT_BYTES)?;
                    task.result = result;
                }
                task.status = Status::Completed;
            }
            Action::Reopen if mine && task.status == Status::Completed => {
                task.status = Status::InProgress;
            }
            _ => return Err(changed()),
        }
        Ok(())
    }
}

fn check_execution(data: &TasksFile, task: &Task) -> Result<()> {
    // The owner is a display name. Check all independent execution records,
    // including expired claims and finished attempts whose claim was cleared.
    if task.work_type != WorkType::General
        || task.workflow.is_some()
        || task.reviewer.is_some()
        || task.pr_watch.is_some()
        || task.claimed_by.is_some()
        || task.claimed_at.is_some()
        || task.lease_until.is_some()
        || data
            .work
            .assignments
            .get(&task.id)
            .is_some_and(|a| !a.is_empty())
    {
        return Err(StoreError::Workflow(
            "Задачу ведёт команда или для неё предусмотрена отдельная проверка.".into(),
        ));
    }
    if !blockers_done(&data.tasks, task) {
        return Err(StoreError::Workflow(
            "Сначала завершите задачи, от которых зависит эта.".into(),
        ));
    }
    if data
        .work
        .unanswered()
        .any(|(_, task_id, _, _)| task_id == task.id)
        || data
            .work
            .undecided_versions()
            .any(|(task_id, _, _)| task_id == task.id)
    {
        return Err(StoreError::Workflow(
            "Сначала ответьте на открытые вопросы и проверьте материалы задачи.".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;
    use serde_json::json;

    fn setup(status: &str) -> (tempfile::TempDir, Store, Task) {
        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path());
        store.project_create("p").unwrap();
        let card = store
            .task_create(
                "p",
                "Подготовить макет",
                "Уточнить шрифт",
                Some(status),
                None,
                None,
                None,
            )
            .unwrap();
        (root, store, card.task)
    }

    fn request(t: &Task, action: Action) -> PersonalAction {
        PersonalAction {
            action,
            expected_status: t.status,
            expected_owner: t.owner.clone(),
            expected_updated_at: t.updated_at.clone(),
            expected_result: t.result.clone(),
            result: None,
        }
    }

    fn apply(s: &Store, t: &Task, action: Action) -> Task {
        s.personal_work("p", t.id, request(t, action)).unwrap().task
    }

    fn refuse(s: &Store, id: u64, req: PersonalAction) {
        let path = s.project_dir("p").unwrap().join("tasks.json");
        let before = fs::read(&path).unwrap();
        let err = s.personal_work("p", id, req).unwrap_err();
        assert!(matches!(err, StoreError::Workflow(_)), "{err}");
        assert_eq!(before, fs::read(path).unwrap());
    }

    #[test]
    fn wire_requires_the_full_snapshot_and_rejects_unexpected_writes() {
        let payload = json!({
            "action":"take", "expected_status":"backlog", "expected_owner":null,
            "expected_updated_at":"2026-01-02T03:04:05Z", "expected_result":""
        });
        let parse = serde_json::from_value::<PersonalAction>;
        assert_eq!(parse(payload.clone()).unwrap().action, Take);
        for key in [
            "action",
            "expected_status",
            "expected_owner",
            "expected_updated_at",
            "expected_result",
        ] {
            let mut missing = payload.clone();
            missing.as_object_mut().unwrap().remove(key);
            assert!(parse(missing).is_err(), "{key}");
        }
        for (key, value) in [
            ("owner", json!("Я")),
            ("human_accepted", json!(true)),
            ("action", json!("approve")),
        ] {
            let mut malformed = payload.clone();
            malformed[key] = value;
            assert!(parse(malformed).is_err(), "{key}");
        }
        let (_root, store, t) = setup("backlog");
        let mut req = request(&t, Take);
        req.result = Some("подмена".into());
        assert!(matches!(
            store.personal_work("p", 1, req),
            Err(StoreError::InvalidProcess(_))
        ));
        assert_eq!(store.task_get("p", 1).unwrap().task, t);
    }

    #[test]
    fn manual_cycle_persists_result_without_registration_or_lease() {
        let (root, s, t) = setup("backlog");
        let path = root.path().join("note.txt");
        fs::write(&path, "Макет").unwrap();
        s.task_attach("p", 1, &path, None, "", None, None).unwrap();
        let card = s.task_get("p", t.id).unwrap().task;
        let active = apply(&s, &card, Take);
        assert_eq!(active.status, Status::InProgress);
        assert_eq!(active.owner.as_deref(), Some("Я"));
        assert!(
            active.claimed_by.is_none()
                && active.claimed_at.is_none()
                && active.lease_until.is_none()
        );
        assert!(s.agent_list("p").unwrap().is_empty());
        assert!(s.task_next("p", "agent", None, false).unwrap().is_none());
        assert!(s.task_claim("p", 1, "agent", false, None).is_err());
        let mut finish = request(&active, Finish);
        let text = "Согласовано\n  Подпись сохранена";
        finish.result = Some(text.into());
        let done = s.personal_work("p", 1, finish).unwrap().task;
        assert_eq!(done.status, Status::Completed);
        assert_eq!(done.result, text);
        assert!(!done.human_accepted);
        let accepted = s.task_set_human_accepted("p", 1, true).unwrap().task;

        let s = Store::new(root.path());
        assert_eq!(s.task_get("p", 1).unwrap().task, accepted);
        let reopened = apply(&s, &accepted, Reopen);
        assert_eq!(reopened.status, Status::InProgress);
        assert!(!reopened.human_accepted);
        assert_eq!(reopened.result, text);
        assert_eq!(reopened.attachments, card.attachments);
        assert_eq!(reopened.description, card.description);
        let unchanged = apply(&s, &reopened, Finish);
        assert_eq!(unchanged.result, text);
        let reopened = apply(&s, &unchanged, Reopen);
        let mut retry = request(&reopened, Finish);
        retry.result = Some("  \n".into());
        let unchanged = s.personal_work("p", 1, retry).unwrap().task;
        assert_eq!(unchanged.result, text);
        let mut edit = request(&apply(&s, &unchanged, Reopen), Finish);
        edit.result = Some("Вторая версия".into());
        assert_eq!(
            s.personal_work("p", 1, edit).unwrap().task.result,
            "Вторая версия"
        );
    }

    // #108: the UI "Завершить" path carries the same result cap as task_update.
    #[test]
    fn personal_finish_rejects_an_over_long_result_without_writing() {
        let (root, s, t) = setup("backlog");
        let active = apply(&s, &t, Take);
        let path = root.path().join("p/tasks.json");
        let before = fs::read(&path).unwrap();
        let mut finish = request(&active, Finish);
        finish.result = Some("x".repeat(MAX_TASK_TEXT_BYTES + 1));
        let err = s.personal_work("p", 1, finish).unwrap_err();
        assert!(err.to_string().contains("result"), "{err}");
        assert_eq!(before, fs::read(&path).unwrap());
        assert_eq!(s.task_get("p", 1).unwrap().task.status, Status::InProgress);
        // Exactly at the limit is still accepted.
        let mut finish = request(&active, Finish);
        finish.result = Some("x".repeat(MAX_TASK_TEXT_BYTES));
        let done = s.personal_work("p", 1, finish).unwrap().task;
        assert_eq!(done.status, Status::Completed);
        assert_eq!(done.result.len(), MAX_TASK_TEXT_BYTES);
    }

    #[test]
    fn stale_fields_are_checked_even_if_the_timestamp_matches() {
        let (_root, s, t) = setup("pending");
        let active = apply(&s, &t, Take);
        let finish = request(&active, Finish);
        for stale in [
            PersonalAction {
                expected_owner: None,
                ..finish.clone()
            },
            PersonalAction {
                expected_status: Status::Review,
                ..finish.clone()
            },
            PersonalAction {
                expected_result: "Другая версия".into(),
                ..finish.clone()
            },
            PersonalAction {
                expected_updated_at: "2000-01-01T00:00:00Z".into(),
                ..finish.clone()
            },
        ] {
            refuse(&s, 1, stale);
        }
        refuse(&s, 1, request(&t, Take));
        refuse(&s, 1, request(&active, Take));
        refuse(&s, 1, request(&active, Reopen));
        let done = apply(&s, &active, Finish);
        refuse(&s, 1, finish);
        refuse(&s, 1, request(&done, Finish));
        apply(&s, &done, Reopen);
        refuse(&s, 1, request(&done, Reopen));
    }

    #[test]
    fn recurrence_stays_personal_and_only_spawns_once_across_reopening() {
        let (_root, s, _t) = setup("pending");
        let t = s
            .task_set_repeat("p", 1, Some(Repeat::parse_interval("7d").unwrap()))
            .unwrap()
            .task;
        let active = apply(&s, &t, Take);
        let mut finish = request(&active, Finish);
        finish.result = Some("Первая неделя".into());
        let done = s.personal_work("p", 1, finish.clone()).unwrap().task;
        refuse(&s, 1, finish);
        let again = apply(&s, &done, Reopen);
        apply(&s, &again, Finish);
        assert_eq!(s.journal_read("p", None).unwrap().len(), 1);
        assert_eq!(s.task_list("p", None, None, None).unwrap().len(), 2);
        let next = s.task_get("p", 2).unwrap().task;
        assert_eq!(next.recurring_from, Some(1));
        assert_eq!(next.status, Status::Pending);
        assert_eq!(next.owner.as_deref(), Some("Я"));
        assert!(next.result.is_empty());
        assert_eq!(apply(&s, &next, Take).status, Status::InProgress);
    }

    #[test]
    fn only_free_general_cards_can_be_taken_and_only_mine_finished_or_reopened() {
        let (_root, s, t) = setup("pending");
        for (status, owner, action) in [
            ("backlog", Some("другой"), Take),
            ("pending", Some("Я"), Take),
            ("in_progress", Some("другой"), Finish),
            ("in_progress", None, Finish),
            ("completed", Some("другой"), Reopen),
            ("completed", None, Reopen),
            ("review", Some("Я"), Finish),
            ("testing", Some("Я"), Finish),
            ("refinement", None, Take),
            ("blocked", None, Take),
        ] {
            let other = s
                .task_create(
                    "p",
                    "Другой процесс",
                    "",
                    Some(status),
                    None,
                    owner.map(str::to_owned),
                    None,
                )
                .unwrap()
                .task;
            refuse(&s, other.id, request(&other, action));
        }
        let typed = s
            .task_create_with_work_type(
                "p",
                "Проверка",
                "",
                None,
                None,
                None,
                None,
                Some("testing"),
            )
            .unwrap()
            .task;
        refuse(&s, typed.id, request(&typed, Take));

        let verified = s
            .task_workflow(
                "p",
                t.id,
                WorkflowAction::Start {
                    expected: "ok".into(),
                },
            )
            .unwrap()
            .task;
        refuse(&s, t.id, request(&verified, Take));
    }

    #[test]
    fn blockers_and_pending_process_actions_are_rechecked_before_writing() {
        let (_root, s, first) = setup("backlog");
        let dependent = s
            .task_create("p", "Издать", "", None, None, None, Some(vec![first.id]))
            .unwrap()
            .task;
        refuse(&s, dependent.id, request(&dependent, Take));
        let active = apply(&s, &first, Take);
        let done = apply(&s, &active, Finish);
        let dependent = apply(&s, &dependent, Take);
        let first = apply(&s, &done, Reopen);
        refuse(&s, dependent.id, request(&dependent, Finish));
        apply(&s, &first, Finish);
        // Decisions and submissions change the project without bumping the task timestamp.
        let process = |args| {
            s.process_action("p", serde_json::from_value(args).unwrap())
                .unwrap()
        };
        let q = process(
            json!({"action":"ask","task":2,"assignee":"редактор","question":"Подтвердить?"}),
        );
        refuse(&s, 2, request(&dependent, Finish));
        process(json!({"action":"answer","decision":q["id"],"actor":"редактор","text":"Да"}));
        process(
            json!({"action":"submit","task":2,"author":"автор","summary":"Финал","files":[],"previous":0}),
        );
        refuse(&s, 2, request(&dependent, Finish));
        process(json!({"action":"judge","task":2,"actor":"редактор","version":1,"accepted":true}));
        assert_eq!(apply(&s, &dependent, Finish).status, Status::Completed);
    }

    #[test]
    fn review_return_and_pull_request_tracking_keep_their_own_controls() {
        let (_root, s, t) = setup("backlog");
        let active = apply(&s, &t, Take);
        s.task_review_request("p", active.id, "reviewer").unwrap();
        let returned = s
            .task_review_return("p", 1, "reviewer", "человек", "Уточнить")
            .unwrap()
            .task;
        refuse(&s, 1, request(&returned, Finish));
        let other = s
            .task_create("p", "Публикация", "", None, None, None, None)
            .unwrap()
            .task;
        let watched = s
            .edit_pr_watch(
                "p",
                other.id,
                pr_watch::Command::Schedule {
                    url: "https://github.com/acme/demo/pull/42".into(),
                    minutes: 2,
                    version: None,
                    relation: None,
                },
            )
            .unwrap()
            .task;
        refuse(&s, watched.id, request(&watched, Take));
    }

    #[test]
    fn old_or_incomplete_claims_are_not_personal_even_with_matching_owner() {
        let (_root, s, _) = setup("pending");
        s.task_update(
            "p",
            1,
            None,
            None,
            None,
            None,
            None,
            Some(Some("Я".into())),
            None,
        )
        .unwrap();
        let claimed = s.task_claim("p", 1, "worker", false, None).unwrap().task;
        refuse(&s, 1, request(&claimed, Finish));
        let dir = s.project_dir("p").unwrap();
        for (holder, started, expires) in [
            (true, true, true),
            (false, true, false),
            (false, false, true),
            (true, false, false),
        ] {
            let current = {
                let _lock = acquire_lock(&dir).unwrap();
                let mut data = s.load_tasks(&dir, "p").unwrap();
                let task = &mut data.tasks[0];
                task.claimed_by = holder.then(|| "worker".into());
                task.claimed_at = started.then(|| "2000-01-01T00:00:00Z".into());
                task.lease_until = expires.then(|| "2000-01-01T00:05:00Z".into());
                project_work::save(&dir, &mut data).unwrap();
                data.tasks[0].clone()
            };
            refuse(&s, 1, request(&current, Finish));
        }
    }

    #[test]
    fn an_agent_result_cannot_be_reopened_as_mine_even_after_claim_cleanup() {
        let (_root, s, _) = setup("pending");
        s.task_update(
            "p",
            1,
            None,
            None,
            None,
            None,
            None,
            Some(Some("Я".into())),
            None,
        )
        .unwrap();
        s.agent_register("p", "a", Some("s"), vec!["analyst".into()], vec![], None)
            .unwrap();
        let take = team::WorkAction::Take {
            id: Some(1),
            any_owner: true,
            balanced: false,
            accept_offers: false,
            lease_ttl: None,
            context_chars: None,
            max_handoffs: None,
        };
        s.agent_work("p", "a", "s", take).unwrap().unwrap();
        refuse(&s, 1, request(&s.task_get("p", 1).unwrap().task, Finish));
        s.agent_work(
            "p",
            "a",
            "s",
            team::WorkAction::Finish {
                id: 1,
                attempt: 1,
                result: "Отчёт".into(),
            },
        )
        .unwrap()
        .unwrap();
        let completed = s.task_get("p", 1).unwrap().task;
        assert_eq!(completed.owner.as_deref(), Some("Я"));
        assert!(completed.claimed_by.is_none());
        refuse(&s, 1, request(&completed, Reopen));
    }

    #[test]
    fn concurrent_agent_and_manual_pickup_have_exactly_one_winner() {
        let (_root, s, t) = setup("pending");
        let barrier = std::sync::Barrier::new(2);
        let (manual, agent) = std::thread::scope(|scope| {
            let agent = scope.spawn(|| {
                barrier.wait();
                s.task_claim("p", 1, "worker", false, None)
            });
            barrier.wait();
            (
                s.personal_work("p", 1, request(&t, Take)),
                agent.join().unwrap(),
            )
        });
        assert_ne!(manual.is_ok(), agent.is_ok());
        let winner = manual.or(agent).unwrap().task;
        assert_eq!(winner, s.task_get("p", 1).unwrap().task);
        assert_ne!(winner.claimed_by.is_some(), winner.owner.is_some());
    }
}
