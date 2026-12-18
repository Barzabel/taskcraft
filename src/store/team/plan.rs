//! Process-local limits for runner pickup. No new stored state or client authority.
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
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

pub(crate) struct PickupFilter<'a> {
    skipped: &'a HashSet<u64>,
    plan: Option<(&'a TaskPlan, Instant)>,
    reserved: HashSet<u64>,
    pub state: PlanState,
}

impl<'a> PickupFilter<'a> {
    pub fn new(skipped: &'a HashSet<u64>, plan: Option<(&'a TaskPlan, Instant)>) -> Self {
        Self {
            skipped,
            plan,
            reserved: HashSet::new(),
            state: PlanState::Idle,
        }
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
                } else if state == PlanState::Exhausted {
                    state = PlanState::Idle;
                }
            }
        }
        self.state = state;
        true
    }
}
