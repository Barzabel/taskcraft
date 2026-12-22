//! Native Codex clients. Keep the provider, MCP surface and sandbox scoped to this call.
use super::*;

pub(super) fn binary(options: &ClientOptions) -> PathBuf {
    let path = resolve_executable(options.codex_bin.as_deref().unwrap_or(Path::new("codex")));
    // Some ACP adapters execute CODEX_PATH without a shell. Prefer the actual
    // npm payload when the default PATH entry is a .cmd shim.
    #[cfg(windows)]
    if options.codex_bin.is_none()
        && path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("cmd"))
        && let Some(base) = path.parent()
    {
        let (arch, target) = if cfg!(target_arch = "aarch64") {
            ("arm64", "aarch64")
        } else {
            ("x64", "x86_64")
        };
        let bin = base.join(format!("node_modules/@openai/codex/node_modules/@openai/codex-win32-{arch}/vendor/{target}-pc-windows-msvc/bin/codex.exe"));
        if bin.is_file() {
            return bin;
        }
    }
    path
}

// A workspaceWrite reply from thread/start does not establish that the OS
// can actually start an MXC process. Use the documented local compatibility
// check with a fresh home and no provider credentials, before task pickup.
pub(super) fn probe_mxc(options: &ClientOptions, workdir: &Path) -> anyhow::Result<()> {
    let home = super::super::TempDir::new("taskcraft-mxc")?;
    let cmd_exe = PathBuf::from(
        std::env::var_os("SystemRoot")
            .ok_or_else(|| anyhow::anyhow!("missing Windows system root"))?,
    )
    .join("System32")
    .join("cmd.exe");
    let mut command = command_for_binary(&binary(options));
    command
        .current_dir(workdir)
        .env_clear()
        .envs(safe_env(crate::models::Tier::Local))
        .env("CODEX_HOME", home.path())
        .env("CI", "1")
        .env("DO_NOT_TRACK", "1")
        .env("OTEL_SDK_DISABLED", "true")
        .args([
            "-c",
            "windows.sandbox=mxc",
            "sandbox",
            "--include-managed-config",
            "--permission-profile",
            ":workspace",
            "--",
        ])
        .arg(cmd_exe)
        .args(["/d", "/c", "echo", "MXC_OK"]);
    let mut process = Process::spawn(&mut command)?;
    drop(process.child.stdin.take());
    // Drain stderr while waiting: a verbose probe that fills the stderr pipe
    // would otherwise block the child and trip the deadline as a false MXC
    // failure. The verdict comes from stdout (MXC_OK) only.
    let mut stderr = process.child.stderr.take().expect("piped stderr");
    let mut limit = Limit::new(Some(Duration::from_secs(15)), &|| false);
    let result = std::thread::scope(|scope| {
        let drain = scope.spawn(move || {
            let _ = std::io::copy(&mut stderr, &mut std::io::sink());
        });
        let waited = process.wait(&mut limit);
        let _ = drain.join();
        waited
    })?
    .map_err(anyhow::Error::msg)?;
    let mut output = Vec::new();
    process
        .child
        .stdout
        .take()
        .expect("piped stdout")
        .take(128)
        .read_to_end(&mut output)?;
    anyhow::ensure!(
        result.success() && output.trim_ascii() == b"MXC_OK",
        "Codex sandbox did not confirm MXC_OK. Check device compatibility and managed requirements"
    );
    Ok(())
}

fn schema() -> Value {
    let lines = json!({"type":"array","items":{"type":"string"}});
    json!({"type":"object", "additionalProperties":false,
        "properties":{"outcome":{"type":"string","enum":["done","blocked","failed"]},
            "summary":{"type":"string"},"checks":lines,"risks":lines},
        "required":["outcome","summary","checks","risks"]})
}

