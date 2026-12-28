"""Verify chain approvals and stop conditions using only disposable projects."""
import argparse
import json
import time
from pathlib import Path

from board_fixture import local_board
from measure_manager_chain import CASES, jobs, launches, prepare, saved
from plan_review_fixture import workspace
from probe_board_manager import prepare as prepare_mixed
from probe_board_manager import request, terminal, wait_until
from probe_coordination import DEFAULT_EXE, P, connected, register


def start(port, deferred):
    preview = request(port, dict(action="preview"))
    assert preview["token"]
    return dict(action="start", token=preview["token"], deferred=deferred)


def assert_no_attempt(root, task, profile):
    record = saved(root)
    assert not launches(root)[profile], launches(root)
    assert str(task) not in record["work"]["assignments"]
    assert not any(job["task_id"] == task for job in jobs(root))
    assert not any(t["human_accepted"] for t in record["tasks"])


def selection(exe, root):
    config = prepare(exe, root, CASES[2])
    with local_board(exe, root, manager_config=config) as port:
        approved = start(port, [3, 4])
        for invalid in ([5], [3, 5], [4], [3, 3], [2], [6], [4000]):
            request(port, dict(approved, deferred=invalid), expected=409)
        assert not launches(root)
        run_id = request(port, approved)["run_id"]
        replay = dict(approved, deferred=[4, 3])
        assert request(port, replay)["run_id"] == run_id
        request(port, dict(approved, deferred=[3, 4, 5]), expected=409)
        done = terminal(port)
        assert done["phase"] == "done" and request(port, replay) == done
        assert [j["task_id"] for j in jobs(root)] == [2, 3, 4]
        assert_no_attempt(root, 5, "qa")
        assert done["steps"][-1]["state"] == "skipped"
    with local_board(exe, root, manager_config=config) as port:
        manager = request(port)["manager"]
        assert manager["run"] is None
        assert manager["previous"] == [dict(id=i, state="completed") for i in (2, 3, 4)]
        request(port, approved, expected=409)
        new = start(port, [])
        assert_no_attempt(root, 5, "qa")
        request(port, new)
        assert terminal(port)["phase"] == "done" and launches(root)["qa"] == 1
        assert [j["task_id"] for j in jobs(root)] == [2, 3, 4, 5]


def roles(exe, root):
    config = prepare_mixed(exe, root)
    with local_board(exe, root, manager_config=config) as port:
        preview = dict(action="preview")
        first = request(port, preview)
        assert first["chain_timeout_secs"] == 1800
        steps = {s["id"]: s for s in first["plan"]["steps"]}
        assert steps[4]["after"] == [3] and steps[4]["later"] == "qa"
        assert set(steps[9]["role_options"]) == {"development", "analysis", "testing"}
        choice = dict(id=9, work_type="development")
        for bad in ([choice, choice], [dict(choice, id=8)], [dict(choice, id=10)],
                    [dict(choice, id=3)], [dict(choice, work_type="design")],
                    [dict(choice, work_type="coordination")]):
            request(port, dict(preview, roles=bad), expected=409)
        request(port, dict(preview, roles=[dict(choice, profile="dev")]), expected=400)
        updated = request(port, dict(preview, roles=[choice]))
        assert {s["id"]: s["profile"] for s in updated["plan"]["steps"] if s["profile"]} == {
            2: "analysis", 3: "dev", 9: "dev"}
        request(port, dict(action="start", token=first["token"]), expected=409)
        go = dict(action="start", token=updated["token"])
        request(port, dict(go, roles=[choice]), expected=400)
        assert not launches(root)
        request(port, go)
        assert terminal(port)["phase"] == "done"
        record = saved(root)
        card, = (t for t in record["tasks"] if t["id"] == 9)
        assert card["work_type"] == "general" and card["status"] == "completed"
        assert record["work"]["assignments"]["9"][0]["agent"] == "dev"
        assert_no_attempt(root, 4, "qa")


