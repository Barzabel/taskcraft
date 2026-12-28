//! Durable *intent* to start one runner. The existing project lock serializes
//! enqueue, cancellation, pickup and settlement. Only tasks.json records work.
//! Never launch commands or infer success from the local dispatch journal.
use super::*;
use crate::dispatch::{Config, Profile, identifier};
use std::sync::Arc;

mod board;
pub(crate) use board::BoardPlan;
#[cfg(test)]
mod tests;

const FILE: &str = "dispatch.json";
pub(crate) const MXC_BLOCKER: &str = "Codex MXC check failed before pickup. Check Windows sandbox support or use a read-only profile for a proposed patch. No model was started.";

pub(crate) enum Issue {
    Station,
    Blocked,
    Protocol(&'static str),
    Mxc,
}

#[derive(Debug, Clone)]
pub(crate) struct Ticket {
    pub id: String,
    pub config: Arc<Config>,
    pub task_id: u64,
    pub profile: String,
    board: Option<Arc<board::Permit>>,
}

impl Ticket {
    pub(super) fn delivered(&self, data: &TasksFile, card: &Task) {
        if self.task_id == card.id
            && let Some(permit) = &self.board
        {
            permit.record(data, card);
        }
    }

    pub fn check_plan(&self, plan: &crate::models::ResolvedPlan) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.config.profiles[&self.profile].plan_hash == crate::dispatch::plan_hash(plan),
            "dispatch model plan changed, reload the manager and worker"
        );
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Manager {
    pub config: Arc<Config>,
    authority: Authority,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Authority {
    manager: String,
    parent: Option<u64>,
    attempt: Option<u64>,
    generation: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Queued,
    Running,
    Cancelling,
    Cancelled,
    Blocked,
    Failed,
    NeedsReview,
    Completed,
    HandedOff,
}

impl State {
    fn active(self) -> bool {
        matches!(self, Self::Queued | Self::Running | Self::Cancelling)
    }
}

#[derive(Serialize, Deserialize)]
struct Job {
    id: String,
    authority: Authority,
    request_id: String,
    task_id: u64,
    agent: String,
    profile: String,
    policy_hash: String,
    task_hash: String,
    expected_attempt: u64,
    worker_generation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    board_run: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    board_result: Option<String>,
    queued_at: String,
    updated_at: String,
    state: State,
    reason: Option<String>,
}

impl Job {
    fn visible_to(&self, manager: &Manager) -> bool {
        self.authority == manager.authority && self.policy_hash == manager.config.fingerprint
    }

    fn view(&self) -> Value {
        json!({"dispatch_id":self.id,"task_id":self.task_id,"profile":self.profile,
            "request_id":self.request_id,"agent_id":self.agent,"state":self.state,
            "attempt":self.worker_generation.as_ref().map(|_| self.expected_attempt),
            "queued_at":self.queued_at,"updated_at":self.updated_at,"reason":self.reason})
    }

    fn set(&mut self, state: State, reason: Option<&str>) {
        self.state = state;
        self.updated_at = now();
        self.reason = reason.map(str::to_owned);
    }

    fn assignment<'a>(&self, data: &'a TasksFile) -> Option<&'a Assignment> {
        let registration = self.worker_generation.as_ref()?;
        data.work.assignments.get(&self.task_id)?.iter().find(|a| {
            a.number == self.expected_attempt
                && a.agent == self.agent
                && a.runner_registration_id.as_ref() == Some(registration)
        })
    }

    // Crash between delivery and updating dispatch.json is safe. Without a
    // matching durable assignment, never retry and never report completion.
    fn settle(&mut self, data: &TasksFile, issue: Option<Issue>) {
        let cancelling = self.state == State::Cancelling;
        match self.assignment(data) {
            Some(a) if a.outcome.as_deref() == Some("completed") => {
                self.set(State::Completed, None)
            }
            Some(a) if a.outcome.as_deref().is_some_and(|s| s.starts_with("→ ")) => {
                self.set(State::HandedOff, None)
            }
            Some(a)
                if a.runner_call.is_some()
                    || a.report_recovery.is_some()
                    || a.outcome.is_none() =>
            {
                self.set(
                    State::NeedsReview,
                    Some("inspect agent recover-runs and task history"),
                )
            }
            _ if cancelling => self.set(State::Cancelled, None),
            None if matches!(issue, Some(Issue::Station)) => self.set(
                State::Blocked,
                Some("station admission failed before pickup; check agent station"),
            ),
            None if matches!(issue, Some(Issue::Mxc)) => {
                self.set(State::Blocked, Some(MXC_BLOCKER))
            }
            Some(_) if matches!(issue, Some(Issue::Blocked)) => self.set(
                State::Blocked,
                Some("worker reported a blocker; inspect task history"),
            ),
            Some(_) => self.set(
                State::Failed,
                Some(match issue {
                    Some(Issue::Protocol(diagnostic)) => diagnostic,
                    _ => "runner released the task; inspect task history",
                }),
            ),
            None => {
                self.worker_generation = None;
                self.set(
                    State::Failed,
                    Some("no matching claim; check the worker and task eligibility"),
                );
            }
        }
    }
}

