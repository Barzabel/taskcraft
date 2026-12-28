//! Project the operator's policy onto a specific snapshot of the task tree.
//! No decision here relies on prose in a task, comment or model response.
use super::*;
use std::sync::OnceLock;
use std::time::Instant;

#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct BoardPlan {
    pub parent: u64,
    subject: String,
    blocked: Option<&'static str>,
    pub steps: Vec<BoardRow>,
    #[serde(skip)]
    pub roles: BTreeMap<u64, WorkType>,
    #[serde(skip)]
    pub order: Vec<usize>,
    #[serde(skip)]
    parent_inputs: BTreeMap<u64, String>,
    #[serde(skip)]
    stages: usize,
    #[serde(skip)]
    hash: String,
    #[serde(skip)]
    attempt: u64,
}

#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct BoardRow {
    pub id: u64,
    subject: String,
    work_type: WorkType,
    pub profile: Option<String>,
    pub reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    later: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    role_options: Vec<WorkType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    chosen_role: Option<WorkType>,
    #[serde(skip)]
    closed: BTreeMap<u64, String>,
    #[serde(skip)]
    stages: usize,
    #[serde(skip)]
    hash: String,
    #[serde(skip)]
    attempt: u64,
}

impl BoardPlan {
    pub fn ready(&self) -> bool {
        self.blocked.is_none() && self.steps.iter().any(|row| row.profile.is_some())
    }

    // The operator may opt into a subset, but never silently add its ancestors.
    // Ready rows are always included, exactly as for an older client.
    pub fn select(&mut self, deferred: &[u64]) -> bool {
        let selected: HashSet<_> = deferred.iter().copied().collect();
        if selected.len() != deferred.len()
            || self
                .steps
                .iter()
                .filter(|r| r.later.is_some() && selected.contains(&r.id))
                .count()
                != selected.len()
        {
            return false;
        }
        let mut allowed = selected.clone();
        allowed.extend(
            self.steps
                .iter()
                .filter(|r| r.profile.is_some())
                .map(|r| r.id),
        );
        if self
            .steps
            .iter()
            .any(|r| selected.contains(&r.id) && r.after.iter().any(|id| !allowed.contains(id)))
        {
            return false;
        }
        for row in &mut self.steps {
            if selected.contains(&row.id) {
                row.profile = row.later.take();
                row.reason = None;
            } else if row.later.is_some() {
                row.reason = Some("Продолжение не выбрано");
            }
        }
        true
    }

    pub fn same_selection(&self, deferred: &[u64]) -> bool {
        let approved: HashSet<_> = self
            .steps
            .iter()
            .filter(|r| r.profile.is_some() && !r.after.is_empty())
            .map(|r| r.id)
            .collect();
        approved.len() == deferred.len()
            && deferred.iter().copied().collect::<HashSet<_>>() == approved
    }

    // Checked inside the ordinary claim transaction, after selecting a task.
    pub(in crate::store::team) fn check_parent(&self, data: &TasksFile, card: &Task) -> Result<()> {
        if card.id != self.parent
            || card.status != Status::Pending
            || card.claimed_by.is_some()
            || self.stages != data.work.stage_count(card.id)
            || self.attempt != next_attempt(data, card.id)
            || self.hash != fingerprint(data, card)
        {
            return Err(conflict("the approved manager task changed"));
        }
        check_inputs(data, &self.parent_inputs)
    }
}

fn choose<'a>(
    config: &'a Config,
    data: &TasksFile,
    card: &Task,
    jobs: &[Job],
    kind: WorkType,
) -> std::result::Result<&'a str, &'static str> {
    let id = card.id;
    if !config.tasks.is_empty() && !config.tasks.contains(&id) {
        return Err("Вне разрешённого списка");
    }
    if card.status == Status::Completed {
        return Err("Уже выполнена");
    }
    if card.workflow.is_some() {
        return Err("Отдельный процесс проверки");
    }
    if card.status != Status::Pending || card.claimed_by.is_some() {
        return Err("Задача не в очереди или уже занята");
    }
    if kind == WorkType::General {
        return Err("Уточните тип работы");
    }
    if jobs.iter().any(|j| j.task_id == id && j.state.active()) {
        return Err("Уже есть активное поручение");
    }
    let roles = allowed_claimant_roles(kind);
    let mut candidates = config.profiles.iter().filter(|(_, p)| {
        roles.contains(&p.role.as_str())
            && card.owner.as_ref().is_none_or(|owner| owner == &p.agent_id)
    });
    let (name, p) = candidates
        .next()
        .ok_or("Нет профиля для роли и владельца")?;
    if candidates.next().is_some() {
        return Err("Подходит несколько профилей");
    }
    if budget::check_ceiling(data, p.reserve_microusd).is_err() {
        return Err("Проверьте бюджет и резерв");
    }
    eligible_except_dependencies(config, data, p, id)
        .map_err(|_| "Проверьте ограничения и историю задачи")?;
    if kind == WorkType::Testing
        && card.work_type == WorkType::General
        && !independent_handoff(&data.work.assignments, id, &p.agent_id, None)
    {
        return Err("Нужен независимый тестировщик");
    }
    Ok(name)
}

