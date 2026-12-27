//! A projection of one saved project. Never expand attachments, read a
//! checkout or execute checks while listing the children of a plan.
use super::*;
use std::collections::BTreeSet;
use workflow::Outcome;

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Check {
    None,
    Development,
    AwaitingTest,
    PreviousReport,
    ChangesRequested,
    Inconsistent,
    Passed,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    Cli,
    External,
}

fn verification(task: &Task) -> (Check, Option<Source>) {
    let Some(flow) = &task.workflow else {
        return (Check::None, None);
    };
    if flow.expected.trim().is_empty() {
        return (Check::Inconsistent, None);
    }
    if flow.candidate.is_none() {
        // A reopened task retains its previous reports. A new development
        // lease or an expired attempt doesn't turn them into current checks.
        let last_test = flow
            .attempts
            .iter()
            .rev()
            .find(|a| matches!(a.outcome, Some(Outcome::Failed | Outcome::Passed)));
        let check = if task.status == Status::Completed || task.work_type != WorkType::Development {
            Check::Inconsistent
        } else if last_test.is_some_and(|a| a.outcome == Some(Outcome::Failed)) {
            Check::ChangesRequested
        } else if last_test.is_some_and(|a| a.report.is_some()) {
            Check::PreviousReport
        } else {
            Check::Development
        };
        return (check, None);
    }
    let evidence = flow.check_evidence();
    if evidence.current
        && let Some(report) = evidence.latest_report
        && report.outcome == Some(Outcome::Passed)
        && task.status == Status::Completed
        && task.work_type == WorkType::Acceptance
    {
        let source = if report.captured_by_cli {
            Source::Cli
        } else {
            Source::External
        };
        return (Check::Passed, Some(source));
    }
    let check = if evidence.submission.is_none()
        || task.status == Status::Completed
        || task.work_type != WorkType::Testing
    {
        Check::Inconsistent
    } else if evidence.previous {
        Check::PreviousReport
    } else if evidence.latest_report.is_none() {
        Check::AwaitingTest
    } else {
        Check::Inconsistent
    };
    (check, None)
}

#[derive(Debug, Serialize)]
pub(in crate::store) struct Signals {
    check: Check,
    #[serde(skip_serializing_if = "Option::is_none")]
    check_source: Option<Source>,
    blockers: Vec<u64>,
    blocked: bool,
    needs_attention: bool,
}

fn children(data: &TasksFile, parent: Option<u64>) -> impl Iterator<Item = (&Task, Signals)> {
    // Missing IDs remain unresolved. Keep deleted tasks in this index even
    // though neither the board nor the review lists them as children.
    let resolved: BTreeSet<_> = data
        .tasks
        .iter()
        .filter(|t| t.status.resolves_dependency())
        .map(|t| t.id)
        .collect();
    data.tasks.iter().filter_map(move |task| {
        let parent_id = data.work.parents.get(&task.id)?;
        if task.status == Status::Deleted || parent.is_some_and(|id| id != *parent_id) {
            return None;
        }
        let (check, check_source) = verification(task);
        let mut blockers: Vec<_> = task
            .blocked_by
            .iter()
            .copied()
            .filter(|id| !resolved.contains(id))
            .collect();
        blockers.sort_unstable();
        blockers.dedup();
        let blocked = task.status == Status::Blocked || !blockers.is_empty();
        let needs_attention = blocked
            || task.status == Status::Review
            || (!task.human_accepted
                && (task.status == Status::Completed
                    || (task.work_type == WorkType::Acceptance
                        && matches!(task.status, Status::Pending | Status::InProgress))))
            || matches!(
                check,
                Check::PreviousReport | Check::ChangesRequested | Check::Inconsistent
            );
        Some((
            task,
            Signals {
                check,
                check_source,
                blockers,
                blocked,
                needs_attention,
            },
        ))
    })
}

pub(in crate::store) fn board_signals(data: &TasksFile) -> BTreeMap<u64, Signals> {
    if data.work.parents.is_empty() {
        return BTreeMap::new();
    }
    children(data, None).map(|(t, s)| (t.id, s)).collect()
}

#[derive(Debug, Serialize)]
struct Child {
    id: u64,
    subject: String,
    status: Status,
    work_type: WorkType,
    human_accepted: bool,
    #[serde(flatten)]
    signals: Signals,
}

#[derive(Debug, Serialize)]
pub struct PlanReview {
    project: String,
    parent: u64,
    total: usize,
    completed: usize,
    verified: usize,
    accepted: usize,
    blocked: usize,
    attention: usize,
    children: Vec<Child>,
}

impl Store {
    pub fn plan_review(&self, project: &str, parent: u64) -> Result<PlanReview> {
        let data = self.load_tasks(&self.project_dir(project)?, project)?;
        if !data
            .tasks
            .iter()
            .any(|t| t.id == parent && t.status != Status::Deleted)
        {
            return Err(StoreError::TaskNotFound(parent, project.to_owned()));
        }
        let children: Vec<_> = children(&data, Some(parent))
            .map(|(t, signals)| Child {
                id: t.id,
                subject: t.subject.clone(),
                status: t.status,
                work_type: t.work_type,
                human_accepted: t.human_accepted,
                signals,
            })
            .collect();
        Ok(PlanReview {
            project: project.to_owned(),
            parent,
            total: children.len(),
            completed: children
                .iter()
                .filter(|t| t.status == Status::Completed)
                .count(),
            verified: children
                .iter()
                .filter(|t| t.signals.check == Check::Passed)
                .count(),
            accepted: children.iter().filter(|t| t.human_accepted).count(),
            blocked: children.iter().filter(|t| t.signals.blocked).count(),
            attention: children
                .iter()
                .filter(|t| t.signals.needs_attention)
                .count(),
            children,
        })
    }
}
