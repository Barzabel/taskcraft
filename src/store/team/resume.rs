//! Explicit restart of an interrupted attempt. Only the local CLI records or uses
//! a registration fingerprint. A copied project alone cannot opt into a restart.
use super::*;

struct Interrupted<'a> {
    agent: &'a str,
    session: &'a str,
    number: u64,
    saved: Option<&'a workspace::Snapshot>,
}

fn interrupted<'a>(data: &'a TasksFile, t: &'a Task) -> Option<Interrupted<'a>> {
    if t.status != Status::InProgress {
        return None;
    }
    if let Some(flow) = &t.workflow {
        let a = flow.attempts.last()?;
        return (a.outcome.is_none()
            && a.work_type == t.work_type
            && t.claimed_by.as_ref() == Some(&a.agent))
        .then(|| Interrupted {
            agent: &a.agent,
            session: &a.session,
            number: a.id,
            saved: flow.attempts.iter().rev().find_map(|a| a.evidence.as_ref()),
        });
    }
    let a = data.work.assignments.get(&t.id)?.last()?;
    a.matches_claim(t).then_some(Interrupted {
        agent: &a.agent,
        session: &a.session,
        number: a.number,
        saved: a.evidence.as_ref().or(a.start.as_ref()),
    })
}

fn fingerprint(agent: &str, session: &str) -> String {
    crate::sha256::hex(format!("{agent}\0{session}").as_bytes())
}

impl Store {
    pub fn remember_local(&self, project: &str, reg: &AgentRegistration) -> Result<()> {
        let dir = self.local_dir(project)?.join("registrations");
        fs::create_dir_all(&dir)?;
        let _lock = acquire_lock(&dir)?;
        write_json_atomic(
            &dir,
            &fingerprint(&reg.agent_id, &reg.session_id),
            &reg.registered_at,
        )
    }

