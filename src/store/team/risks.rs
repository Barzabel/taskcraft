//! A manager's read-only draft. Separate observed blockers, human decisions,
//! required PRs and requests for help. A question is never evidence of elapsed idle time.
use super::*;
use project_work::critical;

#[derive(Clone, Copy, PartialEq, Eq, Ord, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
enum Group {
    Blockers,
    Decisions,
    Pulls,
    Support,
    Changes,
}

#[derive(Serialize)]
struct Fact {
    id: u64,
    group: Group,
    kind: &'static str,
    detail: String,
    source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<i64>,
}

fn short(text: &str, max: usize) -> String {
    knowledge::shorten(&text.split_whitespace().collect::<Vec<_>>().join(" "), max)
}

fn stamp(at: i64) -> String {
    chrono::DateTime::from_timestamp(at, 0)
        .map(|date| date.format("%d.%m.%Y %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| "время неизвестно".into())
}

fn collect(
    data: &TasksFile,
    agents: &AgentsFile,
    time: chrono::DateTime<Utc>,
    since: Option<i64>,
) -> Vec<Fact> {
    let ts = time.to_rfc3339_opts(SecondsFormat::Secs, true);
    let now = time.timestamp();
    let mut rows = Vec::new();
    for (index, id, actor, at) in data.work.unanswered() {
        rows.push(Fact {
            id,
            group: Group::Decisions,
            kind: "question",
            detail: format!("Открытый вопрос · {}", short(actor, 60)),
            source: format!("work.decisions[{index}]"),
            at: Some(at),
        });
    }
    for (id, version, at) in data.work.undecided_versions() {
        rows.push(Fact {
            id,
            group: Group::Decisions,
            kind: "material",
            detail: format!("Нужно решение по материалам · версия {version}"),
            source: "work.submissions".into(),
            at: Some(at),
        });
    }
    for t in data.tasks.iter().filter(|t| t.status != Status::Deleted) {
        let id = t.id;
        let mut add = |group, kind, detail: String, source: String, at| {
            rows.push(Fact {
                id,
                group,
                kind,
                detail,
                source,
                at,
            })
        };
        if let Some(start) = since
            && let Some((at, label)) = critical::last_change(data, id, start, now)
        {
            add(
                Group::Changes,
                "transition",
                label,
                "work.timing.events".into(),
                Some(at),
            );
        }
        if let Some(watch) = &t.pr_watch {
            watch.risks(now, since, |changed, label, at, source| {
                let (group, kind) = if changed {
                    (Group::Changes, "pr_change")
                } else {
                    (Group::Pulls, "required_pr")
                };
                add(group, kind, label, source, at);
            });
        }
        if t.work_type == WorkType::Acceptance && !t.human_accepted && t.status == Status::Completed
        {
            add(
                Group::Decisions,
                "acceptance",
                "Нужна приёмка человеком".into(),
                "task_get.human_accepted".into(),
                None,
            );
        }
        if matches!(
            t.status,
            Status::Completed | Status::Refinement | Status::Backlog
        ) {
            continue;
        }
        if t.status == Status::Review {
            let reviewer = t
                .reviewer
                .as_deref()
                .map(|s| format!(" · {}", short(s, 50)))
                .unwrap_or_default();
            add(
                Group::Decisions,
                "review",
                format!("Нужно ревью{reviewer}"),
                "task_get.status".into(),
                None,
            );
        }
        let place = placement(data, agents, t, &ts);
        if matches!(place.reason, Reason::Human) && !t.human_accepted {
            add(
                Group::Decisions,
                "acceptance",
                "Нужна приёмка человеком".into(),
                "task_get.human_accepted".into(),
                None,
            );
        }
        let assigned = t
            .claimed_by
            .as_ref()
            .or(t.owner.as_ref())
            .map(|s| format!(" · {}", short(s, 50)))
            .unwrap_or_default();
        if !place.blockers.is_empty() {
            let ids = place
                .blockers
                .iter()
                .take(5)
                .map(|id| format!("#{id}"))
                .collect::<Vec<_>>()
                .join(", ");
            let more = place.blockers.len().saturating_sub(5);
            let tail = if more > 0 {
                format!(" и ещё {more}")
            } else {
                String::new()
            };
            add(
                Group::Blockers,
                "dependencies",
                format!("Открытые зависимости {ids}{tail}{assigned}"),
                "task_get.blocked_by".into(),
                None,
            );
        }
        let signal = match place.reason {
            Reason::Blocked => Some((
                Group::Blockers,
                "blocked",
                "Задача заблокирована",
                "task_get.status",
            )),
            Reason::Expired => Some((
                Group::Blockers,
                "expired",
                "Истёк срок захвата",
                "task_get.lease_until",
            )),
            Reason::Disconnected => Some((
                Group::Blockers,
                "disconnected",
                "Нет регистрации для текущего захвата",
                "team_status.session_binding",
            )),
            Reason::Unstaffed if !agents.agents.is_empty() => Some((
                Group::Support,
                "unstaffed",
                "Нет подходящего активного исполнителя",
                "team_status.available",
            )),
            _ => None,
        };
        if let Some((group, code, label, source)) = signal {
            add(
                group,
                code,
                format!("{label}{assigned}"),
                source.into(),
                None,
            );
        }
        if let Some(reason) = critical::current_wait(data, t, &ts) {
            let what = match reason {
                "wait_answer" => "ответа",
                "wait_review" => "ревью",
                "wait_external" => "внешнего события",
                "wait_resource" => "ресурса",
                _ => "события",
            };
            add(
                Group::Blockers,
                reason,
                format!("Исполнитель ждёт {what}{assigned}"),
                "team_status.wait_reason".into(),
                None,
            );
        }
        if let Some(role) = coordination::current(data, t, &ts).and_then(|i| i.help_role.as_deref())
        {
            add(
                Group::Support,
                "help",
                format!("Запрошена помощь · роль {}{assigned}", short(role, 45)),
                "team_status.intent".into(),
                None,
            );
        }
        if let Some(alert) = progress::alert(data, t, &ts, &place) {
            add(
                Group::Support,
                "progress",
                format!(
                    "{} · {} · попытка {}{assigned}",
                    progress::label(&alert),
                    alert["count"],
                    alert["attempt"]
                ),
                "team_status.progress_alert".into(),
                None,
            );
        }
        if data
            .cycle_attempts(t.id)
            .last()
            .and_then(|a| a.report_recovery.as_ref())
            .is_some_and(reports::ReportRecovery::pending)
        {
            add(
                Group::Support,
                "recovery",
                format!("Нужно решение по прерванному ответу{assigned}"),
                "team_status.report_recovery".into(),
                None,
            );
        }
    }
    rows
}

// Keep whole observations, including their sources. Give each group a turn
// before spending the rest on a long queue of similar issues.
fn render(
    data: &TasksFile,
    mut facts: Vec<Fact>,
    now: i64,
    since: Option<i64>,
    limit: usize,
) -> Value {
    let tasks = data
        .tasks
        .iter()
        .filter(|t| t.status != Status::Deleted)
        .map(|t| (t.id, t))
        .collect::<BTreeMap<_, _>>();
    facts.retain(|f| tasks.contains_key(&f.id));
    let affected = facts
        .iter()
        .filter(|f| f.group != Group::Changes)
        .map(|f| f.id)
        .collect::<HashSet<_>>()
        .len();
    let finance = budget::summary(data);
    let blocked = finance["blocked"] == true;
    let mut text = format!(
        "{} · Снимок {}\nЗадач с сигналами {} из {}",
        short(&data.project, 48),
        stamp(now),
        affected,
        tasks.len()
    );
    if blocked {
        let issue = if finance["remaining_microusd"].is_null() {
            "есть вызовы с неизвестной стоимостью"
        } else {
            "нет свободного остатка с учётом резервов"
        };
        text.push_str(&format!("\nБюджет · {issue} · team_status.budget"));
    }
    if let Some(from) = since {
        text.push_str(&format!(
            "\nПоследние изменения с {} включительно",
            stamp(from)
        ));
    }
    let mut counts = BTreeMap::new();
    let mut groups = Vec::new();
    for (group, label) in [
        (Group::Blockers, "Блокировки и ожидания"),
        (Group::Decisions, "Ждут решения"),
        (Group::Pulls, "Обязательные PR"),
        (Group::Support, "Помощь команде"),
        (Group::Changes, "Что изменилось"),
    ] {
        let mut queue = facts
            .iter()
            .filter(|f| f.group == group)
            .collect::<Vec<_>>();
        counts.insert(group, queue.len());
        if queue.is_empty() {
            continue;
        }
        if group == Group::Changes {
            queue.sort_by_key(|f| std::cmp::Reverse(f.at));
        } else {
            queue.sort_by_key(|f| (priority_rank(tasks[&f.id].priority), f.id));
        }
        groups.push((
            format!("\n\n### {label} · {}", queue.len()),
            queue,
            Vec::new(),
        ));
    }
    if groups.is_empty() && !blocked {
        text.push_str("\nВ сохранённых данных нет сигналов по выбранным критериям.");
    }
    let footer = format!("\n\nПропущено пунктов · {}", facts.len());
    let mut left = limit.saturating_sub(text.chars().count() + footer.chars().count());
    let mut depth = 0;
    let mut titles_cut = false;
    while left > 0 {
        let mut more = false;
        for (heading, queue, selected) in &mut groups {
            let Some(f) = queue.get(depth) else {
                continue;
            };
            more = true;
            let subject = tasks[&f.id]
                .subject
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let title = knowledge::shorten(&subject, 72);
            let mut row = format!("\n- #{} · {title}\n  {}\n  {}", f.id, f.detail, f.source);
            if let Some(at) = f.at {
                let kind = if f.group == Group::Pulls {
                    "попытка "
                } else {
                    ""
                };
                row.push_str(&format!(" · {kind}{}", stamp(at)));
            }
            let extra = if selected.is_empty() {
                heading.chars().count()
            } else {
                0
            };
            let cost = extra + row.chars().count();
            if cost <= left {
                left -= cost;
                titles_cut |= title != subject;
                selected.push((*f, row));
            }
        }
        if !more {
            break;
        }
        depth += 1;
    }
    let mut items = Vec::new();
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    for (heading, _, selected) in groups {
        if selected.is_empty() {
            continue;
        }
        text.push_str(&heading);
        for (f, row) in selected {
            text.push_str(&row);
            if seen.insert(f.id) {
                ids.push(f.id);
            }
            items.push(f);
        }
    }
    let omitted = facts.len() - items.len();
    if omitted > 0 {
        text.push_str(&format!("\n\nПропущено пунктов · {omitted}"));
    }
    let mut counts = json!(counts);
    counts["affected"] = json!(affected);
    counts["budget_blocked"] = json!(blocked);
    json!({"project":data.project,"trusted":false,"as_of":now,"since":since,
        "counts":counts,"ids":ids,"items":items,"text":text,"chars":text.chars().count(),
        "omitted":omitted,"truncated":omitted>0 || titles_cut})
}

impl Store {
    pub fn team_risks(&self, project: &str, limit: usize, since: Option<i64>) -> Result<Value> {
        knowledge::check_budget(limit)?;
        let dir = self.project_dir(project)?;
        let time = Utc::now();
        if since.is_some_and(|s| s < 0 || s > time.timestamp()) {
            return Err(StoreError::InvalidQuery(
                "Укажите время с начала эпохи Unix до текущей секунды".into(),
            ));
        }
        let data = self.load_tasks(&dir, project)?;
        let agents = self.load_agents(&dir, project)?;
        let facts = collect(&data, &agents, time, since);
        Ok(render(&data, facts, time.timestamp(), since, limit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, Store) {
        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path());
        store.project_create("p").unwrap();
        (root, store)
    }

    fn item(draft: &Value, kind: &str) -> bool {
        draft["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["kind"] == kind)
    }

    #[test]
    fn risk_draft_distinguishes_a_question_from_a_wait_and_observes_resolution() {
        let (root, store) = setup();
        store
            .task_create(
                "p",
                "Инструкция",
                "private body",
                Some("pending"),
                None,
                None,
                None,
            )
            .unwrap();
        let saved=store.process_action("p",serde_json::from_value(json!({
            "action":"ask","task":1,"question":"private question","assignee":"Editor","choices":[]
        })).unwrap()).unwrap();
        let file = root.path().join("p/tasks.json");
        let bytes = std::fs::read(&file).unwrap();
        let risk = store.team_risks("p", 6000, None).unwrap();
        assert_eq!(risk["counts"]["affected"], 1);
        assert_eq!(risk["counts"]["blockers"], 0);
        assert_eq!(risk["counts"]["changes"], 0);
        assert!(item(&risk, "question"));
        assert!(risk["text"].as_str().unwrap().contains("Editor"));
        assert!(!risk.to_string().contains("private"));
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
        store.process_action("p",serde_json::from_value(json!({
            "action":"answer","decision":saved["id"],"actor":"Editor","text":"private answer"
        })).unwrap()).unwrap();
        let recent = store.team_risks("p", 6000, risk["as_of"].as_i64()).unwrap();
        assert!(!item(&recent, "question"));
        assert_eq!(recent["counts"]["affected"], 0);
        assert_eq!(recent["counts"]["changes"], 1);
        assert!(
            recent["text"]
                .as_str()
                .unwrap()
                .contains("Больше нет открытых вопросов")
        );
        assert!(!recent.to_string().contains("private"));
    }

    #[test]
    fn risk_draft_filters_deleted_tasks_and_keeps_whole_rows_with_sources() {
        let (root, store) = setup();
        for i in 0..12 {
            let title = format!("Сборка {i}\n### injected\n- #900 · {}", "ю".repeat(200));
            store
                .task_create(
                    "p",
                    &title,
                    "",
                    Some("blocked"),
                    None,
                    Some("demo".into()),
                    None,
                )
                .unwrap();
        }
        store
            .task_create("p", "hidden-title", "", Some("review"), None, None, None)
            .unwrap();
        store
            .task_update("p", 13, None, None, None, Some("deleted"), None, None, None)
            .unwrap();
        store
            .task_create(
                "p",
                "Next",
                "",
                Some("pending"),
                Some("high"),
                None,
                Some(vec![1, 2]),
            )
            .unwrap();
        let data = root.path().join("p/tasks.json");
        let snapshot = std::fs::read(&data).unwrap();
        for limit in [500, 600, 2000, 6000, 24000] {
            let risk = store.team_risks("p", limit, Some(0)).unwrap();
            let text = risk["text"].as_str().unwrap();
            assert_eq!(risk["counts"]["affected"], 13);
            assert!(text.chars().count() <= limit && risk["chars"] == text.chars().count());
            assert!(
                !text.contains("\n### injected")
                    && !text.contains("\n- #900")
                    && !risk.to_string().contains("hidden-title")
            );
            assert!(text.contains("Открытые зависимости #1, #2"));
            assert_eq!(
                risk["items"].as_array().unwrap().len()
                    + risk["omitted"].as_u64().unwrap() as usize,
                13
            );
            for f in risk["items"].as_array().unwrap() {
                assert!(text.contains(f["source"].as_str().unwrap()));
            }
            if limit == 500 {
                assert!(text.contains("Пропущено пунктов"));
            }
        }
        assert_eq!(std::fs::read(&data).unwrap(), snapshot);
    }

    #[test]
    fn risk_draft_uses_actual_wait_and_expires_it_with_the_lease() {
        let (root, store) = setup();
        store
            .task_create("p", "Gate", "", Some("pending"), None, None, None)
            .unwrap();
        store
            .agent_register(
                "p",
                "dev",
                Some("private-key"),
                vec!["developer".into()],
                vec![],
                None,
            )
            .unwrap();
        for input in [
            json!({"operation":"take","id":1}),
            json!({"operation":"wait","id":1,"attempt":1,"reason":"resource"}),
        ] {
            store
                .agent_work(
                    "p",
                    "dev",
                    "private-key",
                    serde_json::from_value(input).unwrap(),
                )
                .unwrap();
        }
        let draft = store.team_risks("p", 6000, None).unwrap();
        assert!(item(&draft, "wait_resource"));
        assert!(!draft.to_string().contains("private-key"));
        let dir = root.path().join("p");
        let data = store.load_tasks(&dir, "p").unwrap();
        let agents = store.load_agents(&dir, "p").unwrap();
        let later = Utc::now() + chrono::Duration::days(3);
        let expired = collect(&data, &agents, later, None);
        assert!(expired.iter().any(|r| r.kind == "expired"));
        assert!(!expired.iter().any(|r| r.kind == "wait_resource"));
    }
}
