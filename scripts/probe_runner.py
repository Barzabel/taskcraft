"""Offline runner contract. A disposable project, actual stdio processes and a fake Qwen."""
import argparse
import json
import os
import shlex
import subprocess
import sys
import tempfile
import time
from datetime import datetime
from pathlib import Path

from probe_coordination import P, PROJECT, connected, create, register, work, worker
from probe_mcp import DEFAULT_EXE, EXPECTED_TOOLS, ProbeError


def denied(client, tool, args):
    try:
        result = client.call_tool_raw(tool, args)
    except ProbeError as exc:
        assert "returned JSON-RPC error" in str(exc), exc
    else:
        assert result.get("isError"), (tool, result)


def profile(task, agent, role, attempt):
    return ["--runner-project", PROJECT, "--runner-task", str(task), "--runner-agent", agent,
            "--runner-role", role, "--runner-attempt", str(attempt)]


def probe_scope(exe, data, admin):
    admin.call_tool("project_create", {"name": "other"})
    admin.call_tool("task_create", {"project": "other", "subject": "private"})
    register(admin, "dev", ["developer"])
    register(admin, "qa", ["tester"])
    create(admin, "Implement")
    create(admin, "Another card")
    card = dict(P, id=1)
    attempt = admin.call_tool("agent_work", work("dev", "take", id=1))["attempt"]
    scope = profile(1, "dev", "developer", attempt)
    reads = {
        "project_get": P, "task_list": P, "task_get": dict(P, id=2),
        "task_search": dict(P, query="Implement"), "team_status": P, "journal_read": P,
        "task_context": card, "task_comments_read": card, "task_conflicts": card,
        "task_review_packet": card, "task_plan_review": dict(P, parent=1), "runner_inbox": P,
    }
    post = dict(card, author="dev", role="developer", recipient="qa", text="Ready",
                client_message_id="dev-1", exchange="request")
    full = admin.request("tools/list", {})["tools"]
    assert {t["name"] for t in full} == EXPECTED_TOOLS
    denied(admin, "runner_inbox", P)
    with connected(exe, data, mcp_args=scope) as dev:
        limited = dev.request("tools/list", {})["tools"]
        assert {t["name"] for t in limited} == set(reads) | {"task_comment_add"}
        assert "session_id" not in json.dumps(limited)
        for name, args in reads.items():
            result = dev.call_tool(name, args)
            assert "s-dev" not in json.dumps(result)
            denied(dev, name, dict(args, project="other"))
        denied(dev, "task_create", dict(P, subject="Must not exist"))
        denied(dev, "agent_list", P)
        denied(dev, "agent_work", work("dev", "finish", id=1, attempt=attempt, result="invalid"))
        for extra in [dict(agent="qa"), dict(session="s-dev"), dict(ack=[]), dict(limit=0)]:
            denied(dev, "runner_inbox", dict(P, **extra))
        for change in [dict(id=2), dict(author="qa"), dict(role="manager"), dict(project="other")]:
            denied(dev, "task_comment_add", dict(post, **change))
        denied(dev, "task_comment_add", dict(post, session="s-dev"))
        first = dev.call_tool("task_comment_add", post)
        assert first["id"] == 1

    # A retried message after a lost stdio connection must arrive exactly once.
    with connected(exe, data, mcp_args=scope) as restarted:
        assert restarted.call_tool("task_comment_add", post) == first
        assert admin.call_tool("agent_inbox", worker("qa"))["unread"] == 1
        admin.call_tool("agent_work", work("dev", "handoff", id=1, attempt=attempt,
                                           to="testing", summary="Check independently"))
        review = admin.call_tool("agent_work", work("qa", "take", id=1))
        packet = admin.call_tool("task_review_packet", card)
        assert "Check independently" in packet["text"] and packet["trusted"] is False
        denied(restarted, "task_comment_add", post)
        denied(restarted, "runner_inbox", P)
        denied(restarted, "task_comment_add", dict(post, client_message_id="dev-2"))
        with connected(exe, data, mcp_args=profile(1, "qa", "tester", review["attempt"])) as qa:
            assert qa.call_tool("task_review_packet", card) == packet
            before = qa.call_tool("runner_inbox", P)
            assert before["unread"] == 1 and before["requests"]["incoming"] == 1
            assert qa.call_tool("runner_inbox", P) == before
            admin.call_tool("agent_inbox", dict(worker("qa"), ack=[{"task_id": 1, "comment_id": first["id"]}]))
            read = qa.call_tool("runner_inbox", P)
            assert read["unread"] == 0 and read["requests"] == before["requests"]
            reply = dict(card, author="qa", role="tester", text="Checked", reply_to=1, recipient="dev",
                         exchange="answer", client_message_id="qa-1")
            qa.call_tool("task_comment_add", reply)
            assert "requests" not in qa.call_tool("runner_inbox", P)
            admin.call_tool("agent_work", work("qa", "finish", id=1, attempt=review["attempt"], result="OK"))
            denied(qa, "task_comment_add", reply)
    assert len(admin.call_tool("task_list", P)) == 2
    assert not admin.call_tool("task_comments_read", dict(P, id=2))["comments"]
    assert not admin.call_tool("task_comments_read", dict(project="other", id=1))["comments"]
    inbox = admin.call_tool("agent_inbox", worker("dev"))
    assert inbox["unread"] == 1 and inbox["items"][0]["reply_to"] == first["id"]
    assert inbox["items"][0]["exchange"] == "answer" and "requests" not in inbox
    def payload_size(tools):
        return len(json.dumps(tools, ensure_ascii=False, separators=(",", ":")).encode("utf8"))

    print(f"MCP {len(full)} -> {len(limited)} tools, compact tools/list array "
          f"{payload_size(full)} -> {payload_size(limited)} bytes. Retry and stale handoff checks passed.")


