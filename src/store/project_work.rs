//! Project processes share the task transaction so a trigger and its generated cards commit together.
use super::*;
use chrono::{Datelike, Days, Local, TimeZone, Weekday};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) mod critical;

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct ProjectWork {
    #[serde(skip_serializing_if = "critical::History::is_empty")]
    timing: critical::History,
    #[serde(skip_serializing_if = "team::budget::Budget::is_empty")]
    pub(super) budget: team::budget::Budget,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) builds: Vec<workspace::Build>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) assignments: team::History,
    /// #99: aggregated usage of compacted-away completed attempts, so the
    /// budget stays exact without scanning (or storing) the full history.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) compacted: BTreeMap<u64, team::budget::Compacted>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) sources: BTreeMap<u64, knowledge::SourceBook>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) jira: BTreeMap<u64, jira::JiraSnapshot>,
    pub(super) parents: BTreeMap<u64, u64>,
    templates: Vec<Template>,
    decisions: Vec<Decision>,
    submissions: Vec<Submission>,
    rules: Vec<Rule>,
    runs: Vec<Run>,
    timeline: BTreeMap<u64, Vec<Stage>>,
}

impl ProjectWork {
    // A reopen followed by completion can occur within the same timestamp.
    pub(super) fn stage_count(&self, id: u64) -> usize {
        self.timeline.get(&id).map_or(0, Vec::len)
    }

    /// Never volunteer a previously worked, reviewed or approved card.
    pub(super) fn fresh_for_offer(&self, id: u64) -> bool {
        self.timeline.get(&id).is_none_or(|history| {
            history.iter().all(|stage| {
                matches!(
                    stage.status,
                    Status::Backlog | Status::Refinement | Status::Pending
                ) && matches!(
                    stage.work_type,
                    WorkType::General
                        | WorkType::Analysis
                        | WorkType::Design
                        | WorkType::Development
                )
            })
        }) && !self.decisions.iter().any(|d| d.task == id)
            && !self.submissions.iter().any(|s| s.task == id)
    }

    fn open_questions(&self) -> impl Iterator<Item = &Decision> {
        self.decisions.iter().filter(|d| d.open())
    }

    fn pending_materials(&self) -> impl Iterator<Item = &Submission> {
        // A decision on the latest version never makes an earlier draft actionable again.
        let mut seen = BTreeSet::new();
        self.submissions
            .iter()
            .rev()
            .filter(move |s| seen.insert(s.task) && s.verdict.is_none())
    }

    pub(super) fn unanswered(&self) -> impl Iterator<Item = (usize, u64, &str, i64)> {
        self.decisions
            .iter()
            .enumerate()
            .filter(|(_, q)| q.open())
            .map(|(index, q)| (index, q.task, q.assignee.as_str(), q.asked_at))
    }

