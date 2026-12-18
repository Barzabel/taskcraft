"""Offline acceptance checks for owner offers and progress signals over CLI and MCP."""
import argparse
import json
import os
import shutil
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, nullcontext
from pathlib import Path
from threading import Barrier
from unittest.mock import patch

from probe_coordination import DEFAULT_EXE, P, PROJECT, connected, register, work, worker
from probe_runner import fake_qwen, offline_config, profile


@contextmanager
def team(exe, root=None):
    with (nullcontext(root) if root else tempfile.TemporaryDirectory(prefix="team-load-")) as directory, patch.dict(os.environ):
        root = Path(directory)
        root.mkdir(parents=True, exist_ok=True)
        data = root / "projects"
        os.environ.update(TASKCRAFT_DATA_DIR=str(data), TASKCRAFT_LOCAL_DIR=str(root / "local"))

        def cli(*args):
            return subprocess.check_output([exe, "--data-dir", data, *args], cwd=root, timeout=15)

        with connected(exe, data) as a, connected(exe, data) as b, connected(exe, data) as c:
            a.call_tool("project_create", {"name": PROJECT})
            register(a, "a", ["developer"])
            register(b, "b", ["developer"], ["rust"])
            register(c, "c", ["developer"], ["rust"])
            yield a, b, c, cli


def create(client, subject="Invoice", **fields):
    return client.call_tool("task_create", dict(P, subject=subject, status="pending",
                                               work_type="development", **fields))["id"]


def act(client, name, op, **fields):
    return client.call_tool("agent_work", work(name, op, **fields))


def queue(client, task=1):
    return next(row for row in client.call_tool("team_status", P)["queue"] if row["id"] == task)


def pickup(client, name):
    return act(client, name, "take", balanced=True, accept_offers=True)


def offer_race(exe):
    with team(exe) as (a, b, c, cli):
        parent = create(a, owner="a")
        act(a, "a", "take", id=parent)
        child = create(a, owner="a", parent=parent)
        assert queue(a, parent)["offerable_children"] == [child]
        assert a.call_tool("agent_sync", worker("a"))["held"][0]["offerable_children"] == [child]
        assert pickup(b, "b") is None
        offer = dict(id=parent, attempt=1, children=[child], capability="rust")
        assert b.call_tool_raw("agent_work", work("b", "offer", **offer)).get("isError")
        assert act(a, "a", "offer", **offer)["offered_children"] == [child]
        expected = dict(parent=parent, attempt=1, agent="a", capability="rust")
        row = queue(b, child)
        assert row["offer"] == dict(expected, suggested_agent="b"), row
        assert row["available"] == ["a"] and row["parent"] == parent
        assert a.call_tool("agent_sync", worker("a"))["held"][0]["offered_children"] == [child]
        assert "из #1 · rust" in b.call_tool("team_status", dict(P, brief_chars=1000))["text"]
        assert act(b, "b", "take", balanced=True) is None
        stale = dict(work("b", "take", balanced=True, accept_offers=True), session="stale")
        assert b.call_tool_raw("agent_work", stale).get("isError")
        advice = [client.call_tool("agent_sync", worker(name))["next"] for client, name in ((b, "b"), (c, "c"))]
        assert advice == [
            dict(action="agent_work", id=child, balanced=True, accept_offers=True, offer=expected), None
        ], advice
        act(a, "a", "offer", id=parent, attempt=1, withdraw=True)
        assert not queue(c, child).get("offer") and pickup(c, "c") is None
        act(a, "a", "offer", **offer)

        gate = Barrier(2)

        def race(pair):
            gate.wait(timeout=5)
            return pickup(*pair)

        with ThreadPoolExecutor(2) as pool:
            results = list(pool.map(race, [(b, "b"), (c, "c")]))
        winner, = [i for i, result in enumerate(results) if result is not None]
        receipt = results[winner]
        assert receipt["id"] == child and receipt["delegation"] == expected
        row = a.call_tool("task_get", dict(P, id=child))
        assert row["owner"] == "a" and row["claimed_by"] == ("b", "c")[winner]
        assert "offered_children" not in a.call_tool("agent_sync", worker("a"))["held"][0]
        assert "offerable_children" not in queue(a, parent)
        assert a.call_tool("agent_sync", worker(row["claimed_by"]))["held"][0]["delegation"] == expected
        assert act(a, row["claimed_by"], "take", id=child) == receipt
        history, = a.call_tool("team_status", dict(P, id=child))["attempts"]
        assert history["delegation"] == expected and history["attempt"] == 1
        assert queue(a, parent)["claimed_by"] == "a"
        print("OK offer: one winner, original owner and parent claim preserved")