def fake_qwen(root):
    stub = root / "fake.py"
    stub.write_text(
        "from pathlib import Path\nimport os, sys, time\n"
        "sys.stdin.buffer.read()\n"
        "cfg = Path(sys.argv[sys.argv.index('--mcp-config') + 1])\n"
        "Path('capture').write_bytes(cfg.read_bytes())\n"
        "if Path('mutation').exists():\n"
        "    import json, subprocess\n"
        "    cmd, local = json.loads(Path('mutation').read_text())\n"
        "    if 'commit' in cmd: Path('source').write_text('Implemented in A')\n"
        "    subprocess.run(cmd, env=dict(os.environ, TASKCRAFT_LOCAL_DIR=local),\n"
        "                   check=True, stdout=subprocess.DEVNULL, timeout=15)\n"
        "    Path('mutated').touch()\n"
        "if Path('reopen').exists():\n"
        "    import json, subprocess\n"
        "    with Path('launches').open('a') as log: print(os.environ['TASKCRAFT_ATTEMPT'], file=log)\n"
        "    if os.environ['TASKCRAFT_ATTEMPT'] == '1':\n"
        "        subprocess.run(json.loads(Path('reopen').read_text()), check=True, stdout=subprocess.DEVNULL)\n"
        "        if Path('priced-error').exists():\n"
        "            print(Path('priced-error').read_text())\n"
        "            sys.exit(0)\n"
        "if Path('no-receipt').exists(): sys.exit('client stopped before receipt')\n"
        "if Path('deny-comment').exists():\n"
        "    Path(Path('deny-comment').read_text(encoding='utf8')).mkdir(parents=True, exist_ok=True)\n"
        "if Path('busy').exists() and os.environ['TASKCRAFT_ATTEMPT'] == '1':\n"
        "    sys.exit('HTTP 429 rate limit')\n"
        "if Path('slow').exists():\n"
        "    if os.environ['TASKCRAFT_ATTEMPT'] == '1':\n"
        "        Path('started').touch()\n"
        "        time.sleep(25)\n"
        "        sys.exit('HTTP 429 rate limit')\n"
        "    Path('fallback').touch()\n"
        "    for _ in range(900):\n"
        "        if Path('finish').exists(): break\n"
        "        time.sleep(.1)\n"
        "    else: sys.exit('fixture timed out')\n"
        "print(Path('reply').read_text(encoding='utf8'))\n",
        encoding="utf8",
    )
    if os.name == "nt":
        launcher = root / "fake.cmd"
        launcher.write_text('@echo off\npython fake.py %*\n', encoding="ascii")
    else:
        launcher = root / "fake.sh"
        launcher.write_text('#!/bin/sh\nexec ' + shlex.quote(sys.executable) + ' fake.py "$@"\n')
        launcher.chmod(0o700)
    return launcher


