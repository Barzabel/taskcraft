use super::*;
use clap::{Args, Subcommand};
use schemars::JsonSchema;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Workflow {
    pub expected: String,
    pub candidate: Option<Candidate>,
    pub attempts: Vec<Attempt>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Candidate {
    pub revision: String,
    pub developer: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Attempt {
    pub id: u64,
    pub agent: String,
    pub session: String,
    pub work_type: WorkType,
    pub started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ttl: Option<u64>,
    pub ended_at: Option<String>,
    pub outcome: Option<Outcome>,
    pub checkpoints: Vec<String>,
    pub revision: Option<String>,
    pub report: Option<Report>,
    #[serde(default)]
    pub captured_by_cli: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) check_duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_team: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<workspace::Snapshot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) usage: Vec<team::Usage>,
    #[serde(default, skip_serializing_if = "team::progress::Boundary::is_empty")]
    pub(super) progress: team::progress::Boundary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) intent: Option<team::Intent>,
}

impl Attempt {
    /// Extend the lease and return the TTL to carry over if resuming this attempt.
    pub(super) fn renew(&self, until: &mut Option<String>, ts: &str) -> Result<u64> {
        // Older attempts never stored the TTL. Time since claim can span many renewals.
        let ttl = validate_lease_ttl(self.ttl.unwrap_or(DEFAULT_LEASE_TTL_SECS))?;
        // A legacy lease or a clock adjustment may leave a later deadline in place.
        *until = until.take().max(lease_until_from(ts, ttl));
        Ok(ttl)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Expired,
    Resumed,
    Released,
    Submitted,
    Passed,
    Failed,
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, Args)]
#[serde(deny_unknown_fields)]
pub struct Report {
    /// Revision actually checked.
    #[arg(long)]
    pub revision: String,
    /// Name of the command or test that produced the observation.
    #[arg(long)]
    pub check: String,
    /// Actual output or measured value to compare to the task's expected value.
    #[arg(long, allow_hyphen_values = true)]
    pub observed: String,
    #[arg(long, allow_hyphen_values = true)]
    pub exit_code: i32,
}

impl Report {
    fn passes(&self, expected: &str) -> bool {
        self.exit_code == 0 && self.observed.trim() == expected.trim()
    }
}

/// One interpretation of stored evidence for both the review packet and the
/// parent summary. A revision alone cannot distinguish repeated submissions.
pub(super) struct CheckEvidence<'a> {
    pub submission: Option<&'a Attempt>,
    pub latest_report: Option<&'a Attempt>,
    pub previous: bool,
    pub current: bool,
}

impl Workflow {
    pub(super) fn check_evidence(&self) -> CheckEvidence<'_> {
        let submission = self
            .attempts
            .iter()
            .rposition(|a| a.outcome == Some(Outcome::Submitted))
            .filter(|&i| {
                let a = &self.attempts[i];
                self.candidate.as_ref().is_some_and(|c| {
                    a.revision.as_ref() == Some(&c.revision)
                        && a.work_type == WorkType::Development
                        && a.agent == c.developer
                        && !c.developer.trim().is_empty()
                        && !c.revision.trim().is_empty()
                })
            });
        let latest = self.attempts.iter().rposition(|a| a.report.is_some());
        let pair = submission.zip(latest);
        let current = pair.is_some_and(|(i, j)| {
            let dev = &self.attempts[i];
            let qa = &self.attempts[j];
            j > i
                && j + 1 == self.attempts.len()
                && qa.work_type == WorkType::Testing
                && !qa.agent.trim().is_empty()
                && qa.agent.trim() != dev.agent.trim()
                && !qa.session.trim().is_empty()
                && !dev.session.trim().is_empty()
                && qa.session.trim() != dev.session.trim()
                && qa
                    .revision
                    .as_ref()
                    .is_none_or(|rev| Some(rev) == dev.revision.as_ref())
                && !self.expected.trim().is_empty()
                && qa.report.as_ref().is_some_and(|r| {
                    Some(&r.revision) == dev.revision.as_ref()
                        && !r.check.trim().is_empty()
                        && qa.outcome
                            == Some(if r.passes(&self.expected) {
                                Outcome::Passed
                            } else {
                                Outcome::Failed
                            })
                })
        });
        CheckEvidence {
            submission: submission.map(|i| &self.attempts[i]),
            latest_report: latest.map(|i| &self.attempts[i]),
            previous: pair.is_some_and(|(i, j)| j < i),
            current,
        }
    }
}

