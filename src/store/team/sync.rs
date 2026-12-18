//! Read-only personal and team summary for a live registration.
use super::*;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SyncRequest {
    pub project: String,
    pub agent: String,
    pub session: String,
    /// Maximum entries per list (1..50, default 3).
    #[schemars(range(min = 1, max = 50))]
    pub limit: Option<usize>,
}

impl Store {
    pub fn agent_sync(&self, req: SyncRequest) -> Result<Value> {
        self.sync_summary(&req.project, &req.agent, Some(&req.session), req.limit)
    }

    pub fn agent_sync_local(
        &self,
        project: &str,
        agent: &str,
        limit: Option<usize>,
    ) -> Result<Value> {
        self.sync_summary(project, agent, None, limit)
    }

    // Read once per file; comments can still arrive between reads. Never take a writer lock.
    fn sync_summary(
        &self,
        project: &str,
        agent: &str,
        session: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Value> {
        validate_agent(agent)?;
        let limit = limit.unwrap_or(3);
        if !(1..=inbox::PAGE_LIMIT).contains(&limit) {
            return Err(StoreError::InvalidQuery("expected limit 1..50".into()));
        }
        let dir = self.project_dir(project)?;
        let agents = self.load_agents(&dir, project)?;
        let reg = match session {
            Some(session) => {
                validate_session_id(session)?;
                &agents.agents[Self::agent_session_index(&agents, agent, session)?]
            }
            None => self.local_from_registry(project, agent, &agents)?,
        };
        let ts = now();
        if registration_expired(reg, &ts) {
            return Err(StoreError::AgentSessionExpired(agent.into()));
        }
        let data = self.load_tasks(&dir, project)?;
        let mut inbox = Self::project_inbox(
            &dir,
            &data,
            &agents,
            agent,
            &inbox::comment_files(&dir)?,
            (limit, None),
        );
        let unavailable = inbox.unavailable.len();
        inbox.unavailable.truncate(limit);
        let queue = placements(&data, &agents, &ts);
        let coordination::Recommendations {
            roster,
            suggestions: suggested,
            busy,
            offers,
            offerable,
        } = coordination::recommend(&data, &agents, &queue, &ts);
        let mut registrations =
            BTreeMap::from([("active", 0usize), ("draining", 0), ("expired", 0)]);
        let mut active = HashSet::new();
        let mut next = Value::Null;
        let mut advice = BTreeMap::new();
        for a in &agents.agents {
            let state = if registration_expired(a, &ts) {
                "expired"
            } else {
                a.state.as_str()
            };
            *registrations.entry(state).or_default() += 1;
            if state == "active" {
                active.insert(a.session_id.as_str());
            }
        }
        for row in &roster {
            if row["agent"] == agent {
                next = row["next"].clone();
            }
            if let Some(id) = row["next"]["id"].as_u64() {
                advice.insert(id, &row["next"]);
            }
        }
        let busy = active.intersection(&busy).count();
        let mut nested_cut = false;
        let mut held = Vec::new();
        let mut attention = Vec::new();
        let mut suggestions = Vec::new();
        let (mut held_count, mut attention_count) = (0usize, 0usize);
        let mut counts = BTreeMap::<String, usize>::new();
        for (task, place) in queue {
            let last = data
                .work
                .assignments
                .get(&task.id)
                .and_then(|items| items.last());
            let reason = json!(place.reason);
            let alert = progress::alert(&data, task, &ts, &place);
            *counts
                .entry(reason.as_str().expect("queue reason").to_owned())
                .or_default() += 1;
            if task.claimed_by.as_deref() == Some(agent)
                && !lease_expired(task, &ts)
                && presence::binding(&data, &agents, task, &ts) == "current"
            {
                held_count += 1;
                if held.len() < limit {
                    let attempt = task
                        .workflow
                        .as_ref()
                        .and_then(|w| w.attempts.last())
                        .map(|a| a.id)
                        .or_else(|| {
                            data.work
                                .assignments
                                .get(&task.id)?
                                .last()
                                .map(|a| a.number)
                        });
                    let mut item = json!({"id":task.id,"attempt":attempt,"lease_until":task.lease_until,
                        "verified":task.workflow.is_some(),"subject":knowledge::shorten(&task.subject,120)});
                    if let Some(a) = last {
                        a.show_runner_call(&mut item);
                        let children = a
                            .offers
                            .iter()
                            .filter(|o| offers.get(&o.id).is_some_and(|d| d.parent == task.id))
                            .map(|o| o.id)
                            .collect::<Vec<_>>();
                        if !children.is_empty() {
                            nested_cut |= children.len() > limit;
                            item["offered_child_count"] = json!(children.len());
                            item["offered_children"] =
                                json!(&children[..children.len().min(limit)]);
                        }
                        if a.matches_claim(task)
                            && let Some(delegation) = &a.delegation
                        {
                            item["delegation"] = json!(delegation);
                        }
                    }
                    if let Some(alert) = &alert {
                        item["progress_alert"] = alert.clone();
                    }
                    if let Some(ids) = offerable.get(&task.id) {
                        nested_cut |= ids.len() > limit;
                        item["offerable_children"] = json!(&ids[..ids.len().min(limit)]);
                    }
                    held.push(item);
                }
            }
            if suggestions.len() < limit
                && let Some(name) = suggested.get(&task.id)
            {
                let mut item = advice[&task.id].clone();
                item["agent"] = json!(name);
                suggestions.push(item);
            }
            let help = coordination::current(&data, task, &ts).and_then(|i| i.help_role.as_ref());
            let wait = project_work::critical::current_wait(&data, task, &ts);
            let signal = match place.reason {
                Reason::Working if help.is_some() => json!("help"),
                Reason::Working if wait.is_some() => json!("wait"),
                _ if alert.is_some() => json!("progress"),
                Reason::Ready if task.work_type == WorkType::Testing => json!("testing"),
                Reason::Ready | Reason::Working => continue,
                _ => reason,
            };
            attention_count += 1;
            if attention.len() < limit {
                let mut item = json!({"id":task.id,"reason":signal,"work_type":task.work_type});
                if let Some(alert) = alert {
                    item["progress_alert"] = alert;
                }
                if let Some(a) = last {
                    a.show_runner_call(&mut item);
                    if let Some(report) = a.report_recovery.as_ref().filter(|r| r.pending()) {
                        item["report_recovery"] = report.public_view(false);
                    }
                    if item.get("runner_call").is_some() || item.get("report_recovery").is_some() {
                        item["attempt"] = json!(a.number);
                    }
                }
                if matches!(place.reason, Reason::Dependencies) {
                    let count = place.blockers.len();
                    nested_cut |= count > limit;
                    item["blocker_count"] = json!(count);
                    item["blockers"] = json!(&place.blockers[..count.min(limit)]);
                }
                if let Some(role) = help {
                    item["help_role"] = json!(role);
                    item["recipient"] = json!(task.claimed_by);
                }
                if let Some(wait) = wait {
                    item["wait_reason"] = json!(wait);
                }
                attention.push(item);
            }
        }
        let truncated = nested_cut
            || inbox
                .requests
                .as_ref()
                .is_some_and(|r| r.next_after.is_some())
            || [
                held_count,
                attention_count,
                suggested.len(),
                inbox.unread,
                unavailable,
            ]
            .into_iter()
            .any(|n| n > limit);
        Ok(json!({
            "project":project,"agent":agent,"as_of":ts,"state":reg.state.as_str(),
            "last_seen_at":reg.last_seen_at,"expires_at":reg.registration_expires_at,
            "held":held,"next":next,"inbox":inbox,"attention":attention,"suggestions":suggestions,
            "truncated":truncated,"partial":unavailable>0,
            "counts":{"queue":counts,"registrations":registrations,"busy":busy,"idle":active.len()-busy,
                "held":held_count,"attention":attention_count,"suggestions":suggested.len(),"unavailable":unavailable}
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "private-registration";

    fn setup() -> (tempfile::TempDir, Store) {
        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path());
        store.project_create("p").unwrap();
        store
            .agent_register("p", "a", Some(SECRET), vec!["agent".into()], vec![], None)
            .unwrap();
        for subject in ["first", "second", "third", "fourth"] {
            store
                .task_create("p", subject, "", None, None, None, None)
                .unwrap();
        }
        (root, store)
    }

    fn request() -> SyncRequest {
        SyncRequest {
            project: "p".into(),
            agent: "a".into(),
            session: SECRET.into(),
            limit: None,
        }
    }

    #[test]
    fn strict_read_only_request_checks_registration_and_limit() {
        let (root, store) = setup();
        let mut input = json!({"project":"p","agent":"a","session":SECRET});
        for field in ["ack", "wait_ms", "local", "action"] {
            input[field] = json!([]);
            assert!(serde_json::from_value::<SyncRequest>(input.clone()).is_err());
            input.as_object_mut().unwrap().remove(field);
        }
        input.as_object_mut().unwrap().remove("session");
        assert!(serde_json::from_value::<SyncRequest>(input).is_err());
        for limit in [0, 1, 50, 51] {
            assert_eq!(
                store
                    .agent_sync(SyncRequest {
                        limit: Some(limit),
                        ..request()
                    })
                    .is_ok(),
                (1..=50).contains(&limit)
            );
        }
        assert!(matches!(
            store.agent_sync(SyncRequest {
                session: "other".into(),
                ..request()
            }),
            Err(StoreError::AgentSessionMismatch(_))
        ));
        assert!(store.agent_sync_local("p", "a", None).is_err());
        store.agent_drain("p", "a", SECRET).unwrap();
        let page = store.agent_sync(request()).unwrap();
        assert_eq!(page["state"], "draining");
        assert!(page["next"].is_null());
        assert_eq!(page["counts"]["idle"], 0);
        let dir = root.path().join("p");
        let mut agents = store.load_agents(&dir, "p").unwrap();
        agents.agents[0].registration_expires_at = "2000-01-01T00:00:00Z".into();
        fs::write(
            dir.join("agents.json"),
            serde_json::to_vec(&agents).unwrap(),
        )
        .unwrap();
        assert!(matches!(
            store.agent_sync(request()),
            Err(StoreError::AgentSessionExpired(_))
        ));
    }

    #[test]
    fn bounded_mail_preserves_cursors_and_reports_incomplete_data() {
        let (root, store) = setup();
        for id in 1..=4 {
            store
                .comment_post(
                    "p",
                    id,
                    "peer",
                    "agent",
                    "hello",
                    CommentOptions {
                        recipient: Some("a".into()),
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        let dir = root.path().join("p");
        let snapshot = || {
            ["agents.json", "tasks.json", "comments/1.json"]
                .map(|file| fs::read(dir.join(file)).unwrap())
        };
        let before = snapshot();
        for _ in 0..2 {
            let page = store.agent_sync(request()).unwrap();
            assert_eq!(page["inbox"]["unread"], 4);
            assert_eq!(page["inbox"]["items"].as_array().unwrap().len(), 3);
            assert_eq!(page["truncated"], true);
            assert_eq!(page["partial"], false);
            assert!(!page.to_string().contains(SECRET));
        }
        assert_eq!(snapshot(), before);
        for id in [1, 2] {
            fs::write(dir.join(format!("comments/{id}.json")), b"{").unwrap();
        }
        let page = store
            .agent_sync(SyncRequest {
                limit: Some(1),
                ..request()
            })
            .unwrap();
        assert_eq!(page["partial"], true);
        assert_eq!(page["counts"]["unavailable"], 2);
        assert_eq!(page["inbox"]["unavailable"], json!([1]));
        assert_eq!(page["inbox"]["unread"], 2);
    }

    #[test]
    fn nested_blockers_count_only_unresolved_tasks_and_obey_limit() {
        let (_root, store) = setup();
        store
            .task_create("p", "done", "", Some("completed"), None, None, None)
            .unwrap();
        store
            .task_create("p", "waiting", "", None, None, None, Some(vec![1, 2, 3, 5]))
            .unwrap();
        for limit in [2, 3] {
            let page = store
                .agent_sync(SyncRequest {
                    limit: Some(limit),
                    ..request()
                })
                .unwrap();
            assert_eq!(page["counts"]["attention"], 1);
            let item = &page["attention"][0];
            assert_eq!(item["reason"], "dependencies");
            assert_eq!(item["blocker_count"], 3);
            assert_eq!(item["blockers"], json!(&[1, 2, 3][..limit]));
            assert_eq!(page["truncated"], limit < 3);
        }
    }

    #[test]
    fn aliases_share_capacity_and_replacement_does_not_inherit_attempt() {
        let (_root, store) = setup();
        store
            .agent_register(
                "p",
                "alias",
                Some(SECRET),
                vec!["agent".into()],
                vec![],
                None,
            )
            .unwrap();
        let fresh = store.agent_sync(request()).unwrap();
        assert_eq!(fresh["counts"]["registrations"]["active"], 2);
        assert_eq!(fresh["counts"]["idle"], 1);
        assert_eq!(fresh["counts"]["suggestions"], 1);
        assert_eq!(fresh["suggestions"][0]["action"], "agent_work");
        store
            .agent_work(
                "p",
                "a",
                SECRET,
                WorkAction::Take {
                    id: Some(1),
                    any_owner: false,
                    balanced: false,
                    accept_offers: false,
                    lease_ttl: Some(90),
                    context_chars: None,
                    max_handoffs: None,
                },
            )
            .unwrap();
        let page = store.agent_sync(request()).unwrap();
        assert_eq!(page["counts"]["busy"], 1);
        assert_eq!(page["held"][0]["attempt"], 1);
        assert!(page["next"].is_null());
        for action in [
            json!({"operation":"wait","id":1,"attempt":1,"reason":"answer"}),
            json!({"operation":"intent","id":1,"attempt":1,"summary":"Need input","help_role":"tester"}),
        ] {
            store
                .agent_work("p", "a", SECRET, serde_json::from_value(action).unwrap())
                .unwrap();
        }
        let page = store.agent_sync(request()).unwrap();
        assert_eq!(page["attention"][0]["wait_reason"], "wait_answer");
        assert_eq!(page["attention"][0]["help_role"], "tester");
        assert_eq!(page["attention"][0]["recipient"], "a");
        store.agent_deregister("p", "a", SECRET).unwrap();
        store
            .agent_register("p", "a", Some("new"), vec!["agent".into()], vec![], None)
            .unwrap();
        assert!(store.agent_sync(request()).is_err());
        let page = store
            .agent_sync(SyncRequest {
                session: "new".into(),
                ..request()
            })
            .unwrap();
        assert_eq!(page["held"], json!([]));
        assert_eq!(page["attention"][0]["reason"], "disconnected");
        assert_eq!(page["counts"]["busy"], 2);
        assert_eq!(page["counts"]["idle"], 0);
        let brief = store.team_view("p", None, Some(3000)).unwrap();
        let text = brief["text"].as_str().unwrap();
        assert!(text.contains("активных регистраций 2"));
        assert!(text.contains("Нет подходящей регистрации"));
    }
}
