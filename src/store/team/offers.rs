//! Explicit consent to hand a named child to a helper, scoped to one live attempt.
use super::*;

const MAX_CHILDREN: usize = 16;

#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub(super) struct Offer {
    pub(super) id: u64,
    fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    registration_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) capability: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(super) struct Delegation {
    pub(super) parent: u64,
    pub(super) attempt: u64,
    pub(super) agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) capability: Option<String>,
}

fn live_parent(data: &TasksFile, parent: &Task, a: &Assignment, ts: &str) -> bool {
    a.matches_claim(parent)
        && parent.lease_until.is_some()
        && !lease_expired(parent, ts)
        && parent.owner.as_ref().is_none_or(|owner| owner == &a.agent)
        && a.runner_call.is_none()
        && blockers_done(&data.tasks, parent)
}

fn registered<'a>(
    agents: &'a AgentsFile,
    parent: &Task,
    a: &Assignment,
    ts: &str,
) -> Option<&'a AgentRegistration> {
    agents.agents.iter().find(|reg| {
        reg.agent_id == a.agent && reg.session_id == a.session && active_for(parent, reg, ts)
    })
}

fn ready(data: &TasksFile, parent: u64, agent: &str, child: &Task) -> bool {
    let id = child.id;
    id != parent
        && data.work.parents.get(&id) == Some(&parent)
        && child.owner.as_deref() == Some(agent)
        && child.status == Status::Pending
        && matches!(
            child.work_type,
            WorkType::General | WorkType::Analysis | WorkType::Design | WorkType::Development
        )
        && child.claimed_by.is_none()
        && child.claimed_at.is_none()
        && child.lease_until.is_none()
        && child.workflow.is_none()
        && child.repeat.is_none()
        && child.recurring_from.is_none()
        && child.reviewer.is_none()
        && !child.human_accepted
        && child.pr_watch.is_none()
        && child.result.is_empty()
        && data.work.assignments.get(&id).is_none_or(Vec::is_empty)
        && !data.work.parents.values().any(|p| *p == id)
        && data.work.fresh_for_offer(id)
        && blockers_done(&data.tasks, child)
}