def offline_config(root, chain):
    cfg = root / "models.json"
    cfg.write_text(json.dumps({
        "version": 1, "providers": {"local": {"kind": "openai", "base_url": "http://localhost/v1"}},
        "models": {m: {"provider": "local", "model": m, "tier": "local"} for m in chain},
        "roles": {}, "defaults": {"chain": chain, "max_attempts": len(chain), "fallback_on": ["capacity"]},
    }))
    return cfg


def probe_exit(exe, root, data, admin):
    launcher = fake_qwen(root)
    cfg = offline_config(root, ["offline"])
    runs = data / PROJECT / "runs"
    invalid = '{"outcome":"done","summary":"truncated","risks":['
    done = json.dumps({"outcome": "done", "summary": "Complete", "checks": [], "risks": []})
    cases = [(False, invalid, True, "protocol_errors"), (True, invalid, False, "protocol_errors"),
             (False, "legacy prose", True, "completed"), (True, "legacy prose", False, "protocol_errors"),
             (True, done, True, "completed")]
    for index, (strict, response, ok, counter) in enumerate(cases):
        task = create(admin, f"Run {index}")["id"]
        before = set(runs.glob("*.jsonl"))
        (root / "reply").write_text(json.dumps({"type": "result", "result": response}))
        args = [exe, "--data-dir", data, "--model-config", cfg, "agent", "run", PROJECT, "--role",
                "developer", "--agent-id", "runner", "--once", "--task", str(task),
                "--workdir", root, "--qwen-bin", launcher]
        proc = subprocess.run(args + (["--strict-report"] if strict else []), capture_output=True, timeout=30)
        assert (proc.returncode == 0) == ok, (index, proc.stderr)
        child = json.loads((root / "capture").read_text(encoding="utf8"))["mcpServers"]["taskcraft"]
        assert child["args"] == ["mcp", *profile(task, "runner", "developer", 1)]
        assert Path(child["env"]["TASKCRAFT_DATA_DIR"]).samefile(data)
        trace, = set(runs.glob("*.jsonl")) - before
        events = [json.loads(row) for row in trace.read_text(encoding="utf8").splitlines()]
        last = events[-1]
        assert last["event"] == "run_finished" and last["ok"] == ok and last["loop_ok"], last
        assert last["strict_report"] == strict and last[counter] == 1
        released = counter == "protocol_errors"
        assert last["released"] == int(released)
        row = admin.call_tool("task_get", dict(P, id=task))
        assert row["status"] == ("pending" if released else "completed") and not row.get("claimed_by")
        assert not any(a["agent_id"] == "runner" for a in admin.call_tool("agent_list", P))
        if released:
            assert "truncated" not in trace.read_text(encoding="utf8")
            assert any(e.get("reason") == "protocol_error" for e in events)
    # A regular file in place of the local marker directory prevents session persistence.
    # No new registration can survive this failure and the model must not be invoked.
    before = set(runs.glob("*.jsonl"))
    (root / "capture").unlink()
    failed = subprocess.run([exe, "--data-dir", data, "--model-config", cfg, "agent", "run", PROJECT,
                             "--role", "developer", "--agent-id", "runner", "--once", "--task", "2",
                             "--workdir", root, "--qwen-bin", launcher, "--strict-report"],
                            env=dict(os.environ, TASKCRAFT_LOCAL_DIR=str(root / "reply")),
                            capture_output=True, timeout=30)
    assert failed.returncode != 0 and not (root / "capture").exists()
    trace, = set(runs.glob("*.jsonl")) - before
    last = json.loads(trace.read_text(encoding="utf8").splitlines()[-1])
    assert last["event"] == "run_finished" and not last["loop_ok"] and not last["ok"]
    assert not any(a["agent_id"] == "runner" for a in admin.call_tool("agent_list", P))
    print(f"PROBE OK: {len(cases)} offline reports + failed registration, exit codes, traces and cleanup")


