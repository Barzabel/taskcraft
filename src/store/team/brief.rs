//! A read-only start-of-session summary built from one task snapshot and the registry.
use super::*;

const HEADINGS: [&str; 5] = [
    "Требует внимания",
    "В работе",
    "Очередь",
    "Завершённые по дате обновления",
    "Бэклог и проработка",
];

struct Row<'a> {
    task: &'a Task,
    label: String,
    note: Option<String>,
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn stamp(s: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|date| {
            date.with_timezone(&Utc)
                .format("%d.%m.%Y %H:%M UTC")
                .to_string()
        })
        .unwrap_or_else(|_| knowledge::shorten(&one_line(s), 32))
}

impl Row<'_> {
    fn line(&self, max: usize) -> (String, bool) {
        let subject = one_line(&self.task.subject);
        let label = one_line(&self.label);
        let title = knowledge::shorten(&subject, (max / 2).max(12));
        // Only generated line breaks carry structure. Card content cannot add sections or links.
        let mut line = format!("- #{} · {title}\n  {label}", self.task.id);
        let detail = self.note.as_deref().unwrap_or(&self.task.result);
        if !detail.trim().is_empty() {
            line.push_str("\n  ");
            line.push_str(&one_line(detail));
        }
        let clipped = subject != title || line.chars().nth(max).is_some();
        (knowledge::shorten(&line, max), clipped)
    }
}

fn stage(kind: WorkType) -> &'static str {
    match kind {
        WorkType::General => "Общее",
        WorkType::Analysis => "Аналитика",
        WorkType::Design => "Дизайн",
        WorkType::Development => "Разработка",
        WorkType::Testing => "Тестирование",
        WorkType::Coordination => "Координация",
        WorkType::Acceptance => "Приёмка",
    }
}

