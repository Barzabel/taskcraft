//! Opt-in clients share one admission, usage, recovery and delivery path with Qwen.
use super::{
    AttemptOutcome, Journal, QwenIoError, ResolvedModel, ResolvedPlan, RunOptions, RunOutcome,
    RunReport, Trace, command_for_binary,
    process::{Limit, Process, TICK},
    resolve_executable, role_contract, safe_env,
};
use crate::models::ErrorClass;
use crate::store::team::journal::Evidence;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant};

mod acp;
mod codex;
mod wire;
use wire::Wire;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Client {
    #[default]
    Qwen,
    Codex,
    CodexAppServer,
    CodexAcp,
    QwenAcp,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Sandbox {
    #[default]
    ReadOnly,
    WorkspaceWrite,
}

impl Sandbox {
    fn name(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::WorkspaceWrite => "workspace-write",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WindowsSandbox {
    #[default]
    Mxc,
    Unelevated,
}

#[derive(Debug)]
pub(super) struct MxcCheckFailed;

impl std::fmt::Display for MxcCheckFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(crate::store::team::dispatch::MXC_BLOCKER)
    }
}

#[derive(Clone, Debug, Default, clap::Args)]
pub struct ClientOptions {
    /// Local agent transport. Codex clients use a Responses API endpoint.
    #[arg(long, value_enum, default_value = "qwen")]
    pub client: Client,
    /// Codex CLI executable (default: codex on PATH).
    #[arg(long)]
    pub codex_bin: Option<PathBuf>,
    /// Executable for the Codex ACP adapter (default: codex-acp on PATH).
    #[arg(long)]
    pub acp_bin: Option<PathBuf>,
    /// Codex filesystem policy. Workspace writes require a developer.
    #[arg(long, value_enum, default_value = "read-only")]
    pub sandbox: Sandbox,
    /// Windows Codex sandbox for workspace writes. MXC by default, legacy mode is opt-in.
    #[arg(long, value_enum)]
    pub windows_sandbox: Option<WindowsSandbox>,
    /// Hard wall clock limit per invocation, seconds. New clients default to 600.
    #[arg(long)]
    pub client_timeout_secs: Option<u64>,
}

fn wall_seconds(input: &str) -> Option<u64> {
    let split = input
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(input.len());
    let (value, units) = input.split_at(split);
    let factor = match units {
        "" | "s" => 1,
        "m" => 60,
        "h" => 3600,
        _ => return None,
    };
    value
        .parse::<u64>()
        .ok()?
        .checked_mul(factor)
        .filter(|n| *n > 0)
}

impl ClientOptions {
    pub(crate) fn check_sandbox(&self, workdir: &Path) -> anyhow::Result<()> {
        use anyhow::Context;
        if cfg!(windows)
            && self.sandbox == Sandbox::WorkspaceWrite
            && self.windows_sandbox.unwrap_or_default() == WindowsSandbox::Mxc
        {
            codex::probe_mxc(self, workdir).context(MxcCheckFailed)?;
        }
        Ok(())
    }

    pub(crate) fn check_binaries(&self, qwen: Option<&Path>) -> anyhow::Result<()> {
        let client = match self.client {
            Client::Qwen | Client::QwenAcp => resolve_executable(qwen.unwrap_or(Path::new("qwen"))),
            _ => codex::binary(self),
        };
        anyhow::ensure!(
            client.is_file(),
            "client executable not found: {}",
            client.display()
        );
        if self.client == Client::CodexAcp {
            let adapter =
                resolve_executable(self.acp_bin.as_deref().unwrap_or(Path::new("codex-acp")));
            anyhow::ensure!(
                adapter.is_file(),
                "ACP executable not found: {}",
                adapter.display()
            );
        }
        Ok(())
    }

    pub(crate) fn limit(&self, plan: &ResolvedPlan) -> anyhow::Result<Option<Duration>> {
        // Every client gets a finite wall backstop (default 600 s), intersected
        // with the role plan. Qwen's own --max-wall-time still applies when the
        // plan sets it; the runner deadline only guards a plan that omits it.
        let mut seconds = self.client_timeout_secs.unwrap_or(600);
        anyhow::ensure!(
            (1..=86400).contains(&seconds),
            "client timeout must be 1..86400 seconds"
        );
        if let Some(value) = &plan.max_wall_time {
            let wall = wall_seconds(value).ok_or_else(|| {
                anyhow::anyhow!(
                    "max_wall_time must be a positive number of seconds or use s, m or h"
                )
            })?;
            seconds = seconds.min(wall);
        }
        Ok(Some(Duration::from_secs(seconds)))
    }

    pub(crate) fn validate(&self, role: &str, plan: &ResolvedPlan) -> anyhow::Result<()> {
        self.limit(plan)?;
        anyhow::ensure!(
            self.sandbox == Sandbox::ReadOnly
                || (role == "developer"
                    && matches!(self.client, Client::Codex | Client::CodexAppServer)),
            "workspace-write requires a developer using codex or codex-app-server"
        );
        anyhow::ensure!(
            self.windows_sandbox.is_none()
                || (cfg!(windows) && self.sandbox == Sandbox::WorkspaceWrite),
            "--windows-sandbox only applies to workspace-write on Windows"
        );
        anyhow::ensure!(
            self.acp_bin.is_none() || self.client == Client::CodexAcp,
            "--acp-bin is only for codex-acp"
        );
        anyhow::ensure!(
            self.codex_bin.is_none() || !matches!(self.client, Client::Qwen | Client::QwenAcp),
            "--codex-bin is only for Codex clients"
        );
        Ok(())
    }
}

pub(super) fn prepare(
    opts: &RunOptions,
    model: &ResolvedModel,
    home: &Path,
    mcp: &Value,
) -> anyhow::Result<Command> {
    let client = opts.client.client;
    let mut command = if client == Client::QwenAcp {
        let mut cmd = command_for_binary(&opts.qwen_bin);
        cmd.args([
            "--acp",
            "--bare",
            "--auth-type",
            "openai",
            "--openai-base-url",
            &model.base_url,
            "--model",
            &model.model,
        ]);
        cmd
    } else {
        codex::command(opts, model, home, mcp)?
    };
    let key = match &model.api_key_env {
        Some(name) => {
            std::env::var(name).map_err(|_| anyhow::anyhow!("provider key unavailable"))?
        }
        None => "local".to_owned(),
    };
    command
        .current_dir(&opts.workdir)
        .env_clear()
        .envs(safe_env(model.tier))
        .env("CI", "1")
        .env("NO_COLOR", "1")
        .env("DO_NOT_TRACK", "1")
        .env("OTEL_SDK_DISABLED", "true")
        .env("OPENAI_API_KEY", &key)
        .env("OPENAI_BASE_URL", &model.base_url);
    if client == Client::QwenAcp {
        let timeout = super::qwen_timeout_ms(model.timeout_s).to_string();
        command
            .env("QWEN_HOME", home)
            .env("QWEN_CODE_API_TIMEOUT_MS", &timeout)
            .env("QWEN_STREAM_IDLE_TIMEOUT_MS", timeout);
    } else {
        command
            .env("CODEX_HOME", home)
            .env("NO_BROWSER", "1")
            .env("MODEL_PROVIDER", "taskcraft")
            .env("INITIAL_AGENT_MODE", "read-only");
        if client == Client::CodexAcp {
            command
                .env("CODEX_PATH", codex::binary(&opts.client))
                .env("CODEX_API_KEY", key);
        }
    }
    Ok(command)
}

pub(super) struct Invocation<'a> {
    pub opts: &'a RunOptions,
    pub model: &'a ResolvedModel,
    pub home: &'a Path,
    pub server: &'a Value,
    pub trace: &'a Trace,
    pub max_tools: Option<u32>,
    pub calls: &'a crate::mcp::calls::Log,
    pub task_id: u64,
    pub attempt: usize,
}

