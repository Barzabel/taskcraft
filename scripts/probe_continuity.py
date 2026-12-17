"""Black-box checks with separate processes, a temporary Git repository and isolated local state."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def probe(exe, base):
    root, repo = base / "projects", base / "sample"
    repo.mkdir()
    env = dict(os.environ, TASKCRAFT_LOCAL_DIR=str(base / "local"))
    for name in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"):
        env.pop(name, None)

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


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, default=Path("target/release/taskcraft-cli.exe"))
    with tempfile.TemporaryDirectory(prefix="taskcraft-continuity-") as directory:
        probe(parser.parse_args().exe.resolve(), Path(directory))
