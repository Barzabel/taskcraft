//! Metrics are derived from attempt history, not from task update dates or traces.
//! Each provider call is counted once. Missing price/usage is not a zero bill.
use super::*;

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, clap::Args, PartialEq, Eq)]
#[group(skip)]
pub struct Usage {
    /// A stable per-attempt request ID. Replaying the same event is a no-op.
    #[arg(long)]
    pub event_id: String,
    #[arg(long)]
    pub input_tokens: Option<u64>,
    #[arg(long)]
    pub output_tokens: Option<u64>,
    /// Actual cost in millionths of a US dollar, when known.
    #[arg(long)]
    pub cost_microusd: Option<u64>,
    #[arg(long)]
    pub duration_ms: Option<u64>,
    #[arg(long)]
    #[serde(default)]
    pub failed: bool,
}

fn record(records: &mut Vec<Usage>, entry: Usage) -> Result<bool> {
    if entry.event_id.len() > 128
        || entry.event_id.is_empty()
        || !entry
            .event_id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.:".contains(&c))
    {
        return Err(conflict("invalid usage event id"));
    }
    if let Some(old) = records.iter().find(|r| r.event_id == entry.event_id) {
        return if old == &entry {
            Ok(false)
        } else {
            Err(conflict("conflicting usage for this event id"))
        };
    }
    if records.len() >= 1024
        || [
            entry.input_tokens,
            entry.output_tokens,
            entry.cost_microusd,
            entry.duration_ms,
        ]
        .into_iter()
        .flatten()
        .any(|n| n > 1_000_000_000_000)
    {
        return Err(conflict("usage exceeds per-attempt limits"));
    }
    records.push(entry);
    Ok(true)
}

impl Store {
    pub(super) fn usage(
        &self,
        project: &str,
        worker: Worker,
        id: u64,
        event: Usage,
    ) -> Result<Option<Receipt>> {
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let ts = now();
        let task = data
            .tasks
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.into()))?;
        let records = if task.workflow.is_some() {
            self.validate_workflow_worker(&dir, project, task, &worker, &ts)?;
            &mut task
                .workflow
                .as_mut()
                .and_then(|flow| flow.attempts.last_mut())
                .expect("validated attempt")
                .usage
        } else {
            let agents = self.load_agents(&dir, project)?;
            let reg =
                &agents.agents[Self::agent_session_index(&agents, &worker.agent, &worker.session)?];
            if registration_expired(reg, &ts) || !compatible(task, reg) {
                return Err(conflict("usage requires a live registration and role"));
            }
            &mut data
                .work
                .assignments
                .get_mut(&id)
                .and_then(|h| h.last_mut())
                .filter(|a| a.is_current(task, &worker.agent, &worker.session, worker.attempt, &ts))
                .ok_or_else(|| conflict("stale or expired work attempt"))?
                .usage
        };
        let changed = record(records, event)?;
        let response = receipt(task, worker.attempt);
        if changed {
            project_work::save(&dir, &mut data)?;
        }
        Ok(Some(response))
    }

    pub fn team_stats(&self, project: &str) -> Result<Value> {
        let data = self.load_tasks(&self.project_dir(project)?, project)?;
        let ts = now();
        let mut totals = Metrics::default();
        let mut rows = BTreeMap::<&str, Metrics>::new();
        for t in data.tasks.iter().filter(|t| t.status != Status::Deleted) {
            let current = t
                .lease_until
                .as_deref()
                .filter(|_| lease_expired(t, &ts))
                .unwrap_or(&ts);
            for a in data.work.assignments.get(&t.id).into_iter().flatten() {
                let outcome = match a.outcome.as_deref() {
                    Some("completed") => End::Completed,
                    Some(to) if to.starts_with('→') => End::Handoff,
                    Some("resumed") => End::Resumed,
                    Some("expired" | "requeued") => End::Expired,
                    Some(_) => End::Released,
                    None if lease_expired(t, &ts) => End::Expired,
                    None => End::Active,
                };
                for row in [&mut totals, rows.entry(&a.agent).or_default()] {
                    row.add(
                        &a.started_at,
                        a.ended_at.as_deref().unwrap_or(current),
                        outcome,
                        &a.usage,
                    );
                }
            }
            let Some(flow) = &t.workflow else { continue };
            let mut developer = None;
            for a in &flow.attempts {
                use workflow::Outcome;
                let outcome = match a.outcome {
                    Some(Outcome::Expired) => End::Expired,
                    Some(Outcome::Resumed) => End::Resumed,
                    Some(Outcome::Submitted) => {
                        developer = Some(a.agent.as_str());
                        End::Handoff
                    }
                    Some(Outcome::Passed) => End::Passed,
                    Some(Outcome::Failed) => End::Failed,
                    Some(Outcome::Released | Outcome::Deleted) => End::Released,
                    None if lease_expired(t, &ts) => End::Expired,
                    None => End::Active,
                };
                // The first development submission is also in the ordinary history.
                if a.from_team {
                    continue;
                }
                for row in [&mut totals, rows.entry(&a.agent).or_default()] {
                    row.add(
                        &a.started_at,
                        a.ended_at.as_deref().unwrap_or(current),
                        outcome,
                        &a.usage,
                    );
                }
                if matches!(outcome, End::Passed | End::Failed)
                    && let Some(dev) = developer.take()
                {
                    for row in [&mut totals, rows.entry(dev).or_default()] {
                        row.reviewed += 1;
                        row.accepted += u64::from(matches!(outcome, End::Passed));
                    }
                }
            }
        }
        let agents = rows
            .into_iter()
            .map(|(agent, row)| {
                let mut output = row.report();
                output["agent"] = json!(agent);
                output
            })
            .collect::<Vec<_>>();
        Ok(
            json!({"project":project,"as_of":ts,"agents":agents,"totals":totals.report(),"builds":data.work.builds}),
        )
    }
}

