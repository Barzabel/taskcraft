"""Offline intake, analyst, verified child, human acceptance and competing board writes."""
import argparse
import os
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Barrier
from unittest.mock import patch

from board_fixture import local_board
from probe_coordination import DEFAULT_EXE, P, PROJECT, connected, register, work
from probe_ui import post_json
from probe_workspace import get, personal, post


def route(key, action):
    return f"/api/tasks/{key['id']}/{action}?project={PROJECT}"


def investigate(port, analyst, dev, qa):
    card = post(port, "/api/tasks", dict(P, subject="При оплате теряется скидка"))
    key = dict(P, id=card["id"])
    queue = route(key, "queue")
    request = dict(previous_status="backlog", previous_type="general", previous_owner=None,
                   work_type="analysis", owner=None)
    post(port, queue, dict(request, owner="dev"), 400)
    assert analyst.call_tool("task_get", key) == card
    queued = post(port, queue, request)
    assert (queued["status"], queued["work_type"]) == ("pending", "analysis")
    assert not any(queued[k] for k in ("owner", "claimed_by", "claimed_at", "lease_until"))
    post(port, queue, request, 409)
    post(port, route(key, "personal"), personal(queued, "take"), 409)
    row, = get(port, f"/api/team?project={PROJECT}")["queue"]
    assert row["reason"] == "ready" and row["available"] == ["analyst"], row
    for client, name in ((dev, "dev"), (qa, "qa")):
        assert client.call_tool("agent_work", work(name, "take", balanced=True)) is None
    assert dev.call_tool("task_get", key) == queued
    receipt = analyst.call_tool("agent_work", work("analyst", "take", balanced=True, context_chars=2000))
    assert receipt["id"] == card["id"] and card["subject"] in receipt["context"]["text"]
    held = qa.call_tool("task_get", key)
    assert held["claimed_by"] == "analyst" and held["lease_until"] == receipt["lease_until"]
    post(port, route(key, "transfer"), {"owner": "operator"}, 409)
    post(port, route(key, "accept"), {"accepted": True}, 409)
    assert dev.call_tool("task_get", key) == held
    result = "Скидка не попадает в итог. При цене 100 и скидке 10% к оплате 90."
    analyst.call_tool("agent_work", work("analyst", "finish", id=card["id"],
                                         attempt=receipt["attempt"], result=result))
    done = dev.call_tool("task_get", key)
    assert done["status"] == "completed" and done["result"] == result
    return done


def verify_child(port, parent, analyst, dev, qa):
    # MCP defaults to pending. Keep the child out of normal pickup until the check is set.
    child = analyst.call_tool("task_create", dict(
        P, parent=parent["id"], status="backlog", subject="Учесть скидку в итоговой сумме",
        description="Проверить цену 100 со скидкой 10%",
    ))
    key = dict(P, id=child["id"])
    assert child["parent"] == parent["id"] and not child["blocked_by"]
    assert parent["result"] in dev.call_tool("task_context", key)["text"]
    assert dev.call_tool("agent_work", work("dev", "take", balanced=True)) is None
    pending = post(port, route(key, "workflow"), {"expected": "90"})
    assert pending["owner"] is None and pending["workflow"]["expected"] == "90"
    post(port, route(key, "status"), {"status": "completed"}, 409)
    post(port, route(key, "transfer"), {"owner": "operator"}, 409)
    assert dev.call_tool("task_get", key) == pending

    def claim(client, name):
        task = client.call_tool("task_claim", dict(key, agent=name, session_id="s-" + name))
        assert task["claimed_by"] == name and task["lease_until"]
        return dict(agent=name, session="s-" + name, attempt=task["workflow"]["attempts"][-1]["id"])

    # Synthetic reports exercise both verdict inputs and rejection of a different revision.
    for revision, observed, code in (("r1", "100", 0), ("r2", "90", 1), ("r3", "90", 0)):
        assert (pending["status"], pending["work_type"]) == ("pending", "development")
        submit = dict(claim(dev, "dev"), operation="submit", revision=revision, summary="Расчёт обновлён")
        candidate = dev.call_tool("task_workflow", dict(key, action=submit))
        assert (candidate["status"], candidate["work_type"]) == ("pending", "testing")
        # dev also has the tester role. Independence must still exclude the submitter.
        assert dev.call_tool_raw("task_claim", dict(key, agent="dev", session_id="s-dev")).get("isError")
        assert qa.call_tool("task_get", key) == candidate
        report = dict(claim(qa, "qa"), operation="verify", revision=revision,
                      check="discount", observed=observed, exit_code=code)
        held = analyst.call_tool("task_get", key)
        assert held["workflow"]["candidate"]["revision"] == revision
        post(port, route(key, "accept"), {"accepted": True}, 409)
        wrong = dict(report, revision="other")
        assert qa.call_tool_raw("task_workflow", dict(key, action=wrong)).get("isError")
        assert analyst.call_tool("task_get", key) == held
        pending = qa.call_tool("task_workflow", dict(key, action=report))
    assert (pending["status"], pending["work_type"]) == ("completed", "acceptance")
    assert not pending["human_accepted"] and not pending["claimed_by"]
    attempts = pending["workflow"]["attempts"]
    assert [a["outcome"] for a in attempts] == ["submitted", "failed"] * 2 + ["submitted", "passed"]
    assert dev.call_tool_raw("task_update", dict(key, human_accepted=True)).get("isError")
    assert analyst.call_tool("task_get", key) == pending
    # Keep the original API covered as well as the board's versioned request.
    accepted = post(port, route(key, "accept"), {"accepted": True})
    assert accepted["human_accepted"] and qa.call_tool("task_get", key) == accepted
    assert get(port, f"/api/tasks?project={PROJECT}")["tasks"] == [parent, accepted]
    return accepted


