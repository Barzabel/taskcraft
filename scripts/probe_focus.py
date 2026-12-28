"""Six projects with identical task IDs, one primary, and a disposable Git checkout."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile

from board_fixture import local_board
from probe_mcp import DEFAULT_EXE
from probe_workspace import get, post


def probe(exe, root, board=False):
    data = root / "projects"
    data.mkdir()
    env = dict(os.environ, TASKCRAFT_LOCAL_DIR=str(root / "local"))
    for name in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"):
        env.pop(name, None)

    def cli(*args, fail=False):
        result = subprocess.run([exe, "--data-dir", data, *args], cwd=root,
                                env=env, capture_output=True, encoding="utf-8", timeout=15)
        assert bool(result.returncode) == fail, (args, result.stderr[:250])
        return result.stderr if fail else result.stdout

    projects = ["Ledger", "Parser", "Reports", "Dashboard", "Catalog", "Mail"]
    for i, project in enumerate(projects):
        cli("project", "create", project, "--separate" if i else "--primary")
        cli("task", "create", project, f"Sample {i}", "--description", f"EXCLUDE-{i}",
            "--status", ("pending", "blocked", "review", "pending", "in_progress", "pending")[i])
    cli("task", "create", "Dashboard", "Review proposal", "--status", "review")
    with local_board(exe, root) as port:
        if board:
            print(f"http://127.0.0.1:{port}/?view=projects&probe=focus-6", flush=True)
            input("Press Enter after viewing the board. ")
            return
        assert get(port, "/api/station")["jobs"] == []
        post(port, "/api/station", {"paused": True, "extra": 1}, 400)
        assert post(port, "/api/station", {"paused": True})["paused"]
        assert json.loads(cli("agent", "station"))["paused"]
        cli("agent", "station", "--resume")
        assert not get(port, "/api/station")["paused"]
        summary = get(port, "/api/workspace?focus=1")
        assert all("focus" not in p for p in get(port, "/api/workspace")["projects"])
        by_name = {p["name"]: p["focus"] for p in summary["projects"]}
        assert by_name["Dashboard"]["id"] == 2 and by_name["Parser"]["kind"] == "blocked"
        assert not any("tasks" in p for p in summary["projects"])
        assert "EXCLUDE" not in json.dumps(summary)
        print("OK station, summary and action priority")

        stamps = set()
        for i, project in list(enumerate(projects)) + list(reversed(list(enumerate(projects)))):
            packet = json.loads(cli("agent", "brief", project, "1"))
            assert packet["project"] == project and packet["id"] == 1
            assert packet["checkout"] is None and packet["attempt"] is None
            assert f"Sample {i}" in packet["text"] and "EXCLUDE" not in json.dumps(packet)
            assert str(root).lower() not in packet["text"].lower()
            same = post(port, "/api/brief", dict(project=project, id=1))
            assert packet == same
            stamps.add(packet["stamp"])
        assert len(stamps) == 6
        post(port, "/api/brief", dict(id=1), 400)
        post(port, "/api/brief", dict(project=project, id=1, ignored=True), 400)
        assert cli("agent", "brief", "1", fail=True)
        print("OK 12 explicit switches, identical task numbers, same CLI and board, no cross-project text")

    repo = root / "checkout"
    repo.mkdir()

    def git(*args):
        subprocess.run(["git", "-c", "user.name=Test", "-c", "user.email=t@example.test",
                        "-c", "commit.gpgsign=false", "-c", "core.hooksPath=" + str(root / "no-hooks"),
                        *args], cwd=repo, env=env, capture_output=True, check=True, timeout=15)
    git("init", "--initial-branch=main")
    path = repo / "work.txt"
    path.write_text("first", encoding="utf-8")
    git("add", "work.txt")
    git("commit", "-m", "fixture")
    cli("project", "bind", projects[0], "--repo", repo)

    def brief():
        return json.loads(cli("agent", "brief", projects[0], "1"))
    first = brief()
    assert first["checkout"]["branch"] == "main" and not first["checkout"]["dirty"]
    git("switch", "-c", "second")
    other = brief()
    assert other["checkout"]["revision"] == first["checkout"]["revision"]
    assert other["stamp"] != first["stamp"]
    path.write_text("alpha", encoding="utf-8")
    dirty = brief()
    path.write_text("bravo", encoding="utf-8")
    again = brief()
    assert dirty["checkout"]["dirty"] and again["stamp"] != dirty["stamp"]
    git("add", "work.txt")
    staged = brief()
    assert staged["stamp"] != again["stamp"]
    (repo / "extra").write_text("PRIVATE", encoding="utf-8")
    latest = brief()
    assert latest["stamp"] != staged["stamp"] and "PRIVATE" not in json.dumps(latest)
    assert cli("agent", "brief", projects[0], "1", "--expect", first["stamp"], fail=True)
    assert json.loads(cli("agent", "brief", projects[0], "1", "--expect", latest["stamp"])) == latest
    print("OK same revision on different branches, dirty-to-dirty edit, index and untracked file")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=DEFAULT_EXE)
    parser.add_argument("--board", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="taskcraft-focus-") as directory:
        probe(args.exe.resolve(strict=True), Path(directory), args.board)
