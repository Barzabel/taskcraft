//! Project-wide view of addressed comments. Only explicit, gap-free acks mutate state.
use super::*;
use std::collections::BTreeSet;

pub(super) const PAGE_LIMIT: usize = 50;

#[derive(Debug, Serialize)]
pub struct InboxPage {
    project: String,
    agent: String,
    pub(super) unread: usize,
    unread_tasks: usize,
    items: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) requests: Option<OpenRequests>,
    pub(super) unavailable: Vec<u64>,
}

#[derive(Debug, Serialize)]
pub(super) struct OpenRequests {
    incoming: usize,
    outgoing: usize,
    items: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) next_after: Option<Ack>,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Ack {
    pub task_id: u64,
    pub comment_id: u64,
}

impl std::str::FromStr for Ack {
    type Err = &'static str;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        let error = "expected TASK_ID:COMMENT_ID";
        let (task, comment) = s.split_once(':').ok_or(error)?;
        Ok(Self {
            task_id: task.parse().map_err(|_| error)?,
            comment_id: comment.parse().map_err(|_| error)?,
        })
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InboxRequest {
    pub project: String,
    pub agent: String,
    /// Live registration session for this recipient.
    pub session: String,
    /// Acknowledge only processed items, starting with the first unread on each task.
    #[serde(default)]
    pub ack: Vec<Ack>,
    /// Page only open requests after this (task_id, comment_id). Never marks read.
    pub requests_after: Option<Ack>,
    /// Maximum number of previews (1..50, default 10).
    pub limit: Option<usize>,
    /// Wait up to 30000 ms for unread messages. Does not renew either lease.
    #[serde(default)]
    pub wait_ms: u64,
}

fn invalid(reason: &str) -> StoreError {
    StoreError::InvalidQuery(reason.into())
}

// Sample before reading, never after. The files are append-only, including on
// other MCP processes. While idle we need only directory entries and lengths.
pub(super) fn comment_files(dir: &Path) -> Result<BTreeMap<u64, u64>> {
    let mut files = BTreeMap::new();
    let entries = match fs::read_dir(dir.join("comments")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(files),
        result => result?,
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(id) = name
            .to_str()
            .and_then(|n| n.strip_suffix(".json"))
            .and_then(|s| s.parse::<u64>().ok())
            && name == format!("{id}.json").as_str()
        {
            files.insert(id, entry.metadata()?.len());
        }
    }
    Ok(files)
}

impl Store {
    /// A runner may inspect its own project mail without receiving the
    /// registration secret or moving the durable cursor of another client.
    pub(crate) fn runner_inbox(
        &self,
        scope: &RunnerScope,
        limit: Option<usize>,
        requests_after: Option<&Ack>,
    ) -> Result<InboxPage> {
        let limit = limit.unwrap_or(3);
        if !(1..=PAGE_LIMIT).contains(&limit) {
            return Err(invalid("expected limit 1..50"));
        }
        let dir = self.project_dir(&scope.project)?;
        let agents = self.load_agents(&dir, &scope.project)?;
        let data = self.load_tasks(&dir, &scope.project)?;
        let task = data
            .tasks
            .iter()
            .find(|task| task.id == scope.task)
            .ok_or_else(|| StoreError::TaskNotFound(scope.task, scope.project.clone()))?;
        scope.check_current(&agents, &data, task)?;
        Ok(Self::project_inbox(
            &dir,
            &data,
            &agents,
            &scope.agent,
            &comment_files(&dir)?,
            (limit, requests_after),
        ))
    }

    fn inbox_registry(
        &self,
        dir: &Path,
        project: &str,
        agent: &str,
        session: &str,
    ) -> Result<AgentsFile> {
        let agents = self.load_agents(dir, project)?;
        let index = Self::agent_session_index(&agents, agent, session)?;
        if registration_expired(&agents.agents[index], &now()) {
            return Err(StoreError::AgentSessionExpired(agent.into()));
        }
        Ok(agents)
    }

