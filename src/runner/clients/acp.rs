//! ACP v1, one fresh session per admitted call. No client filesystem, terminal
//! or authentication capabilities are advertised. Never persist an approval.
use super::*;
use std::collections::HashMap;

fn server(mcp: &Value) -> Value {
    let env = mcp["env"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(name, value)| json!({"name":name,"value":value}))
        .collect::<Vec<_>>();
    json!({"name":"taskcraft","command":mcp["command"],"args":mcp["args"],"env":env})
}

fn ready(wire: &mut Wire<'_, '_>, session: &str) -> Protocol<()> {
    // Qwen can acknowledge session/new before the MCP tool list is available.
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        let resources = wire.call(
            "qwen/status/session/resources",
            json!({"sessionId":session}),
        )?;
        if resources["mcp"]["servers"]
            .as_array()
            .is_some_and(|servers| {
                servers
                    .iter()
                    .any(|entry| entry["name"] == "taskcraft" && entry["mcpStatus"] == "connected")
            })
        {
            return Ok(());
        }
        if Instant::now() >= until {
            return Err("Qwen MCP server did not become ready");
        }
        std::thread::sleep(TICK);
    }
}

fn allow(inv: &Invocation<'_>, request: &Value, prior: &Value) -> bool {
    let call = &request["toolCall"];
    let args = &prior["rawInput"];
    match inv.opts.client.client {
        Client::CodexAcp => {
            request["_meta"]["is_mcp_tool_approval"] == true
                && prior["_meta"]["is_mcp_tool_call"] == true
                && args["server"] == "taskcraft"
                && inv.permission(args["tool"].as_str().unwrap_or(""), &args["arguments"])
        }
        Client::QwenAcp => {
            let name = &call["_meta"]["toolName"];
            prior["_meta"]["serverId"] == "taskcraft"
                && prior["_meta"]["provenance"] == "mcp"
                && *name == prior["_meta"]["toolName"]
                && name
                    .as_str()
                    .and_then(|s| s.strip_prefix("mcp__taskcraft__"))
                    .is_some_and(|tool| inv.permission(tool, &call["rawInput"]))
        }
        _ => false,
    }
}