type Protocol<T> = Result<T, &'static str>;
const MAX_REPORT: usize = 64 * 1024;

#[derive(Default)]
struct Turn {
    text: String,
    usage: Option<Value>,
    denied: bool,
    mcp_failed: bool,
    tools: u32,
    observed_action: bool,
    provider_failure: Option<ErrorClass>,
}

impl Turn {
    // Only classify explicit provider failures. A broken transport after an
    // action, a denial or a partial result must not replay side effects.
    fn provider_error(&mut self, error: &Value) {
        if self.tools != 0 || self.observed_action || !self.text.is_empty() || self.denied {
            return;
        }
        let message = error["message"].as_str().unwrap_or_default();
        let class = crate::models::classify(None, None, message);
        if matches!(
            class,
            ErrorClass::Capacity | ErrorClass::Server | ErrorClass::Timeout | ErrorClass::Transport
        ) {
            self.provider_failure = Some(class);
        }
    }

    fn tool(&mut self, invocation: &Invocation<'_>, name: Option<&str>) -> Protocol<()> {
        self.tools = self.tools.saturating_add(1);
        if invocation.max_tools.is_some_and(|max| self.tools > max) {
            invocation.trace.emit("client_tool_limit", json!({
                "task_id":invocation.task_id,"attempt":invocation.attempt,
                "client":invocation.opts.client.client,"number":self.tools,"max_tool_calls":invocation.max_tools,
                "tool":crate::mcp::calls::known(name.unwrap_or_default())
            }));
            return Err("client exceeded max_tool_calls");
        }
        self.text.clear();
        Ok(())
    }