// A closed input includes its result, assignment generation and saved revision.
// The stage counter distinguishes a reopen + reclose within one second.
fn stamp(data: &TasksFile, card: &Task) -> String {
    let evidence = data
        .work
        .assignments
        .get(&card.id)
        .and_then(|a| a.last())
        .and_then(|a| a.evidence.as_ref());
    crate::sha256::hex(
        &serde_json::to_vec(&(
            card,
            data.work.parents.get(&card.id),
            data.work.stage_count(card.id),
            next_attempt(data, card.id),
            evidence,
        ))
        .expect("serializable task input"),
    )
}

fn check_inputs(data: &TasksFile, inputs: &BTreeMap<u64, String>) -> Result<()> {
    for (&id, expected) in inputs {
        let input = task(data, id)?;
        guard(data, id)?;
        if input.status != Status::Completed || *expected != stamp(data, input) {
            return Err(conflict("approved dependency changed"));
        }
    }
    Ok(())
}

// Compare the approved definition across the normal finish transition, which
// replaces result and closes the PR watch in addition to releasing the lease.
fn definition(data: &TasksFile, card: &Task) -> String {
    let mut snapshot = card.clone();
    snapshot.result.clear();
    snapshot.status = Status::Completed;
    clear_claim_if_finished(&mut snapshot);
    fingerprint(data, &snapshot)
}

// Only the current process owns a permit. The journal stores proof of delivery,
// never a permission to replay the next start after a restart.
#[derive(Debug)]
pub(super) struct Permit {
    parent: u64,
    parent_hash: String,
    stages: usize,
    definition: String,
    inputs: BTreeMap<u64, String>,
    deadline: Option<Instant>,
    delivered: OnceLock<String>,
}

impl Permit {
    pub(super) fn expired(&self) -> bool {
        self.deadline.is_some_and(|end| Instant::now() >= end)
    }

    pub(super) fn check(&self, data: &TasksFile, id: u64, claimed: bool) -> Result<()> {
        if self.expired()
            || self.stages + usize::from(claimed) != data.work.stage_count(id)
            || self.parent_hash != fingerprint(data, task(data, self.parent)?)
        {
            return Err(conflict("board approval expired or changed"));
        }
        check_inputs(data, &self.inputs)
    }

    pub(super) fn record(&self, data: &TasksFile, card: &Task) {
        if card.status == Status::Completed
            && card.claimed_by.is_none()
            && !card.result.trim().is_empty()
            && self.stages + 2 == data.work.stage_count(card.id)
            && self.definition == definition(data, card)
        {
            let _ = self.delivered.set(stamp(data, card));
        }
    }

    pub(super) fn receipt(&self, data: &TasksFile, job: &Job) -> Option<String> {
        if job.state != State::Completed
            || job.assignment(data)?.outcome.as_deref() != Some("completed")
            || job.expected_attempt.checked_add(1)? != next_attempt(data, job.task_id)
        {
            return None;
        }
        self.delivered.get().cloned()
    }
}

impl BoardPlan {
    fn inputs(
        &self,
        row: &BoardRow,
        manager: &Manager,
        jobs: &[Job],
        run_id: &str,
    ) -> Result<BTreeMap<u64, String>> {
        let mut inputs = self.parent_inputs.clone();
        inputs.extend(row.closed.clone());
        if row.after.is_empty() {
            return Ok(inputs);
        }
        let rows: BTreeMap<_, _> = self.steps.iter().map(|r| (r.id, r)).collect();
        let delivered: BTreeMap<_, _> = jobs
            .iter()
            .filter(|j| {
                j.board_run.as_deref() == Some(run_id)
                    && j.visible_to(manager)
                    && j.state == State::Completed
            })
            .map(|j| (j.task_id, j))
            .collect();
        let mut pending = row.after.clone();
        while let Some(id) = pending.pop() {
            if inputs.contains_key(&id) {
                continue;
            }
            let pred = rows
                .get(&id)
                .ok_or_else(|| conflict("unapproved dependency"))?;
            let receipt = delivered
                .get(&id)
                .filter(|j| {
                    j.expected_attempt == pred.attempt
                        && j.task_hash == pred.hash
                        && Some(j.profile.as_str()) == pred.profile.as_deref()
                })
                .and_then(|j| j.board_result.as_ref())
                .ok_or_else(|| conflict("dependency missing an approved delivery"))?;
            inputs.insert(id, receipt.clone());
            inputs.extend(pred.closed.clone());
            pending.extend(&pred.after);
        }
        Ok(inputs)
    }
}

