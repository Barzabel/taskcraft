"""Optional local integration. Real Codex manager, real child CLI, loopback model fixture.

Only run with trusted client executables. The fake provider emits a fixed tool
sequence. --workspace-write also requests a marker in a disposable checkout.
"""
import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import tempfile
import threading

from probe_coordination import PROJECT, P, connected, create
from probe_mcp import DEFAULT_EXE

REPORT = json.dumps(dict(outcome="done", summary="Dispatch fixture", checks=["read task"], risks=[]))
ID = re.compile(r"[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}")


def tools(request):
    for tool in request.get("tools", []):
        name = tool.get("function", tool).get("name", "")
        for sub in tool.get("tools", []):
            yield name + "." + sub["name"]
        if name:
            yield name


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(b'{"object":"list","data":[],"models":[]}')

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.requests += 1
        index = self.server.requests
        if index > 16:
            return self.send_error(429)
        action, params = self.server.next_step(body)
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Connection", "close")
        self.end_headers()
        if "chat/completions" in self.path:
            self.chat(index, body["model"], action, json.dumps(params))
        else:
            self.stream_responses(index, action, json.dumps(params))

    def event(self, data):
        prefix = f"event: {data['type']}\n" if "type" in data else ""
        self.wfile.write((prefix + "data: " + json.dumps(data) + "\n\n").encode())
        self.wfile.flush()

    def chat(self, index, model, name, args):
        def chunk(delta, end=None, **extra):
            self.event(dict(id=f"chatcmpl-{index}", object="chat.completion.chunk", created=1791000000,
                            model=model, choices=[dict(index=0, delta=delta, finish_reason=end)], **extra))
        chunk(dict(role="assistant"))
        if name:
            chunk(dict(tool_calls=[dict(index=0, id=f"call_{index}", type="function",
                                        function=dict(name=name, arguments=args))]))
        else:
            chunk(dict(content=REPORT))
        chunk({}, "tool_calls" if name else "stop", usage=dict(prompt_tokens=31, completion_tokens=17, total_tokens=48))
        self.wfile.write(b"data: [DONE]\n\n")

    def stream_responses(self, index, name, args):
        def event(kind, **fields):
            self.event(dict(type="response." + kind, **fields))
        response = dict(id=f"resp_{index}", object="response")
        event("created", response=dict(response, status="in_progress", output=[]))
        if name:
            item = dict(type="function_call", name=name.split(".")[-1], id=f"fc_{index}",
                        call_id=f"call_{index}", arguments=args, status="completed")
            if "." in name:
                item["namespace"] = name.split(".")[0]
        else:
            item = dict(type="message", id=f"msg_{index}", role="assistant", status="completed",
                        content=[dict(type="output_text", text=REPORT, annotations=[])])
        event("output_item.added", output_index=0, item=dict(item, status="in_progress",
              **({"arguments": ""} if name else {"content": []})))
        if not name:
            event("output_text.delta", output_index=0, item_id=item["id"], content_index=0, delta=REPORT)
        event("output_item.done", output_index=0, item=item)
        event("completed", response=dict(response, status="completed", output=[item],
              usage=dict(input_tokens=31, output_tokens=17, total_tokens=48,
                         input_tokens_details=dict(cached_tokens=0), output_tokens_details=dict(reasoning_tokens=0))))


class Model(ThreadingHTTPServer):
    requests = manager_steps = child_steps = 0
    dispatch_id = None
    checked = handed_off = False
    review_plan = False
    worker = None
    marker = None
    workspace = None

    def next_step(self, request):
        names = list(tools(request))
        find = lambda key: next((v for v in names if v.endswith(key)), None)
        if find("agent_dispatch"):
            self.manager_steps += 1
            evidence = [item["output"] for item in request.get("input", [])
                        if item.get("type") == "function_call_output"]
            latest = str(evidence[-1]) if evidence else ""
            if self.manager_steps in (2, 3):
                assert "queued" in latest, latest[:350]
                ids = ID.findall(latest)
                assert ids and (self.dispatch_id is None or self.dispatch_id == ids[0])
                self.dispatch_id = ids[0]
            if self.manager_steps <= 2:
                return find("agent_dispatch"), dict(task_id=2, profile="dev", request_id="dev-2")
            if self.manager_steps == 3:
                # The test supervisor, not an MCP request, starts the fixed --once worker.
                self.worker()
                return find("agent_dispatch_status"), dict(dispatch_id=self.dispatch_id)
            if self.manager_steps == 4:
                self.handed_off = self.dispatch_id in latest and "handed_off" in latest
                if self.review_plan:
                    assert self.handed_off and find("task_plan_review")
                    return find("task_plan_review"), dict(P, parent=1)
            elif self.review_plan:
                assert all(key in latest for key in ("Worker", "testing", "pending", "human_accepted")), latest[:350]
                assert self.marker not in latest and "session" not in latest
        elif find("task_get"):
            self.child_steps += 1
            assert not any("agent_dispatch" in name for name in names)
            if self.child_steps == 1:
                return find("task_get"), dict(P, id=3)
            self.checked |= self.marker in json.dumps(request)
            if self.workspace is not None and self.child_steps == 2:
                # Only a fixed command, in our own new, marked scratch directory.
                command = ("if (Test-Path -LiteralPath './.tc-dispatch-probe') { "
                           "Set-Content -LiteralPath './tc-marker.txt' -Value 'TC_WRITE_OK' -Encoding ascii }"
                           if os.name == "nt" else
                           "test -f ./.tc-dispatch-probe && printf 'TC_WRITE_OK\\n' > ./tc-marker.txt")
                assert find("exec_command"), "Codex did not offer exec_command"
                return find("exec_command"), dict(cmd=command, workdir=str(self.workspace), login=False)
        return None, {}


