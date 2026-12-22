//! Replay the graph as it was observed at each save. All intervals are half open.
use super::*;

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct History {
    events: BTreeMap<u64, Vec<Event>>,
    #[serde(skip)]
    pending: Option<(u64, Option<Wait>)>,
}

impl History {
    pub(super) fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Wait {
    Answer,
    Review,
    External,
    Resource,
}

impl Wait {
    fn reason(self) -> &'static str {
        match self {
            Self::Answer => "wait_answer",
            Self::Review => "wait_review",
            Self::External => "wait_external",
            Self::Resource => "wait_resource",
        }
    }
}

// The caller fences the attempt under the task lock. Save supplies the timestamp.
pub(in crate::store) fn set_wait(data: &mut TasksFile, id: u64, reason: &str) -> Result<()> {
    let wait = match reason {
        "answer" => Some(Wait::Answer),
        "review" => Some(Wait::Review),
        "external" => Some(Wait::External),
        "resource" => Some(Wait::Resource),
        "resume" => None,
        _ => {
            return Err(invalid(
                "wait reason must be answer, review, external, resource or resume",
            ));
        }
    };
    data.work.timing.pending = Some((id, wait));
    Ok(())
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Event {
    at: i64,
    status: Status,
    work_type: WorkType,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    blocked_by: Vec<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    question: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    material: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claim: Option<Claim>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wait: Option<Wait>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Claim {
    by: String,
    start: Option<i64>,
    until: Option<i64>,
    // A restart by the same agent can reuse the same timestamp second.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    attempt: Option<(bool, u64)>,
}

impl Claim {
    fn snapshot(t: &Task, history: &team::History) -> Option<Self> {
        let by = t.claimed_by.as_ref()?;
        let attempt = if let Some(flow) = &t.workflow {
            flow.attempts
                .last()
                .filter(|a| a.outcome.is_none())
                .map(|a| (true, a.id))
        } else {
            history
                .get(&t.id)
                .and_then(|h| h.last())
                .filter(|a| a.outcome.is_none())
                .map(|a| (false, a.number))
        };
        Some(Self {
            by: by.clone(),
            start: t.claimed_at.as_deref().and_then(timestamp),
            until: t.lease_until.as_deref().and_then(timestamp),
            attempt,
        })
    }
}

pub(in crate::store) fn awaiting_input(data: &TasksFile, task: &Task) -> bool {
    data.work
        .timing
        .events
        .get(&task.id)
        .and_then(|events| events.last())
        .is_some_and(|event| event.question || event.material)
}

/// A manual close, a block or a request for input ends the series of returns.
/// Count distinct attempts, not event timestamps (several can share a second).
pub(in crate::store) fn release_window(data: &TasksFile, t: &Task) -> usize {
    let Some(events) = data.work.timing.events.get(&t.id) else {
        return usize::MAX;
    };
    let mut prior = None;
    let mut count = 0;
    for e in events.iter().rev() {
        if !matches!(e.status, Status::Pending | Status::InProgress)
            || e.work_type != t.work_type
            || e.wait.is_some()
            || e.question
            || e.material
        {
            return count;
        }
        if e.status == Status::InProgress {
            let Some((false, number)) = e.claim.as_ref().and_then(|c| c.attempt) else {
                return count;
            };
            if prior != Some(number) {
                prior = Some(number);
                count += 1;
            }
        }
    }
    // No observed break. Preserve pre-timeline assignment history.
    usize::MAX
}

/// Last observed stage or input transition. Never infer a transition from
/// the first event of a legacy task, a renewal, or its last edit time.
pub(in crate::store) fn last_change(
    data: &TasksFile,
    id: u64,
    since: i64,
    at: i64,
) -> Option<(i64, String)> {
    let events = data.work.timing.events.get(&id)?;
    for pair in events.windows(2).rev() {
        let (old, new) = (&pair[0], &pair[1]);
        if !(since..=at).contains(&new.at) {
            continue;
        }
        let label = if old.status != new.status {
            format!("Этап · {} → {}", old.status.as_str(), new.status.as_str())
        } else if old.work_type != new.work_type {
            format!(
                "Вид работы · {} → {}",
                old.work_type.as_str(),
                new.work_type.as_str()
            )
        } else if old.question != new.question {
            if new.question {
                "Появился открытый вопрос"
            } else {
                "Больше нет открытых вопросов"
            }
            .to_owned()
        } else if old.material != new.material {
            if new.material {
                "Поступили материалы"
            } else {
                "Материалы больше не ждут решения"
            }
            .to_owned()
        } else if old.blocked_by != new.blocked_by {
            "Изменились зависимости".to_owned()
        } else {
            continue;
        };
        return Some((new.at, label));
    }
    None
}

pub(in crate::store) fn current_wait(data: &TasksFile, t: &Task, ts: &str) -> Option<&'static str> {
    let event = data.work.timing.events.get(&t.id)?.last()?;
    let at = timestamp(ts)?;
    let wait = event.wait?;
    (event.at <= at
        && t.status == Status::InProgress
        && event.held(at)
        && event.claim == Claim::snapshot(t, &data.work.assignments))
    .then_some(wait.reason())
}

fn timestamp(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.timestamp())
}

