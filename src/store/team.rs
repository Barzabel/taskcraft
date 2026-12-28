//! Session-bound work on ordinary tasks. The task, lease and handoff log change in one save.
use super::*;
use clap::Subcommand;
use schemars::JsonSchema;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

mod brief;
pub(crate) mod budget;
mod checkpoint;
mod coordination;
pub(crate) mod dispatch;
#[cfg(test)]
mod fence_tests;
mod inbox;
pub(crate) mod journal;
pub(in crate::store) mod offers;
pub(crate) mod plan;
mod presence;
pub(in crate::store) mod progress;
pub(crate) mod reports;
mod resume;
mod risks;
mod stats;
mod sync;
pub(super) use checkpoint::latest_checkpoint;
pub use coordination::Intent;
pub use inbox::{Ack, InboxRequest};
pub use stats::Usage;
pub(crate) use stats::{MAX_USAGE, valid_model};
pub use sync::SyncRequest;

// Process-local evidence policy. It is never part of a client request.
pub(crate) enum Capture<'a> {
    Current,
    Verified(&'a workspace::Binding),
    Delivery(Option<&'a workspace::Binding>, Option<&'a str>),
    ReportDraft(Option<&'a str>),
}

#[derive(Debug, Clone, Deserialize, JsonSchema, Subcommand)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkAction {
    /// Mark an observed wait inside an attempt, or end it. Neither lease is renewed.
    Wait {
        #[arg(long)]
        id: u64,
        #[arg(long)]
        attempt: u64,
        /// answer, review, external, resource or resume.
        #[arg(long)]
        reason: String,
    },
    /// Reserve a spending ceiling before a provider call. Send usage with the same event_id.
    Reserve {
        #[arg(long)]
        id: u64,
        #[arg(long)]
        attempt: u64,
        #[arg(long)]
        event_id: String,
        /// Maximum cost of this call in millionths of a US dollar.
        #[arg(long)]
        max_microusd: u64,
    },
    /// Publish or replace this attempt's plan. Advisory only, including on verified tasks.
    Intent {
        #[arg(long)]
        id: u64,
        #[arg(long)]
        attempt: u64,
        #[command(flatten)]
        #[serde(flatten)]
        plan: Intent,
    },
    /// Replace the set of ready subtasks offered to idle peers by this parent attempt.
    Offer {
        /// The parent card currently held by the owner of the subtasks.
        #[arg(long)]
        id: u64,
        #[arg(long)]
        attempt: u64,
        /// Direct subtask. Repeat to offer more than one.
        #[arg(long = "child", required_unless_present = "withdraw")]
        #[serde(default)]
        children: Vec<u64>,
        /// Require this additional registered capability from helpers.
        #[arg(long)]
        capability: Option<String>,
        /// Stop offering subtasks. Does not affect an existing claim.
        #[arg(long, conflicts_with_all = ["children", "capability"])]
        #[serde(default)]
        withdraw: bool,
    },
    /// Record one usage event. A client invocation may include several provider requests.
    Usage {
        #[arg(long)]
        id: u64,
        #[arg(long)]
        attempt: u64,
        #[command(flatten)]
        #[serde(flatten)]
        event: Usage,
    },
    /// Atomically take the highest-priority eligible card, or request a specific one.
    Take {
        #[arg(long)]
        id: Option<u64>,
        /// Allow taking cards assigned to other agents.
        #[arg(long)]
        #[serde(default)]
        any_owner: bool,
        /// For an idle session, spread equally urgent work across the team.
        #[arg(long, conflicts_with_all = ["id", "any_owner"])]
        #[serde(default)]
        balanced: bool,
        /// Take an offered subtask only when there is no ordinary work for this session.
        #[arg(long, requires = "balanced")]
        #[serde(default)]
        accept_offers: bool,
        #[arg(long)]
        lease_ttl: Option<u64>,
        /// Include a Markdown context brief in this receipt (500..24000 characters).
        #[arg(long)]
        context_chars: Option<usize>,
        /// Skip new claims after this many ordinary handoffs since completion (minimum 1).
        #[arg(long)]
        max_handoffs: Option<usize>,
    },
    /// Save a note, optionally with recovery details, and renew the task lease.
    Checkpoint {
        #[arg(long)]
        id: u64,
        #[arg(long)]
        attempt: u64,
        #[arg(long)]
        note: String,
        /// Unique within this attempt. Retry the same payload without writing twice.
        #[arg(long)]
        client_checkpoint_id: Option<String>,
        #[command(flatten)]
        #[serde(flatten)]
        details: checkpoint::Details,
    },
    /// Renew the current attempt's task lease (registration heartbeat is separate).
    Renew {
        #[arg(long)]
        id: u64,
        #[arg(long)]
        attempt: u64,
    },
    /// Send work to the next role with the findings and a specific next step.
    Handoff {
        #[arg(long)]
        id: u64,
        #[arg(long)]
        attempt: u64,
        /// analysis, design, development, testing or coordination.
        #[arg(long)]
        to: String,
        #[arg(long)]
        summary: String,
    },
    /// Submit the clean linked checkout for a separate tester to run a check.
    Submit {
        #[arg(long)]
        id: u64,
        #[arg(long)]
        attempt: u64,
        #[arg(long)]
        summary: String,
        /// Required stdout (trimmed) when the check exits with 0.
        #[arg(long)]
        expected: String,
    },
    /// Commit the final result and complete the card. Human acceptance is separate.
    Finish {
        #[arg(long)]
        id: u64,
        #[arg(long)]
        attempt: u64,
        #[arg(long)]
        result: String,
    },
    /// Return the task to the same queue with a reason for the next worker.
    Release {
        #[arg(long)]
        id: u64,
        #[arg(long)]
        attempt: u64,
        #[arg(long)]
        reason: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Assignment {
    pub(super) number: u64,
    pub(super) agent: String,
    session: String,
    // A managed process is tied to one registration generation. Explicit
    // restart opens a new attempt. Legacy and manual claims keep their rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runner_registration_id: Option<String>,
    work_type: WorkType,
    started_at: String,
    ttl: u64,
    pub(super) notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    checkpoints: Vec<checkpoint::Entry>,
    pub(super) outcome: Option<String>,
    ended_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    start: Option<workspace::Snapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) evidence: Option<workspace::Snapshot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    usage: Vec<Usage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    report_recovery: Option<reports::ReportRecovery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runner_call: Option<journal::PendingCall>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    offers: Vec<offers::Offer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delegation: Option<offers::Delegation>,
    #[serde(default, skip_serializing_if = "progress::Boundary::is_empty")]
    progress: progress::Boundary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    intent: Option<Intent>,
}

#[derive(Debug, Serialize)]
pub struct Receipt {
    pub id: u64,
    pub attempt: u64,
    pub subject: String,
    pub status: Status,
    pub work_type: WorkType,
    pub lease_until: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<knowledge::Context>,
    #[serde(skip_serializing_if = "Option::is_none")]
    delegation: Option<offers::Delegation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    offered_children: Option<Vec<u64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inbox: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    intent: Option<Intent>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    overlaps: Vec<Value>,
}

pub(super) type History = BTreeMap<u64, Vec<Assignment>>;

/// Public precondition for a manual return. It cannot authorize worker writes.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Recovery {
    agent: String,
    attempt: u64,
    lease_until: String,
}

impl Assignment {
    fn show_runner_call(&self, view: &mut Value) {
        if let Some(call) = &self.runner_call {
            view["runner_call"] = json!({"event_id":call.event_id,"model":call.model});
        }
    }

    // Never serialize the raw assignment outside the on-disk project file.
    fn public_view(&self, task: &Task, ts: &str, with_notes: bool) -> Value {
        let to = self.outcome.as_deref().and_then(|v| v.strip_prefix("→ "));
        let state = match self.outcome.as_deref() {
            Some(_) if to.is_some() => "handoff",
            Some(value) => value,
            None if lease_expired(task, ts) => "expired",
            None => "working",
        };
        let mut view = json!({
            "attempt": self.number, "agent": self.agent, "work_type": self.work_type,
            "started_at": self.started_at, "ended_at": self.ended_at, "state": state,
            "to": to, "note_count": self.notes.len(),
        });
        self.show_runner_call(&mut view);
        if let Some(from) = &self.delegation {
            view["delegation"] = json!(from);
        }
        if let Some(recovery) = &self.report_recovery {
            view["report_recovery"] = recovery.public_view(with_notes);
        }
        if with_notes {
            view["notes"] = json!(self.notes);
            if !self.checkpoints.is_empty() {
                view["checkpoints"] = json!(self.checkpoints);
            }
            if let Some(plan) = &self.intent {
                view["intent"] = json!(plan);
            }
            view["calls"] = json!(self.usage.len());
            view["start"] = json!(self.start);
            view["evidence"] = json!(self.evidence);
        }
        view
    }

    fn matches_claim(&self, t: &Task) -> bool {
        self.outcome.is_none()
            && self.work_type == t.work_type
            && t.workflow.is_none()
            && t.status == Status::InProgress
            && t.claimed_by.as_ref() == Some(&self.agent)
    }