/// Read-only hints for a busy owner. A suggestion never grants the helper
/// access, and replacing an already published set is always a deliberate act.
pub(super) fn suggest(
    data: &TasksFile,
    agents: &AgentsFile,
    queue: &[(&Task, Placement<'_>)],
    ts: &str,
    spare: &[&AgentRegistration],
) -> BTreeMap<u64, Vec<u64>> {
    let mut hints = BTreeMap::<u64, Vec<u64>>::new();
    if spare.is_empty() {
        return hints;
    }
    for (child, place) in queue {
        let Some(&id) = data.work.parents.get(&child.id) else {
            continue;
        };
        if !matches!(place.reason, Reason::Ready)
            || hints.get(&id).is_some_and(|v| v.len() >= MAX_CHILDREN)
        {
            continue;
        }
        let Some(a) = data.work.assignments.get(&id).and_then(|h| h.last()) else {
            continue;
        };
        if !ready(data, id, &a.agent, child) || !spare.iter().any(|reg| active_for(child, reg, ts))
        {
            continue;
        }
        if let Some(parent) = data.tasks.iter().find(|p| p.id == id)
            && live_parent(data, parent, a, ts)
            && let Some(reg) = registered(agents, parent, a, ts)
            && !a
                .offers
                .iter()
                .any(|o| o.registration_id == reg.registration_id)
        {
            hints.entry(id).or_default().push(child.id);
        }
    }
    hints
}

fn fingerprint(data: &TasksFile, parent: u64, agent: &str, id: u64) -> Option<String> {
    let child = data.tasks.iter().find(|t| t.id == id)?;
    if !ready(data, parent, agent, child) {
        return None;
    }
    // The stored card includes attachment metadata. Source links and their
    // revision live separately; never read external files under the task lock.
    let bytes = serde_json::to_vec(&(parent, child, data.work.sources.get(&id))).ok()?;
    Some(crate::sha256::hex(&bytes))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn publish(
    data: &mut TasksFile,
    agents: &AgentsFile,
    reg: &AgentRegistration,
    ts: &str,
    id: u64,
    attempt: u64,
    children: &[u64],
    capability: Option<&str>,
) -> Result<bool> {
    let parent = data
        .tasks
        .iter()
        .find(|t| t.id == id)
        .ok_or_else(|| StoreError::TaskNotFound(id, data.project.clone()))?;
    let a = data
        .work
        .assignments
        .get(&id)
        .and_then(|h| h.last())
        .filter(|a| {
            a.number == attempt
                && a.agent == reg.agent_id
                && a.session == reg.session_id
                && live_parent(data, parent, a, ts)
                && registered(agents, parent, a, ts) == Some(reg)
        })
        .ok_or_else(|| conflict("offering work requires your live ordinary parent attempt"))?;
    if children.len() > MAX_CHILDREN || (children.is_empty() && capability.is_some()) {
        return Err(conflict(
            "offer up to 16 children or withdraw without a capability",
        ));
    }
    if let Some(name) = capability {
        normalize_capabilities(vec![name.into()])?;
    }
    let mut ids = children.to_vec();
    ids.sort_unstable();
    if ids.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(conflict("duplicate child in offer"));
    }
    let mut offers = Vec::with_capacity(ids.len());
    for child in ids {
        let fingerprint = fingerprint(data, id, &a.agent, child)
            .ok_or_else(|| conflict("offer requires an owned, ready, unstarted direct leaf"))?;
        offers.push(Offer {
            id: child,
            fingerprint,
            registration_id: reg.registration_id.clone(),
            capability: capability.map(str::to_owned),
        });
    }
    if a.offers == offers {
        return Ok(false);
    }
    data.work
        .assignments
        .get_mut(&id)
        .and_then(|h| h.last_mut())
        .expect("validated parent")
        .offers = offers;
    Ok(true)
}

pub(super) fn open(data: &TasksFile, agents: &AgentsFile, ts: &str) -> BTreeMap<u64, Delegation> {
    let mut open = BTreeMap::new();
    for (&id, history) in &data.work.assignments {
        let Some(a) = history.last().filter(|a| !a.offers.is_empty()) else {
            continue;
        };
        let Some(parent) = data.tasks.iter().find(|t| t.id == id) else {
            continue;
        };
        let Some(reg) =
            registered(agents, parent, a, ts).filter(|_| live_parent(data, parent, a, ts))
        else {
            continue;
        };
        for offer in &a.offers {
            if offer.registration_id == reg.registration_id
                && fingerprint(data, id, &a.agent, offer.id).as_ref() == Some(&offer.fingerprint)
            {
                open.insert(
                    offer.id,
                    Delegation {
                        parent: id,
                        attempt: a.number,
                        agent: a.agent.clone(),
                        capability: offer.capability.clone(),
                    },
                );
            }
        }
    }
    open
}

/// Revoke on the first saved change, even if a later write restores the
/// previous text or parent within the same timestamp second.
pub(in crate::store) fn prune(data: &mut TasksFile) {
    let ts = now();
    let mut stale = Vec::new();
    for (&id, history) in &data.work.assignments {
        let Some(a) = history.last().filter(|a| !a.offers.is_empty()) else {
            continue;
        };
        let live = data
            .tasks
            .iter()
            .find(|t| t.id == id)
            .is_some_and(|t| live_parent(data, t, a, &ts));
        for offer in &a.offers {
            if !live
                || fingerprint(data, id, &a.agent, offer.id).as_ref() != Some(&offer.fingerprint)
            {
                stale.push((id, offer.id));
            }
        }
    }
    for (parent, child) in stale {
        if let Some(a) = data
            .work
            .assignments
            .get_mut(&parent)
            .and_then(|h| h.last_mut())
        {
            a.offers.retain(|offer| offer.id != child);
        }
    }
}

#[cfg(test)]
mod tests;