def offer_scope(exe):
    with team(exe) as (a, b, c, cli):
        create(a, owner="a")
        act(a, "a", "take", id=1)
        cli("task", "create", PROJECT, "Invoice", "--work-type", "development", "--status", "pending",
            "--owner", "a", "--parent", "1")
        other = create(a, owner="a")  # Same subject, no parent.
        assert a.call_tool_raw("agent_work", work("a", "offer", id=1, attempt=1, children=[other])).get("isError")
        command = ["agent", "work", PROJECT, "--agent", "a", "--session", "s-a",
                   "offer", "--id", "1", "--attempt", "1"]
        cli(*command, "--child", "2", "--capability", "rust")
        register(c, "unskilled", ["developer"])
        register(c, "tester", ["tester"], ["rust"])
        register(c, "alias", ["developer"], ["rust"], session="s-a")
        assert pickup(c, "unskilled") is None and pickup(c, "tester") is None
        alias = dict(work("alias", "take", balanced=True, accept_offers=True), session="s-a")
        assert c.call_tool("agent_work", alias) is None
        c.call_tool("agent_drain", dict(P, agent_id="c", session_id="s-c"))
        drained = c.call_tool_raw("agent_work", work("c", "take", balanced=True, accept_offers=True))
        assert drained.get("isError") or json.loads(drained["content"][0]["text"]) is None
        own = create(a, owner="b", priority="low")
        assert pickup(b, "b")["id"] == own and pickup(b, "b") is None
        act(b, "b", "finish", id=own, attempt=1, result="Done")
        cli(*command, "--withdraw")
        assert pickup(b, "b") is None
        cli(*command, "--child", "2", "--capability", "rust")
        # Editing and restoring the title cannot revive a previous permission.
        for title in ("New scope", "Invoice"):
            cli("task", "update", PROJECT, "2", "--subject", title)
        assert not queue(b, 2).get("offer") and pickup(b, "b") is None
        cli(*command, "--child", "2", "--capability", "rust")
        act(a, "a", "release", id=1, attempt=1, reason="Restart")
        act(a, "a", "take", id=1)
        assert pickup(b, "b") is None
        assert a.call_tool_raw("agent_work", work("a", "offer", id=1, attempt=1, children=[2])).get("isError")
        act(a, "a", "offer", id=1, attempt=2, children=[2])
        picked = json.loads(cli("agent", "work", PROJECT, "--agent", "b", "--session", "s-b",
                                "take", "--balanced", "--accept-offers"))
        assert picked["id"] == 2 and picked["delegation"]["attempt"] == 2
        print("OK CLI: direct children, role, skill, alias, draining, own work, withdrawal and stale attempt")


def matching(exe):
    with team(exe) as (a, b, c, cli):
        for name, skills in (("b", ["rust", "ui"]), ("c", ["ui"]), ("d", ["rust"]), ("f", [])):
            register(b, name, ["developer"], skills)
        for name in ("a", "f"):
            act(a, name, "take", id=create(a, owner=name))
        for parent, name, skill in ((1, "a", "ui"), (2, "f", "rust")):
            child = create(a, owner=name, parent=parent)
            act(a, name, "offer", id=parent, attempt=1, children=[child], capability=skill)
        own = create(a, owner="d")
        # If the flexible worker takes the first offer, the UI specialist is
        # stranded. A worker with its own card is not spare Rust capacity.
        names = ("b", "c", "d")
        advice = [b.call_tool("agent_sync", worker(name))["next"]["id"] for name in names]
        assert advice == [4, 3, own], advice
        assert [pickup(b, name)["id"] for name in names] == advice
        act(c, "c", "release", id=3, attempt=1, reason="Return to owner")
        row = queue(a, 3)
        assert "delegation" not in row and "offer" not in row and row["owner"] == "a"
        assert pickup(c, "c") is None

    with team(exe) as (a, b, c, cli):
        act(a, "a", "take", id=create(a, owner="a"))
        child = create(a, parent=1, owner="a")
        register(b, "alias", ["developer"], session="s-b")
        create(a, owner="alias")
        grant = dict(id=1, attempt=1, children=[child])
        act(a, "a", "offer", **grant)
        assert b.call_tool("agent_sync", worker("b"))["next"] is None
        assert pickup(b, "b") is None
        a.call_tool("agent_deregister", dict(P, agent_id="a", session_id="s-a"))
        assert pickup(c, "c") is None
        register(a, "a", ["developer"])
        assert pickup(c, "c") is None
        assert queue(a, 1)["offerable_children"] == [child]
        act(a, "a", "offer", **grant)
        assert pickup(c, "c")["id"] == child

    with team(exe) as (a, b, c, cli):
        act(a, "a", "take", id=create(a, owner="a"))
        child = create(a, parent=1, owner="a")
        act(a, "a", "offer", id=1, attempt=1, children=[child], capability="rust")
        ordinary = create(a)
        assert pickup(b, "b")["id"] == ordinary
        # A live claim on an ownerless card cannot consume a free helper's slot.
        row = queue(c, ordinary)
        assert row["reason"] == "working" and row["owner"] is None and not row["available"]
        assert c.call_tool("agent_sync", worker("c"))["next"]["id"] == child
        assert pickup(c, "c")["id"] == child
    print("OK matching: specialists, other names in the same session, explicit re-offer on reconnect")


