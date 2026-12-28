"""Offline board manager acceptance checks. Use --board for the browser probe."""
import argparse
import json
import subprocess
import time
from http.client import HTTPConnection
from pathlib import Path

from board_fixture import local_board
from plan_review_fixture import workspace
from probe_coordination import DEFAULT_EXE, P, PROJECT, connected
from probe_dispatch import setup
from probe_workspace import post

ENDPOINT = f"/api/tasks/1/manager?project={PROJECT}"
ACTIVE = {"starting", "running", "stopping", "summarizing"}


def request(port, body=None, *, expected=200, path=None, origin=True, duplicate=None):
    conn = HTTPConnection("127.0.0.1", port, timeout=10)
    try:
        if body is None:
            conn.request("GET", path or f"/api/tasks?project={PROJECT}&attention=1")
        else:
            data = json.dumps(body).encode()
            conn.putrequest("POST", path or ENDPOINT)
            conn.putheader("Content-Type", "application/json")
            conn.putheader("Content-Length", str(len(data)))
            if origin:
                conn.putheader("Origin", f"http://127.0.0.1:{port}" if origin is True else origin)
            if duplicate:
                conn.putheader(duplicate, "ambiguous")
            conn.endheaders(data)
        response = conn.getresponse()
        result = json.loads(response.read())
        assert response.status == expected, (response.status, result)
        return result
    finally:
        conn.close()


def wait_until(read, timeout=20):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        value = read()
        if value:
            return value
        time.sleep(.08)
    raise AssertionError("Timed out waiting for the local fixture")


def terminal(port):
    def poll():
        run = request(port)["manager"]["run"]
        return run if run and run["phase"] not in ACTIVE else None
    return wait_until(poll)


def prepare(exe, root):
    """Use the ordinary board plan and queue APIs before authorizing any work."""
    with connected(exe, root / "projects") as admin:
        admin.call_tool("project_create", {"name": PROJECT})
        admin.call_tool("task_create", dict(P, subject="Проверить расчёт корзины", status="backlog"))
        with local_board(exe, root) as port:
            assert "manager" not in request(port)
            request(port, dict(action="preview"), expected=404)
            path = f"/api/tasks/1/plan?project={PROJECT}"
            plan = dict(text="- Сверить скидки в корзине\n- Подготовить расчёт\n- Проверить итог\n  После: 2\n- Макет корзины\n- Описать изменения")
            preview = post(port, path, plan)
            result = post(port, path, dict(plan, apply=preview["token"]))
            assert [r["id"] for r in result["rows"]] == [2, 3, 4, 5, 6]
            for i, kind in enumerate(("coordination", "analysis", "development", "testing", "design"), 1):
                post(port, f"/api/tasks/{i}/queue?project={PROJECT}",
                     dict(previous_status="backlog", previous_type="general", previous_owner=None,
                          work_type=kind, owner=None))
            verify = dict(text="- Сверить отчёт\n  Ожидается: 90", verify=True)
            preview = post(port, path, verify)
            post(port, path, dict(verify, apply=preview["token"]))
        admin.call_tool("task_create", dict(P, subject="Соседняя задача", work_type="development"))
        admin.call_tool("task_create", dict(P, subject="Проверить тег <img> в письме", parent=1))
        admin.call_tool("task_create", dict(P, subject="Вне допуска", parent=1, work_type="development"))

    return prepare_profiles(root, range(2, 10))


def prepare_profiles(root, ids, *, design=False):
    dispatch = setup(root, [])
    original = json.loads(dispatch.read_bytes())["profiles"]["codex-app-server"]
    profiles = {}
    roles = {"analysis": "analyst", "dev": "developer", "qa": "tester"}
    if design:
        roles["design"] = "designer"
    for key, role in roles.items():
        (root / key).mkdir()
        (root / key / "mode").write_text("ok")
        profiles[key] = dict(original, role=role, workdir=key)
    dispatch.write_text(json.dumps(dict(version=1, project=PROJECT, parent=1, manager="boss",
                                       tasks=list(ids), profiles=profiles)))
    (root / "mode").write_text("ok")
    config = root / "board.json"
    config.write_text(json.dumps(dict(version=1, dispatch_config=dispatch.name, model_config="models.json",
                                      workdir=".", timeout_secs=20, codex_bin=original["codex_bin"])))
    return config


