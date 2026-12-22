//! Metrics are derived from attempt history, not from task update dates or traces.
//! Each usage event is counted once. A client may report multiple provider
//! requests per event. Missing price, tokens or request counts stay unknown.
use super::*;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct OriginalUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cost_microusd: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider_requests: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    classifier_requests: Option<u64>,
    pending: bool,
    // Legacy snapshots with a complete pair always confirmed it, even when
    // the receipt matched the event exactly. A receipt can now omit tokens.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    tokens_unconfirmed: bool,
    // A price-only reconciliation used to leave the original meter in
    // place with a price attached. Clients may replay that exact form.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    price_only: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, clap::Args, PartialEq, Eq)]
#[group(skip)]
pub struct Usage {
    /// A stable per-attempt request ID. Replaying the same event is a no-op.
    #[arg(long)]
    pub event_id: String,
    /// Public model alias, optionally provider/model. Omit when attribution is unknown.
    #[arg(long)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[arg(long)]
    pub input_tokens: Option<u64>,
    #[arg(long)]
    pub output_tokens: Option<u64>,
    /// Requests to model providers in this event, including permission checks.
    #[arg(long)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_requests: Option<u64>,
    /// Of provider_requests, how many came from the permission classifier.
    #[arg(long)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classifier_requests: Option<u64>,
    /// Actual cost in millionths of a US dollar, when known.
    #[arg(long)]
    pub cost_microusd: Option<u64>,
    #[arg(long)]
    pub duration_ms: Option<u64>,
    #[arg(long)]
    #[serde(default)]
    pub failed: bool,
    // Written only by a manual reconciliation.
    #[arg(skip)]
    #[schemars(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) usage_before_reconcile: Option<OriginalUsage>,
}

pub(super) const MAX_EVENTS: usize = 1024;
pub(crate) const MAX_USAGE: u64 = 1_000_000_000_000;

impl Usage {
    pub(super) fn recovered_reservation(&self) -> bool {
        self.usage_before_reconcile
            .as_ref()
            .is_some_and(|prior| prior.pending)
    }

    pub(super) fn reconcile(
        &mut self,
        receipt: budget::ProviderReceipt,
        pending: bool,
    ) -> Result<bool> {
        let cost = receipt.cost_microusd;
        if self.cost_microusd.is_some_and(|n| n != cost) {
            return Err(conflict("cannot change a confirmed cost"));
        }
        // Validate all fields before changing the event. Confirmed request
        // counts describe a complete invocation, including on failed calls.
        let mut new_counts = false;
        if let Some((total, checks)) = receipt.requests {
            validate_requests(Some(total), checks)?;
            if self.provider_requests.is_some_and(|n| n != total)
                || self
                    .classifier_requests
                    .zip(checks)
                    .is_some_and(|(a, b)| a != b)
            {
                return Err(conflict("cannot change recorded request counts"));
            }
            new_counts = self.provider_requests.is_none()
                || (checks.is_some() && self.classifier_requests.is_none());
        }
        let has_pair = self.input_tokens.is_some() && self.output_tokens.is_some();
        let confirmed = has_pair
            && self
                .usage_before_reconcile
                .as_ref()
                .is_some_and(|prior| !prior.tokens_unconfirmed);
        if let Some((input, output)) = receipt.tokens {
            if confirmed && (self.input_tokens != Some(input) || self.output_tokens != Some(output))
            {
                return Err(conflict("cannot change confirmed token counts"));
            }
            for (previous, actual) in [(self.input_tokens, input), (self.output_tokens, output)] {
                if previous.is_some_and(|n| n > actual || (!self.failed && n != actual)) {
                    return Err(conflict("receipt conflicts with recorded token counts"));
                }
            }
        }
        if self.cost_microusd.is_some() && !new_counts && (receipt.tokens.is_none() || confirmed) {
            return Ok(false);
        }
        let original = self.usage_before_reconcile.get_or_insert(OriginalUsage {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cost_microusd: self.cost_microusd,
            provider_requests: self.provider_requests,
            classifier_requests: self.classifier_requests,
            pending,
            tokens_unconfirmed: has_pair && receipt.tokens.is_none(),
            price_only: !pending
                && self.cost_microusd.is_none()
                && receipt.tokens.is_none()
                && receipt.requests.is_none(),
        });
        if let Some((input, output)) = receipt.tokens {
            original.tokens_unconfirmed = false;
            self.input_tokens = Some(input);
            self.output_tokens = Some(output);
        }
        if let Some((total, checks)) = receipt.requests {
            self.provider_requests = Some(total);
            self.classifier_requests = checks.or(self.classifier_requests);
        }
        self.cost_microusd = Some(cost);
        Ok(true)
    }

    fn matches_replay(&self, event: &Usage) -> bool {
        let Some(original) = &self.usage_before_reconcile else {
            return self == event;
        };
        if original.pending {
            return false;
        }
        // A delayed retry of the original agent event cannot undo a receipt.
        let mut before = self.clone();
        before.usage_before_reconcile = None;
        // Older clients also replay the original meter with the price
        // already confirmed by an operator. Both forms are read-only.
        if !original.price_only || event.cost_microusd.is_none() {
            before.cost_microusd = original.cost_microusd;
        }
        before.input_tokens = original.input_tokens;
        before.output_tokens = original.output_tokens;
        before.provider_requests = original.provider_requests;
        before.classifier_requests = original.classifier_requests;
        &before == event
    }
}