    fn append(&mut self, text: &str) -> Protocol<()> {
        if self.text.len() + text.len() > MAX_REPORT {
            return Err("client report exceeds 64 KiB");
        }
        self.text.push_str(text);
        Ok(())
    }

    fn tokens(&mut self, input: &Value, output: &Value) {
        if let (Some(i), Some(o)) = (input.as_u64(), output.as_u64()) {
            self.usage = Some(json!({"input_tokens":i, "output_tokens":o}));
        }
    }

    fn finish(self, result: Protocol<()>) -> AttemptOutcome {
        let usage = self.usage;
        if let Err(diagnostic) = result {
            if let Some(class) = self.provider_failure {
                return AttemptOutcome::Failure {
                    started: true,
                    class,
                    message: "client reported a provider failure before tool execution".into(),
                    usage,
                };
            }
            return AttemptOutcome::ProtocolError { diagnostic, usage };
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Answer {
            outcome: RunOutcome,
            summary: String,
            checks: Vec<String>,
            risks: Vec<String>,
        }
        let Ok(answer) = serde_json::from_str::<Answer>(&self.text) else {
            return AttemptOutcome::ProtocolError {
                diagnostic: "expected one complete JSON report",
                usage,
            };
        };
        if answer.summary.trim().is_empty() {
            return AttemptOutcome::ProtocolError {
                diagnostic: "empty task summary",
                usage,
            };
        }
        let report = RunReport {
            outcome: answer.outcome,
            summary: answer.summary,
            checks: answer.checks,
            risks: answer.risks,
        };
        match report.outcome {
            RunOutcome::Done if self.denied => AttemptOutcome::ProtocolError {
                diagnostic: "client requested a denied operation",
                usage,
            },
            RunOutcome::Done if self.mcp_failed => AttemptOutcome::ProtocolError {
                diagnostic: "MCP tool failed; inspect runner_mcp_call in the run trace",
                usage,
            },
            RunOutcome::Done => AttemptOutcome::Success { report, usage },
            _ => AttemptOutcome::Rejected { report, usage },
        }
    }
}

impl Invocation<'_> {
    fn permission(&self, tool: &str, args: &Value) -> bool {
        if crate::mcp::DISPATCH_TOOLS.contains(&tool) {
            return self.opts.dispatch_config.is_some() && self.opts.role == "manager";
        }
        args["project"].as_str() == Some(&self.opts.project)
            && crate::mcp::RUNNER_TOOLS.contains(&tool)
    }