impl TasksFile {
    // A board or CLI completion can follow a release or handoff without
    // closing a worker attempt. Use event order, since a close, a reopen
    // and a new claim may all happen in the same second. Retain the last
    // cycle while reviewing a completed task, and keep full history for
    // focused searches, audit, limits and independent-review fences.
    pub(in crate::store) fn cycle_attempts(&self, id: u64) -> &[team::Assignment] {
        let Some(attempts) = self.work.assignments.get(&id) else {
            return &[];
        };
        let Some(events) = self.work.timing.events.get(&id) else {
            return attempts;
        };
        let mut first = None;
        for event in events
            .iter()
            .rev()
            .skip_while(|e| e.status == Status::Completed)
        {
            if event.status == Status::Completed {
                let Some(start) = first else { return &[] };
                return &attempts[attempts.partition_point(|a| a.number < start)..];
            }
            if let Some((false, number)) = event.claim.as_ref().and_then(|c| c.attempt) {
                first = Some(number);
            }
        }
        attempts
    }

    // Only the producer knows that this is a new card. On migration even an
    // untouched legacy card may have no timing events at its first save.
    pub(in crate::store) fn push_created(&mut self, task: Task) {
        if let Some(at) = timestamp(&task.created_at) {
            self.work
                .timing
                .events
                .entry(task.id)
                .or_insert_with(|| vec![Event::initial(&task, at)]);
        }
        self.tasks.push(task);
    }
}

pub(super) fn observe(data: &mut TasksFile, at: i64) {
    let questions: BTreeSet<_> = data.work.open_questions().map(|d| d.task).collect();
    let materials: BTreeSet<_> = data.work.pending_materials().map(|s| s.task).collect();
    let history = &mut data.work.timing;
    let pending = history.pending.take();
    for t in &mut data.tasks {
        let events = history.events.entry(t.id).or_default();
        let mut next = Event {
            question: questions.contains(&t.id),
            material: materials.contains(&t.id),
            claim: Claim::snapshot(t, &data.work.assignments),
            ..Event::initial(t, at)
        };
        if let Some(last) = events.last_mut()
            && let (Some(old), Some(new)) = (&mut last.claim, &next.claim)
            && old.by == new.by
            && old.start == new.start
            && old.attempt == new.attempt
            && old.until.is_some_and(|u| u > at)
            && new.until.is_some_and(|u| u > at)
        {
            // A renewal before expiry leaves the entire observed interval continuously held.
            old.until = new.until;
            if next.status == Status::InProgress && last.work_type == next.work_type {
                next.wait = last.wait;
            }
        }
        if let Some((id, wait)) = pending
            && id == t.id
        {
            next.wait = wait;
        }
        if let Some(last) = events.last() {
            next.at = last.at;
            if *last == next {
                continue;
            }
            if next.status == Status::InProgress
                && ((last.wait.is_some() && next.wait.is_none())
                    || (last.question && !next.question)
                    || (last.material && !next.material))
            {
                team::progress::resume(t, &mut data.work.assignments);
            }
            next.at = at;
        }
        events.push(next);
    }
}

impl Store {
    pub fn critical_path(&self, project: &str, id: Option<u64>) -> Result<Value> {
        let data = self.load_tasks(&self.project_dir(project)?, project)?;
        report(&data, id, Utc::now().timestamp())
    }
}

fn closed(status: Status) -> bool {
    matches!(status, Status::Completed | Status::Deleted)
}

// A gate is a set of overlapping waits. At any time the wait that releases last
// determines the earliest possible start. Once overtaken, it cannot win again.
#[derive(Debug, Default)]
struct Gate(BTreeMap<i64, Option<u64>>);

type Span = (i64, i64, u64);

impl Gate {
    fn new(mut spans: Vec<Span>) -> Self {
        spans.sort_unstable();
        let mut changes = BTreeMap::new();
        let mut winner = None;
        for (from, to, id) in spans {
            if from >= to {
                continue;
            }
            if let Some((end, current)) = winner
                && end > from
            {
                if end > to || (end == to && current < id) {
                    continue;
                }
                changes.remove(&end);
            }
            changes.insert(from, Some(id));
            changes.insert(to, None);
            winner = Some((to, id));
        }
        Self(changes)
    }

    fn at(&self, at: i64) -> Option<u64> {
        *self.0.range(..=at).next_back()?.1
    }
}

type Gaps = BTreeSet<&'static str>;
type Counts = BTreeMap<&'static str, i64>;

struct Track<'a> {
    from: i64,
    to: i64,
    events: &'a [Event],
    // Uninterrupted time before completion, including each subsequent reopening.
    open: Vec<Span>,
    gate: Gate,
    gaps: Gaps,
}