def reconnect(exe):
    with team(exe) as (a, b, c, cli):
        parent = create(a, owner="a")
        act(a, "a", "take", id=parent)
        child = create(a, parent=parent, owner="a")
        act(a, "a", "offer", id=parent, attempt=1, children=[child], capability="rust")
        registration = ["agent", "register", PROJECT, "--agent-id", "helper", "--role", "developer"]
        cli(*registration, "--capability", "rust", "--session-id", "first")
        local = ["agent", "work", PROJECT, "--agent", "helper", "--local"]
        receipt = json.loads(cli(*local, "take", "--balanced", "--accept-offers"))
        cli(*local, "checkpoint", "--id", "2", "--attempt", "1", "--note", "subtotal saved")
        # A worker that lost the receipt may read the same attempt by id.
        replay = json.loads(cli(*local, "take", "--id", "2"))
        assert replay["delegation"] == receipt["delegation"] and replay["attempt"] == 1
        a.call_tool("agent_deregister", dict(P, agent_id="helper", session_id="first"))
        cli(*registration, "--session-id", "second")
        preview = ["agent", "resume", PROJECT, "--agent", "helper", "--id", "2"]
        assert not json.loads(cli(*preview))["work"][0]["can_resume"]
        cli(*registration, "--session-id", "second", "--capability", "rust")
        restored = json.loads(cli(*preview, "--apply", "--attempt", "1"))
        assert restored["attempt"] == 2 and restored["delegation"] == receipt["delegation"]
        assert "subtotal saved" in restored["context"]["text"]
        stale = dict(work("helper", "finish", id=child, attempt=1, result="old"), session="first")
        assert b.call_tool_raw("agent_work", stale).get("isError")
        cli(*local, "finish", "--id", "2", "--attempt", "2", "--result", "done")
        final = a.call_tool("task_get", dict(P, id=child))
        assert final["owner"] == "a" and final["result"] == "done" and not final["human_accepted"]
        print("OK restart: role and skill rechecked, stale writer rejected, checkpoint preserved")


def offer_runner(exe):
    with team(exe) as (a, b, c, cli), tempfile.TemporaryDirectory(prefix="offer-run-") as directory:
        root = Path(directory)
        launcher = fake_qwen(root)
        cfg = offline_config(root, ["offline"])
        (root / "reply").write_text(json.dumps(dict(type="result", total_cost_usd=0.000007,
                                                   structured_result=dict(outcome="done", summary="Verified fixture"))))
        cli("agent", "budget", PROJECT, "--limit-microusd", "200")
        parent = create(a, owner="a")
        act(a, "a", "take", id=parent)
        test = a.call_tool("task_create", dict(P, subject="Check", status="pending",
                                               work_type="testing", priority="high"))["id"]
        children = [create(a, owner="a", parent=parent, priority=p) for p in ("medium", "low")]
        small = dict(worker("a"), limit=1)
        summary = a.call_tool("agent_sync", small)
        assert summary["truncated"] and summary["held"][0]["offerable_children"] == children[:1]
        act(a, "a", "offer", id=parent, attempt=1, children=children, capability="rust")
        summary = a.call_tool("agent_sync", small)
        assert summary["truncated"] and summary["held"][0]["offered_children"] == children[:1]
        assert summary["held"][0]["offered_child_count"] == 2

        for index, child in enumerate(children, 1):
            cli("--model-config", cfg, "agent", "run", PROJECT, "--role", "developer", "--agent-id", "runner",
                "--once", "--strict-report", "--balanced", "--workdir", root, "--qwen-bin", launcher,
                "--reserve-microusd", "100", "--accept-offers", "--capability", "rust")
            config = json.loads((root / "capture").read_text(encoding="utf8"))["mcpServers"]["taskcraft"]
            assert config["args"] == ["mcp", *profile(child, "runner", "developer", 1)]
            assert queue(b, test)["status"] == "pending"
            assert queue(c, parent)["claimed_by"] == "a"
            row = b.call_tool("task_get", dict(P, id=child))
            assert row["owner"] == "a" and row["status"] == "completed" and not row["human_accepted"]
            attempt, = c.call_tool("team_status", dict(P, id=child))["attempts"]
            assert attempt["agent"] == "runner" and attempt["calls"] == 1
            assert attempt["delegation"] == dict(parent=parent, attempt=1, agent="a", capability="rust")
            budget = b.call_tool("team_status", dict(P, budget=True))
            assert budget["known_microusd"] == 7 * index and not budget["unresolved"]
            assert budget["remaining_microusd"] == 200 - 7 * index
        print("OK runner: role-scoped offers, one priced call per child across repeated runs")