    fn acknowledge(&self, dir: &Path, request: &InboxRequest) -> Result<()> {
        let mut grouped = BTreeMap::<u64, BTreeSet<u64>>::new();
        for ack in &request.ack {
            grouped
                .entry(ack.task_id)
                .or_default()
                .insert(ack.comment_id);
        }
        let _lock = acquire_lock(dir)?;
        let mut agents =
            self.inbox_registry(dir, &request.project, &request.agent, &request.session)?;
        let data = self.load_tasks(dir, &request.project)?;
        let cursors = agents
            .inbox_cursors
            .entry(request.agent.clone())
            .or_default();
        let mut changed = false;
        for (task_id, ids) in grouped {
            if !data
                .tasks
                .iter()
                .any(|t| t.id == task_id && t.status != Status::Deleted)
            {
                return Err(StoreError::TaskNotFound(task_id, request.project.clone()));
            }
            let file = Self::load_comments(dir, task_id)?;
            let cursor = cursors.entry(task_id).or_default();
            // Never use the largest supplied id as a high-water mark. Require
            // each intervening addressed message, ignoring already applied acks.
            let mut remaining = ids;
            for c in &file.comments {
                if c.meta.recipient.as_deref() != Some(&request.agent) {
                    continue;
                }
                if !remaining.remove(&c.id) {
                    if c.id > *cursor {
                        break;
                    }
                } else if c.id > *cursor {
                    *cursor = c.id;
                    changed = true;
                }
                if remaining.is_empty() {
                    break;
                }
            }
            if !remaining.is_empty() {
                return Err(invalid(
                    "ack must name consecutive addressed messages from the first unread",
                ));
            }
        }
        if changed {
            write_json_atomic(dir, "agents.json", &agents)?;
        }
        Ok(())
    }

    fn inbox_page(
        &self,
        dir: &Path,
        project: &str,
        agent: &str,
        session: &str,
        files: &BTreeMap<u64, u64>,
        page: (usize, Option<&Ack>),
    ) -> Result<InboxPage> {
        let registry = self.inbox_registry(dir, project, agent, session)?;
        let data = self.load_tasks(dir, project)?;
        Ok(Self::project_inbox(
            dir, &data, &registry, agent, files, page,
        ))
    }

    pub(super) fn project_inbox(
        dir: &Path,
        data: &TasksFile,
        registry: &AgentsFile,
        agent: &str,
        files: &BTreeMap<u64, u64>,
        (limit, requests_after): (usize, Option<&Ack>),
    ) -> InboxPage {
        let cursors = registry.inbox_cursors.get(agent);
        let mut unread = 0;
        let mut unread_tasks = 0;
        let mut unavailable = Vec::new();
        // Bound retained previews even if thousands of tasks have unread mail.
        // First show one message per card, then second messages in the same order.
        let mut items = BTreeMap::new();
        let mut pending = BTreeMap::new();
        let (mut incoming, mut outgoing, mut more) = (0, 0, false);
        for t in data
            .tasks
            .iter()
            .filter(|t| t.status != Status::Deleted && files.contains_key(&t.id))
        {
            let after = cursors.and_then(|m| m.get(&t.id)).copied().unwrap_or(0);
            let Ok(file) = Self::load_comments(dir, t.id) else {
                unavailable.push(t.id);
                continue;
            };
            // Even a fully acknowledged task can have an outstanding request.
            for (id, c) in exchange::open_requests(&file.comments, agent) {
                if c.author == agent {
                    outgoing += 1;
                } else {
                    incoming += 1;
                }
                let key = (t.id, id);
                if requests_after.is_some_and(|at| key <= (at.task_id, at.comment_id)) {
                    continue;
                }
                if pending.len() == limit && pending.last_key_value().is_some_and(|(k, _)| key > *k)
                {
                    more = true;
                    continue;
                }
                let text = knowledge::shorten(&c.text, 240);
                pending.insert(key, json!({
                    "task_id":t.id,"comment_id":id,"author":c.author,"recipient":c.meta.recipient,
                    "created_at":c.created_at,"text":text,"truncated":text != c.text
                }));
                if pending.len() > limit {
                    pending.pop_last();
                    more = true;
                }
            }
            let addressed =
                |c: &&Comment| c.id > after && c.meta.recipient.as_deref() == Some(agent);
            let count = file.comments.iter().filter(addressed).count();
            if count == 0 {
                continue;
            }
            unread_tasks += 1;
            unread += count;
            for (index, c) in file
                .comments
                .iter()
                .filter(addressed)
                .take(limit)
                .enumerate()
            {
                let key = (index, t.id);
                if items.len() == limit
                    && items.last_key_value().is_some_and(|(last, _)| key > *last)
                {
                    break;
                }
                let text = knowledge::shorten(&c.text, 512);
                let mut item = json!({
                    "task_id":t.id, "comment_id":c.id, "unread_on_task":count,
                    "author":knowledge::shorten(&c.author, 100), "role":c.role, "created_at":c.created_at,
                    "reply_to":c.meta.reply_to, "text":text, "truncated":text != c.text
                });
                if let Some(action) = c.meta.exchange {
                    item["exchange"] = json!(action);
                }
                items.insert(key, item);
                if items.len() > limit {
                    items.pop_last();
                }
            }
        }
        let requests = (incoming + outgoing > 0).then(|| {
            let next_after =
                pending
                    .last_key_value()
                    .filter(|_| more)
                    .map(|(&(task_id, comment_id), _)| Ack {
                        task_id,
                        comment_id,
                    });
            OpenRequests {
                incoming,
                outgoing,
                items: pending.into_values().collect(),
                next_after,
            }
        });
        InboxPage {
            project: data.project.clone(),
            agent: agent.into(),
            unread,
            unread_tasks,
            items: items.into_values().collect(),
            requests,
            unavailable,
        }
    }