impl<'a> Track<'a> {
    fn new(data: &'a TasksFile, t: &Task, now: i64) -> Self {
        let mut gaps = Gaps::new();
        let mut events = data
            .work
            .timing
            .events
            .get(&t.id)
            .map_or(&[][..], Vec::as_slice);
        if events.windows(2).any(|p| p[1].at < p[0].at) || events.last().is_some_and(|e| e.at > now)
        {
            gaps.insert("clock_skew");
            events = &[];
        }
        if let Some(last) = events.last()
            && (last.status != t.status
                || last.work_type != t.work_type
                || last.claim != Claim::snapshot(t, &data.work.assignments)
                || last.blocked_by != t.blocked_by)
        {
            // A writer that bypassed save left no trustworthy boundary for this change.
            gaps.insert("stale_snapshot");
            events = &[];
        }
        let first = events.first().map_or(now, |e| e.at);
        let from = match timestamp(&t.created_at) {
            Some(at) if at <= first => at,
            _ => {
                gaps.insert("invalid_creation");
                first
            }
        };
        if events.is_empty() || first > from {
            gaps.insert("missing_history");
        }
        let mut end = now;
        if closed(t.status) {
            // For cards already closed at migration a recorded status transition
            // is a better upper bound than the first timing snapshot.
            let stages = data.work.timeline.get(&t.id);
            let old_end = stages
                .and_then(|s| s.iter().rev().take_while(|s| closed(s.status)).last())
                .map(|s| s.at)
                .filter(|at| *at >= from && *at <= first);
            let observed_end = events
                .iter()
                .rev()
                .take_while(|e| closed(e.status))
                .last()
                .map(|e| e.at);
            end = observed_end
                .filter(|&at| at > first)
                .or(old_end)
                .or(observed_end)
                .unwrap_or_else(|| {
                    gaps.insert("unknown_finish");
                    timestamp(&t.updated_at)
                        .filter(|at| *at >= from && *at <= now)
                        .unwrap_or(now)
                });
        }

        let mut start = Some(from);
        let mut open = Vec::new();
        for e in events {
            if closed(e.status) {
                if let Some(at) = start.take() {
                    open.push((at, e.at.min(end), t.id));
                }
            } else {
                start.get_or_insert(e.at);
            }
        }
        if let Some(at) = start {
            open.push((at, end, t.id));
        }
        Self {
            from,
            to: end,
            events,
            open,
            gate: Gate::default(),
            gaps,
        }
    }

    fn at(&self, at: i64) -> Option<&Event> {
        let i = self.events.partition_point(|e| e.at <= at);
        i.checked_sub(1).map(|n| &self.events[n])
    }

    // Intersect edge lifetimes with the prerequisite's unresolved intervals.
    // A change of lease or role on the target must not split an unchanged edge.
    fn dependencies(&self, tracks: &BTreeMap<u64, Track>) -> (Gate, Option<Gate>) {
        let mut edges = BTreeMap::<u64, i64>::new();
        let mut waits = Vec::new();
        let mut finish = |id: u64, start: i64, end: i64| {
            if let Some(other) = tracks.get(&id) {
                if other.from > start {
                    waits.push((start, other.from.min(end), id));
                }
                for &(a, b, _) in &other.open {
                    waits.push((a.max(start), b.min(end), id));
                }
            } else {
                waits.push((start, end, id));
            }
        };
        for e in self.events {
            edges.retain(|&id, &mut start| {
                let keep = !closed(e.status) && e.blocked_by.contains(&id);
                if !keep {
                    finish(id, start, e.at);
                }
                keep
            });
            if !closed(e.status) {
                for id in &e.blocked_by {
                    edges.entry(*id).or_insert(e.at);
                }
            }
        }
        for (id, start) in edges {
            finish(id, start, self.to);
        }
        // Keep possible waits for tracing the path. A local dependency signal,
        // however, requires at least one observed open prerequisite. The winner
        // may be unknown while a shorter, overlapping wait is fully observed.
        let first = |id: &u64| tracks.get(id)?.events.first().map(|e| e.at);
        let confirmed = waits
            .iter()
            .any(|&(a, b, id)| a < b && first(&id).is_none_or(|at| at > a))
            .then(|| {
                Gate::new(
                    waits
                        .iter()
                        .filter_map(|&(a, b, id)| Some((a.max(first(&id)?), b, id)))
                        .collect(),
                )
            });
        (Gate::new(waits), confirmed)
    }

    fn cuts(&self) -> BTreeSet<i64> {
        let mut cuts = BTreeSet::from([self.from, self.to]);
        cuts.extend(self.gate.0.keys().copied());
        for e in self.events {
            cuts.insert(e.at);
            if let Some(until) = e.claim.as_ref().and_then(|c| c.until) {
                cuts.insert(until);
            }
        }
        cuts.retain(|&x| self.from <= x && x <= self.to);
        cuts
    }

