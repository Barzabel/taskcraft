//! Advisory signals from the current attempt or consecutive returns to the queue.
//! Neither a lease renewal nor the passage of time is evidence of progress.
use super::*;

#[cfg(test)]
mod tests;

/// Start indices in two independently appended lists. A known zero call index
/// differs from an old record with no ordering information across those lists.
#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(in crate::store) struct Boundary {
    notes: usize,
    calls: Option<usize>,
    // Unlike the advisory counters these facts survive a wait/resume cycle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) last_checkpoint: Option<CheckpointMark>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) last_call_recorded_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct CheckpointMark {
    note_number: usize,
    at: String,
}

impl Boundary {
    pub(in crate::store) fn is_empty(&self) -> bool {
        self.notes == 0
            && self.calls.is_none()
            && self.last_checkpoint.is_none()
            && self.last_call_recorded_at.is_none()
    }

    pub(in crate::store) fn reset(&mut self, notes: usize, calls: usize) {
        self.notes = notes;
        self.calls = Some(calls);
    }

    pub(in crate::store) fn checkpoint(&mut self, notes: usize, calls: usize, ts: &str) {
        self.last_checkpoint = Some(CheckpointMark {
            note_number: notes,
            at: ts.into(),
        });
        // Include the first note of the new run, but none of the earlier calls.
        self.reset(notes.saturating_sub(1), calls);
    }

    pub(super) fn before_call(&mut self, has_notes: bool, calls: usize, ts: &str) {
        self.last_call_recorded_at = Some(ts.into());
        // Legacy notes and usage arrays have no relative order. Only count
        // calls seen after loading them, leaving replayed receipts untouched.
        if has_notes && self.calls.is_none() {
            self.calls = Some(calls);
        }
    }

    fn active(
        &self,
        attempt: u64,
        notes: &[String],
        calls: &[Usage],
        verified: bool,
    ) -> Option<Value> {
        let recent = notes.get(self.notes..)?;
        if !verified && let Some(last) = recent.last() {
            let text = last.trim();
            let count = recent.iter().rev().take_while(|s| s.trim() == text).count();
            if !text.is_empty() && count >= 3 {
                return Some(signal("repeated_checkpoint", count, attempt));
            }
        }
        let start = self.calls.or_else(|| notes.is_empty().then_some(0))?;
        // stats::record de-duplicates event IDs within this attempt.
        let tail = calls
            .get(start..)?
            .iter()
            .rev()
            .take_while(|c| !c.recovered_reservation());
        let failures = tail.clone().take_while(|c| c.failed).count();
        if failures >= 3 {
            return Some(signal("failed_calls", failures, attempt));
        }
        // Successful requests may also leave nothing a second worker can
        // recover. Ask for a checkpoint, without classifying the work as failed.
        let count = tail.count();
        (count >= 6).then(|| signal("calls_without_checkpoint", count, attempt))
    }
}

pub(in crate::store) fn resume(t: &mut Task, history: &mut History) {
    if let Some(flow) = &mut t.workflow {
        if let Some(a) = flow.attempts.last_mut().filter(|a| a.outcome.is_none()) {
            a.progress.reset(a.checkpoints.len(), a.usage.len());
        }
    } else if let Some(a) = history
        .get_mut(&t.id)
        .and_then(|h| h.last_mut())
        .filter(|a| a.matches_claim(t))
    {
        a.progress.reset(a.notes.len(), a.usage.len());
    }
}

pub(super) fn label(alert: &Value) -> &'static str {
    match alert["kind"].as_str() {
        Some("repeated_checkpoint") => "Одинаковые заметки",
        Some("failed_calls") => "Ошибки вызовов подряд",
        Some("calls_without_checkpoint") => "Вызовы без новой заметки",
        Some("repeated_release") => "Возвраты с одной причиной",
        Some("repeated_check") => "Повторные отказы на той же ревизии",
        _ => "Повторы",
    }
}

fn signal(kind: &str, count: usize, attempt: u64) -> Value {
    json!({"kind":kind,"count":count,"attempt":attempt})
}