pub(super) fn command(
    opts: &RunOptions,
    model: &ResolvedModel,
    home: &Path,
    mcp: &Value,
) -> anyhow::Result<Command> {
    let options = &opts.client;
    let mut config = format!(
        "model = {}\nmodel_provider = \"taskcraft\"\napproval_policy = \"never\"\nsandbox_mode = \"{}\"\n\
         check_for_update_on_startup = false\ncli_auth_credentials_store = \"file\"\n\
         [analytics]\nenabled = false\n[model_providers.taskcraft]\nname = \"Taskcraft\"\n\
         base_url = {}\nwire_api = \"responses\"\nenv_key = \"OPENAI_API_KEY\"\n\
         request_max_retries = 0\nstream_max_retries = 0\nstream_idle_timeout_ms = {}\n",
        json!(model.model),
        options.sandbox.name(),
        json!(model.base_url),
        model.timeout_s.saturating_mul(1000).min(u32::MAX as u64)
    );
    if cfg!(windows) && options.sandbox == Sandbox::WorkspaceWrite {
        // A fresh CODEX_HOME without a Windows backend can silently downgrade
        // workspace-write to readOnly. Never provision an elevated sandbox,
        // or silently switch to a weaker backend on unsupported machines.
        config.push_str(&format!(
            "[windows]\nsandbox = {}\n",
            json!(options.windows_sandbox.unwrap_or_default())
        ));
    }
    let mut cmd = match options.client {
        Client::CodexAcp => {
            command_for_binary(options.acp_bin.as_deref().unwrap_or(Path::new("codex-acp")))
        }
        Client::CodexAppServer => {
            let mut cmd = command_for_binary(&binary(options));
            cmd.args(["app-server", "--listen", "stdio://"]);
            cmd
        }
        Client::Codex => {
            let server = &mcp["mcpServers"]["taskcraft"];
            // These are JSON strings and string arrays, also valid TOML basic strings.
            config.push_str(&format!(
                "[mcp_servers.taskcraft]\ncommand = {}\nargs = {}\nrequired = true\nstartup_timeout_sec = 15\n[mcp_servers.taskcraft.env]\n",
                server["command"], server["args"]));
            for (key, value) in server["env"].as_object().unwrap() {
                config.push_str(&format!("{} = {value}\n", json!(key)));
            }
            // The server itself enforces project, registration, task and attempt.
            // Never approve shell, file tools or an arbitrary MCP server here.
            for tool in opts.mcp_tools() {
                config.push_str(&format!(
                    "[mcp_servers.taskcraft.tools.{tool}]\napproval_mode = \"approve\"\n"
                ));
            }
            let path = home.join("report.schema.json");
            std::fs::write(&path, serde_json::to_vec(&schema())?)?;
            let mut cmd = command_for_binary(&binary(options));
            cmd.args([
                "exec",
                "--ephemeral",
                "--json",
                "--sandbox",
                options.sandbox.name(),
                "--skip-git-repo-check",
                "--output-schema",
            ])
            .arg(path)
            .arg("--output-last-message")
            .arg(home.join("answer.json"))
            .arg("-");
            cmd
        }
        _ => unreachable!(),
    };
    std::fs::write(home.join("config.toml"), config)?;
    cmd.current_dir(&opts.workdir);
    Ok(cmd)
}

pub(super) fn exec(
    wire: &mut Wire<'_, '_>,
    inv: &Invocation<'_>,
    prompt: &str,
    turn: &mut Turn,
) -> Protocol<()> {
    wire.input(prompt)?;
    let mut started = false;
    let mut completed = false;
    while let Some(event) = wire.read()? {
        if completed {
            return Err("unexpected Codex events after completion");
        }
        let item = &event["item"];
        match event["type"].as_str() {
            Some("thread.started") => inv.session(event["thread_id"].as_str().unwrap_or_default()),
            Some("turn.started") if !started => started = true,
            Some("turn.started") => return Err("multiple Codex turns"),
            Some("item.started") if is_tool(item) => turn.tool(inv, item["tool"].as_str())?,
            Some("item.completed") if item["type"] == "agent_message" => {
                turn.text.clear();
                turn.append(item["text"].as_str().ok_or("missing Codex message")?)?;
            }
            Some("item.completed") => check_tool(item, turn),
            Some("turn.completed") if started => {
                completed = true;
                turn.tokens(
                    &event["usage"]["input_tokens"],
                    &event["usage"]["output_tokens"],
                );
            }
            Some("error" | "turn.failed") => {
                let error = if event["type"] == "error" {
                    &event
                } else {
                    &event["error"]
                };
                turn.provider_error(error);
                return Err("Codex reported a failed turn");
            }
            _ => (),
        }
    }
    wire.wait_success()?;
    if !completed {
        return Err("Codex did not complete its turn");
    }
    let file = std::fs::File::open(inv.home.join("answer.json"))
        .map_err(|_| "missing Codex last message")?;
    let mut last = String::new();
    file.take(MAX_REPORT as u64 + 1)
        .read_to_string(&mut last)
        .map_err(|_| "invalid Codex last message")?;
    if last.len() > MAX_REPORT || last.trim() != turn.text.trim() {
        return Err("Codex final message mismatch");
    }
    Ok(())
}

fn is_tool(item: &Value) -> bool {
    matches!(
        item["type"].as_str(),
        Some(
            "command_execution"
                | "commandExecution"
                | "file_change"
                | "fileChange"
                | "mcp_tool_call"
                | "mcpToolCall"
                | "web_search"
                | "webSearch"
                | "collab_tool_call"
                | "collabAgentToolCall"
                | "dynamicToolCall"
        )
    )
}

