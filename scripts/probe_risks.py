"""Reproducible project-risk draft over CLI, HTTP and independent MCP readers."""

import argparse
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import subprocess
import tempfile

from board_fixture import local_board
from probe_team_load import DEFAULT_EXE, P, PROJECT, act, create, team
from probe_ui import post_json


def http(port, args):
    client = HTTPConnection("127.0.0.1", port, timeout=5)
    try:
        client.request("GET", f"/api/team?project={PROJECT}&{args}")
        response = client.getresponse()
        assert response.status == 200, response.status
        return json.load(response)
    finally:
        client.close()


def size(row):
    return len(json.dumps(row, ensure_ascii=False, separators=(",", ":")).encode("utf-8"))


def facts(draft):
    return {(row["id"], row["kind"]) for row in draft["items"]}


def run(exe, board):
    with tempfile.TemporaryDirectory(prefix="taskcraft-risks-") as folder:
        root = Path(folder)
        with team(exe, root) as (a, b, c, cli):
            data = root / "projects" / PROJECT / "tasks.json"
            cli("task", "create", PROJECT, "Блокировка", "--status", "blocked")
            create(a, "Зависимая задача", blocked_by=[1])
            cli("task", "create", PROJECT, "Ревью", "--status", "review")
            create(a, "Ждём ресурс")
            create(a, "Консультация")
            for i in range(15):
                create(a, f"Задача {i + 6}")
            act(a, "a", "take", id=4)
            act(a, "a", "wait", id=4, attempt=1, reason="resource")
            act(b, "b", "take", id=5)
            act(b, "b", "intent", id=5, attempt=1, summary="private intent", help_role="tester")
            team_cmd = ("agent", "team", PROJECT)
            for flags in [
                ("--since", "0"),
                ("--risks", "--brief"),
                ("--risks", "--id", "1"),
                ("--risks", "--timeline"),
                ("--risks", "--critical-path"),
                ("--max-chars", "6000"),
                ("--risks", "--max-chars", "499"),
            ]:
                check = subprocess.run([exe, *team_cmd, *flags], cwd=root, timeout=10, capture_output=True)
                assert check.returncode, flags
            for extra in [
                dict(risk_chars=499),
                dict(risk_chars=24001),
                dict(risk_since=0),
                dict(risk_chars=500, risk_since=-1),
                *[
                    dict(risk_chars=500, **{key: value})
                    for key, value in [
                        ("id", 1),
                        ("brief_chars", 500),
                        ("stats", True),
                        ("timeline", True),
                        ("budget", True),
                        ("critical_path", True),
                        ("before", "0"),
                    ]
                ],
            ]:
                assert c.call_tool_raw("team_status", dict(P, **extra)).get("isError"), extra

            with local_board(exe, root) as port:
                path = f"/api/processes?project={PROJECT}"
                code, question, _ = post_json(
                    port,
                    path,
                    dict(action="ask", task=1, question="private question", assignee="Editor", choices=[]),
                )
                assert code == 200
                snapshot = data.read_bytes()
                ref = c.call_tool("team_status", dict(P, risk_chars=6000))
                expected = {
                    (1, "blocked"),
                    (1, "question"),
                    (2, "dependencies"),
                    (3, "review"),
                    (4, "wait_resource"),
                    (5, "help"),
                }
                assert facts(ref) == expected, ref
                assert ref["counts"]["affected"] == 5 and not ref["omitted"]
                assert ref["ids"] == list(dict.fromkeys(f["id"] for f in ref["items"]))
                for draft in (
                    ref,
                    json.loads(cli(*team_cmd, "--risks", "--max-chars", "6000", "--json")),
                    http(port, "risk_chars=6000"),
                ):
                    assert draft["trusted"] is False and "private" not in json.dumps(draft)
                    assert draft["items"] == ref["items"] and draft["counts"] == ref["counts"]
                    assert draft["chars"] == len(draft["text"]) <= 6000 and draft["since"] is None
                    assert all(f["source"] in draft["text"] for f in draft["items"])
                assert "Editor" in cli(*team_cmd, "--risks").decode("utf-8")
                short = a.call_tool("team_status", dict(P, risk_chars=500))
                assert short["omitted"] > 0 and short["truncated"] and short["chars"] <= 500
                assert "Пропущено" in short["text"]
                queue = b.call_tool("team_status", P)
                assert snapshot == data.read_bytes()

                if board:
                    print(f"Open http://127.0.0.1:{port}/?project={PROJECT}&view=team", flush=True)
                    input("Press Enter after running probe_risks_board.js. ")
                code, _, _ = post_json(
                    port, path, dict(action="answer", decision=question["id"], actor="Editor", text="OK")
                )
                assert code == 200
                cli("task", "update", PROJECT, "1", "--status", "completed")
                act(a, "a", "wait", id=4, attempt=1, reason="resume")
                since = ref["as_of"]
                for changed in [
                    b.call_tool("team_status", dict(P, risk_chars=2000, risk_since=since)),
                    json.loads(cli(*team_cmd, "--risks", "--since", str(since), "--json")),
                    http(port, f"risk_chars=2000&risk_since={since}"),
                ]:
                    assert changed["since"] == since and changed["counts"]["affected"] == 2
                    # The inclusive second can also contain pre-snapshot take events.
                    assert {(3, "review"), (5, "help"), (1, "transition")} <= facts(changed), changed
                    assert all(kind == "transition" or ident in (3, 5) for ident, kind in facts(changed))
                    assert changed["counts"]["changes"] >= 1
                assert not c.call_tool("task_get", dict(P, id=1))["human_accepted"]
                print(
                    f"Risks OK: 20 tasks, 6 facts on 5 tasks, 2 still affected after changes. "
                    f"Compact JSON bytes: queue {size(queue)}, draft {size(ref)} (different content)."
                )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, default=Path(os.getenv("TASKCRAFT_TEST_EXE", DEFAULT_EXE)))
    parser.add_argument("--board", action="store_true", help="Pause on the disposable browser fixture")
    args = parser.parse_args()
    run(args.exe.resolve(), args.board)