def verify_api(exe, root, port):
    preview = dict(action="preview")
    before = request(port)["manager"]
    assert before == {"parent": 1, "agent_id": "boss", "run": None}
    for bad in (False, "http://localhost:" + str(port), "https://example.org"):
        request(port, preview, expected=403, origin=bad)
    for header in ("Origin", "Host", "Content-Type"):
        request(port, preview, expected=403, duplicate=header)
    for path in (ENDPOINT.replace("/1/", "/2/"), ENDPOINT.replace(PROJECT, "another")):
        request(port, preview, expected=404, path=path)
    for payload in [dict(preview, command="no"), dict(action="start", token="x", id=2),
                    dict(action="stop", run_id="x", workdir="no"), dict(action="run")]:
        request(port, payload, expected=400)
    request(port, dict(action="start", token="missing"), expected=409)
    proposal = request(port, preview)
    public = json.dumps(proposal)
    assert not any(key in public for key in ["workdir", "model_config", "codex_bin", "plan_hash", "fixture.cmd"])
    rows = {r["id"]: r for r in proposal["plan"]["steps"]}
    assert sorted(rows) == [2, 3, 4, 5, 6, 7, 9, 10], rows
    assert {i: r["profile"] for i, r in rows.items() if r["profile"]} == {2: "analysis", 3: "dev"}
    for i, reason in [(4, "зависимости"), (5, "профиля"), (6, "очереди"),
                      (7, "процесс проверки"), (9, "тип работы"), (10, "списка")]:
        assert reason in rows[i]["reason"], rows[i]
    stale = dict(action="start", token=proposal["token"])
    with connected(exe, root / "projects") as admin:
        admin.call_tool("task_update", dict(P, id=3, description="Changed after preview"))
    request(port, stale, expected=409)
    stale = dict(action="start", token=request(port, preview)["token"])
    models = root / "models.json"
    previous = models.read_bytes()
    models.write_bytes(previous.replace(b'"offline"', b'"altered"'))
    request(port, stale, expected=409)
    models.write_bytes(previous)
    replacement = request(port, preview)
    request(port, stale, expected=409)
    assert request(port)["manager"]["run"] is None and not list(root.rglob("launches"))
    start = dict(action="start", token=replacement["token"])
    args = [exe, "--data-dir", root / "projects", "agent", "dispatch", "--config", root / "dispatch.json"]
    with (root / "worker.log").open("wb") as log, subprocess.Popen(
            args, cwd=root, stdout=subprocess.DEVNULL, stderr=log) as worker:
        try:
            wait_until(lambda: b"dispatch worker ready" in (root / "worker.log").read_bytes())
            request(port, start, expected=409)
            assert request(port)["manager"]["run"] is None
        finally:
            if worker.poll() is None:
                worker.terminate()
                worker.wait(timeout=10)
    run = request(port, start)
    assert request(port, start)["run_id"] == run["run_id"]
    request(port, dict(action="stop", run_id="other"), expected=409)
    done = terminal(port)
    assert done["phase"] == "done" and done["summary"] == "result from fixture", done
    assert [s["state"] for s in done["steps"] if s["profile"]] == ["completed", "completed"]
    assert request(port, start) == done
    snapshot = request(port)
    assert "token" not in snapshot["manager"]["run"]
    assert [t["id"] for t in snapshot["tasks"] if t["status"] == "completed"] == [2, 3]
    assert snapshot["tasks"][0]["status"] == "pending"
    assert not any(t["human_accepted"] for t in snapshot["tasks"])
    assert sorted(p.parent.name for p in root.rglob("launches")) == sorted([root.name, "analysis", "dev"])
    assert all(p.read_text().splitlines() == ["ok"] for p in root.rglob("launches"))
    following = request(port, preview)
    assert [s["id"] for s in following["plan"]["steps"] if s["profile"]] == [4]
    print("PASS opt-in, exact origin, strict inputs, stale policy and task, scope, replay, plan and roles")


def verify_outcome(exe, root, port, mode, location="analysis"):
    work = root / location
    (work / "mode").write_text(mode)
    token = request(port, dict(action="preview"))["token"]
    run = request(port, dict(action="start", token=token))
    if mode == "gate":
        wait_until((work / "inflight").exists)
        with connected(exe, root / "projects") as admin:
            admin.call_tool("task_update", dict(P, id=3, description="Changed while step 2 was running"))
        (work / "continue").touch()
        done = terminal(port)
        assert done["phase"] == "needs_attention" and done["steps"][0]["state"] == "completed", done
        assert done["steps"][1]["state"] == "unavailable" and not (root / "dev" / "launches").exists()
    elif mode == "hang":
        wait_until((work / "inflight").exists)
        request(port, dict(action="preview"), expected=409)
        assert request(port, dict(action="start", token=token))["run_id"] == run["run_id"]
        request(port, dict(action="stop", run_id=run["run_id"]))
        done = terminal(port)
        assert done["phase"] == "stopped" and not done["summary"], done
        assert (work / "interrupted").exists()
        if location == "analysis":
            assert done["steps"][0]["state"] == "cancelled", done
            assert done["steps"][1]["state"] == "not_started", done
            assert not (root / "dev" / "launches").exists() and not (root / "launches").exists()
    else:
        done = terminal(port)
        assert done["phase"] == "needs_attention" and done["steps"][0]["state"] == mode, done
        assert done["steps"][1]["state"] == "completed" and done["summary"]
    snapshot = request(port)
    assert snapshot["tasks"][0]["status"] == "pending"
    assert not any(t["human_accepted"] or t["claimed_by"] for t in snapshot["tasks"])
    print("PASS", mode, "during", "worker" if location == "analysis" else "manager")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=Path(DEFAULT_EXE))
    boards = parser.add_mutually_exclusive_group()
    boards.add_argument("--board", action="store_true")
    boards.add_argument("--chain-board", action="store_true")
    args = parser.parse_args()
    exe = args.exe.resolve(strict=True)
    with workspace() as root:
        config = prepare(exe, root)
        with local_board(exe, root, manager_config=config) as port:
            if args.board or args.chain_board:
                if args.board:
                    # The second confirmed run only has QA. Keep it open for Stop.
                    (root / "mode").write_text("board-demo")
                    (root / "qa" / "mode").write_text("hang")
                else:
                    (root / "mode").write_text("chain-demo")
                name = "board-manager" if args.board else "manager-chain"
                print(f"http://127.0.0.1:{port}/?probe={name}", flush=True)
                input("Press Enter after running the browser probe. ")
                return
            verify_api(exe, root, port)
    for mode, location in (("blocked", "analysis"), ("gate", "analysis"), ("hang", "analysis"), ("hang", ".")):
        with workspace() as root:
            config = prepare(exe, root)
            with local_board(exe, root, manager_config=config) as port:
                verify_outcome(exe, root, port, mode, location)


if __name__ == "__main__":
    main()