fn summarize(data: &TasksFile, agents: &AgentsFile, ts: &str, budget: usize) -> Value {
    let mut tasks: Vec<_> = data
        .tasks
        .iter()
        .filter(|t| t.status != Status::Deleted)
        .collect();
    tasks.sort_by_key(|t| (priority_rank(t.priority), t.id));
    let active = agents
        .agents
        .iter()
        .filter(|a| a.state == AgentState::Active && !registration_expired(a, ts))
        .count();
    let latest = tasks.iter().map(|t| t.updated_at.as_str()).max();
    let mut header = format!(
        "{} · задач {} · активных регистраций {}",
        knowledge::shorten(&one_line(&data.project), 60),
        tasks.len(),
        active
    );
    if let Some(at) = latest {
        header.push_str(&format!("\nПоследнее обновление карточек · {}", stamp(at)));
    } else {
        header.push_str("\nВ проекте пока нет задач.");
    }

    if let Some(build) = data.work.builds.last() {
        header.push_str(&format!(
            "\nСборка · {} · Git {}",
            stamp(&build.at),
            one_line(&build.revision)
                .chars()
                .take(12)
                .collect::<String>()
        ));
    }
    let mut pending = BTreeMap::<u64, Vec<String>>::new();
    data.work
        .pending_actions(|id, action| pending.entry(id).or_default().push(action));
    let mut attention = Vec::new();
    let mut working = Vec::new();
    let mut queue = Vec::new();
    let mut done = Vec::new();
    let mut planning = Vec::new();
    let offers = offers::open(data, agents, ts);
    for task in tasks {
        let stage = stage(task.work_type);
        let assigned = task
            .owner
            .as_deref()
            .map(|s| format!(" · {s}"))
            .unwrap_or_default();
        let claimed = task.claimed_by.as_deref().unwrap_or("—");
        let until = || {
            task.lease_until
                .as_deref()
                .map(stamp)
                .unwrap_or_else(|| "—".into())
        };
        let mut note = last_note(data.cycle_attempts(task.id));
        let (group, label) = match task.status {
            Status::Deleted => continue,
            Status::Completed => {
                if !task.result.trim().is_empty() {
                    note = None;
                }
                if task.work_type == WorkType::Acceptance && !task.human_accepted {
                    attention.push(Row {
                        task,
                        label: "Ждёт приёмки".into(),
                        note: Some(String::new()),
                    });
                }
                let mut label = stamp(&task.updated_at);
                if let Some(s) = task
                    .workflow
                    .as_ref()
                    .and_then(|w| w.attempts.last())
                    .and_then(|a| a.evidence.as_ref())
                    .or_else(|| {
                        data.work
                            .assignments
                            .get(&task.id)
                            .and_then(|h| h.last())
                            .and_then(|a| a.evidence.as_ref())
                    })
                {
                    label.push_str(&format!(
                        " · Git {}{}",
                        s.revision.chars().take(12).collect::<String>(),
                        if s.dirty {
                            " · есть изменения"
                        } else if s.build_at.is_some() {
                            " · сборка"
                        } else {
                            ""
                        }
                    ));
                }
                (&mut done, label)
            }
            Status::Backlog => (&mut planning, format!("Бэклог · {stage}{assigned}")),
            Status::Refinement => (&mut planning, format!("В проработке · {stage}{assigned}")),
            Status::Review => (
                &mut attention,
                format!(
                    "Ревью{}",
                    task.reviewer
                        .as_deref()
                        .map(|s| format!(" · {s}"))
                        .unwrap_or_default()
                ),
            ),
            Status::Testing => (&mut working, format!("Тестирование{assigned}")),
            _ => {
                let place = placement(data, agents, task, ts);
                if let Some(alert) = progress::alert(data, task, ts, &place) {
                    let label = match alert["kind"].as_str() {
                        Some("repeated_checkpoint") => "Одинаковые заметки",
                        Some("failed_calls") => "Ошибки вызовов подряд",
                        Some("calls_without_checkpoint") => "Вызовы без новой заметки",
                        Some("repeated_release") => "Возвраты с одной причиной",
                        Some("repeated_check") => "Повторные отказы на той же ревизии",
                        _ => "Повторы",
                    };
                    attention.push(Row {
                        task,
                        label: format!(
                            "{label} · {} · попытка {}",
                            alert["count"], alert["attempt"]
                        ),
                        note: Some(String::new()),
                    });
                }
                match place.reason {
                    Reason::Blocked => (&mut attention, format!("Заблокировано{assigned}")),
                    Reason::Dependencies => {
                        let ids = place
                            .blockers
                            .iter()
                            .map(|id| format!("#{id}"))
                            .collect::<Vec<_>>();
                        (&mut attention, format!("Ждёт {}", ids.join(", ")))
                    }
                    Reason::Expired => (&mut attention, format!("Истёк срок · {claimed}")),
                    Reason::Disconnected => (
                        &mut attention,
                        format!("Нет подходящей регистрации · {claimed} · до {}", until()),
                    ),
                    Reason::Human => (&mut attention, "Ждёт приёмки".into()),
                    Reason::Manual => (&mut working, format!("{stage}{assigned}")),
                    Reason::Working => (
                        &mut working,
                        format!("{stage} · {claimed} · до {}", until()),
                    ),
                    Reason::Unstaffed => {
                        (&mut queue, format!("{stage}{assigned} · нет исполнителя"))
                    }
                    Reason::Ready => {
                        if let Some(offer) = offers.get(&task.id) {
                            let skill = offer
                                .capability
                                .as_ref()
                                .map(|s| format!(" · {s}"))
                                .unwrap_or_default();
                            (
                                &mut queue,
                                format!(
                                    "{stage} · {} предлагает подзадачу из #{}{skill}",
                                    offer.agent, offer.parent
                                ),
                            )
                        } else {
                            let who = place.available.join(", ");
                            (
                                &mut queue,
                                format!("{stage} · могут взять {}", knowledge::shorten(&who, 64)),
                            )
                        }
                    }
                }
            }
        };
        let mut label = if task.workflow.is_some() {
            format!("{label} · с проверкой")
        } else {
            label
        };
        if let Some(watch) = &task.pr_watch {
            label.push_str(" · ");
            label.push_str(&watch.observation());
        }
        group.push(Row { task, label, note });
        // An open question and the card's progress are separate facts.
        for action in pending.remove(&task.id).unwrap_or_default() {
            attention.push(Row {
                task,
                label: action,
                note: Some(String::new()),
            });
        }
    }
    done.sort_by(|a, b| {
        b.task
            .updated_at
            .cmp(&a.task.updated_at)
            .then_with(|| b.task.id.cmp(&a.task.id))
    });
    let sections = [attention, working, queue, done, planning];
    let counts = sections.each_ref().map(Vec::len);
    let (text, ids, truncated) = render(header, sections, budget);
    json!({
        "project":data.project, "text":text, "chars":text.chars().count(), "ids":ids,
        "truncated":truncated, "last_task_update":latest, "active_agents":active,
        "build": data.work.builds.last(),
        "counts":{"attention":counts[0],"working":counts[1],"queue":counts[2],
                  "completed":counts[3],"planning":counts[4]},
    })
}