    fn belongs_to(&self, reg: &AgentRegistration) -> bool {
        self.agent == reg.agent_id
            && self.session == reg.session_id
            && self
                .runner_registration_id
                .as_ref()
                .is_none_or(|id| reg.registration_id.as_ref() == Some(id))
    }

    pub(super) fn is_current(
        &self,
        t: &Task,
        reg: &AgentRegistration,
        attempt: u64,
        ts: &str,
    ) -> bool {
        self.number == attempt
            && self.belongs_to(reg)
            && self.matches_claim(t)
            && !lease_expired(t, ts)
    }

    fn recovery(&self, t: &Task, ts: &str) -> Option<Recovery> {
        if self.runner_call.is_some() || !self.matches_claim(t) || !lease_expired(t, ts) {
            return None;
        }
        Some(Recovery {
            agent: self.agent.clone(),
            attempt: self.number,
            lease_until: t.lease_until.clone()?,
        })
    }
}

/// Warn the next worker even if the previous one never wrote a checkpoint.
pub(super) fn interruption(history: &History, t: &Task) -> Option<String> {
    if t.workflow.is_some() || !matches!(t.status, Status::Pending | Status::InProgress) {
        return None;
    }
    let (last, earlier) = history.get(&t.id)?.split_last()?;
    let interrupted = if last.matches_claim(t) && lease_expired(t, &now()) {
        last
    } else {
        let previous = if last.matches_claim(t) && last.notes.is_empty() {
            earlier.last()?
        } else {
            last
        };
        if !matches!(
            previous.outcome.as_deref(),
            Some("expired" | "requeued" | "resumed")
        ) {
            return None;
        }
        previous
    };
    (interrupted.work_type == t.work_type).then(|| {
        format!(
            "Прервана попытка №{} ({}). Проверьте уже выполненные изменения перед повтором.",
            interrupted.number, interrupted.agent
        )
    })
}

pub(super) fn board_activity(
    data: &TasksFile,
    ts: &str,
    registry: impl FnOnce() -> Option<AgentsFile>,
) -> BTreeMap<u64, Value> {
    let needs_registry = data
        .work
        .assignments
        .values()
        .any(|h| h.last().is_some_and(|a| !a.offers.is_empty()))
        || data.tasks.iter().any(|t| progress::candidate(data, t));
    let agents = needs_registry.then(registry).flatten();
    let offers = agents
        .as_ref()
        .map(|a| offers::open(data, a, ts))
        .unwrap_or_default();
    data.tasks
        .iter()
        .filter(|t| t.status != Status::Deleted)
        .filter_map(|t| {
            task_activity(data, t, ts, agents.as_ref(), offers.get(&t.id)).map(|item| (t.id, item))
        })
        .collect()
}

fn task_activity(
    data: &TasksFile,
    t: &Task,
    ts: &str,
    agents: Option<&AgentsFile>,
    offer: Option<&offers::Delegation>,
) -> Option<Value> {
    let history = data.work.assignments.get(&t.id);
    let last = history.and_then(|items| items.last());
    let book = data.work.sources.get(&t.id);
    let alert = agents
        .filter(|_| progress::candidate(data, t))
        .and_then(|agents| progress::alert(data, t, ts, &placement(data, agents, t, ts)));
    if last.is_none() && book.is_none() && alert.is_none() && offer.is_none() {
        return None;
    }
    let mut activity = json!({
        "latest": last.map(|a| a.public_view(t, ts, false)),
        "managed": last.is_some_and(|a| a.outcome.is_none()
            || a.report_recovery.as_ref().is_some_and(|r| r.pending())),
        "recovery": last.and_then(|a| a.recovery(t, ts)),
        "last_note": last_note(data.cycle_attempts(t.id)),
        "source_revision": book.map(|b| b.revision),
        "source_ids": book.into_iter().flat_map(|b| b.items.iter().map(|item| item.id)).collect::<Vec<_>>(),
    });
    if let Some(alert) = alert {
        activity["progress_alert"] = alert;
    }
    if let Some(offer) = offer {
        activity["offer"] = json!(offer);
    }
    Some(activity)
}

fn last_note(items: &[Assignment]) -> Option<String> {
    items.iter().rev().find_map(|a| {
        a.notes
            .last()
            .map(|n| format!("{} · {}", a.agent, knowledge::shorten(n, 240)))
    })
}

fn conflict(message: &str) -> StoreError {
    StoreError::Workflow(message.into())
}

/// #99: the next monotonic attempt number. Compaction removes old records, so
/// the history length is no longer a valid counter; use the highest surviving
/// number (or the compacted high-water mark) instead. Never reuses a number.
pub(super) fn next_attempt_number(data: &TasksFile, id: u64) -> u64 {
    let last = data
        .work
        .assignments
        .get(&id)
        .and_then(|h| h.last())
        .map(|a| a.number);
    let compacted = data.work.compacted.get(&id).map(|c| c.max_number);
    last.into_iter()
        .chain(compacted)
        .max()
        .map_or(1, |n| n + 1)
}

// Releases, retries and process restarts must not reset the transfer count.
fn handoffs(data: &TasksFile, id: u64) -> impl Iterator<Item = &Assignment> {
    data.work
        .assignments
        .get(&id)
        .into_iter()
        .flatten()
        .rev()
        .take_while(|a| a.outcome.as_deref() != Some("completed"))
        .filter(|a| a.outcome.as_deref().is_some_and(|o| o.starts_with("→ ")))
}

fn limit_reached(data: &TasksFile, id: u64, max: Option<usize>) -> bool {
    max.is_some_and(|n| handoffs(data, id).take(n).count() == n)
}

pub(super) fn has_runner_call(data: &TasksFile, id: u64) -> bool {
    data.work
        .assignments
        .get(&id)
        .and_then(|h| h.last())
        .is_some_and(|a| a.runner_call.is_some())
}

fn pending_call_error() -> StoreError {
    conflict("pending runner call: check agent recover-runs before changing the assignment")
}

pub(super) fn guard(data: &TasksFile, id: u64) -> Result<()> {
    let Some(last) = data.work.assignments.get(&id).and_then(|a| a.last()) else {
        return Ok(());
    };
    if last.runner_call.is_some() {
        return Err(pending_call_error());
    }
    if last.report_recovery.as_ref().is_some_and(|r| r.pending()) {
        return Err(conflict(
            "interrupted report awaiting manager review: use agent recover-report before requeueing",
        ));
    }
    if last.outcome.is_none() {
        return Err(conflict(
            "session-bound task: use agent_work with the current attempt or take it again after expiry",
        ));
    }
    Ok(())
}

pub(super) fn expire(history: &mut History, id: u64, ts: &str) -> Result<()> {
    if let Some(last) = history
        .get_mut(&id)
        .and_then(|v| v.last_mut())
        .filter(|a| a.outcome.is_none())
    {
        if last.runner_call.is_some() {
            return Err(pending_call_error());
        }
        last.ended_at = Some(ts.into());
        last.outcome = Some("expired".into());
    }
    Ok(())
}