pub(super) fn validate_event_id(event_id: &str) -> Result<()> {
    if event_id.len() > 128
        || event_id.is_empty()
        || !event_id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.:".contains(&c))
    {
        return Err(conflict("invalid usage event id"));
    }
    Ok(())
}

pub(crate) fn valid_model(name: &str) -> bool {
    name.len() <= 128
        && name.split('/').all(|part| {
            part.as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
        })
        && !name.contains(":/")
}

fn validate_requests(total: Option<u64>, checks: Option<u64>) -> Result<()> {
    if checks.is_some_and(|n| total.is_none_or(|t| n > t)) {
        return Err(conflict(
            "classifier_requests requires provider_requests and cannot exceed it",
        ));
    }
    if total.is_some_and(|n| n > MAX_USAGE) {
        return Err(conflict("usage exceeds per-attempt limits"));
    }
    Ok(())
}

pub(super) fn record(records: &mut Vec<Usage>, entry: Usage) -> Result<bool> {
    validate_event_id(&entry.event_id)?;
    if entry
        .model
        .as_deref()
        .is_some_and(|name| !valid_model(name))
    {
        return Err(conflict("invalid model alias"));
    }
    if let Some(old) = records.iter().find(|r| r.event_id == entry.event_id) {
        return if old.matches_replay(&entry) {
            Ok(false)
        } else {
            Err(conflict("conflicting usage for this event id"))
        };
    }
    validate_requests(entry.provider_requests, entry.classifier_requests)?;
    if records.len() >= MAX_EVENTS
        || [
            entry.input_tokens,
            entry.output_tokens,
            entry.cost_microusd,
            entry.duration_ms,
        ]
        .into_iter()
        .flatten()
        .any(|n| n > MAX_USAGE)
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
        self.record_call(project, worker, id, event, None, None)
    }

    /// Only the runner can attach an interrupted report. Settle usage and
    /// pause the card in the same save, before another process can take it.
    pub(crate) fn record_call(
        &self,
        project: &str,
        worker: Worker,
        id: u64,
        event: Usage,
        interrupted: Option<(reports::ReportSource, reports::RunReport)>,
        nonce: Option<&str>,
    ) -> Result<Option<Receipt>> {
        // MCP deserializes the same type as persisted history. Schema hiding
        // alone cannot prevent a client from submitting the audit field.
        if event.usage_before_reconcile.is_some() {
            return Err(conflict("only budget reconcile may confirm token counts"));
        }
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let ts = now();
        let task = data
            .tasks
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.into()))?;
        let verified = task.workflow.is_some();
        if let Some((source, report)) = &interrupted
            && (verified
                || !event.failed
                || !report.recoverable()
                || !matches!(
                    source,
                    reports::ReportSource::InterruptedJson
                        | reports::ReportSource::InterruptedStream
                        | reports::ReportSource::Adapter
                ))
        {
            return Err(conflict("invalid interrupted runner report"));
        }
        let failed = event.failed;
        let (records, progress, has_notes) = if verified {
            if nonce.is_some() {
                return Err(conflict("stale runner call"));
            }
            self.validate_workflow_worker(&dir, project, task, &worker, &ts)?;
            let a = task
                .workflow
                .as_mut()
                .and_then(|flow| flow.attempts.last_mut())
                .expect("validated attempt");
            (&mut a.usage, &mut a.progress, !a.checkpoints.is_empty())
        } else {
            let agents = self.load_agents(&dir, project)?;
            let reg =
                &agents.agents[Self::agent_session_index(&agents, &worker.agent, &worker.session)?];
            if registration_expired(reg, &ts) || !compatible(task, reg) {
                return Err(conflict("usage requires a live registration and role"));
            }
            let a = data
                .work
                .assignments
                .get_mut(&id)
                .and_then(|h| h.last_mut())
                .filter(|a| a.is_current(task, reg, worker.attempt, &ts))
                .ok_or_else(|| conflict("stale or expired work attempt"))?;
            if !a
                .runner_call
                .as_ref()
                .map_or(nonce.is_none(), |call| call.matches(&event, nonce))
            {
                return Err(pending_call_error());
            }
            // Keep successful delivery fenced through finish/handoff/submit.
            if failed {
                a.runner_call = None;
            }
            (&mut a.usage, &mut a.progress, !a.notes.is_empty())
        };
        budget::settle(
            &mut data.work.budget,
            id,
            verified,
            &worker,
            records,
            &event,
        )?;
        let recovery = interrupted.map(|(source, report)| {
            reports::ReportRecovery::new(event.event_id.clone(), source, report)
        });
        let prior = records.len();
        let changed = record(records, event)?;
        if changed {
            progress.before_call(has_notes, prior, &ts);
        }
        if let Some(recovery) = recovery {
            if !changed {
                return Err(conflict("call already recorded"));
            }
            let assignment = data
                .work
                .assignments
                .get_mut(&id)
                .and_then(|items| items.last_mut())
                .expect("validated ordinary attempt");
            assignment.report_recovery = Some(recovery);
            reports::block(task, assignment, &ts);
        }
        let response = receipt(task, worker.attempt);
        if changed {
            project_work::save(&dir, &mut data)?;
        }
        Ok(Some(response))
    }

    pub fn team_stats(&self, project: &str) -> Result<Value> {
        self.metrics(project, None, false, None)
    }

    pub fn team_timeline(&self, project: &str, id: Option<u64>) -> Result<Value> {
        self.team_timeline_page(project, id, None)
    }

    pub fn team_timeline_page(
        &self,
        project: &str,
        id: Option<u64>,
        before: Option<&str>,
    ) -> Result<Value> {
        self.metrics(project, id, true, before)
    }

    fn metrics(
        &self,
        project: &str,
        id: Option<u64>,
        timeline: bool,
        before: Option<&str>,
    ) -> Result<Value> {
        const MAX_ENTRIES: usize = 100;
        let data = self.load_tasks(&self.project_dir(project)?, project)?;
        let ts = now();
        let mut totals = Metrics::default();
        let mut rows = BTreeMap::<&str, Metrics>::new();
        let mut models = BTreeMap::<_, CallTotals>::new();
        let mut reviews = BTreeMap::<_, (u64, u64)>::new();
        let mut pending = BTreeMap::<_, HashSet<_>>::new();
        for (id, verified, attempt, event) in data.work.budget.reservations() {
            pending
                .entry((id, verified, attempt))
                .or_default()
                .insert(event);
        }
        let mut entries = Vec::new();
        let mut found = false;
        for t in data
            .tasks
            .iter()
            .filter(|t| t.status != Status::Deleted && id.is_none_or(|id| id == t.id))
        {
            found = true;
            for span in attempts(&data, t, &ts) {
                let mut outstanding = pending
                    .remove(&(span.id, span.verified, span.attempt))
                    .unwrap_or_default();
                for event in span.events {
                    outstanding.remove(event.event_id.as_str());
                    models
                        .entry((event.model.as_deref(), span.work_type.as_str()))
                        .or_default()
                        .add(event);
                }
                for row in [&mut totals, rows.entry(span.agent).or_default()] {
                    row.pending_calls += outstanding.len() as u64;
                    row.add(span.started_at, span.until, span.state, span.events);
                }
                if let Some(dev) = span.reviewed_developer {
                    let pair = reviews
                        .entry((span.reviewed_model, span.model))
                        .or_default();
                    pair.0 += u64::from(matches!(span.state, End::Passed));
                    pair.1 += u64::from(matches!(span.state, End::Failed));
                    for row in [&mut totals, rows.entry(dev).or_default()] {
                        row.reviewed += 1;
                        row.accepted += u64::from(matches!(span.state, End::Passed));
                    }
                }
                if timeline {
                    entries.push(span);
                }
            }
        }
        // #109: compacted-away history still counts in totals. Per-agent and
        // per-model rows keep only live attribution; busy_seconds stays the
        // live union and span/gap are suppressed because exact intervals of
        // the folded part cannot be reconstructed.
        let mut compacted = budget::CompactedStats::default();
        let mut compacted_attempts = 0u64;
        let mut compacted_cost = 0u64;
        let mut compacted_priced = 0u64;
        for t in data
            .tasks
            .iter()
            .filter(|t| t.status != Status::Deleted && id.is_none_or(|i| i == t.id))
        {
            if let Some(c) = data.work.compacted.get(&t.id) {
                compacted_attempts += c.attempts;
                compacted_cost = compacted_cost.saturating_add(c.known_microusd);
                compacted_priced += c.priced as u64;
                compacted.fold(&c.stats);
            }
        }
        if compacted_attempts > 0 {
            totals.compacted = true;
            totals.attempts += compacted_attempts;
            totals.completed += compacted.completed;
            totals.handoffs += compacted.handoffs;
            totals.released += compacted.released;
            totals.expired += compacted.expired;
            totals.resumed += compacted.resumed;
            totals.effort_seconds += compacted.effort_seconds;
            totals.missing_time += compacted.missing_time;
            totals.unmetered_attempts += compacted.unmetered_attempts;
            totals.usage.calls += compacted.calls;
            totals.usage.failed_calls += compacted.failed_calls;
            totals.usage.token_calls += compacted.token_calls;
            totals.usage.timed_calls += compacted.timed_calls;
            totals.usage.priced_calls += compacted_priced;
            accrue(
                &mut totals.usage.cost_microusd,
                (compacted_priced > 0).then_some(compacted_cost),
            );
            accrue(
                &mut totals.usage.input_tokens,
                (compacted.token_calls > 0).then_some(compacted.input_tokens),
            );
            accrue(
                &mut totals.usage.output_tokens,
                (compacted.token_calls > 0).then_some(compacted.output_tokens),
            );
            accrue(
                &mut totals.usage.duration_ms,
                (compacted.timed_calls > 0).then_some(compacted.duration_ms),
            );
        }
        if let Some(id) = id
            && !found
        {
            return Err(StoreError::TaskNotFound(id, project.into()));
        }
        let agents = rows
            .into_iter()
            .map(|(agent, row)| {
                let mut output = row.report();
                output["agent"] = json!(agent);
                output
            })
            .collect::<Vec<_>>();
        let mut result =
            json!({"project":project,"as_of":ts,"agents":agents,"totals":totals.report()});
        result["models"] = Value::Array(
            models
                .into_iter()
                .map(|((model, work_type), calls)| {
                    let mut row = json!(calls);
                    row["model"] = json!(model);
                    row["work_type"] = json!(work_type);
                    row["fully_reported"] = calls.coverage(true);
                    row
                })
                .collect(),
        );
        result["review_pairs"] = Value::Array(
            reviews
                .into_iter()
                .map(|((developer, tester), (passed, failed))| {
                    json!({
                        "developer_model": developer, "tester_model": tester,
                        "passed": passed, "failed": failed
                    })
                })
                .collect(),
        );
        if compacted_attempts > 0 {
            result["compacted"] = json!({
                "attempts": compacted_attempts,
                "calls": compacted.calls,
                "effort_seconds": compacted.effort_seconds,
                "known_microusd": compacted_cost,
            });
        }
        if timeline {
            // Stable ties retain attempt order inside a task, including the
            // ordinary -> verified boundary in the same timestamp second.
            entries.sort_by_key(|s| (s.started_at, s.id));
            // Locate the same attempt even when newer attempts have arrived.
            if let Some(cursor) = before {
                let end = entries
                    .iter()
                    .rposition(|s| s.cursor() == cursor)
                    .ok_or_else(|| conflict("unknown timeline cursor for this selection"))?;
                entries.truncate(end);
            }
            let omitted = entries.len().saturating_sub(MAX_ENTRIES);
            let (older, page) = entries.split_at(omitted);
            result["id"] = json!(id);
            result["omitted"] = json!(omitted);
            result["omitted_active"] = json!(
                older
                    .iter()
                    .filter(|s| matches!(s.state, End::Active))
                    .count()
            );
            result["next_before"] = json!((omitted > 0).then(|| page[0].cursor()));
            let as_of = chrono::DateTime::parse_from_rfc3339(&ts)
                .expect("now() returns UTC")
                .timestamp();
            let mut clocks = BTreeMap::new();
            result["entries"] = Value::Array(
                page.iter()
                    .map(|span| {
                        let clock = clocks.entry(span.id).or_insert_with(|| {
                            project_work::critical::AttemptClock::new(&data, span.task, as_of)
                        });
                        let mut row = json!(span);
                        row["observed"] = span.observed(clock);
                        row
                    })
                    .collect(),
            );
        } else {
            result["builds"] = json!(data.work.builds);
            result["budget"] = budget::summary(&data);
        }
        Ok(result)
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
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

#[derive(Serialize)]
struct Span<'a> {
    id: u64,
    agent: &'a str,
    work_type: WorkType,
    verified: bool,
    attempt: u64,
    started_at: &'a str,
    until: &'a str,
    state: End,
    model: Option<&'a str>,
    reviewed_model: Option<&'a str>,
    #[serde(skip)]
    events: &'a [Usage],
    #[serde(skip)]
    reviewed_developer: Option<&'a str>,
    #[serde(skip)]
    task: &'a Task,
    #[serde(skip)]
    progress: &'a progress::Boundary,
    #[serde(skip)]
    check: Option<&'a workflow::Attempt>,
}

