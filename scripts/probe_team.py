"""Two independent stdio clients, one project, no provider accounts or live data."""
import argparse
import json
import os
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Barrier

if __package__:
    from .probe_mcp import DEFAULT_EXE, McpStdioClient
else:
    from probe_mcp import DEFAULT_EXE, McpStdioClient


def fixture_env(root):
    """Keep registrations, user settings and child processes inside the disposable fixture."""
    data = Path(root).resolve()
    home = data / ".probe-home"
    home.mkdir(parents=True, exist_ok=True)
    env = {key: os.environ[key] for key in ("SystemRoot", "SYSTEMROOT", "PATH") if key in os.environ}
    env.update(TASKCRAFT_DATA_DIR=str(data), TASKCRAFT_LOCAL_DIR=str(home / "local"),
               HOME=str(home), USERPROFILE=str(home), TEMP=str(home), TMP=str(home), TMPDIR=str(home))
    return env


def recovery_fixture(exe, root):
    """Prepare a fresh, isolated board before starting the server."""
    project = "recovery-probe"
    exe, root = Path(exe).resolve(), Path(root).resolve()
    # Explicit session IDs still cause the CLI to remember local registrations.
    env = fixture_env(root)

    def cli(*args):
        subprocess.check_output([exe, "--data-dir", root, *args], env=env, cwd=root)

    cli("project", "create", project)
    for who, role in [("old", "analyst"), ("next", "analyst"), ("dev", "developer")]:
        cli("agent", "register", project, "--agent-id", who, "--session-id", "test-" + who,
            "--role", role, "--lease-ttl", "3600")
    for title, owner in [
        ("Сверить оплату за гостевой доступ", ["--owner", "old"]),
        ("Уточнить правила оплаты", []),
        ("Проверить срок договора", []),
    ]:
        cli("task", "create", project, title, "--work-type", "analysis", "--status", "pending", *owner)
    cli("task", "create", project, "Условия гостевого доступа",
        "--description", "До трёх гостей входят в подписку", "--status", "completed")
    cli("task", "sources", project, "1", "--add", "4", "--source", "description", "--focus", "гостей")
    worker = ["agent", "work", project, "--agent", "old", "--session", "test-old"]
    for task in ["1", "2", "3"]:
        cli(*worker, "take", "--id", task, "--lease-ttl", "3600")
    cli(*worker, "checkpoint", "--id", "1", "--attempt", "1", "--note", "Сверены договоры <aside>")
    cli("agent", "deregister", project, "--agent-id", "old", "--session-id", "test-old")
    # Expire only 1 and 2. Task 3 has lost contact but its lease is still valid.
    path = Path(root) / project / "tasks.json"
    data = json.loads(path.read_text(encoding="utf-8"))
    for task in data["tasks"]:
        if task["id"] in (1, 2):
            task["lease_until"] = "2001-01-01T00:00:00Z"
    path.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")