#[derive(Debug, Clone, Deserialize, JsonSchema, Args)]
pub struct Worker {
    #[arg(long)]
    pub agent: String,
    #[arg(long)]
    pub session: String,
    #[arg(long)]
    pub attempt: u64,
}

#[derive(Debug, Clone, Deserialize, JsonSchema, Subcommand)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkflowAction {
    /// Queue the card for a developer with a fixed expected observation.
    Start {
        #[arg(long)]
        expected: String,
    },
    /// Save a note describing completed work and the next step, and renew the task lease.
    Checkpoint {
        #[command(flatten)]
        #[serde(flatten)]
        worker: Worker,
        #[arg(long)]
        note: String,
    },
    /// Renew the current attempt's task lease.
    Renew {
        #[command(flatten)]
        #[serde(flatten)]
        worker: Worker,
    },
    /// Return the stage to its queue while retaining all checkpoints.
    Release {
        #[command(flatten)]
        #[serde(flatten)]
        worker: Worker,
    },
    /// Publish this revision for a different agent with the tester role.
    Submit {
        #[command(flatten)]
        #[serde(flatten)]
        worker: Worker,
        #[arg(long)]
        revision: String,
        #[arg(long)]
        summary: String,
    },
    /// Record the tester's report. The store computes the verdict.
    Verify {
        #[command(flatten)]
        #[serde(flatten)]
        worker: Worker,
        #[command(flatten)]
        #[serde(flatten)]
        report: Report,
    },
    /// Start a fresh development cycle after successful verification.
    Reopen,
    /// Return a stale or untestable candidate to development with a reason.
    Reject {
        #[command(flatten)]
        #[serde(flatten)]
        worker: Worker,
        #[arg(long)]
        reason: String,
    },
}

fn reject(message: &str) -> StoreError {
    StoreError::Workflow(message.to_owned())
}

fn required(text: &str, name: &str) -> Result<()> {
    if text.trim().is_empty() {
        return Err(reject(&format!("{name} must not be empty")));
    }
    Ok(())
}

impl Workflow {
    fn check_checkout(&self, current: Option<&workspace::Snapshot>) -> Result<()> {
        let submitted = self
            .attempts
            .iter()
            .rev()
            .find(|a| a.outcome == Some(Outcome::Submitted))
            .and_then(|a| a.evidence.as_ref());
        let valid = match (submitted, current) {
            (Some(before), Some(now)) => before.matches(now),
            (Some(_), None) => false,
            // An external submission may predate this tester's Git binding.
            (None, Some(now)) => {
                !now.dirty
                    && self
                        .candidate
                        .as_ref()
                        .is_some_and(|c| c.revision == now.revision)
            }
            (None, None) => true,
        };
        if !valid {
            return Err(reject(
                "submitted Git revision or artifacts changed. Restore the linked clean checkout or use workflow reject",
            ));
        }
        Ok(())
    }

    pub(super) fn permits(&self, agent: &str, role: WorkType) -> bool {
        role != WorkType::Testing
            || self
                .candidate
                .as_ref()
                .is_some_and(|c| c.developer != agent)
    }

    pub(super) fn close(&mut self, outcome: Outcome, ts: &str) {
        if let Some(last) = self.attempts.last_mut().filter(|a| a.outcome.is_none()) {
            last.outcome = Some(outcome);
            last.ended_at = Some(ts.to_owned());
        }
    }

