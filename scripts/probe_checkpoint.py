"""Exercise checkpoint CLI, MCP and local restart in a disposable project."""
import argparse
import json
import os
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Barrier
from unittest.mock import patch

from probe_coordination import connected
from probe_mcp import DEFAULT_EXE


def reopened(exe, root):
    """A manual close has no completed worker outcome. Do not infer order from seconds."""
    def cli(*args):
        return subprocess.check_output([exe, "--data-dir", root, *args], timeout=20).decode("utf-8")

    project = "restart"
    cli("project", "create", project)
    for agent, role in [("dev", "developer"), ("qa", "tester")]:
        cli("agent", "register", project, "--agent-id", agent, "--role", role)
    dev = ["agent", "work", project, "--agent", "dev", "--local"]
    with connected(exe, root) as client:
        for op in ("release", "handoff", "finish"):
            card = client.call_tool("task_create", dict(project=project, subject=op, status="pending",
                                                        work_type="development"))
            tid = str(card["id"])
            ids = dict(project=project, id=card["id"])
            cli(*dev, "take", "--id", tid)
            cli(*dev, "checkpoint", "--id", tid, "--attempt", "1", "--note", "old-summary", "--next", "old-next")
            flags = dict(release=["--reason", "old-return"], handoff=["--to", "testing", "--summary", "old-transfer"],
                         finish=["--result", "delivered"])
            cli(*dev, op, "--id", tid, "--attempt", "1", *flags[op])
            if op != "finish":
                client.call_tool("task_update", dict(ids, status="completed"))
            assert client.call_tool("task_get", ids)["status"] == "completed"
            cli("task", "update", project, tid, "--status", "pending")
            actor = "qa" if op == "handoff" else "dev"
            work = ["agent", "work", project, "--agent", actor, "--local"]
            receipt = json.loads(cli(*work, "take", "--id", tid, "--context-chars", "2000"))
            assert "old-" not in receipt["context"]["text"], op
            resume = ["agent", "resume", project, "--agent", actor, "--id", tid]
            item, = json.loads(cli(*resume))["work"]
            assert "latest_checkpoint" not in item and "checkpoint_origin" not in item and not item["last_note"]
            assert "old-" not in json.loads(cli(*resume, "--apply", "--attempt", "2"))["context"]["text"]
            assert "old-" not in client.call_tool("task_review_packet", ids)["text"]
            assert "old-next" in client.call_tool("task_context", dict(ids, focus="old-next"))["text"]
            cli(*work, "checkpoint", "--id", tid, "--attempt", "3", "--note", "fresh", "--next", "new-next")
            current = client.call_tool("task_context", ids)["text"]
            assert "old-" not in current and "new-next" in current
            cli(*work, "finish", "--id", tid, "--attempt", "3", "--result", "complete")
    print("OK  manual and worker completion separate recovery cycles, full progress still searchable")