fn project_row(
    config: &Config,
    data: &TasksFile,
    card: &Task,
    jobs: &[Job],
    chosen_role: Option<WorkType>,
) -> Result<BoardRow> {
    let mut role_options = Vec::new();
    if card.work_type == WorkType::General {
        for kind in [
            WorkType::Analysis,
            WorkType::Design,
            WorkType::Development,
            WorkType::Testing,
        ] {
            if choose(config, data, card, jobs, kind).is_ok() {
                role_options.push(kind);
            }
        }
    }
    if chosen_role.is_some_and(|kind| !role_options.contains(&kind)) {
        return Err(conflict("invalid role for this card"));
    }
    let mut choice = choose(
        config,
        data,
        card,
        jobs,
        chosen_role.unwrap_or(card.work_type),
    );
    let mut after = Vec::new();
    let mut closed = BTreeMap::new();
    if choice.is_ok() {
        for &id in &card.blocked_by {
            match task(data, id) {
                Ok(input) if input.status == Status::Completed && guard(data, id).is_ok() => {
                    closed.insert(id, stamp(data, input));
                }
                Ok(_) => after.push(id),
                Err(_) => {
                    choice = Err("Зависимость удалена или недоступна");
                    break;
                }
            }
        }
    }
    let (profile, later, reason) = match choice {
        Ok(name) if after.is_empty() => (Some(name.to_owned()), None, None),
        Ok(name) => (
            None,
            Some(name.to_owned()),
            Some("Незавершённые зависимости"),
        ),
        Err(reason) => (None, None, Some(reason)),
    };
    Ok(BoardRow {
        id: card.id,
        subject: card.subject.clone(),
        work_type: card.work_type,
        profile,
        later,
        reason,
        after,
        closed,
        chosen_role,
        role_options,
        hash: fingerprint(data, card),
        attempt: next_attempt(data, card.id),
        stages: data.work.stage_count(card.id),
    })
}

// Only direct children reachable from the ready set can be offered. This
// also rejects cycles, external waits and handoffs without a background poll.
fn schedule(config: &Config, steps: &mut [BoardRow]) -> Vec<usize> {
    let mut pending = BTreeMap::<u64, Vec<usize>>::new();
    let mut missing = vec![0; steps.len()];
    let mut order = Vec::new();
    for (i, row) in steps.iter().enumerate() {
        if row.profile.is_some() {
            order.push(i);
        } else if row.later.is_some() {
            missing[i] = row.after.len();
            for &id in &row.after {
                pending.entry(id).or_default().push(i);
            }
        }
    }
    let mut index = 0;
    while index < order.len() {
        let row = &steps[order[index]];
        index += 1;
        let name = row
            .profile
            .as_ref()
            .or(row.later.as_ref())
            .expect("routed row");
        let profile = &config.profiles[name];
        if !profile.finishes_task() {
            continue;
        }
        if let Some(children) = pending.remove(&row.id) {
            for child in children {
                missing[child] -= 1;
                if missing[child] == 0 {
                    order.push(child);
                }
            }
        }
    }
    for (row, n) in steps.iter_mut().zip(missing) {
        if n > 0 {
            row.later = None;
            row.reason = Some("Незавершённые зависимости вне запуска");
        }
    }
    order
}