fn task(data: &TasksFile, id: u64) -> Result<&Task> {
    data.tasks
        .iter()
        .find(|t| t.id == id && t.status != Status::Deleted)
        .ok_or_else(|| StoreError::TaskNotFound(id, data.project.clone()))
}

fn fingerprint(data: &TasksFile, task: &Task) -> String {
    let mut snapshot = json!(task);
    // Taking or renewing a claim changes these fields. The assignment
    // generation and attempt are validated separately.
    for key in [
        "updated_at",
        "claimed_at",
        "claimed_by",
        "lease_until",
        "status",
    ] {
        snapshot.as_object_mut().unwrap().remove(key);
    }
    crate::sha256::hex(
        &serde_json::to_vec(&(snapshot, data.work.parents.get(&task.id)))
            .expect("serializable task"),
    )
}

fn next_attempt(data: &TasksFile, id: u64) -> u64 {
    super::next_attempt_number(data, id)
}

fn eligible<'a>(
    config: &Config,
    data: &'a TasksFile,
    profile: &Profile,
    id: u64,
) -> Result<&'a Task> {
    let task = eligible_except_dependencies(config, data, profile, id)?;
    if !blockers_done(&data.tasks, task) {
        return Err(conflict("dispatch needs completed dependencies"));
    }
    Ok(task)
}

// Only the preview may consider a pending card before its inputs are ready.
fn eligible_except_dependencies<'a>(
    config: &Config,
    data: &'a TasksFile,
    profile: &Profile,
    id: u64,
) -> Result<&'a Task> {
    if (!config.tasks.is_empty() && !config.tasks.contains(&id))
        || config
            .parent
            .is_some_and(|p| data.work.parents.get(&id) != Some(&p) || p == id)
    {
        return Err(conflict("task outside the authorized dispatch scope"));
    }
    let task = task(data, id)?;
    guard(data, id)?;
    if task.workflow.is_some()
        || task.status != Status::Pending
        || task.claimed_by.is_some()
        || !allowed_claimant_roles(task.work_type).contains(&profile.role.as_str())
        || !eligible_except_role_and_dependencies(data, task, &profile.agent_id, true, &now())
        || limit_reached(data, id, profile.max_handoffs)
    {
        return Err(conflict(
            "dispatch needs an eligible pending task; check role, owner, dependencies and history",
        ));
    }
    budget::check_ceiling(data, profile.reserve_microusd)?;
    Ok(task)
}

impl Store {
    fn dispatch_dir(&self, project: &str) -> Result<PathBuf> {
        let dir = self.local_dir(project)?;
        fs::create_dir_all(&dir)?;
        if local_entry(&dir)? != LocalEntry::Directory {
            return Err(unsafe_project_files());
        }
        Ok(dir)
    }

    fn try_dispatch_lock(&self, project: &str) -> Result<Option<fs::File>> {
        let path = self.dispatch_dir(project)?.join("dispatch.lock");
        if !local_entry(&path)?.file_or_missing() {
            return Err(unsafe_project_files());
        }
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }

    pub(crate) fn dispatch_lock(&self, project: &str) -> Result<fs::File> {
        self.try_dispatch_lock(project)?
            .ok_or_else(|| conflict("dispatch worker already running"))
    }

    fn jobs(&self, project: &str) -> Result<Vec<Job>> {
        let path = self.dispatch_dir(project)?.join(FILE);
        match local_entry(&path)? {
            LocalEntry::Missing => Ok(vec![]),
            LocalEntry::File => serde_json::from_slice(&fs::read(path)?)
                .map_err(|_| conflict("invalid local dispatch journal; inspect before continuing")),
            _ => Err(unsafe_project_files()),
        }
    }

    fn save_jobs(&self, project: &str, jobs: &Vec<Job>) -> Result<()> {
        write_json_atomic(&self.dispatch_dir(project)?, FILE, jobs)
    }

