//! Operator's next action and versioned, read-only continuation. Listing a
//! workspace never invokes Git or reads attachments or comments.
use super::{Priority, Result, Status, Store, StoreError, Task, TasksFile};
use crate::sha256::hex;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Serialize)]
pub(super) struct Focus {
    id: u64,
    subject: String,
    kind: &'static str,
}

fn reason(
    t: &Task,
    decisions: &BTreeSet<u64>,
    closed: &BTreeSet<u64>,
) -> (u8, &'static str, &'static str) {
    if decisions.contains(&t.id) {
        return (
            0,
            "decision",
            "Ответить на вопрос или рассмотреть материалы во входящих.",
        );
    }
    if t.status == Status::Completed {
        return (
            8,
            "completed",
            "Сверить результат перед повторным открытием.",
        );
    }
    if t.blocked_by.iter().any(|id| !closed.contains(id)) {
        return (
            1,
            "dependency",
            "Проверить незавершённые зависимости перед продолжением.",
        );
    }
    match t.status {
        Status::Blocked => (
            1,
            "blocked",
            "Уточнить причину блокировки и условие продолжения.",
        ),
        Status::Review => (
            2,
            "review",
            "Проверить предложенное изменение и указать воспроизводимый пример.",
        ),
        Status::Testing => (2, "testing", "Сверить версию и воспроизвести проверку."),
        Status::InProgress => (
            3,
            "active",
            "Проверить текущего исполнителя и состояние попытки. Не запускать повторно.",
        ),
        Status::Pending => (4, "pending", "Проверить назначение и условия запуска."),
        Status::Refinement => (5, "refine", "Уточнить критерий готовности."),
        _ => (6, "backlog", "Уточнить приоритет и ближайший шаг."),
    }
}

fn context(data: &TasksFile) -> (BTreeSet<u64>, BTreeSet<u64>) {
    let decisions = data
        .work
        .unanswered()
        .map(|(_, id, _, _)| id)
        .chain(data.work.undecided_versions().map(|(id, _, _)| id))
        .collect();
    let closed = data
        .tasks
        .iter()
        .filter(|t| t.status.resolves_dependency())
        .map(|t| t.id)
        .collect();
    (decisions, closed)
}

pub(super) fn next(data: &TasksFile) -> Option<Focus> {
    let (decisions, closed) = context(data);
    let visible = data.tasks.iter().filter(|t| {
        t.status != Status::Deleted && (t.status != Status::Completed || decisions.contains(&t.id))
    });
    let t = visible.min_by_key(|t| {
        let priority = match t.priority {
            Priority::Critical => 0,
            Priority::High => 1,
            Priority::Medium => 2,
            Priority::Low => 3,
        };
        (
            reason(t, &decisions, &closed).0,
            priority,
            std::cmp::Reverse(&t.updated_at),
            t.id,
        )
    })?;
    Some(Focus {
        id: t.id,
        subject: t.subject.clone(),
        kind: reason(t, &decisions, &closed).1,
    })
}

fn clipped(s: &str) -> String {
    let mut out: String = s
        .chars()
        .take(360)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if s.chars().nth(360).is_some() {
        out.push('…')
    }
    out
}

pub(super) fn changed() -> StoreError {
    StoreError::WorkspaceConflict(
        "Карточка, попытка или рабочая копия изменились. Подготовьте новый снимок.".into(),
    )
}

pub(super) fn card_key(data: &TasksFile, t: &Task) -> String {
    let deps: Vec<_> = data
        .tasks
        .iter()
        .filter(|u| t.blocked_by.contains(&u.id))
        .map(|u| (u.id, u.status))
        .collect();
    let questions: Vec<_> = data
        .work
        .unanswered()
        .filter(|(_, id, _, _)| *id == t.id)
        .collect();
    let versions: Vec<_> = data
        .work
        .undecided_versions()
        .filter(|(id, _, _)| *id == t.id)
        .collect();
    let active = data.work.assignments.get(&t.id).and_then(|v| v.last());
    hex(&serde_json::to_vec(&(t, active, deps, questions, versions)).expect("serializable task"))
}

impl Store {
    pub(crate) fn brief(&self, project: &str, id: u64, expect: Option<&str>) -> Result<Value> {
        let dir = self.project_dir(project)?;
        let data = self.load_tasks(&dir, project)?;
        let t = data
            .tasks
            .iter()
            .find(|t| t.id == id && t.status != Status::Deleted)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.into()))?;
        let (decisions, closed) = context(&data);
        let (_, kind, action) = reason(t, &decisions, &closed);
        let binding = self.binding(project)?;
        let checkout = binding.as_ref().map(|b| b.checkpoint()).transpose()?;
        let scope = self.station_scope();
        let card = card_key(&data, t);
        let stamp = hex(
            &serde_json::to_vec(&(&scope, project, id, &card, &checkout))
                .expect("serializable brief"),
        );
        if expect.is_some_and(|v| v != stamp) {
            return Err(changed());
        }
        let current = self.load_tasks(&dir, project)?;
        if binding != self.binding(project)?
            || !current
                .tasks
                .iter()
                .any(|item| item.id == id && card_key(&current, item) == card)
        {
            return Err(changed());
        }
        let flow = t.workflow.as_ref();
        let attempt = if let Some(w) = flow {
            w.attempts.last().map(|a| a.id)
        } else {
            data.work.assignments.get(&id).and_then(|v| v.last()).map(|a| a.number)
        };
        let check = flow
            .and_then(|w| {
                let e = w.check_evidence();
                let a = e.latest_report?;
                let report = a.report.as_ref()?;
                let same = checkout
                    .as_ref()
                    .is_some_and(|c| c.revision == report.revision && !c.dirty);
                Some(format!(
                    "Проверка из карточки · {} · {} · код {} · {}. {}",
                    clipped(&report.revision),
                    clipped(&report.check),
                    report.exit_code,
                    if e.current {
                        "относится к последней заявке"
                    } else {
                        "привязка не подтверждена"
                    },
                    if same {
                        "Ревизия совпадает."
                    } else {
                        "Применимость к рабочей копии не подтверждена."
                    }
                ))
            })
            .unwrap_or_else(|| "Отчёт о проверке отсутствует.".into());
        let link = match &checkout {
            Some(c) => format!(
                "Git · {} · {} · {} · {}",
                c.branch,
                c.revision,
                if c.dirty {
                    "есть изменения"
                } else {
                    "чисто"
                },
                &c.fingerprint[..12]
            ),
            None => "Рабочая копия не привязана. Перед правкой уточнить репозиторий.".into(),
        };
        let attempt_label = attempt
            .map(|v| v.to_string())
            .unwrap_or_else(|| "нет".into());
        let mut lines = vec![
            format!(
                "TaskCraft · хранилище {} · проект {} · задача #{id} · попытка {attempt_label}",
                &scope[..12],
                clipped(project)
            ),
            format!("Цель · {}", clipped(&t.subject)),
        ];
        if let Some(w) = flow
            && !w.expected.trim().is_empty()
        {
            lines.push(format!("Критерий · {}", clipped(&w.expected)))
        }
        lines.extend([link,check,format!("Дальше · {action}"),
            format!("До работы сверьте снимок командой agent brief с явным проектом, номером задачи и --expect {stamp}. При несовпадении остановитесь.")]);
        Ok(
            json!({"project":project,"id":id,"attempt":attempt,"scope":&scope[..12],"kind":kind,
            "stamp":stamp,"checkout":checkout,"text":lines.join("\n")}),
        )
    }
}
