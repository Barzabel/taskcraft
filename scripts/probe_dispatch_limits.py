"""Reproduce late client events, MCP reconnects and unavailable Windows MXC offline."""
import argparse
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import threading

from probe_coordination import P, PROJECT, connected
from probe_dispatch_clients import Fixture, Model, tools
from probe_mcp import DEFAULT_EXE, ProbeError
from probe_runner import offline_config

SECRET = "private-argument-never-log"


class ToolSequence(Model):
    """Local responses for an installed Codex CLI. No prompts are persisted."""
    def next_step(self, request):
        names = list(tools(request))
        if self.requests == 1:
            prompt = json.dumps(request)
            self.hint = "max_tool_calls=6" in prompt and "task_get" in prompt
        if self.mode in ("error", "scope"):
            sequence = [("task_get", dict(project=SECRET if self.mode == "scope" else PROJECT, id=9876543))]
        else:
            sequence = [("project_get", P), ("team_status", P), ("task_get", dict(P, id=1)),
                        ("runner_inbox", dict(P, limit=1)), ("task_get", dict(P, id=1))]
            if self.mode == "limit":
                sequence.append(("task_search", dict(P, query="ticket", limit=1)))
            sequence.append(("task_comment_add", dict(P, id=1, author="analyst", role="analyst",
                                                      text=SECRET, client_message_id="note-once")))
        if self.requests > len(sequence):
            return None, None
        name, params = sequence[self.requests - 1]
        return next(key for key in names if key.endswith(name)), params


def fixture():
    if "sandbox" in sys.argv:
        assert "--include-managed-config" in sys.argv
        assert "windows.sandbox=mxc" in sys.argv and ":workspace" in sys.argv
        assert not os.getenv("OPENAI_API_KEY") and os.getenv("CODEX_HOME")
        print("native MXC is unavailable on this executor", file=sys.stderr)
        sys.exit(1)
    Path("launched").touch()
    import tomllib
    home = Path(os.environ["CODEX_HOME"])
    server = tomllib.loads((home / "config.toml").read_text())["mcp_servers"]["taskcraft"]
    os.environ.update(server["env"])
    args = server["args"][1:]
    task = int(args[args.index("--runner-task") + 1])
    prompt = sys.stdin.buffer.read().decode()
    Path("hint").write_text(str("max_tool_calls=6" in prompt and "task_get" in prompt))
    mode = Path("mode").read_text()

    def emit(**message):
        print(json.dumps(message), flush=True)

    emit(type="thread.started", thread_id="one")
    emit(type="turn.started")
    if mode in ("limit", "allowed"):
        # Two real MCP sessions. Deliver the client events only after the MCP
        # requests, as a buffered process or launcher can do in production.
        for count in (3, 3 if mode == "limit" else 2):
            with connected(server["command"], server["env"]["TASKCRAFT_DATA_DIR"], mcp_args=args) as client:
                for _ in range(count):
                    client.call_tool("task_get", dict(P, id=task))
        arguments = dict(P, id=task, author="analyst", role="analyst", text=SECRET,
                         client_message_id="note-once")
        with connected(server["command"], server["env"]["TASKCRAFT_DATA_DIR"], mcp_args=args) as client:
            try:
                client.call_tool("task_comment_add", arguments)
            except ProbeError as error:
                if "max_tool_calls" not in str(error):
                    raise
        # Simulate a client which lost the tool events and still claims success.
    else:
        name = "task_get"
        arguments = {"project": SECRET if mode == "scope" else PROJECT, "id": 9876543}
        with connected(server["command"], server["env"]["TASKCRAFT_DATA_DIR"], mcp_args=args) as client:
            try:
                client.call_tool(name, arguments)
            except ProbeError:
                pass
            else:
                raise AssertionError("bad read unexpectedly succeeded")
        emit(type="item.started", item=dict(type="mcp_tool_call", server="taskcraft", tool=name))
        emit(type="item.completed", item=dict(type="mcp_tool_call", server="taskcraft", tool=name,
             arguments=arguments, status="failed", error=dict(message=SECRET)))
    answer = json.dumps(dict(outcome="done", summary="Synthetic report", checks=[], risks=[]))
    emit(type="item.completed", item=dict(type="agent_message", text=answer))
    Path(sys.argv[sys.argv.index("--output-last-message") + 1]).write_text(answer)
    emit(type="turn.completed", usage=dict(input_tokens=31, output_tokens=17))