def probe(exe, root):
    exe, root = str(Path(exe).resolve()), str(Path(root).resolve())
    env = fixture_env(root)

    def cli(*args):
        return subprocess.check_output([exe, "--data-dir", root, *args], env=env, cwd=root).decode("utf-8")

    def connect():
        client = McpStdioClient(exe, root, cwd=root, env=env)
        client.request("initialize", {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "taskcraft-team-probe", "version": "1"},
        })
        client.notify("notifications/initialized")
        return client

    cli("project", "create", "lab")
    cli("task", "create", "lab", "Изучить тариф", "--work-type", "analysis")
    cli("task", "create", "lab", "Внедрить расчёт", "--work-type", "development", "--blocked-by", "1")
    cli("task", "comment", "add", "lab", "1", "--author", "Лид", "--role", "leader", "--text", "Проверить бюджет")
    file = Path(root) / "notes.md"
    file.write_text("x" * 5500 + " Гостевой доступ бесплатный", encoding="utf-8")
    cli("task", "attach", "lab", "1", "--file", str(file), "--text", str(file))
    cli("task", "create", "lab", "Условия для гостей", "--status", "completed",
        "--description", "Не учитываем до пяти посетителей в месяц.")
    clients = [connect(), connect()]
    try:
        def work(index, operation, **kwargs):
            return {"project": "lab", "agent": f"worker-{index}", "session": f"s-{index}",
                    "action": {"operation": operation, **kwargs}}

        for i, client in enumerate(clients):
            client.call_tool("agent_register", {
                "project": "lab", "agent_id": f"worker-{i}", "session_id": f"s-{i}",
                "roles": ["analyst", "developer", "designer", "tester"],
            })
        first, second = clients
        schemas = {tool["name"]: tool["inputSchema"] for tool in first.request("tools/list")["tools"]}
        assert {"query", "source", "work_type", "offset", "research"} <= schemas["task_search"]["properties"].keys()
        research = first.call_tool("task_search", {"project": "lab", "research": True})
        assert research["total"] == 1 and research["hits"][0]["research_reason"]
        page = first.call_tool("task_search", {"project": "lab", "query": '"гостевой доступ"', "source": "attachment"})
        assert page["hits"][0]["id"] == 1 and page["total"] == 1
        assert "Гостевой доступ" in page["hits"][0]["matches"][0]["text"]
        by_role = first.call_tool("task_search", {"project": "lab", "work_type": "analysis"})
        assert by_role["total"] == 1
        assert first.call_tool("task_search", {"project": "lab", "query": "тариф бюджет"})["total"] == 1
        picks = [{"id": 1, "source": "attachment", "focus": "бесплатный"}, {"id": 3, "focus": "пяти"}]
        selected = first.call_tool("task_context", {"project": "lab", "id": 1, "picks": picks, "max_chars": 1200})
        assert selected["ids"] == [1, 3] and selected["chars"] <= 1200
        assert "Гостевой доступ бесплатный" in selected["text"] and "пяти посетителей" in selected["text"]
        assert selected == json.loads(cli("task", "context", "lab", "1", "--pick", "1/attachment=бесплатный",
                                          "--pick", "3=пяти", "--max-chars", "1200", "--json"))
        assert first.call_tool_raw("agent_work", work(0, "take", id=2))["isError"]
        gate = Barrier(2)

        def compete(i):
            gate.wait()
            return clients[i].call_tool("agent_work", work(i, "take"))

        with ThreadPoolExecutor(2) as pool:
            receipts = list(pool.map(compete, range(2)))
        assert receipts.count(None) == 1, receipts
        winner = 1 - receipts.index(None)
        other = 1 - winner
        assert receipts[winner]["id"] == 1 and receipts[winner]["attempt"] == 1
        key = {"id": 1, "attempt": 1}
        assert "stats" in schemas["team_status"]["properties"]
        event = work(winner, "usage", **key, event_id="probe-1", input_tokens=24,
                     output_tokens=7, cost_microusd=3100, duration_ms=270)
        first.call_tool("agent_work", event)
        first.call_tool("agent_work", event)
        metrics = second.call_tool("team_status", {"project": "lab", "stats": True})["totals"]
        assert metrics["calls"] == 1 and metrics["input_tokens"] == 24 and metrics["cost_microusd"] == 3100
        assert second.call_tool_raw("team_status", {"project": "lab", "stats": True, "id": 1})["isError"]
        link = {"project": "lab", "id": 1, "add": [{"id": 3, "note": "Сверить порог", "focus": "пяти"}]}
        assert first.call_tool_raw("task_sources", link)["isError"]
        holder = {"agent": f"worker-{winner}", "session": f"s-{winner}", "attempt": 1}
        saved = clients[winner].call_tool("task_sources", {**link, "worker": holder})
        assert saved["revision"] == 1 and saved["items"][0]["id"] == 3, saved
        assert saved == json.loads(cli("task", "sources", "lab", "1"))
        clients[winner].call_tool("agent_work", work(winner, "checkpoint", note="Опросили 16 команд", **key))
        clients[winner].call_tool("agent_work", work(winner, "handoff", to="design",
                                                          summary="Тариф по числу мест. Сделать макет.", **key))
        received = clients[other].call_tool("agent_work", work(other, "take", context_chars=1800))
        assert received["attempt"] == 2 and received["work_type"] == "design"
        assert "context" not in receipts[winner]
        before = (Path(root) / "lab/tasks.json").read_bytes()
        late = clients[winner].call_tool_raw("agent_work", work(winner, "finish", result="late", **key))
        assert late["isError"] and (Path(root) / "lab/tasks.json").read_bytes() == before
        assert first.call_tool_raw("task_sources", {
            "project": "lab", "id": 1, "remove": [3], "worker": holder
        })["isError"]
        assert (Path(root) / "lab/tasks.json").read_bytes() == before
        assert first.call_tool_raw("task_update", {"project": "lab", "id": 1, "result": "bypass"})["isError"]
        brief = clients[other].call_tool("task_context", {"project": "lab", "id": 1, "max_chars": 1800})
        assert brief == received["context"], received
        again = json.loads(cli("agent", "work", "lab", "--agent", f"worker-{other}",
                               "--session", f"s-{other}", "take", "--id", "1", "--context-chars", "1800"))
        assert again == received
        history = clients[other].call_tool("team_status", {"project": "lab", "id": 1})
        assert history == json.loads(cli("agent", "team", "lab", "--id", "1"))
        active, passed = history["attempts"]
        assert active["state"] == "working" and active["attempt"] == 2
        assert passed["state"] == "handoff" and passed["to"] == "design"
        assert "Опросили" in passed["notes"][0] and "Сделать макет" in passed["notes"][1]
        assert "session" not in json.dumps(history)
        assert brief["chars"] <= 1800 and brief["truncated"]
        assert "Сделать макет" in brief["text"] and "Опросили" in brief["text"], brief
        assert "Сверить порог" in brief["text"] and "пяти посетителей" in brief["text"]
        assert brief["sources"] == saved
        assert "s-0" not in brief["text"] and "s-1" not in brief["text"]
        assert json.loads(cli("task", "context", "lab", "1", "--max-chars", "1800", "--json")) == brief
        first.call_tool("agent_work", work(other, "finish", id=1, attempt=2, result="Макет принят к разработке"))
        page = first.call_tool("task_search", {"project": "lab", "query": "мест", "source": "handoff"})
        assert page["total"] == 1 and page["hits"][0]["status"] == "completed"
        status = first.call_tool("team_status", {"project": "lab"})
        assert len(status["queue"]) == 1 and status["queue"][0]["reason"] == "ready"
        assert "session" not in json.dumps(status)
        assert "Макет принят" in cli("task", "context", "lab", "2")
        summary = first.call_tool("team_status", {"project": "lab", "brief_chars": 2000})
        assert summary == json.loads(cli("agent", "team", "lab", "--brief", "--max-chars", "2000", "--json"))
        assert summary["text"] == cli("agent", "team", "lab", "--brief", "--max-chars", "2000").strip()
        assert summary["counts"]["completed"] >= 1 and "Макет принят" in summary["text"]
        assert summary["chars"] == len(summary["text"]) <= 2000
        assert first.call_tool_raw("team_status", {"project": "lab", "id": 1, "brief_chars": 2000})["isError"]
        assert first.call_tool_raw("team_status", {"project": "lab", "brief_chars": 499})["isError"]
        added = json.loads(cli("task", "sources", "lab", "2", "--add", "1", "--focus", "бесплатный"))
        assert added["items"][0]["focus"] == "бесплатный"
        assert "Гостевой доступ бесплатный" in first.call_tool("task_context", {"project": "lab", "id": 2})["text"]
        assert not json.loads(cli("task", "sources", "lab", "2", "--remove", "1"))["items"]
        # A regular handoff can reach testing without a verified candidate. The
        # CLI should explain that distinction before launching a local command.
        first.call_tool("agent_work", work(0, "take", id=2))
        first.call_tool("agent_work", work(0, "handoff", id=2, attempt=1, to="testing", summary="Check rev"))
        testing = clients[1].call_tool("agent_work", work(1, "take", id=2))
        assert testing["attempt"] == 2
        before = (Path(root) / "lab/tasks.json").read_bytes()
        marker = Path(root) / "ran-check"
        rejected = subprocess.run([
            exe, "--data-dir", root, "task", "run-check", "--project", "lab", "2",
            "--agent", "worker-1", "--session", "s-1", "--attempt", "2", "--revision", "rev",
            "--", sys.executable, "-c", "import pathlib,sys; pathlib.Path(sys.argv[1]).touch()", str(marker)
        ], capture_output=True, env=env, cwd=root)
        assert rejected.returncode and b"no verified workflow" in rejected.stderr, rejected.stderr
        assert not marker.exists() and (Path(root) / "lab/tasks.json").read_bytes() == before
        clients[1].call_tool("agent_work", work(1, "finish", id=2, attempt=2, result="Checked manually"))

        # The verified path still captures an independent tester's stdout.
        cli("task", "create", "lab", "Проверка расчёта", "--status", "pending")
        flow = ["task", "workflow", "--project", "lab", "4"]
        cli(*flow, "start", "--expected", "ok")
        cli("task", "claim", "lab", "4", "--agent", "worker-0", "--session-id", "s-0")
        first.call_tool("agent_work", work(0, "usage", id=4, attempt=1, event_id="dev", model="provider/coder"))
        cli(*flow, "submit", "--agent", "worker-0", "--session", "s-0", "--attempt", "1",
            "--revision", "rev", "--summary", "Ready")
        self_check = subprocess.run([
            exe, "--data-dir", root, "task", "claim", "lab", "4",
            "--agent", "worker-0", "--session-id", "s-0"
        ], capture_output=True, env=env, cwd=root)
        assert self_check.returncode and b"independent tester" in self_check.stderr, self_check.stderr
        cli("task", "claim", "lab", "4", "--agent", "worker-1", "--session-id", "s-1")
        second.call_tool("agent_work", work(1, "usage", id=4, attempt=2, event_id="qa", model="critic"))
        cli("task", "run-check", "--project", "lab", "4", "--agent", "worker-1", "--session", "s-1",
            "--attempt", "2", "--revision", "rev", "--", sys.executable, "-c", "print('ok')")
        tasks = json.loads((Path(root) / "lab/tasks.json").read_text(encoding="utf-8"))["tasks"]
        verified = next(t for t in tasks if t["id"] == 4)
        last = verified["workflow"]["attempts"][-1]
        assert verified["status"] == "completed" and last["captured_by_cli"]
        assert last["report"]["observed"].strip() == "ok" and last["report"]["exit_code"] == 0
        report = first.call_tool("team_status", {"project": "lab", "stats": True})
        assert report["review_pairs"] == [
            {"developer_model": "provider/coder", "tester_model": "critic", "passed": 1, "failed": 0}]
        assert any(m["model"] == "critic" and m["work_type"] == "testing" for m in report["models"])
        print("TEAM PROBE OK: retrieval, claim race, handoff, stale writes, context, dependency, run-check")
    finally:
        for client in clients:
            client.close_and_check_exit()


def main(argv=None):
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", default=os.getenv("TASKCRAFT_TEST_EXE", DEFAULT_EXE))
    parser.add_argument("--recovery-board", type=int, metavar="PORT",
                        help="Serve a temporary project for probe_recovery_board.js")
    args = parser.parse_args(argv)
    with tempfile.TemporaryDirectory(prefix="taskcraft-team-") as directory:
        exe = str(Path(args.exe).resolve())
        if args.recovery_board is None:
            probe(exe, directory)
        else:
            recovery_fixture(exe, directory)
            try:
                subprocess.run([exe, "--data-dir", directory, "ui", "--port", str(args.recovery_board)],
                               check=True, env=fixture_env(directory), cwd=directory)
            except KeyboardInterrupt:
                pass  # The board also receives Ctrl+C. Clean up the temporary project.


if __name__ == "__main__":
    main()