impl Span<'_> {
    fn cursor(&self) -> String {
        let kind = if self.verified { 'v' } else { 'o' };
        format!("{}:{kind}:{}", self.id, self.attempt)
    }

    fn observed(&self, clock: &project_work::critical::AttemptClock) -> Value {
        let mut calls = CallTotals::default();
        // A budget receipt without an agent event has no observed action.
        for event in self.events.iter().filter(|e| !e.recovered_reservation()) {
            calls.add(event);
        }
        let check = self.check.and_then(|a| {
            let report = a.report.as_ref()?;
            Some(json!({
                "source":if a.captured_by_cli {"run_check"} else {"reported"},
                "recorded_at":a.ended_at, "exit_code":report.exit_code,
                "duration_ms":a.check_duration_ms.filter(|_| a.captured_by_cli)
            }))
        });
        json!({
            "clock":clock.report((self.verified,self.attempt), self.agent, self.started_at, self.until),
            "last_checkpoint":self.progress.last_checkpoint,
            "calls":{
                "count":calls.calls, "failed":calls.failed_calls, "timed":calls.timed_calls,
                "recovered_reservations": self.events.len() as u64 - calls.calls,
                "provider_requests": calls.all_provider_requests(),
                "classifier_requests": calls.all_classifier_requests(),
                "known_duration_ms":calls.duration_ms,
                "last_recorded_at":self.progress.last_call_recorded_at
            },
            "check":check
        })
    }
}