    fn authority(
        &self,
        config: &Config,
        data: &TasksFile,
        agents: &AgentsFile,
    ) -> Result<Authority> {
        let mut auth = Authority {
            manager: config.manager.clone(),
            parent: config.parent,
            attempt: None,
            generation: None,
        };
        if let Some(parent) = config.parent {
            let reg = self.local_from_registry(&config.project, &config.manager, agents)?;
            let a = data
                .work
                .assignments
                .get(&parent)
                .and_then(|v| v.last())
                .ok_or_else(|| conflict("parent task has no current manager"))?;
            let scope = RunnerScope::new(
                config.project.clone(),
                parent,
                config.manager.clone(),
                "manager".into(),
                a.number,
            )?;
            scope.check_current(agents, data, task(data, parent)?)?;
            if reg.state != AgentState::Active || reg.registration_id.is_none() {
                return Err(conflict("manager registration inactive"));
            }
            auth.attempt = Some(a.number);
            auth.generation.clone_from(&reg.registration_id);
        }
        Ok(auth)
    }

    pub(crate) fn bind_dispatch(
        &self,
        config: Config,
        scope: Option<&RunnerScope>,
    ) -> Result<Manager> {
        let dir = self.project_dir(&config.project)?;
        let _lock = acquire_lock(&dir)?;
        let data = self.load_tasks(&dir, &config.project)?;
        let agents = self.load_agents(&dir, &config.project)?;
        let authority = self.authority(&config, &data, &agents)?;
        if let Some(scope) = scope
            && (scope.project != config.project
                || scope.agent != config.manager
                || scope.role != "manager"
                || Some(scope.task) != config.parent
                || Some(scope.attempt) != authority.attempt)
        {
            return Err(conflict("runner does not hold this dispatch authority"));
        }
        Ok(Manager {
            config: Arc::new(config),
            authority,
        })
    }

    fn check_manager(&self, manager: &Manager, dir: &Path) -> Result<TasksFile> {
        let config = &manager.config;
        let data = self.load_tasks(dir, &config.project)?;
        let agents = self.load_agents(dir, &config.project)?;
        if self.authority(config, &data, &agents)? != manager.authority {
            return Err(conflict("stale dispatch authority"));
        }
        Ok(data)
    }

    pub(crate) fn enqueue(
        &self,
        manager: &Manager,
        id: u64,
        profile: &str,
        key: &str,
    ) -> Result<Value> {
        if !identifier(key) {
            return Err(conflict(
                "invalid request_id (1..96 ASCII letters, digits or ._:-)",
            ));
        }
        let config = &manager.config;
        let project = &config.project;
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let data = self.check_manager(manager, &dir)?;
        let mut jobs = self.jobs(project)?;
        if let Some(job) = jobs
            .iter()
            .find(|j| j.authority == manager.authority && j.request_id == key)
        {
            if job.task_id != id || job.profile != profile || job.policy_hash != config.fingerprint
            {
                return Err(conflict(
                    "request_id already used with different parameters",
                ));
            }
            return Ok(job.view());
        }
        let job = manager.new_job(&data, &jobs, id, profile, key)?;
        let response = job.view();
        jobs.push(job);
        self.save_jobs(project, &jobs)?;
        Ok(response)
    }
}

impl Manager {
    fn new_job(
        &self,
        data: &TasksFile,
        jobs: &[Job],
        id: u64,
        profile: &str,
        key: &str,
    ) -> Result<Job> {
        let config = &self.config;
        let p = config
            .profiles
            .get(profile)
            .ok_or_else(|| conflict("unknown dispatch profile"))?;
        let card = eligible(config, data, p, id)?;
        if jobs.iter().any(|j| j.task_id == id && j.state.active()) {
            return Err(conflict("task already has an active dispatch"));
        }
        Ok(Job {
            id: uuid::Uuid::new_v4().to_string(),
            authority: self.authority.clone(),
            request_id: key.into(),
            task_id: id,
            profile: profile.into(),
            agent: p.agent_id.clone(),
            policy_hash: config.fingerprint.clone(),
            task_hash: fingerprint(data, card),
            expected_attempt: next_attempt(data, id),
            worker_generation: None,
            board_run: None,
            board_result: None,
            state: State::Queued,
            queued_at: now(),
            updated_at: now(),
            reason: None,
        })
    }
}

