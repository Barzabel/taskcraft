//! Turn a reviewed checklist into children of one existing task.
//! No commands, persistent drafts, or synthetic "completed" records.
use super::*;
use std::collections::BTreeMap;

pub(super) mod review;
#[cfg(test)]
mod tests;

pub const MAX_TEXT_BYTES: usize = 64 * 1024;
const MAX_STEPS: usize = 50;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanInput {
    pub text: String,
    #[serde(default)]
    pub verify: bool,
    pub apply: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct TaskPlan {
    pub project: String,
    pub parent: u64,
    pub parent_subject: String,
    pub priority: Priority,
    pub verify: bool,
    pub rows: Vec<PlanRow>,
    pub skipped_lines: Vec<usize>,
    pub applied: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct PlanRow {
    pub number: usize,
    pub line: usize,
    pub id: u64,
    pub subject: String,
    pub description: String,
    pub blocked_by: Vec<u64>,
    pub expected: Option<String>,
}

struct Step {
    number: usize,
    line: usize,
    subject: String,
    description: String,
    after: Vec<usize>,
    expected: Option<String>,
}

fn invalid(message: impl Into<String>) -> StoreError {
    StoreError::InvalidQuery(message.into())
}

fn at(line: usize, message: impl fmt::Display) -> StoreError {
    invalid(format!("Строка {line}. {message}"))
}

fn title_key(subject: &str) -> String {
    subject
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn step_fields(item: ImportItem, number: usize, verify: bool) -> Result<Step> {
    let line = item.line;
    let mut after = Vec::new();
    let mut expected = None;
    let mut description = Vec::new();
    for (i, raw) in item.description.lines().enumerate() {
        let n = line + i + 1;
        let (key, value) = raw.split_once(':').unwrap_or(("", ""));
        let value = value.trim();
        // parse_checklist already removed the common indent. Fields nested
        // under a note, e.g. an example of a different check, stay prose.
        match key.trim_end().to_lowercase().as_str() {
            "после" | "after" => {
                if !after.is_empty() {
                    return Err(at(
                        n,
                        "Перечислите зависимости в одной строке через запятую.",
                    ));
                }
                for part in value.split(',') {
                    let Some(dep) = part
                        .trim()
                        .parse::<usize>()
                        .ok()
                        .filter(|d| *d > 0 && *d < number)
                    else {
                        return Err(at(
                            n,
                            "После двоеточия укажите номера предыдущих пунктов через запятую.",
                        ));
                    };
                    if !after.contains(&dep) {
                        after.push(dep);
                    }
                }
                after.sort_unstable();
            }
            "ожидается" | "expected" if verify => {
                if expected.is_some() || value.is_empty() {
                    return Err(at(n, "Нужна одна непустая строка с ожидаемым выводом."));
                }
                expected = Some(value.to_owned());
            }
            _ => description.push(raw),
        }
    }
    if verify && expected.is_none() {
        return Err(at(
            line,
            "Для проверки добавьте под пунктом строку с отступом «Ожидается: результат».",
        ));
    }
    Ok(Step {
        number,
        line,
        subject: item.subject,
        description: description.join("\n").trim_end().to_owned(),
        after,
        expected,
    })
}

fn parse(text: &str, verify: bool) -> Result<(Vec<Step>, Vec<usize>)> {
    if text.len() > MAX_TEXT_BYTES {
        return Err(invalid("План превышает 64 КиБ. Разделите его на части."));
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // Normalize only top-level markers, retaining line numbers and indentation.
    // Hidden export metadata must not change the destination, owners or mode.
    let mut list = String::with_capacity(text.len());
    let mut skipped_lines = Vec::new();
    let mut count = 0;
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with(['#', ' ', '\t']) {
            list.push_str(line);
        } else {
            count += 1;
            if count > MAX_STEPS {
                return Err(invalid("В одном плане может быть до 50 пунктов."));
            }
            let (marker, rest) = line.split_once([' ', '\t']).unwrap_or((line, ""));
            if !matches!(marker, "-" | "*") {
                let number = marker
                    .strip_suffix(['.', ')'])
                    .and_then(|n| n.parse::<usize>().ok());
                if number != Some(count) {
                    return Err(at(
                        i + 1,
                        format!(
                            "Начните пункт с «- » или «{count}. ». Перед описанием поставьте отступ."
                        ),
                    ));
                }
            }
            let rest = rest.trim_start();
            if rest.starts_with("[x]") || rest.starts_with("[X]") {
                skipped_lines.push(i + 1);
            }
            list.push_str("- ");
            list.push_str(rest);
        }
        list.push('\n');
    }
    let items = crate::import::parse_checklist(&list).map_err(|e| {
        at(
            e.line,
            "Начните пункт с «- » и названия. Перед описанием поставьте отступ.",
        )
    })?;
    let mut steps = Vec::new();
    let mut titles = BTreeMap::new();
    for (i, item) in items.into_iter().enumerate() {
        if skipped_lines.contains(&item.line) {
            continue;
        }
        let key = title_key(&item.subject);
        if let Some(first) = titles.insert(key, item.line) {
            return Err(at(
                item.line,
                format!("Название повторяет строку {first}. Уточните название."),
            ));
        }
        let step = step_fields(item, i + 1, verify)?;
        for dep in &step.after {
            if !steps.iter().any(|s: &Step| s.number == *dep) {
                return Err(at(
                    step.line,
                    format!("Пункт {dep} уже отмечен выполненным. Уточните зависимость."),
                ));
            }
        }
        steps.push(step);
    }
    if steps.is_empty() {
        return Err(invalid(
            "Добавьте хотя бы один незавершённый пункт с «- » в начале строки.",
        ));
    }
    Ok((steps, skipped_lines))
}

impl Store {
    pub fn task_plan(&self, project: &str, parent: u64, input: PlanInput) -> Result<TaskPlan> {
        let (steps, skipped_lines) = parse(&input.text, input.verify)?;
        let dir = self.project_dir(project)?;
        // Preview reads one atomic snapshot. Apply rechecks the proposal under
        // the same lock as ordinary creates, claims and workflow transitions.
        let _lock = input
            .apply
            .as_ref()
            .map(|_| acquire_lock(&dir))
            .transpose()?;
        let mut data = self.load_tasks(&dir, project)?;
        let source = data
            .tasks
            .iter()
            .find(|t| t.id == parent && t.status != Status::Deleted)
            .ok_or_else(|| StoreError::TaskNotFound(parent, project.to_owned()))?;
        let end = data
            .next_id
            .checked_add(steps.len() as u64)
            .filter(|_| data.tasks.last().is_none_or(|t| t.id < data.next_id))
            .ok_or_else(|| invalid("Не удалось выделить номера подзадач."))?;
        let siblings: BTreeMap<_, _> = data
            .tasks
            .iter()
            .filter(|t| {
                t.status != Status::Deleted && data.work.parents.get(&t.id) == Some(&parent)
            })
            .map(|t| (title_key(&t.subject), t.id))
            .collect();
        let mut ids = BTreeMap::new();
        let mut rows = Vec::with_capacity(steps.len());
        for (i, step) in steps.into_iter().enumerate() {
            if let Some(id) = siblings.get(&title_key(&step.subject)) {
                return Err(StoreError::WorkspaceConflict(format!(
                    "Строка {}. У этой задачи уже есть подзадача #{id} с таким названием. Сверьте список.",
                    step.line
                )));
            }
            let id = data.next_id + i as u64;
            ids.insert(step.number, id);
            rows.push(PlanRow {
                number: step.number,
                line: step.line,
                id,
                subject: step.subject,
                description: step.description,
                expected: step.expected,
                blocked_by: step.after.iter().map(|n| ids[n]).collect(),
            });
        }
        // IDs shown in the preview are provisional. A new task, even one
        // outside this family, changes them and invalidates the old token.
        let binding = serde_json::to_vec(&(
            "task-plan-v1",
            project,
            parent,
            &source.created_at,
            &source.updated_at,
            &source.subject,
            &source.description,
            &source.result,
            source.priority,
            source.status,
            input.verify,
            &input.text,
            &rows,
        ))
        .map_err(|_| invalid("Не удалось сверить план."))?;
        let token = crate::sha256::hex(&binding);
        let mut plan = TaskPlan {
            project: project.to_owned(),
            parent,
            parent_subject: source.subject.clone(),
            priority: source.priority,
            verify: input.verify,
            rows,
            skipped_lines,
            applied: false,
            token: None,
        };
        let Some(apply) = input.apply else {
            plan.token = Some(token);
            return Ok(plan);
        };
        if apply != token {
            return Err(StoreError::WorkspaceConflict(
                "План или данные проекта изменились. Повторите предпросмотр.".into(),
            ));
        }
        let ts = now();
        for row in &plan.rows {
            let mut task = new_task(
                row.id,
                project,
                &row.subject,
                &row.description,
                Status::Backlog,
                WorkType::General,
                plan.priority,
                None,
                row.blocked_by.clone(),
                ts.clone(),
            );
            if let Some(expected) = &row.expected {
                workflow::start(&mut task, expected.clone())?;
            }
            data.push_created(task);
            project_work::set_parent(&mut data, row.id, Some(parent))?;
        }
        data.next_id = end;
        project_work::save(&dir, &mut data)?;
        plan.applied = true;
        Ok(plan)
    }
}