    fn reason(&self, at: i64) -> &'static str {
        let Some(e) = self.at(at) else {
            return "unknown";
        };
        if closed(e.status) {
            return "idle";
        }
        if let Some(wait) = e.wait
            && e.held(at)
        {
            return wait.reason();
        }
        if self.gate.at(at).is_some() {
            return "dependency";
        }
        if e.question {
            return "question";
        }
        if e.material {
            return "material";
        }
        match e.status {
            Status::Pending | Status::InProgress if e.held(at) => "claimed",
            Status::Pending | Status::InProgress
                if e.claim.as_ref().is_some_and(|c| c.until.is_none()) =>
            {
                "unknown"
            }
            Status::Pending | Status::InProgress if e.claim.is_some() => "expired",
            Status::Pending => "ready",
            _ => e.status.as_str(),
        }
    }

    fn summarize(
        &self,
        id: u64,
        cuts: &BTreeSet<i64>,
        confirmed: &Gate,
        tracks: &BTreeMap<u64, Track>,
    ) -> (Value, Gaps) {
        let mut gaps = self.gaps.clone();
        let mut by_reason = Counts::new();
        let mut signals = Counts::new();
        let mut ready_at = None;
        let mut observed = 0;
        for (&at, &end) in cuts.iter().zip(cuts.iter().skip(1)) {
            let seconds = end - at;
            let dependency = confirmed.at(at).is_some();
            let mut reason = self.reason(at);
            if !dependency && let Some(blocker) = self.gate.at(at) {
                match tracks.get(&blocker) {
                    Some(t) if !t.gaps.is_empty() => gaps.extend(&t.gaps),
                    Some(_) => {
                        gaps.insert("unknown_state");
                    }
                    None => {
                        gaps.insert("missing_dependency");
                    }
                }
                if reason == "dependency" {
                    reason = "unknown";
                }
            }
            *by_reason.entry(reason).or_default() += seconds;
            if reason != "unknown" {
                observed += seconds;
            }
            if matches!(reason, "ready" | "expired") {
                ready_at.get_or_insert(at);
            }
            if let Some(e) = self.at(at)
                && !closed(e.status)
            {
                for (key, active) in [
                    ("dependency", dependency),
                    ("claimed", e.held(at)),
                    ("question", e.question),
                    ("material", e.material),
                ] {
                    if active {
                        *signals.entry(key).or_default() += seconds;
                    }
                }
            }
        }
        (
            json!({"id":id, "from":self.from, "to":self.to, "ready_at":ready_at,
            "observed_seconds":observed, "by_reason":by_reason, "signals_seconds":signals, "gaps":gaps}),
            gaps,
        )
    }
}

impl Event {
    fn initial(task: &Task, at: i64) -> Self {
        Self {
            at,
            status: task.status,
            work_type: task.work_type,
            blocked_by: task.blocked_by.clone(),
            question: false,
            material: false,
            claim: None,
            wait: None,
        }
    }

    fn held(&self, at: i64) -> bool {
        self.claim
            .as_ref()
            .and_then(|c| c.until)
            .is_some_and(|until| until > at)
    }
}

// Reuse the same stale-snapshot and clock checks as critical_path. Indexing
// starts at the last event at/before the attempt, including same-second restarts.
pub(in crate::store) struct AttemptClock<'a> {
    events: &'a [Event],
    now: i64,
}

impl<'a> AttemptClock<'a> {
    pub(in crate::store) fn new(data: &'a TasksFile, task: &Task, now: i64) -> Self {
        Self {
            events: Track::new(data, task, now).events,
            now,
        }
    }

    pub(in crate::store) fn report(
        &self,
        attempt: (bool, u64),
        agent: &str,
        started: &str,
        until: &str,
    ) -> Option<Value> {
        let from = timestamp(started)?;
        let to = timestamp(until)?;
        if from > to || to > self.now {
            return None;
        }
        let mut held = 0;
        let mut waits = Counts::new();
        let mut current = None;
        let first = self
            .events
            .partition_point(|e| e.at <= from)
            .saturating_sub(1);
        for (i, e) in self.events.iter().enumerate().skip(first) {
            if e.at > to {
                break;
            }
            let Some(claim) = &e.claim else { continue };
            if claim.attempt != Some(attempt) || claim.by != agent || claim.start != Some(from) {
                continue;
            }
            let Some(expiry) = claim.until else { continue };
            let next = self.events.get(i + 1);
            let stop = next.map_or(to, |n| n.at).min(to).min(expiry);
            let seconds = (stop - from.max(e.at)).max(0);
            held += seconds;
            if let Some(wait) = e.wait {
                if seconds > 0 {
                    *waits.entry(wait.reason()).or_default() += seconds;
                }
                if next.is_none() && to == self.now && expiry > to {
                    current = Some(wait.reason());
                }
            }
        }
        // A lease proves ownership only. Without start/end pairs a reported
        // duration cannot be subtracted from wall time (calls may overlap).
        let waited: i64 = waits.values().sum();
        Some(json!({
            "elapsed_seconds":to-from, "observed_lease_seconds":held,
            "reported_wait_seconds":waited, "wait_by_reason":waits, "current_wait":current,
            "unclassified_seconds":to-from-waited
        }))
    }
}

#[derive(Serialize)]
struct Segment {
    from: i64,
    to: i64,
    seconds: i64,
    chain: Vec<u64>,
    id: Option<u64>,
    work_type: Option<WorkType>,
    status: Option<Status>,
    reason: &'static str,
    source: &'static str,
}

