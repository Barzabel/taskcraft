//! Advisory coordination over live attempts. No reservation, file I/O or automatic messages.
use super::*;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, clap::Args)]
#[group(skip)]
pub struct Intent {
    /// Current action and, if needed, a specific request for help (1..240 characters).
    #[arg(long)]
    pub summary: String,
    /// Repository-relative file or directory, slash-separated. Repeat for more paths.
    #[arg(long = "path")]
    #[serde(default)]
    pub paths: Vec<String>,
    /// Short research topic. Matches a peer's topic exactly, ignoring case.
    #[arg(long = "topic")]
    #[serde(default)]
    pub topics: Vec<String>,
    /// Request advice by comment from an idle agent with this role.
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub help_role: Option<String>,
    /// Require this exact registered capability for the advice suggestion.
    #[arg(long, requires = "help_role")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub help_capability: Option<String>,
}

impl Intent {
    fn normalize(&mut self) -> Result<()> {
        let valid = |s: &str, max: usize| {
            !s.is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control)
        };
        self.summary = self.summary.trim().to_owned();
        if !valid(&self.summary, 240) || self.paths.len() + self.topics.len() > 12 {
            return Err(conflict(
                "intent requires a one-line summary (1..240) and at most 12 paths/topics",
            ));
        }
        for path in &mut self.paths {
            if path.ends_with('/') {
                path.pop();
            }
            if !valid(path, 240)
                || path.contains(['\\', ':'])
                || path
                    .split('/')
                    .any(|p| matches!(p, "" | "." | "..") || p.trim() != p)
            {
                return Err(conflict(
                    "intent paths must be repository-relative with / separators",
                ));
            }
        }
        for topic in &mut self.topics {
            *topic = topic.trim().to_lowercase();
            if !valid(topic, 80) {
                return Err(conflict(
                    "intent topics must have 1..80 characters on one line",
                ));
            }
        }
        for values in [&mut self.paths, &mut self.topics] {
            values.sort();
            values.dedup();
        }
        if let Some(role) = &self.help_role {
            normalize_agent_roles(vec![role.clone()])?;
        }
        if let Some(capability) = &self.help_capability {
            if self.help_role.is_none() {
                return Err(conflict("help_capability requires help_role"));
            }
            normalize_capabilities(vec![capability.clone()])?;
        }
        Ok(())
    }

    fn overlap(&self, other: &Self) -> Option<(&'static str, &str)> {
        // Compare directory components, not arbitrary prefixes (src/api vs src/api2).
        for path in &self.paths {
            if other.paths.iter().any(|p| {
                let (short, long) = if path.len() <= p.len() {
                    (path, p)
                } else {
                    (p, path)
                };
                long.get(..short.len())
                    .is_some_and(|s| s.eq_ignore_ascii_case(short))
                    && (short.len() == long.len() || long.as_bytes()[short.len()] == b'/')
            }) {
                return Some(("path", path));
            }
        }
        self.topics
            .iter()
            .find(|t| other.topics.contains(t))
            .map(|t| ("topic", t.as_str()))
    }
}

pub(super) fn current<'a>(data: &'a TasksFile, task: &'a Task, ts: &str) -> Option<&'a Intent> {
    if task.status != Status::InProgress || lease_expired(task, ts) {
        return None;
    }
    if let Some(flow) = &task.workflow {
        let a = flow.attempts.last()?;
        return a.intent.as_ref().filter(|_| {
            a.outcome.is_none()
                && task.claimed_by.as_ref() == Some(&a.agent)
                && task.work_type == a.work_type
        });
    }
    let a = data.work.assignments.get(&task.id)?.last()?;
    a.intent.as_ref().filter(|_| a.matches_claim(task))
}

pub(super) fn overlaps(data: &TasksFile, task: &Task, plan: &Intent, ts: &str) -> Vec<Value> {
    data.tasks
        .iter()
        .filter(|t| t.id != task.id)
        .filter_map(|t| {
            let (kind, scope) = plan.overlap(current(data, t, ts)?)?;
            Some(json!({"id":t.id,"agent":t.claimed_by,"kind":kind,"scope":scope}))
        })
        .collect()
}

impl Receipt {
    pub(super) fn with_intent(mut self, data: &TasksFile, t: &Task, ts: &str) -> Self {
        if let Some(plan) = current(data, t, ts) {
            self.intent = Some(plan.clone());
            self.overlaps = overlaps(data, t, plan, ts);
        }
        self
    }
}