// Spend the budget in rounds so a long queue cannot crowd out the latest results.
fn render(
    mut text: String,
    sections: [Vec<Row<'_>>; 5],
    budget: usize,
) -> (String, Vec<u64>, bool) {
    let rows = sections.iter().map(Vec::len).sum::<usize>();
    let mut groups: Vec<_> = HEADINGS
        .iter()
        .zip(sections)
        .filter(|(_, rows)| !rows.is_empty())
        .map(|(name, rows)| (format!("\n\n### {name} · {}", rows.len()), rows, Vec::new()))
        .collect();
    let fixed = text.chars().count() + groups.iter().map(|g| g.0.chars().count()).sum::<usize>();
    let mut left = budget.saturating_sub(fixed);
    let row_limit = (left / rows.max(1)).max(360);
    let mut truncated = false;
    let mut depth = 0;
    loop {
        let mut need = groups.iter().filter(|g| g.1.len() > depth).count();
        if need == 0 {
            break;
        }
        if depth > 0 && left < 80 {
            truncated = true;
            break;
        }
        for (out, rows, shown) in &mut groups {
            let Some(row) = rows.get(depth) else { continue };
            let space = if depth == 0 { left / need } else { left };
            need -= 1;
            if space < (if depth == 0 { 14 } else { 80 }) {
                truncated = true;
                continue;
            }
            let (line, cut) = row.line((space - 1).min(row_limit));
            truncated |= cut;
            left -= line.chars().count() + 1;
            out.push('\n');
            out.push_str(&line);
            shown.push(row.task.id);
        }
        depth += 1;
    }
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for (out, _, shown) in groups {
        text.push_str(&out);
        ids.extend(shown.into_iter().filter(|id| seen.insert(*id)));
    }
    (text, ids, truncated)
}

impl Store {
    /// The queue, a single card's history, and a bounded project summary are exclusive.
    pub fn team_view(
        &self,
        project: &str,
        id: Option<u64>,
        brief_chars: Option<usize>,
    ) -> Result<Value> {
        let Some(budget) = brief_chars else {
            return self.team_status(project, id);
        };
        if id.is_some() {
            return Err(StoreError::InvalidQuery(
                "Выберите историю одной задачи или сводку проекта".into(),
            ));
        }
        knowledge::check_budget(budget)?;
        let dir = self.project_dir(project)?;
        let data = self.load_tasks(&dir, project)?;
        let agents = self.load_agents(&dir, project)?;
        Ok(summarize(&data, &agents, &now(), budget))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn setup() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::new(dir.path());
        s.project_create("p").unwrap();
        s.agent_register("p", "a", Some("s"), vec!["analyst".into()], vec![], None)
            .unwrap();
        s.task_create_with_work_type(
            "p",
            "Исследование",
            "",
            None,
            None,
            None,
            None,
            Some("analysis"),
        )
        .unwrap();
        (dir, s)
    }

    #[test]
    fn brief_is_bounded_and_keeps_each_section_without_session_ids_or_deleted_tasks() {
        let (root, s) = setup();
        for (name, status) in [
            ("Остановлено", "blocked"),
            ("Раньше", "completed"),
            ("Свежая", "completed"),
            ("Идея", "backlog"),
            ("Секрет", "backlog"),
            ("Очередь", "pending"),
        ] {
            s.task_create("p", name, "", Some(status), None, None, None)
                .unwrap();
        }
        s.task_update("p", 6, None, None, None, Some("deleted"), None, None, None)
            .unwrap();
        s.task_update(
            "p",
            4,
            None,
            None,
            Some(&"Отчёт\n### итог ".repeat(600)),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        s.agent_work(
            "p",
            "a",
            "s",
            WorkAction::Take {
                id: Some(1),
                lease_ttl: None,
                any_owner: false,
                balanced: false,
                accept_offers: false,
                context_chars: None,
                max_handoffs: None,
            },
        )
        .unwrap();
        s.agent_work(
            "p",
            "a",
            "s",
            WorkAction::Checkpoint {
                id: 1,
                attempt: 1,
                note: "Проверили лимиты".into(),
                client_checkpoint_id: None,
                details: Default::default(),
            },
        )
        .unwrap();
        s.agent_register(
            "p",
            "extra",
            Some("never-publish-key"),
            vec!["analyst".into()],
            vec![],
            None,
        )
        .unwrap();
        let data_path = root.path().join("p/tasks.json");
        let before = std::fs::read(&data_path).unwrap();
        for budget in [500, 2000, 6000, 24000] {
            let summary = s.team_view("p", None, Some(budget)).unwrap();
            let text = summary["text"].as_str().unwrap();
            assert!(text.chars().count() <= budget);
            assert_eq!(
                text.chars().count() as u64,
                summary["chars"].as_u64().unwrap()
            );
            assert_eq!(
                summary["counts"],
                json!({"attention":1,"working":1,"queue":1,"completed":2,"planning":1})
            );
            assert_eq!(summary["truncated"], true);
            assert!(!summary.to_string().contains("never-publish-key"));
            assert!(!text.contains("Секрет"));
            assert_eq!(text.matches("\n### ").count(), 5);
            for id in [1, 2, 4, 5, 7] {
                assert!(text.contains(&format!("#{id} ")), "{text}");
            }
            if budget >= 2000 {
                assert!(text.contains("Проверили лимиты") && text.contains("Отчёт"));
                assert!(text.find("#4 ").unwrap() < text.find("#3 ").unwrap());
            }
        }
        assert!(s.team_view("p", Some(1), Some(1000)).is_err());
        assert!(s.team_view("p", None, Some(499)).is_err());
        assert!(s.team_view("p", None, Some(24001)).is_err());
        assert_eq!(before, std::fs::read(&data_path).unwrap());
    }
}