def prepare_from_plan(exe, root, admin):
    """Follow the board's preview, confirmation and queue actions before dispatch."""
    from board_fixture import local_board
    from probe_workspace import post

    parent = admin.call_tool("task_create", dict(P, subject="Coordination", status="backlog"))
    assert parent["id"] == 1
    with local_board(exe, root) as port:
        path = f"/api/tasks/1/plan?project={PROJECT}"
        plan = dict(text="- [x] Already reviewed\n- Worker")
        preview = post(port, path, plan)
        assert not preview["applied"] and preview["skipped_lines"] == [1]
        result = post(port, path, dict(plan, apply=preview["token"]))
        assert result["applied"] and [row["id"] for row in result["rows"]] == [2]
        for task_id, kind in [(1, "coordination"), (2, "development")]:
            post(port, f"/api/tasks/{task_id}/queue?project={PROJECT}",
                 dict(previous_status="backlog", previous_type="general", previous_owner=None,
                      work_type=kind, owner=None))
            task = admin.call_tool("task_get", dict(P, id=task_id))
            assert task["work_type"] == kind and task["status"] == "pending"


def run(args, root, server):
    exe = args.exe.resolve()
    data = root / ("projects" if args.from_plan else "data")
    work = server.workspace or (root / "worker")
    work.mkdir()
    if server.workspace:
        (work / ".tc-dispatch-probe").touch()
    env = {k: v for k, v in os.environ.items() if k.upper() in {
        "PATH", "SYSTEMROOT", "WINDIR", "PATHEXT", "COMSPEC", "OS", "PROGRAMFILES", "PROGRAMFILES(X86)",
        "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE", "LANG"}}
    for key in ["USERPROFILE", "HOME", "TEMP", "TMP", "APPDATA", "LOCALAPPDATA", "TASKCRAFT_LOCAL_DIR"]:
        path = root / ("HOME" if key == "USERPROFILE" else key)
        path.mkdir(exist_ok=True)
        env[key] = str(path)
    url = f"http://127.0.0.1:{server.server_port}/v1"
    cfg = root / "models.json"
    cfg.write_text(json.dumps(dict(version=1,
        providers=dict(local=dict(kind="openai", base_url=url, timeout_s=90)),
        models=dict(manager=dict(provider="local", model="gpt-5.4", tier="local"),
                    worker=dict(provider="local", model="gpt-5.4" if "codex" in args.client else "test-local",
                                tier="local")),
        roles=dict(manager=dict(chain=["manager"], max_attempts=1)),
        defaults=dict(chain=["worker"], max_attempts=1))))
    dev = dict(role="developer", client=args.client, workdir=str(work), model_config="models.json",
               handoff_to="testing", timeout_secs=60)
    if args.workspace_write:
        dev["sandbox"] = "workspace-write"
        if args.windows_sandbox:
            dev["windows_sandbox"] = args.windows_sandbox
    if "codex" in args.client and args.codex_bin:
        dev["codex_bin"] = str(args.codex_bin.resolve())
    if "qwen" in args.client and args.qwen_bin:
        dev["qwen_bin"] = str(args.qwen_bin.resolve())
    if args.client == "codex-acp" and args.acp_bin:
        dev["acp_bin"] = str(args.acp_bin.resolve())
    policy = root / "manager.json"
    policy.write_text(json.dumps(dict(version=1, project=PROJECT, manager="boss", parent=1, profiles=dict(dev=dev))))
    base = [exe, "--data-dir", data, "agent"]
    manager = base + ["run", PROJECT, "--task", "1", "--role", "manager", "--agent-id", "boss",
                      "--dispatch-config", policy, "--client", "codex-app-server", "--client-timeout-secs", "120",
                      "--model-config", cfg, "--workdir", root]
    if args.codex_bin:
        manager.extend(["--codex-bin", args.codex_bin.resolve()])

    def worker():
        result = subprocess.run(base + ["dispatch", "--config", policy, "--once"], cwd=root, env=env,
                                capture_output=True, timeout=75)
        assert not result.returncode, result.stderr[-400:]
        receipt = json.loads(result.stdout.splitlines()[-1])
        assert receipt["dispatch_id"] == server.dispatch_id and receipt["state"] == "handed_off"
    server.worker = worker
    server.review_plan = args.review_plan
    server.marker = secrets.token_hex(16)
    with connected(exe, data) as admin:
        admin.call_tool("project_create", dict(name=PROJECT))
        if args.from_plan:
            prepare_from_plan(exe, root, admin)
        else:
            admin.call_tool("task_create", dict(P, subject="Coordination", status="pending", work_type="coordination"))
            admin.call_tool("task_create", dict(P, subject="Worker", parent=1, status="pending", work_type="development"))
        create(admin, server.marker)
        result = subprocess.run(manager, cwd=root, env=env, capture_output=True, timeout=135)
        assert not result.returncode, result.stderr[-500:]
        assert server.handed_off and server.checked and server.manager_steps == 4 + int(args.review_plan)
        assert server.child_steps == (3 if server.workspace else 2)
        if server.workspace:
            assert (work / "tc-marker.txt").read_text(encoding="ascii").strip() == "TC_WRITE_OK"
            print("Verified workspace write in disposable checkout")
        assert admin.call_tool("task_get", dict(P, id=1))["status"] == "completed"
        task = admin.call_tool("task_get", dict(P, id=2))
        assert task["work_type"] == "testing" and task["status"] == "pending"
        if args.review_plan:
            review = admin.call_tool("task_plan_review", dict(P, parent=1))
            child, = review["children"]
            assert child["id"] == 2 and child["work_type"] == "testing" and child["status"] == "pending"
            assert not child["human_accepted"] and review["accepted"] == review["verified"] == 0
        assert admin.call_tool("task_get", dict(P, id=3))["status"] == "pending"
        events = []
        for path in (data / PROJECT / "runs").glob("*.jsonl"):
            raw = path.read_text(encoding="utf-8")
            assert server.marker not in raw, "model evidence leaked into the trace"
            events.extend(json.loads(line) for line in raw.splitlines())
        calls = [e for e in events if e["event"] == "runner_mcp_call"]
        assert [e["tool"] for e in calls if e["task_id"] == 2] == ["task_get"], calls
        expected = ["agent_dispatch", "agent_dispatch", "agent_dispatch_status"]
        if args.review_plan:
            expected.append("task_plan_review")
            print("Manager read the pending QA handoff through task_plan_review")
        assert [e["tool"] for e in calls if e["task_id"] == 1] == expected, calls
        assert all(e["outcome"] == "ok" for e in calls)
        print(f"Codex manager -> {args.client} -> testing, one child after two requests, "
              f"{server.requests} local HTTP requests")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=DEFAULT_EXE)
    parser.add_argument("--from-plan", action="store_true",
                        help="Create the child from a plan and queue both cards through the disposable board API")
    parser.add_argument("--review-plan", action="store_true",
                        help="Read the parent after handoff through the manager's scoped MCP")
    parser.add_argument("--workspace-write", action="store_true",
                        help="Have a Codex worker write one marker in a disposable checkout")
    parser.add_argument("--windows-sandbox", choices=["mxc", "unelevated"])
    parser.add_argument("--client", choices=["codex", "codex-app-server", "codex-acp", "qwen", "qwen-acp"],
                        default="codex")
    for option in ["--codex-bin", "--qwen-bin", "--acp-bin"]:
        parser.add_argument(option, type=Path)
    args = parser.parse_args()
    if args.workspace_write and args.client not in ("codex", "codex-app-server"):
        parser.error("--workspace-write needs codex or codex-app-server")
    if args.windows_sandbox and (not args.workspace_write or os.name != "nt"):
        parser.error("--windows-sandbox requires Windows and --workspace-write")
    with tempfile.TemporaryDirectory(prefix="taskcraft-real-") as directory, Model(("127.0.0.1", 0), Fixture) as server:
        if args.workspace_write:
            # On Windows the restricted token cannot write inside Python's
            # owner-only TemporaryDirectory. Use an ordinary disposable checkout.
            target = Path(__file__).resolve().parents[1] / "target"
            target.mkdir(exist_ok=True)
            server.workspace = target / ("dispatch-checkout-" + secrets.token_hex(16))
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            run(args, Path(directory), server)
        finally:
            server.shutdown()
            if server.workspace and server.workspace.is_dir():
                for name in (".tc-dispatch-probe", "tc-marker.txt"):
                    (server.workspace / name).unlink(missing_ok=True)
                server.workspace.rmdir()
