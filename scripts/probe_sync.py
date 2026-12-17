"""Check agent_sync over independent stdio processes in a disposable project."""
import argparse
import json
import os
import subprocess
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path

from probe_coordination import DEFAULT_EXE, P, PROJECT, connected, create, register, work, worker


def seed(a, b, c):
    a.call_tool("project_create", {"name": PROJECT})
    for client, name in zip((a, b, c), "abc"):
        register(client, name, ["developer"])
    for title in ("Проверить округление", "Рассчитать скидку", "Обновить отчёт"):
        create(a, title)


def claims(a, b):
    for i, (client, name, plan) in enumerate(((a, "a", "Сверяю округление"),
                                             (b, "b", "Предыдущий план")), 1):
        client.call_tool("agent_work", work(name, "take", id=i, lease_ttl=3600))
        client.call_tool("agent_work", work(name, "intent", id=i, attempt=1, summary=plan))
    a.call_tool("agent_work", work("a", "wait", id=1, attempt=1, reason="external"))

    b.call_tool("agent_deregister", dict(P, agent_id="b", session_id="s-b"))
    register(b, "b", ["developer"], session="new-b")


def board(exe, root, port, a, b, c):
    claims(a, b)
    c.call_tool("agent_register", dict(P, agent_id="d", session_id="s-d",
                                      roles=["developer"], lease_ttl=1))
    time.sleep(1.2)
    status = c.call_tool("agent_sync", worker("c"))
    assert status["next"]["id"] == 3 and status["counts"]["registrations"]["expired"] == 1
    queue = c.call_tool("team_status", P)["queue"]
    assert queue[0]["wait_reason"] == "wait_external" and queue[1]["session_binding"] == "replaced"
    with subprocess.Popen([exe, "--data-dir", root, "ui", "--port", str(port)]) as server:
        try:
            input("Press Enter to stop the temporary board.\n")
        finally:
            server.terminate()


def snapshot(root):
    return {p.relative_to(root): (p.stat().st_mtime_ns, p.read_bytes())
            for p in root.rglob("*") if p.is_file()}


def probe(exe, root, connect, a, b, c):
    # Each process asks independently, before any assignment.
    pages = [client.call_tool("agent_sync", worker(name))
             for client, name in zip((a, b, c), "abc")]
    assert {page["next"]["id"] for page in pages} == {1, 2, 3}
    assert all(not page["held"] and len(page["suggestions"]) == 3 for page in pages)
    claims(a, b)
    for i in range(4, 13):
        create(c, f"Проверить расчёт за месяц {i}")
    for task, recipient in ((2, "a"), (3, "a"), (4, "a"), (5, "c")):
        b.call_tool("task_comment_add", dict(P, id=task, author="b", role="developer",
                                            text=f"Проверь расчёт по задаче {task}", recipient=recipient))
    before = snapshot(root.parent)
    assert b.call_tool_raw("agent_sync", worker("b"))["isError"]
    replacement = b.call_tool("agent_sync", dict(worker("b"), session="new-b"))
    assert not replacement["held"] and replacement["next"] is None
    assert replacement["inbox"]["unread"] == 0
    assert c.call_tool("agent_sync", worker("c"))["next"]["id"] == 3

    # Count complete UTF-8 JSON-RPC response lines, including framing and newline.
    start = len(a.raw_lines)
    team = a.call_tool("team_status", P)
    inbox = a.call_tool("agent_inbox", worker("a"))
    middle = len(a.raw_lines)
    page = a.call_tool("agent_sync", worker("a"))
    end = len(a.raw_lines)
    assert middle - start == 2 and end - middle == 1
    assert len(team["queue"]) == 12 and team["queue"][1]["session_binding"] == "replaced"
    assert {i["task_id"] for i in inbox["items"]} == {2, 3, 4}
    assert page["inbox"] == inbox and page["held"][0]["id"] == 1
    messages = {i["task_id"]: i["text"] for i in page["inbox"]["items"]}
    assert messages[4] == "Проверь расчёт по задаче 4" and not messages[4].isascii()
    assert any(row["subject"] == "Проверить расчёт за месяц 4" for row in team["queue"])
    assert any(row.get("wait_reason") == "wait_external" for row in page["attention"])
    assert page["counts"]["busy"] == 2 and page["counts"]["idle"] == 1
    assert not page["truncated"] and not page["partial"]
    assert page["suggestions"] == [{"agent": "c", "action": "agent_work", "id": 3}]
    for secret in ("s-a", "s-b", "s-c", "new-b"):
        assert secret.encode() not in b"".join(a.raw_lines[start:end])
    sizes = {"team_status+agent_inbox": sum(map(len, a.raw_lines[start:middle])),
             "agent_sync": len(a.raw_lines[middle])}
    assert sizes["agent_sync"] < sizes["team_status+agent_inbox"]

    def stable(result):
        return {k: v for k, v in result.items() if k != "as_of"}

    assert stable(a.call_tool("agent_sync", worker("a"))) == stable(page)
    a.proc.kill()
    a.proc.wait(timeout=5)
    a = connect()
    assert stable(a.call_tool("agent_sync", worker("a"))) == stable(page)
    cli = subprocess.check_output([exe, "--data-dir", root, "agent", "sync", PROJECT,
                                   "--agent", "a", "--session", "s-a"])
    assert stable(json.loads(cli)) == stable(page)
    small = a.call_tool("agent_sync", dict(worker("a"), limit=1))
    assert small["truncated"] and len(small["inbox"]["items"]) == 1
    assert small["inbox"]["unread"] == 3 and snapshot(root.parent) == before
    first = small["inbox"]["items"][0]
    ack = {key: first[key] for key in ("task_id", "comment_id")}
    remaining = a.call_tool("agent_inbox", dict(worker("a"), ack=[ack]))
    assert remaining["unread"] == 2 and a.call_tool("agent_sync", worker("a"))["inbox"] == remaining
    # Outside the measurement, only the nested dependency list exceeds the limit.
    c.call_tool("task_create", dict(P, subject="Свести итоги", status="pending",
                                    work_type="development", blocked_by=[1, 2, 3, 4]))
    cut = a.call_tool("agent_sync", worker("a"))
    dependencies = next(row for row in cut["attention"] if row["reason"] == "dependencies")
    assert dependencies["blockers"] == [1, 2, 3] and dependencies["blocker_count"] == 4
    assert cut["truncated"] and not a.call_tool("agent_sync", dict(worker("a"), limit=4))["truncated"]
    print(json.dumps({"tasks": 12, "registrations": 3, "unread_for_a": 3,
                      "calls": [2, 1], "response_bytes": sizes}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, default=Path(DEFAULT_EXE))
    parser.add_argument("--board", type=int, help="Serve the isolated fixture until Enter")
    args = parser.parse_args()
    if args.board is not None and (args.board == 7878 or not 1024 <= args.board <= 65535):
        parser.error("choose a free test port other than 7878")
    with tempfile.TemporaryDirectory(prefix="taskcraft-sync-") as directory, ExitStack() as stack:
        root = Path(directory) / "team"
        os.environ["TASKCRAFT_LOCAL_DIR"] = str(Path(directory) / "local")
        exe = args.exe.resolve()

        def connect():
            return stack.enter_context(connected(exe, root))

        clients = [connect() for _ in range(3)]
        seed(*clients)
        if args.board is not None:
            board(exe, root, args.board, *clients)
        else:
            probe(exe, root, connect, *clients)