    pub(super) fn begin(
        &mut self,
        agent: &str,
        session: &str,
        work_type: WorkType,
        ts: &str,
        ttl: u64,
    ) {
        self.close(Outcome::Expired, ts);
        self.attempts.push(Attempt {
            id: self.attempts.len() as u64 + 1,
            agent: agent.into(),
            session: session.into(),
            work_type,
            started_at: ts.into(),
            ttl: Some(ttl),
            ended_at: None,
            outcome: None,
            revision: self.candidate.as_ref().map(|c| c.revision.clone()),
            report: None,
            captured_by_cli: false,
            check_duration_ms: None,
            from_team: false,
            evidence: None,
            usage: vec![],
            progress: Default::default(),
            intent: None,
            checkpoints: Vec::new(),
        });
    }
}

/// Start on an in-memory card. The caller owns the project lock and save.
pub(super) fn start(task: &mut Task, expected: String) -> Result<()> {
    required(&expected, "expected")?;
    check_text_bytes("expected", &expected, MAX_COMMENT_BYTES)?;
    if task.workflow.is_some()
        || task.claimed_by.is_some()
        || !matches!(task.status, Status::Backlog | Status::Pending)
    {
        return Err(reject(
            "start requires an unclaimed backlog or pending card without a workflow",
        ));
    }
    if !matches!(task.work_type, WorkType::General | WorkType::Development) {
        return Err(reject("start requires a general or development task"));
    }
    task.workflow = Some(Workflow {
        expected,
        candidate: None,
        attempts: Vec::new(),
    });
    queue(task, WorkType::Development);
    Ok(())
}

fn queue(task: &mut Task, stage: WorkType) {
    task.work_type = stage;
    task.status = Status::Pending;
    task.owner = None;
    task.claimed_by = None;
    task.claimed_at = None;
    task.lease_until = None;
    task.human_accepted = false;
}

/// Kept in memory only. An unbound local command is still distinct from an
/// external report, and a local path must never enter shared workflow data.
#[derive(Debug)]
pub struct LocalCheck {
    start: Option<(PathBuf, workspace::Snapshot)>,
    duration_ms: Option<u64>,
}

impl LocalCheck {
    pub fn timed(mut self, elapsed: std::time::Duration) -> Self {
        self.duration_ms = elapsed.as_millis().try_into().ok();
        self
    }

    pub fn root(&self) -> Option<&Path> {
        self.start.as_ref().map(|(root, _)| root.as_path())
    }

    fn unchanged(&self, current: Option<&(PathBuf, workspace::Snapshot)>) -> bool {
        match (&self.start, current) {
            (None, None) => true,
            (Some((root, before)), Some((path, after))) => root == path && before.matches(after),
            _ => false,
        }
    }
}

impl Store {
    pub(super) fn validate_workflow_worker(
        &self,
        dir: &Path,
        project: &str,
        task: &Task,
        worker: &Worker,
        ts: &str,
    ) -> Result<()> {
        if task.claimed_by.as_deref() != Some(&worker.agent)
            || lease_expired(task, ts)
            || task.status != Status::InProgress
        {
            return Err(reject("workflow action requires a live task claim"));
        }
        let flow = task.workflow.as_ref().ok_or_else(|| {
            reject(
                "this task has no verified workflow. For a regular handoff, run checks separately and report via agent work. The run-check command requires a submitted revision and an independent tester.",
            )
        })?;
        let attempt = flow.attempts.last();
        if !attempt.is_some_and(|a| {
            a.id == worker.attempt
                && a.agent == worker.agent
                && a.session == worker.session
                && a.outcome.is_none()
        }) {
            return Err(reject("stale workflow attempt"));
        }
        let agents = self.load_agents(dir, project)?;
        let valid = agents.agents.iter().any(|a| {
            a.agent_id == worker.agent
                && a.session_id == worker.session
                && !registration_expired(a, ts)
                && a.roles
                    .iter()
                    .any(|r| allowed_claimant_roles(task.work_type).contains(&r.as_str()))
        });
        if !valid {
            return Err(reject(
                "the attempt requires its registered session and role",
            ));
        }
        Ok(())
    }

