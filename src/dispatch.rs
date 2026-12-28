//! Operator-controlled launch profiles. MCP submits identifiers, never commands,
//! paths, environment variables, prompts, model overrides or approval modes.
use crate::models::{ModelConfig, ResolvedPlan};
use crate::runner::{self, Client, ClientOptions, RunOptions, Sandbox, WindowsSandbox};
use crate::store::{Store, team::dispatch::Ticket};
use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    version: u8,
    pub project: String,
    pub manager: String,
    #[serde(default)]
    pub parent: Option<u64>,
    #[serde(default)]
    pub tasks: Vec<u64>,
    pub profiles: BTreeMap<String, Profile>,
    #[serde(skip)]
    pub fingerprint: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Profile {
    pub role: String,
    pub client: Client,
    pub workdir: PathBuf,
    pub model_config: PathBuf,
    #[serde(default)]
    pub agent_id: String,
    #[serde(default)]
    qwen_bin: Option<PathBuf>,
    #[serde(default)]
    codex_bin: Option<PathBuf>,
    #[serde(default)]
    acp_bin: Option<PathBuf>,
    #[serde(default)]
    sandbox: Sandbox,
    #[serde(default)]
    windows_sandbox: Option<WindowsSandbox>,
    #[serde(default = "default_timeout")]
    timeout_secs: u64,
    #[serde(default)]
    pub reserve_microusd: Option<u64>,
    #[serde(default)]
    handoff_to: Option<String>,
    #[serde(default)]
    pub max_handoffs: Option<usize>,
    #[serde(default)]
    verify_output: Option<String>,
    #[serde(skip_deserializing, default)]
    pub plan_hash: String,
    // Included in plan_hash. Expose the resolved value without changing the
    // serialized policy fingerprint or adding a second editable setting.
    #[serde(skip)]
    max_tool_calls: Option<u32>,
}

fn default_timeout() -> u64 {
    600
}

pub(crate) fn identifier(name: &str) -> bool {
    (1..=96).contains(&name.len())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.:-".contains(&c))
}

pub(crate) fn plan_hash(plan: &ResolvedPlan) -> String {
    crate::sha256::hex(&serde_json::to_vec(plan).expect("serializable model plan"))
}

pub(crate) fn check_credentials(plan: &ResolvedPlan) -> anyhow::Result<()> {
    for model in plan.chain.iter().take(plan.max_attempts) {
        if let Some(key) = &model.api_key_env {
            ensure!(
                std::env::var(key).is_ok_and(|v| !v.is_empty()),
                "missing provider environment variable '{key}'"
            );
        }
    }
    Ok(())
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let path = std::path::absolute(path)?;
        let base = path.parent().context("missing dispatch config directory")?;
        let mut config: Self =
            serde_json::from_slice(&std::fs::read(&path).context("cannot read dispatch config")?)
                .context("invalid dispatch config")?;
        ensure!(config.version == 1, "expected dispatch version 1");
        crate::store::validate_project_name(&config.project)?;
        crate::store::validate_agent(&config.manager)?;
        ensure!(
            config.parent != Some(0)
                && !config.tasks.contains(&0)
                && (config.parent.is_some() || !config.tasks.is_empty()),
            "dispatch requires positive allowed task IDs or a parent"
        );
        ensure!(
            !config.profiles.is_empty(),
            "dispatch requires at least one profile"
        );
        for (name, p) in &mut config.profiles {
            ensure!(identifier(name), "invalid dispatch profile name");
            if p.agent_id.is_empty() {
                p.agent_id.clone_from(name);
            }
            crate::store::validate_agent(&p.agent_id)?;
            ensure!(
                p.agent_id != config.manager,
                "worker and manager must have different identities"
            );
            ensure!(
                matches!(
                    p.role.as_str(),
                    "developer" | "analyst" | "designer" | "tester"
                ),
                "dispatch profiles must name a worker role"
            );
            ensure!(p.max_handoffs != Some(0), "max_handoffs must be positive");
            if let Some(target) = &p.handoff_to {
                crate::store::team::target(target)?;
            }
            if let Some(output) = &p.verify_output {
                ensure!(
                    p.role == "developer" && p.handoff_to.is_none() && !output.trim().is_empty(),
                    "verify_output requires a developer and excludes handoff_to"
                );
            }
            if let Some(max) = p.reserve_microusd {
                ensure!(
                    (1..=crate::store::team::MAX_USAGE).contains(&max),
                    "invalid reserve_microusd"
                );
            }
            p.workdir = base.join(&p.workdir);
            p.model_config = base.join(&p.model_config);
            ensure!(
                p.workdir.is_dir(),
                "profile '{name}' requires an existing workdir"
            );
            for bin in [&mut p.qwen_bin, &mut p.codex_bin, &mut p.acp_bin]
                .into_iter()
                .flatten()
            {
                ensure!(!bin.as_os_str().is_empty(), "missing client executable");
                if bin.components().count() > 1 {
                    *bin = base.join(&*bin);
                }
            }
            ensure!(
                p.qwen_bin.is_none() || matches!(p.client, Client::Qwen | Client::QwenAcp),
                "qwen_bin is only for Qwen clients"
            );
            let plan = ModelConfig::load(&p.model_config)?.plan(&p.role)?;
            p.options().validate(&p.role, &plan)?;
            p.max_tool_calls = plan.max_tool_calls;
            p.plan_hash = plan_hash(&plan);
        }
        config.fingerprint = crate::sha256::hex(&serde_json::to_vec(&config)?);
        Ok(config)
    }

    pub fn validate_manager(&self, opts: &RunOptions) -> anyhow::Result<()> {
        ensure!(
            opts.role == "manager"
                && opts.project == self.project
                && opts.agent_id == self.manager
                && self.parent.is_some()
                && self.parent == opts.task_id
                && opts.ticket.is_none(),
            "manager, project and parent must match --dispatch-config"
        );
        Ok(())
    }

    pub fn profiles_view(&self) -> Value {
        let profiles: BTreeMap<_,_> = self.profiles.iter().map(|(name,p)| (name,json!({
            "role":p.role,"client":p.client,"agent_id":p.agent_id,"handoff_to":p.handoff_to,
            "verification":p.verify_output.is_some(),"timeout_secs":p.timeout_secs,
            "reserve_microusd":p.reserve_microusd,"max_tool_calls":p.max_tool_calls,
            "sandbox":matches!(p.client, Client::Codex | Client::CodexAppServer | Client::CodexAcp)
                .then_some(p.sandbox),
            "windows_sandbox":(cfg!(windows) && p.sandbox == Sandbox::WorkspaceWrite)
                .then_some(p.windows_sandbox.unwrap_or_default())
        }))).collect();
        json!(profiles)
    }
}

