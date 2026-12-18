"""Offline workspace acceptance check with two live MCP clients, CLI and loopback HTTP."""
import argparse
import json
import os
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Barrier
from unittest.mock import patch

from board_fixture import local_board
from probe_coordination import DEFAULT_EXE, P, PROJECT, connected, register, work
from probe_ui import http, json_body, post_json


def get(port, path):
    status, _, body = http("GET", path, port)
    assert status == 200, (path, status, body[:300])
    return json_body(body)


def post(port, path, payload, expected=200):
    status, value, _ = post_json(port, path, payload)
    assert status == expected, (path, status, value)
    return value


def personal(task, action, **fields):
    seen = {f"expected_{key}": task[key] for key in ("owner", "status", "updated_at", "result")}
    return dict(seen, action=action, **fields)


def check_primary(port, cli, clients, name):
    assert cli("project", "primary") == (name or "(none)")
    view = get(port, "/api/workspace")
    assert view["primary"] == name, view
    assert all("tasks" not in p for p in view["projects"])
    assert [p["name"] for p in view["projects"] if p["primary"]] == ([name] if name else [])
    for client in clients:
        assert client.call_tool("project_list", {"overview": True}) == view
        legacy = client.call_tool("project_list", {})
        assert legacy == [{k: p[k] for k in ("name", "created_at")} for p in view["projects"]]
        assert client.call_tool("project_list", {"overview": False}) == legacy
        omitted = client.request("tools/call", {"name": "project_list"})
        assert json.loads(omitted["content"][0]["text"]) == legacy


def race(port, agent, observer, child):
    """Only this child is pending. A losing worker must get a normal idle response."""
    path = f"/api/tasks/{child['id']}/personal?project={PROJECT}"
    start = Barrier(2)

    def pickup():
        start.wait(timeout=5)
        return agent.call_tool("agent_work", work("worker", "take"))

    with ThreadPoolExecutor(1) as pool:
        future = pool.submit(pickup)
        start.wait(timeout=5)
        status, response, _ = post_json(port, path, personal(child, "take"))
        receipt = future.result()
    card = observer.call_tool("task_get", dict(P, id=child["id"]))
    assert card["status"] == "in_progress" and card["parent"] == 1
    if receipt is None:
        assert status == 200 and response == card and card["owner"] == "Я"
        assert not any(card[k] for k in ("claimed_by", "claimed_at", "lease_until"))
        assert agent.call_tool("agent_work", work("worker", "take")) is None
        return "person"
    assert status == 409 and receipt["id"] == child["id"], (status, response, receipt)
    assert card["claimed_by"] == "worker" and card["owner"] is None
    assert card["claimed_at"] and receipt["lease_until"] == card["lease_until"]
    agent.call_tool("agent_work", work("worker", "finish", id=card["id"],
                                       attempt=receipt["attempt"], result="Проверено"))
    return "agent"


def protected_lease(port, agent, observer):
    """The owner label alone cannot turn an agent's work into personal work."""
    task = observer.call_tool("task_create", dict(P, subject="Проверка расчёта", owner="Я"))
    key = dict(P, id=task["id"])
    path = f"/api/tasks/{task['id']}/personal?project={PROJECT}"
    receipt = agent.call_tool("agent_work", work("worker", "take", id=task["id"], any_owner=True))
    held = observer.call_tool("task_get", key)
    assert held["owner"] == "Я" and held["claimed_by"] == "worker" and held["lease_until"]
    post(port, path, personal(held, "finish", result="Неверная запись"), 409)
    assert observer.call_tool("task_get", key) == held
    agent.call_tool("agent_work", work("worker", "finish", id=task["id"],
                                       attempt=receipt["attempt"], result="Расчёт проверен"))
    done = observer.call_tool("task_get", key)
    assert done["result"] == "Расчёт проверен" and done["claimed_by"] is None
    post(port, path, personal(done, "reopen"), 409)
    assert observer.call_tool("task_get", key) == done