def probe_boundary(exe, root, case):
    """Isolate each budget and corrupt only the disposable task's comment path."""
    root.mkdir()
    data = root / "data"
    runs = data / PROJECT / "runs"
    launcher = fake_qwen(root)
    cfg = offline_config(root, ["offline"])
    cmd = [exe, "--data-dir", data, "--model-config", cfg, "agent"]
    capture = root / "capture"

    def run(binary, outcome, calls, number=1):
        capture.unlink(missing_ok=True)
        before = set(runs.glob("*.jsonl"))
        proc = subprocess.run([*cmd, "run", PROJECT, "--role", "developer", "--agent-id", "runner",
                               "--once", "--task", "1", "--workdir", root, "--qwen-bin", binary,
                               "--strict-report", "--reserve-microusd", "100"],
                              capture_output=True, timeout=30)
        trace, = set(runs.glob("*.jsonl")) - before
        events = [json.loads(row) for row in trace.read_text(encoding="utf8").splitlines()]
        card = admin.call_tool("task_get", dict(P, id=1))
        attempts = admin.call_tool("team_status", dict(P, id=1))["attempts"]
        budget = admin.call_tool("team_status", dict(P, budget=True))
        agents = admin.call_tool("agent_list", P)
        last = events[-1]
        done = outcome == "done"
        denied_budget = outcome is None
        assert proc.returncode == (0 if done else 1), (case, proc.returncode, proc.stderr)
        assert capture.exists() == bool(calls), (case, number)
        assert card["status"] == ("completed" if done else "pending") and not card.get("claimed_by")
        assert not agents, case
        assert len(attempts) == number and attempts[0]["attempt"] == number
        assert attempts[0]["state"] == ("completed" if done else "released")
        assert attempts[0]["calls"] == calls and attempts[0]["ended_at"], (case, attempts)
        assert last["event"] == "run_finished" and last["strict_report"]
        assert last["ok"] == done and last["loop_ok"] == (not denied_budget), last
        assert last["completed"] == int(done) and last["released"] == int(not done)
        assert last["blocked"] == int(outcome == "blocked")
        final = [e for e in events if e["event"] in ("task_completed", "task_released")]
        assert len(final) == 1 and final[0]["task_id"] == 1
        assert final[0]["event"] == ("task_completed" if done else "task_released")
        outcomes = [e["outcome"] for e in events if e["event"] == "attempt_finished"]
        assert outcomes == ([] if denied_budget else [outcome]), (case, outcomes)
        warnings = [e for e in events if e["event"] == "comment_failed"]
        assert len(warnings) == int(comment)
        if comment:
            assert warnings[0]["task_id"] == 1
            assert warnings[0]["action"] == ("task_completed" if done else "blocked")
            assert set(warnings[0]) <= {"event", "ts", "run_id", "task_id", "action"}
            assert b"could not append runner comment" in proc.stderr
        assert budget["pending_calls"] == 0
        if outcome in ("done", "blocked"):
            assert budget["priced_calls"] == 1 and budget["known_microusd"] == 7
            assert budget["remaining_microusd"] == 93 and not budget["blocked"]
            assert not budget["unresolved"] and budget["reserved_microusd"] == 0
        return attempts, budget

    with connected(exe, data) as admin:
        admin.call_tool("project_create", {"name": PROJECT})
        create(admin, "Check runner boundary")
        subprocess.run([*cmd, "budget", PROJECT, "--limit-microusd", "100"],
                       check=True, capture_output=True, timeout=15)
        comment = case in ("done", "blocked")
        if comment:
            (root / "deny-comment").write_text(str(data / PROJECT / "comments" / "1.json"), encoding="utf8")
        if case == "unpriced":
            (root / "no-receipt").touch()
        report = {"outcome": case if comment else "done", "summary": "Offline report", "checks": [], "risks": []}
        (root / "reply").write_text(json.dumps({"type": "result", "structured_result": report,
                                               "total_cost_usd": 0.000007}))
        if comment:
            run(launcher, case, 1)
        elif case == "missing":
            attempts, budget = run(root / "missing.exe", "error", 0)
            assert not budget["blocked"] and not budget["unresolved"]
            assert budget["reserved_microusd"] == budget["unknown_calls"] == budget["priced_calls"] == 0
            assert budget["remaining_microusd"] == 100
            retry, _ = run(launcher, "done", 1, number=2)
            assert retry[1:] == attempts
        else:
            attempts, budget = run(launcher, "error", 1)
            assert budget["blocked"] and budget["unknown_calls"] == 1
            assert budget["reserved_microusd"] == 100 and budget["remaining_microusd"] is None
            (root / "no-receipt").unlink(missing_ok=True)
            retry, unchanged = run(launcher, None, 0, number=2)
            assert retry[1:] == attempts and unchanged == budget
        print(f"BOUNDARY OK: {case}")


