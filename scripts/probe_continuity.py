"""Black-box checks with separate processes, a temporary Git repository and isolated local state."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from unittest.mock import patch

from probe_coordination import connected


def verify(client, project, task, revision):
    action = dict(operation="verify", agent="qa", session="secret-qa", attempt=2,
                  revision=revision, check="external", observed="answer", exit_code=0)
    return client.call_tool_raw("task_workflow", dict(project=project, id=task, action=action))


def reopened_dependency(exe, root, cli):
    """Avoid work on a known blocker, but revalidate after the command too."""
    project = "dependencies"
    cli("project", "create", project)
    for who, role in (("dev", "developer"), ("qa", "tester")):
        cli("agent", "register", project, "--agent-id", who, "--session-id", "secret-" + who, "--role", role)
    cli("task", "create", project, "Input", "--status", "completed")
    cli("task", "create", project, "Output", "--status", "pending", "--blocked-by", "1")
    workflow = ["task", "workflow", "--project", project, "2"]
    cli(*workflow, "start", "--expected", "answer")
    cli("task", "claim", project, "2", "--agent", "dev", "--session-id", "secret-dev")
    cli(*workflow, "submit", "--agent", "dev", "--session", "secret-dev", "--attempt", "1",
        "--revision", "external", "--summary", "Ready")
    cli("task", "claim", project, "2", "--agent", "qa", "--session-id", "secret-qa")
    check = ["task", "run-check", "--project", project, "2", "--agent", "qa", "--session",
             "secret-qa", "--attempt", "2", "--revision", "external", "--", sys.executable, "-c"]
    update = ["task", "update", project, "1", "--status"]
    reopen = [str(exe), "--data-dir", str(root), *update, "pending"]
    marker = root.parent / "checked"
    script = f"from pathlib import Path; Path({str(marker)!r}).touch(); print('answer')"
    with connected(exe, root) as observer:
        card = dict(project=project, id=2)
        before = observer.call_tool("task_get", card)
        cli(*update, "pending")
        cli(*check, script, error="dependencies have reopened")
        ran_before = marker.exists()
        assert observer.call_tool("task_get", card) == before
        marker.unlink(missing_ok=True)
        cli(*update, "completed")
        cli(*check, script + f"; import subprocess; subprocess.run({reopen!r}, capture_output=True, "
            "check=True, timeout=10)", error="dependencies have reopened")
        assert marker.exists() and observer.call_tool("task_get", card) == before
        marker.unlink()
        cli(*update, "completed")
        cli(*check, script)
        passed = observer.call_tool("task_get", card)
        assert marker.exists() and passed["status"] == "completed" and not passed.get("human_accepted")
        assert not ran_before, "known blocker: command launched, report refused"
    print("OK  reopened dependency before/during/after recovery: 0/1/1 commands, 0/0/1 reports")


def late_binding(exe, root, repo, cli, git, initial, revision):
    """Submit without Git, then verify through independent CLI and MCP processes."""
    project = "late"
    cli("project", "create", project)
    for who, role in (("dev", "developer"), ("qa", "tester")):
        cli("agent", "register", project, "--agent-id", who, "--session-id", "secret-" + who, "--role", role)
    cases = ("unbound", "manual-head", "manual-dirty", "before-head", "before-dirty",
             "after-head", "after-dirty", "clean-manual", "clean-cli", "after-artifact", "after-unbind")
    for i, title in enumerate(cases, 1):
        task = str(i)
        workflow = ["task", "workflow", "--project", project, task]
        cli("task", "create", project, title, "--status", "pending")
        cli(*workflow, "start", "--expected", "answer")
        cli("task", "claim", project, task, "--agent", "dev", "--session-id", "secret-dev")
        cli(*workflow, "submit", "--agent", "dev", "--session", "secret-dev", "--attempt", "1",
            "--revision", revision, "--summary", "External submission")
        cli("task", "claim", project, task, "--agent", "qa", "--session-id", "secret-qa")

    changed = "revision or artifacts changed"
    marker = root.parent / "started"
    dirty = repo / "extra.txt"
    failures = []
    with connected(exe, root) as qa, connected(exe, root) as observer:
        for i, case in enumerate(cases, 1):
            if case == "manual-head":
                cli("project", "bind", project, "--repo", repo, "--artifact", "output.bin")
            manual = case == "unbound" or "manual" in case
            valid = case in ("unbound", "clean-manual", "clean-cli")
            card = dict(project=project, id=i)
            before = observer.call_tool("task_get", card)
            assert before["claimed_by"] == "qa" and before["status"] == "in_progress"
            marker.unlink(missing_ok=True)
            script = (f"from pathlib import Path; assert Path.cwd().samefile({str(repo)!r}); "
                      f"Path({str(marker)!r}).touch(); print('answer')")
            if case.startswith("after"):
                if case.endswith("head"):
                    checkout = ["git", "-C", str(repo), "checkout", "-q", "--detach", initial]
                    script += f"; import subprocess; subprocess.check_call({checkout!r})"
                elif case == "after-artifact":
                    script += "; Path('output.bin').write_bytes(b'new output')"
                elif case == "after-unbind":
                    unbind = [str(exe), "--data-dir", str(root), "project", "unbind", project]
                    script += f"; import subprocess; subprocess.run({unbind!r}, check=True, capture_output=True)"
                else:
                    script += f"; Path({str(dirty)!r}).touch()"
            elif case.endswith("head"):
                git("checkout", "-q", "--detach", initial)
            elif case.endswith("dirty"):
                dirty.touch()
            try:
                if manual:
                    result = verify(qa, project, i, revision)
                    assert bool(result.get("isError")) == (not valid), case
                    if not valid:
                        assert changed in result["content"][0]["text"], case
                else:
                    cli("task", "run-check", "--project", project, str(i), "--agent", "qa",
                        "--session", "secret-qa", "--attempt", "2", "--revision", revision,
                        "--", sys.executable, "-c", script, error=None if valid else changed)
                    assert marker.exists() == (valid or case.startswith("after")), case
                after = observer.call_tool("task_get", card)
                if valid:
                    assert after["status"] == "completed" and not after.get("human_accepted")
                    check = observer.call_tool("team_status", card)["checks"][0]
                    assert check["outcome"] == "passed" and check["captured_by_cli"] == (not manual)
                else:
                    assert after == before, case
            except AssertionError as exc:
                status = observer.call_tool("task_get", card)["status"]
                failures.append(dict(case=case, launched=marker.exists(), status=status, failure=str(exc)[-140:]))
            finally:
                dirty.unlink(missing_ok=True)
                if case.endswith("head"):
                    git("checkout", "-q", "--detach", revision)
    assert not failures, failures
    print("OK  late Git binding, revision and cleanliness before/after launch, external and local reports")


def probe(exe, base):
    root, repo = base / "projects", base / "sample"
    repo.mkdir()
    env = dict(os.environ, TASKCRAFT_LOCAL_DIR=str(base / "local"))

    def cli(*args, error=None, local=None):
        result = subprocess.run(
            [exe, "--data-dir", root, *args], capture_output=True, timeout=30,
            env=env if not local else dict(env, TASKCRAFT_LOCAL_DIR=str(local)),
            text=True, encoding="utf-8",
        )
        if error is not None:
            assert result.returncode and error in result.stderr, (args, result.stderr)
        else:
            assert not result.returncode, (args, result.stderr)
        return result.stdout

    def git(*args):
        return subprocess.check_output(
            ["git", "-c", "user.name=TaskCraft", "-c", "user.email=check@example.invalid",
             "-c", "commit.gpgsign=false", "-c", "core.autocrlf=false", *args],
            cwd=repo, env=env, encoding="utf-8",
        ).strip()

    git("init", "--quiet")
    (repo / ".gitignore").write_bytes(b"output.bin\n")
    git("add", ".gitignore")
    git("commit", "-qm", "start")
    initial = git("rev-parse", "HEAD")
    cli("project", "create", "lab")
    bind = ["project", "bind", "lab", "--repo", repo, "--artifact"]
    cli(*bind, "../outside", error="relative file")
    cli(*bind, "output.bin", "--artifact", "OUTPUT.bin", error="distinct")
    assert json.loads(cli(*bind, "output.bin"))["missing"] == ["output.bin"]
    for who, session, role in (("dev", "secret-dev", "developer"),
                               ("qa", "secret-qa", "tester"),
                               ("alias", "secret-dev", "tester")):
        cli("agent", "register", "lab", "--agent-id", who, "--session-id", session,
            "--role", role, "--lease-ttl", "3600", *(["--role", "tester"] if who == "dev" else []))
    create = ["task", "create", "lab"]
    development = ["--work-type", "development", "--status", "pending"]
    cli(*create, "Build and test", *development)
    dev = ["agent", "work", "lab", "--agent", "dev", "--session", "secret-dev"]
    cli(*dev, "take", "--id", "1")
    cli("task", "comment", "add", "lab", "1", "--author", "qa", "--role", "tester",
        "--recipient", "dev", "--text", "Check the expected output", "--client-message-id", "note")
    mail = ["agent", "inbox", "lab", "--agent", "dev", "--local"]
    cli(*mail, local=base / "other-machine", error="matching local registration")
    assert json.loads(cli(*mail))["unread"] == 1
    assert json.loads(cli(*mail, "--ack", "1:1"))["unread"] == 0
    usage = [*dev, "usage", "--id", "1", "--attempt", "1", "--event-id", "call-1",
             "--cost-microusd", "2100", "--input-tokens", "160", "--output-tokens", "25", "--model", "author"]
    cli(*usage)
    cli(*usage)
    cli(*usage[:-1], "60", error="conflicting usage")
    source = repo / "input.txt"
    source.write_bytes(b"answer")
    submit = [*dev, "submit", "--id", "1", "--attempt", "1", "--summary", "Ready", "--expected", "answer"]
    cli(*submit, error="clean checkout")
    build = ["project", "build", "lab", "--", sys.executable, "-c"]
    cli(*build, "pass", error="clean checkout")
    git("add", "input.txt")
    git("commit", "-qm", "implementation")
    revision = git("rev-parse", "HEAD")
    cli(*build, "exit(2)", error="failed")
    cli(*build, "pass", error="did not produce")
    artifact = repo / "output.bin"
    artifact.write_bytes(b"old")
    cli(*build, "pass", error="stale artifact")
    result = json.loads(cli(*build, "from shutil import copyfile; print('building'); copyfile('input.txt','output.bin')"))
    assert result["revision"] == revision
    assert result["artifacts"][0]["sha256"] == hashlib.sha256(b"answer").hexdigest()
    # A clean checkpoint is historical evidence, never a substitute for a
    # fresh checkout when submitting to the independent tester.
    cli(*dev, "checkpoint", "--id", "1", "--attempt", "1", "--note", "Built")
    saved = root / "lab" / "tasks.json"
    before = saved.read_bytes()
    cli("project", "unbind", "lab")
    cli(*submit, error="clean checkout")
    assert saved.read_bytes() == before
    cli(*bind, "output.bin")
    cli(*submit)
    context = json.loads(cli("task", "context", "lab", "1", "--max-chars", "500", "--json"))
    assert revision in context["text"] and "Ожидается answer" in context["text"]
    assert context["text"].count("Ready") == 1, context
    history = ["agent", "team", "lab", "--id", "1"]
    view = json.loads(cli(*history))["attempts"][0]
    assert view["start"]["revision"] == initial
    assert view["evidence"]["build_at"] == result["at"]
    assert view["evidence"]["revision"] == revision
    claim = ["task", "claim", "lab", "1", "--agent"]
    for who in ("dev", "alias"):
        cli(*claim, who, "--session-id", "secret-dev", error="independent tester")
    assert "secret-" not in cli(*claim, "qa", "--session-id", "secret-qa")
    cli("agent", "work", "lab", "--agent", "qa", "--local", "usage", "--id", "1", "--attempt", "2",
        "--event-id", "failed", "--failed", "--duration-ms", "120", "--model", "interrupted")
    worker = ["--agent", "qa", "--session", "secret-qa", "--attempt", "2"]
    with connected(exe, root) as qa:
        rejected = verify(qa, "lab", 1, revision)
        assert rejected.get("isError") and "requires task run-check" in rejected["content"][0]["text"]
    check = ["task", "run-check", "--project", "lab", "1", *worker, "--revision", revision,
             "--", sys.executable, "-c"]
    actual = "from pathlib import Path;print(Path('output.bin').read_text())"
    artifact.write_bytes(b"stale")
    cli(*check, actual, error="artifacts changed")
    artifact.write_bytes(b"answer")
    cli(*check, actual + ";Path('output.bin').write_bytes(b'changed')", error="artifacts changed")
    artifact.write_bytes(b"answer")
    cli(*check, actual)
    assert "secret-" not in cli(*history)
    assert "secret-" not in cli("task", "get", "lab", "1")
    checked = json.loads(cli(*history))["checks"][0]
    assert checked["outcome"] == "passed" and checked["captured_by_cli"]
    timeline = cli(*history, "--timeline")
    assert "secret-" not in timeline and "call-1" not in timeline
    report = json.loads(timeline)
    assert [(e["agent"], e["state"], e["verified"]) for e in report["entries"]] == [
        ("dev", "handoff", False), ("qa", "passed", True)]
    assert report["totals"]["calls"] == 2 and report["totals"]["accepted"] == 1
    assert report["totals"]["cost_microusd"] == 2100
    assert report["totals"]["fully_reported"]["cost_microusd"] is None
    assert report["review_pairs"] == [
        {"developer_model": "author", "tester_model": None, "passed": 1, "failed": 0}]
    assert len(report["models"]) == 2 and sum(m["calls"] for m in report["models"]) == 2
    assert {a["agent"]: a["reviewed"] for a in report["agents"]} == {"dev": 1, "qa": 0}
    brief = json.loads(cli("agent", "team", "lab", "--brief", "--json", "--max-chars", "500"))
    assert brief["build"] == result and revision[:12] in brief["text"] and brief["chars"] <= 500
    print("OK  clean Git revision, fresh build, independent tester, pre/post fingerprints")
    cli(*create, "Ordinary handoff", *development)
    cli(*dev, "take", "--id", "2")
    cli(*dev, "handoff", "--id", "2", "--attempt", "1", "--to", "testing", "--summary", "Check")
    cli(*dev, "take", "--id", "2", error="independent tester")
    print("OK  ordinary handoff excludes the author")
    cli(*create, "Recover after restart", *development)
    cli(*dev, "take", "--id", "3")
    cli(*dev, "checkpoint", "--id", "3", "--attempt", "1", "--note", "schema saved")
    project = root / "lab"
    tasks, registry = project / "tasks.json", project / "agents.json"
    before = tasks.read_bytes(), registry.read_bytes()
    resume = ["agent", "resume", "lab", "--agent", "dev", "--id", "3"]
    first = json.loads(cli(*resume))["work"][0]
    assert first["can_resume"] and first["same_clean_checkout"] and "schema saved" in first["last_note"], first
    assert "secret-" not in cli(*resume)
    apply = [*resume, "--apply", "--attempt"]
    cli(*apply, "1", local=base / "other-machine", error="matching local registration")
    assert before == (tasks.read_bytes(), registry.read_bytes())
    recovered = json.loads(cli(*apply, "1"))
    assert recovered["attempt"] == 2 and "schema saved" in recovered["context"]["text"]
    cli(*apply, "1", error="stale restart")
    cli(*dev, "finish", "--id", "3", "--attempt", "1", "--result", "old", error="stale")
    # Simulate reboot downtime without waiting for the real lease to expire.
    for path, key, field, target in [(tasks, "tasks", "lease_until", 3),
                                      (registry, "agents", "registration_expires_at", "dev")]:
        data = json.loads(path.read_text(encoding="utf-8"))
        row = next(item for item in data[key] if item.get("agent_id", item.get("id")) == target)
        row[field] = "2001-01-01T00:00:00Z"
        path.write_text(json.dumps(data), encoding="utf-8")
    expired = json.loads(cli(*resume))["work"][0]
    assert expired["can_resume"] and expired["registration_expired"] and expired["reason"] == "expired"
    assert json.loads(cli(*apply, "2"))["attempt"] == 3
    cli(*dev, "finish", "--id", "3", "--attempt", "3", "--result", "stale", error="session")
    local_dev = ["agent", "work", "lab", "--agent", "dev", "--local"]
    cli(*local_dev, "finish", "--id", "3", "--attempt", "3", "--result", "recovered")
    cli(*apply, "3", error="stale restart")
    assert not json.loads(cli(*resume))["work"]
    print("OK  read-only restart preview, local proof, active and expired leases, stale process fencing")
    cli(*create, "Resume review", *development)
    cli(*local_dev, "take", "--id", "4")
    cli(*local_dev, "submit", "--id", "4", "--attempt", "1", "--summary", "Try", "--expected", "answer")
    cli("task", "claim", "lab", "4", "--agent", "qa", "--session-id", "@local")
    receipt = json.loads(cli("agent", "resume", "lab", "--apply", "--agent", "qa", "--id", "4", "--attempt", "2"))
    assert receipt["attempt"] == 3
    cli("task", "run-check", "--project", "lab", "4", "--agent", "qa", "--session", "@local",
        "--attempt", "3", "--revision", revision, "--", sys.executable, "-c", "print('wrong')",
        error="queued for development")
    cli("task", "claim", "lab", "4", "--agent", "dev", "--session-id", "@local")
    cli("task", "workflow", "--project", "lab", "4", "submit", "--agent", "dev", "--session", "@local",
        "--attempt", "4", "--revision", revision, "--summary", "Corrected")
    cli("task", "claim", "lab", "4", "--agent", "qa", "--session-id", "@local")
    cli("task", "run-check", "--project", "lab", "4", "--agent", "qa", "--session", "@local",
        "--attempt", "5", "--revision", revision, "--", sys.executable, "-c", actual)
    print("OK  tester resume, rejection, rework and successful verification")
    stats = cli("agent", "stats", "lab")
    assert "secret-" not in stats and "call-1" not in stats
    stats = json.loads(stats)
    by_agent = {a["agent"]: a for a in stats["agents"]}
    total = stats["totals"]
    assert total["attempts"] == 11 and total["completed"] == 3 and total["calls"] == 2, total
    assert total["priced_calls"] == total["token_calls"] == total["failed_calls"] == 1
    assert total["cost_microusd"] == 2100 and total["unmetered_attempts"] == 9
    assert total["input_tokens"] == 160 and total["output_tokens"] == 25
    assert by_agent["dev"]["acceptance_percent"] == 66.7 and by_agent["dev"]["reviewed"] == 3
    assert by_agent["qa"]["passed"] == 2 and by_agent["qa"]["failed"] == 1
    assert by_agent["qa"]["cost_microusd"] is None
    assert total["busy_seconds"] <= total["effort_seconds"]
    print("OK  no double-counted handoffs or usage, partial price coverage, developer review rate")
    reopened_dependency(exe, root, cli)
    late_binding(exe, root, repo, cli, git, initial, revision)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, default=Path("target/release/taskcraft-cli.exe"))
    with tempfile.TemporaryDirectory(prefix="taskcraft-continuity-") as directory:
        base = Path(directory)
        with patch.dict(os.environ, TASKCRAFT_LOCAL_DIR=str(base / "local"), TASKCRAFT_DATA_DIR=str(base / "projects")):
            for key in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"):
                os.environ.pop(key, None)
            probe(parser.parse_args().exe.resolve(), base)