    pub async fn agent_inbox(&self, request: InboxRequest) -> Result<InboxPage> {
        validate_agent(&request.agent)?;
        validate_session_id(&request.session)?;
        let limit = request.limit.unwrap_or(10);
        if !(1..=PAGE_LIMIT).contains(&limit)
            || request.ack.len() > PAGE_LIMIT
            || request.wait_ms > 30000
        {
            return Err(invalid(
                "expected limit 1..50, up to 50 acks and wait_ms 0..30000",
            ));
        }
        let dir = self.project_dir(&request.project)?;
        if !request.ack.is_empty() {
            self.acknowledge(&dir, &request)?;
        }
        let deadline = Instant::now() + Duration::from_millis(request.wait_ms);
        loop {
            let files = comment_files(&dir)?;
            let page = self.inbox_page(
                &dir,
                &request.project,
                &request.agent,
                &request.session,
                &files,
                (limit, request.requests_after.as_ref()),
            )?;
            if page.unread > 0 || !page.unavailable.is_empty() || Instant::now() >= deadline {
                return Ok(page);
            }
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                tokio::time::sleep(left.min(Duration::from_millis(350))).await;
                if Instant::now() >= deadline || comment_files(&dir)? != files {
                    break;
                }
            }
        }
    }

    /// Opt in per call. A post-commit notification error must never be mistaken
    /// for a failed claim or handoff, and must not cause an automatic retry.
    pub fn work_with_inbox(
        &self,
        project: &str,
        agent: &str,
        session: &str,
        action: WorkAction,
        inbox: bool,
    ) -> Result<Option<Receipt>> {
        let mut receipt = self.agent_work(project, agent, session, action)?;
        if inbox && let Some(value) = &mut receipt {
            let preview = self.project_dir(project).and_then(|dir| {
                self.inbox_page(
                    &dir,
                    project,
                    agent,
                    session,
                    &comment_files(&dir)?,
                    (3, None),
                )
            });
            value.inbox = Some(match preview {
                Ok(page) => json!(page),
                Err(_) => json!({"error":"inbox unavailable"}),
            });
        }
        Ok(receipt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, Store) {
        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path());
        store.project_create("p").unwrap();
        store
            .agent_register("p", "a", Some("s"), vec!["agent".into()], vec![], None)
            .unwrap();
        for subject in ["one", "two", "three"] {
            store
                .task_create("p", subject, "", Some("pending"), None, None, None)
                .unwrap();
        }
        (root, store)
    }