def failed_input(exe, root, who, mode):
    config = prepare(exe, root, CASES[3])
    (root / who / "mode").write_text(mode)
    with local_board(exe, root, manager_config=config) as port:
        request(port, start(port, [4]))
        done = terminal(port)
        assert done["phase"] == "needs_attention", done
        states = {s["profile"]: s["state"] for s in done["steps"]}
        other = "dev" if who == "analysis" else "analysis"
        assert states[other] == "completed" and states[who] != "completed", states
        assert states["qa"] == "upstream_failed"
        assert_no_attempt(root, 4, "qa")


def during_dev(exe, root, case):
    # #2 was completed before preview, #3 is the in-flight developer, #4 waits for both.
    config = prepare(exe, root, CASES[9])
    policy = root / "dispatch.json"
    if case == "added":
        policy.write_text(json.dumps(dict(json.loads(policy.read_bytes()), tasks=[])))
    if case == "expired":
        config.write_text(json.dumps(dict(json.loads(config.read_bytes()), chain_timeout_secs=2)))
    work = root / "dev"
    (work / "mode").write_text("hang" if case == "stop" else "gate")
    with local_board(exe, root, manager_config=config) as port:
        action = start(port, [4])
        run_id = request(port, action)["run_id"]
        wait_until((work / "inflight").exists)
        assert request(port)["manager"]["run"]["steps"][-1]["state"] == "waiting_dependencies"
        assert_no_attempt(root, 4, "qa")
        if case == "stop":
            request(port, dict(action="stop", run_id=run_id))
        elif case == "expired":
            time.sleep(2.1)
        elif case == "profile":
            changed = json.loads(policy.read_bytes())
            changed["profiles"]["qa"]["agent_id"] = "new-qa"
            policy.write_text(json.dumps(changed))
        else:
            with connected(exe, root / "projects") as admin:
                def update(task, **fields):
                    admin.call_tool("task_update", dict(P, id=task, **fields))
                if case == "edited":
                    update(2, result="Replaced after approval")
                elif case == "deleted":
                    update(2, status="deleted")
                elif case == "reopened":
                    update(2, status="pending")
                    update(2, status="completed")
                elif case == "owner":
                    register(admin, "new-qa", ["tester"])
                    update(4, owner="new-qa")
                elif case == "inputs":
                    update(4, blocked_by=[3])
                elif case == "added":
                    admin.call_tool("task_create", dict(P, parent=1, subject="Not approved", work_type="testing"))
                else:
                    raise AssertionError(case)
        (work / "continue").touch()
        done = terminal(port)
        assert request(port, action) == done
        if case == "added":
            assert done["phase"] == "done"
            assert [j["task_id"] for j in jobs(root)] == [3, 4]
            assert launches(root)["qa"] == 1
            assert "6" not in saved(root)["work"]["assignments"]
            assert [s["id"] for s in request(port, dict(action="preview"))["plan"]["steps"] if s["profile"]] == [6]
            return
        assert_no_attempt(root, 4, "qa")
        states = {s["id"]: s["state"] for s in done["steps"]}
        if case == "stop":
            assert done["phase"] == "stopped" and (work / "interrupted").exists()
            assert states[4] == "not_started"
        else:
            assert states[3] == "completed", done
            assert states[4] == {"expired": "expired", "profile": "policy_changed"}.get(case, "unavailable"), done


def main(before_case=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=Path(DEFAULT_EXE))
    args = parser.parse_args()
    exe = args.exe.resolve(strict=True)
    cases = [(selection, ()), (roles, ()), (failed_input, ("analysis", "blocked")),
             (failed_input, ("dev", "blocked")), (failed_input, ("dev", "broken"))]
    for name in ("edited", "deleted", "reopened", "inputs", "owner", "profile", "expired", "stop", "added"):
        cases.append((during_dev, (name,)))
    for fn, params in cases:
        if before_case:
            before_case()
        with workspace() as root:
            fn(exe, root, *params)
        print("PASS", fn.__name__, *params, flush=True)


if __name__ == "__main__":
    main()
