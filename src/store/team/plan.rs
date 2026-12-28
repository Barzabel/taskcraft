//! Pickup limits stay process-local. The registry contains only the last
//! observed wait, never the plan or additional claim authority.
use super::*;
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize)]
pub(crate) struct TaskPlan {
    pub ids: BTreeSet<u64>,
    pub deadline_secs: u64,
    pub max_tasks: usize,
}

impl TaskPlan {
    pub fn new(
        ids: Vec<u64>,
        deadline_secs: u64,
        max_tasks: Option<usize>,
    ) -> anyhow::Result<Self> {
        let count = ids.len();
        let ids: BTreeSet<_> = ids.into_iter().collect();
        anyhow::ensure!(
            count > 0 && ids.len() == count && !ids.contains(&0),
            "--plan needs distinct positive task IDs"
        );
        anyhow::ensure!(deadline_secs > 0, "--deadline-secs must be positive");
        let max_tasks = max_tasks.unwrap_or(count);
        anyhow::ensure!(max_tasks > 0, "--max-tasks must be positive");
        Ok(Self {
            ids,
            deadline_secs,
            max_tasks,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PlanState {
    Idle,
    Dependencies,
    Busy,
    Completed,
    Blocked,
    RecoveryRequired,
    Exhausted,
    Deadline,
    MaxTasks,
}

/// The task is one example from the last unsuccessful pickup. Its current
/// blockers belong to the queue and may already have changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PlanWait {
    reason: PlanState,
    task_id: u64,
    since: String,
}

impl PlanWait {
    pub(crate) fn matches(&self, reason: PlanState, task_id: u64) -> bool {
        self.reason == reason && self.task_id == task_id
    }
}

// This optional hint must not make an entire registry unreadable when a
// newer runner uses a different representation or a new reason.
pub(crate) fn read_wait<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<PlanWait>, D::Error> {
    let value = Value::deserialize(d)?;
    Ok(serde_json::from_value::<PlanWait>(value).ok().filter(|w| {
        matches!(
            w.reason,
            PlanState::Busy | PlanState::Dependencies | PlanState::Idle
        ) && w.task_id > 0
    }))
}

impl AgentRegistration {
    pub(super) fn current_plan_wait(&self, ts: &str) -> Option<&PlanWait> {
        self.plan_wait
            .as_ref()
            .filter(|_| self.state == AgentState::Active && !registration_expired(self, ts))
    }
}

impl Store {
    // Advisory only. A transition is not a heartbeat and cannot revive an
    // expired runner or update a re-registration that reused its session ID.
    pub(crate) fn record_plan_wait(
        &self,
        project: &str,
        worker: &AgentRegistration,
        reason: PlanState,
        task_id: u64,
    ) -> Result<PlanWait> {
        if task_id == 0
            || !matches!(
                reason,
                PlanState::Busy | PlanState::Dependencies | PlanState::Idle
            )
        {
            return Err(conflict("not a plan wait"));
        }
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut agents = self.load_agents(&dir, project)?;
        let index = Self::agent_session_index(&agents, &worker.agent_id, &worker.session_id)?;
        let reg = &mut agents.agents[index];
        let ts = now();
        reg.check_instance(worker)?;
        if registration_expired(reg, &ts) {
            return Err(StoreError::AgentSessionExpired(worker.agent_id.clone()));
        }
        if reg.state != AgentState::Active {
            return Err(StoreError::AgentSessionDraining(worker.agent_id.clone()));
        }
        if let Some(wait) = &reg.plan_wait
            && wait.matches(reason, task_id)
        {
            return Ok(wait.clone());
        }
        let wait = PlanWait {
            reason,
            task_id,
            since: ts,
        };
        reg.plan_wait = Some(wait.clone());
        write_json_atomic(&dir, "agents.json", &agents)?;
        Ok(wait)
    }
}

pub(crate) struct PickupFilter<'a> {
    skipped: &'a HashSet<u64>,
    plan: Option<(&'a TaskPlan, Instant)>,
    reserved: HashSet<u64>,
    registration: Option<&'a AgentRegistration>,
    pub(crate) ticket: Option<&'a super::dispatch::Ticket>,
    pub(crate) board: Option<&'a super::dispatch::BoardPlan>,
    pub state: PlanState,
    pub waiting_on: Option<u64>,
}

impl<'a> PickupFilter<'a> {
    pub fn new(skipped: &'a HashSet<u64>, plan: Option<(&'a TaskPlan, Instant)>) -> Self {
        Self {
            skipped,
            plan,
            reserved: HashSet::new(),
            registration: None,
            ticket: None,
            board: None,
            state: PlanState::Idle,
            waiting_on: None,
        }
    }

    pub(crate) fn for_runner(mut self, worker: &'a AgentRegistration) -> Self {
        self.registration = Some(worker);
        self
    }

    pub(super) fn runner_generation(&self) -> Option<&str> {
        self.registration?.registration_id.as_deref()
    }

    pub(super) fn check_worker(&self, current: &AgentRegistration) -> Result<()> {
        if let Some(expected) = self.registration {
            current.check_instance(expected)?;
        }
        Ok(())
    }

    // An advisory read can only defer pickup. Both ordinary placement and
    // offers require a free claim and completed dependencies, even if an
    // owner explicitly allows someone else to help. Never reuse this read
    // (including its reservations) to issue a claim.
    pub(super) fn idle_before_capture(
        &mut self,
        store: &Store,
        project: &str,
        dir: &Path,
        agent: &str,
        session: &str,
    ) -> Result<bool> {
        if self.plan.is_none() || store.binding(project)?.is_none() {
            return Ok(false);
        }
        let data = store.load_tasks(dir, project)?;
        let agents = store.load_agents(dir, project)?;
        let ts = now();
        let Some(reg) = active_claimant(&agents, agent, Some(session), &ts)? else {
            // Report expiration, draining or removal via the normal path.
            return Ok(false);
        };
        self.check_worker(reg)?;
        let mut preview = Self::new(self.skipped, self.plan);
        if preview.admit(&data, project)? {
            if data.tasks.iter().any(|t| {
                preview.allows(t)
                    && t.workflow.is_none()
                    && compatible(t, reg)
                    && eligible_without_role(&data, t, agent, false, &ts)
            }) {
                return Ok(false);
            }
            preview.describe_idle(&data, &ts);
        }
        self.state = preview.state;
        self.waiting_on = preview.waiting_on;
        Ok(true)
    }

    pub(super) fn timed_out(&mut self) -> bool {
        if self
            .plan
            .is_some_and(|(p, start)| start.elapsed() >= Duration::from_secs(p.deadline_secs))
        {
            self.state = PlanState::Deadline;
            return true;
        }
        false
    }

    pub(super) fn admit(&mut self, data: &TasksFile, project: &str) -> Result<bool> {
        let Some((plan, _)) = self.plan else {
            return Ok(true);
        };
        let mut found = 0;
        let mut completed = true;
        for task in &data.tasks {
            if plan.ids.contains(&task.id) {
                found += 1;
                completed &= task.status == Status::Completed;
            }
        }
        if found != plan.ids.len()
            && let Some(&id) = plan
                .ids
                .iter()
                .find(|&&id| !data.tasks.iter().any(|t| t.id == id))
        {
            return Err(StoreError::TaskNotFound(id, project.into()));
        }
        if completed {
            self.state = PlanState::Completed;
            return Ok(false);
        }
        if self.skipped.len() >= plan.max_tasks && self.skipped.len() < plan.ids.len() {
            self.state = PlanState::MaxTasks;
            return Ok(false);
        }
        self.reserved.extend(
            data.work
                .budget
                .reservations()
                .map(|(id, ..)| id)
                .filter(|id| plan.ids.contains(id)),
        );
        Ok(!self.timed_out())
    }

    pub(super) fn allows(&self, t: &Task) -> bool {
        self.plan
            .is_none_or(|(p, _)| p.ids.contains(&t.id) && !self.reserved.contains(&t.id))
            && !self.already_processed(t)
    }

    // A successor of a card processed in this run is deliberately ineligible,
    // even when the successor already existed when the plan started.
    fn already_processed(&self, t: &Task) -> bool {
        self.skipped.contains(&t.id)
            || t.recurring_from
                .is_some_and(|parent| self.skipped.contains(&parent))
    }

    // Describe the same snapshot that failed to yield a pickup. A live call
    // on another worker can still finish, even with an outstanding hold.
    pub(super) fn describe_idle(&mut self, data: &TasksFile, ts: &str) -> bool {
        let Some((plan, _)) = self.plan else {
            return false;
        };
        let mut state = PlanState::Exhausted;
        for t in &data.tasks {
            if !plan.ids.contains(&t.id) || t.status == Status::Completed {
                continue;
            }
            if t.claimed_by.is_some() && !lease_expired(t, ts) {
                if !self.already_processed(t) {
                    state = PlanState::Busy;
                    self.waiting_on = Some(t.id);
                }
            } else if has_runner_call(data, t.id)
                || self.reserved.contains(&t.id)
                || data
                    .work
                    .assignments
                    .get(&t.id)
                    .and_then(|h| h.last())
                    .and_then(|a| a.report_recovery.as_ref())
                    .is_some_and(|r| r.pending())
            {
                state = PlanState::RecoveryRequired;
                break;
            } else if !self.already_processed(t) {
                if matches!(t.status, Status::Blocked | Status::Deleted) {
                    state = PlanState::Blocked;
                    break;
                }
                if !blockers_done(&data.tasks, t) {
                    state = PlanState::Dependencies;
                    self.waiting_on = Some(t.id);
                } else if state == PlanState::Exhausted {
                    state = PlanState::Idle;
                    self.waiting_on = Some(t.id);
                }
            }
        }
        self.state = state;
        true
    }
}