// Failed fallbacks still have a cost, but never identify the model that produced a result.
// A mixed or partially attributed success cannot be assigned to a single model.
fn producing_model(events: &[Usage]) -> Option<&str> {
    let mut successes = events.iter().filter(|event| !event.failed);
    let model = successes.next()?.model.as_deref()?;
    successes
        .all(|event| event.model.as_deref() == Some(model))
        .then_some(model)
}

fn attempts<'a>(data: &'a TasksFile, t: &'a Task, ts: &'a str) -> impl Iterator<Item = Span<'a>> {
    let expired = lease_expired(t, ts);
    let current = t.lease_until.as_deref().filter(|_| expired).unwrap_or(ts);
    let ordinary = data
        .work
        .assignments
        .get(&t.id)
        .into_iter()
        .flatten()
        .map(move |a| {
            let state = match a.outcome.as_deref() {
                Some("completed") => End::Completed,
                Some(to) if to.starts_with('→') => End::Handoff,
                Some("resumed") => End::Resumed,
                Some("expired" | "requeued") => End::Expired,
                Some(_) => End::Released,
                None if expired => End::Expired,
                None => End::Active,
            };
            Span {
                id: t.id,
                task: t,
                progress: &a.progress,
                check: None,
                agent: &a.agent,
                work_type: a.work_type,
                verified: false,
                attempt: a.number,
                started_at: &a.started_at,
                until: a.ended_at.as_deref().unwrap_or(current),
                state,
                events: &a.usage,
                model: producing_model(&a.usage),
                reviewed_model: None,
                reviewed_developer: None,
            }
        });
    let mut developer = None;
    let verified = t
        .workflow
        .iter()
        .flat_map(|flow| &flow.attempts)
        .filter_map(move |a| {
            use workflow::Outcome;
            let state = match a.outcome {
                Some(Outcome::Expired) => End::Expired,
                Some(Outcome::Resumed) => End::Resumed,
                Some(Outcome::Submitted) => {
                    let model = if a.from_team {
                        data.work
                            .assignments
                            .get(&t.id)
                            .and_then(|history| history.last())
                            .filter(|h| h.agent == a.agent && h.started_at == a.started_at)
                            .and_then(|h| producing_model(&h.usage))
                    } else {
                        producing_model(&a.usage)
                    };
                    developer = Some((a.agent.as_str(), model));
                    End::Handoff
                }
                Some(Outcome::Passed) => End::Passed,
                Some(Outcome::Failed) => End::Failed,
                Some(Outcome::Released | Outcome::Deleted) => End::Released,
                None if expired => End::Expired,
                None => End::Active,
            };
            // A submission from agent_work is already counted in ordinary history.
            // Keep its developer for attribution of the independent verdict.
            if a.from_team {
                return None;
            }
            let (reviewed_developer, reviewed_model) = if matches!(state, End::Passed | End::Failed)
            {
                developer
                    .take()
                    .map(|(agent, model)| (Some(agent), model))
                    .unwrap_or_default()
            } else {
                (None, None)
            };
            Some(Span {
                id: t.id,
                task: t,
                progress: &a.progress,
                check: Some(a),
                agent: &a.agent,
                work_type: a.work_type,
                verified: true,
                attempt: a.id,
                started_at: &a.started_at,
                until: a.ended_at.as_deref().unwrap_or(current),
                state,
                events: &a.usage,
                model: producing_model(&a.usage),
                reviewed_model,
                reviewed_developer,
            })
        });
    ordinary.chain(verified)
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
    #[serde(flatten)]
    usage: CallTotals,
    unmetered_attempts: u64,
    pending_calls: u64,
    effort_seconds: u64,
    busy_seconds: u64,
    span_seconds: Option<u64>,
    gap_seconds: Option<u64>,
    missing_time: u64,
    success_percent: Option<f64>,
    acceptance_percent: Option<f64>,
    #[serde(skip)]
    intervals: Vec<(i64, i64)>,
    // #109: part of the history is compacted; exact span/gap are unknowable.
    #[serde(skip)]
    compacted: bool,
}

