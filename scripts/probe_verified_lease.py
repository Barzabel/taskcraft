"""Verified lease renewal through CLI and MCP, with isolated tasks and local registrations."""
import argparse
from datetime import datetime, timedelta
import json
import os
from pathlib import Path
import subprocess
import tempfile
from unittest.mock import patch

from probe_coordination import connected
from probe_mcp import DEFAULT_EXE


def probe(exe, root):
    project = "lease"
    card = dict(project=project, id=1)
    tasks = root / project / "tasks.json"
    registry = root / project / "agents.json"

    def cli(*args, error=None):
        result = subprocess.run([exe, "--data-dir", root, *args], capture_output=True,
                                timeout=30, text=True, encoding="utf-8")
        if error:
            assert result.returncode and error in result.stderr, (args, result.stderr)
        else:
            assert not result.returncode, (args, result.stderr)
        return result.stdout

    def check_ttl(ttl):
        task = json.loads(tasks.read_bytes())["tasks"][-1]
        until, now = (datetime.fromisoformat(task[key].replace("Z", "+00:00"))
                      for key in ("lease_until", "updated_at"))
        assert (until - now).total_seconds() == ttl, (until, now, ttl)
        return task

    cli("project", "create", project)
    for who, role in (("dev", "developer"), ("qa", "tester")):
        cli("agent", "register", project, "--agent-id", who, "--session-id", "s-" + who,
            "--role", role, "--lease-ttl", "3600")
    cli("task", "create", project, "Candidate", "--status", "pending")
    workflow = ["task", "workflow", "--project", project, "1"]
    claim = ["task", "claim", project, "1"]
    dev = ["--agent", "dev", "--session", "s-dev", "--attempt", "1"]
    cli(*workflow, "start", "--expected", "ok")
    for invalid in ("59", "86401"):
        cli(*claim, "--agent", "dev", "--session-id", "s-dev", "--lease-ttl", invalid,
            error="invalid lease_ttl")
    cli(*claim, "--agent", "dev", "--session-id", "s-dev", "--lease-ttl", "14400")
    cli(*workflow, "renew", *dev)
    check_ttl(14400)
    # Leave little time on the running lease so a checkpoint must actually extend it.
    data = json.loads(tasks.read_bytes())
    until = datetime.fromisoformat(data["tasks"][0]["updated_at"].replace("Z", "+00:00"))
    data["tasks"][0]["lease_until"] = (until + timedelta(seconds=30)).strftime("%Y-%m-%dT%H:%M:%SZ")
    tasks.write_text(json.dumps(data), encoding="utf-8")
    cli(*workflow, "checkpoint", *dev, "--note", "prepared")
    check_ttl(14400)
    # A delivery retry cannot extend the lease by itself. Use renew for that.
    data = json.loads(tasks.read_bytes())
    short_deadline = (until + timedelta(seconds=120)).strftime("%Y-%m-%dT%H:%M:%SZ")
    data["tasks"][0]["lease_until"] = short_deadline
    tasks.write_text(json.dumps(data), encoding="utf-8")
    cli(*workflow, "checkpoint", *dev, "--note", "prepared")
    assert json.loads(tasks.read_bytes())["tasks"][0]["lease_until"] == short_deadline
    cli(*workflow, "submit", *dev, "--revision", "rev", "--summary", "ready")
    old = dict(agent="qa", session="s-qa", attempt=2)
    with connected(exe, root) as client:
        client.call_tool("task_claim", dict(card, agent="qa", session_id="s-qa", lease_ttl=60))
        result = client.call_tool("task_workflow", dict(card, action=dict(old, operation="renew")))
        assert all("ttl" not in a and "session" not in a for a in result["workflow"]["attempts"])
        check_ttl(60)
        # Simulate an expired registration while the review task is still live.
        agents = json.loads(registry.read_bytes())
        qa = next(a for a in agents["agents"] if a["agent_id"] == "qa")
        qa["registration_expires_at"] = "2001-01-01T00:00:00Z"
        registry.write_text(json.dumps(agents), encoding="utf-8")
        before = tasks.read_bytes()
        cli(*workflow, "renew", "--agent", "qa", "--session", "s-qa", "--attempt", "2",
            error="registered session")
        assert tasks.read_bytes() == before
        cli("agent", "resume", project, "--apply", "--agent", "qa", "--id", "1", "--attempt", "2")
        attempts = check_ttl(60)["workflow"]["attempts"]
        assert attempts[1]["revision"] == attempts[2]["revision"] == "rev"
        assert attempts[1]["session"] != attempts[2]["session"]
        before = tasks.read_bytes()
        report = dict(operation="verify", revision="rev", check="test", observed="ok", exit_code=0)
        for worker in (old, dict(old, attempt=3), dict(old, session=attempts[2]["session"])):
            for change in (dict(operation="renew"), dict(operation="checkpoint", note="stale"), report):
                result = client.call_tool_raw("task_workflow", dict(card, action=dict(worker, **change)))
                assert result.get("isError") and "stale workflow attempt" in result["content"][0]["text"]
                assert tasks.read_bytes() == before
        current = dict(agent="qa", session=attempts[2]["session"], attempt=3)
        client.call_tool("task_workflow", dict(card, action=dict(current, operation="renew")))
        check_ttl(60)
        result = client.call_tool("task_workflow", dict(card, action=dict(current, **report)))
        assert result["status"] == "completed"
    print("OK  verified TTL, checkpoint, resume and stale writes on the same revision")

    cli("task", "create", project, "Older claim", "--status", "pending")
    second = ["task", "workflow", "--project", project, "2"]
    cli(*second, "start", "--expected", "ok")
    cli("task", "claim", project, "2", "--agent", "dev", "--session-id", "s-dev", "--lease-ttl", "86400")
    data = json.loads(tasks.read_bytes())
    data["tasks"][-1]["lease_until"] = "2001-01-01T00:00:00Z"
    tasks.write_text(json.dumps(data), encoding="utf-8")
    before = tasks.read_bytes()
    cli(*second, "renew", *dev, error="live task claim")
    cli(*second, "checkpoint", *dev, "--note", "late", error="live task claim")
    assert tasks.read_bytes() == before
    resume = ["agent", "resume", project, "--apply", "--agent", "dev", "--id", "2", "--attempt"]
    cli(*resume, "1")
    deadline = check_ttl(86400)["lease_until"]
    # Older records cannot distinguish the original TTL from time accumulated by renewals.
    data = json.loads(tasks.read_bytes())
    for attempt in data["tasks"][-1]["workflow"]["attempts"]:
        attempt.pop("ttl")
    tasks.write_text(json.dumps(data), encoding="utf-8")
    cli(*second, "renew", *dev[:-1], "2")
    assert json.loads(tasks.read_bytes())["tasks"][-1]["lease_until"] == deadline
    cli(*resume, "2")
    recovered = json.loads(tasks.read_bytes())["tasks"][-1]
    assert recovered["lease_until"] == deadline
    assert recovered["workflow"]["attempts"][-1]["ttl"] == 600
    print("OK  expired task fence, maximum TTL on restart and legacy deadline preservation")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, default=Path(DEFAULT_EXE))
    with tempfile.TemporaryDirectory(prefix="taskcraft-lease-") as directory:
        base = Path(directory)
        root = base / "projects"
        with patch.dict(os.environ, TASKCRAFT_LOCAL_DIR=str(base / "local"), TASKCRAFT_DATA_DIR=str(root)):
            probe(parser.parse_args().exe.resolve(), root)