fn trace(
    tracks: &BTreeMap<u64, Track>,
    mut next: Option<u64>,
    from: i64,
    to: i64,
    gaps: &mut Gaps,
) -> Segment {
    let mut chain = Vec::new();
    let mut seen = BTreeSet::new();
    let mut reason = "idle";
    let mut event = None;
    while let Some(id) = next {
        chain.push(id);
        if !seen.insert(id) {
            gaps.insert("cycle");
            reason = "unknown";
            break;
        }
        let Some(track) = tracks.get(&id) else {
            gaps.insert("missing_dependency");
            reason = "unknown";
            break;
        };
        reason = track.reason(from);
        if reason != "dependency" {
            if reason == "unknown" {
                if track.gaps.is_empty() {
                    gaps.insert("unknown_state");
                } else {
                    gaps.extend(&track.gaps);
                }
            }
            event = track.at(from);
            break;
        }
        next = track.gate.at(from);
    }
    let source = if reason == "unknown" {
        "unknown"
    } else if reason.starts_with("wait_") {
        "reported"
    } else {
        "observed"
    };
    Segment {
        from,
        to,
        seconds: to - from,
        id: chain.last().copied(),
        chain,
        work_type: event.map(|e| e.work_type),
        status: event.map(|e| e.status),
        reason,
        source,
    }
}

