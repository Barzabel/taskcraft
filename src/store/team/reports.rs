//! Local manager review of a complete answer stranded by a client failure.
//! The report is evidence only. It never supplies authority, a revision or a price.
use super::*;
use std::io::Read;

#[cfg(test)]
mod tests;

const MAX_REPORT_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    Done,
    Blocked,
    Failed,
}

impl RunOutcome {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            RunOutcome::Done => "done",
            RunOutcome::Blocked => "blocked",
            RunOutcome::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunReport {
    pub outcome: RunOutcome,
    pub summary: String,
    #[serde(default, deserialize_with = "report_lines")]
    pub checks: Vec<String>,
    #[serde(default, deserialize_with = "report_lines")]
    pub risks: Vec<String>,
}

// Some clients return structured checks instead of strings. Preserve these as
// quoted evidence, without losing a blocked/failed verdict or interpreting a command.
fn report_lines<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<String>, D::Error> {
    Vec::<serde_json::Value>::deserialize(deserializer)?
        .into_iter()
        .map(|value| match value {
            serde_json::Value::String(line) => Ok(line),
            serde_json::Value::Object(_) => Ok(value.to_string()),
            _ => Err(serde::de::Error::custom("expected text or a check object")),
        })
        .collect()
}

impl RunReport {
    pub(crate) fn recoverable(&self) -> bool {
        self.outcome == RunOutcome::Done
            && !self.summary.trim().is_empty()
            && serde_json::to_vec(self).is_ok_and(|bytes| bytes.len() <= MAX_REPORT_BYTES)
    }

    // The path comes only from the local operator, never from a task or model.
    fn from_file(path: &Path) -> Result<Self> {
        if !path.is_file() {
            return Err(conflict("expected a report file"));
        }
        Self::read_saved(fs::File::open(path)?)
    }

