"""Offline end-to-end manager, local spool and five worker transports. No provider keys."""
import argparse
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import time

from probe_coordination import P, PROJECT, connected, create
from probe_mcp import DEFAULT_EXE
from probe_runner import denied, offline_config


def send(**msg):
    print(json.dumps(msg), flush=True)


def fixture():
    """Invoked as a real child with only the runner's sanitized environment."""
    mode = Path("mode").read_text()
    report = json.dumps(dict(outcome="blocked" if mode == "blocked" else "done",
                             summary="result from fixture", checks=["verified"], risks=[]))
    if mode == "board-demo":
        report = json.dumps(dict(outcome="done", checks=[], risks=[],
                                 summary="Два отчёта сохранены. Проверьте расчёт перед приёмкой."))
    if mode == "chain-demo":
        report = json.dumps(dict(outcome="done", checks=[], risks=[],
                                 summary="Три отчёта сохранены. Сверьте результат перед приёмкой."))
    if mode == "chain":
        report = json.dumps(dict(outcome="done", checks=[], risks=[], summary="saved by " + Path.cwd().name))
    if mode == "broken":
        report = "not a report"
    assert not os.getenv("TASKCRAFT_FIXTURE_SECRET")
    assert os.environ["OPENAI_API_KEY"] == "local"
    with Path("launches").open("a") as out:
        print(mode, file=out)
    args = sys.argv[2:]
    if "--mcp-config" in args:
        assert args[args.index("--approval-mode") + 1] == "auto"
        cfg = json.loads(Path(args[args.index("--mcp-config") + 1]).read_text())
        assert "--dispatch-config" not in cfg["mcpServers"]["taskcraft"]["args"]
        assert sys.stdin.buffer.read()
        send(type="result", result=report)
        return
    if "exec" in args:
        assert args[args.index("--sandbox") + 1] == "read-only"
        assert "--ephemeral" in args and args[-1] == "-"
        assert sys.stdin.buffer.read()
        send(type="thread.started", thread_id="one")
        send(type="turn.started")
        if mode == "timeout":
            time.sleep(20)
            return
        if mode in ["capacity", "after-tool"]:
            if mode == "after-tool":
                send(type="item.started", item=dict(type="mcp_tool_call"))
            if 'model = "offline"' in (Path(os.environ["CODEX_HOME"]) / "config.toml").read_text():
                send(type="turn.failed", error=dict(message="429 capacity secret-should-not-leak"))
                return
        send(type="item.completed", item=dict(type="agent_message", text=report))
        Path(args[args.index("--output-last-message") + 1]).write_text(report)
        send(type="turn.completed", usage=dict(input_tokens=12, output_tokens=4))
        return
    acp = "app-server" not in args
    envelope = dict(jsonrpc="2.0") if acp else {}
    ready = False
    for line in sys.stdin.buffer:
        msg = json.loads(line)
        method = msg.get("method")
        args = msg.get("params")
        reply = lambda result: send(**envelope, id=msg["id"], result=result)
        if method == "initialize":
            reply(dict(protocolVersion=1) if acp else {})
        elif method == "initialized":
            continue
        elif method == "thread/start":
            assert args["ephemeral"] and args["sandbox"] == "read-only"
            assert "--dispatch-config" not in args["config"]["mcp_servers"]["taskcraft"]["args"]
            reply(dict(thread=dict(id="t"), model="offline", modelProvider="taskcraft",
                       sandbox=dict(type="readOnly")))
        elif method == "turn/start":
            assert args["outputSchema"]["additionalProperties"] is False
            reply(dict(turn=dict(id="turn")))
            if mode == "hang":
                Path("inflight").touch()
                continue
            if mode == "gate":
                Path("inflight").touch()
                deadline = time.monotonic() + 10
                while not Path("continue").exists() and time.monotonic() < deadline:
                    time.sleep(.04)
                assert Path("continue").exists()
            send(method="item/completed", params=dict(threadId="other", turnId="turn",
                 item=dict(type="agentMessage", text="ignore")))
            send(method="item/completed", params=dict(threadId="t", turnId="turn",
                 item=dict(type="agentMessage", text=report)))
            send(method="turn/completed", params=dict(threadId="t", turn=dict(id="turn", status="completed")))
        elif method == "turn/interrupt":
            Path("interrupted").touch()
            send(method="turn/completed", params=dict(threadId="t", turn=dict(id="turn", status="interrupted")))
            return
        elif method == "session/new":
            server, = args["mcpServers"]
            assert server["name"] == "taskcraft" and "--dispatch-config" not in server["args"]
            reply(dict(sessionId="a", modes=dict(currentModeId="read-only"),
                       configOptions=[dict(id="model", currentValue="offline")]))
        elif method == "qwen/status/session/resources":
            reply(dict(mcp=dict(servers=[dict(name="taskcraft", mcpStatus="connected")] if ready else [])))
            ready = True
        elif method == "session/prompt":
            prompt_id = msg["id"]
            assert "--acp" not in sys.argv or ready
            if mode == "hang":
                Path("inflight").touch()
                continue
            if mode == "deny":
                send(**envelope, id=80, method="session/request_permission", params=dict(sessionId="a",
                    toolCall=dict(toolCallId="shell"), options=[dict(kind="allow_always", optionId="yes")]))
                assert json.loads(sys.stdin.buffer.readline())["result"]["outcome"]["outcome"] == "cancelled"
            for chunk in [report[:5], report[5:]]:
                send(**envelope, method="session/update", params=dict(sessionId="a", update=dict(
                    sessionUpdate="agent_message_chunk", content=dict(type="text", text=chunk))))
            reply(dict(stopReason="end_turn"))
        elif method == "session/cancel":
            Path("interrupted").touch()
            send(**envelope, id=prompt_id, result=dict(stopReason="cancelled"))
            return
        else:
            raise AssertionError(method)