impl Store {
    pub(super) fn publish_intent(
        &self,
        project: &str,
        id: u64,
        worker: Worker,
        mut plan: Intent,
    ) -> Result<Receipt> {
        plan.normalize()?;
        let dir = self.project_dir(project)?;
        let lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let idx = data
            .tasks
            .iter()
            .position(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.into()))?;
        let t = &data.tasks[idx];
        let ts = now();
        let target = if t.workflow.is_some() {
            self.validate_workflow_worker(&dir, project, t, &worker, &ts)?;
            &mut data.tasks[idx]
                .workflow
                .as_mut()
                .and_then(|w| w.attempts.last_mut())
                .expect("validated workflow attempt")
                .intent
        } else {
            self.check_source_writer(&dir, &data, t, Some(&worker))?;
            &mut data
                .work
                .assignments
                .get_mut(&id)
                .and_then(|v| v.last_mut())
                .expect("validated ordinary attempt")
                .intent
        };
        if target.as_ref() != Some(&plan) {
            let resumed =
                target.as_ref().is_some_and(|i| i.help_role.is_some()) && plan.help_role.is_none();
            *target = Some(plan);
            if resumed {
                progress::resume(&mut data.tasks[idx], &mut data.work.assignments);
            }
            project_work::save(&dir, &mut data)?;
        }
        drop(lock);
        let t = &data.tasks[idx];
        Ok(receipt(t, worker.attempt).with_intent(&data, t, &ts))
    }
}

#[derive(Clone, Copy)]
struct Candidate<'a> {
    name: &'a str,
    session: &'a str,
}

/// Process tasks in recommendation order. A shortest augmenting path prefers a
/// free session and never drops an earlier task. Keep the eligible name on each
/// edge: aliases of one session can have different roles and capabilities.
fn match_sessions<'a>(graph: &[&[Candidate<'a>]]) -> Vec<Option<Candidate<'a>>> {
    use std::collections::{HashMap, VecDeque};
    let mut assigned = vec![None; graph.len()];
    let mut occupied = HashMap::<&str, usize>::new();
    let mut via = HashMap::new();
    let mut pending = VecDeque::new();
    for start in 0..graph.len() {
        via.clear();
        pending.clear();
        pending.push_back(start);
        'search: while let Some(task) = pending.pop_front() {
            for &candidate in graph[task] {
                let mut session = candidate.session;
                if via.contains_key(session) {
                    continue;
                }
                via.insert(session, (task, candidate));
                if let Some(&other) = occupied.get(session) {
                    pending.push_back(other);
                    continue;
                }
                loop {
                    let (index, choice) = via[session];
                    occupied.insert(session, index);
                    let Some(previous) = assigned[index].replace(choice) else {
                        break 'search;
                    };
                    session = previous.session;
                }
            }
        }
    }
    assigned
}

struct Capacity<'a> {
    held: BTreeMap<&'a str, Vec<u64>>,
    sessions: BTreeMap<&'a str, &'a str>,
    busy: HashSet<&'a str>,
}

fn capacity<'a>(data: &'a TasksFile, agents: &'a AgentsFile, ts: &str) -> Capacity<'a> {
    let mut held = BTreeMap::<&str, Vec<u64>>::new();
    let mut busy = HashSet::new();
    // Registration aliases with the same session are not independent capacity.
    let sessions: BTreeMap<_, _> = agents
        .agents
        .iter()
        .map(|a| (a.agent_id.as_str(), a.session_id.as_str()))
        .collect();
    for task in &data.tasks {
        if task.status != Status::Deleted
            && let Some(agent) = task.claimed_by.as_deref()
        {
            let original = presence::claim_session(data, task);
            if lease_expired(task, ts) {
                // An expired lease conveys no rights, but the corresponding
                // runner can still be inside a model call. Reserve only its
                // original session's capacity, including any aliases.
                if has_runner_call(data, task.id) {
                    busy.extend(original);
                }
                continue;
            }
            let registered = sessions.get(agent).copied();
            // Keep both sessions out of advice until lease expiry, but never
            // attribute the previous session's claim to its replacement.
            busy.extend(original);
            busy.extend(registered);
            if original.is_none()
                || (original == registered
                    && presence::binding(data, agents, task, ts) != "replaced")
            {
                held.entry(agent).or_default().push(task.id);
            }
        }
    }
    Capacity {
        held,
        sessions,
        busy,
    }
}