    fn request(ids: &[&str]) -> InboxRequest {
        InboxRequest {
            project: "p".into(),
            agent: "a".into(),
            session: "s".into(),
            ack: ids.iter().map(|id| id.parse().unwrap()).collect(),
            requests_after: None,
            limit: Some(2),
            wait_ms: 0,
        }
    }

    fn send(store: &Store, id: u64, to: &str, text: &str) {
        store
            .comment_post(
                "p",
                id,
                "b",
                "agent",
                text,
                CommentOptions {
                    recipient: Some(to.into()),
                    ..Default::default()
                },
            )
            .unwrap();
    }

    #[tokio::test]
    async fn ack_is_atomic_idempotent_gap_free_and_survives_reregistration() {
        let (root, store) = setup();
        let dir = root.path().join("p");
        let registry = || fs::read(dir.join("agents.json")).unwrap();
        let tasks = fs::read(dir.join("tasks.json")).unwrap();
        let before = registry();
        assert!(!String::from_utf8_lossy(&before).contains("inbox_cursors"));
        send(&store, 1, "a", &"я".repeat(513));
        send(&store, 1, "other", "not for a");
        send(&store, 1, "a", "second");
        send(&store, 2, "a", "third");
        let page = store.agent_inbox(request(&[])).await.unwrap();
        assert_eq!((page.unread, page.unread_tasks), (3, 2));
        assert_eq!(page.items[0]["text"].as_str().unwrap().chars().count(), 512);
        assert_eq!(page.items[0]["truncated"], true);
        assert_eq!(page.items[1]["task_id"], 2);
        for bad in [
            vec!["1:3"],
            vec!["1:1", "1:2"],
            vec!["1:1", "2:8"],
            vec!["0:1"],
        ] {
            assert!(store.agent_inbox(request(&bad)).await.is_err());
        }
        assert_eq!(registry(), before);
        let ack = || request(&["1:1", "2:1", "2:1"]);
        assert_eq!(store.agent_inbox(ack()).await.unwrap().unread, 1);
        let after = registry();
        assert_eq!(
            store.agent_inbox(ack()).await.unwrap().items[0]["comment_id"],
            3
        );
        assert_eq!(registry(), after);
        store.agent_deregister("p", "a", "s").unwrap();
        store
            .agent_register("p", "a", Some("new"), vec!["agent".into()], vec![], None)
            .unwrap();
        let restarted = Store::new(root.path());
        assert!(restarted.agent_inbox(request(&["1:3"])).await.is_err());
        let mut current = request(&[]);
        current.session = "new".into();
        assert_eq!(restarted.agent_inbox(current).await.unwrap().unread, 1);
        assert_eq!(fs::read(dir.join("tasks.json")).unwrap(), tasks);
        assert_eq!(store.comments_read("p", 1, None).unwrap().comments.len(), 3);
    }

    #[tokio::test]
    async fn peer_requests_survive_ack_and_keep_a_separate_bounded_cursor() {
        let (root, store) = setup();
        store
            .agent_register("p", "b", Some("other"), vec!["agent".into()], vec![], None)
            .unwrap();
        let tasks = root.path().join("p/tasks.json");
        let before = fs::read(&tasks).unwrap();
        for id in [3, 1, 2] {
            let options = CommentOptions {
                recipient: Some("a".into()),
                exchange: Some(Exchange::Request),
                client_message_id: Some("may-i".into()),
                session: Some("other".into()),
                ..Default::default()
            };
            let post = || {
                store
                    .comment_post("p", id, "b", "agent", &"я".repeat(550), options.clone())
                    .unwrap()
            };
            assert_eq!(post(), post());
        }
        let page = store.agent_inbox(request(&[])).await.unwrap();
        assert_eq!(page.unread, 3);
        assert_eq!(page.items[0]["exchange"], "request");
        let open = page.requests.unwrap();
        assert_eq!((open.incoming, open.outgoing, open.items.len()), (3, 0, 2));
        assert_eq!(open.items[0]["truncated"], true);
        assert_eq!(open.items[0]["text"].as_str().unwrap().chars().count(), 240);
        let ack = request(&["1:1", "2:1", "3:1"]);
        let page = store
            .agent_inbox(InboxRequest {
                requests_after: open.next_after,
                ..ack
            })
            .await
            .unwrap();
        assert_eq!(page.unread, 0);
        let open = page.requests.unwrap();
        assert_eq!(open.incoming, 3);
        assert_eq!(open.items[0]["task_id"], 3);
        assert!(open.next_after.is_none());
        // A public reply from a self-reported author cannot act on a request.
        store
            .comment_post(
                "p",
                1,
                "a",
                "agent",
                "looks fine",
                CommentOptions {
                    recipient: Some("b".into()),
                    reply_to: Some(1),
                    ..Default::default()
                },
            )
            .unwrap();
        let restarted = Store::new(root.path());
        let page = restarted.agent_inbox(request(&[])).await.unwrap();
        assert_eq!(page.requests.unwrap().incoming, 3);
        assert_eq!(page.unread, 0);
        assert_eq!(fs::read(tasks).unwrap(), before);
    }