pub(super) fn evidence(
    data: &TasksFile,
    id: u64,
    compact: bool,
    mut add: impl FnMut(&'static str, String, String),
) {
    let items = if compact {
        data.cycle_attempts(id)
    } else {
        data.work
            .assignments
            .get(&id)
            .map_or(&[][..], Vec::as_slice)
    };
    for a in items.iter().rev() {
        let name = format!(
            "№{} · {} · {} · {}",
            a.number,
            a.agent,
            a.work_type,
            a.ended_at.as_ref().unwrap_or(&a.started_at)
        );
        if let Some((manager, text)) = a.report_recovery.as_ref().and_then(|r| r.evidence()) {
            add(
                "progress",
                format!("{name} · восстановленный черновик · {manager}"),
                text,
            );
        }
        if !compact {
            for entry in a.checkpoints.iter().rev().filter(|e| e.structured()) {
                add(
                    "progress",
                    format!("{name} · контрольная точка"),
                    entry.summary(a),
                );
            }
        }
        for (i, note) in a.notes.iter().rev().enumerate() {
            let (source, kind) = match (i, a.outcome.as_deref()) {
                (0, Some(to)) if to.starts_with('→') => ("handoff", to),
                (0, Some("released")) => ("progress", "возврат в очередь"),
                _ => ("progress", "заметка"),
            };
            add(source, format!("{name} · {kind}"), note.clone());
        }
        if let Some(snapshot) = &a.evidence {
            add("progress", format!("{name} · версия"), snapshot.short());
        }
    }
}

pub(super) fn independent(data: &TasksFile, t: &Task, agent: &str, session: Option<&str>) -> bool {
    if t.work_type != WorkType::Testing {
        return true;
    }
    if let Some(flow) = &t.workflow {
        return flow.permits(agent, t.work_type)
            && !flow
                .attempts
                .iter()
                .rev()
                .find(|a| a.outcome == Some(workflow::Outcome::Submitted))
                .is_some_and(|a| Some(a.session.as_str()) == session);
    }
    independent_handoff(&data.work.assignments, t.id, agent, session)
}

fn independent_handoff(history: &History, id: u64, agent: &str, session: Option<&str>) -> bool {
    history
        .get(&id)
        .into_iter()
        .flatten()
        .rev()
        .find(|a| a.outcome.as_deref() == Some("→ testing"))
        .is_none_or(|a| a.agent != agent && Some(a.session.as_str()) != session)
}

fn compatible(t: &Task, a: &AgentRegistration) -> bool {
    a.roles
        .iter()
        .any(|r| allowed_claimant_roles(t.work_type).contains(&r.as_str()))
}

fn active_for(t: &Task, a: &AgentRegistration, ts: &str) -> bool {
    a.state == AgentState::Active && !registration_expired(a, ts) && compatible(t, a)
}

fn receipt(task: &Task, attempt: u64) -> Receipt {
    Receipt {
        id: task.id,
        attempt,
        subject: task.subject.clone(),
        status: task.status,
        work_type: task.work_type,
        lease_until: task.lease_until.clone(),
        context: None,
        delegation: None,
        offered_children: None,
        inbox: None,
        intent: None,
        overlaps: Vec::new(),
    }
}

pub fn target(to: &str) -> Result<WorkType> {
    let next = WorkType::parse(to)?;
    if matches!(next, WorkType::Acceptance | WorkType::General) {
        return Err(conflict(
            "handoff requires analysis, design, development, testing or coordination",
        ));
    }
    Ok(next)
}

fn required(s: &str) -> Result<()> {
    if s.trim().is_empty() {
        return Err(conflict(
            "provide a non-empty result, checkpoint or handoff note",
        ));
    }
    Ok(())
}

impl Store {
    /// Edits to the inputs of a managed task use the same fence as its output.
    pub(super) fn check_source_writer(
        &self,
        dir: &Path,
        data: &TasksFile,
        t: &Task,
        worker: Option<&Worker>,
    ) -> Result<()> {
        let Some(w) = worker else {
            return guard(data, t.id);
        };
        let agents = self.load_agents(dir, &data.project)?;
        let reg = &agents.agents[Self::agent_session_index(&agents, &w.agent, &w.session)?];
        let ts = now();
        if registration_expired(reg, &ts)
            || !compatible(t, reg)
            || !data
                .work
                .assignments
                .get(&t.id)
                .and_then(|v| v.last())
                .is_some_and(|a| a.is_current(t, reg, w.attempt, &ts))
        {
            return Err(conflict("stale or expired work attempt"));
        }
        Ok(())
    }

    /// Compare the routing fields the human saw. Only an exact match on the last expired
    /// assignment can also return a claimed task, in the same write as the new routing.
    pub fn queue_for_team(
        &self,
        project: &str,
        id: u64,
        request: QueueRequest,
    ) -> Result<TaskView> {
        let next = WorkType::parse(&request.work_type)?;
        if next == WorkType::Acceptance {
            return Err(conflict("Приёмку выполняет человек"));
        }
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let task = data
            .tasks
            .iter_mut()
            .find(|t| t.id == id && t.status != Status::Deleted)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.into()))?;
        let changed = || conflict("Задача изменилась. Откройте её заново и проверьте назначение.");
        if task.workflow.is_some()
            || task.status != request.previous_status
            || task.work_type != request.previous_type
            || task.owner != request.previous_owner
        {
            return Err(changed());
        }
        let ts = now();
        let owner = request
            .owner
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        if let Some(expected) = request.recover {
            data.work
                .assignments
                .get(&id)
                .and_then(|items| items.last())
                .filter(|a| a.recovery(task, &ts).as_ref() == Some(&expected))
                .ok_or_else(changed)?;
            if next != task.work_type {
                return Err(changed());
            }
            if let Some(name) = &owner
                && !self.load_agents(&dir, project)?.agents.iter().any(|a| {
                    &a.agent_id == name
                        && active_for(task, a, &ts)
                        && (task.work_type != WorkType::Testing
                            || independent_handoff(
                                &data.work.assignments,
                                id,
                                name,
                                Some(&a.session_id),
                            ))
                })
            {
                return Err(conflict(
                    "Исполнитель недоступен. Выберите другого агента или верните задачу без назначения.",
                ));
            }
            let last = data
                .work
                .assignments
                .get_mut(&id)
                .and_then(|items| items.last_mut())
                .expect("checked recovery");
            last.outcome = Some("requeued".into());
            last.ended_at = task.lease_until.clone().or_else(|| Some(ts.clone()));
            task.claimed_by = None;
            task.claimed_at = None;
            task.lease_until = None;
            task.owner = owner;
        } else {
            if task.claimed_by.is_some()
                || !matches!(
                    task.status,
                    Status::Backlog | Status::Refinement | Status::Pending
                )
            {
                return Err(changed());
            }
            task.work_type = next;
            task.owner = owner;
            self.validate_task_owner(&dir, project, task)?;
        }
        task.status = Status::Pending;
        task.updated_at = ts;
        project_work::save(&dir, &mut data)?;
        Ok(self.view(&data, data.tasks.iter().find(|t| t.id == id).unwrap()))
    }

    pub fn agent_work(
        &self,
        project: &str,
        agent: &str,
        session: &str,
        action: WorkAction,
    ) -> Result<Option<Receipt>> {
        self.work_excluding(
            project,
            agent,
            session,
            action,
            &HashSet::new(),
            Capture::Current,
        )
    }

    /// A managed runner retains the generation returned by registration,
    /// even if a different client reuses its public session value.
    pub(crate) fn runner_work(
        &self,
        project: &str,
        worker: &AgentRegistration,
        action: WorkAction,
        capture: Capture<'_>,
    ) -> Result<Option<Receipt>> {
        self.work_filtered(
            project,
            &worker.agent_id,
            &worker.session_id,
            action,
            &mut plan::PickupFilter::new(&HashSet::new(), None).for_runner(worker),
            capture,
        )
    }

    pub(crate) fn work_excluding(
        &self,
        project: &str,
        agent: &str,
        session: &str,
        action: WorkAction,
        skip: &HashSet<u64>,
        capture: Capture<'_>,
    ) -> Result<Option<Receipt>> {
        self.work_filtered(
            project,
            agent,
            session,
            action,
            &mut plan::PickupFilter::new(skip, None),
            capture,
        )
    }

    pub(crate) fn work_filtered(
        &self,
        project: &str,
        agent: &str,
        session: &str,
        action: WorkAction,
        filter: &mut plan::PickupFilter<'_>,
        capture: Capture<'_>,
    ) -> Result<Option<Receipt>> {
        validate_agent(agent)?;
        validate_session_id(session)?;
        if matches!(
            action,
            WorkAction::Take {
                accept_offers: true,
                balanced: false,
                ..
            }
        ) {
            return Err(conflict("accept_offers requires balanced pickup"));
        }
        if let WorkAction::Take {
            balanced: true,
            id,
            any_owner,
            ..
        } = &action
            && (id.is_some() || *any_owner)
        {
            return Err(conflict("balanced pickup cannot include id or any_owner"));
        }
        // Only the runner can present delivery authority. An inner None
        // denotes a legacy run, which must also match an absent marker.
        let delivery = match (&action, &capture) {
            (
                WorkAction::Finish { .. } | WorkAction::Handoff { .. } | WorkAction::Submit { .. },
                Capture::Delivery(_, nonce),
            )
            | (WorkAction::Checkpoint { .. }, Capture::ReportDraft(nonce)) => Some(*nonce),
            (_, Capture::Delivery(..) | Capture::ReportDraft(..)) => {
                return Err(conflict("invalid runner delivery action"));
            }
            _ => None,
        };
        let worker = |attempt| Worker {
            agent: agent.into(),
            session: session.into(),
            attempt,
        };
        if let WorkAction::Reserve {
            id,
            attempt,
            event_id,
            max_microusd,
        } = action
        {
            return self.reserve(project, worker(attempt), id, event_id, Some(max_microusd));
        }
        if let WorkAction::Offer {
            id,
            attempt,
            children,
            capability,
            withdraw,
        } = action
        {
            if withdraw != children.is_empty() || (withdraw && capability.is_some()) {
                return Err(conflict(
                    "offer requires children or an explicit withdrawal",
                ));
            }
            let dir = self.project_dir(project)?;
            let _lock = acquire_lock(&dir)?;
            let mut data = self.load_tasks(&dir, project)?;
            let agents = self.load_agents(&dir, project)?;
            let reg = &agents.agents[Self::agent_session_index(&agents, agent, session)?];
            let changed = offers::publish(
                &mut data,
                &agents,
                reg,
                &now(),
                id,
                attempt,
                &children,
                capability.as_deref(),
            )?;
            let parent = data
                .tasks
                .iter()
                .find(|t| t.id == id)
                .ok_or_else(|| StoreError::TaskNotFound(id, project.into()))?;
            let mut response = receipt(parent, attempt);
            if changed {
                project_work::save(&dir, &mut data)?;
            }
            response.offered_children = Some(
                data.work.assignments[&id]
                    .last()
                    .expect("published attempt")
                    .offers
                    .iter()
                    .map(|o| o.id)
                    .collect(),
            );
            return Ok(Some(response));
        }
        if let WorkAction::Wait {
            id,
            attempt,
            reason,
        } = action
        {
            let dir = self.project_dir(project)?;
            let _lock = acquire_lock(&dir)?;
            let mut data = self.load_tasks(&dir, project)?;
            let task = data
                .tasks
                .iter()
                .find(|t| t.id == id)
                .ok_or_else(|| StoreError::TaskNotFound(id, project.into()))?;
            let worker = worker(attempt);
            if task.workflow.is_some() {
                self.validate_workflow_worker(&dir, project, task, &worker, &now())?;
            } else {
                self.check_source_writer(&dir, &data, task, Some(&worker))?;
            }
            let response = receipt(task, attempt);
            project_work::critical::set_wait(&mut data, id, &reason)?;
            project_work::save(&dir, &mut data)?;
            return Ok(Some(response));
        }
        if let WorkAction::Intent { id, attempt, plan } = action {
            return self
                .publish_intent(project, id, worker(attempt), plan)
                .map(Some);
        }
        if let WorkAction::Usage { id, attempt, event } = action {
            return self.usage(project, worker(attempt), id, event);
        }
        let dir = self.project_dir(project)?;
        if matches!(action, WorkAction::Take { .. })
            && filter.idle_before_capture(self, project, &dir, agent, session)?
        {
            if let Capture::Verified(binding) = capture {
                self.check_binding(project, binding)?;
            }
            return Ok(None);
        }
        let mut checkpoint_capture = Ok(None);
        let snapshot = match (&action, capture) {
            // Never re-read a changed or unavailable checkout for a draft.
            (WorkAction::Checkpoint { .. }, Capture::ReportDraft(_)) => None,
            (WorkAction::Checkpoint { .. }, _) => {
                // Capture outside the writer lock, defer errors until after
                // checking the session, attempt and idempotency key.
                checkpoint_capture = self.snapshot(project);
                None
            }
            (WorkAction::Take { .. } | WorkAction::Submit { .. }, Capture::Verified(binding))
            | (_, Capture::Delivery(Some(binding), _)) => {
                self.check_binding(project, binding)?;
                Some(self.snapshot_at(project, binding)?)
            }
            (
                WorkAction::Take { .. }
                | WorkAction::Handoff { .. }
                | WorkAction::Finish { .. }
                | WorkAction::Submit { .. },
                _,
            ) => self.snapshot(project)?,
            _ => None,
        };
        let lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let mut agents = self.load_agents(&dir, project)?;
        let reg_index = Self::agent_session_index(&agents, agent, session)?;
        let reg = &agents.agents[reg_index];
        filter.check_worker(reg)?;
        let ts = now();
        if registration_expired(reg, &ts) {
            return Err(StoreError::AgentSessionExpired(agent.into()));
        }
        let (id, attempt) = match &action {
            WorkAction::Take {
                id,
                lease_ttl,
                any_owner,
                balanced,
                accept_offers,
                context_chars,
                max_handoffs,
            } => {
                if *max_handoffs == Some(0) {
                    return Err(conflict("max_handoffs must be positive"));
                }
                if reg.state != AgentState::Active {
                    return Err(StoreError::AgentSessionDraining(agent.into()));
                }
                let ttl = validate_lease_ttl(lease_ttl.unwrap_or(DEFAULT_LEASE_TTL_SECS))?;
                if let Some(size) = context_chars {
                    knowledge::check_budget(*size)?;
                }
                if !filter.admit(&data, project)? {
                    return Ok(None);
                }
                let allowed = |t: &Task| {
                    t.workflow.is_none()
                        && filter.allows(t)
                        && !limit_reached(&data, t.id, *max_handoffs)
                };
                let eligible = |t: &Task| {
                    id.is_none_or(|n| n == t.id)
                        && allowed(t)
                        && compatible(t, reg)
                        && independent(&data, t, agent, Some(session))
                        && eligible_without_role(&data, t, agent, !any_owner, &ts)
                };
                let mut candidates = data.tasks.iter().enumerate().filter(|(_, t)| eligible(t));
                let mut pick = candidates
                    .clone()
                    .min_by_key(|(_, t)| (priority_rank(t.priority), t.id));
                let mut delegation = None;
                if *balanced && let Some((_, first)) = pick {
                    // A recommendation never grants a claim. Re-check the exact
                    // same eligibility predicate inside this transaction.
                    pick = coordination::balanced_pick(&data, &agents, reg, &ts, first, allowed)
                        .and_then(|selected| candidates.find(|(_, t)| t.id == selected));
                } else if *accept_offers
                    && let Some((idx, from)) =
                        coordination::offered_pick(&data, &agents, reg, &ts, allowed)
                {
                    pick = Some((idx, &data.tasks[idx]));
                    delegation = Some(from);
                }
                let Some((idx, t)) = pick else {
                    if filter.describe_idle(&data, &ts) {
                        return Ok(None);
                    }
                    if let Some(id) = id {
                        let t = data
                            .tasks
                            .iter()
                            .find(|t| t.id == *id && t.status != Status::Deleted)
                            .ok_or_else(|| StoreError::TaskNotFound(*id, project.into()))?;
                        if t.workflow.is_some() {
                            return Err(conflict(
                                "verified task: use task_claim and task_workflow",
                            ));
                        }
                        if has_runner_call(&data, t.id) {
                            return Err(pending_call_error());
                        }
                        if let Some(a) = data.work.assignments.get(id).and_then(|v| v.last())
                            && a.is_current(t, reg, a.number, &ts)
                            && compatible(t, reg)
                        {
                            drop(lock);
                            return Ok(Some(self.pickup(&data, t, a.number, *context_chars)));
                        }
                        if !independent(&data, t, agent, Some(session)) {
                            return Err(conflict("the candidate requires an independent tester"));
                        }
                        validate_typed_claimant(t, &agents, agent, Some(session), &ts)?;
                        if limit_reached(&data, t.id, *max_handoffs) {
                            return Err(conflict(
                                "handoff limit reached; inspect team_status history before continuing",
                            ));
                        }
                        return Err(conflict(
                            "task unavailable: check owner, status, blockers and lease in team_status",
                        ));
                    }
                    return Ok(None);
                };
                // Check again after placement and before changing any assignment.
                if !filter.allows(t) || filter.timed_out() {
                    return Ok(None);
                }
                let id = t.id;
                if let Some(plan) = filter.board {
                    plan.check_parent(&data, t)?;
                }
                if let Some(ticket) = filter.ticket {
                    self.admit_dispatch(ticket, &data, &agents, reg, t)?;
                }
                expire(
                    &mut data.work.assignments,
                    id,
                    t.lease_until.as_deref().unwrap_or(&ts),
                )?;
                let number = next_attempt_number(&data, id);
                let items = data.work.assignments.entry(id).or_default();
                items.push(Assignment {
                    number,
                    agent: agent.into(),
                    session: session.into(),
                    runner_registration_id: filter.runner_generation().map(str::to_owned),
                    work_type: t.work_type,
                    started_at: ts.clone(),
                    ttl,
                    notes: vec![],
                    checkpoints: vec![],
                    outcome: None,
                    ended_at: None,
                    start: snapshot,
                    evidence: None,
                    usage: vec![],
                    report_recovery: None,
                    runner_call: None,
                    offers: vec![],
                    delegation,
                    progress: Default::default(),
                    intent: None,
                });
                let t = &mut data.tasks[idx];
                t.status = Status::InProgress;
                t.claimed_by = Some(agent.into());
                t.claimed_at = Some(ts.clone());
                t.lease_until = lease_until_from(&ts, ttl);
                t.updated_at = ts;
                // Clear the advisory notice before committing a claim. A crash
                // between the two writes can only lose a hint, never a task.
                if agents.agents[reg_index].plan_wait.take().is_some() {
                    write_json_atomic(&dir, "agents.json", &agents)?;
                }
                project_work::save(&dir, &mut data)?;
                // Read optional comments, attachments and documents outside the writer lock.
                drop(lock);
                return Ok(Some(self.pickup(
                    &data,
                    &data.tasks[idx],
                    number,
                    *context_chars,
                )));
            }
            WorkAction::Usage { .. }
            | WorkAction::Offer { .. }
            | WorkAction::Intent { .. }
            | WorkAction::Wait { .. }
            | WorkAction::Reserve { .. } => unreachable!(),
            WorkAction::Checkpoint { id, attempt, .. }
            | WorkAction::Renew { id, attempt }
            | WorkAction::Handoff { id, attempt, .. }
            | WorkAction::Submit { id, attempt, .. }
            | WorkAction::Finish { id, attempt, .. }
            | WorkAction::Release { id, attempt, .. } => (*id, *attempt),
        };
        let idx = data
            .tasks
            .iter()
            .position(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.into()))?;
        let t = &data.tasks[idx];
        let a = data
            .work
            .assignments
            .get_mut(&id)
            .and_then(|items| items.last_mut())
            .filter(|a| a.is_current(t, reg, attempt, &ts))
            .ok_or_else(|| conflict("stale or expired work attempt"))?;
        if !matches!(action, WorkAction::Release { .. }) && !compatible(t, reg) {
            return Err(conflict("the registered role no longer matches this task"));
        }
        if let Some(nonce) = delivery {
            if nonce != a.runner_call.as_ref().map(|call| call.nonce.as_str()) {
                return Err(conflict("stale runner delivery"));
            }
        } else if a.runner_call.is_some()
            && !matches!(
                action,
                WorkAction::Renew { .. } | WorkAction::Checkpoint { .. }
            )
        {
            return Err(pending_call_error());
        }
        if matches!(
            action,
            WorkAction::Handoff { .. } | WorkAction::Finish { .. } | WorkAction::Submit { .. }
        ) && !blockers_done(&data.tasks, t)
        {
            return Err(conflict("task dependencies have reopened"));
        }
        let t = &mut data.tasks[idx];
        match action {
            WorkAction::Take { .. }
            | WorkAction::Offer { .. }
            | WorkAction::Usage { .. }
            | WorkAction::Intent { .. }
            | WorkAction::Wait { .. }
            | WorkAction::Reserve { .. } => {
                unreachable!()
            }
            WorkAction::Checkpoint {
                note,
                client_checkpoint_id,
                details,
                ..
            } => {
                if !a.checkpoint(note, client_checkpoint_id, details, checkpoint_capture, &ts)? {
                    let response = receipt(t, attempt);
                    return Ok(Some(response.with_intent(&data, &data.tasks[idx], &ts)));
                }
            }
            WorkAction::Renew { .. } => {}
            WorkAction::Submit {
                summary, expected, ..
            } => {
                required(&summary)?;
                required(&expected)?;
                // #114: expected persists in the workflow; comment-sized cap as #98.
                check_text_bytes("expected", &expected, MAX_COMMENT_BYTES)?;
                // #108: the summary becomes the task result; same cap as #98.
                check_text_bytes("result", &summary, MAX_TASK_TEXT_BYTES)?;
                if t.work_type != WorkType::Development {
                    return Err(conflict("submit requires a development attempt"));
                }
                // A previous checkpoint cannot attest to the current checkout.
                let revision = snapshot.as_ref().filter(|s| !s.dirty).ok_or_else(|| {
                    conflict("submit requires a clean checkout linked with project bind")
                })?;
                a.notes.push(summary.clone());
                a.outcome = Some("→ testing".into());
                let mut flow = Workflow {
                    expected,
                    candidate: None,
                    attempts: vec![],
                };
                flow.begin(agent, session, t.work_type, &a.started_at, a.ttl);
                let first = &mut flow.attempts[0];
                first.from_team = true;
                first.checkpoints = a.notes.clone();
                first.revision = Some(revision.revision.clone());
                first.evidence = Some(revision.clone());
                flow.candidate = Some(workflow::Candidate {
                    revision: revision.revision.clone(),
                    developer: agent.into(),
                });
                flow.close(workflow::Outcome::Submitted, &ts);
                t.workflow = Some(flow);
                t.result = summary;
                t.owner = None;
                t.human_accepted = false;
                t.status = Status::Pending;
                t.work_type = WorkType::Testing;
            }
            WorkAction::Handoff { to, summary, .. } => {
                required(&summary)?;
                // #108: handoff notes live in attempt history; comment-sized cap.
                check_text_bytes("handoff note", &summary, MAX_COMMENT_BYTES)?;
                t.work_type = target(&to)?;
                t.owner = None;
                t.status = Status::Pending;
                a.outcome = Some(format!("→ {to}"));
                a.notes.push(summary);
            }
            WorkAction::Finish { result, .. } => {
                required(&result)?;
                // #108: agent results carry the same cap as operator writes (#98).
                check_text_bytes("result", &result, MAX_TASK_TEXT_BYTES)?;
                t.status = Status::Completed;
                t.result = result;
                a.outcome = Some("completed".into());
            }
            WorkAction::Release { reason, .. } => {
                required(&reason)?;
                // #112: release reasons live in attempt history; comment-sized cap.
                check_text_bytes("release reason", &reason, MAX_COMMENT_BYTES)?;
                t.status = Status::Pending;
                a.outcome = Some("released".into());
                a.notes.push(reason);
            }
        }
        if delivery.is_some() {
            a.runner_call = None;
        }
        if snapshot.is_some() {
            a.evidence = snapshot;
        }
        t.updated_at = ts.clone();
        if a.outcome.is_some() {
            a.ended_at = Some(ts.clone());
            t.claimed_by = None;
            t.claimed_at = None;
            t.lease_until = None;
            clear_claim_if_finished(t);
        } else {
            t.lease_until = lease_until_from(&ts, a.ttl);
        }
        let response = receipt(t, attempt);
        let repeat = t.repeat;
        let next = if t.status == Status::Completed {
            spawn_next_instance(&mut data, idx, &ts)
        } else {
            None
        };
        project_work::save(&dir, &mut data)?;
        // Bind a board continuation to the exact saved result before another
        // writer can edit it, including edits within this timestamp.
        if let Some(ticket) = filter.ticket {
            ticket.delivered(&data, &data.tasks[idx]);
        }
        drop(lock);
        if let Some(next) = next {
            self.journal_append(project, &recurring_journal_entry(repeat, id, next), None)?;
        }
        Ok(Some(response.with_intent(&data, &data.tasks[idx], &ts)))
    }

    fn pickup(&self, data: &TasksFile, task: &Task, attempt: u64, chars: Option<usize>) -> Receipt {
        let mut result = receipt(task, attempt);
        result.delegation = data
            .work
            .assignments
            .get(&task.id)
            .and_then(|h| h.last())
            .filter(|a| a.number == attempt && a.matches_claim(task))
            .and_then(|a| a.delegation.clone());
        result.context =
            chars.map(|budget| self.context_for_cards(data, &[(task, Default::default())], budget));
        result.with_intent(data, task, &now())
    }

    /// Fetch either a single task's assignment history or the compact project queue.
    pub fn team_status(&self, project: &str, id: Option<u64>) -> Result<Value> {
        let dir = self.project_dir(project)?;
        let data = self.load_tasks(&dir, project)?;
        let ts = now();
        if let Some(id) = id {
            let task = data
                .tasks
                .iter()
                .find(|t| t.id == id && t.status != Status::Deleted)
                .ok_or_else(|| StoreError::TaskNotFound(id, project.into()))?;
            let attempts: Vec<_> = data
                .work
                .assignments
                .get(&id)
                .into_iter()
                .flatten()
                .rev()
                .map(|item| item.public_view(task, &ts, true))
                .collect();
            let checks: Vec<_> = task
                .workflow
                .iter()
                .flat_map(|w| w.attempts.iter().rev())
                .filter(|a| !a.from_team)
                .map(|a| {
                    let mut view = json!(a);
                    view.as_object_mut()
                        .expect("workflow attempt")
                        .remove("usage");
                    view.as_object_mut()
                        .expect("workflow attempt")
                        .remove("progress");
                    view["calls"] = json!(a.usage.len());
                    view.as_object_mut()
                        .expect("workflow attempt")
                        .remove("session");
                    view
                })
                .collect();
            let mut report =
                json!({"project":project, "id":id, "attempts":attempts, "checks":checks});
            if progress::candidate(&data, task)
                && let Ok(agents) = self.load_agents(&dir, project)
                && let Some(alert) =
                    progress::alert(&data, task, &ts, &placement(&data, &agents, task, &ts))
            {
                report["progress_alert"] = alert;
            }
            return Ok(report);
        }
        let agents = self.load_agents(&dir, project)?;
        let placements = placements(&data, &agents, &ts);
        let coordination::Recommendations {
            roster,
            suggestions,
            offers,
            offerable,
            ..
        } = coordination::recommend(&data, &agents, &placements, &ts);
        let queue: Vec<_> = placements
            .into_iter()
            .map(|(t, place)| {
                let mut entry = queue_entry(&data, &agents, t, &ts, place);
                if let Some(ids) = offerable.get(&t.id) {
                    entry["offerable_children"] = json!(ids);
                }
                if let Some(offer) = offers.get(&t.id) {
                    entry["offer"] = json!(offer);
                    if let Some(name) = suggestions.get(&t.id) {
                        entry["offer"]["suggested_agent"] = json!(name);
                    }
                } else if let Some(name) = suggestions.get(&t.id) {
                    entry["suggested_agent"] = json!(name);
                }
                entry
            })
            .collect();
        Ok(json!({"project":project,"agents":roster,"queue":queue}))
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Reason {
    Manual,
    Blocked,
    Disconnected,
    Working,
    Dependencies,
    Human,
    Expired,
    Unstaffed,
    Ready,
}

struct Placement<'a> {
    reason: Reason,
    blockers: Vec<u64>,
    available: Vec<&'a str>,
}

