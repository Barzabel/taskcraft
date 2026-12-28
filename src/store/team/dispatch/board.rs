//! Project the operator's policy onto a specific snapshot of the task tree.
//! No decision here relies on prose in a task, comment or model response.
use super::*;

#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct BoardPlan {
    pub parent: u64,
    subject: String,
    blocked: Option<&'static str>,
    pub steps: Vec<BoardRow>,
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
    #[serde(skip)]
    hash: String,
    #[serde(skip)]
    attempt: u64,
}

impl BoardPlan {
    pub fn ready(&self) -> bool {
        self.blocked.is_none() && self.steps.iter().any(|row| row.profile.is_some())
    }

    // Checked inside the ordinary claim transaction, after selecting a task.
    pub(in crate::store::team) fn check_parent(&self, data: &TasksFile, card: &Task) -> Result<()> {
        if card.id != self.parent
            || card.status != Status::Pending
            || card.claimed_by.is_some()
            || self.attempt != next_attempt(data, card.id)
            || self.hash != fingerprint(data, card)
        {
            return Err(conflict("the approved manager task changed"));
        }
        Ok(())
    }
}

fn choose<'a>(
    config: &'a Config,
    data: &TasksFile,
    card: &Task,
    jobs: &[Job],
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
    if card.work_type == WorkType::General {
        return Err("Уточните тип работы");
    }
    if !blockers_done(&data.tasks, card) {
        return Err("Незавершённые зависимости");
    }
    if jobs.iter().any(|j| j.task_id == id && j.state.active()) {
        return Err("Уже есть активное поручение");
    }
    let roles = allowed_claimant_roles(card.work_type);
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
    eligible(config, data, p, id).map_err(|_| "Проверьте ограничения и историю задачи")?;
    Ok(name)
}

impl Store {
    pub(crate) fn board_plan(&self, config: &Config, reserve: Option<u64>) -> Result<BoardPlan> {
        let dir = self.project_dir(&config.project)?;
        let _lock = acquire_lock(&dir)?;
        let data = self.load_tasks(&dir, &config.project)?;
        let jobs = self.jobs(&config.project)?;
        let parent = config
            .parent
            .ok_or_else(|| conflict("missing board parent"))?;
        let card = task(&data, parent)?;
        let blocked = if card.work_type != WorkType::Coordination || card.workflow.is_some() {
            Some("Нужна родительская задача типа «Координация» без отдельного процесса проверки.")
        } else if card.status != Status::Pending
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
        let steps = data
            .tasks
            .iter()
            .filter(|t| {
                t.id != parent
                    && t.status != Status::Deleted
                    && data.work.parents.get(&t.id) == Some(&parent)
            })
            .map(|t| {
                let choice = choose(config, &data, t, &jobs);
                BoardRow {
                    id: t.id,
                    subject: t.subject.clone(),
                    work_type: t.work_type,
                    profile: choice.ok().map(str::to_owned),
                    reason: choice.err(),
                    hash: fingerprint(&data, t),
                    attempt: next_attempt(&data, t.id),
                }
            })
            .collect();
        Ok(BoardPlan {
            parent,
            subject: card.subject.clone(),
            blocked,
            steps,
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
            || plan.hash != fingerprint(&data, task(&data, plan.parent)?)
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
        job.set(State::Running, None);
        let ticket = Ticket {
            id: job.id.clone(),
            config: config.clone(),
            task_id: row.id,
            profile: name.into(),
        };
        jobs.push(job);
        self.save_jobs(project, &jobs)?;
        Ok(ticket)
    }
}