impl<'a> Capacity<'a> {
    fn ordinary(&self, queue: &[(&Task, Placement<'_>)]) -> HashSet<&'a str> {
        queue
            .iter()
            .filter(|(t, _)| t.workflow.is_none())
            .flat_map(|(_, p)| p.available.iter().map(|name| self.sessions[name]))
            .collect()
    }

    fn idle(&self, names: Vec<&'a str>) -> Vec<Candidate<'a>> {
        let mut seen = HashSet::new();
        names
            .into_iter()
            .filter_map(|name| {
                let session = self.sessions[name];
                (!self.busy.contains(session) && seen.insert(session))
                    .then_some(Candidate { name, session })
            })
            .collect()
    }
}

fn task_rank(t: &Task) -> u8 {
    if t.owner.is_some() {
        0
    } else if t.work_type == WorkType::Testing {
        1
    } else {
        3 // Requests for help rank just before unassigned work.
    }
}

/// Run under the pickup lock. Only displace the normal winner if another
/// idle session can cover it and this exact agent can cover a peer task.
pub(super) fn balanced_pick(
    data: &TasksFile,
    agents: &AgentsFile,
    reg: &AgentRegistration,
    ts: &str,
    first: &Task,
    allowed: impl Fn(&Task) -> bool,
) -> Option<u64> {
    let capacity = capacity(data, agents, ts);
    if capacity.busy.contains(reg.session_id.as_str()) {
        return None;
    }
    // No other free session can take the first card. Avoid building the graph
    // in the common case of a runner polling on its own.
    if !placement(data, agents, first, ts)
        .available
        .iter()
        .any(|name| {
            let session = capacity.sessions[name];
            session != reg.session_id && !capacity.busy.contains(session)
        })
    {
        return Some(first.id);
    }
    let mut choices = Vec::new();
    for t in &data.tasks {
        if t.priority != first.priority
            || !matches!(t.status, Status::Pending | Status::InProgress)
            || t.workflow.is_some()
            || !allowed(t)
        {
            continue;
        }
        let mut place = placement(data, agents, t, ts);
        if !matches!(place.reason, Reason::Ready | Reason::Expired) {
            continue;
        }
        // Only the caller's own roles and ownership apply to its session.
        // Filter before deduplication so an earlier alias cannot hide it.
        place
            .available
            .retain(|name| *name == reg.agent_id || capacity.sessions[name] != reg.session_id);
        let idle = capacity.idle(place.available);
        if !idle.is_empty() {
            choices.push((t, idle));
        }
    }
    choices.sort_by_key(|(t, idle)| (task_rank(t), idle.len(), t.id));
    let graph: Vec<_> = choices.iter().map(|c| c.1.as_slice()).collect();
    let mut pick = first.id;
    let mut covered = false;
    for ((task, _), matched) in choices.iter().zip(match_sessions(&graph)) {
        if let Some(candidate) = matched {
            if task.id == first.id && candidate.session != reg.session_id {
                covered = true;
            }
            if candidate.name == reg.agent_id {
                pick = task.id;
            }
        }
    }
    Some(if covered { pick } else { first.id })
}

pub(super) struct Recommendations<'a> {
    pub roster: Vec<Value>,
    pub suggestions: BTreeMap<u64, String>,
    pub offers: BTreeMap<u64, offers::Delegation>,
    pub offerable: BTreeMap<u64, Vec<u64>>,
    // Internal only. Session identifiers must never enter the public view.
    pub busy: HashSet<&'a str>,
    pub waiting_plans: usize,
}

fn can_help(
    data: &TasksFile,
    task: &Task,
    offer: &offers::Delegation,
    reg: &AgentRegistration,
    ts: &str,
) -> bool {
    reg.agent_id != offer.agent
        && active_for(task, reg, ts)
        && offer.capability.as_ref().is_none_or(|c| reg.capabilities.contains(c))
        && independent(data, task, &reg.agent_id, Some(&reg.session_id))
        // The only exception to ordinary eligibility is this named owner's
        // explicit, still-valid permission for the exact child.
        && eligible_without_role(data, task, &reg.agent_id, false, ts)
}

/// Lower priority than every ordinary pickup. Advice is never a reservation,
/// so an eligible helper can arrive before the recommended peer.
pub(super) fn offered_pick(
    data: &TasksFile,
    agents: &AgentsFile,
    reg: &AgentRegistration,
    ts: &str,
    allowed: impl Fn(&Task) -> bool,
) -> Option<(usize, offers::Delegation)> {
    let mut open = offers::open(data, agents, ts);
    if open.is_empty() {
        return None;
    }
    let capacity = capacity(data, agents, ts);
    if capacity.busy.contains(reg.session_id.as_str()) {
        return None;
    }
    let mut queue = placements(data, agents, ts);
    queue.retain(|(t, _)| t.workflow.is_some() || allowed(t));
    let mut pick = None;
    for (choice, matched) in match_work(data, agents, &queue, ts, &capacity, &open) {
        let t = choice.task;
        let eligible = open.get(&t.id).is_some_and(|o| {
            choice.idle.iter().any(|c| c.session == reg.session_id) && can_help(data, t, o, reg, ts)
        });
        if matched.is_some_and(|c| c.session == reg.session_id) {
            // Do not steal a second slot from this session's other identity
            // or displace independent verification / an explicit help request.
            pick = eligible.then_some(t.id);
            break;
        }
        if eligible && pick.is_none() {
            pick = Some(t.id);
        }
    }
    let id = pick?;
    Some((
        data.tasks.iter().position(|t| t.id == id)?,
        open.remove(&id)?,
    ))
}

struct Choice<'a> {
    task: &'a Task,
    action: &'static str,
    idle: Vec<Candidate<'a>>,
}

/// Use the same graph when showing a recommendation and inside the pickup lock.
fn match_work<'a>(
    data: &'a TasksFile,
    agents: &'a AgentsFile,
    queue: &[(&'a Task, Placement<'a>)],
    ts: &str,
    capacity: &Capacity<'a>,
    offers: &BTreeMap<u64, offers::Delegation>,
) -> impl Iterator<Item = (Choice<'a>, Option<Candidate<'a>>)> {
    let mut choices = Vec::new();
    let ordinary = if offers.is_empty() {
        HashSet::new()
    } else {
        capacity.ordinary(queue)
    };
    for (t, place) in queue {
        let (rank, action, candidates) = if matches!(place.reason, Reason::Ready | Reason::Expired)
        {
            (
                task_rank(t),
                if t.workflow.is_some() {
                    "task_claim"
                } else {
                    "agent_work"
                },
                place.available.clone(),
            )
        } else if matches!(place.reason, Reason::Working)
            && let Some(plan) = current(data, t, ts)
            && let Some(role) = &plan.help_role
        {
            let helpers = agents
                .agents
                .iter()
                .filter(|a| {
                    a.state == AgentState::Active
                        && !registration_expired(a, ts)
                        && a.roles.contains(role)
                        && plan
                            .help_capability
                            .as_ref()
                            .is_none_or(|c| a.capabilities.contains(c))
                        && independent(data, t, &a.agent_id, Some(&a.session_id))
                })
                .map(|a| a.agent_id.as_str())
                .collect();
            (2, "task_comment_add", helpers)
        } else {
            continue;
        };
        let idle = capacity.idle(candidates);
        if !idle.is_empty() {
            choices.push((
                (priority_rank(t.priority), rank, idle.len(), t.id),
                action,
                idle,
                t,
            ));
        }
    }
    choices.sort_by_key(|c| c.0);
    // Match offered work last, for sessions that have no regular pickup.
    // Keep the existing "available" list specific to ordinary claims.
    let mut help = Vec::new();
    for (t, _) in queue {
        let Some(offer) = offers.get(&t.id) else {
            continue;
        };
        let idle = capacity.idle(
            agents
                .agents
                .iter()
                .filter(|a| {
                    !ordinary.contains(a.session_id.as_str()) && can_help(data, t, offer, a, ts)
                })
                .map(|a| a.agent_id.as_str())
                .collect(),
        );
        if !idle.is_empty() {
            help.push((
                (priority_rank(t.priority), 0, idle.len(), t.id),
                "agent_work",
                idle,
                t,
            ));
        }
    }
    help.sort_by_key(|c| c.0);
    choices.extend(help);
    let graph: Vec<_> = choices.iter().map(|c| c.2.as_slice()).collect();
    let matched = match_sessions(&graph);
    choices
        .into_iter()
        .map(|(_, action, idle, task)| Choice { task, action, idle })
        .zip(matched)
}

/// One suggestion per idle session and per task. Queue order is unchanged.
pub(super) fn recommend<'a>(
    data: &'a TasksFile,
    agents: &'a AgentsFile,
    queue: &[(&'a Task, Placement<'a>)],
    ts: &str,
) -> Recommendations<'a> {
    let mut capacity = capacity(data, agents, ts);
    // A runner waiting for its own list cannot accept an unrelated suggestion.
    // Exclude all its aliases here only. Real balanced pickup must still work
    // as soon as the dependency clears, including explicitly offered tasks.
    let waiting: HashSet<_> = agents
        .agents
        .iter()
        .filter(|a| a.current_plan_wait(ts).is_some())
        .map(|a| a.session_id.as_str())
        .filter(|session| !capacity.busy.contains(session))
        .collect();
    capacity.busy.extend(waiting.iter().copied());
    let offers = offers::open(data, agents, ts);
    let mut suggestions = BTreeMap::new();
    let mut next = BTreeMap::new();
    for (choice, matched) in match_work(data, agents, queue, ts, &capacity, &offers) {
        if let Some(Candidate { name, .. }) = matched {
            let Choice {
                task: t, action, ..
            } = choice;
            let mut advice = json!({"id":t.id,"action":action});
            if action == "task_comment_add" {
                advice["recipient"] = json!(t.claimed_by);
            }
            if let Some(offer) = offers.get(&t.id) {
                advice["balanced"] = json!(true);
                advice["accept_offers"] = json!(true);
                advice["offer"] = json!(offer);
            }
            next.insert(name, advice);
            suggestions.insert(t.id, name.to_owned());
        }
    }
    let offerable = if data.work.parents.is_empty() {
        BTreeMap::new()
    } else {
        let mut taken = capacity.ordinary(queue);
        taken.extend(next.keys().map(|name| capacity.sessions[name]));
        let spare: Vec<_> = agents
            .agents
            .iter()
            .filter(|a| {
                let session = a.session_id.as_str();
                !capacity.busy.contains(session) && !taken.contains(session)
            })
            .collect();
        offers::suggest(data, agents, queue, ts, &spare)
    };
    let roster = agents
        .agents
        .iter()
        .map(|a| {
            let name = a.agent_id.as_str();
            let mut row = json!({"agent":name,"roles":a.roles,"capabilities":a.capabilities,
            "state":if registration_expired(a,ts){"expired"}else{a.state.as_str()},
            "last_seen_at":a.last_seen_at,"expires_at":a.registration_expires_at,
            "held":capacity.held.remove(name).unwrap_or_default(),"next":next.remove(name)});
            if waiting.contains(a.session_id.as_str())
                && let Some(wait) = a.current_plan_wait(ts)
            {
                row["plan_wait"] = json!(wait);
            }
            row
        })
        .collect();
    capacity.busy.retain(|session| !waiting.contains(session));
    Recommendations {
        waiting_plans: waiting.len(),
        roster,
        suggestions,
        offers,
        offerable,
        busy: capacity.busy,
    }
}