def probe(exe, root, board=None):
    data = root / "projects"
    data.mkdir()

    def cli(*args, fails=False):
        result = subprocess.run([exe, "--data-dir", data, *args], cwd=root,
                                capture_output=True, encoding="utf-8", timeout=15)
        assert (result.returncode != 0) == fails, (args, result.returncode, result.stderr)
        return (result.stderr if fails else result.stdout).strip()

    if board:
        if board == "sample":
            cli("project", "create", "Витрина", "--primary")
            for name in ("Редакция", "Приложение", *(f"Архив {n}" for n in range(1, 9))):
                cli("project", "create", name, "--separate")
                state = "completed" if name.startswith("Архив") else "pending"
                cli("task", "create", name, "Проверить текст", "--status", state)
            cli("task", "create", "Витрина", "Подготовить каталог", "--status", "in_progress", "--owner", "Я")
            cli("task", "create", "Витрина", "Проверить наличие", "--parent", "1")
        with local_board(exe, root) as port:
            print(f"http://127.0.0.1:{port}/?probe=workspace-{board}", flush=True)
            input("Press Enter after running the browser probe. ")
        return

    with connected(exe, data) as a, connected(exe, data) as b, local_board(exe, root) as port:
        assert a.proc.pid != b.proc.pid
        # A legacy workspace has no implicit primary, even with one project.
        post(port, "/api/projects", {"name": PROJECT, "first": True, "primary": False}, 201)
        post(port, "/api/projects", {"name": "another", "first": True, "primary": False}, 409)
        post(port, "/api/projects", {"name": "another", "first": True, "separate": True}, 400)
        assert not (data / "another").exists()
        check_primary(port, cli, (a, b), None)
        b.call_tool("project_create", {"name": "notes"})
        card = post(port, "/api/tasks", dict(P, subject="Макет", description="Личная заметка"))
        assert card["id"] == 1 and card["status"] == "backlog" and card["owner"] is None
        cli("task", "create", "notes", "Справка")
        other = b.call_tool("task_get", {"project": "notes", "id": 1})
        assert other["subject"] == "Справка"
        assert "ambiguous" in cli("task", "get", "1", fails=True)
        assert {p["name"]: p["task_count"] for p in get(port, "/api/projects")} == {PROJECT: 1, "notes": 1}

        cli("project", "primary", PROJECT)
        check_primary(port, cli, (a, b), PROJECT)
        assert "Макет" in cli("task", "get", "1")
        assert "Справка" in cli("task", "get", "notes", "1")
        tools = a.request("tools/list", {})["tools"]
        create = next(t for t in tools if t["name"] == "project_create")
        assert not {"separate", "primary"} & create["inputSchema"]["properties"].keys()
        for client, name in ((a, "analysis"), (b, "development")):
            error = client.call_tool_raw("project_create", {"name": name})
            assert error.get("isError") and PROJECT in error["content"][0]["text"], error
        assert PROJECT in cli("project", "create", "stage", fails=True)
        post(port, "/api/projects", {"name": "stage"}, 409)
        post(port, "/api/projects", {"name": "stage", "force": True}, 400)
        post(port, "/api/projects", {"name": "stage", "separate": True, "primary": True}, 409)
        assert not any((data / n).exists() for n in ("analysis", "development", "stage"))
        post(port, "/api/projects", {"name": "design", "separate": True}, 201)
        cli("project", "create", "reports", "--separate")
        check_primary(port, cli, (a, b), PROJECT)

        post(port, "/api/workspace", {"primary": "notes"}, 400)
        post(port, "/api/workspace", {"primary": "notes", "expected": PROJECT})
        post(port, "/api/workspace", {"primary": "design", "expected": PROJECT}, 409)
        check_primary(port, cli, (a, b), "notes")
        assert "Справка" in cli("task", "get", "1")
        assert "Макет" in cli("task", "get", PROJECT, "1")
        denied = b.call_tool_raw("project_create", {"name": "independent"})
        assert denied.get("isError") and "notes" in denied["content"][0]["text"], denied
        cli("task", "update", "1", "--description", "Правка справки")
        other = b.call_tool("task_get", {"project": "notes", "id": 1})
        assert other["description"] == "Правка справки" and a.call_tool("task_get", dict(P, id=1)) == card

        # An explicit project still addresses the original card, even after the switch.
        path = f"/api/tasks/1/personal?project={PROJECT}"
        post(port, path, personal(card, "take", human_accepted=True), 400)
        active = post(port, path, personal(card, "take"))
        assert active["status"] == "in_progress" and active["owner"] == "Я"
        assert not any(active[k] for k in ("claimed_by", "claimed_at", "lease_until"))
        post(port, path, personal(card, "take"), 409)
        # A concurrent edit can land in the same timestamp second. Exercise the
        # result comparison even when this particular run crosses a second boundary.
        draft = b.call_tool("task_update", dict(P, id=1, result="Первый эскиз"))
        stale = personal(active, "finish", result="Не сохранять")
        stale["expected_updated_at"] = draft["updated_at"]
        post(port, path, stale, 409)
        assert a.call_tool("task_get", dict(P, id=1)) == draft
        result = "Согласовано\nЁлка и шрифт"
        done = post(port, path, personal(draft, "finish", result=result))
        assert done["status"] == "completed" and not done["human_accepted"]
        assert b.call_tool("task_get", dict(P, id=1))["result"] == result
        assert "Ёлка и шрифт" in cli("task", "get", PROJECT, "1")
        accepted = post(port, f"/api/tasks/1/accept?project={PROJECT}", {"accepted": True})
        assert accepted["human_accepted"]
        reopened = post(port, path, personal(accepted, "reopen"))
        assert reopened["status"] == "in_progress" and not reopened["human_accepted"]
        assert post(port, path, personal(reopened, "finish"))["result"] == result
        assert a.call_tool("task_get", {"project": "notes", "id": 1}) == other

        # A new stage belongs under the existing task, without turning it into a dependency.
        child = b.call_tool("task_create", dict(P, subject="Проверка", parent=1))
        assert child["parent"] == 1 and child["blocked_by"] == []
        view = get(port, "/api/workspace?tasks=1")
        projects = {p["name"]: p for p in view["projects"]}
        assert set(projects) == {PROJECT, "notes", "design", "reports"}
        assert projects[PROJECT]["open_count"] == 1 and projects[PROJECT]["task_count"] == 2
        assert projects[PROJECT]["tasks"][1]["parent"] == 1
        assert projects["notes"]["tasks"][0]["subject"] == other["subject"]
        for p in projects.values():
            assert all(not {"description", "result", "attachments"} & t.keys() for t in p["tasks"])
        register(a, "worker", ["developer"])
        winner = race(port, a, b, child)
        protected_lease(port, a, b)

        cli("project", "primary", "--clear")
        check_primary(port, cli, (a, b), None)
        assert "ambiguous" in cli("task", "get", "1", fails=True)
        assert b.call_tool("project_create", {"name": "independent"})["name"] == "independent"
        # A damaged preference cannot make the root look empty or authorize new boards.
        settings = data / ".taskcraft-workspace.json"
        settings.write_text("{", encoding="utf-8")
        broken = get(port, "/api/workspace")
        assert broken["settings_error"] == "invalid" and broken["primary"] is None
        assert len(broken["projects"]) == 5 and a.call_tool("project_list", {"overview": True}) == broken
        assert PROJECT in cli("project", "list")
        assert "Invalid workspace settings" in cli("task", "get", "1", fails=True)
        assert "Макет" in cli("task", "get", PROJECT, "1")
        post(port, "/api/projects", {"name": "extra", "separate": True}, 409)
        assert b.call_tool_raw("project_create", {"name": "wrong"}).get("isError")
        cli("project", "primary", "--clear")
        assert [p.read_bytes() for p in data.glob(".taskcraft-workspace.json.*.bak")] == [b"{"]
        settings.write_text('{"primary":"missing"}', encoding="utf-8")
        stale = b.call_tool("project_list", {"overview": True})
        assert stale["primary"] == "missing" and not any(p["primary"] for p in stale["projects"])
        assert "unavailable" in cli("task", "get", "1", fails=True)
        post(port, "/api/workspace", {"primary": PROJECT, "expected": "missing"})
        check_primary(port, cli, (a, b), PROJECT)
    print(f"PASS workspace: 2 MCP processes, CLI, HTTP, primary policy, personal result, race winner={winner}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--board", choices=["empty", "sample"], help="Serve disposable data for the browser probes")
    parser.add_argument("--exe", type=Path, default=Path(os.getenv("TASKCRAFT_TEST_EXE", DEFAULT_EXE)))
    args = parser.parse_args()
    binary = args.exe.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="workspace-probe-") as directory:
        root = Path(directory)
        env = {k: os.environ[k] for k in ("SystemRoot", "SYSTEMROOT", "PATH") if k in os.environ}
        env.update(TEMP=directory, TMP=directory, TMPDIR=directory, NO_PROXY="127.0.0.1",
                   TASKCRAFT_DATA_DIR=str(root / "projects"), TASKCRAFT_LOCAL_DIR=str(root / "local"))
        with patch.dict(os.environ, env, clear=True):
            probe(binary, root, args.board)
