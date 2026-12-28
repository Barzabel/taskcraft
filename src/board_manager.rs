//! Opt-in, local, one-parent manager. The operator owns the launch policy.
//! HTTP can confirm a short-lived snapshot, never supply commands or profiles.
use crate::dispatch::{self, Config};
use crate::models::{ModelConfig, ResolvedPlan};
use crate::runner::{self, Client, ClientOptions, RunOptions};
use crate::store::team::dispatch::{BoardPlan, Manager};
use crate::store::{RunnerScope, Store, WorkType};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use uuid::Uuid;

const TTL: Duration = Duration::from_secs(300);
type Reply = std::result::Result<Value, (u16, &'static str)>;
const STALE: (u16, &str) = (409, "Предпросмотр устарел. Проверьте назначения ещё раз.");
const POLICY: (u16, &str) = (409, "Проверьте настройки менеджера и перезапустите доску.");

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Settings {
    version: u8,
    dispatch_config: PathBuf,
    workdir: PathBuf,
    model_config: PathBuf,
    codex_bin: Option<PathBuf>,
    timeout_secs: Option<u64>,
    chain_timeout_secs: Option<u32>,
    reserve_microusd: Option<u64>,
}

struct Policy {
    path: PathBuf,
    data_dir: PathBuf,
    settings: Settings,
    config: Config,
    model_hash: String,
}

impl Settings {
    fn load(path: &Path) -> Result<Self> {
        let base = path.parent().context("missing board config directory")?;
        let mut s: Self = serde_json::from_slice(&std::fs::read(path)?)?;
        ensure!(s.version == 1, "expected board manager version 1");
        ensure!(
            s.chain_timeout_secs != Some(0),
            "invalid chain_timeout_secs"
        );
        s.dispatch_config = base.join(s.dispatch_config);
        s.model_config = base.join(s.model_config);
        s.workdir = base.join(s.workdir);
        ensure!(s.workdir.is_dir(), "expected existing manager workdir");
        if let Some(bin) = &mut s.codex_bin {
            ensure!(!bin.as_os_str().is_empty(), "missing client executable");
            if bin.components().count() > 1 {
                *bin = base.join(&*bin);
            }
        }
        if let Some(n) = s.reserve_microusd {
            ensure!(
                (1..=crate::store::team::MAX_USAGE).contains(&n),
                "invalid reserve_microusd"
            );
        }
        Ok(s)
    }

    fn chain_timeout(&self) -> Duration {
        Duration::from_secs(self.chain_timeout_secs.unwrap_or(1800).into())
    }

    fn client(&self) -> ClientOptions {
        ClientOptions {
            client: Client::CodexAppServer,
            codex_bin: self.codex_bin.clone(),
            client_timeout_secs: Some(self.timeout_secs.unwrap_or(600)),
            ..Default::default()
        }
    }
}

impl Policy {
    fn manager_plan(&self) -> Result<ResolvedPlan> {
        ensure!(
            Settings::load(&self.path)? == self.settings,
            "manager settings changed"
        );
        let plan = ModelConfig::load(&self.settings.model_config)?.plan("manager")?;
        ensure!(
            self.model_hash == dispatch::plan_hash(&plan),
            "manager model changed"
        );
        Ok(plan)
    }

    fn current(&self) -> Result<Config> {
        self.manager_plan()?;
        let config = Config::load(&self.settings.dispatch_config)?;
        ensure!(
            config.fingerprint == self.config.fingerprint,
            "dispatch policy changed"
        );
        Ok(config)
    }

    fn check_clients(&self, approved: &BoardPlan) -> Result<()> {
        dispatch::check_credentials(&self.manager_plan()?)?;
        self.settings.client().check_binaries(None)?;
        for (key, profile) in &self.config.profiles {
            if approved
                .steps
                .iter()
                .any(|row| row.profile.as_ref() == Some(key))
            {
                profile.check_client()?;
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RoleChoice {
    id: u64,
    work_type: WorkType,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    Preview {
        #[serde(default)]
        roles: Vec<RoleChoice>,
    },
    Start {
        token: String,
        #[serde(default)]
        deferred: Vec<u64>,
    },
    Stop {
        run_id: String,
    },
}

pub(crate) struct Board {
    policy: Arc<Policy>,
    session: Mutex<Session>,
    previous: Option<Value>,
}

#[derive(Default)]
struct Session {
    preview: Option<(String, Instant, BoardPlan)>,
    latest: Option<Arc<Execution>>,
    thread: Option<JoinHandle<()>>,
    closing: bool,
}

impl Board {
    pub fn load(path: &Path, data_dir: &Path) -> Result<Arc<Self>> {
        let path = std::path::absolute(path)?;
        let settings = Settings::load(&path).context("invalid board manager config")?;
        let config = Config::load(&settings.dispatch_config)?;
        ensure!(
            config.parent.is_some(),
            "a board manager needs a specific parent"
        );
        let plan = ModelConfig::load(&settings.model_config)?.plan("manager")?;
        settings.client().validate("manager", &plan)?;
        settings.client().check_binaries(None)?;
        let previous = Store::new(data_dir.to_owned()).board_history(&config)?;
        Ok(Arc::new(Self {
            previous,
            policy: Arc::new(Policy {
                path,
                data_dir: data_dir.to_owned(),
                settings,
                config,
                model_hash: dispatch::plan_hash(&plan),
            }),
            session: Mutex::default(),
        }))
    }

    pub fn project(&self) -> &str {
        &self.policy.config.project
    }

    pub fn status(&self) -> Value {
        let config = &self.policy.config;
        let session = self.session.lock().unwrap();
        let mut status = json!({
            "parent": config.parent,
            "agent_id": config.manager,
            "run": session.latest.as_ref().map(|run| run.status()),
        });
        if session.latest.is_none()
            && let Some(previous) = &self.previous
        {
            status["previous"] = previous.clone();
        }
        status
    }

    pub fn handle(&self, store: &Store, project: &str, parent: u64, action: Action) -> Reply {
        let config = &self.policy.config;
        if project != config.project || Some(parent) != config.parent {
            return Err((404, "Для этой задачи менеджер не настроен."));
        }
        let mut session = self.session.lock().unwrap();
        if session.closing {
            return Err((409, "Доска закрывается."));
        }
        if let Action::Stop { run_id } = &action {
            let run = session
                .latest
                .as_ref()
                .filter(|run| &run.id == run_id)
                .ok_or(STALE)?;
            run.stop(store);
            return Ok(run.status());
        }
        if let Action::Start { token, deferred } = &action
            && let Some(run) = &session.latest
            && &run.token == token
        {
            return run
                .plan
                .same_selection(deferred)
                .then(|| run.status())
                .ok_or(STALE);
        }
        if session
            .thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
        {
            return Err((409, "Менеджер уже работает."));
        }
        if let Some(thread) = session.thread.take() {
            let _ = thread.join();
        }
        let settings = &self.policy.settings;
        self.policy.current().map_err(|_| POLICY)?;
        let roles = match &action {
            Action::Preview { roles } => {
                let mut selected = BTreeMap::new();
                for choice in roles {
                    if selected.insert(choice.id, choice.work_type).is_some() {
                        return Err((409, "Выберите одну роль для каждой задачи."));
                    }
                }
                selected
            }
            Action::Start { token, .. } => {
                let (key, created, approved) = session.preview.as_ref().ok_or(STALE)?;
                if key != token || created.elapsed() >= TTL {
                    return Err(STALE);
                }
                approved.roles.clone()
            }
            Action::Stop { .. } => unreachable!(),
        };
        let mut plan = store
            .board_plan(config, settings.reserve_microusd, &roles)
            .map_err(|_| (409, "Проверьте родительскую задачу и журнал поручений."))?;
        match action {
            Action::Preview { .. } => {
                let token = plan.ready().then(|| Uuid::new_v4().to_string());
                let response = json!({
                    "token": token,
                    "plan": plan,
                    "manager": config.manager,
                    "reserve_microusd": settings.reserve_microusd,
                    "chain_timeout_secs": settings.chain_timeout().as_secs(),
                    "profiles": config.profiles_view(),
                });
                session.preview = token.map(|token| (token, Instant::now(), plan));
                Ok(response)
            }
            Action::Start { token, deferred } => {
                let Some((key, created, approved)) = &session.preview else {
                    return Err(STALE);
                };
                if &token != key || created.elapsed() >= TTL || approved != &plan {
                    return Err(STALE);
                }
                if !plan.select(&deferred) {
                    return Err((409, "Проверьте выбранные шаги и включите их зависимости."));
                }
                self.policy.check_clients(&plan).map_err(|_| {
                    (
                        409,
                        "Проверьте программы и переменные окружения моделей перед запуском.",
                    )
                })?;
                let lock = store.dispatch_lock(project).map_err(|_| {
                    (
                        409,
                        "Не удалось занять диспетчер. Проверьте, не запущен ли agent dispatch.",
                    )
                })?;
                let run = Arc::new(Execution::new(self.policy.clone(), token, plan));
                let worker = run.clone();
                let store = store.clone();
                let thread = std::thread::Builder::new()
                    .name("board-manager".into())
                    .spawn(move || {
                        let _lock = lock;
                        let result = std::panic::catch_unwind(|| worker.execute(store));
                        worker.finish(matches!(result, Ok(Ok(()))));
                    })
                    .map_err(|_| (500, "Не удалось запустить менеджера."))?;
                session.thread = Some(thread);
                session.latest = Some(run.clone());
                session.preview = None;
                Ok(run.status())
            }
            Action::Stop { .. } => unreachable!(),
        }
    }

    pub fn shutdown(&self, store: &Store) {
        let thread = {
            let mut session = self.session.lock().unwrap();
            session.closing = true;
            if let Some(run) = &session.latest {
                run.stop(store);
            }
            session.thread.take()
        };
        if let Some(thread) = thread {
            let _ = thread.join();
        }
    }
}

pub(crate) struct Execution {
    id: String,
    token: String,
    policy: Arc<Policy>,
    pub plan: BoardPlan,
    deadline: Option<Instant>,
    cancelled: AtomicBool,
    progress: Mutex<Progress>,
}

impl std::fmt::Debug for Execution {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Execution")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

struct Progress {
    phase: &'static str,
    states: Vec<String>,
    current: Option<(Manager, String)>,
    summary: Option<String>,
}

impl Execution {
    fn new(policy: Arc<Policy>, token: String, plan: BoardPlan) -> Self {
        let deadline = plan
            .steps
            .iter()
            .any(|r| r.profile.is_some() && !r.after.is_empty())
            .then(|| Instant::now() + policy.settings.chain_timeout());
        let states = plan
            .steps
            .iter()
            .map(|r| {
                if r.profile.is_none() {
                    "skipped"
                } else if r.after.is_empty() {
                    "waiting"
                } else {
                    "waiting_dependencies"
                }
                .into()
            })
            .collect();
        Self {
            id: Uuid::new_v4().to_string(),
            token,
            deadline,
            policy,
            plan,
            cancelled: AtomicBool::new(false),
            progress: Mutex::new(Progress {
                phase: "starting",
                states,
                current: None,
                summary: None,
            }),
        }
    }

    fn progress(&self) -> std::sync::MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn status(&self) -> Value {
        let progress = self.progress();
        let steps: Vec<_> = self.plan.steps.iter().zip(&progress.states).map(|(r, state)| {
            json!({"id": r.id, "profile": r.profile, "state": state, "reason": r.reason, "after": r.after})
        }).collect();
        json!({"run_id":self.id, "phase":progress.phase, "steps":steps, "summary":progress.summary})
    }

    pub fn delivered(&self, summary: &str) {
        self.progress().summary = Some(runner::cap_text_bytes(summary, 4096));
    }

    fn stop(&self, store: &Store) {
        let current = {
            let mut progress = self.progress();
            if !matches!(
                progress.phase,
                "starting" | "running" | "summarizing" | "stopping"
            ) {
                return;
            }
            self.cancelled.store(true, Ordering::Release);
            progress.phase = "stopping";
            progress.current.clone()
        };
        if let Some((manager, job)) = current {
            let _ = store.dispatch_status(&manager, Some(&job), true);
        }
    }

    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn finish(&self, success: bool) {
        let mut progress = self.progress();
        progress.current = None;
        for state in &mut progress.states {
            if matches!(state.as_str(), "waiting" | "waiting_dependencies") {
                *state = "not_started".into();
            } else if state == "running" {
                *state = "needs_review".into();
            }
        }
        progress.phase = if !success && self.cancelled() {
            "stopped"
        } else if !success {
            "failed"
        } else if progress
            .states
            .iter()
            .any(|s| !matches!(s.as_str(), "completed" | "handed_off" | "skipped"))
        {
            "needs_attention"
        } else {
            "done"
        };
    }

    pub fn check_plan(&self, plan: &ResolvedPlan) -> Result<()> {
        ensure!(!self.cancelled(), "manager stopped");
        ensure!(
            dispatch::plan_hash(plan) == self.policy.model_hash,
            "manager model changed"
        );
        Ok(())
    }

    fn execute(self: &Arc<Self>, store: Store) -> Result<()> {
        let config = &self.policy.config;
        let settings = &self.policy.settings;
        let opts = RunOptions {
            project: config.project.clone(),
            role: "manager".into(),
            agent_id: config.manager.clone(),
            task_id: config.parent,
            task_plan: None,
            model_config: Some(settings.model_config.clone()),
            qwen_bin: "qwen".into(),
            client: settings.client(),
            // The model receives the ordinary scoped review tools. Only the
            // confirmed snapshot below can dispatch children.
            dispatch_config: None,
            ticket: None,
            board_run: Some(self.clone()),
            approval_mode: runner::ApprovalMode::Auto,
            workdir: settings.workdir.clone(),
            once: true,
            strict_report: true,
            stream_recovery: true,
            dry_run: false,
            require_owner: true,
            balanced: false,
            accept_offers: false,
            capabilities: vec![],
            handoff_to: Some("coordination".into()),
            max_handoffs: None,
            verify_output: None,
            resume_attempt: None,
            reserve_microusd: settings.reserve_microusd,
            lease_ttl: runner::DEFAULT_LEASE_TTL_SECS,
            registration_ttl: runner::DEFAULT_REGISTRATION_TTL_SECS,
            idle_timeout: Duration::ZERO,
            poll_interval: runner::DEFAULT_POLL_INTERVAL,
            heartbeat_interval: None,
            trace_dir: None,
        };
        config.validate_manager(&opts)?;
        runner::run_board(store, &self.policy.data_dir, opts)
    }

    // The parent's ordinary runner heartbeat stays alive throughout the batch.
    // Rechecking the original attempt and policy fences each start separately.
    pub fn dispatch(&self, store: &Store, attempt: u64) -> Result<()> {
        let config = self.policy.current()?;
        let scope = RunnerScope::new(
            config.project.clone(),
            self.plan.parent,
            config.manager.clone(),
            "manager".into(),
            attempt,
        )?;
        let manager = store.bind_dispatch(config, Some(&scope))?;
        let mut completed = HashSet::new();
        for &index in &self.plan.order {
            let row = &self.plan.steps[index];
            if row.profile.is_none() {
                continue;
            }
            ensure!(!self.cancelled(), "manager stopped");
            if row.after.iter().any(|id| !completed.contains(id)) {
                self.progress().states[index] = "upstream_failed".into();
                continue;
            }
            if self.deadline.is_some_and(|end| Instant::now() >= end) {
                self.progress().states[index] = "expired".into();
                continue;
            }
            if let Err(error) = self.policy.current() {
                self.progress().states[index] = "policy_changed".into();
                return Err(error);
            }
            let ticket =
                match store.start_board_job(&manager, &self.plan, row, &self.id, self.deadline) {
                    Ok(ticket) => ticket,
                    Err(_) => {
                        self.progress().states[index] = "unavailable".into();
                        continue;
                    }
                };
            {
                let mut progress = self.progress();
                progress.current = Some((manager.clone(), ticket.id.clone()));
                progress.states[index] = "running".into();
                if !self.cancelled() {
                    progress.phase = "running";
                }
            }
            // Covers a stop racing publication of the current ticket.
            let outcome = if self.cancelled() {
                self.stop(store);
                store.finish_dispatch(&ticket, None)?
            } else {
                dispatch::execute_ticket(
                    store,
                    &self.policy.data_dir,
                    &self.policy.settings.dispatch_config,
                    &ticket,
                )?
                .0
            };
            let mut progress = self.progress();
            progress.current = None;
            progress.states[index] = outcome["state"].as_str().unwrap_or("failed").into();
            if progress.states[index] == "completed" {
                completed.insert(row.id);
            }
        }
        self.policy.current()?;
        let mut progress = self.progress();
        ensure!(!self.cancelled(), "manager stopped");
        progress.phase = "summarizing";
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn board_manager_accepts_only_control_messages() {
        for invalid in [
            json!({"action":"preview","command":"other"}),
            json!({"action":"start","token":"ok","tasks":[2]}),
            json!({"action":"start","token":"ok","profile":"dev"}),
            json!({"action":"stop","run_id":"x","project":"p"}),
            json!({"action":"run"}),
        ] {
            assert!(serde_json::from_value::<Action>(invalid).is_err());
        }
    }

    #[test]
    fn board_manager_refuses_expired_approval_and_missing_credentials_before_pickup() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let store = Store::new(root.join("projects"));
        store.project_create("p").unwrap();
        for (role, parent) in [("coordination", None), ("analysis", Some(1))] {
            store
                .task_create_with_parent(
                    "p",
                    role,
                    "",
                    Some("pending"),
                    None,
                    None,
                    None,
                    Some(role),
                    parent,
                )
                .unwrap();
        }
        let client = root.join("inert");
        fs::write(&client, b"").unwrap();
        fs::write(
            root.join("models.json"),
            json!({
                "version":1,"providers":{"local":{"kind":"openai","base_url":"http://127.0.0.1/v1",
                    "api_key_env":"TASKCRAFT_PROBE_MISSING_742E9384"}},
                "models":{"m":{"provider":"local","model":"offline","tier":"local"}},
                "defaults":{"chain":["m"],"max_attempts":1}
            })
            .to_string(),
        )
        .unwrap();
        let path = root.join("board.json");
        fs::write(
            &path,
            json!({"version":1,"dispatch_config":"profiles.json","workdir":".",
            "model_config":"models.json","codex_bin":client})
            .to_string(),
        )
        .unwrap();
        let profiles = root.join("profiles.json");
        let mut policy = json!({"version":1,"project":"p","manager":"boss","tasks":[2],
            "profiles":{"a":{"role":"analyst","client":"codex","workdir":".",
                "model_config":"models.json","codex_bin":client}}});
        fs::write(&profiles, policy.to_string()).unwrap();
        assert!(Board::load(&path, root).is_err());
        policy["parent"] = 1.into();
        fs::write(&profiles, policy.to_string()).unwrap();
        let board = Board::load(&path, root).unwrap();
        let preview = || {
            board
                .handle(&store, "p", 1, Action::Preview { roles: vec![] })
                .unwrap()["token"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let start = |token| {
            board.handle(
                &store,
                "p",
                1,
                Action::Start {
                    token,
                    deferred: vec![],
                },
            )
        };
        let token = preview();
        board.session.lock().unwrap().preview.as_mut().unwrap().1 -= TTL;
        assert_eq!(start(token).unwrap_err(), STALE);
        let err = start(preview()).unwrap_err();
        assert_eq!(err.0, 409);
        assert!(err.1.contains("переменные") && !err.1.contains("TASKCRAFT_PROBE"));
        assert!(board.status()["run"].is_null());
        assert!(store.task_get("p", 1).unwrap().task.claimed_by.is_none());
    }
}