#[derive(Clone, Copy)]
enum End {
    Completed,
    Passed,
    Failed,
    Handoff,
    Resumed,
    Released,
    Expired,
    Active,
}

#[derive(Default, Serialize)]
struct Metrics {
    attempts: u64,
    active: u64,
    completed: u64,
    handoffs: u64,
    expired: u64,
    released: u64,
    resumed: u64,
    passed: u64,
    failed: u64,
    reviewed: u64,
    accepted: u64,
    calls: u64,
    failed_calls: u64,
    unmetered_attempts: u64,
    priced_calls: u64,
    token_calls: u64,
    cost_microusd: Option<u64>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    duration_ms: Option<u64>,
    effort_seconds: u64,
    busy_seconds: u64,
    missing_time: u64,
    success_percent: Option<f64>,
    acceptance_percent: Option<f64>,
    #[serde(skip)]
    intervals: Vec<(i64, i64)>,
}

fn accrue(total: &mut Option<u64>, next: Option<u64>) {
    if let Some(value) = next {
        *total = Some(total.unwrap_or_default().saturating_add(value));
    }
}

fn percent(part: u64, total: u64) -> Option<f64> {
    (total > 0).then(|| (part as f64 * 1000.0 / total as f64).round() / 10.0)
}

impl Metrics {
    fn add(&mut self, start: &str, end: &str, outcome: End, events: &[Usage]) {
        self.attempts += 1;
        match outcome {
            End::Completed => self.completed += 1,
            End::Passed => {
                self.completed += 1;
                self.passed += 1;
            }
            End::Failed => self.failed += 1,
            End::Released => self.released += 1,
            End::Expired => self.expired += 1,
            End::Handoff => self.handoffs += 1,
            End::Resumed => self.resumed += 1,
            End::Active => self.active += 1,
        }
        let timestamp = |s: &str| {
            chrono::DateTime::parse_from_rfc3339(s)
                .ok()
                .map(|d| d.timestamp())
        };
        if let Some((from, to)) = timestamp(start).zip(timestamp(end)).filter(|(s, e)| e >= s) {
            self.effort_seconds += (to - from) as u64;
            self.intervals.push((from, to));
        } else {
            self.missing_time += 1;
        }
        if events.is_empty() {
            self.unmetered_attempts += 1;
        }
        for e in events {
            self.calls += 1;
            self.failed_calls += u64::from(e.failed);
            self.priced_calls += u64::from(e.cost_microusd.is_some());
            self.token_calls += u64::from(e.input_tokens.is_some() && e.output_tokens.is_some());
            accrue(&mut self.cost_microusd, e.cost_microusd);
            accrue(&mut self.input_tokens, e.input_tokens);
            accrue(&mut self.output_tokens, e.output_tokens);
            accrue(&mut self.duration_ms, e.duration_ms);
        }
    }

    fn report(mut self) -> Value {
        self.intervals.sort_unstable();
        let mut until = i64::MIN;
        for (start, end) in &self.intervals {
            if *end > until {
                self.busy_seconds += (*end - (*start).max(until)) as u64;
                until = *end;
            }
        }
        let success = self.completed + self.handoffs;
        self.success_percent = percent(
            success,
            success + self.failed + self.released + self.expired,
        );
        self.acceptance_percent = percent(self.accepted, self.reviewed);
        json!(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn coverage_parallel_work_and_zero_prices_are_distinct() {
        let mut row = Metrics::default();
        let a = "2026-01-01T10:00:00Z";
        let b = "2026-01-01T10:00:25Z";
        row.add(a, b, End::Completed, &[]);
        row.add(
            "2026-01-01T10:00:10Z",
            "2026-01-01T10:00:30Z",
            End::Failed,
            &[Usage {
                event_id: "1".into(),
                input_tokens: Some(20),
                output_tokens: None,
                cost_microusd: Some(0),
                duration_ms: None,
                failed: true,
            }],
        );
        row.add(b, b, End::Active, &[]);
        let r = row.report();
        assert_eq!(r["busy_seconds"], 30);
        assert_eq!(r["effort_seconds"], 45);
        assert_eq!(r["success_percent"], 50.0);
        assert_eq!(r["failed_calls"], 1);
        assert_eq!(r["cost_microusd"], 0);
        assert!(r["output_tokens"].is_null());
        assert_eq!(r["unmetered_attempts"], 2);
        let empty = Metrics::default().report();
        assert!(empty["cost_microusd"].is_null() && empty["success_percent"].is_null());
    }
}