def signal(observer, kind=None, count=0, attempt=1):
    expected = dict(kind=kind, count=count, attempt=attempt) if kind else None
    row = queue(observer)
    assert row.get("progress_alert") == expected, (expected, row)
    risks = observer.call_tool("team_status", dict(P, risk_chars=6000))
    assert any(i["id"] == 1 and i["kind"] == "progress" for i in risks["items"]) == bool(expected)
    detail = observer.call_tool("team_status", dict(P, id=1))
    assert detail.get("progress_alert") == expected, detail
    assert not any("progress" in item for item in detail["checks"] + detail["attempts"])
    if row["claimed_by"]:
        holder = observer.call_tool("agent_sync", worker(row["claimed_by"]))
        held, = holder["held"]
        assert held.get("progress_alert") == expected, held
    sync = observer.call_tool("agent_sync", worker("b"))
    alerts = [item for item in sync["attention"] if item["id"] == 1 and item["reason"] == "progress"]
    assert [item["progress_alert"] for item in alerts] == ([expected] if kind else []), sync


def progress(exe):
    with team(exe) as (a, b, c, cli):
        create(a)
        act(a, "a", "take", id=1)

        def step(op, **fields):
            return act(a, "a", op, id=1, attempt=1, **fields)

        for i in range(3):
            step("checkpoint", note="Try the same query")
            signal(b, "repeated_checkpoint" if i == 2 else None, 3)
        step("wait", reason="resume")
        signal(b, "repeated_checkpoint", 3)
        brief = b.call_tool("team_status", dict(P, brief_chars=1000))
        assert brief["counts"]["attention"] == 1 and "Одинаковые заметки" in brief["text"]
        step("intent", summary="Need input", help_role="tester")
        for _ in range(3):
            step("checkpoint", note="Waiting for help")
        signal(b)
        step("intent", summary="Resolved")
        signal(b)
        step("checkpoint", note="New observation")
        signal(b)
        for event in ("one", "one", "two"):
            step("usage", event_id=event, failed=True, cost_microusd=7)
        signal(b)
        step("usage", event_id="three", failed=True, cost_microusd=7)
        signal(b, "failed_calls", 3)
        step("wait", reason="external")
        assert queue(b)["wait_reason"] == "wait_external"
        for i in range(3):
            step("usage", event_id=f"wait-{i}", failed=True, cost_microusd=7)
        signal(b)
        step("wait", reason="resume")
        signal(b)
        assert b.call_tool("team_status", dict(P, budget=True))["known_microusd"] == 42
        for i in range(6):
            step("usage", event_id=f"ok-{i}", failed=False)
            signal(b, "calls_without_checkpoint" if i == 5 else None, 6)
        step("checkpoint", note="Result saved")
        signal(b)
        print("OK progress: checkpoint and failure thresholds, retry deduplication and explicit waiting")


