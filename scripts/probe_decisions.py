"""Compare the cross-project decision inbox with eight disposable board snapshots."""
import argparse
import json
import os
import socket
import subprocess
import tempfile
import time
from pathlib import Path

from probe_coordination import DEFAULT_EXE, connected
from probe_ui import http


PROJECTS = [f"lab{i}" for i in range(1, 9)]
INBOX = "decisions?materials=1"


def compact(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode("utf8")


def seed(exe, data):
    with connected(exe, data) as client:
        for project in PROJECTS:
            client.call_tool("project_create", {"name": project})
            for i in range(1, 21):
                task = client.call_tool("task_create", dict(project=project, subject=f"{project} task {i}",
                                                            status="pending"))
                assert task["id"] == i


def probe(port, data, board):
    def get(path):
        status, _, body = http("GET", "/api/" + path, port)
        assert status == 200, (path, status)
        return json.loads(body)

    def act(project, action, **fields):
        body = compact(dict(action=action, task=7, **fields))
        status, _, reply = http("POST", "/api/processes?project=" + project, port, body,
                                {"Content-Type": "application/json"})
        assert status == 200, (action, status)
        return json.loads(reply)

    for project in ("lab2", "lab4"):
        act(project, "ask", assignee="pm", question=f"Decision {project}?", choices=[])
    start = int(time.time())
    for project in ("lab4", "lab7"):
        for version in (1, 2):
            act(project, "submit", previous=version - 1, author="dev", files=[],
                summary=f"Material {project} v{version}")

    projects = get("projects")
    assert sorted(p["name"] for p in projects) == PROJECTS
    snapshots = [get("tasks?attention=1&project=" + p["name"]) for p in projects]
    expected = []
    for snapshot in snapshots:
        assert len(snapshot["tasks"]) == 20
        subjects = {t["id"]: t["subject"] for t in snapshot["tasks"]}
        for kind, items in snapshot["attention"].items():
            for item in items:
                expected.append((snapshot["project"], subjects[item["task"]], kind, item))
    assert sorted((p, k, i["task"]) for p, _, k, i in expected) == [
        ("lab2", "questions", 7), ("lab4", "materials", 7),
        ("lab4", "questions", 7), ("lab7", "materials", 7)]
    legacy, inbox = get("decisions"), get(INBOX)
    assert set(legacy) == {"open", "unavailable"} and not legacy["unavailable"]
    assert set(inbox) == {*legacy, "materials"}, "missing opt-in material inbox"
    assert {k: inbox[k] for k in legacy} == legacy
    actual = []
    for row in inbox["open"]:
        question = {k: row["decision"][k] for k in ("id", "task", "assignee", "question")}
        actual.append((row["project"], row["subject"], "questions", question))
    for row in inbox["materials"]:
        assert set(row) == {"project", "subject", "task", "version", "author", "at"}
        assert type(row["at"]) is int and start <= row["at"] <= int(time.time())
        assert row["version"] == 2 and row["author"] == "dev"
        item = {k: row[k] for k in ("task", "version", "author")}
        actual.append((row["project"], row["subject"], "materials", item))
    assert sorted(actual) == sorted(expected)
    counters = {p["name"]: p["inbox_count"] for p in get("workspace")["projects"] if p["inbox_count"]}
    assert counters == {"lab2": 1, "lab4": 2, "lab7": 1}
    assert b"Material lab" not in compact(inbox)
    size = sum(len(compact(row)) for row in [projects, *snapshots])
    print(f"3 projects, 4 actions. Compact UTF-8 JSON: 9 GETs {size} bytes, 1 GET {len(compact(inbox))} bytes")
    if board:
        input(f"http://127.0.0.1:{port}/ ready. Press Enter to stop the temporary board.\n")
        return

    broken = data / "lab4" / "tasks.json"
    original = broken.read_bytes()
    try:
        broken.write_bytes(b"{")
        partial = get(INBOX)
        assert partial["unavailable"] == ["lab4"]
        for key in ("open", "materials"):
            assert partial[key] == [r for r in inbox[key] if r["project"] != "lab4"]
    finally:
        broken.write_bytes(original)
    act("lab4", "judge", version=2, accepted=False, actor="pm", note="Please revise")
    after = get(INBOX)
    assert not after["unavailable"] and after["open"] == legacy["open"]
    assert after["materials"] == [r for r in inbox["materials"] if r["project"] == "lab7"]
    assert sum(p["inbox_count"] for p in get("workspace")["projects"]) == 3
    print("OK decisions: legacy shape, isolated read failure, returned version, private material contents")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=Path(DEFAULT_EXE))
    parser.add_argument("--board", type=int, help="Serve the isolated fixture on PORT until Enter")
    args = parser.parse_args()
    if args.board is not None and (args.board == 7878 or not 1024 <= args.board <= 65535):
        parser.error("choose a free test port other than 7878")
    exe = args.exe.resolve()
    with tempfile.TemporaryDirectory(prefix="decisions-") as tmp:
        data = Path(tmp) / "projects"
        os.environ.update(TASKCRAFT_DATA_DIR=str(data), TASKCRAFT_LOCAL_DIR=str(Path(tmp) / "local"),
                          NO_PROXY="127.0.0.1")
        seed(exe, data)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", args.board or 0))
            port = sock.getsockname()[1]
        with subprocess.Popen([exe, "--data-dir", data, "ui", "--port", str(port)],
                              cwd=tmp, stdout=subprocess.PIPE) as server:
            try:
                assert f"http://127.0.0.1:{port}/".encode() in server.stdout.readline()
                probe(port, data, args.board)
            finally:
                server.terminate()