def probe_handoff_notification(exe, root):
    """A broken notification channel cannot strand the claim between two models."""
    root.mkdir()
    data = root / "data"
    (root / "busy").touch()
    (root / "deny-comment").write_text(str(data / PROJECT / "comments" / "1.json"), encoding="utf8")
    (root / "reply").write_text(json.dumps({
        "type": "result", "structured_result": {"outcome": "done", "summary": "Ready for QA"},
    }))
    with connected(exe, data) as admin:
        admin.call_tool("project_create", {"name": PROJECT})
        create(admin, "Fallback and handoff")
        args = [exe, "--data-dir", data, "--model-config", offline_config(root, ["busy", "offline"]),
                "agent", "run", PROJECT, "--role", "developer", "--agent-id", "runner",
                "--task", "1", "--workdir", root, "--qwen-bin", fake_qwen(root),
                "--strict-report", "--handoff-to", "testing"]
        proc = subprocess.run(args, capture_output=True, timeout=30)
        assert proc.returncode == 0, proc.stderr
        task = admin.call_tool("task_get", dict(P, id=1))
        assert task["work_type"] == "testing" and not task.get("claimed_by"), task
        assert not admin.call_tool("agent_list", P)
        trace, = (data / PROJECT / "runs").glob("*.jsonl")
        events = [json.loads(row) for row in trace.read_text(encoding="utf8").splitlines()]
        assert [e["outcome"] for e in events if e["event"] == "attempt_finished"] == ["error", "done"]
        assert [e["action"] for e in events if e["event"] == "comment_failed"] == ["fallback", "task_handed_off"]
        assert events[-1]["handed_off"] == 1 and events[-1]["released"] == 0 and events[-1]["ok"]
        print("BOUNDARY OK: fallback and handoff despite two failed notifications")


def probe_reopened(exe, root, mode):
    """A concurrent writer reopens A after the first paid call for B starts."""
    root.mkdir()
    data = root / "data"
    cmd = [str(exe), "--data-dir", str(data)]
    update = [*cmd, "task", "update", PROJECT, "1", "--status"]
    (root / "reopen").write_text(json.dumps([*update, "pending"]))
    report = dict(outcome="done", summary="Unique offline result", checks=["Checked totals"], risks=["Rounding risk"])
    reply = dict(type="result", total_cost_usd=0.000007)
    (root / "reply").write_text(json.dumps(dict(reply, structured_result=report)))
    if mode == "fallback":
        (root / "priced-error").write_text(json.dumps(dict(reply, is_error=True, result="HTTP 429 rate limit")))

    def cli(*args):
        return subprocess.check_output(args, timeout=15)

    with connected(exe, data) as admin:
        admin.call_tool("project_create", {"name": PROJECT})
        create(admin, "A")
        cli(*update, "completed")
        admin.call_tool("task_create", dict(P, subject="B", status="pending", work_type="development", blocked_by=[1]))
        cli(*cmd, "agent", "budget", PROJECT, "--limit-microusd", "200")
        args = [*cmd, "--model-config", offline_config(root, ["first", "second"]),
                "agent", "run", PROJECT, "--role", "developer", "--agent-id", "runner", "--once",
                "--task", "2", "--workdir", root, "--qwen-bin", fake_qwen(root),
                "--strict-report", "--reserve-microusd", "100"]
        if mode == "handoff":
            args.extend(["--handoff-to", "testing"])
        proc = subprocess.run(args, capture_output=True, timeout=30)
        trace, = (data / PROJECT / "runs").glob("*.jsonl")
        raw = trace.read_text(encoding="utf8")
        events = [json.loads(row) for row in raw.splitlines()]
        card = dict(P, id=2)
        task = admin.call_tool("task_get", card)
        budget = admin.call_tool("team_status", dict(P, budget=True))
        history = admin.call_tool("team_status", card)["attempts"]
        resume = [*cmd, "agent", "resume", PROJECT, "--agent", "runner", "--id", "2"]
        assert proc.returncode == 1 and b"task dependencies have reopened" in proc.stderr, proc.stderr
        assert admin.call_tool("task_get", dict(P, id=1))["status"] == "pending"
        assert (root / "launches").read_text().splitlines() == ["1"], mode
        assert len(history) == 1 and history[0]["calls"] == 1
        assert budget["priced_calls"] == 1 and budget["known_microusd"] == 7
        assert budget["remaining_microusd"] == 193 and not budget["unresolved"]
        assert budget["reserved_microusd"] == budget["pending_calls"] == budget["unknown_calls"] == 0
        assert events[-1]["event"] == "run_finished" and not events[-1]["ok"]
        assert not events[-1]["completed"] and not events[-1]["handed_off"]
        checkpoints = [e for e in events if e["event"] == "report_checkpointed"]
        if mode == "fallback":
            assert task["status"] == "pending" and not task.get("claimed_by")
            assert history[0]["state"] == "released" and events[-1]["released"] == 1
            assert not admin.call_tool("agent_list", P) and not checkpoints
            assert [e["outcome"] for e in events if e["event"] == "attempt_finished"] == ["error"]
        else:
            assert task["status"] == "in_progress" and task["claimed_by"] == "runner"
            assert task["work_type"] == "development" and history[0]["state"] == "working"
            assert len(checkpoints) == 1 and checkpoints[0]["task_id"] == 2, mode
            note, = history[0]["notes"]
            assert note.startswith("Unaccepted model report")
            for value in (report["summary"], *report["checks"], *report["risks"]):
                assert value in note and value not in raw
            preview = json.loads(cli(*resume))["work"][0]
            assert not preview["can_resume"] and report["summary"] in preview["last_note"]
            cli(*update, "completed")
            assert json.loads(cli(*resume))["work"][0]["can_resume"]
            work = [*cmd, "agent", "work", PROJECT, "--agent", "runner", "--local"]
            action = ["handoff", "--to", "testing", "--summary"] if mode == "handoff" else ["finish", "--result"]
            cli(*work, *action, "Reviewed: " + note, "--id", "2", "--attempt", "1")
            final = admin.call_tool("task_get", card)
            assert not final.get("claimed_by")
            assert final["status"] == ("completed" if mode == "done" else "pending")
            if mode == "handoff":
                assert final["work_type"] == "testing"
            assert admin.call_tool("team_status", dict(P, budget=True)) == budget
            assert (root / "launches").read_text().splitlines() == ["1"]
        print(f"REOPEN OK: {mode}, one invocation, 7 micro-USD")