fn messages(
    wire: &mut Wire<'_, '_>,
    inv: &Invocation<'_>,
    session: &str,
    id: u64,
    turn: &mut Turn,
) -> Protocol<()> {
    let mut calls = HashMap::<String, Value>::new();
    let mut message_id = Value::Null;
    loop {
        let msg = wire.next()?;
        let p = &msg["params"];
        if msg.get("method").is_none() {
            if msg["id"] != id {
                continue;
            }
            let result = &msg["result"];
            turn.tokens(
                &result["usage"]["inputTokens"],
                &result["usage"]["outputTokens"],
            );
            return if msg.get("error").is_none() && result["stopReason"] == "end_turn" {
                Ok(())
            } else {
                if let Some(error) = msg.get("error") {
                    turn.provider_error(error);
                }
                Err("ACP prompt interrupted or unsuccessful")
            };
        }
        if msg.get("id").is_some() {
            if msg["method"] != "session/request_permission" {
                if msg["method"].as_str().is_some_and(|method| {
                    method.starts_with("fs/") || method.starts_with("terminal/")
                }) {
                    turn.denied = true;
                }
                wire.reject(&msg)?;
                continue;
            }
            let call = p["toolCall"]["toolCallId"]
                .as_str()
                .and_then(|key| calls.remove(key));
            let option = p["options"]
                .as_array()
                .and_then(|items| items.iter().find(|item| item["kind"] == "allow_once"))
                .and_then(|o| o["optionId"].as_str());
            let outcome = match option {
                Some(option)
                    if p["sessionId"] == session && call.is_some_and(|c| allow(inv, p, &c)) =>
                {
                    json!({"outcome":"selected","optionId":option})
                }
                _ => {
                    turn.denied = true;
                    json!({"outcome":"cancelled"})
                }
            };
            wire.send(json!({"id":msg["id"],"result":{"outcome":outcome}}))?;
            continue;
        }
        if msg["method"] != "session/update" || p["sessionId"] != session {
            continue;
        }
        let update = &p["update"];
        if update.get("parentToolCallId").is_some_and(|v| !v.is_null())
            || update["_meta"]
                .get("parentToolCallId")
                .is_some_and(|v| !v.is_null())
        {
            continue;
        }
        match update["sessionUpdate"].as_str() {
            Some("tool_call") => {
                let name = update["_meta"]["toolName"]
                    .as_str()
                    .and_then(|n| n.strip_prefix("mcp__taskcraft__"))
                    .or_else(|| update["rawInput"]["tool"].as_str());
                turn.tool(inv, name)?;
                if let Some(key) = update["toolCallId"].as_str() {
                    if key.len() > 256 || calls.len() >= 128 {
                        return Err("too many pending ACP calls");
                    }
                    if update.to_string().len() <= MAX_REPORT {
                        calls.insert(
                            key.into(),
                            json!({"rawInput":update["rawInput"],"_meta":update["_meta"]}),
                        );
                    }
                }
            }
            Some("tool_call_update") => {
                if matches!(update["status"].as_str(), Some("failed" | "completed"))
                    && let Some(key) = update["toolCallId"].as_str()
                {
                    calls.remove(key);
                }
            }
            Some("agent_message_chunk") if update["content"]["type"] == "text" => {
                if update["messageId"] != message_id {
                    turn.text.clear();
                    message_id = update["messageId"].clone();
                }
                turn.append(
                    update["content"]["text"]
                        .as_str()
                        .ok_or("invalid ACP text chunk")?,
                )?;
            }
            _ => (),
        }
    }
}

pub(super) fn run(
    wire: &mut Wire<'_, '_>,
    inv: &Invocation<'_>,
    prompt: &str,
    turn: &mut Turn,
) -> Protocol<()> {
    let init = wire.call(
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{},
        "clientInfo":{"name":"taskcraft","version":env!("CARGO_PKG_VERSION")}}),
    )?;
    if init["protocolVersion"] != 1 {
        return Err("expected ACP protocol version 1");
    }
    let new = wire.call(
        "session/new",
        json!({"cwd":inv.opts.workdir,
        "mcpServers":[server(inv.server)]}),
    )?;
    let sid = new["sessionId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("missing ACP session id")?;
    inv.session(sid);
    let model = new["configOptions"]
        .as_array()
        .and_then(|list| list.iter().find(|c| c["id"] == "model"))
        .and_then(|c| c["currentValue"].as_str())
        .ok_or("ACP client did not identify its active model")?;
    if model != inv.model.model
        && !(inv.opts.client.client == Client::QwenAcp
            && model.strip_prefix("$runtime|openai|").unwrap_or(model)
                == format!("{}(openai)", inv.model.model))
    {
        return Err("ACP client selected an unexpected model");
    }
    if inv.opts.client.client == Client::QwenAcp {
        ready(wire, sid)?;
    } else if new["modes"]["currentModeId"] != "read-only" {
        return Err("Codex ACP did not enter read-only mode");
    }
    let id = wire.request(
        "session/prompt",
        json!({"sessionId":sid,
        "prompt":[{"type":"text","text":prompt}]}),
    )?;
    let result = messages(wire, inv, sid, id, turn);
    if result.is_err() {
        wire.shutdown(
            json!({"method":"session/cancel","params":{"sessionId":sid}}),
            Some(id),
        );
    } else if init["agentCapabilities"]["sessionCapabilities"]["close"].is_object() {
        wire.shutdown(
            json!({"id":id+1,"method":"session/close","params":{"sessionId":sid}}),
            Some(id + 1),
        );
    }
    result
}