fn placements<'a>(
    data: &'a TasksFile,
    agents: &'a AgentsFile,
    ts: &str,
) -> Vec<(&'a Task, Placement<'a>)> {
    let mut tasks: Vec<_> = data
        .tasks
        .iter()
        .filter(|t| {
            matches!(
                t.status,
                Status::Pending
                    | Status::InProgress
                    | Status::Blocked
                    | Status::Review
                    | Status::Testing
            )
        })
        .collect();
    tasks.sort_by_key(|t| (priority_rank(t.priority), t.id));
    tasks
        .into_iter()
        .map(|t| (t, placement(data, agents, t, ts)))
        .collect()
}

fn placement<'a>(data: &TasksFile, agents: &'a AgentsFile, t: &Task, ts: &str) -> Placement<'a> {
    let blockers: Vec<_> = t
        .blocked_by
        .iter()
        .filter(|id| !resolved(&data.tasks, **id))
        .copied()
        .collect();
    let available: Vec<_> = agents
        .agents
        .iter()
        .filter(|a| {
            active_for(t, a, ts)
                && eligible_without_role(data, t, &a.agent_id, true, ts)
                && independent(data, t, &a.agent_id, Some(&a.session_id))
        })
        .map(|a| a.agent_id.as_str())
        .collect();
    let offline = presence::open_attempt(data, t).is_some_and(|(session, _)| {
        !agents.agents.iter().any(|reg| {
            Some(&reg.agent_id) == t.claimed_by.as_ref()
                && reg.session_id == session
                && !registration_expired(reg, ts)
                && compatible(t, reg)
        })
    });
    let active = t.claimed_by.is_some() && !lease_expired(t, ts);
    let reason = match t.status {
        Status::Review | Status::Testing => Reason::Manual,
        Status::Blocked => Reason::Blocked,
        Status::InProgress if t.claimed_by.is_none() => Reason::Manual,
        _ if active && offline => Reason::Disconnected,
        _ if active => Reason::Working,
        _ if !blockers.is_empty() => Reason::Dependencies,
        _ if t.work_type == WorkType::Acceptance => Reason::Human,
        _ if t.claimed_by.is_some() => Reason::Expired,
        _ if available.is_empty() => Reason::Unstaffed,
        _ => Reason::Ready,
    };
    Placement {
        reason,
        blockers,
        available,
    }
}