pub(super) fn describe(entry: &mut Value, data: &TasksFile, t: &Task, ts: &str) {
    if let Some(plan) = current(data, t, ts) {
        entry["intent"] = json!(plan);
        entry["overlaps"] = json!(overlaps(data, t, plan, ts));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        store.project_create("p").unwrap();
        for (agent, session, roles, capabilities) in [
            ("dev", "s-dev", vec!["developer", "tester"], vec![]),
            ("other", "s-other", vec!["developer"], vec![]),
            ("alias", "s-dev", vec!["tester"], vec![]),
            ("qa", "s-qa", vec!["tester"], vec!["rust"]),
        ] {
            store
                .agent_register(
                    "p",
                    agent,
                    Some(session),
                    roles.into_iter().map(String::from).collect(),
                    capabilities.into_iter().map(String::from).collect(),
                    None,
                )
                .unwrap();
        }
        for subject in ["one", "two"] {
            store
                .task_create("p", subject, "", Some("pending"), None, None, None)
                .unwrap();
        }
        (dir, store)
    }

    fn act(store: &Store, agent: &str, action: Value) -> Result<Receipt> {
        let action = serde_json::from_value(action).unwrap();
        store
            .agent_work("p", agent, &format!("s-{agent}"), action)
            .map(Option::unwrap)
    }

    fn plan(id: u64, path: &str, topic: &str) -> Value {
        json!({"operation":"intent","id":id,"attempt":1,"summary":"Study shared checks",
               "paths":[path],"topics":[topic]})
    }

    #[test]
    fn balanced_pick_uses_only_a_legal_pair_at_the_best_priority() {
        let (root, store) = setup();
        let dir = root.path().join("p");
        let mut data = store.load_tasks(&dir, "p").unwrap();
        let mut agents = store.load_agents(&dir, "p").unwrap();
        agents
            .agents
            .retain(|a| matches!(a.agent_id.as_str(), "dev" | "qa"));
        let dev = agents.agents.iter().find(|a| a.agent_id == "dev").unwrap();
        let ts = now();
        let pick =
            |data: &TasksFile| balanced_pick(data, &agents, dev, &ts, &data.tasks[0], |_| true);
        data.tasks[1].work_type = WorkType::Development;
        // Only dev can take #2. The other session can pick up general work.
        assert_eq!(pick(&data), Some(2));
        assert_eq!(
            balanced_pick(&data, &agents, dev, &ts, &data.tasks[0], |t| t.id != 2),
            Some(1)
        );
        data.tasks[0].priority = Priority::High;
        assert_eq!(pick(&data), Some(1));
        data.tasks[0].priority = data.tasks[1].priority;
        data.tasks[1].blocked_by.push(1);
        assert_eq!(pick(&data), Some(1));
        data.tasks[1].blocked_by.clear();
        data.tasks[1].work_type = WorkType::Analysis;
        assert_eq!(pick(&data), Some(1));
        data.tasks[1].work_type = WorkType::General;
        data.tasks[1].owner = Some("qa".into());
        assert_eq!(pick(&data), Some(1));
        data.tasks[1].owner = Some("dev".into());
        assert_eq!(pick(&data), Some(2));
        data.tasks[0].owner = Some("dev".into());
        data.tasks[1].owner = None;
        assert_eq!(pick(&data), Some(1));
        store
            .task_workflow(
                "p",
                2,
                WorkflowAction::Start {
                    expected: "proof".into(),
                },
            )
            .unwrap();
        let verified = store.load_tasks(&dir, "p").unwrap();
        assert_eq!(pick(&verified), Some(1));
    }

    #[test]
    fn balanced_pick_never_borrows_an_alias_or_a_busy_session() {
        let (root, store) = setup();
        let dir = root.path().join("p");
        let mut data = store.load_tasks(&dir, "p").unwrap();
        let mut agents = store.load_agents(&dir, "p").unwrap();
        agents.agents.retain(|a| a.agent_id != "qa");
        let ts = now();
        let dev = agents.agents.iter().find(|a| a.agent_id == "dev").unwrap();
        data.tasks[1].work_type = WorkType::Testing;
        // Both dev and alias can test. Prefer the caller even when alias
        // sorts first, but do not borrow its role after dev loses it.
        assert_eq!(
            balanced_pick(&data, &agents, dev, &ts, &data.tasks[0], |_| true),
            Some(2)
        );
        agents
            .agents
            .iter_mut()
            .find(|a| a.agent_id == "dev")
            .unwrap()
            .roles
            .retain(|r| r != "tester");
        let dev = agents.agents.iter().find(|a| a.agent_id == "dev").unwrap();
        assert_eq!(
            balanced_pick(&data, &agents, dev, &ts, &data.tasks[0], |_| true),
            Some(1)
        );
        act(&store, "dev", json!({"operation":"take","id":2})).unwrap();
        let data = store.load_tasks(&dir, "p").unwrap();
        for a in &mut agents.agents {
            if a.agent_id == "dev" {
                a.session_id = "replacement".into();
            }
        }
        for reg in &agents.agents {
            let expected = (reg.agent_id == "other").then_some(1);
            assert_eq!(
                balanced_pick(&data, &agents, reg, &ts, &data.tasks[0], |_| true),
                expected
            );
        }
    }

    #[test]
    fn reassigns_analyst_to_cover_both_development_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::new(dir.path());
        s.project_create("p").unwrap();
        for (name, roles) in [
            ("a", vec!["analyst", "developer"]),
            ("b", vec!["analyst"]),
            ("c", vec!["developer"]),
        ] {
            s.agent_register(
                "p",
                name,
                None,
                roles.into_iter().map(String::from).collect(),
                vec![],
                None,
            )
            .unwrap();
        }
        for kind in ["analysis", "development", "development", "development"] {
            s.task_create_with_work_type(
                "p",
                kind,
                "",
                Some("pending"),
                None,
                None,
                None,
                Some(kind),
            )
            .unwrap();
        }
        let file = dir.path().join("p/tasks.json");
        let before = fs::read(&file).unwrap();
        let status = s.team_status("p", None).unwrap();
        let queue = &status["queue"];
        assert_eq!(queue[0]["suggested_agent"], "b");
        assert_eq!(queue[1]["suggested_agent"], "c");
        assert_eq!(queue[2]["suggested_agent"], "a");
        assert!(queue[3]["suggested_agent"].is_null());
        assert_eq!(status, s.team_status("p", None).unwrap());
        assert_eq!(before, fs::read(file).unwrap());
    }

    #[test]
    fn replacement_does_not_inherit_claim_or_free_old_alias() {
        let (_dir, s) = setup();
        act(&s, "dev", json!({"operation":"take","id":1})).unwrap();
        s.agent_deregister("p", "dev", "s-dev").unwrap();
        s.agent_register(
            "p",
            "dev",
            Some("new"),
            vec!["developer".into()],
            vec![],
            None,
        )
        .unwrap();
        let status = s.team_status("p", None).unwrap();
        assert_eq!(status["queue"][0]["reason"], "disconnected");
        assert_eq!(status["queue"][1]["suggested_agent"], "other");
        for agent in &status["agents"].as_array().unwrap()[0..2] {
            assert_eq!(agent["held"], json!([]));
            assert!(agent["next"].is_null());
        }
    }

    #[test]
    fn all_four_by_three_graphs_match_exhaustive_search() {
        // Each row can be skipped or use one free session. Prefer more covered
        // tasks, then the earliest covered rows in recommendation order.
        fn best(rows: &[u16], used: u16) -> (u32, u16) {
            let Some((&row, rest)) = rows.split_first() else {
                return (0, 0);
            };
            let mut result = best(rest, used);
            for bit in [1, 2, 4] {
                if row & !used & bit != 0 {
                    let (count, mask) = best(rest, used | bit);
                    result = result.max((count + 1, mask | (1 << rest.len())));
                }
            }
            result
        }
        for edges in 0..4096u16 {
            let rows = [0, 3, 6, 9].map(|shift| (edges >> shift) & 7);
            let options = rows.map(|row| {
                ["a", "b", "c"]
                    .into_iter()
                    .enumerate()
                    .filter(|(i, _)| row & (1 << i) != 0)
                    .map(|(_, name)| Candidate {
                        name,
                        session: name,
                    })
                    .collect::<Vec<_>>()
            });
            let result = match_sessions(&options.each_ref().map(Vec::as_slice));
            let mut seen = HashSet::new();
            let mut mask = 0u16;
            for (row, choice) in options.iter().zip(result) {
                mask <<= 1;
                if let Some(candidate) = choice {
                    assert!(row.iter().any(|c| c.name == candidate.name));
                    assert!(seen.insert(candidate.session));
                    mask |= 1;
                }
            }
            assert_eq!((mask.count_ones(), mask), best(&rows, 0), "{rows:?}");
        }
    }

    #[test]
    fn paths_are_advisory_and_expiry_clears_conflicts_and_help() {
        let (root, s) = setup();
        for (id, agent) in [(1, "dev"), (2, "other")] {
            act(&s, agent, json!({"operation":"take","id":id})).unwrap();
        }
        let before = s.task_get("p", 1).unwrap().task;
        let mut first = plan(1, "src/api/", "API");
        first["help_role"] = json!("tester");
        first["help_capability"] = json!("rust");
        act(&s, "dev", first.clone()).unwrap();
        let bytes = || fs::read(root.path().join("p/tasks.json")).unwrap();
        let saved = bytes();
        act(&s, "dev", first).unwrap();
        assert_eq!(saved, bytes());
        assert_eq!(s.task_get("p", 1).unwrap().task, before);
        assert!(
            act(&s, "other", plan(2, "src/api2", "other"))
                .unwrap()
                .overlaps
                .is_empty()
        );
        let overlap = act(&s, "other", plan(2, "Src/api/lib.rs", "other")).unwrap();
        assert_eq!(overlap.overlaps[0]["kind"], "path");
        assert_eq!(overlap.overlaps[0]["agent"], "dev");
        let overlap = act(&s, "other", plan(2, "docs/research.md", "api")).unwrap();
        assert_eq!(overlap.overlaps[0]["kind"], "topic");
        let status = s.team_status("p", None).unwrap();
        assert_eq!(status["queue"][0]["overlaps"][0]["id"], 2);
        assert_eq!(status["queue"][0]["suggested_agent"], "qa");
        assert_eq!(status["agents"][1]["held"], json!([1]));
        assert!(status["agents"][1]["next"].is_null());
        assert_eq!(
            status["agents"][3]["next"],
            json!({"action":"task_comment_add","id":1,"recipient":"dev"})
        );
        assert!(!status.to_string().contains("s-dev"));
        let dir = root.path().join("p");
        let mut data = s.load_tasks(&dir, "p").unwrap();
        data.tasks[0].lease_until = Some("2001-01-01T00:00:00Z".into());
        project_work::save(&dir, &mut data).unwrap();
        assert!(act(&s, "dev", plan(1, "src", "late")).is_err());
        let status = s.team_status("p", None).unwrap();
        assert!(status["queue"][0]["intent"].is_null());
        assert_eq!(status["queue"][1]["overlaps"], json!([]));
        assert_eq!(
            s.team_status("p", Some(1)).unwrap()["attempts"][0]["intent"]["topics"],
            json!(["api"])
        );
    }

    #[test]
    fn suggestions_do_not_assign_help_or_a_second_task_to_the_same_session() {
        let (_dir, s) = setup();
        act(&s, "dev", json!({"operation":"take","id":1})).unwrap();
        let mut request = plan(1, "src", "help");
        request["help_role"] = json!("tester");
        act(&s, "dev", request).unwrap();
        let report = s.team_status("p", None).unwrap();
        assert_eq!(report["queue"][0]["suggested_agent"], "qa");
        assert_eq!(report["queue"][1]["suggested_agent"], "other");
        assert!(report["agents"][0]["next"].is_null());
        assert!(report["agents"][1]["next"].is_null());
        act(
            &s,
            "dev",
            json!({"operation":"release","id":1,"attempt":1,"reason":"ready"}),
        )
        .unwrap();
        let report = s.team_status("p", None).unwrap();
        let assigned: Vec<_> = report["queue"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["suggested_agent"].as_str().unwrap())
            .collect();
        assert_eq!(assigned, ["alias", "other"]);
    }

    #[test]
    fn invalid_scopes_and_stale_writers_cannot_change_an_attempt() {
        let (dir, s) = setup();
        act(&s, "dev", json!({"operation":"take","id":1})).unwrap();
        let before = fs::read(dir.path().join("p/tasks.json")).unwrap();
        for path in [
            "", "/root", "../file", "x/./y", "x//y", "x:y", "x\\y", "x\ny",
        ] {
            assert!(act(&s, "dev", plan(1, path, "test")).is_err());
        }
        let mut invalid = plan(1, "src", "test");
        invalid["help_capability"] = json!("rust");
        assert!(act(&s, "dev", invalid).is_err());
        assert!(act(&s, "other", plan(1, "src", "test")).is_err());
        let mut stale = plan(1, "src", "test");
        stale["attempt"] = json!(2);
        assert!(act(&s, "dev", stale).is_err());
        assert_eq!(fs::read(dir.path().join("p/tasks.json")).unwrap(), before);
    }

    #[test]
    fn verified_work_suggests_only_an_independent_free_tester_and_fences_plans() {
        let (_dir, s) = setup();
        s.task_workflow(
            "p",
            1,
            WorkflowAction::Start {
                expected: "ok".into(),
            },
        )
        .unwrap();
        s.task_claim_with_session("p", 1, "dev", true, None, Some("s-dev"))
            .unwrap();
        act(&s, "dev", plan(1, "src", "test")).unwrap();
        s.task_workflow(
            "p",
            1,
            WorkflowAction::Submit {
                revision: "rev".into(),
                summary: "ready ".repeat(600),
                worker: Worker {
                    agent: "dev".into(),
                    session: "s-dev".into(),
                    attempt: 1,
                },
            },
        )
        .unwrap();
        assert!(act(&s, "dev", plan(1, "src", "test")).is_err());
        let status = s.team_status("p", None).unwrap();
        assert_eq!(status["queue"][0]["available"], json!(["qa"]));
        let brief = s.task_context("p", 1, Some(500)).unwrap();
        assert!(brief.truncated && brief.chars <= 500);
        assert!(brief.text.contains("Ревизия rev") && brief.text.contains("Ожидается ok"));
        assert_eq!(
            status["agents"][3]["next"],
            json!({"id":1,"action":"task_claim"})
        );
        assert_ne!(status["queue"][1]["suggested_agent"], "qa");
        assert_eq!(
            s.task_next("p", "alias", None, true)
                .unwrap()
                .unwrap()
                .task
                .id,
            2
        );
        s.task_claim_with_session("p", 1, "qa", true, None, Some("s-qa"))
            .unwrap();
        let mut next = plan(1, "src", "test");
        next["attempt"] = json!(2);
        act(&s, "qa", next).unwrap();
        assert!(s.team_status("p", None).unwrap()["agents"][3]["next"].is_null());
        s.agent_deregister("p", "qa", "s-qa").unwrap();
        assert_eq!(
            s.team_status("p", None).unwrap()["queue"][0]["reason"],
            "disconnected"
        );
        let t = s.task_get("p", 1).unwrap().task;
        assert!(!t.human_accepted);
        assert_eq!(t.workflow.unwrap().candidate.unwrap().revision, "rev");
    }

    #[test]
    fn implicit_session_cannot_bypass_independence_or_recovery() {
        let (root, s) = setup();
        act(&s, "dev", json!({"operation":"take","id":1})).unwrap();
        act(
            &s,
            "dev",
            json!({"operation":"handoff","id":1,"attempt":1,"to":"testing","summary":"verify"}),
        )
        .unwrap();
        assert_eq!(
            s.task_next("p", "alias", None, true)
                .unwrap()
                .unwrap()
                .task
                .id,
            2
        );
        assert!(
            s.task_claim_with_session("p", 1, "alias", true, None, None)
                .is_err()
        );
        act(&s, "qa", json!({"operation":"take","id":1})).unwrap();
        let dir = root.path().join("p");
        let mut data = s.load_tasks(&dir, "p").unwrap();
        data.tasks[0].lease_until = Some("2001-01-01T00:00:00Z".into());
        project_work::save(&dir, &mut data).unwrap();
        let entry = &s.team_status("p", None).unwrap()["queue"][0];
        assert_eq!(entry["recovery_candidates"], json!(["qa"]));
        let req = serde_json::from_value(json!({
            "previous_status":"in_progress","previous_type":"testing","previous_owner":null,
            "work_type":"testing","owner":"alias","recover":entry["recovery"]
        }))
        .unwrap();
        assert!(s.queue_for_team("p", 1, req).is_err());
    }

    #[test]
    fn runner_resume_cannot_bypass_the_limit_or_renew_the_rejected_session() {
        let (root, s) = setup();
        act(&s, "other", json!({"operation":"take","id":1})).unwrap();
        act(
            &s,
            "other",
            json!({"operation":"handoff","id":1,"attempt":1,
            "to":"development","summary":"test input"}),
        )
        .unwrap();
        let dev = s
            .agent_list("p")
            .unwrap()
            .into_iter()
            .find(|r| r.agent_id == "dev")
            .unwrap();
        s.remember_local("p", &dev).unwrap();
        act(&s, "dev", json!({"operation":"take","id":1})).unwrap();
        let snapshot = || {
            ["tasks.json", "agents.json"]
                .map(|file| fs::read(root.path().join("p").join(file)).unwrap())
        };
        let before = snapshot();
        let resume = |limit| s.resume_attempt("p", "dev", 1, 2, Some("developer"), Some(limit));
        assert!(resume(1).unwrap_err().to_string().contains("handoff limit"));
        assert_eq!(snapshot(), before);
        assert_eq!(resume(2).unwrap().attempt, 3);
        assert!(
            act(
                &s,
                "dev",
                json!({"operation":"intent","id":1,"attempt":2,"summary":"late"})
            )
            .is_err()
        );
    }

    #[test]
    fn handoff_cap_survives_release_and_skips_only_exhausted_cards() {
        let (root, s) = setup();
        let handoff = |attempt| {
            json!({"operation":"handoff","id":1,"attempt":attempt,
                                      "to":"development","summary":"existing evidence"})
        };
        act(&s, "dev", json!({"operation":"take","id":1})).unwrap();
        act(&s, "dev", handoff(1)).unwrap();
        act(
            &s,
            "other",
            json!({"operation":"take","id":1,"max_handoffs":2}),
        )
        .unwrap();
        act(
            &s,
            "other",
            json!({"operation":"release","id":1,"attempt":2,"reason":"interrupted"}),
        )
        .unwrap();
        act(
            &s,
            "dev",
            json!({"operation":"take","id":1,"max_handoffs":2}),
        )
        .unwrap();
        act(&s, "dev", handoff(3)).unwrap();
        let restarted = Store::new(root.path());
        let queue = restarted.team_status("p", None).unwrap();
        assert_eq!(queue["queue"][0]["handoffs"], 2);
        assert_eq!(queue["queue"][0]["repeated_stage"], true);
        let file = root.path().join("p/tasks.json");
        let old = fs::read(&file).unwrap();
        for limit in [0, 1, 2] {
            assert!(
                act(
                    &restarted,
                    "other",
                    json!({"operation":"take","id":1,"max_handoffs":limit})
                )
                .is_err()
            );
        }
        assert_eq!(fs::read(file).unwrap(), old);
        let next = act(
            &restarted,
            "other",
            json!({"operation":"take","max_handoffs":2}),
        )
        .unwrap();
        assert_eq!(next.id, 2);
        let manual = act(
            &restarted,
            "dev",
            json!({"operation":"take","id":1,"context_chars":1200}),
        )
        .unwrap();
        assert_eq!(manual.attempt, 4);
        assert!(manual.context.unwrap().text.contains("existing evidence"));
    }
}