def setup(root, ids):
    launcher = root / ("fixture.cmd" if os.name == "nt" else "fixture.sh")
    script = str(Path(__file__).resolve())
    if os.name == "nt":
        launcher.write_text(f'@echo off\n"{sys.executable}" -X utf8 "{script}" --fixture %*\n')
    else:
        launcher.write_text("#!/bin/sh\nexec " + shlex.join([sys.executable, script, "--fixture"]) + ' "$@"\n')
        launcher.chmod(0o700)
    offline_config(root, ["offline", "backup"])
    profiles = {}
    for client in ["qwen", "codex", "codex-app-server", "codex-acp", "qwen-acp"]:
        p = dict(role="developer", client=client, model_config="models.json", workdir=".", timeout_secs=20)
        p["qwen_bin" if "qwen" in client else "codex_bin"] = str(launcher)
        if client == "codex-acp":
            p["acp_bin"] = str(launcher)
        profiles[client] = p
    profiles["qwen"]["handoff_to"] = "testing"
    profiles["short"] = dict(profiles["codex"], timeout_secs=2)
    config = root / "dispatch.json"
    config.write_text(json.dumps(dict(version=1, project=PROJECT, manager="boss", tasks=ids, profiles=profiles)))
    return config


def probe(exe, root):
    data = root / "data"
    os.environ["TASKCRAFT_LOCAL_DIR"] = str(root / "local")
    os.environ["TASKCRAFT_FIXTURE_SECRET"] = "never-pass-to-client"
    cases = [("qwen", "ok"), ("codex", "ok"), ("codex-app-server", "ok"), ("codex-acp", "ok"),
             ("qwen-acp", "ok"), ("codex", "blocked"), ("codex-app-server", "broken"),
             ("codex-acp", "deny"), ("codex-app-server", "hang"), ("qwen-acp", "hang"),
             ("codex", "capacity"), ("codex", "after-tool"), ("short", "timeout")]
    with connected(exe, data) as admin:
        admin.call_tool("project_create", {"name": PROJECT})
        ids = [create(admin, f"fixture {i}")["id"] for i in range(len(cases) + 1)]
        outside = create(admin, "outside")["id"]
        cfg = setup(root, ids)
        args = ["--dispatch-config", str(cfg)]
        worker = [exe, "--data-dir", data, "agent", "dispatch", "--config", cfg]
        subprocess.run(worker + ["--check"], check=True, stdout=subprocess.DEVNULL, timeout=15)
        denied(admin, "agent_dispatch", dict(task_id=1, profile="qwen", request_id="no"))
        with connected(exe, data, mcp_args=args) as first:
            assert not first.call_tool("agent_dispatch_status", {})["worker_running"]
            denied(first, "agent_dispatch_status", dict(wait_secs=1))
            denied(first, "agent_dispatch_status", dict(dispatch_id="invalid", wait_secs=26))
            names = {t["name"] for t in first.request("tools/list", {})["tools"]}
            assert len(names) == 14 and "agent_dispatch" in names and "agent_work" not in names, names
            assert first.call_tool("task_plan_review", dict(P, parent=1))["children"] == []
            denied(first, "task_plan_review", dict(project="other", parent=1))
            denied(first, "task_plan", dict(P, parent=1, text="- forbidden"))
            denied(first, "task_list", dict(project="other"))
            denied(first, "task_comment_add", dict(P, id=1, text="forbidden", author="boss"))
            start = dict(task_id=ids[0], profile="qwen", request_id="first")
            for changes in [dict(task_id=outside), dict(profile="unknown"), dict(command="anything"),
                            dict(workdir=".."), dict(project=PROJECT), dict(agent_id="dev")]:
                denied(first, "agent_dispatch", dict(start, **changes))
            queued = first.call_tool("agent_dispatch", start)
            assert queued["state"] == "queued" and not (root / "launches").exists()
        # The first MCP process is gone. Its receipt remains valid after reconnect.
        with connected(exe, data, mcp_args=args) as manager:
            assert manager.call_tool("agent_dispatch", start) == queued
            denied(manager, "agent_dispatch", dict(start, profile="codex"))
            denied(manager, "agent_dispatch", dict(start, request_id="second"))
            launches = 0
            for i, (client, mode) in enumerate(cases):
                (root / "mode").write_text(mode)
                for marker in ["inflight", "interrupted"]:
                    (root / marker).unlink(missing_ok=True)
                req = start if not i else dict(task_id=ids[i], profile=client, request_id=f"job{i}")
                job = manager.call_tool("agent_dispatch", req)
                key = dict(dispatch_id=job["dispatch_id"])
                with subprocess.Popen(worker + ["--once"], stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
                    if mode == "hang":
                        until = time.monotonic() + 14
                        while not (root / "inflight").exists() and proc.poll() is None and time.monotonic() < until:
                            time.sleep(.05)
                        assert (root / "inflight").exists()
                        assert manager.call_tool("agent_dispatch_status", {})["worker_running"]
                        assert manager.call_tool("agent_dispatch_cancel", key)["state"] == "cancelling"
                        terminal = manager.call_tool("agent_dispatch_status", dict(key, wait_secs=10))
                        assert terminal["state"] == "cancelled", terminal
                    stdout, stderr = proc.communicate(timeout=28)
                    assert (proc.returncode == 0) == (mode in ("ok", "capacity")), (client, mode, stderr, stdout)
                expected = {"hang": "cancelled", "blocked": "blocked",
                            "capacity": "completed",
                            "ok": "handed_off" if not i else "completed"}.get(mode, "failed")
                result = manager.call_tool("agent_dispatch_status", key)
                assert result["state"] == expected and result["attempt"] == 1, (result, stdout, stderr)
                assert manager.call_tool("agent_dispatch", req) == result
                if mode == "hang":
                    assert (root / "interrupted").exists(), "no protocol cancellation"
                task = admin.call_tool("task_get", dict(P, id=ids[i]))
                assert task["status"] == ("completed" if expected == "completed" else "pending"), task
                if not i:
                    assert task["work_type"] == "testing"
                launches += 2 if mode == "capacity" else 1
                assert len((root / "launches").read_text().splitlines()) == launches
                print(f"{client} {mode} -> {expected}")
            last = manager.call_tool("agent_dispatch", dict(task_id=ids[-1], profile="codex", request_id="last"))
            assert manager.call_tool("agent_dispatch_cancel", dict(dispatch_id=last["dispatch_id"]))["state"] == "cancelled"
            assert len(manager.call_tool("agent_dispatch_status", {})["recent"]) == len(ids)
            subprocess.run(worker + ["--once"], check=True, capture_output=True, timeout=10)
            assert len((root / "launches").read_text().splitlines()) == launches
            for path in (data / PROJECT).rglob("*.json*"):
                assert b"secret-should-not-leak" not in path.read_bytes(), path

            # Exercise the normal long-lived worker and a reconnect while it polls.
            (root / "mode").write_text("ok")
            with subprocess.Popen(worker, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as daemon:
                try:
                    until = time.monotonic() + 10
                    while not manager.call_tool("agent_dispatch_status", {})["worker_running"]:
                        assert daemon.poll() is None and time.monotonic() < until
                        time.sleep(.1)
                    other = subprocess.run(worker + ["--once"], capture_output=True, timeout=10)
                    assert other.returncode and b"already running" in other.stderr
                    request = dict(task_id=ids[-1], profile="codex", request_id="retry-last")
                    receipt = manager.call_tool("agent_dispatch", request)
                    with connected(exe, data, mcp_args=args) as second:
                        assert second.call_tool("agent_dispatch", request)["dispatch_id"] == receipt["dispatch_id"]
                        final = second.call_tool("agent_dispatch_status",
                                                 dict(dispatch_id=receipt["dispatch_id"], wait_secs=15))
                        assert final["state"] == "completed", final
                    assert len((root / "launches").read_text().splitlines()) == launches + 1
                finally:
                    daemon.terminate()
                    daemon.wait(timeout=10)
            assert not manager.call_tool("agent_dispatch_status", {})["worker_running"]
            print("Persistent worker, exclusive lock and reconnect OK")


if __name__ == "__main__":
    if sys.argv[1:2] == ["--fixture"]:
        fixture()
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("--exe", type=Path, default=DEFAULT_EXE)
        with tempfile.TemporaryDirectory(prefix="taskcraft-dispatch-") as root:
            probe(Path(parser.parse_args().exe).resolve(), Path(root))
        print("DISPATCH OK")