impl Store {
    pub(crate) fn dispatch_status(
        &self,
        manager: &Manager,
        id: Option<&str>,
        cancel: bool,
    ) -> Result<Value> {
        let config = &manager.config;
        let dir = self.project_dir(&config.project)?;
        let _lock = acquire_lock(&dir)?;
        self.check_manager(manager, &dir)?;
        let mut jobs = self.jobs(&config.project)?;
        if let Some(id) = id {
            let job = jobs
                .iter_mut()
                .find(|j| j.id == id && j.visible_to(manager))
                .ok_or_else(|| conflict("unknown dispatch_id"))?;
            if cancel {
                match job.state {
                    State::Queued => job.set(State::Cancelled, None),
                    State::Running => job.set(State::Cancelling, None),
                    _ => return Ok(job.view()),
                }
                let view = job.view();
                self.save_jobs(&config.project, &jobs)?;
                return Ok(view);
            }
            return Ok(job.view());
        }
        Ok(overview(
            config,
            self.try_dispatch_lock(&config.project)?.is_none(),
            jobs.iter().rev().filter(|j| j.visible_to(manager)),
        ))
    }

    pub(crate) fn dispatch_overview(&self, config: &Config) -> Result<Value> {
        let dir = self.project_dir(&config.project)?;
        let _lock = acquire_lock(&dir)?;
        let jobs = self.jobs(&config.project)?;
        Ok(overview(
            config,
            self.try_dispatch_lock(&config.project)?.is_none(),
            jobs.iter()
                .rev()
                .filter(|j| j.authority.manager == config.manager),
        ))
    }
}

fn overview<'a>(
    config: &Config,
    worker_running: bool,
    jobs: impl Iterator<Item = &'a Job>,
) -> Value {
    json!({"project":config.project,"manager":config.manager,"parent":config.parent,
        "tasks":config.tasks,"profiles":config.profiles_view(),"worker_running":worker_running,
        "recent":jobs.take(20).map(Job::view).collect::<Vec<_>>()})
}

impl Store {
    pub(crate) fn recover_dispatches(&self, project: &str) -> Result<()> {
        // Only the holder of dispatch.lock calls this. A previous worker cannot
        // still be committing delivery, even if its model process was orphaned.
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut jobs = self.jobs(project)?;
        if jobs
            .iter()
            .any(|j| matches!(j.state, State::Running | State::Cancelling))
        {
            let data = self.load_tasks(&dir, project)?;
            for job in &mut jobs {
                if matches!(job.state, State::Running | State::Cancelling) {
                    job.settle(&data, None);
                }
            }
            self.save_jobs(project, &jobs)?;
        }
        Ok(())
    }

    fn validate_job(
        &self,
        job: &Job,
        config: &Config,
        data: &TasksFile,
        agents: &AgentsFile,
    ) -> Result<()> {
        if job.policy_hash != config.fingerprint
            || self.authority(config, data, agents)? != job.authority
        {
            return Err(conflict("dispatch profile or manager changed"));
        }
        let profile = config
            .profiles
            .get(&job.profile)
            .ok_or_else(|| conflict("profile removed"))?;
        let card = eligible(config, data, profile, job.task_id)?;
        if job.agent != profile.agent_id
            || job.task_hash != fingerprint(data, card)
            || job.expected_attempt != next_attempt(data, job.task_id)
        {
            return Err(conflict("task changed since dispatch"));
        }
        Ok(())
    }

    pub(crate) fn next_dispatch(&self, config: Arc<Config>) -> Result<Option<Ticket>> {
        // Check the atomic journal first. An idle daemon need not take the project lock.
        let project = &config.project;
        let ready = |j: &Job| j.state == State::Queued && j.authority.manager == config.manager;
        // #113: the probe is lock-free; a transient sharing violation or torn
        // read (the writer replaces dispatch.json atomically) must not kill the
        // daemon. Mirror dispatch_cancelled (#107): only the authoritative read
        // under the project lock below proves readiness. A probe error means
        // "nothing ready this poll"; the daemon retries after its sleep, and
        // the warning keeps a persistently broken journal visible.
        let any_ready = match self.jobs(project) {
            Ok(jobs) => jobs.iter().any(ready),
            Err(error) => {
                eprintln!(
                    "warning: dispatch probe for '{project}' failed ({error}); retrying — inspect the dispatch journal if this persists"
                );
                return Ok(None);
            }
        };
        if !any_ready {
            return Ok(None);
        }
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut jobs = self.jobs(project)?;
        let data = self.load_tasks(&dir, project)?;
        let agents = self.load_agents(&dir, project)?;
        let mut result = None;
        for job in jobs.iter_mut().filter(|j| ready(j)) {
            if self.validate_job(job, &config, &data, &agents).is_err() {
                job.set(
                    State::Failed,
                    Some("task, manager, profile or budget changed before pickup"),
                );
                continue;
            }
            job.set(State::Running, None);
            result = Some(Ticket {
                id: job.id.clone(),
                config: config.clone(),
                task_id: job.task_id,
                profile: job.profile.clone(),
                board: None,
            });
            break;
        }
        self.save_jobs(project, &jobs)?;
        Ok(result)
    }