fn queue_entry(
    data: &TasksFile,
    agents: &AgentsFile,
    t: &Task,
    ts: &str,
    place: Placement<'_>,
) -> Value {
    let alert = progress::alert(data, t, ts, &place);
    let Placement {
        reason,
        blockers,
        available,
    } = place;
    let history = data.work.assignments.get(&t.id);
    let last = history.and_then(|items| items.last());
    let active_attempt = t.workflow.as_ref().and_then(|w| w.attempts.last());
    let note = active_attempt
        .and_then(|a| a.checkpoints.last())
        .cloned()
        .or_else(|| last_note(data.cycle_attempts(t.id)));
    let mut entry = json!({
        "id":t.id, "subject":t.subject, "work_type":t.work_type, "status":t.status,
        "owner":t.owner, "claimed_by":t.claimed_by, "lease_until":t.lease_until,
        "verified":t.workflow.is_some(), "reason":reason, "blockers":blockers, "available":available,
        "attempt":active_attempt.map(|a|a.id).or_else(||last.map(|a|a.number)), "last_note":note
    });
    if let Some(alert) = alert {
        entry["progress_alert"] = alert;
    }
    if let Some(parent) = data.work.parents.get(&t.id) {
        entry["parent"] = json!(parent);
    }
    if let Some(from) = last
        .filter(|a| a.matches_claim(t))
        .and_then(|a| a.delegation.as_ref())
    {
        entry["delegation"] = json!(from);
    }
    if t.claimed_by.is_some() {
        entry["session_binding"] = json!(presence::binding(data, agents, t, ts));
        entry["lease_expired"] = json!(lease_expired(t, ts));
    }
    coordination::describe(&mut entry, data, t, ts);
    if let Some(wait) = project_work::critical::current_wait(data, t, ts) {
        entry["wait_reason"] = json!(wait);
    }
    if t.workflow.is_none() {
        if let Some(a) = last {
            a.show_runner_call(&mut entry);
        }
        if let Some(report) = last.and_then(|a| a.report_recovery.as_ref()) {
            entry["report_recovery"] = report.public_view(false);
        }
        let (count, repeated) = handoffs(data, t.id).fold((0usize, false), |(n, seen), a| {
            (n + 1, seen || a.work_type == t.work_type)
        });
        if count > 0 {
            entry["handoffs"] = json!(count);
            entry["repeated_stage"] = json!(repeated);
        }
    }
    // The prospective owner is not constrained by the old assignment. Dependencies
    // still apply to actual pickup after a return.
    if let Some(recovery) = last.and_then(|a| a.recovery(t, ts)) {
        entry["recovery"] = json!(recovery);
        entry["recovery_candidates"] = json!(
            agents
                .agents
                .iter()
                .filter(|a| active_for(t, a, ts)
                    && independent(data, t, &a.agent_id, Some(&a.session_id)))
                .map(|a| &a.agent_id)
                .collect::<Vec<_>>()
        );
    }
    entry
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueueRequest {
    pub previous_status: Status,
    pub previous_type: WorkType,
    pub previous_owner: Option<String>,
    pub work_type: String,
    pub owner: Option<String>,
    recover: Option<Recovery>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use WorkAction::*;
    mod checkpoint;

    fn setup() -> (tempfile::TempDir, Store) {
        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path());
        store.project_create("p").unwrap();
        store
            .agent_register("p", "a", Some("s"), vec!["analyst".into()], vec![], None)
            .unwrap();
        store
            .task_create_with_work_type(
                "p",
                "Research",
                "",
                None,
                None,
                Some("a".into()),
                None,
                Some("analysis"),
            )
            .unwrap();
        (root, store)
    }

    fn take() -> WorkAction {
        Take {
            id: Some(1),
            any_owner: false,
            balanced: false,
            accept_offers: false,
            lease_ttl: Some(90),
            context_chars: None,
            max_handoffs: None,
        }
    }
    fn finish(attempt: u64) -> WorkAction {
        Finish {
            id: 1,
            attempt,
            result: "evidence".into(),
        }
    }

    fn expire_first(store: &Store, root: &tempfile::TempDir) {
        let dir = root.path().join("p");
        let mut data = store.load_tasks(&dir, "p").unwrap();
        data.tasks[0].lease_until = Some("2001-01-01T00:00:00Z".into());
        project_work::save(&dir, &mut data).unwrap();
    }

    fn recovery_request(attempt: u64, owner: Option<&str>) -> QueueRequest {
        serde_json::from_value(json!({
            "previous_status":"in_progress", "previous_type":"analysis", "previous_owner":"a",
            "work_type":"analysis", "owner":owner,
            "recover":{"agent":"a","attempt":attempt,"lease_until":"2001-01-01T00:00:00Z"}
        }))
        .unwrap()
    }

    #[test]
    fn recovery_preserves_work_and_routes_only_to_an_active_compatible_agent() {
        let (root, s) = setup();
        for (agent, role) in [("b", "analyst"), ("dev", "developer")] {
            s.agent_register(
                "p",
                agent,
                Some("private-session"),
                vec![role.into()],
                vec![],
                None,
            )
            .unwrap();
        }
        s.task_create(
            "p",
            "Plan",
            "Скидка для гостей",
            Some("completed"),
            None,
            None,
            None,
        )
        .unwrap();
        s.task_sources(
            "p",
            1,
            serde_json::from_value(json!({"add":[{"id":2}]})).unwrap(),
            None,
        )
        .unwrap();
        s.agent_work("p", "a", "s", take()).unwrap();
        s.agent_work(
            "p",
            "a",
            "s",
            Checkpoint {
                id: 1,
                attempt: 1,
                note: "Сверены договоры".into(),
                client_checkpoint_id: None,
                details: Default::default(),
            },
        )
        .unwrap();
        s.agent_deregister("p", "a", "s").unwrap();
        let board = || s.board_snapshot("p").unwrap()["activity"]["1"].clone();
        assert!(board()["recovery"].is_null());
        expire_first(&s, &root);
        let entry = s.team_status("p", None).unwrap()["queue"][0].clone();
        assert_eq!(entry["recovery_candidates"], json!(["b"]));
        assert_eq!(board()["recovery"], entry["recovery"]);
        assert_eq!(entry["recovery"]["attempt"], 1);
        assert!(!entry.to_string().contains("private-session"));
        let path = root.path().join("p/tasks.json");
        let before = fs::read(&path).unwrap();
        for invalid in ["a", "dev", "missing"] {
            assert!(
                s.queue_for_team("p", 1, recovery_request(1, Some(invalid)))
                    .is_err()
            );
            assert_eq!(fs::read(&path).unwrap(), before);
        }
        let returned = s
            .queue_for_team("p", 1, recovery_request(1, Some("b")))
            .unwrap()
            .task;
        assert_eq!(returned.owner.as_deref(), Some("b"));
        assert_eq!(returned.status, Status::Pending);
        assert!(
            returned.claimed_by.is_none()
                && returned.claimed_at.is_none()
                && returned.lease_until.is_none()
        );
        assert!(board()["recovery"].is_null());
        assert_eq!(board()["managed"], false);
        assert_eq!(board()["latest"]["state"], "requeued");
        assert!(s.queue_for_team("p", 1, recovery_request(1, None)).is_err());
        let receipt = s
            .agent_work(
                "p",
                "b",
                "private-session",
                Take {
                    id: Some(1),
                    lease_ttl: None,
                    any_owner: false,
                    balanced: false,
                    accept_offers: false,
                    context_chars: Some(2000),
                    max_handoffs: None,
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(receipt.attempt, 2);
        let context = receipt.context.unwrap();
        for detail in [
            "Прервана попытка №1",
            "Сверены договоры",
            "Скидка для гостей",
        ] {
            assert!(
                context.text.contains(detail),
                "missing {detail}: {}",
                context.text
            );
        }
        assert_eq!(context.sources.items[0].link.id, 2);
        s.agent_work(
            "p",
            "b",
            "private-session",
            Checkpoint {
                id: 1,
                attempt: 2,
                note: "Сверка продолжена".into(),
                client_checkpoint_id: None,
                details: Default::default(),
            },
        )
        .unwrap();
        assert!(
            !s.task_context("p", 1, None)
                .unwrap()
                .text
                .contains("Прервана попытка")
        );
        s.agent_work("p", "b", "private-session", finish(2))
            .unwrap();
        assert!(
            !s.task_context("p", 1, None)
                .unwrap()
                .text
                .contains("Прервана попытка")
        );
    }

    #[test]
    fn recovery_cannot_displace_a_newer_attempt_even_after_its_lease_expires() {
        let (root, s) = setup();
        s.task_update(
            "p",
            1,
            Some(&"Длинное название ".repeat(100)),
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let path = root.path().join("p/tasks.json");
        let reject = |req| {
            let before = fs::read(&path).unwrap();
            assert!(s.queue_for_team("p", 1, req).is_err());
            assert_eq!(fs::read(&path).unwrap(), before);
        };
        s.agent_work("p", "a", "s", take()).unwrap();
        reject(recovery_request(1, None));
        expire_first(&s, &root);
        let fresh = s.agent_work("p", "a", "s", take()).unwrap().unwrap();
        assert_eq!(fresh.attempt, 2);
        let short = s.task_context("p", 1, Some(500)).unwrap();
        assert!(short.chars <= 500 && short.text.contains("Прервана попытка №1"));
        assert!(
            s.task_context("p", 1, None)
                .unwrap()
                .text
                .contains("Прервана попытка №1")
        );
        reject(recovery_request(1, None));
        expire_first(&s, &root);
        reject(recovery_request(1, None));
        let mut changed_role = recovery_request(2, None);
        changed_role.work_type = "development".into();
        reject(changed_role);
        s.queue_for_team("p", 1, recovery_request(2, None)).unwrap();
        assert!(s.task_get("p", 1).unwrap().task.owner.is_none());
        assert!(s.agent_work("p", "a", "s", finish(2)).is_err());
        assert_eq!(
            s.agent_work("p", "a", "s", take())
                .unwrap()
                .unwrap()
                .attempt,
            3
        );
    }

    #[test]
    fn public_history_has_notes_without_sessions_and_never_resurfaces_deleted_tasks() {
        let (_root, store) = setup();
        let act = |action| store.agent_work("p", "a", "s", action).unwrap();
        let history = || store.team_status("p", Some(1));
        let activity = || store.board_snapshot("p").unwrap()["activity"]["1"].clone();
        assert!(activity().is_null());
        assert_eq!(history().unwrap()["attempts"], json!([]));
        act(take());
        act(Checkpoint {
            id: 1,
            attempt: 1,
            note: "Согласован тариф".into(),
            client_checkpoint_id: None,
            details: Default::default(),
        });
        assert_eq!(activity()["managed"], true);
        assert_eq!(activity()["latest"]["note_count"], 1);
        act(Release {
            id: 1,
            attempt: 1,
            reason: "Ожидаем данные".into(),
        });
        act(take());
        act(Handoff {
            id: 1,
            attempt: 2,
            to: "development".into(),
            summary: "Реализовать тариф".into(),
        });
        let doc = history().unwrap();
        let list = doc["attempts"].as_array().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["state"], "handoff");
        assert_eq!(list[0]["to"], "development");
        assert_eq!(list[1]["state"], "released");
        assert_eq!(
            list[1]["notes"],
            json!(["Согласован тариф", "Ожидаем данные"])
        );
        let snapshot = activity();
        assert_eq!(snapshot["managed"], false);
        assert_eq!(snapshot["latest"]["attempt"], 2);
        assert!(snapshot["latest"].get("notes").is_none());
        for value in [snapshot, doc] {
            assert!(!value.to_string().contains("session"));
        }
        store
            .task_update("p", 1, None, None, None, Some("deleted"), None, None, None)
            .unwrap();
        assert!(activity().is_null());
        assert!(history().is_err());
    }

    #[test]
    fn pickup_includes_fresh_bounded_context_only_on_request() {
        let (root, s) = setup();
        let act = |action| s.agent_work("p", "a", "s", action);
        let request = |chars| {
            serde_json::from_value::<WorkAction>(json!({
                "operation":"take", "id":1, "context_chars":chars,
            }))
            .unwrap()
        };
        let path = root.path().join("p/tasks.json");
        let pending = fs::read(&path).unwrap();
        for size in [0, 499, 24001] {
            assert!(act(request(size)).is_err());
            assert_eq!(fs::read(&path).unwrap(), pending);
        }
        let pickup = act(request(800)).unwrap().unwrap();
        let value = json!(pickup);
        assert_eq!(
            value["context"],
            json!(s.task_context("p", 1, Some(800)).unwrap())
        );
        assert_eq!(value["attempt"], 1);
        assert!(
            value["context"]["text"]
                .as_str()
                .unwrap()
                .contains("in_progress")
        );
        act(Checkpoint {
            id: 1,
            attempt: 1,
            note: "Сверен договор".into(),
            client_checkpoint_id: None,
            details: Default::default(),
        })
        .unwrap();
        let running = fs::read(&path).unwrap();
        let same = json!(act(request(500)).unwrap().unwrap());
        assert_eq!(same["attempt"], 1);
        assert!(same["context"]["chars"].as_u64().unwrap() <= 500);
        assert!(
            same["context"]["text"]
                .as_str()
                .unwrap()
                .contains("Сверен договор")
        );
        assert!(
            json!(act(take()).unwrap().unwrap())
                .get("context")
                .is_none()
        );
        assert_eq!(fs::read(&path).unwrap(), running);
    }

    #[test]
    fn expiration_and_same_session_reclaim_fence_old_writers() {
        let (root, s) = setup();
        let act = |cmd| s.agent_work("p", "a", "s", cmd);
        assert_eq!(act(take()).unwrap().unwrap().attempt, 1);
        assert_eq!(act(take()).unwrap().unwrap().attempt, 1);
        act(Checkpoint {
            id: 1,
            attempt: 1,
            note: "first step".into(),
            client_checkpoint_id: None,
            details: Default::default(),
        })
        .unwrap();
        let dir = root.path().join("p");
        let mut data = s.load_tasks(&dir, "p").unwrap();
        data.tasks[0].lease_until = Some("2001-01-01T00:00:00Z".into());
        project_work::save(&dir, &mut data).unwrap();
        assert_eq!(
            s.team_status("p", None).unwrap()["queue"][0]["reason"],
            "expired"
        );
        assert_eq!(
            s.team_status("p", Some(1)).unwrap()["attempts"][0]["state"],
            "expired"
        );
        assert!(act(finish(1)).is_err());
        assert_eq!(act(take()).unwrap().unwrap().attempt, 2);
        let before = fs::read(dir.join("tasks.json")).unwrap();
        for stale in [
            finish(1),
            Renew { id: 1, attempt: 1 },
            Release {
                id: 1,
                attempt: 1,
                reason: "late".into(),
            },
        ] {
            assert!(act(stale).is_err());
        }
        assert!(
            act(Handoff {
                id: 1,
                attempt: 2,
                to: "acceptance".into(),
                summary: "done".into()
            })
            .is_err()
        );
        assert!(s.task_heartbeat("p", 1, "a").is_err());
        assert!(s.task_release("p", 1, "a", false).is_err());
        assert!(s.task_review_request("p", 1, "a").is_err());
        assert!(s.task_set_status("p", 1, "completed", None).is_err());
        assert_eq!(fs::read(dir.join("tasks.json")).unwrap(), before);
        act(finish(2)).unwrap();
        assert!(
            s.task_context("p", 1, None)
                .unwrap()
                .text
                .contains("first step")
        );
        assert!(!s.task_get("p", 1).unwrap().task.human_accepted);
    }

    #[test]
    fn role_owner_and_session_checked_even_on_retry() {
        let (_root, s) = setup();
        s.agent_register("p", "b", Some("b1"), vec!["analyst".into()], vec![], None)
            .unwrap();
        assert!(s.agent_work("p", "b", "b1", take()).is_err());
        assert!(s.agent_work("p", "a", "stale", take()).is_err());
        s.agent_work("p", "a", "s", take()).unwrap();
        s.agent_deregister("p", "a", "s").unwrap();
        s.agent_register("p", "a", Some("s2"), vec!["analyst".into()], vec![], None)
            .unwrap();
        assert!(s.agent_work("p", "a", "s", finish(1)).is_err());
        assert!(s.agent_work("p", "a", "s2", finish(1)).is_err());
        assert!(s.agent_work("p", "a", "s2", take()).is_err());
        assert_eq!(
            s.team_status("p", None).unwrap()["queue"][0]["reason"],
            "disconnected"
        );
    }

    #[test]
    fn queue_rejects_stale_drawer_and_unregistered_owner() {
        let (_root, s) = setup();
        let change = |owner| QueueRequest {
            previous_status: Status::Pending,
            previous_type: WorkType::Analysis,
            previous_owner: Some("a".into()),
            work_type: "design".into(),
            owner,
            recover: None,
        };
        assert!(s.queue_for_team("p", 1, change(Some("a".into()))).is_err());
        assert!(
            s.queue_for_team("p", 1, change(Some("other".into())))
                .is_err()
        );
        s.queue_for_team("p", 1, change(None)).unwrap();
        assert!(s.queue_for_team("p", 1, change(None)).is_err());
        assert_eq!(
            s.team_status("p", None).unwrap()["queue"][0]["reason"],
            "unstaffed"
        );
        assert!(s.agent_work("p", "a", "s", take()).is_err());
    }

    #[test]
    fn recurring_follow_up_is_fresh_and_not_picked_in_same_run() {
        let (_root, s) = setup();
        s.task_set_repeat("p", 1, Some(Repeat::parse_interval("7d").unwrap()))
            .unwrap();
        s.agent_work("p", "a", "s", take()).unwrap();
        s.agent_work("p", "a", "s", finish(1)).unwrap();
        let next = Take {
            id: None,
            any_owner: false,
            balanced: false,
            accept_offers: false,
            lease_ttl: None,
            context_chars: None,
            max_handoffs: None,
        };
        assert!(
            s.work_excluding(
                "p",
                "a",
                "s",
                next.clone(),
                &HashSet::from([1]),
                Capture::Current
            )
            .unwrap()
            .is_none()
        );
        let fresh = s.agent_work("p", "a", "s", next).unwrap().unwrap();
        assert_eq!((fresh.id, fresh.attempt), (2, 1));
        assert_eq!(s.task_get("p", 2).unwrap().task.recurring_from, Some(1));
        assert_eq!(s.journal_read("p", None).unwrap().len(), 1);
    }

    #[test]
    fn manually_started_task_does_not_hide_runnable_work() {
        let (_root, s) = setup();
        s.task_set_status("p", 1, "in_progress", None).unwrap();
        s.task_create("p", "ready", "", None, None, None, None)
            .unwrap();
        assert_eq!(
            s.task_next("p", "a", None, true).unwrap().unwrap().task.id,
            2
        );
        assert_eq!(
            s.team_status("p", None).unwrap()["queue"][0]["reason"],
            "manual"
        );
    }

    // #108: agent deliveries carry the same text caps as operator writes.
    #[test]
    fn agent_delivery_text_is_bounded() {
        let (root, s) = setup();
        let path = root.path().join("p/tasks.json");
        s.agent_work("p", "a", "s", take()).unwrap();
        let big_result = "x".repeat(MAX_TASK_TEXT_BYTES + 1);
        let big_note = "x".repeat(MAX_COMMENT_BYTES + 1);
        let before = fs::read(&path).unwrap();
        let err = s
            .agent_work(
                "p",
                "a",
                "s",
                Finish {
                    id: 1,
                    attempt: 1,
                    result: big_result.clone(),
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("result"), "{err}");
        let err = s
            .agent_work(
                "p",
                "a",
                "s",
                Handoff {
                    id: 1,
                    attempt: 1,
                    to: "development".into(),
                    summary: big_note.clone(),
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("handoff note"), "{err}");
        let err = s
            .agent_work(
                "p",
                "a",
                "s",
                Checkpoint {
                    id: 1,
                    attempt: 1,
                    note: big_note,
                    client_checkpoint_id: None,
                    details: Default::default(),
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("checkpoint note"), "{err}");
        assert_eq!(before, fs::read(&path).unwrap());
        // Submit on a development attempt: the cap fires before checkout proof.
        s.agent_register("p", "dev", Some("ds"), vec!["developer".into()], vec![], None)
            .unwrap();
        s.task_create_with_work_type(
            "p",
            "Dev",
            "",
            Some("pending"),
            None,
            None,
            None,
            Some("development"),
        )
        .unwrap();
        s.agent_work(
            "p",
            "dev",
            "ds",
            Take {
                id: Some(2),
                any_owner: false,
                balanced: false,
                accept_offers: false,
                lease_ttl: Some(90),
                context_chars: None,
                max_handoffs: None,
            },
        )
        .unwrap();
        let before_submit = fs::read(&path).unwrap();
        let err = s
            .agent_work(
                "p",
                "dev",
                "ds",
                Submit {
                    id: 2,
                    attempt: 1,
                    summary: big_result,
                    expected: "check".into(),
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("result"), "{err}");
        assert_eq!(before_submit, fs::read(&path).unwrap());
        // A result exactly at the limit is still accepted.
        s.agent_work(
            "p",
            "a",
            "s",
            Finish {
                id: 1,
                attempt: 1,
                result: "x".repeat(MAX_TASK_TEXT_BYTES),
            },
        )
        .unwrap();
        assert_eq!(s.task_get("p", 1).unwrap().task.status, Status::Completed);
    }

    // #114: Submit.expected persists in the workflow; comment-sized cap as #98.
    #[test]
    fn submit_expected_is_bounded() {
        let (root, s) = setup();
        let path = root.path().join("p/tasks.json");
        s.agent_register("p", "dev", Some("ds"), vec!["developer".into()], vec![], None)
            .unwrap();
        s.task_create_with_work_type(
            "p",
            "Dev",
            "",
            Some("pending"),
            None,
            None,
            None,
            Some("development"),
        )
        .unwrap();
        s.agent_work(
            "p",
            "dev",
            "ds",
            Take {
                id: Some(2),
                any_owner: false,
                balanced: false,
                accept_offers: false,
                lease_ttl: Some(90),
                context_chars: None,
                max_handoffs: None,
            },
        )
        .unwrap();
        let before = fs::read(&path).unwrap();
        let err = s
            .agent_work(
                "p",
                "dev",
                "ds",
                Submit {
                    id: 2,
                    attempt: 1,
                    summary: "done".into(),
                    expected: "x".repeat(MAX_COMMENT_BYTES + 1),
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("expected"), "{err}");
        assert_eq!(before, fs::read(&path).unwrap());
        // Expected exactly at the limit is accepted with a clean linked checkout.
        let repo = root.path().join("repo");
        fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            let result = std::process::Command::new("git")
                .current_dir(&repo)
                .args(["-c", "user.name=test", "-c", "user.email=test@example.invalid"])
                .args(args)
                .output()
                .unwrap();
            assert!(result.status.success(), "test git command {args:?}");
            String::from_utf8(result.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q"]);
        fs::write(repo.join("file.txt"), "fixture").unwrap();
        git(&["add", "file.txt"]);
        let tree = git(&["write-tree"]);
        let rev = git(&["commit-tree", &tree, "-m", "fixture"]);
        git(&["update-ref", "HEAD", &rev]);
        s.bind_workspace("p", &repo, vec![]).unwrap();
        s.agent_work(
            "p",
            "dev",
            "ds",
            Submit {
                id: 2,
                attempt: 1,
                summary: "done".into(),
                expected: "x".repeat(MAX_COMMENT_BYTES),
            },
        )
        .unwrap();
        let submitted = s.task_get("p", 2).unwrap();
        assert_eq!(submitted.task.status, Status::Pending);
        assert_eq!(submitted.task.work_type, WorkType::Testing);
        assert_eq!(
            submitted.task.workflow.unwrap().expected.len(),
            MAX_COMMENT_BYTES
        );
    }

    // #112: release reasons live in attempt history; comment-sized cap.
    #[test]
    fn release_reason_is_bounded() {
        let (root, s) = setup();
        let path = root.path().join("p/tasks.json");
        s.agent_work("p", "a", "s", take()).unwrap();
        let before = fs::read(&path).unwrap();
        let err = s
            .agent_work(
                "p",
                "a",
                "s",
                Release {
                    id: 1,
                    attempt: 1,
                    reason: "x".repeat(MAX_COMMENT_BYTES + 1),
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("release reason"), "{err}");
        assert_eq!(before, fs::read(&path).unwrap());
        // A reason exactly at the limit is still accepted and recorded.
        s.agent_work(
            "p",
            "a",
            "s",
            Release {
                id: 1,
                attempt: 1,
                reason: "x".repeat(MAX_COMMENT_BYTES),
            },
        )
        .unwrap();
        let released = s.task_get("p", 1).unwrap();
        assert_eq!(released.task.status, Status::Pending);
        assert_eq!(released.task.claimed_by, None);
        let data: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let notes = data["work"]["assignments"]["1"][0]["notes"]
            .as_array()
            .unwrap();
        assert_eq!(notes[0].as_str().unwrap().len(), MAX_COMMENT_BYTES);
    }
}