fn report(data: &TasksFile, id: Option<u64>, now: i64) -> Result<Value> {
    let mut tracks: BTreeMap<_, _> = data
        .tasks
        .iter()
        .map(|t| (t.id, Track::new(data, t, now)))
        .collect();
    let mut targets = BTreeSet::new();
    if let Some(id) = id {
        if !tracks.contains_key(&id) {
            return Err(StoreError::TaskNotFound(id, data.project.clone()));
        }
        targets.insert(id);
    } else {
        targets.extend(
            data.tasks
                .iter()
                .filter(|t| t.status != Status::Deleted)
                .map(|t| t.id),
        );
    }
    let from = targets.iter().map(|i| tracks[i].from).min();
    let to = targets.iter().map(|i| tracks[i].to).max();
    let project = Gate::new(
        targets
            .iter()
            .flat_map(|i| tracks[i].open.iter().copied())
            .collect(),
    );
    let mut cuts = BTreeSet::new();
    let mut gaps = Gaps::new();
    let mut tasks = Vec::new();
    let mut pending = targets.clone();
    let mut visited = BTreeSet::new();
    while let Some(i) = pending.pop_first() {
        if !visited.insert(i) {
            continue;
        }
        let Some(track) = tracks.get(&i) else {
            continue;
        };
        let (gate, confirmed) = track.dependencies(&tracks);
        pending.extend(gate.0.values().flatten().copied());
        tracks.get_mut(&i).unwrap().gate = gate;
        let track = &tracks[&i];
        let mut times = track.cuts();
        if targets.contains(&i) {
            if let Some(observed) = &confirmed {
                times.extend(observed.0.keys().copied());
            }
            let (task, local_gaps) = track.summarize(
                i,
                &times,
                confirmed.as_ref().unwrap_or(&track.gate),
                &tracks,
            );
            gaps.extend(local_gaps);
            tasks.push(task);
        }
        cuts.extend(times);
    }
    cuts.retain(|&x| from.is_some_and(|f| f <= x) && to.is_some_and(|t| t >= x));
    let mut path: Vec<Segment> = Vec::new();
    let mut by_reason = Counts::new();
    let mut elapsed = 0;
    for (&a, &b) in cuts.iter().zip(cuts.iter().skip(1)) {
        let segment = trace(&tracks, id.or_else(|| project.at(a)), a, b, &mut gaps);
        *by_reason.entry(segment.reason).or_default() += segment.seconds;
        elapsed += segment.seconds;
        if let Some(prev) = path.last_mut()
            && prev.chain == segment.chain
            && prev.status == segment.status
            && prev.work_type == segment.work_type
            && prev.reason == segment.reason
        {
            prev.to = b;
            prev.seconds += segment.seconds;
        } else {
            path.push(segment);
        }
    }
    let unknown = by_reason.get("unknown").copied().unwrap_or_default();
    Ok(
        json!({"project":data.project,"id":id,"as_of":now,"from":from,"to":to,
        "elapsed_seconds":elapsed,"observed_seconds":elapsed-unknown,"unknown_seconds":unknown,
        "complete":gaps.is_empty(),"gaps":gaps,"by_reason":by_reason,"path":path,"tasks":tasks}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(t: i64) -> String {
        chrono::DateTime::from_timestamp(t, 0)
            .unwrap()
            .to_rfc3339_opts(SecondsFormat::Secs, true)
    }

    fn graph(edges: &[&[u64]]) -> TasksFile {
        let tasks = edges
            .iter()
            .enumerate()
            .map(|(i, edges)| {
                new_task(
                    i as u64 + 1,
                    "p",
                    "private subject",
                    "private body",
                    Status::Pending,
                    WorkType::General,
                    Priority::Medium,
                    None,
                    edges.to_vec(),
                    ts(0),
                )
            })
            .collect();
        TasksFile {
            project: "p".into(),
            next_id: edges.len() as u64 + 1,
            tasks,
            work: ProjectWork::default(),
            schema_version: 0,
        }
    }

    fn check_path(r: &Value, expected: &[(u64, i64)]) {
        let path = r["path"].as_array().unwrap();
        assert_eq!(path.len(), expected.len(), "{r}");
        for (s, &(id, seconds)) in path.iter().zip(expected) {
            assert_eq!(s["id"], id, "{r}");
            assert_eq!(s["seconds"], seconds, "{r}");
        }
        assert_eq!(
            r["elapsed_seconds"],
            expected.iter().map(|p| p.1).sum::<i64>()
        );
        assert_eq!(r["complete"], true);
    }

    #[test]
    fn diamond_counts_only_the_last_prerequisite_and_follows_its_own_blocker() {
        let mut d = graph(&[&[], &[1], &[1], &[2, 3]]);
        observe(&mut d, 0);
        for (id, at) in [(1, 5), (3, 10), (2, 14), (4, 21)] {
            d.tasks[id - 1].status = Status::Completed;
            observe(&mut d, at);
        }
        for id in [Some(4), None] {
            let r = report(&d, id, 99).unwrap();
            check_path(&r, &[(1, 5), (2, 9), (4, 7)]);
            assert_eq!(r["path"][0]["chain"], json!([4, 2, 1]));
            assert_eq!(
                r["tasks"].as_array().unwrap().last().unwrap()["by_reason"],
                json!({"dependency":14,"ready":7})
            );
        }
    }

    #[test]
    fn removed_and_deleted_edges_replay_after_roundtrip_and_respect_new_edges() {
        let mut d = graph(&[&[], &[], &[1]]);
        observe(&mut d, 0);
        d.tasks[2].blocked_by.push(2);
        observe(&mut d, 3);
        d.tasks[2].blocked_by.remove(0);
        observe(&mut d, 6);
        d.tasks[1].status = Status::Deleted;
        d.tasks[2].blocked_by.clear();
        observe(&mut d, 9);
        d.tasks[2].blocked_by = vec![1];
        observe(&mut d, 10);
        d.tasks[2].blocked_by.clear();
        observe(&mut d, 12);
        let d: TasksFile = serde_json::from_value(serde_json::to_value(d).unwrap()).unwrap();
        let r = report(&d, Some(3), 15).unwrap();
        check_path(&r, &[(1, 3), (2, 6), (3, 1), (1, 2), (3, 3)]);
        assert_eq!(r["tasks"][0]["ready_at"], 9);
        assert_eq!(r["tasks"][0]["signals_seconds"]["dependency"], 11);
    }

    #[test]
    fn declaration_does_not_outlive_lease_or_transfer_to_next_claimant() {
        let mut d = graph(&[&[]]);
        observe(&mut d, 0);
        let t = &mut d.tasks[0];
        t.status = Status::InProgress;
        t.claimed_by = Some("A".into());
        t.claimed_at = Some(ts(2));
        t.lease_until = Some(ts(7));
        observe(&mut d, 2);
        set_wait(&mut d, 1, "answer").unwrap();
        observe(&mut d, 3);
        d.tasks[0].lease_until = Some(ts(10));
        observe(&mut d, 4);
        observe(&mut d, 5);
        assert_eq!(d.work.timing.events[&1].len(), 3);
        let r = report(&d, Some(1), 12).unwrap();
        assert_eq!(
            r["by_reason"],
            json!({"ready":2,"claimed":1,"wait_answer":7,"expired":2})
        );
        assert_eq!(r["path"][2]["source"], "reported");
        assert_eq!(r["tasks"][0]["signals_seconds"]["claimed"], 8);
        d.tasks[0].claimed_by = Some("B".into());
        d.tasks[0].claimed_at = Some(ts(13));
        d.tasks[0].lease_until = Some(ts(40));
        observe(&mut d, 13);
        set_wait(&mut d, 1, "resource").unwrap();
        observe(&mut d, 15);
        set_wait(&mut d, 1, "resume").unwrap();
        observe(&mut d, 19);
        assert!(set_wait(&mut d, 1, "other").is_err());
        let r = report(&d, Some(1), 20).unwrap();
        assert_eq!(
            r["by_reason"],
            json!({"ready":2,"claimed":4,"wait_answer":7,"expired":3,"wait_resource":4})
        );
    }

    #[test]
    fn observed_clock_clips_waits_to_lease_and_does_not_fill_missing_history() {
        let mut d = graph(&[&[]]);
        let t = &mut d.tasks[0];
        t.status = Status::InProgress;
        t.claimed_by = Some("dev".into());
        t.claimed_at = Some(ts(0));
        t.lease_until = Some(ts(12));
        d.work.assignments.insert(
            1,
            vec![
                serde_json::from_value(json!({
                    "number":1, "agent":"dev", "session":"private", "work_type":"development",
                    "started_at":ts(0), "ttl":12, "notes":[]
                }))
                .unwrap(),
            ],
        );
        observe(&mut d, 2);
        for (at, reason) in [(4, "review"), (5, "review"), (7, "resource")] {
            set_wait(&mut d, 1, reason).unwrap();
            observe(&mut d, at);
        }
        let clock = AttemptClock::new(&d, &d.tasks[0], 7);
        let active = clock.report((false, 1), "dev", &ts(0), &ts(7)).unwrap();
        assert_eq!(active["current_wait"], "wait_resource");
        assert_eq!(active["reported_wait_seconds"], 3);
        let clock = AttemptClock::new(&d, &d.tasks[0], 15);
        let r = clock.report((false, 1), "dev", &ts(0), &ts(15)).unwrap();
        assert_eq!(r["observed_lease_seconds"], 10);
        assert_eq!(
            r["wait_by_reason"],
            json!({"wait_review":3,"wait_resource":5})
        );
        assert_eq!(r["unclassified_seconds"], 7);
        assert!(r["current_wait"].is_null());
        for attempt in [(true, 1), (false, 2)] {
            let r = clock.report(attempt, "dev", &ts(0), &ts(15)).unwrap();
            assert_eq!(r["reported_wait_seconds"], 0);
            assert_eq!(r["unclassified_seconds"], 15);
        }
        assert!(clock.report((false, 1), "dev", &ts(1), &ts(0)).is_none());
    }

    #[test]
    fn same_second_restart_clears_declared_wait_and_stale_claim_is_unknown() {
        let mut d = graph(&[&[]]);
        let t = &mut d.tasks[0];
        t.status = Status::InProgress;
        t.claimed_by = Some("dev".into());
        t.claimed_at = Some(ts(0));
        t.lease_until = Some(ts(20));
        let assignment = |number| {
            serde_json::from_value(json!({
                "number":number, "agent":"dev", "session":"private", "work_type":"development",
                "started_at":ts(0), "ttl":20, "notes":[]
            }))
            .unwrap()
        };
        d.work.assignments.insert(1, vec![assignment(1)]);
        set_wait(&mut d, 1, "review").unwrap();
        observe(&mut d, 0);
        assert_eq!(current_wait(&d, &d.tasks[0], &ts(1)), Some("wait_review"));
        assert_eq!(current_wait(&d, &d.tasks[0], &ts(20)), None);
        d.work.assignments.insert(1, vec![assignment(2)]);
        assert_eq!(current_wait(&d, &d.tasks[0], &ts(1)), None);
        assert_eq!(report(&d, Some(1), 3).unwrap()["unknown_seconds"], 3);
        observe(&mut d, 0);
        assert_eq!(
            report(&d, Some(1), 3).unwrap()["by_reason"],
            json!({"claimed":3})
        );
        assert!(
            !serde_json::to_string(&d.work.timing)
                .unwrap()
                .contains("private")
        );
    }

    #[test]
    fn concurrent_question_and_material_are_signals_without_text_or_double_counting() {
        let mut d = graph(&[&[], &[1]]);
        observe(&mut d, 0);
        apply(
            &mut d,
            serde_json::from_value(
                json!({"action":"ask","task":2,"assignee":"A","question":"private question"}),
            )
            .unwrap(),
            2,
        )
        .unwrap();
        observe(&mut d, 2);
        d.work.submissions.push(Submission {
            task: 2,
            version: 1,
            author: "A".into(),
            summary: "private draft".into(),
            files: vec![],
            at: 3,
            verdict: None,
        });
        observe(&mut d, 3);
        d.tasks[0].status = Status::Completed;
        observe(&mut d, 5);
        d.work.decisions[0].cancelled_at = Some(7);
        observe(&mut d, 7);
        let r = report(&d, Some(2), 10).unwrap();
        assert_eq!(r["by_reason"], json!({"ready":5,"question":2,"material":3}));
        assert_eq!(
            r["tasks"][0]["signals_seconds"],
            json!({"dependency":5,"question":5,"material":7})
        );
        assert!(
            !serde_json::to_string(&d.work.timing)
                .unwrap()
                .contains("private")
        );
        assert!(!r.to_string().contains("private"));
    }

    #[test]
    fn legacy_prefix_is_unknown_and_reads_do_not_synthesize_history() {
        let mut d = graph(&[&[]]);
        let before = serde_json::to_vec(&d).unwrap();
        let mut old: TasksFile = serde_json::from_slice(&before).unwrap();
        let r = report(&old, Some(1), 8).unwrap();
        assert_eq!(r["observed_seconds"], 0);
        assert_eq!(r["gaps"], json!(["missing_history"]));
        assert_eq!(serde_json::to_vec(&old).unwrap(), before);
        observe(&mut old, 8);
        let r = report(&old, Some(1), 12).unwrap();
        assert_eq!(r["complete"], false);
        assert_eq!(r["by_reason"], json!({"unknown":8,"ready":4}));
        assert!(report(&d, Some(99), 12).is_err());
        d.tasks.clear();
        assert_eq!(report(&d, None, 0).unwrap()["from"], Value::Null);
    }

    #[test]
    fn creation_is_observed_before_a_delayed_save_only_for_new_cards() {
        let mut d = graph(&[&[], &[1]]);
        let new = d.tasks.pop().unwrap();
        d.push_created(new);
        observe(&mut d, 8);
        assert_eq!(d.work.timing.events[&1][0].at, 8);
        assert_eq!(d.work.timing.events[&2].len(), 1);
        assert_eq!(d.work.timing.events[&2][0].at, 0);
        let r = report(&d, Some(2), 12).unwrap();
        assert_eq!(r["by_reason"], json!({"unknown":8,"ready":4}));
        let task = &r["tasks"][0];
        assert_eq!(task["gaps"], json!(["missing_history"]));
        assert_eq!(task["by_reason"], json!({"unknown":8,"dependency":4}));
        assert_eq!(task["signals_seconds"], json!({"dependency":4}));
        assert_eq!(task["observed_seconds"], 4);
    }

    #[test]
    fn stale_blocker_does_not_erase_adjacent_or_overlapping_observations() {
        let mut d = graph(&[&[], &[], &[]]);
        observe(&mut d, 0);
        d.tasks[2].blocked_by = vec![1, 2];
        observe(&mut d, 2);
        d.tasks[1].status = Status::Completed;
        observe(&mut d, 5);
        d.tasks[2].blocked_by.clear();
        observe(&mut d, 7);
        // Simulate a writer bypassing save on the blocker that wins the path.
        d.tasks[0].status = Status::Review;
        let r = report(&d, Some(3), 11).unwrap();
        assert_eq!(r["complete"], false);
        assert_eq!(r["unknown_seconds"], 5);
        let task = &r["tasks"][0];
        assert_eq!(task["gaps"], json!(["missing_history", "stale_snapshot"]));
        assert_eq!(
            task["by_reason"],
            json!({"ready":6,"dependency":3,"unknown":2})
        );
        assert_eq!(task["signals_seconds"], json!({"dependency":3}));
        assert_eq!(task["observed_seconds"], 9);
        assert_eq!(task["ready_at"], 0);
    }

    #[test]
    fn cycles_and_missing_targets_are_unknown_and_do_not_recurse() {
        let mut d = graph(&[&[2], &[1], &[99]]);
        observe(&mut d, 0);
        for (id, cause) in [(1, "cycle"), (3, "missing_dependency")] {
            let r = report(&d, Some(id), 20).unwrap();
            assert_eq!(r["gaps"], json!([cause]));
            assert_eq!(r["unknown_seconds"], 20);
            if id == 3 {
                let task = &r["tasks"][0];
                assert_eq!(task["gaps"], json!([cause]));
                assert_eq!(task["by_reason"], json!({"unknown":20}));
                assert_eq!(task["signals_seconds"], json!({}));
            }
        }
    }

    #[test]
    fn reopening_a_blocker_resumes_the_edge_and_reopening_a_target_preserves_idle_time() {
        let mut d = graph(&[&[], &[1]]);
        observe(&mut d, 0);
        d.tasks[0].status = Status::Completed;
        observe(&mut d, 2);
        d.tasks[0].status = Status::Blocked;
        observe(&mut d, 4);
        d.tasks[0].status = Status::Completed;
        observe(&mut d, 6);
        d.tasks[1].status = Status::Completed;
        observe(&mut d, 7);
        d.tasks[1].status = Status::Pending;
        d.tasks[1].work_type = WorkType::Testing;
        observe(&mut d, 10);
        let r = report(&d, Some(2), 13).unwrap();
        check_path(&r, &[(1, 2), (2, 2), (1, 2), (2, 1), (2, 3), (2, 3)]);
        assert_eq!(r["path"][5]["work_type"], "testing");
        assert_eq!(r["by_reason"], json!({"ready":8,"blocked":2,"idle":3}));
        assert_eq!(r["tasks"][0]["by_reason"]["dependency"], 4);
    }

    #[test]
    fn close_before_migration_and_clock_reversal_cannot_create_observed_work() {
        let mut d = graph(&[&[], &[]]);
        d.tasks[0].status = Status::Completed;
        d.work.timeline.insert(
            1,
            vec![Stage {
                status: Status::Completed,
                at: 5,
                work_type: WorkType::General,
            }],
        );
        observe(&mut d, 12);
        let r = report(&d, Some(1), 17).unwrap();
        assert_eq!(r["unknown_seconds"], 5);
        assert_eq!(r["to"], 5);
        d.tasks[1].status = Status::Blocked;
        observe(&mut d, 10);
        let r = report(&d, Some(2), 17).unwrap();
        assert_eq!(r["unknown_seconds"], 17);
        assert_eq!(r["observed_seconds"], 0);
        assert_eq!(r["gaps"], json!(["clock_skew", "missing_history"]));
    }

    #[test]
    fn latest_release_ties_use_the_lower_id_without_phantom_readiness() {
        let mut d = graph(&[&[], &[], &[2, 1]]);
        observe(&mut d, 0);
        d.tasks[0].status = Status::Review;
        observe(&mut d, 0);
        let r = report(&d, Some(3), 17).unwrap();
        check_path(&r, &[(1, 17)]);
        assert_eq!(r["tasks"][0]["ready_at"], Value::Null);
        assert_eq!(r["by_reason"], json!({"review":17}));
        assert_eq!(r["path"][0]["chain"], json!([3, 1]));
    }

    #[test]
    fn task_save_persists_observation_and_report_is_read_only() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(tmp.path());
        store.project_create("p").unwrap();
        store
            .task_create("p", "one", "", None, None, None, None)
            .unwrap();
        store
            .task_create("p", "two", "", None, None, None, Some(vec![1]))
            .unwrap();
        store
            .task_update("p", 1, None, None, None, Some("deleted"), None, None, None)
            .unwrap();
        let file = store.project_dir("p").unwrap().join("tasks.json");
        let before = fs::read(&file).unwrap();
        let data: TasksFile = serde_json::from_slice(&before).unwrap();
        let stages = &data.work.timing.events[&2];
        assert_eq!(stages.len(), 2);
        assert_eq!(stages[0].blocked_by, [1]);
        assert!(stages[1].blocked_by.is_empty());
        let r = store.critical_path("p", None).unwrap();
        assert_eq!(r["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(r["tasks"][0]["id"], 2);
        assert_eq!(fs::read(&file).unwrap(), before);
    }
}