    pub(crate) fn read_saved(reader: impl Read) -> Result<Self> {
        let invalid = || conflict("expected a complete done report (up to 64 KiB)");
        let mut bytes = Vec::new();
        reader
            .take(MAX_REPORT_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_REPORT_BYTES
            || bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{')
        {
            return Err(invalid());
        }
        let report: Self = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        report.recoverable().then_some(report).ok_or_else(invalid)
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReportSource {
    InterruptedJson,
    InterruptedStream,
    Adapter,
    OperatorFile,
    RecoveredStream,
    RecoveredAdapter,
}

pub(super) fn runner_id(id: &str) -> bool {
    id.strip_prefix("runner-").is_some_and(|n| {
        !n.starts_with('0') && n.bytes().all(|b| b.is_ascii_digit()) && n.parse::<usize>().is_ok()
    })
}

pub(super) fn block(task: &mut Task, assignment: &mut Assignment, ts: &str) {
    assignment.runner_call = None;
    assignment.outcome = Some("released".into());
    // A delayed recovery scan cannot turn an expired lease into working time.
    assignment.ended_at = Some(
        task.lease_until
            .as_deref()
            .map_or(ts, |end| end.min(ts))
            .into(),
    );
    task.status = Status::Blocked;
    task.updated_at = ts.into();
    task.claimed_by = None;
    task.claimed_at = None;
    task.lease_until = None;
}

#[derive(Debug, Serialize, Deserialize)]
struct Decision {
    manager: String,
    at: String,
    sha256: String,
    confirmed: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct ReportRecovery {
    event_id: String,
    source: ReportSource,
    // Discard drops the text. Only the explicit projection below is public.
    #[serde(skip_serializing_if = "Option::is_none")]
    report: Option<RunReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    decision: Option<Decision>,
}

impl ReportRecovery {
    pub(super) fn pending(&self) -> bool {
        self.decision.is_none()
    }

    pub(super) fn new(event_id: String, source: ReportSource, report: RunReport) -> Self {
        Self {
            event_id,
            source,
            report: Some(report),
            decision: None,
        }
    }

    pub(super) fn public_view(&self, details: bool) -> Value {
        let mut view = json!({"state":"pending", "event_id": self.event_id, "source": self.source});
        if let Some(d) = &self.decision {
            view["state"] = if d.confirmed {
                "confirmed"
            } else {
                "discarded"
            }
            .into();
            view["manager"] = json!(d.manager);
            view["decided_at"] = json!(d.at);
            if d.confirmed && details {
                view["report"] = json!(self.report);
            }
        }
        view
    }

    pub(super) fn evidence(&self) -> Option<(&str, String)> {
        let d = self.decision.as_ref().filter(|d| d.confirmed)?;
        let report = self.report.as_ref()?;
        let mut text = report.summary.clone();
        for (label, lines) in [("Проверки", &report.checks), ("Риски", &report.risks)]
        {
            for line in lines {
                text.push_str(&format!("\n{label} · {line}"));
            }
        }
        Some((&d.manager, text))
    }
}

#[derive(clap::Args)]
pub(crate) struct Review {
    /// Active manager registered by this local account, distinct from the worker.
    #[arg(long)]
    manager: String,
    #[arg(long)]
    id: u64,
    #[arg(long)]
    attempt: u64,
    /// Last interrupted or recovered runner call within this assignment (e.g. runner-1).
    #[arg(long)]
    event_id: String,
    /// Explicitly supply an unverified JSON report saved by a local relay.
    #[arg(long, conflicts_with = "discard")]
    from_file: Option<PathBuf>,
    /// Add the exact preview to history as untrusted evidence. Does not finish the task.
    #[arg(long, value_name = "SHA256", conflicts_with = "discard")]
    confirm: Option<String>,
    /// Erase a captured draft, retaining the decision for audit.
    #[arg(long, value_name = "SHA256")]
    discard: Option<String>,
}

impl Store {
    pub(super) fn review_manager<'a>(
        &self,
        project: &str,
        manager: &str,
        agents: &'a AgentsFile,
        ts: &str,
    ) -> Result<&'a AgentRegistration> {
        let reg = self.local_from_registry(project, manager, agents)?;
        if reg.state != AgentState::Active
            || registration_expired(reg, ts)
            || !reg.roles.iter().any(|r| r == "manager")
        {
            return Err(conflict("report review requires an active local manager"));
        }
        Ok(reg)
    }

    pub(crate) fn recover_report(&self, project: &str, review: Review) -> Result<Value> {
        let Review {
            manager,
            id,
            attempt,
            event_id,
            from_file,
            confirm,
            discard,
        } = review;
        validate_agent(&manager)?;
        let supplied = from_file.as_deref().map(RunReport::from_file).transpose()?;
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let agents = self.load_agents(&dir, project)?;
        let ts = now();
        let reg = self.review_manager(project, &manager, &agents, &ts)?;

        let stale = || {
            conflict(
                "expected the latest released attempt and its last failed or recovered runner call",
            )
        };
        let task = data
            .tasks
            .iter()
            .find(|t| t.id == id && t.status != Status::Deleted)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.into()))?;
        let a = data
            .work
            .assignments
            .get_mut(&id)
            .and_then(|items| items.last_mut())
            .filter(|a| {
                a.number == attempt
                    && a.outcome.as_deref() == Some("released")
                    && a.work_type == task.work_type
                    && task.workflow.is_none()
                    && matches!(task.status, Status::Pending | Status::Blocked)
                    && task.claimed_by.is_none()
                    && !task.human_accepted
            })
            .ok_or_else(stale)?;
        if a.agent == manager || a.session == reg.session_id {
            return Err(conflict(
                "report review requires a different manager and session",
            ));
        }
        // The model result can have been accounted for successfully just
        // before a parent crash. Only a matching captured call allows that
        // success here. An operator file still needs a failed event.
        let recovered = a.report_recovery.as_ref().is_some_and(|r| {
            r.event_id == event_id
                && matches!(
                    r.source,
                    ReportSource::RecoveredStream | ReportSource::RecoveredAdapter
                )
        });
        let event = a
            .usage
            .last()
            .filter(|u| u.event_id == event_id && (u.failed || recovered) && runner_id(&event_id))
            .ok_or_else(stale)?;

        let approve = confirm.is_some();
        let key = confirm.or(discard);
        let candidate = match &a.report_recovery {
            Some(saved) => {
                if saved.event_id != event_id
                    || (saved.source != ReportSource::OperatorFile
                        && task.status != Status::Blocked)
                {
                    return Err(stale());
                }
                if let Some(report) = supplied
                    && (saved.source != ReportSource::OperatorFile
                        || saved.report.as_ref() != Some(&report))
                {
                    return Err(conflict("cannot replace a recorded report"));
                }
                if let Some(d) = &saved.decision {
                    if let Some(k) = key
                        && (k != d.sha256 || d.confirmed != approve || d.manager != manager)
                    {
                        return Err(conflict("report already decided"));
                    }
                    return Ok(saved.public_view(true));
                }
                saved
            }
            None => &ReportRecovery::new(
                event_id.clone(),
                ReportSource::OperatorFile,
                supplied.ok_or_else(|| conflict("no captured report for this call"))?,
            ),
        };
        let report = candidate
            .report
            .as_ref()
            .filter(|r| r.recoverable())
            .ok_or_else(|| conflict("no valid report to review"))?;
        // Bind the preview to the actual task contents, both identities and the exact
        // call. A re-registration or any intervening task edit requires a fresh preview.
        let bytes = serde_json::to_vec(&(
            "taskcraft-report-v1",
            project,
            task,
            a.number,
            &a.agent,
            &a.session,
            event,
            &manager,
            &reg.session_id,
            &reg.registered_at,
            candidate.source,
            report,
        ))
        .map_err(|_| conflict("cannot encode report preview"))?;
        let sha256 = crate::sha256::hex(&bytes);
        let Some(key) = key else {
            return Ok(json!({
                "state":"pending", "project":project, "id":id, "subject":task.subject,
                "attempt":attempt, "agent":a.agent, "manager":manager, "event_id":event_id,
                "model":event.model, "cost_microusd":event.cost_microusd,
                "source":candidate.source, "report":report, "sha256":sha256, "trusted":false,
            }));
        };
        if key != sha256 {
            return Err(conflict("report or context changed; preview again"));
        }
        let saved = ReportRecovery {
            event_id,
            source: candidate.source,
            report: approve.then(|| report.clone()),
            decision: Some(Decision {
                manager,
                at: ts,
                sha256,
                confirmed: approve,
            }),
        };
        let receipt = saved.public_view(true);
        a.report_recovery = Some(saved);
        project_work::save(&dir, &mut data)?;
        Ok(receipt)
    }
}