def recovered_reservations(exe):
    with team(exe) as (a, b, c, cli):
        cli("agent", "budget", PROJECT, "--limit-microusd", "1000")
        act(a, "a", "take", id=create(a))

        def reserve(key):
            act(a, "a", "reserve", id=1, attempt=1, event_id=key, max_microusd=50)

        def call(key, failed):
            reserve(key)
            act(a, "a", "usage", id=1, attempt=1, event_id=key, cost_microusd=7, failed=failed)

        reserve("lost")
        for i in range(2):
            call(f"error-{i}", True)
        receipt = ("agent", "budget", PROJECT, "reconcile", "--id", "1", "--attempt", "1",
                   "--event-id", "lost", "--cost-microusd", "5")
        cli(*receipt)
        signal(b)
        for i in range(3):
            call(f"retry-{i}", True)
            if i == 1:
                cli(*receipt)
                cli(*receipt, "--input-tokens", "12", "--output-tokens", "0")
            signal(b, "failed_calls" if i == 2 else None, 3)
        for i in range(3):
            call(f"ok-{i}", False)
            signal(c, "calls_without_checkpoint" if i == 2 else None, 6)
        budget = b.call_tool("team_status", dict(P, budget=True))
        assert budget["known_microusd"] == 61 and not budget["unresolved"]
        print("OK recovery: a price-only receipt ends the series, later token counts preserve it")


def artifacts(exe):
    with team(exe) as (a, b, c, cli), tempfile.TemporaryDirectory(prefix="agent-evidence-") as directory:
        repo = Path(directory)

        def git(*args):
            return subprocess.check_output(["git", "-c", "user.name=Probe", "-c", "user.email=probe@example.invalid",
                                            "-c", "commit.gpgsign=false", "-c", "core.autocrlf=false", *args],
                                           cwd=repo, timeout=15)

        git("init", "--quiet")
        (repo / ".gitignore").write_bytes(b"output.bin\n")
        git("add", ".gitignore")
        git("commit", "-qm", "fixture")
        cli("project", "bind", PROJECT, "--repo", repo, "--artifact", "output.bin")
        act(a, "a", "take", id=create(a))
        for i, contents in enumerate((b"1", b"2", b"3", b"3", b"3")):
            (repo / "output.bin").write_bytes(contents)
            act(a, "a", "checkpoint", id=1, attempt=1, note="Rebuilt")
            signal(b, "repeated_checkpoint" if i == 4 else None, 3)
        git("commit", "--allow-empty", "-qm", "next revision")
        act(a, "a", "checkpoint", id=1, attempt=1, note="Rebuilt")
        signal(b)
        print("OK evidence: new artifact digests and Git revisions interrupt identical notes")


def releases(exe):
    with team(exe) as (a, b, c, cli):
        create(a)
        for number in range(1, 4):
            act(a, "a", "take", id=1)
            act(a, "a", "release", id=1, attempt=number, reason="No input")
            signal(b, "repeated_release" if number == 3 else None, 3, number)
        assert act(b, "b", "take", id=1)["attempt"] == 4
        signal(b)
        act(b, "b", "release", id=1, attempt=4, reason="No input")
        signal(b, "repeated_release", 4, 4)
        for status in ("completed", "pending"):
            cli("task", "update", PROJECT, "1", "--status", status)
        signal(b)
        act(a, "a", "take", id=1)
        act(a, "a", "release", id=1, attempt=5, reason="No input")
        signal(b)
        print("OK releases: advisory only, reset on pickup and manual reopen")


def failed_candidate(a, c, task, i, revision, observer=None):
    card = dict(P, id=task)
    if i == 0:
        a.call_tool("task_workflow", dict(card, action=dict(operation="start", expected="ok")))
    a.call_tool("task_claim", dict(card, agent="a", session_id="s-a"))
    submit = dict(operation="submit", agent="a", session="s-a", attempt=2 * i + 1,
                  revision=revision, summary="Candidate")
    a.call_tool("task_workflow", dict(card, action=submit))
    c.call_tool("task_claim", dict(card, agent="qa", session_id="s-qa"))
    if observer and i == 0:
        act(c, "qa", "intent", id=task, attempt=2, summary="Need help", help_role="analyst")
        for k in range(3):
            act(c, "qa", "usage", id=task, attempt=2, event_id=f"wait-{k}", failed=True, cost_microusd=7)
        act(c, "qa", "intent", id=task, attempt=2, summary="Resolved")
        signal(observer)
        for k in range(3):
            act(c, "qa", "usage", id=task, attempt=2, event_id=f"check-{k}", failed=True, cost_microusd=7)
        signal(observer, "failed_calls", 3, 2)
    verify = dict(operation="verify", agent="qa", session="s-qa", attempt=2 * i + 2,
                  revision=revision, check="sample", observed="wrong", exit_code=1)
    c.call_tool("task_workflow", dict(card, action=verify))