    pub(super) fn undecided_versions(&self) -> impl Iterator<Item = (u64, u32, i64)> + '_ {
        self.pending_materials().map(|s| (s.task, s.version, s.at))
    }

    /// Count the same actions as decisions_inbox(true) without materializing any question text.
    pub(super) fn inbox_count(&self, tasks: &[Task]) -> usize {
        let mut actions = self
            .open_questions()
            .map(|q| q.task)
            .chain(self.pending_materials().map(|s| s.task))
            .peekable();
        if actions.peek().is_none() {
            return 0;
        }
        let visible: BTreeSet<_> = tasks
            .iter()
            .filter(|t| t.status != Status::Deleted)
            .map(|t| t.id)
            .collect();
        actions.filter(|id| visible.contains(id)).count()
    }

    pub(super) fn pending_actions(&self, mut add: impl FnMut(u64, String)) {
        for d in self.open_questions() {
            add(d.task, format!("Вопрос · {} · {}", d.assignee, d.question));
        }
        for s in self.pending_materials() {
            add(
                s.task,
                format!(
                    "Материалы · {} · версия {} ждёт решения",
                    s.author, s.version
                ),
            );
        }
    }

    pub(super) fn had_analysis(&self, id: u64) -> bool {
        self.timeline.get(&id).is_some_and(|stages| {
            stages
                .iter()
                .any(|stage| stage.work_type == WorkType::Analysis)
        })
    }

    /// Keep process-specific presentation here so readers never need the entire project report.
    pub(super) fn evidence(&self, id: u64, mut add: impl FnMut(&'static str, String, String)) {
        for d in self
            .decisions
            .iter()
            .rev()
            .filter(|d| d.task == id && d.cancelled_at.is_none())
        {
            let (kind, response) = match &d.answer {
                Some(a) => ("decision", format!("Ответ ({}): {}", a.actor, a.text)),
                None => ("question", d.choices.join(" / ")),
            };
            add(
                kind,
                format!("{} · {}", d.assignee, d.id),
                format!("{}\n{}", d.question, response),
            );
        }
        for s in self.submissions.iter().rev().filter(|s| s.task == id) {
            let verdict = match &s.verdict {
                Some(v) => format!(
                    "{} ({}): {}",
                    if v.accepted {
                        "Принято"
                    } else {
                        "Возврат"
                    },
                    v.actor,
                    v.note
                ),
                None => "Без решения".into(),
            };
            add(
                "submission",
                format!("v{} · {}", s.version, s.author),
                format!("{}\n{}", s.summary, verdict),
            );
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    subject: String,
    #[serde(default)]
    owner: String,
    #[serde(default)]
    expected: String,
    /// One-based references to earlier steps.
    #[serde(default)]
    after: Vec<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Template {
    id: String,
    name: String,
    steps: Vec<Step>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Decision {
    id: String,
    task: u64,
    assignee: String,
    question: String,
    choices: Vec<String>,
    asked_at: i64,
    #[serde(default)]
    cancelled_at: Option<i64>,
    answer: Option<Answer>,
}

impl Decision {
    fn open(&self) -> bool {
        self.answer.is_none() && self.cancelled_at.is_none()
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Answer {
    actor: String,
    text: String,
    at: i64,
    #[serde(default)]
    channel: AnswerChannel,
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerChannel {
    #[default]
    Board,
    Slack,
    Telegram,
}

#[derive(Debug, Serialize, Deserialize)]
struct Submission {
    task: u64,
    version: u32,
    author: String,
    summary: String,
    files: Vec<Attachment>,
    at: i64,
    verdict: Option<Verdict>,
}
#[derive(Debug, Serialize, Deserialize)]
struct Verdict {
    accepted: bool,
    actor: String,
    note: String,
    at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Frequency {
    Once,
    Daily,
    Weekly,
    FirstWeekday,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Trigger {
    Calendar { first_at: i64, frequency: Frequency },
    Approval { task: u64 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Rule {
    id: String,
    name: String,
    template: String,
    trigger: Trigger,
    enabled: bool,
    next_at: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Run {
    key: String,
    rule: Option<String>,
    template: String,
    parent: u64,
    at: i64,
    cause: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Stage {
    status: Status,
    work_type: WorkType,
    at: i64,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Ask {
        task: u64,
        assignee: String,
        question: String,
        #[serde(default)]
        choices: Vec<String>,
    },
    Answer {
        decision: String,
        actor: String,
        text: String,
        #[serde(default)]
        channel: AnswerChannel,
    },
    CreateTemplate {
        name: String,
        steps: Vec<Step>,
    },
    Launch {
        template: String,
        request_id: String,
    },
    Parent {
        task: u64,
        parent: Option<u64>,
    },
    Submit {
        task: u64,
        author: String,
        summary: String,
        files: Vec<String>,
        previous: u32,
    },
    Judge {
        task: u64,
        version: u32,
        accepted: bool,
        actor: String,
        #[serde(default)]
        note: String,
    },
    AddRule {
        name: String,
        template: String,
        trigger: Trigger,
    },
    Toggle {
        rule: String,
        enabled: bool,
    },
}

fn invalid(s: &str) -> StoreError {
    StoreError::InvalidProcess(s.into())
}
fn conflict(s: &str) -> StoreError {
    StoreError::Workflow(s.into())
}
fn uid() -> String {
    uuid::Uuid::new_v4().to_string()
}
fn required(s: &str, max: usize) -> Result<String> {
    let s = s.trim();
    if s.is_empty() || s.chars().count() > max {
        return Err(invalid("Пустое или слишком длинное поле"));
    }
    Ok(s.into())
}
fn task_ref(data: &TasksFile, id: u64) -> Result<&Task> {
    data.tasks
        .iter()
        .find(|t| t.id == id && t.status != Status::Deleted)
        .ok_or_else(|| StoreError::TaskNotFound(id, data.project.clone()))
}
fn template(data: &TasksFile, id: &str) -> Result<Template> {
    data.work
        .templates
        .iter()
        .find(|t| t.id == id)
        .cloned()
        .ok_or_else(|| invalid("Шаблон не найден"))
}

/// All producers (UI, agent, CLI, review, verified workflow) pass through this boundary.
pub(super) fn save(dir: &Path, data: &mut TasksFile) -> Result<()> {
    // #105: refuse to overwrite a newer schema, then stamp the version this
    // binary writes so a future downgrade can detect fields it cannot keep.
    if data.schema_version > super::TASKS_SCHEMA_VERSION {
        return Err(super::StoreError::SchemaTooNew(
            data.schema_version,
            super::TASKS_SCHEMA_VERSION,
        ));
    }
    data.schema_version = super::TASKS_SCHEMA_VERSION;
    let at = Utc::now().timestamp();
    for task in &data.tasks {
        let history = data.work.timeline.entry(task.id).or_default();
        if !history
            .last()
            .is_some_and(|s| s.status == task.status && s.work_type == task.work_type)
        {
            if task.status == Status::Deleted {
                for d in &mut data.work.decisions {
                    if d.task == task.id && d.answer.is_none() && d.cancelled_at.is_none() {
                        d.cancelled_at = Some(at);
                    }
                }
                data.work
                    .parents
                    .retain(|child, parent| *child != task.id && *parent != task.id);
                for rule in &mut data.work.rules {
                    if matches!(rule.trigger, Trigger::Approval { task: id } if id == task.id) {
                        rule.enabled = false;
                    }
                }
            }
            history.push(Stage {
                status: task.status,
                work_type: task.work_type,
                at,
            });
        }
    }
    team::offers::prune(data);
    team::budget::compact(data);
    critical::observe(data, at);
    write_json_atomic(dir, "tasks.json", data)
}

fn launch(
    data: &mut TasksFile,
    template_id: &str,
    key: String,
    rule: Option<String>,
    cause: String,
    at: i64,
) -> Result<u64> {
    if let Some(run) = data.work.runs.iter().find(|r| r.key == key) {
        if run.template != template_id {
            return Err(conflict("Ключ запуска уже использован для другого шаблона"));
        }
        return Ok(run.parent);
    }
    let tpl = template(data, template_id)?;
    let ts = now();
    let parent = data.next_id;
    let end = parent
        .checked_add(tpl.steps.len() as u64 + 1)
        .ok_or_else(|| invalid("Исчерпаны номера задач"))?;
    data.push_created(new_task(
        parent,
        &data.project,
        &tpl.name,
        "",
        Status::Backlog,
        WorkType::General,
        Priority::default(),
        None,
        vec![],
        ts.clone(),
    ));
    for (i, s) in tpl.steps.iter().enumerate() {
        let id = parent + 1 + i as u64;
        let dependencies = s.after.iter().map(|n| parent + *n as u64).collect();
        let owner = (!s.owner.is_empty()).then(|| s.owner.clone());
        data.push_created(new_task(
            id,
            &data.project,
            &s.subject,
            &s.expected,
            Status::Pending,
            WorkType::General,
            Priority::default(),
            owner,
            dependencies,
            ts.clone(),
        ));
        data.work.parents.insert(id, parent);
    }
    data.next_id = end;
    data.work.runs.push(Run {
        key,
        rule,
        template: template_id.into(),
        parent,
        at,
        cause,
    });
    Ok(parent)
}

fn first_weekday(date: chrono::NaiveDate) -> bool {
    let day = date.weekday();
    day != Weekday::Sat
        && day != Weekday::Sun
        && (date.day() == 1 || (day == Weekday::Mon && date.day() <= 3))
}

fn next_time(first: i64, frequency: Frequency, after: i64) -> Option<i64> {
    if first > after {
        return Some(first);
    }
    if frequency == Frequency::Once {
        return None;
    }
    let anchor = Local.timestamp_opt(first, 0).single()?;
    let today = Local.timestamp_opt(after, 0).single()?.date_naive();
    // Scan forward from the current date, coalescing any missed periods after downtime.
    for n in 0..=35 {
        let date = today.checked_add_days(Days::new(n))?;
        let day = date.weekday();
        let matches = match frequency {
            Frequency::Daily => true,
            Frequency::Weekly => day == anchor.weekday(),
            Frequency::FirstWeekday => first_weekday(date),
            Frequency::Once => false,
        };
        if matches {
            let local = date.and_time(anchor.time());
            // The first occurrence wins on fall-back. Spring-forward gaps move one hour.
            if let Some(time) = Local.from_local_datetime(&local).earliest().or_else(|| {
                Local
                    .from_local_datetime(&(local + chrono::Duration::hours(1)))
                    .earliest()
            }) && time.timestamp() > after
            {
                return Some(time.timestamp());
            }
        }
    }
    None
}

/// Format a calendar launch label without panicking on a DST hole. A local
/// time may be ambiguous (fall-back) or non-existent (spring-forward); neither
/// may abort the tick for every other project. Fall back to UTC when the zone
/// cannot map the instant at all.
fn launch_time_label<Tz: TimeZone>(tz: &Tz, due_at: i64) -> String
where
    Tz::Offset: std::fmt::Display,
{
    if let Some(dt) = tz.timestamp_opt(due_at, 0).latest() {
        return dt.format("%F %R %Z").to_string();
    }
    chrono::DateTime::from_timestamp(due_at, 0)
        .map(|dt| dt.format("%F %R UTC").to_string())
        .unwrap_or_else(|| format!("timestamp {due_at}"))
}

pub(super) fn set_parent(data: &mut TasksFile, task: u64, parent: Option<u64>) -> Result<()> {
    task_ref(data, task)?;
    if let Some(parent) = parent {
        task_ref(data, parent)?;
        let mut path = BTreeSet::from([task]);
        let mut current = Some(parent);
        while let Some(id) = current {
            if !path.insert(id) {
                return Err(invalid("Цикл в дереве задач"));
            }
            current = data.work.parents.get(&id).copied();
        }
        data.work.parents.insert(task, parent);
    } else {
        data.work.parents.remove(&task);
    }
    Ok(())
}

fn apply(data: &mut TasksFile, action: Action, at: i64) -> Result<Value> {
    match action {
        Action::Ask {
            task,
            assignee,
            question,
            choices,
        } => {
            task_ref(data, task)?;
            let assignee = required(&assignee, 100)?;
            let question = required(&question, 4000)?;
            let choices = choices
                .iter()
                .map(|c| required(c, 200))
                .collect::<Result<Vec<_>>>()?;
            if choices.len() > 12 || choices.iter().collect::<BTreeSet<_>>().len() != choices.len()
            {
                return Err(invalid("Допускается до 12 различных вариантов"));
            }
            let id = uid();
            data.work.decisions.push(Decision {
                id: id.clone(),
                task,
                assignee,
                question,
                choices,
                asked_at: at,
                cancelled_at: None,
                answer: None,
            });
            Ok(json!({"id":id}))
        }
        Action::Answer {
            decision,
            actor,
            text,
            channel,
        } => {
            let answer = required(&text, 4000)?;
            let d = data
                .work
                .decisions
                .iter()
                .find(|d| d.id == decision)
                .ok_or_else(|| invalid("Вопрос не найден"))?;
            task_ref(data, d.task)?;
            if d.cancelled_at.is_some() {
                return Err(conflict("Запрос решения закрыт при удалении карточки"));
            }
            let d = data
                .work
                .decisions
                .iter_mut()
                .find(|d| d.id == decision)
                .unwrap();
            if actor.trim() != d.assignee {
                return Err(conflict("Ответ ожидается от другого адресата"));
            }
            if !d.choices.is_empty() && !d.choices.contains(&answer) {
                return Err(invalid("Выберите предложенный вариант"));
            }
            if let Some(a) = &d.answer {
                if a.text != answer {
                    return Err(conflict("Ответ уже записан"));
                }
            } else {
                d.answer = Some(Answer {
                    actor: d.assignee.clone(),
                    text: answer,
                    at,
                    channel,
                });
            }
            Ok(json!({"id":d.id}))
        }
        Action::CreateTemplate { name, mut steps } => {
            let name = required(&name, 200)?;
            if steps.is_empty() || steps.len() > 80 {
                return Err(invalid("В шаблоне должно быть от 1 до 80 шагов"));
            }
            for (i, s) in steps.iter_mut().enumerate() {
                s.subject = required(&s.subject, 300)?;
                s.owner = s.owner.trim().into();
                if s.owner.len() > 200
                    || s.expected.len() > 8000
                    || s.after.iter().any(|d| *d == 0 || *d > i)
                {
                    return Err(invalid(
                        "Шаг может зависеть только от предыдущих шагов; проверьте длину полей",
                    ));
                }
                s.after.sort_unstable();
                s.after.dedup();
            }
            let id = uid();
            data.work.templates.push(Template {
                id: id.clone(),
                name,
                steps,
            });
            Ok(json!({"id":id}))
        }
        Action::Launch {
            template,
            request_id,
        } => {
            let key = format!("manual:{}", required(&request_id, 100)?);
            Ok(json!({"parent":launch(data,&template,key,None,"Вручную".into(),at)?}))
        }
        Action::Parent { task, parent } => {
            set_parent(data, task, parent)?;
            Ok(json!({"task":task}))
        }
        Action::Submit {
            task,
            author,
            summary,
            files,
            previous,
        } => {
            let t = task_ref(data, task)?;
            if t.status == Status::Completed {
                return Err(conflict("Задача завершена"));
            }
            let last = data.work.submissions.iter().rev().find(|s| s.task == task);
            if previous != last.map_or(0, |s| s.version) {
                return Err(conflict("Уже существует более новая версия"));
            }
            let author = required(&author, 100)?;
            let summary = required(&summary, 8000)?;
            let mut selected = vec![];
            for file in files.iter().collect::<BTreeSet<_>>() {
                selected.push(
                    t.attachments
                        .iter()
                        .find(|a| &a.file == file)
                        .ok_or_else(|| invalid("Этот файл не прикреплён к задаче"))?
                        .clone(),
                );
            }
            let version = previous
                .checked_add(1)
                .ok_or_else(|| invalid("Исчерпаны номера версий"))?;
            data.work.submissions.push(Submission {
                task,
                version,
                author,
                summary,
                files: selected,
                at,
                verdict: None,
            });
            Ok(json!({"version":version}))
        }
        Action::Judge {
            task,
            version,
            accepted,
            actor,
            note,
        } => {
            task_ref(data, task)?;
            let actor = required(&actor, 100)?;
            let note = if accepted {
                note.trim().to_owned()
            } else {
                required(&note, 4000)?
            };
            if note.chars().count() > 4000 {
                return Err(invalid("Слишком длинный комментарий"));
            }
            let s = data
                .work
                .submissions
                .iter_mut()
                .rev()
                .find(|s| s.task == task)
                .ok_or_else(|| invalid("Нет версии на приёмку"))?;
            if s.version != version {
                return Err(conflict("Появилась более новая версия"));
            }
            if let Some(v) = &s.verdict {
                if v.accepted == accepted && v.actor == actor && v.note == note {
                    return Ok(json!({"version":version}));
                }
                return Err(conflict("Решение по версии уже принято"));
            }
            s.verdict = Some(Verdict {
                accepted,
                actor,
                note,
                at,
            });
            if accepted {
                let rules = data
                    .work
                    .rules
                    .iter()
                    .filter(|r| {
                        r.enabled && matches!(r.trigger,Trigger::Approval{task:id} if id==task)
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                for r in rules {
                    launch(
                        data,
                        &r.template,
                        format!("approval:{}:{task}:{version}", r.id),
                        Some(r.id),
                        format!("Принята версия {version} задачи #{task}"),
                        at,
                    )?;
                }
            }
            Ok(json!({"version":version}))
        }
        Action::AddRule {
            name,
            template: tpl,
            trigger,
        } => {
            template(data, &tpl)?;
            let name = required(&name, 200)?;
            let next_at = match trigger {
                Trigger::Approval { task } => {
                    task_ref(data, task)?;
                    None
                }
                Trigger::Calendar {
                    first_at,
                    frequency,
                } => {
                    let start = Local
                        .timestamp_opt(first_at, 0)
                        .single()
                        .ok_or_else(|| invalid("Некорректная дата"))?;
                    if !(1970..=2200).contains(&start.year()) {
                        return Err(invalid("Дата вне диапазона"));
                    }
                    if frequency == Frequency::FirstWeekday && !first_weekday(start.date_naive()) {
                        next_time(first_at, frequency, first_at)
                    } else {
                        Some(first_at)
                    }
                }
            };
            let id = uid();
            data.work.rules.push(Rule {
                id: id.clone(),
                name,
                template: tpl,
                trigger,
                enabled: true,
                next_at,
            });
            Ok(json!({"id":id}))
        }
        Action::Toggle { rule, enabled } => {
            let r = data
                .work
                .rules
                .iter_mut()
                .find(|r| r.id == rule)
                .ok_or_else(|| invalid("Правило не найдено"))?;
            if enabled
                && !r.enabled
                && let Trigger::Calendar {
                    first_at,
                    frequency,
                } = r.trigger
            {
                if frequency == Frequency::Once && first_at <= at {
                    return Err(conflict("Срок однократного правила уже прошёл"));
                }
                if !r.next_at.is_some_and(|t| t > at) {
                    r.next_at = next_time(first_at, frequency, at);
                }
            }
            r.enabled = enabled;
            Ok(json!({"id":r.id}))
        }
    }
}

fn weekly_report(data: &TasksFile, end: i64) -> Value {
    let start = end - 7 * 86400;
    let mut seconds = BTreeMap::<&str, i64>::new();
    let mut completed = 0;
    let mut returns = 0;
    let mut first = None;
    let mut delays = Vec::new();
    for (id, stages) in &data.work.timeline {
        let mut waiting = 0;
        if let Some(s) = stages.first() {
            first = Some(first.map_or(s.at, |f: i64| f.min(s.at)));
        }
        for (i, s) in stages.iter().enumerate() {
            let until = stages.get(i + 1).map_or(end, |n| n.at).min(end);
            let elapsed = (until - s.at.max(start)).max(0);
            if !matches!(s.status, Status::Deleted | Status::Completed) {
                *seconds.entry(s.status.as_str()).or_default() += elapsed;
                if matches!(s.status, Status::Review | Status::Blocked | Status::Pending) {
                    waiting += elapsed
                }
            }
            if i > 0 && s.at >= start && s.at <= end {
                let prev = &stages[i - 1];
                if s.status == Status::Completed && prev.status != s.status {
                    completed += 1;
                }
                if (prev.status == Status::Review && s.status == Status::InProgress)
                    || (prev.work_type == WorkType::Testing && s.work_type == WorkType::Development)
                {
                    returns += 1;
                }
            }
        }
        if waiting > 0 {
            delays.push((*id, waiting));
        }
    }
    delays.sort_by_key(|(id, secs)| (std::cmp::Reverse(*secs), *id));
    delays.truncate(5);
    let decision_wait: i64 = data
        .work
        .decisions
        .iter()
        .map(|d| {
            let until = d
                .answer
                .as_ref()
                .map(|a| a.at)
                .or(d.cancelled_at)
                .unwrap_or(end)
                .min(end);
            (until - d.asked_at.max(start)).max(0)
        })
        .sum();
    let material_returns = data
        .work
        .submissions
        .iter()
        .filter(|s| {
            s.verdict
                .as_ref()
                .is_some_and(|v| !v.accepted && v.at >= start && v.at <= end)
        })
        .count();
    let within = |at: i64| (start..=end).contains(&at);
    let work = &data.work;
    let answers = work
        .decisions
        .iter()
        .filter_map(|d| d.answer.as_ref())
        .filter(|a| within(a.at));
    let runs = work.runs.iter().filter(|r| within(r.at));
    let usage = json!({
        "asked": work.decisions.iter().filter(|d| within(d.asked_at)).count(),
        "answered": answers.clone().count(),
        "slack_answers": answers.clone().filter(|a| a.channel == AnswerChannel::Slack).count(),
        "telegram_answers": answers.filter(|a| a.channel == AnswerChannel::Telegram).count(),
        "manual_runs": runs.clone().filter(|r| r.rule.is_none()).count(),
        "calendar_runs": runs.clone().filter(|r| r.key.starts_with("calendar:")).count(),
        "approval_runs": runs.filter(|r| r.key.starts_with("approval:")).count(),
        "submitted": work.submissions.iter().filter(|s| within(s.at)).count(),
        "accepted": work.submissions.iter().filter_map(|s| s.verdict.as_ref()).filter(|v| within(v.at) && v.accepted).count(),
        "children_now": work.parents.len(),
        "parents_now": work.parents.values().collect::<BTreeSet<_>>().len(),
    });
    json!({"start":start,"end":end,"observed_from":first,"stage_seconds":seconds,"completed":completed,
        "workflow_returns":returns,"material_returns":material_returns,"decision_wait_seconds":decision_wait,"longest_wait":delays,"usage":usage})
}

impl Store {
    /// Cards and process records share one snapshot. An unreadable registry
    /// suppresses advisory progress signals without making cards unavailable.
    pub fn board_snapshot(&self, project: &str) -> Result<Value> {
        let dir = self.project_dir(project)?;
        let data = self.load_tasks(&dir, project)?;
        let selected = data.tasks.iter().filter(|t| t.status != Status::Deleted);
        let tasks = self.batch_views(&data, selected);
        let visible: BTreeSet<_> = tasks.iter().map(|t| t.task.id).collect();
        let ts = now();
        let activity = team::board_activity(&data, &ts, || self.load_agents(&dir, project).ok());
        let questions: Vec<_> = data.work.open_questions()
            .filter(|d| visible.contains(&d.task))
            .map(|d| json!({"task": d.task, "id": d.id, "assignee": d.assignee, "question": d.question}))
            .collect();
        let materials: Vec<_> = data
            .work
            .pending_materials()
            .filter(|s| visible.contains(&s.task))
            .map(|s| json!({"task": s.task, "version": s.version, "author": s.author}))
            .collect();
        Ok(
            json!({"project": project, "tasks": tasks, "activity":activity,
                "plan_review": plan::review::board_signals(&data),
                "attention": {"questions": questions, "materials": materials}}),
        )
    }

    pub fn process_action(&self, project: &str, action: Action) -> Result<Value> {
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let result = apply(&mut data, action, Utc::now().timestamp())?;
        save(&dir, &mut data)?;
        Ok(result)
    }

    pub fn process_overview(&self, project: &str) -> Result<Value> {
        let data = self.load_tasks(&self.project_dir(project)?, project)?;
        let work = &data.work;
        let tasks=data.tasks.iter().filter(|t|t.status!=Status::Deleted).map(|t|
            json!({"id":t.id,"subject":t.subject,"status":t.status,"owner":t.owner,"blocked_by":t.blocked_by,"attachments":t.attachments})
        ).collect::<Vec<_>>();
        Ok(
            json!({"project":project,"tasks":tasks,"parents":work.parents,"templates":work.templates,
            "decisions":work.decisions,"submissions":work.submissions,"rules":work.rules,"runs":work.runs,
            "report":weekly_report(&data,Utc::now().timestamp())}),
        )
    }

    pub fn decisions_inbox(&self, include_materials: bool) -> Result<Value> {
        let mut open = Vec::new();
        let mut materials = Vec::new();
        let mut unavailable = Vec::new();
        for p in self.project_list()? {
            let Ok(data) = self
                .project_dir(&p.name)
                .and_then(|dir| self.load_tasks(&dir, &p.name))
            else {
                unavailable.push(p.name);
                continue;
            };
            for d in data.work.open_questions() {
                if let Ok(t) = task_ref(&data, d.task) {
                    open.push(json!({"project":p.name,"subject":t.subject,"decision":d}));
                }
            }
            if include_materials {
                for s in data.work.pending_materials() {
                    if let Ok(t) = task_ref(&data, s.task) {
                        // Keep content and attachments on the original project.
                        materials.push(json!({
                            "project": p.name, "task": t.id, "subject": t.subject,
                            "version": s.version, "author": s.author, "at": s.at,
                        }));
                    }
                }
            }
        }
        open.sort_by_key(|v| v["decision"]["asked_at"].as_i64());
        let mut inbox = json!({"open":open, "unavailable":unavailable});
        if include_materials {
            materials.sort_by_key(|v| v["at"].as_i64());
            inbox["materials"] = Value::Array(materials);
        }
        Ok(inbox)
    }

    fn tick_processes(&self, project: &str, at: i64) -> Result<()> {
        let dir = self.project_dir(project)?;
        let needs_write = |d: &TasksFile| {
            d.tasks.iter().any(|t| !d.work.timeline.contains_key(&t.id))
                || d.work
                    .rules
                    .iter()
                    .any(|r| r.enabled && r.next_at.is_some_and(|n| n <= at))
        };
        if !needs_write(&self.load_tasks(&dir, project)?) {
            return Ok(());
        }
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        if !needs_write(&data) {
            return Ok(());
        }
        let due = data
            .work
            .rules
            .iter()
            .enumerate()
            .filter(|(_, r)| r.enabled && r.next_at.is_some_and(|n| n <= at))
            .map(|(i, r)| (i, r.clone()))
            .collect::<Vec<_>>();
        for (i, r) in due {
            if let Trigger::Calendar {
                first_at,
                frequency,
            } = r.trigger
            {
                let due_at = r.next_at.unwrap();
                launch(
                    &mut data,
                    &r.template,
                    format!("calendar:{}:{due_at}", r.id),
                    Some(r.id),
                    format!("{} · {}", r.name, launch_time_label(&Local, due_at)),
                    at,
                )?;
                let next = next_time(first_at, frequency, at);
                data.work.rules[i].next_at = next;
                data.work.rules[i].enabled = next.is_some();
            }
        }
        save(&dir, &mut data)
    }
}

pub async fn scheduler(store: Store) {
    loop {
        let s = store.clone();
        let tick = tokio::task::spawn_blocking(move || -> Result<()> {
            for p in s.project_list()? {
                if let Err(e) = s.tick_processes(&p.name, Utc::now().timestamp()) {
                    eprintln!("processes {}: {e}", p.name);
                }
            }
            Ok(())
        })
        .await;
        match tick {
            Ok(Ok(())) => {}
            Ok(Err(e)) => eprintln!("processes: {e}"),
            Err(e) => eprintln!("process worker: {e}"),
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn setup() -> (TempDir, Store) {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        store.project_create("p").unwrap();
        store
            .task_create("p", "Source", "", None, None, None, None)
            .unwrap();
        (dir, store)
    }

    fn action(store: &Store, value: Value) -> Result<Value> {
        store.process_action("p", serde_json::from_value(value).unwrap())
    }

    fn make_template(store: &Store) -> Value {
        action(
            store,
            json!({"action":"create_template","name":"Publication","steps":[
            {"subject":"Draft","owner":"Editor","expected":"Signed draft"},
            {"subject":"Publish","after":[1]}]}),
        )
        .unwrap()["id"]
            .clone()
    }

    #[test]
    fn template_run_tree_and_dependencies_share_one_transaction() {
        let (_dir, store) = setup();
        let tpl = make_template(&store);
        assert!(action(&store,json!({"action":"create_template","name":"Loop","steps":[{"subject":"A","after":[1]}]})).is_err());
        let launch = json!({"action":"launch","template":tpl,"request_id":"same"});
        assert_eq!(
            action(&store, launch.clone()).unwrap(),
            action(&store, launch).unwrap()
        );
        assert!(action(&store, json!({"action":"parent","task":2,"parent":3})).is_err());
        action(&store, json!({"action":"parent","task":4,"parent":null})).unwrap();
        let v = store.process_overview("p").unwrap();
        assert_eq!(v["tasks"].as_array().unwrap().len(), 4);
        assert_eq!(v["parents"], json!({"3":2}));
        assert_eq!(v["tasks"][2]["owner"], "Editor");
        assert_eq!(v["tasks"][3]["blocked_by"], json!([3]));
        assert_eq!(v["runs"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn board_attention_only_includes_actionable_records() {
        let (_dir, store) = setup();
        let id = action(
            &store,
            json!({"action":"ask","task":1,"assignee":"Ed","question":"Ready?"}),
        )
        .unwrap()["id"]
            .clone();
        let snapshot = || store.board_snapshot("p").unwrap()["attention"].clone();
        let count = || store.workspace_overview(false).unwrap().projects[0].inbox_count;
        assert_eq!(count(), 1);
        let brief = || store.team_view("p", None, Some(2000)).unwrap();
        assert_eq!(snapshot()["questions"][0]["id"], id);
        assert!(
            brief()["text"]
                .as_str()
                .unwrap()
                .contains("Вопрос · Ed · Ready?")
        );
        for previous in [0, 1] {
            action(&store, json!({"action":"submit","task":1,"author":"Sam","summary":"Draft","previous":previous,"files":[]})).unwrap();
        }
        assert_eq!(
            snapshot()["materials"],
            json!([{"task":1,"version":2,"author":"Sam"}])
        );
        let summary = brief();
        assert_eq!(count(), 2);
        let text = summary["text"].as_str().unwrap();
        assert!(text.contains("версия 2 ждёт решения"));
        assert!(!text.contains("версия 1"));
        assert_eq!(summary["ids"], json!([1]));
        action(&store, json!({"action":"judge","task":1,"actor":"Ed","version":2,"accepted":false,"note":"Revise"})).unwrap();
        action(
            &store,
            json!({"action":"answer","decision":id,"actor":"Ed","text":"Yes"}),
        )
        .unwrap();
        let empty = json!({"questions":[],"materials":[]});
        assert_eq!(snapshot(), empty);
        let summary = brief();
        let text = summary["text"].as_str().unwrap();
        assert!(!text.contains("ждёт решения") && !text.contains("Ready?"));
        action(
            &store,
            json!({"action":"ask","task":1,"assignee":"Ed","question":"Again?"}),
        )
        .unwrap();
        action(&store, json!({"action":"submit","task":1,"author":"Sam","summary":"Final","previous":2,"files":[]})).unwrap();
        store
            .task_update("p", 1, None, None, None, Some("deleted"), None, None, None)
            .unwrap();
        assert_eq!(snapshot(), empty);
        let summary = brief();
        assert_eq!(summary["ids"], json!([]));
        assert_eq!(summary["counts"]["attention"], 0);
        assert!(!summary["text"].as_str().unwrap().contains("Again?"));
    }

    #[test]
    fn telegram_answers_close_exactly_one_question_and_retain_the_original_channel() {
        let (_root, store) = setup();
        let question=action(&store,json!({"action":"ask","task":1,"assignee":"Ed","question":"Proceed?","choices":["Yes","No"]})).unwrap();
        let answer = |channel: &str, text: &str| {
            action(
                &store,
                json!({
                    "action":"answer","decision":question["id"],"actor":"Ed","text":text,"channel":channel
                }),
            )
        };
        assert!(answer("telegram", "Maybe").is_err());
        answer("telegram", "Yes").unwrap();
        answer("telegram", "Yes").unwrap();
        answer("board", "Yes").unwrap();
        assert!(answer("slack", "No").is_err());
        let snapshot = store.process_overview("p").unwrap();
        assert_eq!(snapshot["decisions"][0]["answer"]["channel"], "telegram");
        let usage = &snapshot["report"]["usage"];
        assert_eq!(usage["telegram_answers"], 1);
        assert_eq!(usage["slack_answers"], 0);
        assert_eq!(usage["answered"], 1);
        assert!(!store.task_get("p", 1).unwrap().task.human_accepted);
        let old: Answer = serde_json::from_value(json!({"actor":"Ed","text":"OK","at":1})).unwrap();
        assert_eq!(old.channel, AnswerChannel::Board);
    }

    #[test]
    fn inbox_survives_unreadable_project_and_duplicate_answers() {
        let (dir, store) = setup();
        store.project_create("broken").unwrap();
        fs::write(dir.path().join("broken/tasks.json"), b"{").unwrap();
        let id = action(&store,json!({"action":"ask","task":1,"question":"Proceed?","assignee":"Ed","choices":["Yes","No"]})).unwrap()["id"].clone();
        let inbox = store.decisions_inbox(false).unwrap();
        assert!(inbox.get("materials").is_none());
        assert_eq!(inbox["open"][0]["decision"]["id"], id);
        assert_eq!(inbox["unavailable"], json!(["broken"]));
        for (actor, reply) in [("Other", "Yes"), ("Ed", "Unknown")] {
            assert!(
                action(
                    &store,
                    json!({"action":"answer","decision":id,"actor":actor,"text":reply})
                )
                .is_err()
            );
        }
        let yes = json!({"action":"answer","decision":id,"actor":"Ed","text":"Yes"});
        action(&store, yes.clone()).unwrap();
        action(&store, yes).unwrap();
        assert!(
            action(
                &store,
                json!({"action":"answer","decision":id,"actor":"Ed","text":"No"})
            )
            .is_err()
        );
        let reopened = Store::new(dir.path());
        assert_eq!(reopened.decisions_inbox(false).unwrap()["open"], json!([]));
        assert_eq!(
            reopened.process_overview("p").unwrap()["decisions"][0]["answer"]["text"],
            "Yes"
        );
    }

    #[test]
    fn inbox_combines_pending_versions_with_questions_without_exposing_files_or_drafts() {
        let (root, store) = setup();
        store.project_create("other").unwrap();
        store
            .task_create("other", "Second", "", None, None, None, None)
            .unwrap();
        store.project_create("unreadable").unwrap();
        fs::write(root.path().join("unreadable/tasks.json"), b"{").unwrap();
        action(
            &store,
            json!({"action":"ask","task":1,"assignee":"Ed","question":"Ready?"}),
        )
        .unwrap();
        for project in ["p", "other"] {
            for previous in [0, 1] {
                let submit = json!({"action":"submit","task":1,"author":"Sam","summary":"Private draft","files":[],"previous":previous});
                store
                    .process_action(project, serde_json::from_value(submit).unwrap())
                    .unwrap();
            }
        }
        let file = root.path().join("p/tasks.json");
        let before = fs::read(&file).unwrap();
        let risks = store.team_risks("p", 6000, None).unwrap();
        assert_eq!(risks["counts"]["decisions"], 2);
        assert_eq!(risks["counts"]["affected"], 1);
        assert!(risks["text"].as_str().unwrap().contains("версия 2"));
        assert!(
            !risks.to_string().contains("Private draft") && !risks.to_string().contains("Ready?")
        );
        let basic = store.decisions_inbox(false).unwrap();
        let full = store.decisions_inbox(true).unwrap();
        assert_eq!(fs::read(&file).unwrap(), before);
        assert!(basic.get("materials").is_none());
        assert_eq!(full["unavailable"], json!(["unreadable"]));
        assert_eq!(full["open"], basic["open"]);
        assert_eq!(full["open"][0]["project"], "p");
        let rows = full["materials"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        for (project, subject) in [("p", "Source"), ("other", "Second")] {
            let row = rows.iter().find(|r| r["project"] == project).unwrap();
            assert_eq!(
                row,
                &json!({"project":project,"task":1,"subject":subject,
                "version":2,"author":"Sam","at":row["at"].as_i64().unwrap()})
            );
        }
        action(&store, json!({"action":"judge","task":1,"actor":"Ed","version":2,"accepted":false,"note":"Revise"})).unwrap();
        let after = store.decisions_inbox(true).unwrap();
        assert_eq!(after["open"], basic["open"]);
        assert_eq!(after["materials"].as_array().unwrap().len(), 1);
        assert_eq!(after["materials"][0]["project"], "other");
        store
            .task_update(
                "other",
                1,
                None,
                None,
                None,
                Some("deleted"),
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(store.decisions_inbox(true).unwrap()["materials"], json!([]));
    }

    #[test]
    fn material_decision_and_its_generated_tasks_are_atomic_under_retry() {
        let (_dir, store) = setup();
        let tpl = make_template(&store);
        action(&store,json!({"action":"add_rule","template":tpl,"name":"Publish","trigger":{"type":"approval","task":1}})).unwrap();
        let submit = |previous| json!({"action":"submit","task":1,"author":"A","summary":"Draft","files":[],"previous":previous});
        action(&store, submit(0)).unwrap();
        assert!(action(&store, submit(0)).is_err());
        let judge = |version, accepted: bool, note: &str| json!({"action":"judge","task":1,"version":version,"accepted":accepted,"note":note,"actor":"Ed"});
        assert!(action(&store, judge(1, false, "")).is_err());
        action(&store, judge(1, false, "Fix title")).unwrap();
        action(&store, submit(1)).unwrap();
        assert!(action(&store, judge(1, true, "")).is_err());
        std::thread::scope(|s| {
            let first = s.spawn(|| action(&store, judge(2, true, "")));
            action(&store, judge(2, true, "")).unwrap();
            first.join().unwrap().unwrap();
        });
        let v = store.process_overview("p").unwrap();
        assert_eq!(v["runs"].as_array().unwrap().len(), 1);
        assert_eq!(v["submissions"][0]["verdict"]["note"], "Fix title");
        assert_eq!(v["submissions"][1]["verdict"]["accepted"], true);
        assert_eq!(v["report"]["material_returns"], 1);
    }

    #[test]
    fn overdue_calendar_fire_survives_restarts_and_advances_monthly() {
        let (dir, store) = setup();
        let tpl = make_template(&store);
        let first = Local
            .with_ymd_and_hms(2026, 10, 15, 9, 0, 0)
            .unwrap()
            .timestamp();
        let due = Local
            .with_ymd_and_hms(2026, 11, 2, 9, 0, 0)
            .unwrap()
            .timestamp();
        let next = Local
            .with_ymd_and_hms(2026, 12, 1, 9, 0, 0)
            .unwrap()
            .timestamp();
        for frequency in ["once", "first_weekday"] {
            action(&store,json!({"action":"add_rule","template":tpl,"name":frequency,"trigger":{"type":"calendar","first_at":first,"frequency":frequency}})).unwrap();
        }
        store.tick_processes("p", due + 60).unwrap();
        let reopened = Store::new(dir.path());
        reopened.tick_processes("p", due + 120).unwrap();
        let v = reopened.process_overview("p").unwrap();
        assert_eq!(v["runs"].as_array().unwrap().len(), 2);
        assert_eq!(v["rules"][0]["enabled"], false);
        assert_eq!(v["rules"][1]["next_at"], next);
        action(
            &store,
            json!({"action":"toggle","rule":v["rules"][1]["id"],"enabled":false}),
        )
        .unwrap();
        store.tick_processes("p", next + 5).unwrap();
        assert_eq!(store.process_overview("p").unwrap()["runs"], v["runs"]);
    }

    #[test]
    fn report_clips_elapsed_intervals_and_closed_questions_to_window() {
        let (_dir, store) = setup();
        let end = 2_000_000;
        let start = end - 7 * 86400;
        let dir = store.project_dir("p").unwrap();
        let mut data = store.load_tasks(&dir, "p").unwrap();
        let stage = |status, at| Stage {
            status,
            at,
            work_type: WorkType::General,
        };
        data.work.timeline.insert(
            1,
            vec![
                stage(Status::Pending, start - 100),
                stage(Status::Review, start + 10),
                stage(Status::InProgress, start + 30),
                stage(Status::Completed, start + 40),
            ],
        );
        apply(
            &mut data,
            serde_json::from_value(json!({"action":"ask","task":1,"assignee":"A","question":"Q"}))
                .unwrap(),
            start - 10,
        )
        .unwrap();
        data.work.decisions[0].cancelled_at = Some(start + 7);
        let r = weekly_report(&data, end);
        assert_eq!(
            r["stage_seconds"],
            json!({"pending":10,"review":20,"in_progress":10})
        );
        assert_eq!(r["decision_wait_seconds"], 7);
        assert_eq!(r["workflow_returns"], 1);
        assert_eq!(r["completed"], 1);
        assert_eq!(r["longest_wait"], json!([[1, 30]]));
    }

    /// A zone that reports a spring-forward gap (None) and a fall-back
    /// ambiguity for chosen instants, so the label helper can be tested
    /// without depending on the host machine's timezone.
    #[derive(Clone)]
    struct DstTz;
    impl TimeZone for DstTz {
        type Offset = chrono::FixedOffset;
        fn from_offset(_: &Self::Offset) -> Self {
            DstTz
        }
        fn offset_from_local_date(
            &self,
            _: &chrono::NaiveDate,
        ) -> chrono::LocalResult<Self::Offset> {
            chrono::LocalResult::Single(chrono::FixedOffset::east_opt(0).unwrap())
        }
        fn offset_from_utc_date(&self, _: &chrono::NaiveDate) -> Self::Offset {
            chrono::FixedOffset::east_opt(0).unwrap()
        }
        fn offset_from_local_datetime(
            &self,
            _: &chrono::NaiveDateTime,
        ) -> chrono::LocalResult<Self::Offset> {
            chrono::LocalResult::Single(chrono::FixedOffset::east_opt(0).unwrap())
        }
        fn offset_from_utc_datetime(&self, _: &chrono::NaiveDateTime) -> Self::Offset {
            chrono::FixedOffset::east_opt(0).unwrap()
        }
        fn timestamp_opt(&self, secs: i64, nsecs: u32) -> chrono::LocalResult<chrono::DateTime<Self>> {
            const GAP: i64 = 1_700_000_000;
            const AMBIG: i64 = 1_700_000_100;
            if secs == GAP {
                return chrono::LocalResult::None;
            }
            let Some(utc) = chrono::Utc.timestamp_opt(secs, nsecs).single() else {
                return chrono::LocalResult::None;
            };
            let dt = utc.with_timezone(&DstTz);
            if secs == AMBIG {
                return chrono::LocalResult::Ambiguous(dt, dt);
            }
            chrono::LocalResult::Single(dt)
        }
    }

    #[test]
    fn calendar_label_survives_dst_gap_and_ambiguity() {
        // Non-existent local time (spring-forward gap): no panic, UTC fallback.
        let gap = launch_time_label(&DstTz, 1_700_000_000);
        assert!(gap.contains("UTC"), "{gap}");
        // Ambiguous local time (fall-back): no panic, a valid mapping is used.
        let ambig = launch_time_label(&DstTz, 1_700_000_100);
        assert!(!ambig.is_empty() && !ambig.contains("UTC"), "{ambig}");
        // A normal instant still formats with the zone label.
        let normal = launch_time_label(&DstTz, 1_600_000_000);
        assert!(normal.contains("2020"), "{normal}");
        // Out-of-range timestamps fall back instead of panicking.
        assert!(launch_time_label(&DstTz, i64::MAX).contains("timestamp"));
    }
}