    fn session(&self, id: &str) {
        if id.len() <= 128
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_:.".contains(&c))
        {
            self.trace.emit(
                "client_session",
                json!({"client": self.opts.client.client,
                "session_id": id, "alias":self.model.alias}),
            );
        }
    }

    pub(super) fn execute(
        &self,
        command: &mut Command,
        prompt: &str,
        mut slot: Option<&mut Journal>,
        limit: &mut Limit<'_>,
    ) -> Result<AttemptOutcome, QwenIoError> {
        let proc = Process::spawn(command).map_err(QwenIoError::Spawn)?;
        if let Some(slot) = &mut slot {
            slot.started().map_err(|_| QwenIoError::Recovery)?;
        }
        let mut turn = Turn::default();
        let client = self.opts.client.client;
        let mut wire = Wire::new(
            proc,
            matches!(client, Client::QwenAcp | Client::CodexAcp),
            limit,
        );
        let prompt = format!("{}\n{prompt}", role_contract(&self.opts.role));
        let result = match client {
            Client::Codex => codex::exec(&mut wire, self, &prompt, &mut turn),
            Client::CodexAppServer => codex::app_server(&mut wire, self, &prompt, &mut turn),
            Client::QwenAcp | Client::CodexAcp => acp::run(&mut wire, self, &prompt, &mut turn),
            Client::Qwen => unreachable!(),
        };
        // Client notifications can be delayed, omitted or batched after the
        // actual operation. Consult the server before accepting a verdict,
        // recording a recoverable report or trying another provider.
        drop(wire);
        let result = match self.calls.report(self.trace, self.task_id, self.attempt) {
            Ok(summary) => {
                if summary.any {
                    turn.provider_failure = None;
                }
                turn.denied |= summary.scope_denied;
                if summary.exceeded {
                    Err("client exceeded max_tool_calls")
                } else {
                    result
                }
            }
            Err(_) => {
                turn.provider_failure = None;
                Err("runner MCP call log unavailable")
            }
        };
        let outcome = turn.finish(result);
        if let Some(slot) = slot {
            let evidence = match &outcome {
                AttemptOutcome::Success { report, .. } => Evidence::Report(report),
                _ => Evidence::Reject,
            };
            slot.snapshot(evidence).map_err(|_| QwenIoError::Recovery)?;
        }
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> Turn {
        Turn {
            text: json!({"summary":"done", "outcome":"done", "checks":[], "risks":[]}).to_string(),
            ..Turn::default()
        }
    }

    #[test]
    fn done_requires_exact_report_matching_a_successful_turn() {
        let mut valid = report();
        valid.tokens(&31.into(), &17.into());
        let AttemptOutcome::Success {
            usage: Some(usage), ..
        } = valid.finish(Ok(()))
        else {
            panic!("valid report was refused")
        };
        assert_eq!(usage, json!({"input_tokens":31,"output_tokens":17}));
        for text in [
            r#"{"outcome":"done","summary":"ok"}"#,
            r#"{"outcome":"done","summary":"  ","checks":[],"risks":[]}"#,
            r#"{"outcome":"done","summary":"ok","checks":[],"risks":[],"cost_usd":0}"#,
            r#"{"outcome":"done","summary":"ok","checks":[{}],"risks":[]}"#,
        ] {
            let turn = Turn {
                text: text.into(),
                ..Turn::default()
            };
            assert!(matches!(
                turn.finish(Ok(())),
                AttemptOutcome::ProtocolError { .. }
            ));
        }
        let mut refused = report();
        refused.denied = true;
        assert!(matches!(
            refused.finish(Ok(())),
            AttemptOutcome::ProtocolError { .. }
        ));
        assert!(matches!(
            report().finish(Err("cancelled")),
            AttemptOutcome::ProtocolError { .. }
        ));
        assert!(Turn::default().append(&"a".repeat(MAX_REPORT + 1)).is_err());
    }

    #[test]
    fn provider_failure_does_not_repeat_a_tool_call_or_partial_report() {
        let error = json!({"message":"HTTP 429 private provider diagnostic"});
        let mut turn = Turn::default();
        turn.provider_error(&error);
        let AttemptOutcome::Failure {
            started: true,
            class: ErrorClass::Capacity,
            message,
            ..
        } = turn.finish(Err("failed"))
        else {
            panic!("no safe fallback")
        };
        assert!(!message.contains("private"));
        for mut turn in [
            report(),
            Turn {
                observed_action: true,
                ..Turn::default()
            },
            Turn {
                tools: 1,
                ..Turn::default()
            },
            Turn {
                denied: true,
                ..Turn::default()
            },
        ] {
            turn.provider_error(&error);
            assert!(matches!(
                turn.finish(Err("failed")),
                AttemptOutcome::ProtocolError { .. }
            ));
        }
    }

    #[test]
    fn deadlines_intersect_role_and_operator_limits() {
        assert_eq!(wall_seconds("2h"), Some(7200));
        assert_eq!(wall_seconds("0"), None);
        assert_eq!(wall_seconds("2ms"), None);
        let opts = ClientOptions {
            client: Client::Codex,
            client_timeout_secs: Some(90),
            ..Default::default()
        };
        let mut plan = ResolvedPlan {
            role: "analyst".into(),
            chain: vec![],
            max_attempts: 1,
            fallback_on: vec![],
            max_wall_time: Some("1m".into()),
            max_tool_calls: Some(2),
        };
        assert_eq!(opts.limit(&plan).unwrap(), Some(Duration::from_secs(60)));
        plan.max_wall_time = Some("10m".into());
        assert_eq!(opts.limit(&plan).unwrap(), Some(Duration::from_secs(90)));
        let write = ClientOptions {
            sandbox: Sandbox::WorkspaceWrite,
            ..opts
        };
        assert!(write.validate("analyst", &plan).is_err());
        assert!(write.validate("developer", &plan).is_ok());

        // Qwen gets the same finite backstop instead of an open-ended run.
        let qwen = ClientOptions {
            client: Client::Qwen,
            client_timeout_secs: None,
            ..Default::default()
        };
        let mut qplan = ResolvedPlan {
            role: "developer".into(),
            chain: vec![],
            max_attempts: 1,
            fallback_on: vec![],
            max_wall_time: None,
            max_tool_calls: None,
        };
        assert_eq!(qwen.limit(&qplan).unwrap(), Some(Duration::from_secs(600)));
        qplan.max_wall_time = Some("1m".into());
        assert_eq!(qwen.limit(&qplan).unwrap(), Some(Duration::from_secs(60)));
        let qwen_operator = ClientOptions {
            client_timeout_secs: Some(90),
            ..qwen
        };
        qplan.max_wall_time = Some("10m".into());
        assert_eq!(
            qwen_operator.limit(&qplan).unwrap(),
            Some(Duration::from_secs(90))
        );
    }

    #[cfg(windows)]
    #[test]
    fn probe_mxc_drains_verbose_stderr_without_a_false_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake_codex.py");
        std::fs::write(
            &script,
            "import sys\nsys.stderr.write('x' * 200000)\nsys.stderr.flush()\nprint('MXC_OK')\n",
        )
        .unwrap();
        let launcher = dir.path().join("fake-codex.cmd");
        std::fs::write(
            &launcher,
            format!("@echo off\r\npython \"{}\" %*\r\n", script.display()),
        )
        .unwrap();
        let options = ClientOptions {
            codex_bin: Some(launcher),
            ..Default::default()
        };
        // Without draining stderr the child blocks on a full pipe and the
        // 15 s deadline reports a false MXC failure instead of reading MXC_OK.
        codex::probe_mxc(&options, dir.path()).unwrap();
    }
}