def probe(exe, root, mode, client=None, server=None):
    os.environ["TASKCRAFT_LOCAL_DIR"] = str(root / "local")
    launcher = root / ("fixture.cmd" if os.name == "nt" else "fixture.sh")
    script = str(Path(__file__).resolve())
    if os.name == "nt":
        launcher.write_text(f'@echo off\n"{sys.executable}" -X utf8 "{script}" --fixture %*\n')
    else:
        launcher.write_text("#!/bin/sh\nexec " + shlex.join([sys.executable, script, "--fixture"]) + ' "$@"\n')
        launcher.chmod(0o700)
    (root / "mode").write_text(mode)
    data = root / "data"
    cfg = offline_config(root, ["offline"])
    models = json.loads(cfg.read_text())
    models["defaults"]["max_tool_calls"] = 6
    if server:
        server.mode = mode
        models["providers"]["local"]["base_url"] = f"http://127.0.0.1:{server.server_port}/v1"
        models["models"]["offline"]["model"] = "gpt-5.4"
    cfg.write_text(json.dumps(models))
    mxc = mode == "mxc"
    profile = dict(client="codex-app-server" if mxc else "codex", codex_bin=str(launcher),
                   role="developer" if mxc else "analyst", agent_id="analyst",
                   workdir=".", model_config=cfg.name, timeout_secs=10)
    if mxc:
        profile.update(sandbox="workspace-write")
    if client:
        del profile["codex_bin"]
        profile.update(client=client, timeout_secs=60)
    policy = root / "manager.json"
    policy.write_text(json.dumps(dict(version=1, project=PROJECT, manager="boss", tasks=[1],
                                      profiles=dict(worker=profile))))
    worker = [exe, "--data-dir", data, "agent", "dispatch", "--config", policy]
    with connected(exe, data) as admin:
        admin.call_tool("project_create", {"name": PROJECT})
        admin.call_tool("task_create", dict(P, subject="Read the ticket", status="pending",
                        work_type="development" if mxc else "analysis"))
        with connected(exe, data, mcp_args=["--dispatch-config", str(policy)]) as manager:
            profile_info = manager.call_tool("agent_dispatch_status", {})["profiles"]["worker"]
            manager.call_tool("agent_dispatch", dict(task_id=1, profile="worker", request_id="once"))
        checked = subprocess.run(worker + ["--check"], capture_output=True, timeout=20)
        result = subprocess.run(worker + ["--once"], capture_output=True, timeout=75)
        assert SECRET.encode() not in result.stderr
        task = admin.call_tool("task_get", dict(P, id=1))
        job = json.loads(result.stdout.splitlines()[-1])
        if mxc:
            assert checked.returncode and b"MXC" in checked.stderr, "--check did not detect unavailable MXC"
            assert not (root / "launched").exists() and job["attempt"] is None, job
            assert job["state"] == "blocked" and "MXC" in job["reason"], job
            assert task["status"] == "pending" and not list((data / PROJECT / "runs").glob("*.jsonl"))
            return
        assert not checked.returncode and (server.requests if server else (root / "launched").exists()), result.stderr[-400:]
        comments = data / PROJECT / "comments" / "1.json"
        written = comments.exists() and SECRET in comments.read_text(encoding="utf-8")
        assert written == (mode == "allowed"), f"unexpected comment side effect: {written}"
        trace, = (data / PROJECT / "runs").glob("*.jsonl")
        raw = trace.read_text(encoding="utf-8")
        assert SECRET not in raw
        events = [json.loads(line) for line in raw.splitlines()]
        calls = [e for e in events if e["event"] == "runner_mcp_call"]
        ended, = (e for e in events if e["event"] == "attempt_finished")
        if mode == "error":
            assert "MCP" in ended["diagnostic"] and "denied" not in ended["diagnostic"], ended
        if mode == "limit":
            assert "max_tool_calls" in ended["diagnostic"], ended
        if mode != "allowed":
            assert job["reason"] == ended["diagnostic"], job
        assert profile_info.get("max_tool_calls") == 6, "manager cannot see tool limit"
        assert job["state"] == ("completed" if mode == "allowed" else "failed"), job
        assert task["status"] == ("completed" if mode == "allowed" else "pending")
        if server and mode == "limit" and len(calls) == 6:
            # A timely client event may stop the process before the call reaches MCP.
            assert server.requests >= 7 and all(e["outcome"] == "ok" for e in calls)
            assert any(e["event"] == "client_tool_limit" and e["tool"] == "task_comment_add"
                       and e["number"] == 7 for e in events)
        elif server and mode == "scope" and not calls and client == "codex-app-server":
            assert "denied" in ended["diagnostic"], ended
        else:
            assert len(calls) == {"limit": 7, "allowed": 6}.get(mode, 1), calls
            assert calls[-1]["tool"] == ("task_comment_add" if mode in ("limit", "allowed") else "task_get")
            assert calls[-1]["outcome"] == dict(allowed="ok", error="tool_error", scope="scope_denied",
                                                 limit="limit_exceeded")[mode], calls[-1]
        assert (server.hint if server else (root / "hint").read_text() == "True"), "agent did not receive its tool budget"


if __name__ == "__main__":
    if sys.argv[1:2] == ["--fixture"]:
        fixture()
        sys.exit()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=DEFAULT_EXE)
    parser.add_argument("--client", choices=["codex", "codex-app-server"],
                        help="Use an installed client with a loopback model instead of the buffered fixture")
    args = parser.parse_args()
    failed = []
    for mode in ["limit", "allowed", "error", "scope"] + (["mxc"] if os.name == "nt" and not args.client else []):
        with tempfile.TemporaryDirectory(prefix="dispatch-limits-") as directory:
            try:
                if args.client:
                    with ToolSequence(("127.0.0.1", 0), Fixture) as server:
                        threading.Thread(target=server.serve_forever, daemon=True).start()
                        try:
                            probe(args.exe.resolve(), Path(directory), mode, args.client, server)
                        finally:
                            server.shutdown()
                else:
                    probe(args.exe.resolve(), Path(directory), mode)
                print(mode, "OK")
            except AssertionError as error:
                failed.append(mode)
                print(mode, "FAILED", str(error)[:350])
    if failed:
        sys.exit("failed checks: " + ", ".join(failed))