impl Profile {
    pub(crate) fn finishes_task(&self) -> bool {
        self.handoff_to.is_none() && self.verify_output.is_none()
    }

    pub(crate) fn check_client(&self) -> anyhow::Result<()> {
        let plan = ModelConfig::load(&self.model_config)?.plan(&self.role)?;
        check_credentials(&plan)?;
        self.options().check_binaries(self.qwen_bin.as_deref())
    }

    fn options(&self) -> ClientOptions {
        ClientOptions {
            client: self.client,
            codex_bin: self.codex_bin.clone(),
            acp_bin: self.acp_bin.clone(),
            sandbox: self.sandbox,
            windows_sandbox: self.windows_sandbox,
            client_timeout_secs: Some(self.timeout_secs),
        }
    }

    fn run_options(&self, ticket: Ticket) -> RunOptions {
        RunOptions {
            project: ticket.config.project.clone(),
            role: self.role.clone(),
            agent_id: self.agent_id.clone(),
            task_id: Some(ticket.task_id),
            task_plan: None,
            model_config: Some(self.model_config.clone()),
            qwen_bin: self.qwen_bin.clone().unwrap_or_else(|| "qwen".into()),
            client: self.options(),
            dispatch_config: None,
            ticket: Some(ticket),
            board_run: None,
            approval_mode: runner::ApprovalMode::Auto,
            workdir: self.workdir.clone(),
            once: true,
            strict_report: true,
            stream_recovery: true,
            dry_run: false,
            require_owner: true,
            balanced: false,
            accept_offers: false,
            capabilities: vec![],
            handoff_to: self.handoff_to.clone(),
            max_handoffs: self.max_handoffs,
            verify_output: self.verify_output.clone(),
            resume_attempt: None,
            reserve_microusd: self.reserve_microusd,
            lease_ttl: runner::DEFAULT_LEASE_TTL_SECS,
            registration_ttl: runner::DEFAULT_REGISTRATION_TTL_SECS,
            idle_timeout: Duration::ZERO,
            poll_interval: runner::DEFAULT_POLL_INTERVAL,
            heartbeat_interval: None,
            trace_dir: None,
        }
    }
}

/// Both dispatch entry points use the same policy checks and journal settlement.
pub(crate) fn execute_ticket(
    store: &Store,
    data_dir: &Path,
    path: &Path,
    ticket: &Ticket,
) -> anyhow::Result<(Value, anyhow::Result<()>)> {
    let config = &ticket.config;
    let profile = &config.profiles[&ticket.profile];
    let (result, issue) = match Config::load(path).and_then(|current| {
        ensure!(
            current.fingerprint == config.fingerprint,
            "dispatch policy changed, restart the worker and manager"
        );
        profile
            .options()
            .check_binaries(profile.qwen_bin.as_deref())
    }) {
        Ok(()) => {
            runner::run_dispatch(store.clone(), data_dir, profile.run_options(ticket.clone()))
        }
        Err(error) => (Err(error), None),
    };
    let outcome = store.finish_dispatch(ticket, issue)?;
    Ok((outcome, result))
}

pub(crate) fn serve(
    store: Store,
    data_dir: &Path,
    path: &Path,
    once: bool,
    check: bool,
    status: bool,
) -> anyhow::Result<()> {
    let config = Arc::new(Config::load(path)?);
    let view = store.dispatch_overview(&config)?;
    if status || check {
        if check {
            for (name, profile) in &config.profiles {
                profile.check_client()?;
                profile
                    .options()
                    .check_sandbox(&profile.workdir)
                    .with_context(|| format!("profile '{name}' failed its sandbox check"))?;
            }
        }
        println!("{}", serde_json::to_string_pretty(&view)?);
        return Ok(());
    }
    let _worker_lock = store.dispatch_lock(&config.project)?;
    store.recover_dispatches(&config.project)?;
    eprintln!("dispatch worker ready for {}", config.project);
    loop {
        if let Some(ticket) = store.next_dispatch(config.clone())? {
            let (outcome, result) = execute_ticket(&store, data_dir, path, &ticket)?;
            println!("{outcome}");
            if let Err(error) = result {
                if once {
                    return Err(error);
                }
                eprintln!("dispatch {}: {error}", ticket.id);
            }
        } else if !once {
            std::thread::sleep(Duration::from_millis(400));
        }
        if once {
            return Ok(());
        }
    }
}
