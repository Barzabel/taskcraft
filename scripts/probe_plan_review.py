"""Verify plan review on disposable projects, or serve a fixture for the browser probe."""
import argparse
import json
import subprocess
from pathlib import Path

from board_fixture import local_board
from plan_review_fixture import fixture, validate, workspace
from probe_coordination import DEFAULT_EXE, connected
from probe_runner import denied
from probe_workspace import get


def probe(exe, root):
    data = root / "projects"
    project = "shop"
    args = dict(project=project, parent=1)

    def cli(*command):
        return subprocess.run([exe, "--data-dir", data, *command], cwd=root,
                              capture_output=True, check=True, timeout=30).stdout

    with connected(exe, data) as c:
        path, steps = fixture(c, root, project, 12, 0)
        cli("project", "primary", project)
        before = path.read_bytes()
        tool, = (t for t in c.request("tools/list", {})["tools"] if t["name"] == "task_plan_review")
        assert tool["annotations"]["readOnlyHint"] is True and tool["annotations"]["openWorldHint"] is False
        assert set(tool["inputSchema"]["required"]) == {"project", "parent"}
        result = c.call_tool("task_plan_review", args)
        validate(result, project, steps)
        assert result == json.loads(cli("task", "plan-review", project, "--parent", "1"))
        assert result == json.loads(cli("task", "plan-review", "--parent", "1"))
        for invalid in [dict(parent=30), dict(apply="x"), dict(project="missing"), dict(parent=-1)]:
            denied(c, "task_plan_review", dict(args, **invalid))
        empty = c.call_tool("task_plan_review", dict(args, parent=2))
        assert empty["total"] == empty["attention"] == 0 and not empty["children"]
        assert path.read_bytes() == before, "CLI or MCP read changed the project"
        with local_board(exe, root) as port:
            assert path.read_bytes() == before, "Board startup changed the fixture"
            snapshot = get(port, f"/api/tasks?project={project}&attention=1")
            tasks = c.call_tool("task_list", dict(project=project))
            assert snapshot["tasks"] == tasks
            assert len(snapshot["plan_review"]) == len(steps)
            for row in result["children"]:
                extra = {k: v for k, v in row.items()
                         if k not in ("id", "status", "work_type", "human_accepted", "subject")}
                assert snapshot["plan_review"][str(row["id"])] == extra
        assert path.read_bytes() == before

        reordered = json.loads(before)
        reordered["tasks"].reverse()
        shuffled = json.dumps(reordered).encode("utf-8")
        path.write_bytes(shuffled)
        assert c.call_tool("task_plan_review", args) == result
        assert path.read_bytes() == shuffled

        # Two histories are indistinguishable after session redaction. Only
        # the store can detect a tester reusing the developer's session.
        bad = json.loads(before)
        dev, qa = bad["tasks"][2]["workflow"]["attempts"]
        qa["session"] = dev["session"]
        path.write_text(json.dumps(bad), encoding="utf-8")
        assert c.call_tool("task_list", dict(project=project)) == tasks
        review = c.call_tool("task_plan_review", args)
        assert review["verified"] == 1 and review["children"][1]["check"] == "inconsistent"
        assert "private-dev" not in json.dumps(review)

        # Deleted IDs resolve dependencies. A missing ID must not unlock work.
        bad["tasks"][2]["status"] = "deleted"
        bad["tasks"][4]["blocked_by"] = [3, 99]
        bad["work"]["parents"]["6"] = 2
        path.write_text(json.dumps(bad), encoding="utf-8")
        denied(c, "task_plan_review", dict(args, parent=3))
        direct = c.call_tool("task_plan_review", args)
        assert direct["total"] == 10 and all(t["id"] not in (3, 6) for t in direct["children"])
        assert direct["children"][2]["id"] == 5 and direct["children"][2]["blockers"] == [99]
        assert c.call_tool("task_plan_review", dict(args, parent=2))["children"][0]["id"] == 6
    print("PASS plan review across CLI, MCP and board, private sessions, scope, missing and deleted IDs")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=Path(DEFAULT_EXE))
    parser.add_argument("--board", action="store_true", help="Serve three disposable plans for Playwright")
    options = parser.parse_args()
    binary = options.exe.resolve(strict=True)
    with workspace() as temp:
        if options.board:
            with connected(binary, temp / "projects") as starter:
                for count in (1, 4, 12):
                    fixture(starter, temp, f"Витрина{count}", count, 0)
            with local_board(binary, temp) as port:
                print(f"http://127.0.0.1:{port}/?probe=plan-review", flush=True)
                input("Press Enter after running the browser probe. ")
        else:
            probe(binary, temp)