impl Store {
    pub(crate) fn board_plan(
        &self,
        config: &Config,
        reserve: Option<u64>,
        roles: &BTreeMap<u64, WorkType>,
    ) -> Result<BoardPlan> {
        let dir = self.project_dir(&config.project)?;
        let _lock = acquire_lock(&dir)?;
        let data = self.load_tasks(&dir, &config.project)?;
        let jobs = self.jobs(&config.project)?;
        let parent = config
            .parent
            .ok_or_else(|| conflict("missing board parent"))?;
        let card = task(&data, parent)?;
        let mut parent_inputs = BTreeMap::new();
        let inputs_ready = card.blocked_by.iter().all(|&id| {
            let Ok(input) = task(&data, id) else {
                return false;
            };
            if input.status != Status::Completed || guard(&data, id).is_err() {
                return false;
            }
            parent_inputs.insert(id, stamp(&data, input));
            true
        });
        let blocked = if card.work_type != WorkType::Coordination || card.workflow.is_some() {
            Some("Нужна родительская задача типа «Координация» без отдельного процесса проверки.")
        } else if card.status != Status::Pending
            || !inputs_ready
            || card.claimed_by.is_some()
            || guard(&data, parent).is_err()
            || !eligible_without_role(&data, card, &config.manager, true, &now())
        {
            Some("Проверьте очередь, владельца и зависимости родительской задачи.")
        } else if budget::check_ceiling(&data, reserve).is_err() {
            Some("Проверьте бюджет проекта и резерв менеджера.")
        } else {
            None
        };
        let mut steps = data
            .tasks
            .iter()
            .filter(|t| {
                t.id != parent
                    && t.status != Status::Deleted
                    && data.work.parents.get(&t.id) == Some(&parent)
            })
            .map(|t| project_row(config, &data, t, &jobs, roles.get(&t.id).copied()))
            .collect::<Result<Vec<_>>>()?;
        if steps.iter().filter(|r| r.chosen_role.is_some()).count() != roles.len() {
            return Err(conflict("role choice outside this plan"));
        }
        let order = schedule(config, &mut steps);
        Ok(BoardPlan {
            parent,
            subject: card.subject.clone(),
            blocked,
            steps,
            roles: roles.clone(),
            order,
            parent_inputs,
            stages: data.work.stage_count(parent),
            hash: fingerprint(&data, card),
            attempt: next_attempt(&data, parent),
        })
    }

    // This worker owns dispatch.lock. Start only this ticket. Draining the
    // regular queue could launch jobs that never appeared in the preview.
    pub(crate) fn start_board_job(
        &self,
        manager: &Manager,
        plan: &BoardPlan,
        row: &BoardRow,
        run_id: &str,
        deadline: Option<Instant>,
    ) -> Result<Ticket> {
        let config = &manager.config;
        let project = &config.project;
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let data = self.check_manager(manager, &dir)?;
        let mut jobs = self.jobs(project)?;
        let key = format!("board.{run_id}.{}", row.id);
        if jobs
            .iter()
            .any(|j| j.authority == manager.authority && j.request_id == key)
            || config.parent != Some(plan.parent)
            || manager.authority.attempt != Some(plan.attempt)
            || data.work.stage_count(plan.parent) != plan.stages + 1
        {
            return Err(conflict("board request already issued or parent changed"));
        }
        let name = row
            .profile
            .as_deref()
            .ok_or_else(|| conflict("no approved profile"))?;
        let mut job = manager.new_job(&data, &jobs, row.id, name, &key)?;
        if job.expected_attempt != row.attempt || job.task_hash != row.hash {
            return Err(conflict("the approved child changed"));
        }
        let permit = Permit {
            parent: plan.parent,
            parent_hash: plan.hash.clone(),
            stages: row.stages,
            definition: definition(&data, task(&data, row.id)?),
            inputs: plan.inputs(row, manager, &jobs, run_id)?,
            deadline,
            delivered: OnceLock::new(),
        };
        permit.check(&data, row.id, false)?;
        job.board_run = Some(run_id.into());
        job.set(State::Running, None);
        let ticket = Ticket {
            id: job.id.clone(),
            config: config.clone(),
            task_id: row.id,
            profile: name.into(),
            board: Some(Arc::new(permit)),
        };
        jobs.push(job);
        self.save_jobs(project, &jobs)?;
        Ok(ticket)
    }

    pub(crate) fn board_history(&self, config: &Config) -> Result<Option<Value>> {
        let jobs = match self.jobs(&config.project) {
            // A configured board may be started before creating the project.
            Err(StoreError::ProjectNotFound { .. }) => return Ok(None),
            result => result?,
        };
        let mut matching = jobs.iter().rev().filter(|j| {
            j.authority.parent == config.parent
                && j.authority.manager == config.manager
                && j.policy_hash == config.fingerprint
                && j.board_run.is_some()
        });
        let Some(last) = matching.next() else {
            return Ok(None);
        };
        let mut entries: Vec<_> = std::iter::once(last)
            .chain(matching)
            .filter(|j| j.board_run == last.board_run)
            .take(20)
            .map(|j| json!({"id":j.task_id, "state":j.state}))
            .collect();
        entries.reverse();
        Ok(Some(json!(entries)))
    }
}