def probe_binding(exe, root, mode):
    """The checkout binding must stay fixed even when the developer advances HEAD."""
    root.mkdir()
    a, b, data = (root / name for name in ("A", "B", "data"))
    local = Path(tempfile.mkdtemp(prefix="private-binding-", dir=root))
    corrupt = mode in ("corrupt", "corrupt-fallback")
    fallback = mode in ("fallback", "corrupt-fallback")
    env = dict(os.environ, TASKCRAFT_LOCAL_DIR=str(local))
    for key in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR"):
        env.pop(key, None)
    git = ["git", "-c", "user.name=Tester", "-c", "user.email=test@example.invalid",
           "-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"]

    def run(*args):
        return subprocess.check_output(args, env=env, timeout=15).strip().decode()

    for repo in (a, b):
        repo.mkdir()
        run(*git, "-C", repo, "init", "-q")
        (repo / "source").write_text(repo.name)
    launcher = fake_qwen(a)
    (a / ".gitignore").write_text("/capture\n/mutation\n/mutated\n")
    reply = {"type": "result", "total_cost_usd": 0.000007}
    if fallback:
        reply.update(is_error=True, result="HTTP 429 rate limit")
    else:
        reply["structured_result"] = {"outcome": "done", "summary": "Report from A"}
    (a / "reply").write_text(json.dumps(reply))
    for repo in (a, b):
        run(*git, "-C", repo, "add", ".")
        run(*git, "-C", repo, "commit", "-qm", repo.name)
    original = run(*git, "-C", a, "rev-parse", "HEAD")
    other = run(*git, "-C", b, "rev-parse", "HEAD")
    assert original != other
    cmd = [str(exe), "--data-dir", str(data)]
    bind = [*cmd, "project", "bind", PROJECT, "--repo"]
    mutation = [*bind, str(b if mode in ("repo", "fallback") else a)]
    if mode == "commit":
        mutation = [*git, "-C", str(a), "commit", "-qam", "Implement"]
    elif mode == "unbind":
        mutation = [*cmd, "project", "unbind", PROJECT]
    with connected(exe, data) as admin:
        admin.call_tool("project_create", {"name": PROJECT})
        create(admin, "Verify the submitted checkout")
        run(*bind, a, *(["--artifact", "output.bin"] if mode == "artifacts" else []))
        if corrupt or mode == "offline":
            # Only the disposable checkout or its own generated binding may be broken.
            if (root.resolve().parent.parent != Path(tempfile.gettempdir()).resolve()
                    or not root.parent.name.startswith("taskcraft-runner-")
                    or a.resolve().parent != root.resolve() or (a / ".git").resolve().parent != a.resolve()):
                raise RuntimeError("expected a temporary runner fixture")
            if corrupt:
                binding, = local.rglob("workspace.json")
                if local.resolve().parent != root.resolve() or binding.resolve().parent.parent != local.resolve():
                    raise RuntimeError("unexpected binding location")
                mutation = [sys.executable, "-c", "from pathlib import Path; import sys; "
                            "Path(sys.argv[1]).write_text('{')", str(binding)]
            else:
                mutation = [*git, "-C", str(a), "symbolic-ref", "HEAD", "refs/heads/offline"]
        (a / "mutation").write_text(json.dumps([mutation, str(local)]))
        chain = ["busy", "backup"] if fallback else ["offline"]
        verify = [] if mode == "offline" else ["--verify-output", "OK"]
        proc = subprocess.run([*cmd, "--model-config", offline_config(root, chain),
                               "agent", "run", PROJECT, "--role", "developer", "--agent-id", "runner",
                               "--once", "--strict-report", "--task", "1", "--workdir", a,
                               "--qwen-bin", launcher, *verify],
                              env=env, capture_output=True, timeout=30)
        assert (a / "mutated").exists(), proc.stderr
        if mode == "offline":
            assert run(*git, "-C", a, "symbolic-ref", "HEAD") == "refs/heads/offline"
        else:
            assert all(not run(*git, "-C", repo, "status", "--porcelain") for repo in (a, b))
        card = dict(P, id=1)
        task = admin.call_tool("task_get", card)
        attempt, = admin.call_tool("team_status", card)["attempts"]
        assert attempt["start"]["revision"] == original and attempt["calls"] == 1
        assert attempt["start"]["missing"] == (["output.bin"] if mode == "artifacts" else [])
        marker = local.name.encode()
        leaks = [p.name for p in (data / PROJECT).rglob("*") if p.is_file() and marker in p.read_bytes()]
        assert not leaks and marker not in proc.stdout + proc.stderr, (mode, leaks)
        if mode != "commit":
            assert proc.returncode == 1, mode
            if corrupt:
                assert b"cannot read local checkout binding" in proc.stderr
            elif mode != "offline":
                assert b"checkout binding changed" in proc.stderr, mode
        if mode == "commit":
            assert proc.returncode == 0 and task["work_type"] == "testing", proc.stderr
            head = run(*git, "-C", a, "rev-parse", "HEAD")
            assert head not in (original, other)
            assert task["workflow"]["candidate"]["revision"] == attempt["evidence"]["revision"] == head
        elif fallback:
            assert task["status"] == "pending" and not task.get("claimed_by") and not task.get("workflow")
            assert not admin.call_tool("agent_list", P) and attempt["state"] == "released"
            assert admin.call_tool("team_status", dict(P, budget=True))["known_microusd"] == 7
        else:
            assert task["status"] == "in_progress" and task["claimed_by"] == "runner"
            assert task["work_type"] == "development" and not task.get("workflow")
            assert attempt["state"] == "working" and attempt["attempt"] == 1 and not attempt["evidence"]
            assert len(attempt["notes"]) == 1, mode
            note, = attempt["notes"]
            assert note.startswith("Unaccepted model report") and "Report from A" in note
            trace, = (data / PROJECT / "runs").glob("*.jsonl")
            raw = trace.read_text(encoding="utf8")
            events = [json.loads(row) for row in raw.splitlines()]
            assert [e["task_id"] for e in events if e["event"] == "report_checkpointed"] == [1]
            assert "Report from A" not in raw and not events[-1]["handed_off"]
        print(f"BINDING OK: {mode}")


