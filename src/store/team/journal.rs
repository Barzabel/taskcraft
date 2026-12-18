//! Recovery of the parent runner itself. The ordinary assignment owns the
//! unresolved call. A local file is only a delivery channel and liveness proof.
use super::*;
use reports::{ReportRecovery, ReportSource, RunReport};

mod files;
pub(crate) use files::{Evidence, Journal};

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PendingCall {
    pub(super) event_id: String,
    pub(super) model: String,
    pub(crate) nonce: String,
}

impl PendingCall {
    fn key(&self, id: u64, worker: &Worker) -> String {
        // No path or filename from project data is ever used for local I/O.
        crate::sha256::hex(
            &serde_json::to_vec(&(
                "taskcraft-call-v1",
                id,
                worker.attempt,
                &worker.agent,
                &worker.session,
                self,
            ))
            .expect("serializable call"),
        )
    }

    pub(super) fn matches(&self, event: &Usage, nonce: Option<&str>) -> bool {
        nonce == Some(&self.nonce)
            && self.event_id == event.event_id
            && event.model.as_deref().unwrap_or_default() == self.model
    }
}

#[derive(clap::Args, Default)]
pub(crate) struct Recovery {
    /// Limit the scan to one card.
    #[arg(long)]
    pub(crate) id: Option<u64>,
    /// After lease expiry, let a different local manager block a lost call
    /// even when the local answer is missing. Does not release its budget.
    #[arg(long, requires_all = ["id", "attempt", "event_id"])]
    pub(crate) abandon_by: Option<String>,
    #[arg(long, requires = "abandon_by")]
    pub(crate) attempt: Option<u64>,
    #[arg(long, requires = "abandon_by")]
    pub(crate) event_id: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct RecoveryRow {
    pub(crate) id: u64,
    pub(crate) attempt: u64,
    pub(crate) event_id: String,
    pub(crate) state: &'static str,
}

impl Store {
    /// A runner can only quarantine an exact, still-open ordinary assignment.
    /// This is a store transition, never a late write by the expired worker.
    pub(crate) fn recover_runs(
        &self,
        project: &str,
        request: Recovery,
    ) -> Result<Vec<RecoveryRow>> {
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let ts = now();
        let manager = request
            .abandon_by
            .as_deref()
            .map(|name| {
                validate_agent(name)?;
                self.review_manager(project, name, &self.load_agents(&dir, project)?, &ts)
                    .cloned()
            })
            .transpose()?;
        let manager = manager.as_ref();
        let mut result = Vec::new();
        let mut cleanup = Vec::new();
        let mut inflight = None;
        let mut changed = false;
        for task in &mut data.tasks {
            let id = task.id;
            if request.id.is_some_and(|n| id != n) {
                continue;
            }
            let Some(a) = data
                .work
                .assignments
                .get_mut(&id)
                .and_then(|items| items.last_mut())
            else {
                continue;
            };
            let Some(call) = &a.runner_call else { continue };
            let valid_id = reports::runner_id(&call.event_id);
            let mut row = RecoveryRow {
                id,
                attempt: a.number,
                event_id: if valid_id {
                    call.event_id.clone()
                } else {
                    String::new()
                },
                state: "unavailable",
            };
            if !a.matches_claim(task)
                || task.human_accepted
                || a.report_recovery.is_some()
                || uuid::Uuid::parse_str(&call.nonce).is_err()
                || !valid_id
            {
                if manager.is_some() {
                    return Err(conflict("inconsistent pending runner call"));
                }
                // Leave inconsistent project data untouched without preventing
                // recovery or ordinary work on independent cards.
                row.state = "inconsistent";
                result.push(row);
                continue;
            }
            if let Some(reg) = manager
                && (request.id != Some(id)
                    || request.attempt != Some(a.number)
                    || request.event_id.as_ref() != Some(&call.event_id)
                    || a.agent == reg.agent_id
                    || a.session == reg.session_id
                    || !lease_expired(task, &ts))
            {
                return Err(conflict(
                    "abandon requires an expired claim, exact call and independent manager",
                ));
            }
            let worker = Worker {
                agent: a.agent.clone(),
                session: a.session.clone(),
                attempt: a.number,
            };
            let key = call.key(id, &worker);
            let root =
                inflight.get_or_insert_with(|| self.local_dir(project).map(|d| d.join("inflight")));
            let Ok(root) = root else {
                if manager.is_some() {
                    return Err(conflict("cannot verify local runner lock"));
                }
                result.push(row);
                continue;
            };
            let slot = root.join(&key);
            let (started, draft) = match files::inspect(&slot, &key) {
                Ok(files::Probe::Busy) => {
                    if manager.is_some() {
                        return Err(conflict("the runner still holds this call"));
                    }
                    row.state = "live";
                    result.push(row);
                    continue;
                }
                Ok(files::Probe::Closed { started, draft }) => {
                    if draft.is_none() && manager.is_none() {
                        // The child may outlive the parent. Preserve its file
                        // so a subsequent scan can pick up a late delivery.
                        row.state = "incomplete";
                        result.push(row);
                        continue;
                    }
                    cleanup.push(slot);
                    (started, draft)
                }
                Ok(files::Probe::Damaged) if manager.is_some() => (false, None),
                Err(e) if manager.is_some() && e.kind() == std::io::ErrorKind::NotFound => {
                    (false, None)
                }
                Err(_) if manager.is_some() => {
                    return Err(conflict("cannot verify local runner lock"));
                }
                Ok(files::Probe::Damaged) | Err(_) => {
                    result.push(row);
                    continue;
                }
            };

            // A crash may occur after a successful Usage but before Finish.
            // Keep that exact record, including actual cost and token counts.
            if started && !a.usage.iter().any(|u| u.event_id == call.event_id) {
                let event = Usage {
                    event_id: call.event_id.clone(),
                    model: valid_model(&call.model).then(|| call.model.clone()),
                    failed: true,
                    duration_ms: None,
                    cost_microusd: None,
                    input_tokens: None,
                    output_tokens: None,
                    provider_requests: None,
                    classifier_requests: None,
                    usage_before_reconcile: None,
                };
                budget::settle(&mut data.work.budget, id, false, &worker, &a.usage, &event)?;
                stats::record(&mut a.usage, event)?;
            }
            if let Some((source, report)) = draft {
                a.report_recovery =
                    Some(ReportRecovery::new(call.event_id.clone(), source, report));
                row.state = "pending";
            } else {
                let reg = manager.ok_or_else(pending_call_error)?;
                a.notes.push(format!(
                    "Вызов {} остановлен без готового отчёта. Менеджер {}. Перед повтором проверьте расходы.",
                    call.event_id, reg.agent_id
                ));
                row.state = "abandoned";
            }
            reports::block(task, a, &ts);
            changed = true;
            result.push(row);
        }
        if manager.is_some() && !changed {
            return Err(conflict("no such pending runner call"));
        }
        if changed {
            project_work::save(&dir, &mut data)?;
            for slot in cleanup {
                files::remove_slot(&slot);
            }
        }
        Ok(result)
    }
}