    fn has_marker(
        &self,
        project: &str,
        agent: &str,
        session: &str,
        registered_at: Option<&str>,
    ) -> Result<bool> {
        let file = self
            .local_dir(project)?
            .join("registrations")
            .join(fingerprint(agent, session));
        match fs::read(&file) {
            Ok(raw) => Ok(serde_json::from_slice::<String>(&raw)
                .is_ok_and(|at| registered_at.is_none_or(|date| date == at))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub fn local_registration(&self, project: &str, agent: &str) -> Result<AgentRegistration> {
        validate_agent(agent)?;
        let agents = self.load_agents(&self.project_dir(project)?, project)?;
        self.local_from_registry(project, agent, &agents).cloned()
    }

    pub(super) fn local_from_registry<'a>(
        &self,
        project: &str,
        agent: &str,
        agents: &'a AgentsFile,
    ) -> Result<&'a AgentRegistration> {
        let reg = agents
            .agents
            .iter()
            .find(|r| r.agent_id == agent)
            .ok_or_else(|| conflict("no registration to resume"))?;
        if !self.has_marker(project, agent, &reg.session_id, Some(&reg.registered_at))? {
            return Err(conflict("no matching local registration for this project"));
        }
        Ok(reg)
    }

    fn can_resume(
        &self,
        project: &str,
        data: &TasksFile,
        agents: &AgentsFile,
        t: &Task,
        old: &Interrupted<'_>,
    ) -> Result<bool> {
        let Some(reg) = agents.agents.iter().find(|r| r.agent_id == old.agent) else {
            return Ok(false);
        };
        let capability = data
            .work
            .assignments
            .get(&t.id)
            .and_then(|h| h.last())
            .filter(|a| a.matches_claim(t))
            .and_then(|a| a.delegation.as_ref()?.capability.as_ref());
        Ok(!has_runner_call(data, t.id)
            && reg.state == AgentState::Active
            && compatible(t, reg)
            && capability.is_none_or(|c| reg.capabilities.contains(c))
            && independent(data, t, old.agent, Some(&reg.session_id))
            && blockers_done(&data.tasks, t)
            && self.has_marker(project, old.agent, old.session, None)?
            && self.has_marker(
                project,
                old.agent,
                &reg.session_id,
                Some(&reg.registered_at),
            )?)
    }

    /// Read-only. Show the registration, lease, saved checkpoint and any checkout drift together.
    pub fn resume_preview(
        &self,
        project: &str,
        agent: Option<&str>,
        id: Option<u64>,
    ) -> Result<Value> {
        let dir = self.project_dir(project)?;
        let data = self.load_tasks(&dir, project)?;
        let agents = self.load_agents(&dir, project)?;
        let ts = now();
        let (current, warning) = match self.snapshot(project) {
            Ok(s) => (s, None),
            Err(e) => (None, Some(e.to_string())),
        };
        let mut work = vec![];
        for t in &data.tasks {
            let Some(old) = interrupted(&data, t) else {
                continue;
            };
            if id.is_some_and(|n| n != t.id) || agent.is_some_and(|a| a != old.agent) {
                continue;
            }
            let mut item = queue_entry(&data, &agents, t, &ts, placement(&data, &agents, t, &ts));
            item["can_resume"] =
                json!(warning.is_none() && self.can_resume(project, &data, &agents, t, &old)?);
            item["saved"] = json!(old.saved);
            if t.workflow.is_none()
                && let Some((attempt, entry)) = checkpoint::latest_entry(&data, t.id)
            {
                item["latest_checkpoint"] = json!(entry.summary(attempt));
                item["checkpoint_origin"] = entry.origin(attempt, current.as_ref());
            }
            item["same_clean_checkout"] =
                json!(old.saved.zip(current.as_ref()).map(|(a, b)| a.matches(b)));
            item["registration_expired"] =
                json!(presence::binding(&data, &agents, t, &ts) != "current");
            work.push(item);
        }
        Ok(
            json!({"project":project,"work":work,"current":current,"warning":warning,
            "brief":self.team_view(project,None,Some(3000))?["text"]}),
        )
    }

    /// Always issue a new attempt number. Even if the old process wakes up in the
    /// same session it cannot finish or checkpoint the resumed work.
    pub fn resume_attempt(
        &self,
        project: &str,
        agent: &str,
        id: u64,
        attempt: u64,
        runner_role: Option<&str>,
        max_handoffs: Option<usize>,
    ) -> Result<Receipt> {
        validate_agent(agent)?;
        let dir = self.project_dir(project)?;
        let snapshot = self.snapshot(project)?;
        let lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let mut agents = self.load_agents(&dir, project)?;
        let ts = now();
        let idx = data
            .tasks
            .iter()
            .position(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.into()))?;
        let t = &data.tasks[idx];
        let old = interrupted(&data, t)
            .filter(|a| a.agent == agent && a.number == attempt)
            .ok_or_else(|| conflict("stale restart request. Check agent resume again"))?;
        if has_runner_call(&data, id) {
            return Err(pending_call_error());
        }
        if !self.can_resume(project, &data, &agents, t, &old)? {
            return Err(conflict(
                "restart requires a matching local registration, role, capability and resolved dependencies",
            ));
        }
        if limit_reached(&data, id, max_handoffs) {
            return Err(conflict(
                "handoff limit reached; inspect team_status history before continuing",
            ));
        }
        let reg = agents
            .agents
            .iter_mut()
            .find(|r| r.agent_id == agent)
            .expect("checked above");
        if let Some(role) = runner_role
            && (t.workflow.is_some()
                || !reg.roles.iter().any(|r| r == role)
                || !allowed_claimant_roles(t.work_type).contains(&role))
        {
            return Err(conflict(
                "agent run requires an ordinary attempt for the registered role",
            ));
        }
        let registration_ttl = current_registration_ttl(reg).max(DEFAULT_REGISTRATION_TTL_SECS);
        if registration_expired(reg, &ts) {
            reg.session_id = uuid::Uuid::new_v4().to_string();
            reg.registration_id = Some(uuid::Uuid::new_v4().to_string());
            reg.registered_at = ts.clone();
            self.remember_local(project, reg)?;
        }
        reg.plan_wait = None;
        reg.last_seen_at = ts.clone();
        reg.registration_expires_at =
            lease_until_from(&ts, registration_ttl).expect("UTC timestamp");
        let expired = lease_expired(t, &ts);
        let until = t
            .lease_until
            .as_deref()
            .filter(|_| expired)
            .unwrap_or(&ts)
            .to_owned();
        let t = &mut data.tasks[idx];
        let number = if let Some(flow) = &mut t.workflow {
            let ttl = flow
                .attempts
                .last()
                .expect("interrupted attempt")
                .renew(&mut t.lease_until, &ts)?;
            flow.close(
                if expired {
                    workflow::Outcome::Expired
                } else {
                    workflow::Outcome::Resumed
                },
                &until,
            );
            flow.begin(agent, &reg.session_id, t.work_type, &ts, ttl);
            flow.attempts.last().expect("began").id
        } else {
            let items = data
                .work
                .assignments
                .get_mut(&id)
                .expect("ordinary history");
            let previous = items.last_mut().expect("ordinary attempt");
            previous.outcome = Some(if expired { "expired" } else { "resumed" }.into());
            previous.ended_at = Some(until);
            let ttl = previous.ttl;
            let delegation = previous.delegation.clone();
            // #99: monotonic across compaction — the last surviving number is
            // the high-water mark, not the (possibly compacted) history length.
            let number = previous.number + 1;
            items.push(Assignment {
                number,
                agent: agent.into(),
                session: reg.session_id.clone(),
                runner_registration_id: runner_role.and(reg.registration_id.clone()),
                work_type: t.work_type,
                started_at: ts.clone(),
                ttl,
                notes: vec![],
                checkpoints: vec![],
                outcome: None,
                ended_at: None,
                start: snapshot,
                evidence: None,
                usage: vec![],
                report_recovery: None,
                runner_call: None,
                delegation,
                offers: vec![],
                progress: Default::default(),
                intent: None,
            });
            t.lease_until = lease_until_from(&ts, ttl);
            number
        };
        t.claimed_at = Some(ts.clone());
        t.updated_at = ts;
        // A crash between the two saves is retryable. The old session's fingerprint
        // and old attempt remain valid for resume, but cannot authorize a worker write.
        write_json_atomic(&dir, "agents.json", &agents)?;
        project_work::save(&dir, &mut data)?;
        drop(lock);
        Ok(self.pickup(&data, &data.tasks[idx], number, Some(6000)))
    }
}