def guarded_acceptance(port, observer, accepted):
    key = dict(P, id=accepted["id"])
    path = route(key, "accept")
    seen = dict(result=accepted["result"], updated_at=accepted["updated_at"],
                revision=accepted["workflow"]["candidate"]["revision"])
    # A revision can change without a different result or timestamp.
    for changed in ({"revision": "r1"}, {"result": "other"}, {"updated_at": "2000-01-01T00:00:00Z"}):
        post(port, path, dict(accepted=False, expected=dict(seen, **changed)), 409)
        assert observer.call_tool("task_get", key) == accepted
    unconfirmed = post(port, path, dict(accepted=False, expected=seen))
    assert not unconfirmed["human_accepted"]
    seen["updated_at"] = unconfirmed["updated_at"]
    confirmed = post(port, path, dict(accepted=True, expected=seen))
    assert confirmed["human_accepted"] and observer.call_tool("task_get", key) == confirmed
    print("PASS stale acceptance rejected by revision, result and timestamp")


def competing_writes(port, observer):
    def pair(left, right):
        gate = Barrier(2)

        def send(request):
            gate.wait(timeout=5)
            return post_json(port, *request)[:2]

        return list(pool.map(send, (left, right)))

    failures = []
    with ThreadPoolExecutor(2) as pool:
        for i in range(5):
            task = post(port, "/api/tasks", dict(P, subject=f"Ручное назначение {i}"))
            key = dict(P, id=task["id"])
            transfer = route(key, "transfer")
            replies = pair((transfer, {"owner": "first"}), (transfer, {"owner": "second"}))
            stored = observer.call_tool("task_get", key)
            codes = [status for status, _ in replies]
            if sorted(codes) != [200, 409]:
                failures.append(("transfer", i, codes, stored["owner"]))
            else:
                winner = codes.index(200)
                assert stored == replies[winner][1] and stored["owner"] == ("first", "second")[winner]
                assert stored["status"] == "in_progress" and not stored["claimed_by"]

            # Either write can win the lock. Only a completed task can be accepted.
            status = route(key, "status")
            post(port, status, {"status": "completed"})
            (code, response), (moved, _) = pair((route(key, "accept"), {"accepted": True}),
                                                (status, {"status": "backlog"}))
            final = observer.call_tool("task_get", key)
            assert moved == 200 and final["status"] == "backlog"
            accepted_first = code == 200 and response["status"] == "completed" and response["human_accepted"]
            if final["human_accepted"] or not (code == 409 or accepted_first):
                failures.append(("accept", i, code, response.get("status"), final["human_accepted"]))
    assert not failures, failures
    print("PASS competing HTTP transfers and acceptance during reopen")


def probe(exe, root):
    data = root / "projects"

    def cli(*args):
        return subprocess.run([exe, "--data-dir", data, *args], cwd=root, check=True,
                              capture_output=True, encoding="utf-8", timeout=15).stdout

    cli("project", "create", PROJECT, "--primary")
    with (connected(exe, data) as analyst, connected(exe, data) as dev,
          connected(exe, data) as qa, local_board(exe, root) as port):
        register(analyst, "analyst", ["analyst"])
        register(dev, "dev", ["developer", "tester"])
        register(qa, "qa", ["tester"])
        parent = investigate(port, analyst, dev, qa)
        accepted = verify_child(port, parent, analyst, dev, qa)
        assert parent["result"] in cli("task", "get", str(parent["id"]))
        assert "human_accepted: true" in cli("task", "get", str(accepted["id"]))
        print("PASS CLI, board and 3 MCP clients: analysis, child, rework, independent check, acceptance")
        competing_writes(port, analyst)
        guarded_acceptance(port, qa, accepted)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=Path(os.getenv("TASKCRAFT_TEST_EXE", DEFAULT_EXE)))
    binary = parser.parse_args().exe.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="intake-probe-") as directory:
        root = Path(directory)
        env = {k: os.environ[k] for k in ("SystemRoot", "SYSTEMROOT", "PATH") if k in os.environ}
        env.update(TEMP=directory, TMP=directory, TMPDIR=directory, NO_PROXY="127.0.0.1",
                   TASKCRAFT_DATA_DIR=str(root / "projects"), TASKCRAFT_LOCAL_DIR=str(root / "local"))
        with patch.dict(os.environ, env, clear=True):
            probe(binary, root)