def probe_resume(exe, root, data, admin):
    """A new runner resumes a short assignment with longer CLI defaults."""
    task = create(admin, "Resume through fallback")["id"]
    cmd = [exe, "--data-dir", data, "agent"]
    subprocess.run([*cmd, "register", PROJECT, "--agent-id", "first", "--role", "developer",
                    "--lease-ttl", "600"], capture_output=True, check=True, timeout=15)
    take = subprocess.run([*cmd, "work", PROJECT, "--agent", "first", "--local", "take",
                           "--id", str(task), "--lease-ttl", "60"], capture_output=True, check=True, timeout=15)
    assert json.loads(take.stdout)["attempt"] == 1
    launcher = fake_qwen(root)
    cfg = offline_config(root, ["busy", "offline"])
    (root / "slow").touch()
    (root / "reply").write_text(json.dumps({
        "type": "result", "structured_result": {"outcome": "done", "summary": "Resumed"},
    }))
    runs = data / PROJECT / "runs"
    before = set(runs.glob("*.jsonl"))
    args = [*cmd, "run", PROJECT, "--role", "developer", "--agent-id", "first", "--once",
            "--task", str(task), "--resume-attempt", "1", "--lease-ttl", "600", "--registration-ttl",
            "600", "--workdir", root, "--qwen-bin", launcher, "--model-config", cfg, "--strict-report"]
    with connected(exe, data) as rival, subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
        try:
            start = time.monotonic()
            while not (root / "started").exists() and proc.poll() is None and time.monotonic() - start < 12:
                time.sleep(.05)
            assert (root / "started").exists(), "first offline model did not start"
            card = dict(P, id=task)
            initial = admin.call_tool("task_get", card)["lease_until"]
            deadline = datetime.fromisoformat(initial.replace("Z", "+00:00")).timestamp()
            register(rival, "rival", ["developer"])
            competing = work("rival", "take", id=task)
            denied(rival, "agent_work", competing)
            remaining = deadline - time.time()
            assert 0 < remaining <= 61, remaining
            time.sleep(remaining + 2)
            assert (root / "fallback").exists() and proc.poll() is None
            current = admin.call_tool("task_get", card)
            print(f"At {time.monotonic() - start:.1f}s, initial deadline {initial}, "
                  f"current deadline {current['lease_until']}", flush=True)
            denied(rival, "agent_work", competing)
            assert current["claimed_by"] == "first" and current["lease_until"] > initial
        finally:
            (root / "finish").touch()
            _, stderr = proc.communicate(timeout=35)
    assert proc.returncode == 0, stderr
    assert admin.call_tool("task_get", card)["status"] == "completed"
    trace, = set(runs.glob("*.jsonl")) - before
    events = [json.loads(row) for row in trace.read_text(encoding="utf8").splitlines()]
    renewals = [e for e in events if e["event"] == "heartbeat"]
    assert len(renewals) >= 2 and all(e["agent_ok"] and e["task_ok"] for e in renewals)
    assert [e["attempt"] for e in events if e["event"] == "task_resumed"] == [2]
    assert [e["outcome"] for e in events if e["event"] == "attempt_finished"] == ["error", "done"]
    assert events[-1]["ok"] and events[-1]["completed"] == 1
    print(f"RESUME OK: {len(renewals)} renewals across fallback, rival refused, attempt 2 completed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, default=Path(DEFAULT_EXE))
    parser.add_argument("--real-expiry", action="store_true", help="also cross a real 60-second lease deadline")
    args = parser.parse_args()
    exe = args.exe.resolve()
    with tempfile.TemporaryDirectory(prefix="taskcraft-runner-") as directory:
        root = Path(directory)
        data = root / "Проекты R&D (20%)"
        os.environ["TASKCRAFT_LOCAL_DIR"] = str(root / "local")
        with connected(exe, data) as admin:
            admin.call_tool("project_create", {"name": PROJECT})
            probe_scope(exe, data, admin)
            probe_exit(exe, root, data, admin)
            for case in ("missing", "unpriced", "done", "blocked"):
                probe_boundary(exe, root / case, case)
            probe_handoff_notification(exe, root / "handoff")
            for mode in ("done", "handoff", "fallback"):
                probe_reopened(exe, root / ("reopen-" + mode), mode)
            for mode in ("commit", "repo", "artifacts", "unbind", "fallback",
                         "corrupt", "corrupt-fallback", "offline"):
                probe_binding(exe, root / ("bind-" + mode), mode)
            if args.real_expiry:
                probe_resume(exe, root, data, admin)