#[derive(Default, Serialize)]
struct CallTotals {
    calls: u64,
    failed_calls: u64,
    priced_calls: u64,
    token_calls: u64,
    timed_calls: u64,
    calls_with_provider_requests: u64,
    calls_with_classifier_requests: u64,
    provider_requests: Option<u64>,
    classifier_requests: Option<u64>,
    cost_microusd: Option<u64>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    duration_ms: Option<u64>,
}

impl CallTotals {
    fn add(&mut self, e: &Usage) {
        self.calls += 1;
        self.failed_calls += u64::from(e.failed);
        self.priced_calls += u64::from(e.cost_microusd.is_some());
        self.token_calls += u64::from(e.input_tokens.is_some() && e.output_tokens.is_some());
        self.timed_calls += u64::from(e.duration_ms.is_some());
        self.calls_with_provider_requests += u64::from(e.provider_requests.is_some());
        self.calls_with_classifier_requests += u64::from(e.classifier_requests.is_some());
        accrue(&mut self.provider_requests, e.provider_requests);
        accrue(&mut self.classifier_requests, e.classifier_requests);
        accrue(&mut self.cost_microusd, e.cost_microusd);
        accrue(&mut self.input_tokens, e.input_tokens);
        accrue(&mut self.output_tokens, e.output_tokens);
        accrue(&mut self.duration_ms, e.duration_ms);
    }