fn repeated_release(history: &[Assignment], role: WorkType) -> Option<Value> {
    let last = history.last()?;
    let reason = last.notes.last()?.trim();
    if reason.is_empty() {
        return None;
    }
    // Release appends its reason. Any earlier checkpoint in this assignment
    // breaks the sequence, even if that checkpoint has the very same text.
    let count = history
        .iter()
        .rev()
        .take_while(|a| {
            a.work_type == role
                && a.outcome.as_deref() == Some("released")
                && a.runner_call.is_none()
                && a.report_recovery.is_none()
                && matches!(a.notes.as_slice(), [note] if note.trim() == reason)
        })
        .count();
    (count >= 3).then(|| signal("repeated_release", count, last.number))
}

fn repeated_check(flow: &Workflow) -> Option<Value> {
    use workflow::Outcome;
    let last = flow.attempts.last()?;
    let report = last.report.as_ref()?;
    if report.revision.trim().is_empty() || report.check.trim().is_empty() {
        return None;
    }
    // Reject without a measured result, a new candidate, or a different
    // observation breaks the sequence. The from_team bridge is one submission.
    let count = flow
        .attempts
        .rchunks_exact(2)
        .take_while(|pair| {
            let submit = &pair[0];
            let check = &pair[1];
            submit.outcome == Some(Outcome::Submitted)
                && submit.work_type == WorkType::Development
                && submit.revision.as_ref() == Some(&report.revision)
                && check.work_type == WorkType::Testing
                && check.outcome == Some(Outcome::Failed)
                && check.report.as_ref() == Some(report)
        })
        .count();
    (count >= 2).then(|| signal("repeated_check", count, last.id))
}

/// Board polling can skip the registry and placement checks when no run
/// could possibly have reached a threshold.
pub(in crate::store) fn candidate(data: &TasksFile, t: &Task) -> bool {
    let history = data.work.assignments.get(&t.id);
    match (t.status, &t.workflow) {
        (Status::InProgress, Some(flow)) => {
            flow.attempts.last().is_some_and(|a| a.usage.len() >= 3)
        }
        (Status::InProgress, None) => history
            .and_then(|h| h.last())
            .is_some_and(|a| a.notes.len() >= 3 || a.usage.len() >= 3),
        (Status::Pending, Some(flow)) => flow.attempts.len() >= 4,
        (Status::Pending, None) => history.is_some_and(|h| h.len() >= 3),
        _ => false,
    }
}

pub(super) fn alert(
    data: &TasksFile,
    task: &Task,
    ts: &str,
    place: &Placement<'_>,
) -> Option<Value> {
    let history = data
        .work
        .assignments
        .get(&task.id)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if !matches!(place.reason, Reason::Working | Reason::Ready)
        || !place.blockers.is_empty()
        || history.last().is_some_and(|a| {
            a.runner_call.is_some()
                || a.report_recovery
                    .as_ref()
                    .is_some_and(reports::ReportRecovery::pending)
        })
        || project_work::critical::current_wait(data, task, ts).is_some()
        || project_work::critical::awaiting_input(data, task)
        || coordination::current(data, task, ts).is_some_and(|i| i.help_role.is_some())
    {
        return None;
    }
    match place.reason {
        // Placement already checks registration and session identity. Also
        // require the open attempt to belong to this claim and stage.
        Reason::Working if !lease_expired(task, ts) => {
            presence::claim_session(data, task)?;
            if let Some(flow) = &task.workflow {
                let a = flow.attempts.last()?;
                a.progress.active(a.id, &a.checkpoints, &a.usage, true)
            } else {
                let a = history.last()?;
                a.progress.active(a.number, &a.notes, &a.usage, false)
            }
        }
        Reason::Ready if task.status == Status::Pending => match &task.workflow {
            Some(flow) if task.work_type == WorkType::Development => repeated_check(flow),
            Some(_) => None,
            None if history.len() >= 3 => {
                let n = project_work::critical::release_window(data, task);
                repeated_release(&history[history.len().saturating_sub(n)..], task.work_type)
            }
            None => None,
        },
        _ => None,
    }
}