    #[tokio::test]
    async fn peer_exchange_has_one_resolution_and_fences_even_an_exact_replay() {
        let (_root, store) = setup();
        store
            .agent_register("p", "b", Some("second"), vec!["agent".into()], vec![], None)
            .unwrap();
        let post = |who: &str, role: &str, opts: CommentOptions| {
            store.comment_post("p", 1, who, role, "check", opts)
        };
        let ask = CommentOptions {
            recipient: Some("a".into()),
            session: Some("second".into()),
            exchange: Some(Exchange::Request),
            client_message_id: Some("ask".into()),
            ..Default::default()
        };
        for invalid in [
            CommentOptions {
                recipient: Some("b".into()),
                ..ask.clone()
            },
            CommentOptions {
                recipient: None,
                ..ask.clone()
            },
            CommentOptions {
                client_message_id: None,
                ..ask.clone()
            },
            CommentOptions {
                session: None,
                ..ask.clone()
            },
            CommentOptions {
                reply_to: Some(1),
                ..ask.clone()
            },
            CommentOptions {
                exchange: None,
                ..ask.clone()
            },
        ] {
            assert!(post("b", "agent", invalid).is_err());
        }
        assert!(post("b", "manager", ask.clone()).is_err());
        let original = post("b", "agent", ask.clone()).unwrap();
        let answer = CommentOptions {
            recipient: Some("b".into()),
            session: Some("s".into()),
            reply_to: Some(original.id),
            exchange: Some(Exchange::Answer),
            client_message_id: Some("answer".into()),
            ..Default::default()
        };
        let withdraw = CommentOptions {
            reply_to: Some(original.id),
            exchange: Some(Exchange::Withdraw),
            client_message_id: Some("withdraw".into()),
            ..ask.clone()
        };
        assert!(
            post(
                "a",
                "agent",
                CommentOptions {
                    exchange: Some(Exchange::Withdraw),
                    ..answer.clone()
                }
            )
            .is_err()
        );
        assert!(
            post(
                "b",
                "agent",
                CommentOptions {
                    exchange: Some(Exchange::Answer),
                    ..withdraw.clone()
                }
            )
            .is_err()
        );
        let (one, two) = std::thread::scope(|scope| {
            let a = scope.spawn(|| post("a", "agent", answer.clone()));
            let b = scope.spawn(|| post("b", "agent", withdraw.clone()));
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_ne!(one.is_ok(), two.is_ok());
        let winner = one.or(two).unwrap();
        let resolved = if winner.author == "a" {
            answer.clone()
        } else {
            withdraw
        };
        assert_eq!(post(&winner.author, "agent", resolved).unwrap(), winner);
        assert!(
            store
                .agent_inbox(request(&[]))
                .await
                .unwrap()
                .requests
                .is_none()
        );
        assert_eq!(post("b", "agent", ask.clone()).unwrap(), original);
        assert!(
            post(
                "a",
                "agent",
                CommentOptions {
                    reply_to: Some(winner.id),
                    client_message_id: Some("recursive".into()),
                    ..answer
                }
            )
            .is_err()
        );
        store.agent_deregister("p", "b", "second").unwrap();
        store
            .agent_register("p", "b", Some("new"), vec!["agent".into()], vec![], None)
            .unwrap();
        assert!(matches!(
            post("b", "agent", ask),
            Err(StoreError::AgentSessionMismatch(_))
        ));
        let all = store.comments_read("p", 1, None).unwrap().comments;
        assert_eq!(all.len(), 2);
        assert!(!serde_json::to_string(&all).unwrap().contains("second"));
    }

    #[tokio::test]
    async fn wait_is_read_only_wakes_for_new_files_and_surfaces_bad_histories() {
        let (root, store) = setup();
        let dir = root.path().join("p");
        let mut q = request(&[]);
        q.wait_ms = 2000;
        let (page, ()) = tokio::join!(store.agent_inbox(q), async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            send(&store, 1, "other", "irrelevant");
            send(&store, 2, "a", "ready");
        });
        assert_eq!(page.unwrap().items[0]["text"], "ready");
        fs::write(dir.join("comments/1.json"), "{").unwrap();
        let partial = store.agent_inbox(request(&[])).await.unwrap();
        assert_eq!(partial.unavailable, vec![1]);
        assert_eq!(partial.unread, 1);
        let mut data = store.load_tasks(&dir, "p").unwrap();
        data.tasks[1].status = Status::Deleted;
        project_work::save(&dir, &mut data).unwrap();
        assert_eq!(store.agent_inbox(request(&[])).await.unwrap().unread, 0);
        assert!(store.agent_inbox(request(&["2:1"])).await.is_err());
        for (limit, wait_ms) in [(0, 0), (51, 0), (1, 30001)] {
            assert!(
                store
                    .agent_inbox(InboxRequest {
                        limit: Some(limit),
                        wait_ms,
                        ..request(&[])
                    })
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn simultaneous_acks_preserve_both_cursors_and_a_later_message() {
        let (root, store) = setup();
        send(&store, 1, "a", "first");
        send(&store, 2, "a", "second");
        send(&store, 1, "a", "do not acknowledge");
        let dir = root.path().join("p");
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|threads| {
            for id in ["1:1", "2:1"] {
                let (dir, store, barrier) = (&dir, &store, &barrier);
                threads.spawn(move || {
                    barrier.wait();
                    store.acknowledge(dir, &request(&[id])).unwrap();
                });
            }
        });
        let page = store.agent_inbox(request(&[])).await.unwrap();
        assert_eq!(page.unread, 1);
        assert_eq!(page.items[0]["text"], "do not acknowledge");
    }

    #[test]
    fn preview_failure_does_not_mask_a_committed_claim() {
        let (root, store) = setup();
        fs::write(root.path().join("p/comments"), "not a directory").unwrap();
        let take = serde_json::from_value(json!({"operation":"take","id":1})).unwrap();
        let response = json!(store.work_with_inbox("p", "a", "s", take, true).unwrap());
        assert_eq!(response["attempt"], 1);
        assert_eq!(response["inbox"]["error"], "inbox unavailable");
        assert_eq!(
            store.task_get("p", 1).unwrap().task.claimed_by.as_deref(),
            Some("a")
        );
    }

    #[tokio::test]
    async fn receipts_opt_in_without_acking_and_expired_sessions_cannot_ack() {
        let (root, store) = setup();
        let dir = root.path().join("p");
        send(&store, 2, "a", "note");
        let take = || serde_json::from_value(json!({"operation":"take","id":1})).unwrap();
        let run = |inbox| json!(store.work_with_inbox("p", "a", "s", take(), inbox).unwrap());
        assert!(run(false).get("inbox").is_none());
        assert_eq!(run(true)["inbox"]["unread"], 1);
        assert_eq!(run(true)["inbox"]["unread"], 1);
        let mut agents = store.load_agents(&dir, "p").unwrap();
        agents.agents[0].registration_expires_at = "2000-01-01T00:00:00Z".into();
        write_json_atomic(&dir, "agents.json", &agents).unwrap();
        assert!(matches!(
            store.agent_inbox(request(&["2:1"])).await,
            Err(StoreError::AgentSessionExpired(_))
        ));
        assert!(
            store
                .load_agents(&dir, "p")
                .unwrap()
                .inbox_cursors
                .is_empty()
        );
    }
}