def probe(exe, root):
    def cli(*args):
        return subprocess.check_output([exe, "--data-dir", root, *args], timeout=20).decode("utf-8")

    cli("project", "create", "lab")
    cli("task", "create", "lab", "Тариф", "--work-type", "development", "--status", "pending")
    for agent, role in [("dev", "developer"), ("qa", "tester")]:
        cli("agent", "register", "lab", "--agent-id", agent, "--session-id", "test-" + agent, "--role", role)
    dev = ["agent", "work", "lab", "--agent", "dev", "--local"]
    cli(*dev, "take", "--id", "1")
    gate = Barrier(3)

    def retry(_):
        gate.wait(timeout=10)
        return json.loads(cli(*dev, "checkpoint", "--id", "1", "--attempt", "1",
                              "--note", "Расчёт", "--client-checkpoint-id", "tax-1",
                              "--goal", "Цена", "--done", "Формула", "--checks", "2 теста",
                              "--remaining", "НДС", "--next", "Старый шаг", "--risks", "Округление",
                              "--evidence", "#7", "--evidence", "docs/tax.md"))

    with ThreadPoolExecutor(max_workers=3) as workers:
        receipts = list(workers.map(retry, range(3)))
        assert receipts[0] == receipts[1] == receipts[2]
    request = dict(project="lab", agent="dev", session="test-dev")
    checkpoint = dict(operation="checkpoint", id=1, attempt=1, note="Формула")
    path = root / "lab" / "tasks.json"
    with connected(exe, root) as client:
        schema = next(tool["inputSchema"] for tool in client.request("tools/list")["tools"]
                      if tool["name"] == "agent_work")
        action = next(model for model in schema["$defs"]["WorkAction"]["oneOf"]
                      if model["properties"]["operation"]["const"] == "checkpoint")
        assert set(action["required"]) == {"operation", "id", "attempt", "note"}
        optional = {"client_checkpoint_id", "goal", "done", "checks", "remaining", "next", "risks", "evidence"}
        assert optional <= action["properties"].keys()
        first_request = dict(checkpoint, client_checkpoint_id="tax-1", note="Расчёт", goal="Цена", done="Формула",
                             checks="2 теста", remaining="НДС", next="Старый шаг", risks="Округление",
                             evidence=["#7", "docs/tax.md"])
        assert client.call_tool("agent_work", dict(request, action=first_request)) == receipts[0]
        legacy = client.call_tool("agent_work", dict(request, action=checkpoint))
        details = dict(checkpoint, client_checkpoint_id="tax-2", checks="3 теста", next="Сверить НДС", evidence=["#7"])
        current = client.call_tool("agent_work", dict(request, action=details))
        assert legacy.keys() == current.keys()
        before = path.read_bytes()
        for _ in range(2):
            assert client.call_tool("agent_work", dict(request, action=details)) == current
        conflict = dict(details, next="Другой шаг")
        assert client.call_tool_raw("agent_work", dict(request, action=conflict))["isError"]
        assert path.read_bytes() == before
        history = client.call_tool("team_status", {"project": "lab", "id": 1})["attempts"][0]
        assert history["notes"] == ["Расчёт", "Формула", "Формула"]
        first, last = history["checkpoints"]
        assert [first["client_checkpoint_id"], last["client_checkpoint_id"]] == ["tax-1", "tax-2"]
        assert first["evidence"] == ["#7", "docs/tax.md"] and first["note_number"] == 1
        assert last["note_number"] == 3 and last["next"] == "Сверить НДС"
        assert "test-dev" not in json.dumps(history)
        search = client.call_tool("task_search", dict(project="lab", query="Округление", source="progress"))
        assert search["total"] == 1 and search["hits"][0]["id"] == 1
        before = path.read_bytes()
        invalid = dict(details, client_checkpoint_id="tax-3", evidence=["x" * 241])
        assert client.call_tool_raw("agent_work", dict(request, action=invalid))["isError"]
        assert path.read_bytes() == before

    # Simulate a registration timeout while the assignment lease is still live.
    registry = root / "lab" / "agents.json"
    rows = json.loads(registry.read_bytes())
    dev_row = next(row for row in rows["agents"] if row["agent_id"] == "dev")
    dev_row["registration_expires_at"] = "2001-01-01T00:00:00Z"
    registry.write_text(json.dumps(rows), encoding="utf-8")
    resume = ["agent", "resume", "lab", "--agent", "dev", "--id", "1"]
    preview = json.loads(cli(*resume))["work"][0]
    assert preview["can_resume"] and preview["registration_expired"]
    assert "Сверить НДС" in preview["latest_checkpoint"] and path.read_bytes() == before
    origin = preview["checkpoint_origin"]
    assert origin["attempt"] == 1 and origin["note_number"] == 3
    assert origin["revision"] is None and origin["same_clean_checkout"] is None
    restarted = json.loads(cli(*resume, "--apply", "--attempt", "1"))
    text = restarted["context"]["text"]
    assert restarted["attempt"] == 2 and text.count("Сверить НДС") == 1 and "Старый шаг" not in text
    assert json.loads(cli(*resume))["work"][0]["checkpoint_origin"] == origin
    with connected(exe, root) as client:
        before = path.read_bytes()
        for attempt in (1, 2):
            stale = dict(request, action=dict(details, attempt=attempt))
            assert client.call_tool_raw("agent_work", stale)["isError"]
        assert path.read_bytes() == before
        cli(*dev, "handoff", "--id", "1", "--attempt", "2", "--to", "testing",
            "--summary", "Проверить формулу. " + "х" * 700)
        take = dict(operation="take", id=1, context_chars=500)
        qa = client.call_tool("agent_work", dict(project="lab", agent="qa", session="test-qa", action=take))
        text = qa["context"]["text"]
        assert qa["attempt"] == 3 and "Проверить формулу" in text
        assert text.count("Сверить НДС") == 1 and "Старый шаг" not in text
        assert "test-dev" not in text and len(text) <= 500
    print("OK  concurrent CLI checkpoints, MCP replay, conflict, old notes, local restart, stale session and 500-char handoff")

    # The current attempt may have started on different artifacts than the
    # structured note selected for resumption, even if HEAD is unchanged.
    repo = root.parent / "fixture"
    repo.mkdir()

    def git(*args):
        return subprocess.check_output(["git", "-c", "core.autocrlf=false", "-c", "user.name=TaskCraft",
                                        "-c", "user.email=probe@example.invalid",
                                        "-c", "commit.gpgSign=false", *args], cwd=repo, timeout=15)

    git("init", "--quiet")
    (repo / ".gitignore").write_bytes(b"output.bin\n")
    git("add", ".gitignore")
    git("commit", "-qm", "base")
    artifact = repo / "output.bin"
    artifact.write_bytes(b"approved build")
    cli("project", "bind", "lab", "--repo", repo, "--artifact", "output.bin")
    cli("task", "create", "lab", "Сверка сборки", "--work-type", "development", "--status", "pending")
    cli(*dev, "take", "--id", "2")
    retry_note = [*dev, "checkpoint", "--id", "2", "--attempt", "1", "--note", "Captured",
                  "--next", "Verify output", "--client-checkpoint-id", "build"]
    saved = json.loads(cli(*retry_note))
    previous = path.read_bytes()
    artifact.rename(repo / "saved.bin")
    artifact.mkdir()  # Capture is temporarily impossible at this binding.
    session = next(a["session_id"] for a in json.loads(registry.read_bytes())["agents"] if a["agent_id"] == "dev")
    assert json.loads(cli(*retry_note)) == saved
    with connected(exe, root) as client:
        again = dict(operation="checkpoint", id=2, attempt=1, note="Captured", next="Verify output",
                     client_checkpoint_id="build")
        current_request = dict(request, session=session, action=again)
        assert client.call_tool("agent_work", current_request) == saved
        for invalid in (dict(again, next="conflict"), dict(again, client_checkpoint_id="unsaved")):
            assert client.call_tool_raw("agent_work", dict(current_request, action=invalid))["isError"]
    assert path.read_bytes() == previous
    artifact.rmdir()
    (repo / "saved.bin").rename(artifact)
    build = [*resume[:-1], "2"]

    def progress():
        return json.loads(cli(*build))["work"][0]

    assert progress()["checkpoint_origin"]["same_clean_checkout"] is True
    artifact.write_bytes(b"another build")
    cli(*retry_note)
    for attempt in (1, 2):
        resumed = json.loads(cli(*build, "--apply", "--attempt", str(attempt)))
        assert resumed["context"]["text"].count("Verify output") == 1
        item = progress()
        assert item["same_clean_checkout"] is True
        origin = item["checkpoint_origin"]
        assert origin["same_clean_checkout"] is False and origin["attempt"] == 1
        assert origin["revision"] == git("rev-parse", "HEAD").decode().strip()
    artifact.write_bytes(b"approved build")
    item = progress()
    assert item["same_clean_checkout"] is False and item["checkpoint_origin"]["same_clean_checkout"] is True
    print("OK  original checkpoint compared separately across two restarts and an artifact-only change")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", default=DEFAULT_EXE)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        base = Path(directory)
        with patch.dict(os.environ, TASKCRAFT_LOCAL_DIR=str(base / "local")):
            reopened(Path(args.exe).resolve(), base / "projects")
            probe(Path(args.exe).resolve(), base / "projects")