fn check_tool(item: &Value, turn: &mut Turn) {
    turn.observed_action |= is_tool(item);
    turn.denied |= matches!(item["status"].as_str(), Some("denied" | "declined"));
    turn.mcp_failed |= matches!(item["type"].as_str(), Some("mcpToolCall" | "mcp_tool_call"))
        && (item["status"] == "failed"
            || item["result"]["isError"] == true
            || item["result"]["is_error"] == true);
}

fn approval(
    wire: &Wire<'_, '_>,
    inv: &Invocation<'_>,
    msg: &Value,
    tid: &str,
    turn_id: &str,
    turn: &mut Turn,
) -> Protocol<()> {
    let p = &msg["params"];
    turn.observed_action = true;
    let meta = &p["_meta"];
    if msg["method"] == "mcpServer/elicitation/request" {
        let allowed = p["threadId"] == tid
            && p["turnId"] == turn_id
            && p["serverName"] == "taskcraft"
            && meta["codex_approval_kind"] == "mcp_tool_call"
            && inv.permission(
                meta["tool_name"].as_str().unwrap_or(""),
                &meta["tool_params"],
            );
        turn.denied |= !allowed;
        let result = if allowed {
            json!({"action":"accept","content":{}})
        } else {
            json!({"action":"decline","content":null})
        };
        return wire.send(json!({"id":msg["id"],"result":result}));
    }
    turn.denied = true;
    match msg["method"].as_str() {
        Some("item/commandExecution/requestApproval" | "item/fileChange/requestApproval") => {
            wire.send(json!({"id":msg["id"],"result":{"decision":"decline"}}))
        }
        _ => wire.reject(msg),
    }
}

pub(super) fn app_server(
    wire: &mut Wire<'_, '_>,
    inv: &Invocation<'_>,
    prompt: &str,
    turn: &mut Turn,
) -> Protocol<()> {
    wire.call(
        "initialize",
        json!({"clientInfo":{"name":"taskcraft","title":"Taskcraft",
        "version":env!("CARGO_PKG_VERSION")},"capabilities":{}}),
    )?;
    wire.send(json!({"method":"initialized"}))?;
    let mut server = inv.server.clone();
    server["required"] = true.into();
    let t = wire.call(
        "thread/start",
        json!({"model":inv.model.model,"modelProvider":"taskcraft",
        "config":{"mcp_servers":{"taskcraft":server}},"cwd":inv.opts.workdir,
        "sandbox":inv.opts.client.sandbox.name(),"approvalPolicy":"on-request","ephemeral":true}),
    )?;
    if t["model"] != inv.model.model || t["modelProvider"] != "taskcraft" {
        return Err("Codex did not select the configured model and provider");
    }
    let sandbox = match inv.opts.client.sandbox {
        Sandbox::ReadOnly => "readOnly",
        Sandbox::WorkspaceWrite => "workspaceWrite",
    };
    if t["sandbox"]["type"] != sandbox {
        return Err("Codex did not apply the requested sandbox");
    }
    let tid = t["thread"]["id"]
        .as_str()
        .ok_or("missing Codex thread id")?;
    inv.session(tid);
    let response = wire.call(
        "turn/start",
        json!({"threadId":tid,"input":[{"type":"text","text":prompt}],
        "outputSchema":schema()}),
    )?;
    let id = response["turn"]["id"]
        .as_str()
        .ok_or("missing Codex turn id")?;
    let result = (|| loop {
        let msg = wire.next()?;
        let p = &msg["params"];
        if msg.get("method").is_some() && msg.get("id").is_some() {
            approval(wire, inv, &msg, tid, id, turn)?;
            continue;
        }
        if p["threadId"] != tid || (p["turnId"].is_string() && p["turnId"] != id) {
            continue;
        }
        let item = &p["item"];
        match msg["method"].as_str() {
            Some("item/agentMessage/delta") => turn.observed_action = true,
            Some("item/started") if is_tool(item) => turn.tool(inv, item["tool"].as_str())?,
            Some("item/completed") if item["type"] == "agentMessage" => {
                turn.text.clear();
                turn.append(item["text"].as_str().ok_or("missing Codex message")?)?;
            }
            Some("item/completed") => check_tool(item, turn),
            Some("thread/tokenUsage/updated") => {
                let total = &p["tokenUsage"]["total"];
                turn.tokens(&total["inputTokens"], &total["outputTokens"]);
            }
            Some("turn/completed") if p["turn"]["id"] == id => {
                break if p["turn"]["status"] == "completed" {
                    Ok(())
                } else {
                    if p["turn"]["status"] == "failed" {
                        turn.provider_error(&p["turn"]["error"]);
                    }
                    Err("Codex turn failed or interrupted")
                };
            }
            _ => (),
        }
    })();
    if result.is_err() {
        wire.shutdown(
            json!({"id":90,"method":"turn/interrupt",
            "params":{"threadId":tid,"turnId":id}}),
            None,
        );
    }
    result
}