    fn all_provider_requests(&self) -> Option<u64> {
        self.provider_requests
            .filter(|_| self.calls_with_provider_requests == self.calls)
    }

    fn all_classifier_requests(&self) -> Option<u64> {
        self.classifier_requests
            .filter(|_| self.calls_with_classifier_requests == self.calls)
    }

    fn coverage(&self, all_attempts: bool) -> Value {
        let metered = all_attempts && self.calls > 0;
        let tokens = metered && self.calls == self.token_calls;
        json!({
            "cost_microusd": self.cost_microusd.filter(|_| metered && self.priced_calls == self.calls),
            "input_tokens": self.input_tokens.filter(|_| tokens),
            "output_tokens": self.output_tokens.filter(|_| tokens),
            "duration_ms": self.duration_ms.filter(|_| metered && self.calls == self.timed_calls),
            "provider_requests": self.all_provider_requests().filter(|_| metered),
            "classifier_requests": self.all_classifier_requests().filter(|_| metered),
        })
    }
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
            self.usage.add(e);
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
        if self.missing_time == 0
            && !self.compacted
            && let Some((first, _)) = self.intervals.first()
        {
            let span = (until - first) as u64;
            self.span_seconds = Some(span);
            self.gap_seconds = Some(span - self.busy_seconds);
        }
        let success = self.completed + self.handoffs;
        self.success_percent = percent(
            success,
            success + self.failed + self.released + self.expired,
        );
        self.acceptance_percent = percent(self.accepted, self.reviewed);
        // Preserve the existing partial sums, and explicitly distinguish
        // totals for which every known attempt and call supplied a value.
        let mut result = json!(self);
        result["fully_reported"] = self
            .usage
            .coverage(self.unmetered_attempts == 0 && self.pending_calls == 0);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn successful_model_is_unknown_for_mixed_and_legacy_calls() {
        let legacy: Usage = serde_json::from_value(json!({"event_id":"old"})).unwrap();
        assert!(legacy.model.is_none());
        assert!(valid_model("provider/flash:1.2"));
        for invalid in [
            "", "..", "a/../b", "a\\b", "bad key", "<script>", "://", "/root",
        ] {
            assert!(!valid_model(invalid));
        }
        let mut events = vec![Usage {
            model: Some("first".into()),
            failed: true,
            ..legacy.clone()
        }];
        assert!(producing_model(&events).is_none());
        events.push(Usage {
            model: Some("second".into()),
            ..legacy.clone()
        });
        assert_eq!(producing_model(&events), Some("second"));
        events.push(legacy);
        assert!(producing_model(&events).is_none());
        events[2].model = Some("third".into());
        assert!(producing_model(&events).is_none());
    }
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
                model: None,
                input_tokens: Some(20),
                output_tokens: None,
                cost_microusd: Some(0),
                duration_ms: None,
                failed: true,
                provider_requests: None,
                classifier_requests: None,
                usage_before_reconcile: None,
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
        assert_eq!(r["span_seconds"], 30);
        assert_eq!(r["gap_seconds"], 0);
        assert!(r["fully_reported"]["cost_microusd"].is_null());
        let empty = Metrics::default().report();
        assert!(empty["cost_microusd"].is_null() && empty["success_percent"].is_null());
        assert!(empty["span_seconds"].is_null());
    }

    #[test]
    fn gaps_and_reported_zero_are_not_missing_values() {
        let mut metrics = Metrics::default();
        let usage = Usage {
            event_id: "req".into(),
            model: None,
            input_tokens: Some(1),
            output_tokens: Some(0),
            cost_microusd: Some(0),
            duration_ms: None,
            failed: false,
            provider_requests: None,
            classifier_requests: None,
            usage_before_reconcile: None,
        };
        metrics.add(
            "2026-01-01T10:00:20Z",
            "2026-01-01T10:00:35Z",
            End::Passed,
            std::slice::from_ref(&usage),
        );
        metrics.add(
            "2026-01-01T10:00:00Z",
            "2026-01-01T10:00:10Z",
            End::Handoff,
            &[usage],
        );
        let view = metrics.report();
        assert_eq!(view["span_seconds"], 35);
        assert_eq!(view["busy_seconds"], 25);
        assert_eq!(view["gap_seconds"], 10);
        assert_eq!(view["fully_reported"]["cost_microusd"], 0);
        assert_eq!(view["fully_reported"]["input_tokens"], 2);
        let mut bad = Metrics::default();
        bad.add(
            "2026-01-01T10:00:20Z",
            "2026-01-01T10:00:10Z",
            End::Expired,
            &[],
        );
        assert!(bad.report()["gap_seconds"].is_null());
    }

    #[test]
    fn observed_replays_keep_the_last_change_and_missing_durations_stay_unknown() {
        let root = tempfile::tempdir().unwrap();
        let s = Store::new(root.path());
        s.project_create("p").unwrap();
        s.task_create("p", "one", "", Some("pending"), None, None, None)
            .unwrap();
        s.agent_register(
            "p",
            "dev",
            Some("hidden"),
            vec!["developer".into()],
            vec![],
            None,
        )
        .unwrap();
        let work = |action| {
            s.agent_work(
                "p",
                "dev",
                "hidden",
                serde_json::from_value(action).unwrap(),
            )
            .unwrap();
        };
        work(json!({"operation":"take","id":1}));
        let note = json!({"operation":"checkpoint","id":1,"attempt":1,"note":"private"});
        let call =
            json!({"operation":"usage","id":1,"attempt":1,"event_id":"secret","duration_ms":0});
        work(note.clone());
        work(call.clone());
        let dir = root.path().join("p");
        let mut data = s.load_tasks(&dir, "p").unwrap();
        let a = &mut data.work.assignments.get_mut(&1).unwrap()[0];
        // Force a different timestamp without sleeping for the next UTC second.
        let old = "2026-01-01T10:00:00Z";
        a.progress.checkpoint(1, 0, old);
        a.progress.before_call(true, 0, old);
        project_work::save(&dir, &mut data).unwrap();
        work(note);
        work(call);
        let r = s.team_timeline("p", Some(1)).unwrap();
        let observed = &r["entries"][0]["observed"];
        assert_eq!(
            observed["last_checkpoint"],
            json!({"note_number":1,"at":old})
        );
        assert_eq!(observed["calls"]["last_recorded_at"], old);
        assert_eq!(observed["calls"]["count"], 1);
        assert_eq!(observed["calls"]["recovered_reservations"], 0);
        assert_eq!(r["totals"]["fully_reported"]["duration_ms"], 0);

        work(json!({"operation":"reserve","id":1,"attempt":1,"event_id":"lost","max_microusd":30}));
        for tokens in [None, Some((4, 3))] {
            let receipt = budget::ProviderReceipt {
                requests: None,
                cost_microusd: 17,
                tokens,
            };
            s.reconcile_budget("p", 1, 1, false, "lost", Some(receipt))
                .unwrap();
            let r = s.team_timeline("p", Some(1)).unwrap();
            let calls = &r["entries"][0]["observed"]["calls"];
            assert_eq!(calls["last_recorded_at"], old);
            assert_eq!(calls["count"], 1);
            assert_eq!(calls["failed"], 0);
            assert_eq!(calls["recovered_reservations"], 1);
            assert_eq!(r["totals"]["calls"], 2);
            assert_eq!(r["totals"]["cost_microusd"], 17);
        }
        work(json!({"operation":"usage","id":1,"attempt":1,"event_id":"unknown","failed":true}));
        let r = s.team_timeline("p", Some(1)).unwrap();
        let calls = &r["entries"][0]["observed"]["calls"];
        assert_eq!(calls["count"], 2);
        assert_eq!(calls["failed"], 1);
        assert_eq!(calls["timed"], 1);
        assert_eq!(calls["known_duration_ms"], 0);
        assert!(r["totals"]["fully_reported"]["duration_ms"].is_null());
        for hidden in ["private", "secret", "hidden"] {
            assert!(!r.to_string().contains(hidden));
        }
    }

    #[test]
    fn observed_timeline_limits_entries_only_and_hides_sessions_and_deleted_tasks() {
        let root = tempfile::tempdir().unwrap();
        let s = Store::new(root.path());
        s.project_create("p").unwrap();
        s.task_create("p", "one", "", Some("pending"), None, None, None)
            .unwrap();
        s.agent_register(
            "p",
            "dev",
            Some("hidden"),
            vec!["developer".into()],
            vec![],
            None,
        )
        .unwrap();
        let take = serde_json::from_value(json!({"operation":"take","id":1})).unwrap();
        s.agent_work("p", "dev", "hidden", take).unwrap();
        let dir = root.path().join("p");
        let mut data = s.load_tasks(&dir, "p").unwrap();
        let history = data.work.assignments.get_mut(&1).unwrap();
        history[0].outcome = Some("released".into());
        history[0].ended_at = Some(history[0].started_at.clone());
        let sample = json!(history[0]);
        for number in 2..=101 {
            let mut a: Assignment = serde_json::from_value(sample.clone()).unwrap();
            a.number = number;
            history.push(a);
        }
        project_work::save(&dir, &mut data).unwrap();
        let timeline = s.team_timeline("p", Some(1)).unwrap();
        assert_eq!(timeline["entries"].as_array().unwrap().len(), 100);
        assert_eq!(timeline["omitted"], 1);
        assert_eq!(timeline["omitted_active"], 0);
        assert_eq!(timeline["next_before"], "1:o:2");
        assert_eq!(timeline["entries"][0]["attempt"], 2);
        assert_eq!(timeline["totals"]["attempts"], 101);
        assert!(!timeline.to_string().contains("hidden"));
        let cursor = timeline["next_before"].as_str();
        let mut newest: Assignment = serde_json::from_value(sample).unwrap();
        newest.number = 102;
        data.work.assignments.get_mut(&1).unwrap().push(newest);
        project_work::save(&dir, &mut data).unwrap();
        let older = s.team_timeline_page("p", Some(1), cursor).unwrap();
        assert_eq!(older["totals"]["attempts"], 102);
        assert_eq!(older["entries"].as_array().unwrap().len(), 1);
        assert_eq!(older["entries"][0]["attempt"], 1);
        assert_eq!(older["omitted"], 0);
        assert_eq!(older["next_before"], Value::Null);
        assert!(s.team_timeline_page("p", None, Some("1:v:2")).is_err());
        data.tasks[0].status = Status::Deleted;
        project_work::save(&dir, &mut data).unwrap();
        assert!(s.team_timeline("p", Some(1)).is_err());
        assert!(s.team_timeline_page("p", None, cursor).is_err());
        assert_eq!(s.team_timeline("p", None).unwrap()["entries"], json!([]));
    }

    #[test]
    fn price_receipt_preserves_the_original_replay_through_token_confirmation() {
        let receipt = |tokens| budget::ProviderReceipt {
            requests: None,
            cost_microusd: 0,
            tokens,
        };
        for event in [
            json!({"event_id":"empty"}),
            json!({"event_id":"partial","input_tokens":0}),
            json!({"event_id":"failed","failed":true,"input_tokens":0,"output_tokens":1,
                "provider_requests":6,"classifier_requests":3}),
        ] {
            let original: Usage = serde_json::from_value(event).unwrap();
            let mut calls = vec![original.clone()];
            assert!(calls[0].reconcile(receipt(None), false).unwrap());
            for tokens in [None, Some((0, 3))] {
                if tokens.is_some() {
                    assert!(calls[0].reconcile(receipt(tokens), false).unwrap());
                }
                let saved = serde_json::to_vec(&calls).unwrap();
                calls = serde_json::from_slice(&saved).unwrap();
                assert!(!record(&mut calls, original.clone()).unwrap());
                let mut changed = original.clone();
                changed.cost_microusd = Some(0);
                assert!(!record(&mut calls, changed.clone()).unwrap());
                changed.cost_microusd = Some(1);
                assert!(record(&mut calls, changed).is_err());
                if original.provider_requests.is_some() {
                    let mut changed = original.clone();
                    changed.classifier_requests = Some(0);
                    assert!(record(&mut calls, changed).is_err());
                }
                assert!(!calls[0].reconcile(receipt(tokens), false).unwrap());
                assert!(!calls[0].reconcile(receipt(None), false).unwrap());
                assert_eq!(serde_json::to_vec(&calls).unwrap(), saved);
            }
            assert_eq!(calls[0].cost_microusd, Some(0));
            assert_eq!(calls[0].output_tokens, Some(3));
            assert!(calls[0].reconcile(receipt(Some((0, 4))), false).is_err());
        }
    }

    #[test]
    fn price_receipt_cannot_reopen_unchanged_or_legacy_confirmed_tokens() {
        let receipt = |input: Option<u64>| budget::ProviderReceipt {
            requests: None,
            cost_microusd: 7,
            tokens: input.map(|n| (n, 0)),
        };
        let mut call: Usage = serde_json::from_value(json!({
            "event_id":"failed","failed":true,"input_tokens":1,"output_tokens":0
        }))
        .unwrap();
        assert!(call.reconcile(receipt(None), false).unwrap());
        assert!(call.reconcile(receipt(Some(1)), false).unwrap());
        let legacy = json!({
            "input_tokens":1,"output_tokens":0,"cost_microusd":null,"pending":false
        });
        let mut stored = json!(call);
        assert_eq!(stored["usage_before_reconcile"]["price_only"], true);
        stored["usage_before_reconcile"] = legacy.clone();
        let mut loaded: Usage = serde_json::from_value(stored).unwrap();
        assert!(!loaded.reconcile(receipt(None), false).unwrap());
        assert!(!loaded.reconcile(receipt(Some(1)), false).unwrap());
        assert!(loaded.reconcile(receipt(Some(2)), false).is_err());
        assert_eq!(json!(loaded)["usage_before_reconcile"], legacy);
    }

    #[test]
    fn price_receipt_keeps_successful_counts_and_pending_origin_protected() {
        let receipt = |cost_microusd, tokens| budget::ProviderReceipt {
            requests: None,
            cost_microusd,
            tokens,
        };
        let mut call: Usage =
            serde_json::from_value(json!({"event_id":"ok","input_tokens":0})).unwrap();
        assert!(call.reconcile(receipt(5, None), false).unwrap());
        let priced = call.clone();
        assert!(call.reconcile(receipt(5, Some((1, 0))), false).is_err());
        assert!(call.reconcile(receipt(6, Some((0, 0))), false).is_err());
        assert_eq!(call, priced);

        let missing: Usage =
            serde_json::from_value(json!({"event_id":"lost","failed":true})).unwrap();
        let mut recovered = missing.clone();
        assert!(recovered.reconcile(receipt(5, None), true).unwrap());
        assert!(!recovered.matches_replay(&missing));
        assert!(
            recovered
                .reconcile(receipt(5, Some((0, 0))), false)
                .unwrap()
        );
        assert!(recovered.recovered_reservation());
        assert!(!recovered.matches_replay(&missing));
    }
}
