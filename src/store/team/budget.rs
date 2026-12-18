//! Admission and settlement share the tasks.json transaction. A reservation
//! survives an expired lease, a deleted task and a crashed model process.
use super::*;

pub(crate) struct ProviderReceipt {
    pub cost_microusd: u64,
    pub tokens: Option<(u64, u64)>,
    /// Total requests and the optional subset used for permission checks.
    pub requests: Option<(u64, Option<u64>)>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Budget {
    limit_microusd: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    holds: Vec<Hold>,
    // Releasing a never-started request must not let a delayed retry start it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    cancelled: Vec<Call>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Call {
    id: u64,
    attempt: u64,
    verified: bool,
    event_id: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Hold {
    #[serde(flatten)]
    call: Call,
    // A guarded call without a ceiling reserves no money. Keep its identity
    // until the launch is accounted for, even if local files go missing.
    // Ordinary and budgeted reservations always have a positive ceiling.
    max_microusd: u64,
}

impl Budget {
    pub(crate) fn is_empty(&self) -> bool {
        self.limit_microusd.is_none() && self.holds.is_empty() && self.cancelled.is_empty()
    }

    pub(super) fn reservations(&self) -> impl Iterator<Item = (u64, bool, u64, &str)> {
        self.holds.iter().map(|h| {
            (
                h.call.id,
                h.call.verified,
                h.call.attempt,
                h.call.event_id.as_str(),
            )
        })
    }

    fn pending(&self, call: &Call) -> bool {
        self.holds.iter().any(|h| h.call == *call)
    }

    fn remove(&mut self, call: &Call) {
        self.holds.retain(|h| h.call != *call);
    }

    // Explicit reservations also work without a limit. A concurrent direct
    // Usage must leave room for each of their future receipts.
    fn require_slot(&self, call: &Call, records: &[Usage]) -> Result<()> {
        let outstanding = self
            .holds
            .iter()
            .filter(|h| {
                h.call.id == call.id
                    && h.call.verified == call.verified
                    && h.call.attempt == call.attempt
                    && !records.iter().any(|r| r.event_id == h.call.event_id)
            })
            .count();
        if records.len() + outstanding >= stats::MAX_EVENTS {
            return Err(conflict("usage exceeds per-attempt limits"));
        }
        Ok(())
    }
}

// Only Usage is money already spent. Never count the synthetic submission
// that connects an ordinary attempt to an independent verified review.
#[derive(Default)]
struct Totals {
    known: u64,
    priced: usize,
    reserved: u64,
    unknown: usize,
    pending: usize,
    unresolved: Vec<Value>,
}

impl Totals {
    fn read(data: &TasksFile, details: bool) -> Self {
        let mut totals = Self::default();
        let mut pending = BTreeMap::new();
        for hold in &data.work.budget.holds {
            totals.reserved = totals.reserved.saturating_add(hold.max_microusd);
            pending.insert(
                &hold.call,
                (hold.max_microusd > 0).then_some(hold.max_microusd),
            );
        }
        let mut count = |id, attempt, verified, records: &[Usage]| {
            for event in records {
                if let Some(cost) = event.cost_microusd {
                    totals.priced += 1;
                    totals.known = totals.known.saturating_add(cost);
                } else {
                    totals.unknown += 1;
                    if !details && pending.is_empty() {
                        continue;
                    }
                    let call = Call {
                        id,
                        attempt,
                        verified,
                        event_id: event.event_id.clone(),
                    };
                    let max = pending.remove(&call).flatten();
                    if details {
                        totals.unresolved.push(json!({
                            "id": id, "attempt": attempt, "verified": verified, "event_id": event.event_id,
                            "state": "unpriced", "max_microusd": max
                        }));
                    }
                }
            }
        };
        for (&id, history) in &data.work.assignments {
            for a in history {
                count(id, a.number, false, &a.usage);
            }
        }
        for task in &data.tasks {
            if let Some(flow) = &task.workflow {
                for a in flow.attempts.iter().filter(|a| !a.from_team) {
                    count(task.id, a.id, true, &a.usage);
                }
            }
        }
        totals.pending = pending.len();
        if details {
            for (call, max) in pending {
                totals.unresolved.push(json!({
                    "id": call.id, "attempt": call.attempt, "verified": call.verified,
                    "event_id": call.event_id, "state": "pending", "max_microusd": max
                }));
            }
        }
        totals
    }

    fn remaining(&self, limit: u64) -> Option<u64> {
        (self.unknown == 0).then(|| {
            limit
                .saturating_sub(self.known)
                .saturating_sub(self.reserved)
        })
    }
}

fn report(data: &TasksFile, details: bool) -> Value {
    let limit = data.work.budget.limit_microusd;
    let totals = Totals::read(data, details);
    let remaining = limit.and_then(|n| totals.remaining(n));
    let mut view = json!({
        "limit_microusd": limit,
        "known_microusd": totals.known,
        "priced_calls": totals.priced,
        "reserved_microusd": totals.reserved,
        "remaining_microusd": remaining,
        "overrun_microusd": limit.map(|n| totals.known.saturating_sub(n)),
        "unknown_calls": totals.unknown,
        "pending_calls": totals.pending,
        "blocked": limit.is_some() && remaining.unwrap_or_default() == 0,
    });
    if details {
        view["unresolved"] = Value::Array(totals.unresolved);
    }
    view
}

pub(super) fn summary(data: &TasksFile) -> Value {
    report(data, false)
}

// Called only after checking the current claim. A conflicting duplicate is
// rejected by stats::record and the caller discards this transaction on error.
pub(super) fn settle(
    budget: &mut Budget,
    id: u64,
    verified: bool,
    worker: &Worker,
    records: &[Usage],
    event: &Usage,
) -> Result<()> {
    if budget.is_empty() || records.iter().any(|r| r.event_id == event.event_id) {
        return Ok(());
    }
    let call = Call {
        id,
        attempt: worker.attempt,
        verified,
        event_id: event.event_id.clone(),
    };
    if budget.cancelled.contains(&call) {
        return Err(conflict("this call was cancelled before launch"));
    }
    if !budget.pending(&call) {
        if budget.limit_microusd.is_some() {
            return Err(conflict(
                "project budget requires a reservation before usage",
            ));
        }
        return budget.require_slot(&call, records);
    }
    if event.cost_microusd.is_some()
        || budget
            .holds
            .iter()
            .any(|h| h.call == call && h.max_microusd == 0)
    {
        budget.remove(&call);
    }
    Ok(())
}

impl Store {
    pub fn team_budget(&self, project: &str) -> Result<Value> {
        let data = self.load_tasks(&self.project_dir(project)?, project)?;
        Ok(report(&data, true))
    }

    pub fn set_team_budget(&self, project: &str, limit_microusd: Option<u64>) -> Result<Value> {
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let budget = &mut data.work.budget;
        if budget.limit_microusd != limit_microusd {
            if limit_microusd.is_some() && budget.holds.iter().any(|h| h.max_microusd == 0) {
                return Err(conflict(
                    "reconcile calls without a ceiling before enabling a budget",
                ));
            }
            // Without a limit a running process may have no hold. Enabling
            // mid-call would make its ordinary usage impossible to commit.
            if budget.limit_microusd.is_none()
                && data
                    .tasks
                    .iter()
                    .any(|t| t.status == Status::InProgress && t.claimed_by.is_some())
            {
                return Err(conflict(
                    "enable the project budget after active claims are released",
                ));
            }
            if limit_microusd.is_none() && !budget.holds.is_empty() {
                return Err(conflict(
                    "reconcile outstanding reservations before disabling the budget",
                ));
            }
            budget.limit_microusd = limit_microusd;
            project_work::save(&dir, &mut data)?;
        }
        Ok(report(&data, true))
    }

    /// Human-only correction after consulting the provider. None is a positive
    /// assertion that no process started. Never infer it from a timeout.
    pub fn reconcile_budget(
        &self,
        project: &str,
        id: u64,
        attempt: u64,
        verified: bool,
        event_id: &str,
        receipt: Option<ProviderReceipt>,
    ) -> Result<Value> {
        stats::validate_event_id(event_id)?;
        if receipt.as_ref().is_some_and(|r| {
            r.cost_microusd > stats::MAX_USAGE
                || r.tokens.is_some_and(|(input, output)| {
                    input > stats::MAX_USAGE || output > stats::MAX_USAGE
                })
        }) {
            return Err(conflict("usage exceeds per-attempt limits"));
        }
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let call = Call {
            id,
            attempt,
            verified,
            event_id: event_id.into(),
        };
        if !verified
            && data
                .work
                .assignments
                .get(&id)
                .and_then(|h| h.last())
                .is_some_and(|a| a.number == attempt && a.runner_call.is_some())
        {
            return Err(pending_call_error());
        }
        let budget = &mut data.work.budget;
        let records = if verified {
            data.tasks
                .iter_mut()
                .find(|t| t.id == id)
                .and_then(|t| t.workflow.as_mut())
                .and_then(|flow| {
                    flow.attempts
                        .iter_mut()
                        .find(|a| a.id == attempt && !a.from_team)
                })
                .map(|a| &mut a.usage)
        } else {
            data.work
                .assignments
                .get_mut(&id)
                .and_then(|h| h.iter_mut().find(|a| a.number == attempt))
                .map(|a| &mut a.usage)
        }
        .ok_or_else(|| conflict("budget attempt not found"))?;
        let usage = records.iter_mut().find(|r| r.event_id == event_id);
        match (usage, receipt) {
            (Some(r), Some(receipt)) => {
                if !r.reconcile(receipt, false)? {
                    return Ok(report(&data, true));
                }
            }
            (Some(_), None) => return Err(conflict("cannot cancel recorded usage")),
            (None, None) if budget.cancelled.contains(&call) => return Ok(report(&data, true)),
            (None, _) if !budget.pending(&call) => return Err(conflict("no matching reservation")),
            (None, None) => budget.cancelled.push(call.clone()),
            (None, Some(receipt)) => {
                let mut usage = Usage {
                    event_id: event_id.into(),
                    model: None,
                    cost_microusd: None,
                    failed: true,
                    input_tokens: None,
                    output_tokens: None,
                    duration_ms: None,
                    provider_requests: None,
                    classifier_requests: None,
                    usage_before_reconcile: None,
                };
                usage.reconcile(receipt, true)?;
                stats::record(records, usage)?;
            }
        }
        budget.remove(&call);
        project_work::save(&dir, &mut data)?;
        Ok(report(&data, true))
    }

    pub(crate) fn reserve(
        &self,
        project: &str,
        worker: Worker,
        id: u64,
        event_id: String,
        max_microusd: Option<u64>,
    ) -> Result<Option<Receipt>> {
        self.reserve_call(project, worker, id, event_id, max_microusd, None)
    }

    pub(crate) fn reserve_call(
        &self,
        project: &str,
        worker: Worker,
        id: u64,
        event_id: String,
        max_microusd: Option<u64>,
        pending: Option<journal::PendingCall>,
    ) -> Result<Option<Receipt>> {
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let task = data
            .tasks
            .iter()
            .find(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.into()))?;
        let verified = task.workflow.is_some();
        if has_runner_call(&data, id) {
            return Err(pending_call_error());
        }
        if let Some(pending) = &pending
            && (verified || pending.event_id != event_id || !reports::runner_id(&event_id))
        {
            return Err(conflict("invalid runner admission"));
        }
        let records = if let Some(flow) = &task.workflow {
            self.validate_workflow_worker(&dir, project, task, &worker, &now())?;
            &flow.attempts.last().expect("validated attempt").usage
        } else {
            self.check_source_writer(&dir, &data, task, Some(&worker))?;
            &data.work.assignments[&id]
                .last()
                .expect("validated attempt")
                .usage
        };
        // Admission also gates runner launches without a ceiling. Settlement
        // for a call already in flight must remain available after a reopen.
        if !blockers_done(&data.tasks, task) {
            return Err(conflict("task dependencies have reopened"));
        }
        stats::validate_event_id(&event_id)?;
        let response = Some(receipt(task, worker.attempt));
        let budget = &data.work.budget;
        let call = Call {
            id,
            attempt: worker.attempt,
            verified,
            event_id,
        };
        if records.iter().any(|r| r.event_id == call.event_id)
            || budget.pending(&call)
            || budget.cancelled.contains(&call)
        {
            return Err(conflict("event id already used, reserved or cancelled"));
        }
        budget.require_slot(&call, records)?;
        if budget.limit_microusd.is_some() || max_microusd.is_some() {
            let max_microusd = max_microusd
                .filter(|n| (1..=stats::MAX_USAGE).contains(n))
                .ok_or_else(|| conflict("budget requires a positive, bounded max_microusd"))?;
            if let Some(limit) = budget.limit_microusd {
                let remaining = Totals::read(&data, false).remaining(limit).ok_or_else(|| {
                    conflict("project budget blocked by unpriced usage, reconcile first")
                })?;
                if max_microusd > remaining {
                    return Err(conflict("insufficient remaining project budget"));
                }
            }
            data.work.budget.holds.push(Hold { call, max_microusd });
        } else if pending.is_some() {
            data.work.budget.holds.push(Hold {
                call,
                max_microusd: 0,
            });
        } else {
            return Ok(response);
        }
        if let Some(pending) = pending {
            data.work
                .assignments
                .get_mut(&id)
                .and_then(|h| h.last_mut())
                .expect("validated ordinary attempt")
                .runner_call = Some(pending);
        }
        project_work::save(&dir, &mut data)?;
        Ok(response)
    }

    /// A refusal by spawn is the only automatic proof of non-launch. Clear
    /// both records in one write, including on projects without a budget.
    pub(crate) fn cancel_spawn(
        &self,
        project: &str,
        id: u64,
        worker: &Worker,
        nonce: &str,
    ) -> Result<()> {
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let task = data
            .tasks
            .iter()
            .find(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.into()))?;
        self.check_source_writer(&dir, &data, task, Some(worker))?;
        let a = data
            .work
            .assignments
            .get_mut(&id)
            .and_then(|h| h.last_mut())
            .ok_or_else(pending_call_error)?;
        let pending = a
            .runner_call
            .take()
            .filter(|c| c.nonce == nonce)
            .ok_or_else(pending_call_error)?;
        if a.usage.iter().any(|u| u.event_id == pending.event_id) {
            return Err(conflict("cannot cancel recorded usage"));
        }
        let call = Call {
            id,
            verified: false,
            attempt: worker.attempt,
            event_id: pending.event_id,
        };
        if data.work.budget.pending(&call) {
            data.work.budget.remove(&call);
            data.work.budget.cancelled.push(call);
        }
        project_work::save(&dir, &mut data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(limit: Option<u64>) -> (tempfile::TempDir, Store) {
        let root = tempfile::tempdir().unwrap();
        let s = Store::new(root.path());
        s.project_create("p").unwrap();
        s.agent_register(
            "p",
            "dev",
            Some("private"),
            vec!["developer".into()],
            vec![],
            None,
        )
        .unwrap();
        for subject in ["one", "two"] {
            s.task_create("p", subject, "", Some("pending"), None, None, None)
                .unwrap();
        }
        if limit.is_some() {
            s.set_team_budget("p", limit).unwrap();
        }
        take(&s, 1);
        (root, s)
    }

    fn take(s: &Store, id: u64) {
        let action = serde_json::from_value(json!({"operation":"take","id":id})).unwrap();
        s.agent_work("p", "dev", "private", action)
            .unwrap()
            .unwrap();
    }

    fn worker(attempt: u64) -> Worker {
        Worker {
            agent: "dev".into(),
            session: "private".into(),
            attempt,
        }
    }

    fn event(id: &str, cost: Option<u64>) -> Usage {
        Usage {
            event_id: id.into(),
            model: None,
            cost_microusd: cost,
            duration_ms: Some(45),
            failed: false,
            input_tokens: Some(32),
            output_tokens: None,
            provider_requests: None,
            classifier_requests: None,
            usage_before_reconcile: None,
        }
    }

    fn priced(cost_microusd: u64) -> Option<ProviderReceipt> {
        Some(ProviderReceipt {
            requests: None,
            cost_microusd,
            tokens: None,
        })
    }

    fn pair(cost_microusd: u64, input: u64, output: u64) -> Option<ProviderReceipt> {
        Some(ProviderReceipt {
            requests: None,
            cost_microusd,
            tokens: Some((input, output)),
        })
    }

    #[test]
    fn reopened_dependencies_gate_new_calls_but_allow_settlement() {
        for (verified, limit) in [(false, Some(100)), (true, Some(100)), (false, None)] {
            let (root, s) = setup(limit);
            let dependency = |status| {
                s.task_update("p", 2, None, None, None, Some(status), None, None, None)
                    .unwrap();
            };
            dependency("completed");
            let id = s
                .task_create(
                    "p",
                    "dependent",
                    "",
                    Some("pending"),
                    None,
                    None,
                    Some(vec![2]),
                )
                .unwrap()
                .task
                .id;
            if verified {
                s.task_workflow(
                    "p",
                    id,
                    WorkflowAction::Start {
                        expected: "ok".into(),
                    },
                )
                .unwrap();
                s.task_claim_with_session("p", id, "dev", false, None, Some("private"))
                    .unwrap();
            } else {
                take(&s, id);
            }
            s.reserve("p", worker(1), id, "prior".into(), Some(20))
                .unwrap();
            dependency("pending");
            let next = |worker| s.reserve("p", worker, id, "next".into(), limit.map(|_| 10));
            let bytes = || fs::read(root.path().join("p/tasks.json")).unwrap();
            let before = bytes();
            let reason = "task dependencies have reopened";
            assert!(next(worker(1)).unwrap_err().to_string().contains(reason));
            let stale = Worker {
                session: "wrong".into(),
                ..worker(1)
            };
            assert!(!next(stale).unwrap_err().to_string().contains(reason));
            assert_eq!(before, bytes());

            s.usage("p", worker(1), id, event("prior", None)).unwrap();
            let budget = s
                .reconcile_budget("p", id, 1, verified, "prior", pair(7, 32, 8))
                .unwrap();
            assert_eq!(budget["known_microusd"], 7);
            assert_eq!(budget["reserved_microusd"], 0);
            dependency("completed");
            next(worker(1)).unwrap();
            assert_eq!(
                s.team_budget("p").unwrap()["reserved_microusd"],
                if limit.is_some() { 10 } else { 0 }
            );
        }
    }

    #[test]
    fn failed_call_can_be_corrected_once_and_replayed_without_double_counting() {
        let (root, s) = setup(Some(100));
        let original = Usage {
            failed: true,
            input_tokens: Some(8405),
            output_tokens: Some(121),
            ..event("x", Some(40))
        };
        s.reserve("p", worker(1), 1, "x".into(), Some(50)).unwrap();
        s.usage("p", worker(1), 1, original.clone()).unwrap();
        let settle = |cost, i, o| s.reconcile_budget("p", 1, 1, false, "x", pair(cost, i, o));
        let bytes = || fs::read(root.path().join("p/tasks.json")).unwrap();
        let before = bytes();
        for (cost, i, o) in [
            (39, 24897, 11121),
            (40, 8404, 11121),
            (40, 24897, 120),
            (40, stats::MAX_USAGE + 1, 121),
            (40, 8405, stats::MAX_USAGE + 1),
        ] {
            assert!(settle(cost, i, o).is_err());
        }
        assert_eq!(before, bytes());
        let v = settle(40, 24897, 11121).unwrap();
        assert_eq!(v["known_microusd"], 40);
        let after = bytes();
        let data = s.load_tasks(&root.path().join("p"), "p").unwrap();
        let usage = &data.work.assignments[&1][0].usage;
        assert_eq!(usage.len(), 1);
        assert_eq!(
            json!(usage[0])["usage_before_reconcile"],
            json!({"input_tokens":8405,"output_tokens":121,"cost_microusd":40,"pending":false})
        );
        let stats = &s.team_stats("p").unwrap()["totals"];
        assert_eq!(stats["calls"], 1);
        assert_eq!(stats["failed_calls"], 1);
        assert_eq!(stats["fully_reported"]["input_tokens"], 24897);
        assert_eq!(stats["fully_reported"]["output_tokens"], 11121);
        assert_eq!(settle(40, 24897, 11121).unwrap(), v);
        assert!(settle(40, 24898, 11121).is_err());
        assert!(settle(41, 24897, 11121).is_err());
        assert!(s.reconcile_budget("p", 1, 1, false, "x", None).is_err());
        s.usage("p", worker(1), 1, original.clone()).unwrap();
        assert!(
            s.usage(
                "p",
                worker(1),
                1,
                Usage {
                    output_tokens: Some(11121),
                    ..original
                }
            )
            .is_err()
        );
        assert_eq!(after, bytes());
    }

    #[test]
    fn pending_price_keeps_its_origin_when_token_totals_arrive_later() {
        let (root, s) = setup(Some(100));
        s.reserve("p", worker(1), 1, "lost".into(), Some(50))
            .unwrap();
        let path = root.path().join("p/tasks.json");
        let load = || {
            let data = s.load_tasks(&root.path().join("p"), "p").unwrap();
            let [call] = data.work.assignments[&1][0].usage.as_slice() else {
                panic!("expected one charge");
            };
            call.clone()
        };
        let settle = |receipt| s.reconcile_budget("p", 1, 1, false, "lost", receipt);
        let budget = settle(priced(7)).unwrap();
        assert_eq!(budget["known_microusd"], 7);
        assert_eq!(budget["reserved_microusd"], 0);
        let before = fs::read(&path).unwrap();
        let charge = load();
        assert!(charge.failed && charge.recovered_reservation());
        assert_eq!((charge.input_tokens, charge.output_tokens), (None, None));
        assert_eq!(settle(priced(7)).unwrap(), budget);
        assert!(settle(pair(8, 0, 3)).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);

        assert_eq!(settle(pair(7, 0, 3)).unwrap(), budget);
        let confirmed = load();
        assert_eq!(
            confirmed.usage_before_reconcile,
            charge.usage_before_reconcile
        );
        assert_eq!(
            (confirmed.input_tokens, confirmed.output_tokens),
            (Some(0), Some(3))
        );
        let after = fs::read(&path).unwrap();
        assert_eq!(settle(pair(7, 0, 3)).unwrap(), budget);
        assert_eq!(settle(priced(7)).unwrap(), budget);
        assert!(settle(pair(7, 1, 3)).is_err());
        assert!(settle(None).is_err());
        assert_eq!(fs::read(&path).unwrap(), after);
    }

    #[test]
    fn pending_receipt_with_zeros_is_final_and_cannot_be_cancelled() {
        let (root, s) = setup(Some(100));
        s.reserve("p", worker(1), 1, "pending".into(), Some(10))
            .unwrap();
        let settle = |receipt| s.reconcile_budget("p", 1, 1, false, "pending", receipt);
        let v = settle(pair(0, 0, 0)).unwrap();
        assert_eq!(v["reserved_microusd"], 0);
        assert_eq!(v["priced_calls"], 1);
        assert_eq!(settle(pair(0, 0, 0)).unwrap(), v);
        assert_eq!(settle(priced(0)).unwrap(), v);
        assert!(settle(pair(0, 1, 0)).is_err());
        assert!(settle(None).is_err());
        let data = s.load_tasks(&root.path().join("p"), "p").unwrap();
        let usage = &data.work.assignments[&1][0].usage[0];
        assert_eq!(json!(usage)["usage_before_reconcile"]["pending"], true);
        assert_eq!(usage.input_tokens, Some(0));
        assert_eq!(usage.output_tokens, Some(0));
        s.reserve("p", worker(1), 1, "cancel".into(), Some(10))
            .unwrap();
        s.reconcile_budget("p", 1, 1, false, "cancel", None)
            .unwrap();
        assert!(
            s.reconcile_budget("p", 1, 1, false, "cancel", pair(0, 0, 0))
                .is_err()
        );
    }

    #[test]
    fn successful_call_can_only_fill_gaps_and_agents_cannot_forge_receipts() {
        let (root, s) = setup(None);
        let original = event("x", None);
        s.usage("p", worker(1), 1, original.clone()).unwrap();
        assert!(
            s.reconcile_budget("p", 1, 1, false, "x", pair(10, 33, 1))
                .is_err()
        );
        s.reconcile_budget("p", 1, 1, false, "x", pair(10, 32, stats::MAX_USAGE))
            .unwrap();
        s.usage("p", worker(1), 1, original.clone()).unwrap();
        assert!(
            s.usage(
                "p",
                worker(1),
                1,
                Usage {
                    cost_microusd: Some(10),
                    ..original
                }
            )
            .is_err()
        );
        let path = root.path().join("p/tasks.json");
        let before = fs::read(&path).unwrap();
        let mut action = json!({"operation":"usage","id":1,"attempt":1,"event_id":"forged","usage_before_reconcile":{"pending":false,"input_tokens":0,"output_tokens":0,"cost_microusd":0}});
        let forged: WorkAction = serde_json::from_value(action.clone()).unwrap();
        assert!(s.agent_work("p", "dev", "private", forged).is_err());
        action
            .as_object_mut()
            .unwrap()
            .remove("usage_before_reconcile");
        action["unknown_field"] = json!(true);
        assert!(serde_json::from_value::<WorkAction>(action).is_err());
        assert_eq!(before, fs::read(path).unwrap());
        assert!(
            !json!(schemars::schema_for!(WorkAction))
                .to_string()
                .contains("usage_before_reconcile")
        );
    }

    #[test]
    fn turning_on_a_budget_respects_old_usage_and_does_not_cut_off_an_inflight_call() {
        let (root, s) = setup(None);
        s.reserve("p", worker(1), 1, "legacy".into(), None).unwrap();
        assert!(s.set_team_budget("p", Some(90)).is_err());
        s.usage("p", worker(1), 1, event("legacy", Some(50)))
            .unwrap();
        s.usage("p", worker(1), 1, event("free", None)).unwrap();
        let dir = root.path().join("p");
        let old = s.load_tasks(&dir, "p").unwrap();
        assert!(json!(old.work).get("budget").is_none());
        s.agent_work(
            "p",
            "dev",
            "private",
            WorkAction::Release {
                id: 1,
                attempt: 1,
                reason: "done".into(),
            },
        )
        .unwrap();
        let v = s.set_team_budget("p", Some(90)).unwrap();
        assert_eq!(v["blocked"], true);
        let risks = s.team_risks("p", 6000, None).unwrap();
        assert_eq!(risks["counts"]["budget_blocked"], true);
        assert!(
            risks["text"]
                .as_str()
                .unwrap()
                .contains("неизвестной стоимостью")
        );
        assert!(
            !risks["text"]
                .as_str()
                .unwrap()
                .contains("нет свободного остатка")
        );
        assert_eq!(v["unresolved"][0]["event_id"], "free");
        assert!(v["unresolved"][0]["max_microusd"].is_null());
        let v = s
            .reconcile_budget("p", 1, 1, false, "free", priced(0))
            .unwrap();
        assert_eq!(v["remaining_microusd"], 40);
        s.set_team_budget("p", None).unwrap();
        take(&s, 1);
        s.usage("p", worker(2), 1, event("legacy", None)).unwrap();
    }

    #[test]
    fn verified_and_ordinary_history_survive_deletion_without_double_counting() {
        let (root, s) = setup(Some(100));
        s.reserve("p", worker(1), 1, "x".into(), Some(20)).unwrap();
        s.usage("p", worker(1), 1, event("x", Some(20))).unwrap();
        s.task_workflow(
            "p",
            2,
            WorkflowAction::Start {
                expected: "ok".into(),
            },
        )
        .unwrap();
        s.task_claim_with_session("p", 2, "dev", false, None, Some("private"))
            .unwrap();
        s.reserve("p", worker(1), 2, "x".into(), Some(80)).unwrap();
        s.usage("p", worker(1), 2, event("x", None)).unwrap();
        assert!(
            s.reconcile_budget("p", 2, 1, false, "x", priced(12))
                .is_err()
        );
        let dir = root.path().join("p");
        let mut data = s.load_tasks(&dir, "p").unwrap();
        // Even if a synthetic submission carries a copy, its price is already in assignments.
        let mut submitted = data.tasks[1].workflow.clone().unwrap();
        submitted.attempts[0].from_team = true;
        submitted.attempts[0].usage = vec![event("x", Some(20))];
        data.tasks[0].workflow = Some(submitted);
        for t in &mut data.tasks {
            t.status = Status::Deleted;
        }
        project_work::save(&dir, &mut data).unwrap();
        let view = s.team_budget("p").unwrap();
        assert_eq!(view["known_microusd"], 20);
        assert_eq!(view["unresolved"][0]["verified"], true);
        assert!(!view.to_string().contains("private"));
        assert!(
            s.reconcile_budget("p", 1, 1, true, "x", priced(20))
                .is_err()
        );
        let v = s
            .reconcile_budget("p", 2, 1, true, "x", pair(12, 32, 0))
            .unwrap();
        assert!(
            s.reconcile_budget("p", 2, 1, true, "x", pair(12, 32, 1))
                .is_err()
        );
        assert!(
            s.reconcile_budget("p", 1, 1, true, "x", pair(20, 32, 0))
                .is_err()
        );
        assert_eq!(v["remaining_microusd"], 68);
        assert_eq!(v["known_microusd"], 32);
    }

    #[test]
    fn last_slot_is_reserved_even_if_direct_usage_is_allowed() {
        let (root, s) = setup(None);
        let dir = root.path().join("p");
        let mut data = s.load_tasks(&dir, "p").unwrap();
        data.work.assignments.get_mut(&1).unwrap()[0].usage = (1..stats::MAX_EVENTS)
            .map(|i| event(&i.to_string(), Some(1)))
            .collect();
        project_work::save(&dir, &mut data).unwrap();
        s.reserve("p", worker(1), 1, "x".into(), Some(70)).unwrap();
        assert!(s.reserve("p", worker(1), 1, "y".into(), Some(1)).is_err());
        assert!(s.usage("p", worker(1), 1, event("y", Some(1))).is_err());
        s.usage("p", worker(1), 1, event("x", Some(42))).unwrap();
        assert_eq!(s.team_budget("p").unwrap()["reserved_microusd"], 0);
    }

    #[test]
    fn concurrent_writers_cannot_spend_the_same_remainder() {
        let (root, s) = setup(Some(100));
        take(&s, 2);
        let gate = std::sync::Barrier::new(2);
        let winner = std::thread::scope(|scope| {
            let run = |id| {
                let other = Store::new(root.path());
                gate.wait();
                other
                    .reserve("p", worker(1), id, "same".into(), Some(70))
                    .is_ok()
            };
            let first = scope.spawn(move || run(1));
            let second = run(2);
            let first = first.join().unwrap();
            assert_ne!(first, second);
            if first { 1 } else { 2 }
        });
        assert_eq!(s.team_budget("p").unwrap()["remaining_microusd"], 30);
        assert!(
            s.usage("p", worker(1), 3 - winner, event("same", Some(1)))
                .is_err()
        );
        s.usage("p", worker(1), winner, event("same", Some(40)))
            .unwrap();
        s.reserve("p", worker(1), 3 - winner, "same".into(), Some(60))
            .unwrap();
        assert_eq!(s.team_budget("p").unwrap()["remaining_microusd"], 0);
    }

    #[test]
    fn retries_do_not_relaunch_or_double_charge_even_on_overrun() {
        let (_root, s) = setup(Some(100));
        for bad in [None, Some(0), Some(101), Some(u64::MAX)] {
            assert!(s.reserve("p", worker(1), 1, "x".into(), bad).is_err());
        }
        assert!(
            s.reserve("p", worker(1), 1, "invalid id".into(), Some(10))
                .is_err()
        );
        let reserve = || s.reserve("p", worker(1), 1, "x".into(), Some(20));
        reserve().unwrap();
        assert!(reserve().is_err());
        assert!(s.set_team_budget("p", None).is_err());
        assert!(
            s.usage("p", worker(1), 1, event("x", Some(u64::MAX)))
                .is_err()
        );
        assert_eq!(s.team_budget("p").unwrap()["reserved_microusd"], 20);
        for _ in 0..2 {
            s.usage("p", worker(1), 1, event("x", Some(105))).unwrap();
        }
        assert!(s.usage("p", worker(1), 1, event("x", Some(0))).is_err());
        assert!(
            s.reconcile_budget("p", 1, 1, false, "x", priced(0))
                .is_err()
        );
        let v = s.team_budget("p").unwrap();
        assert_eq!(v["known_microusd"], 105);
        assert_eq!(v["overrun_microusd"], 5);
        assert_eq!(v["blocked"], true);
        assert_eq!(v["reserved_microusd"], 0);
        s.set_team_budget("p", Some(200)).unwrap();
        assert!(reserve().is_err());
    }

    #[test]
    fn a_filtered_or_deleted_task_is_still_charged_to_the_project_budget() {
        let (root, s) = setup(Some(100));
        s.reserve("p", worker(1), 1, "x".into(), Some(20)).unwrap();
        s.usage("p", worker(1), 1, event("x", Some(20))).unwrap();
        s.task_workflow(
            "p",
            2,
            WorkflowAction::Start {
                expected: "ok".into(),
            },
        )
        .unwrap();
        s.task_claim_with_session("p", 2, "dev", false, None, Some("private"))
            .unwrap();
        // Same event ID as task 1. Only task 2 is waiting for a receipt.
        s.reserve("p", worker(1), 2, "x".into(), Some(80)).unwrap();
        let first = s.team_timeline("p", Some(1)).unwrap();
        assert_eq!(first["totals"]["pending_calls"], 0);
        assert_eq!(first["totals"]["fully_reported"]["cost_microusd"], 20);
        assert_eq!(
            s.team_timeline("p", Some(2)).unwrap()["totals"]["pending_calls"],
            1
        );
        let both = s.team_stats("p").unwrap();
        assert_eq!(both["totals"]["pending_calls"], 1);
        assert!(both["totals"]["fully_reported"]["cost_microusd"].is_null());

        s.task_update("p", 2, None, None, None, Some("deleted"), None, None, None)
            .unwrap();
        let s = Store::new(root.path());
        assert!(matches!(
            s.team_timeline("p", Some(2)),
            Err(StoreError::TaskNotFound(2, _))
        ));
        let visible = s.team_stats("p").unwrap();
        assert_eq!(visible["totals"]["pending_calls"], 0);
        assert_eq!(visible["budget"]["pending_calls"], 1);
        assert_eq!(visible["budget"]["reserved_microusd"], 80);
        assert_eq!(visible["budget"]["remaining_microusd"], 0);
        assert!(
            s.reserve("p", worker(1), 1, "next".into(), Some(1))
                .is_err()
        );
        for _ in 0..2 {
            let resolved = s
                .reconcile_budget("p", 2, 1, true, "x", priced(12))
                .unwrap();
            assert_eq!(resolved["pending_calls"], 0);
            assert_eq!(resolved["known_microusd"], 32);
            assert_eq!(resolved["remaining_microusd"], 68);
        }
        assert_eq!(s.team_stats("p").unwrap()["totals"]["cost_microusd"], 20);
        s.reserve("p", worker(1), 1, "next".into(), Some(68))
            .unwrap();
    }

    #[test]
    fn pending_second_call_is_not_a_complete_cost_or_token_total() {
        let (_root, s) = setup(Some(100));
        s.reserve("p", worker(1), 1, "a".into(), Some(30)).unwrap();
        s.usage("p", worker(1), 1, event("a", Some(10))).unwrap();
        s.reserve("p", worker(1), 1, "b".into(), Some(40)).unwrap();
        let timeline = s.team_timeline("p", Some(1)).unwrap();
        assert_eq!(timeline["totals"]["pending_calls"], 1);
        assert_eq!(timeline["totals"]["cost_microusd"], 10);
        assert!(timeline["totals"]["fully_reported"]["cost_microusd"].is_null());
        assert!(timeline["agents"][0]["fully_reported"]["input_tokens"].is_null());
        s.usage("p", worker(1), 1, event("b", Some(0))).unwrap();
        let report = s.team_stats("p").unwrap();
        assert_eq!(report["totals"]["pending_calls"], 0);
        assert_eq!(report["budget"]["priced_calls"], 2);
        assert_eq!(report["totals"]["fully_reported"]["cost_microusd"], 10);
    }

    #[test]
    fn unpriced_usage_blocks_admission_until_reconciled_without_erasing_tokens() {
        let (_root, s) = setup(Some(100));
        s.reserve("p", worker(1), 1, "a".into(), Some(30)).unwrap();
        s.usage("p", worker(1), 1, event("a", None)).unwrap();
        let view = s.team_budget("p").unwrap();
        assert_eq!(view["unknown_calls"], 1);
        assert!(view["remaining_microusd"].is_null());
        assert_eq!(view["reserved_microusd"], 30);
        assert_eq!(
            view["unresolved"],
            json!([{"id":1,"attempt":1,"verified":false,
            "event_id":"a","state":"unpriced","max_microusd":30}])
        );
        assert!(s.reserve("p", worker(1), 1, "b".into(), Some(1)).is_err());
        assert!(s.reconcile_budget("p", 1, 1, false, "a", None).is_err());
        for _ in 0..2 {
            let v = s
                .reconcile_budget("p", 1, 1, false, "a", priced(0))
                .unwrap();
            assert_eq!(v["remaining_microusd"], 100);
        }
        let stats = &s.team_stats("p").unwrap()["totals"];
        assert_eq!(stats["input_tokens"], 32);
        assert_eq!(stats["cost_microusd"], 0);
    }

    #[test]
    fn lost_attempt_stays_reserved_and_recovery_is_scoped_to_the_old_call() {
        let (root, s) = setup(Some(100));
        let bad = Worker {
            session: "other".into(),
            ..worker(1)
        };
        assert!(s.reserve("p", bad, 1, "a".into(), Some(100)).is_err());
        s.reserve("p", worker(1), 1, "a".into(), Some(100)).unwrap();
        let dir = root.path().join("p");
        let mut data = s.load_tasks(&dir, "p").unwrap();
        data.tasks[0].lease_until = Some("2001-01-01T00:00:00Z".into());
        project_work::save(&dir, &mut data).unwrap();
        let s = Store::new(root.path());
        take(&s, 1);
        for attempt in [1, 2] {
            assert!(
                s.usage("p", worker(attempt), 1, event("a", Some(1)))
                    .is_err()
            );
            assert!(
                s.reserve("p", worker(attempt), 1, "b".into(), Some(1))
                    .is_err()
            );
        }
        assert!(
            s.reconcile_budget("p", 1, 2, false, "a", priced(1))
                .is_err()
        );
        for _ in 0..2 {
            let v = s
                .reconcile_budget("p", 1, 1, false, "a", priced(40))
                .unwrap();
            assert_eq!(v["remaining_microusd"], 60);
        }
        s.reserve("p", worker(2), 1, "a".into(), Some(60)).unwrap();
        for _ in 0..2 {
            let v = s.reconcile_budget("p", 1, 2, false, "a", None).unwrap();
            assert_eq!(v["remaining_microusd"], 60);
        }
        assert!(s.reserve("p", worker(2), 1, "a".into(), Some(60)).is_err());
        assert!(s.usage("p", worker(2), 1, event("a", Some(60))).is_err());
        assert!(
            s.reserve("p", worker(1), 1, "fresh".into(), Some(1))
                .is_err()
        );
    }
}