    /// Check eligibility before running a local command. Committing its report revalidates the lease.
    pub fn check_candidate(
        &self,
        project: &str,
        id: u64,
        worker: &Worker,
        revision: &str,
    ) -> Result<LocalCheck> {
        let dir = self.project_dir(project)?;
        let data = self.load_tasks(&dir, project)?;
        let task = data
            .tasks
            .iter()
            .find(|task| task.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.into()))?;
        self.validate_workflow_worker(&dir, project, task, worker, &now())?;
        // A dependency can reopen after the tester claimed the card. Check
        // here to avoid wasting a run, then check again under the write lock.
        if !blockers_done(&data.tasks, task) {
            return Err(reject("task dependencies have reopened"));
        }
        let candidate = task
            .workflow
            .as_ref()
            .and_then(|flow| flow.candidate.as_ref());
        if task.work_type != WorkType::Testing
            || candidate.map(|c| c.revision.as_str()) != Some(revision)
        {
            return Err(reject(
                "a testing attempt on the submitted revision is required",
            ));
        }
        let start = self.checkout_snapshot(project)?;
        task.workflow
            .as_ref()
            .expect("checked above")
            .check_checkout(start.as_ref().map(|(_, snapshot)| snapshot))?;
        Ok(LocalCheck {
            start,
            duration_ms: None,
        })
    }

    pub fn task_workflow(
        &self,
        project: &str,
        id: u64,
        action: WorkflowAction,
    ) -> Result<TaskView> {
        self.apply_workflow(project, id, action, None)
    }

    pub fn record_local_check(
        &self,
        project: &str,
        id: u64,
        worker: Worker,
        report: Report,
        check: LocalCheck,
    ) -> Result<TaskView> {
        self.apply_workflow(
            project,
            id,
            WorkflowAction::Verify { worker, report },
            Some(check),
        )
    }

    fn apply_workflow(
        &self,
        project: &str,
        id: u64,
        action: WorkflowAction,
        local_check: Option<LocalCheck>,
    ) -> Result<TaskView> {
        let dir = self.project_dir(project)?;
        let snapshot = if matches!(
            &action,
            WorkflowAction::Submit { .. } | WorkflowAction::Verify { .. }
        ) {
            let current = self.checkout_snapshot(project)?;
            if let Some(check) = &local_check
                && !check.unchanged(current.as_ref())
            {
                return Err(reject(
                    "checkout binding, Git revision or artifacts changed during run-check",
                ));
            }
            current.map(|(_, snapshot)| snapshot)
        } else {
            None
        };
        let lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        if matches!(
            &action,
            WorkflowAction::Submit { .. } | WorkflowAction::Verify { .. }
        ) && data
            .tasks
            .iter()
            .find(|t| t.id == id)
            .is_some_and(|t| !blockers_done(&data.tasks, t))
        {
            return Err(reject("task dependencies have reopened"));
        }
        let task = data
            .tasks
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.into()))?;
        let ts = now();
        let mut completed_now = false;
        match action {
            WorkflowAction::Start { expected } => start(task, expected)?,
            WorkflowAction::Reopen => {
                if task.status != Status::Completed {
                    return Err(reject("reopen requires a completed task"));
                }
                task.workflow
                    .as_mut()
                    .ok_or_else(|| reject("no workflow"))?
                    .candidate = None;
                queue(task, WorkType::Development);
            }
            action => {
                let worker = match &action {
                    WorkflowAction::Checkpoint { worker, .. }
                    | WorkflowAction::Renew { worker }
                    | WorkflowAction::Release { worker }
                    | WorkflowAction::Reject { worker, .. }
                    | WorkflowAction::Submit { worker, .. }
                    | WorkflowAction::Verify { worker, .. } => worker,
                    _ => unreachable!(),
                };
                self.validate_workflow_worker(&dir, project, task, worker, &ts)?;
                let flow = task.workflow.as_mut().expect("validated workflow");
                if matches!(&action, WorkflowAction::Verify { .. }) {
                    flow.check_checkout(snapshot.as_ref())?;
                    if local_check.is_none() && flow.attempts.iter().any(|a| a.from_team) {
                        return Err(reject("independent submission requires task run-check"));
                    }
                }
                let attempt = flow.attempts.last_mut().expect("validated attempt");
                match action {
                    WorkflowAction::Checkpoint { note, .. } => {
                        required(&note, "note")?;
                        // #112: operator checkpoints carry the same cap as agent ones (#108).
                        check_text_bytes("checkpoint note", &note, MAX_COMMENT_BYTES)?;
                        if !attempt
                            .checkpoints
                            .last()
                            .is_some_and(|p| p.trim() == note.trim())
                        {
                            attempt.progress.checkpoint(
                                attempt.checkpoints.len() + 1,
                                attempt.usage.len(),
                                &ts,
                            );
                        }
                        if attempt.checkpoints.last() != Some(&note) {
                            attempt.checkpoints.push(note);
                            attempt.renew(&mut task.lease_until, &ts)?;
                        }
                    }
                    WorkflowAction::Renew { .. } => {
                        attempt.renew(&mut task.lease_until, &ts)?;
                    }
                    WorkflowAction::Release { .. } => {
                        flow.close(Outcome::Released, &ts);
                        queue(task, task.work_type);
                    }
                    WorkflowAction::Reject { reason, .. } => {
                        required(&reason, "reason")?;
                        // #112: the reason is retained in checkpoints; comment-sized cap.
                        check_text_bytes("reject reason", &reason, MAX_COMMENT_BYTES)?;
                        if task.work_type != WorkType::Testing {
                            return Err(reject("reject requires a testing attempt"));
                        }
                        attempt.checkpoints.push(reason);
                        flow.close(Outcome::Failed, &ts);
                        flow.candidate = None;
                        queue(task, WorkType::Development);
                    }
                    WorkflowAction::Submit {
                        revision,
                        summary,
                        worker,
                    } => {
                        if task.work_type != WorkType::Development {
                            return Err(reject("submit requires a development attempt"));
                        }
                        required(&revision, "revision")?;
                        required(&summary, "summary")?;
                        // #112: the summary becomes the task result; same cap as #98/#108.
                        check_text_bytes("result", &summary, MAX_TASK_TEXT_BYTES)?;
                        if snapshot
                            .as_ref()
                            .is_some_and(|s| s.dirty || s.revision != revision)
                            || (snapshot.is_none()
                                && flow.attempts.first().is_some_and(|a| a.from_team))
                        {
                            return Err(reject(
                                "submit the clean linked checkout with its full Git revision",
                            ));
                        }
                        let attempt = flow.attempts.last_mut().expect("validated attempt");
                        attempt.evidence = snapshot;
                        attempt.revision = Some(revision.clone());
                        attempt.checkpoints.push(summary.clone());
                        flow.candidate = Some(Candidate {
                            revision,
                            developer: worker.agent,
                        });
                        flow.close(Outcome::Submitted, &ts);
                        task.result = summary;
                        queue(task, WorkType::Testing);
                    }
                    WorkflowAction::Verify { report, .. } => {
                        if task.work_type != WorkType::Testing {
                            return Err(reject("verify requires a testing attempt"));
                        }
                        required(&report.check, "check")?;
                        // #112: bound the stored report; observed matches the run-check output cap.
                        check_text_bytes("check", &report.check, MAX_COMMENT_BYTES)?;
                        check_text_bytes("observed", &report.observed, MAX_CHECK_OUTPUT_BYTES)?;
                        if flow.candidate.as_ref().map(|c| &c.revision) != Some(&report.revision) {
                            return Err(reject(
                                "tested revision differs from the submitted revision",
                            ));
                        }
                        let passed = report.passes(&flow.expected);
                        attempt.captured_by_cli = local_check.is_some();
                        attempt.check_duration_ms = local_check.and_then(|check| check.duration_ms);
                        attempt.evidence = snapshot;
                        attempt.report = Some(report);
                        flow.close(
                            if passed {
                                Outcome::Passed
                            } else {
                                Outcome::Failed
                            },
                            &ts,
                        );
                        if passed {
                            queue(task, WorkType::Acceptance);
                            task.status = Status::Completed;
                            super::clear_claim_if_finished(task);
                            completed_now = true;
                        } else {
                            flow.candidate = None;
                            queue(task, WorkType::Development);
                        }
                    }
                    _ => unreachable!(),
                }
            }
        }
        task.updated_at = ts.clone();
        let result = task.clone();
        // #80: a passed verification closes the cycle — the next instance lands in the same write.
        let spawned = if completed_now {
            let idx = data
                .tasks
                .iter()
                .position(|t| t.id == id)
                .expect("task was found above");
            super::spawn_next_instance(&mut data, idx, &ts)
        } else {
            None
        };
        super::project_work::save(&dir, &mut data)?;
        let view = self.view(&data, &result);
        if let Some(next_id) = spawned {
            drop(lock);
            self.journal_append(
                project,
                &super::recurring_journal_entry(result.repeat, id, next_id),
                None,
            )?;
        }
        Ok(view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verified_lease_keeps_bounds_and_legacy_deadlines() {
        let ts = "2026-01-01T00:00:00Z";
        let mut flow = Workflow {
            expected: "ok".into(),
            candidate: None,
            attempts: vec![],
        };
        for (ttl, expected) in [
            (60, "2026-01-01T00:01:00Z"),
            (86400, "2026-01-02T00:00:00Z"),
        ] {
            flow.begin("dev", "s", WorkType::Development, ts, ttl);
            let mut until = None;
            let attempt = flow.attempts.last().unwrap();
            assert_eq!(attempt.renew(&mut until, ts).unwrap(), ttl);
            assert_eq!(until.as_deref(), Some(expected));
        }
        let mut old = serde_json::to_value(flow.attempts.last().unwrap()).unwrap();
        old.as_object_mut().unwrap().remove("ttl");
        let mut attempt: Attempt = serde_json::from_value(old).unwrap();
        let original = Some("2026-01-01T04:00:00Z".to_owned());
        let mut until = original.clone();
        assert_eq!(attempt.renew(&mut until, ts).unwrap(), 600);
        assert_eq!(until, original);
        attempt.renew(&mut until, "2026-01-01T03:59:00Z").unwrap();
        assert_eq!(until.as_deref(), Some("2026-01-01T04:09:00Z"));

        for invalid in [59, 86401, u64::MAX] {
            attempt.ttl = Some(invalid);
            assert!(attempt.renew(&mut until, ts).is_err());
            assert_eq!(until.as_deref(), Some("2026-01-01T04:09:00Z"));
        }
    }

    #[test]
    fn local_check_requires_the_same_binding_even_for_identical_commits() {
        let snapshot = workspace::Snapshot {
            revision: "revision".into(),
            dirty: false,
            artifacts: vec![],
            missing: vec![],
            at: now(),
            build_at: None,
        };
        let initial = (PathBuf::from("initial"), snapshot.clone());
        let other = (PathBuf::from("other"), snapshot);
        let unbound = LocalCheck {
            start: None,
            duration_ms: None,
        };
        assert!(unbound.unchanged(None));
        assert!(!unbound.unchanged(Some(&initial)));
        let check = LocalCheck {
            start: Some(initial.clone()),
            duration_ms: None,
        };
        assert!(check.unchanged(Some(&initial)));
        assert!(!check.unchanged(None));
        assert!(!check.unchanged(Some(&other)));
        let mut modified = initial;
        modified.1.missing.push("output.bin".into());
        assert!(!check.unchanged(Some(&modified)));
    }
}