def checks(exe):
    with team(exe) as (a, b, c, cli):
        register(c, "qa", ["tester"])
        create(a)
        for i, revision in enumerate(("v1", "v1", "v2")):
            failed_candidate(a, c, 1, i, revision, b)
            signal(b, "repeated_check" if i == 1 else None, 2, 4)
        print("OK checks: two matching failures, reset on changed revision")


def compare(exe, baseline):
    """Two copies of one board, same roles, attempts and three identical checkpoints."""
    with tempfile.TemporaryDirectory(prefix="offers-ab-") as directory:
        root = Path(directory)
        with team(exe, root / "seed") as (a, b, c, cli):
            act(a, "a", "take", id=create(a, owner="a"))
            for _ in range(2):
                create(a, parent=1, owner="a")
        for binary, enabled in ((baseline, False), (exe, True)):
            data = root / str(enabled)
            shutil.copytree(root / "seed" / "projects", data)
            with patch.dict(os.environ, TASKCRAFT_DATA_DIR=str(data), TASKCRAFT_LOCAL_DIR=str(data.parent / "local")), \
                    connected(binary, data) as a, connected(binary, data) as b, connected(binary, data) as c:
                for _ in range(3):
                    act(a, "a", "checkpoint", id=1, attempt=1, note="Same query")
                if enabled:
                    act(a, "a", "offer", id=1, attempt=1, children=[2, 3], capability="rust")
                opts = {"accept_offers": True} if enabled else {}
                for client, name in ((b, "b"), (c, "c")):
                    act(client, name, "take", balanced=True, **opts)
                rows = a.call_tool("team_status", P)["queue"]
                assert all(r["owner"] == "a" for r in rows)
                held = {r["claimed_by"] for r in rows if r["claimed_by"]}
                alerts = [r["id"] for r in rows if r.get("progress_alert")]
                assert held == ({"a", "b", "c"} if enabled else {"a"})
                assert alerts == ([1] if enabled else [])
                print("offers" if enabled else "baseline", f"occupied={len(held)}/3, alerts={alerts}")


def prepare_board(exe, root):
    with team(exe, root) as (a, b, c, cli):
        register(c, "qa", ["tester"])
        parent = create(a, "Сверить расчёт скидок", owner="a")
        act(a, "a", "take", id=parent, lease_ttl=3600)
        for _ in range(3):
            act(a, "a", "checkpoint", id=parent, attempt=1, note="Сверяю округление <img> с отчётом")
        for subject in ("Обработать скидку на год", "Уточнить точность расчёта"):
            create(a, subject, parent=parent, owner="a")
        act(a, "a", "offer", id=parent, attempt=1, children=[3], capability="rust")
        act(b, "b", "take", balanced=True, accept_offers=True, lease_ttl=3600)
        act(a, "a", "offer", id=parent, attempt=1, children=[2], capability="rust")
        card = create(a, "Проверить списание бонусов")
        for i in range(2):
            failed_candidate(a, c, card, i, "v1")
        # A second developer can take the verified return, leaving c for Rust.
        register(c, "d", ["developer"])
        register(c, "e", ["developer"])
        register(c, "f", ["developer"])
        other = create(a, "Обновить выгрузку отчёта", owner="f")
        act(a, "f", "take", id=other, lease_ttl=3600)
        candidate = create(a, "Добавить поле валюты", parent=other, owner="f")
        assert queue(c, other)["offerable_children"] == [candidate]
        assert pickup(c, "e") is None
        assert queue(c, 2)["offer"]["suggested_agent"] == "c"


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, default=Path(os.getenv("TASKCRAFT_TEST_EXE", DEFAULT_EXE)))
    parser.add_argument("--baseline", type=Path, help="Compare to a build with balanced pickup before offers")
    parser.add_argument("--board", type=int, help="Serve a disposable board until stopped")
    args = parser.parse_args()
    exe = args.exe.resolve()
    for scenario in (offer_race, offer_scope, matching, reconnect, offer_runner, progress,
                     recovered_reservations, artifacts, releases, checks):
        scenario(exe)
    if args.baseline:
        compare(exe, args.baseline.resolve())
    if args.board:
        with tempfile.TemporaryDirectory(prefix="offers-board-") as directory:
            root = Path(directory)
            prepare_board(exe, root)
            subprocess.run([exe, "--data-dir", root / "projects", "ui", "--port", str(args.board)], cwd=root,
                           env=dict(os.environ, TASKCRAFT_LOCAL_DIR=str(root / "local")), check=True)