    // Called *inside* the ordinary WorkAction::Take transaction. Record the
    // worker generation before saving the claim. A crash here cannot give a
    // subsequent registration credit for a different worker's result.
    pub(super) fn admit_dispatch(
        &self,
        ticket: &Ticket,
        data: &TasksFile,
        agents: &AgentsFile,
        reg: &AgentRegistration,
        card: &Task,
    ) -> Result<()> {
        if ticket.config.project != data.project || ticket.task_id != card.id {
            return Err(conflict("wrong dispatch project or task"));
        }
        let mut jobs = self.jobs(&data.project)?;
        let job = jobs
            .iter_mut()
            .find(|j| {
                j.id == ticket.id
                    && j.state == State::Running
                    && j.task_id == card.id
                    && j.profile == ticket.profile
                    && j.agent == reg.agent_id
                    && j.worker_generation.is_none()
                    && reg.registration_id.is_some()
            })
            .ok_or_else(|| conflict("dispatch unavailable or cancelled"))?;
        self.validate_job(job, &ticket.config, data, agents)?;
        if let Some(permit) = &ticket.board {
            permit.check(data, card.id, false)?;
        }
        job.worker_generation.clone_from(&reg.registration_id);
        job.updated_at = now();
        self.save_jobs(&data.project, &jobs)
    }

    // The last authority check is serialized with the actual budget hold.
    // It also applies on fallback, even if the same child still owns the task.
    pub(super) fn check_launch(
        &self,
        ticket: &Ticket,
        data: &TasksFile,
        dir: &Path,
        task: &Task,
        worker: &Worker,
    ) -> Result<()> {
        if let Some(permit) = &ticket.board {
            permit.check(data, task.id, true)?;
        }
        let jobs = self.jobs(&ticket.config.project)?;
        let job = jobs
            .iter()
            .find(|j| j.id == ticket.id && j.state == State::Running)
            .ok_or_else(|| conflict("dispatch no longer active"))?;
        if data.project != ticket.config.project
            || task.id != ticket.task_id
            || job.task_hash != fingerprint(data, task)
            || job.expected_attempt != worker.attempt
            || !job
                .assignment(data)
                .is_some_and(|a| a.agent == worker.agent && a.session == worker.session)
            || self.authority(&ticket.config, data, &self.load_agents(dir, &data.project)?)?
                != job.authority
        {
            return Err(conflict("dispatch task or manager changed before launch"));
        }
        Ok(())
    }

    pub(crate) fn dispatch_wait_ended(&self, ticket: &Ticket) -> bool {
        ticket.board.as_ref().is_some_and(|p| p.expired())
            || self.jobs(&ticket.config.project).is_ok_and(|jobs| {
                !jobs
                    .iter()
                    .any(|j| j.id == ticket.id && j.state == State::Running)
            })
    }

    /// #107: only an authoritative journal read can prove cancellation.
    /// `jobs()` reads dispatch.json without a lock while `save_jobs` replaces
    /// it atomically; on Windows the replace window can surface a transient
    /// sharing violation, and a torn read parses as an invalid journal. Those
    /// errors keep the worker alive — delivery itself stays fenced by
    /// expected_attempt/nonce, so a finished result is never dropped on I/O.
    pub(crate) fn dispatch_cancelled(&self, ticket: &Ticket, attempt: u64) -> bool {
        match self.jobs(&ticket.config.project) {
            Ok(jobs) => !jobs.iter().any(|j| {
                j.id == ticket.id
                    && j.state == State::Running
                    && j.expected_attempt == attempt
                    && j.worker_generation.is_some()
                    && j.task_id == ticket.task_id
            }),
            Err(_) => false,
        }
    }

    pub(crate) fn finish_dispatch(&self, ticket: &Ticket, issue: Option<Issue>) -> Result<Value> {
        let project = &ticket.config.project;
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut jobs = self.jobs(project)?;
        let job = jobs
            .iter_mut()
            .find(|j| j.id == ticket.id)
            .ok_or_else(|| conflict("lost dispatch"))?;
        let data = self.load_tasks(&dir, project)?;
        job.settle(&data, issue);
        if let Some(permit) = &ticket.board {
            job.board_result = permit.receipt(&data, job);
        }
        let result = job.view();
        self.save_jobs(project, &jobs)?;
        Ok(result)
    }
}
