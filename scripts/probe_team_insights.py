"""Offline multi-process proof for budget admission, waits, recovery and evidence."""
import argparse
import json
import os
import subprocess
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from pathlib import Path
from threading import Barrier

from probe_coordination import DEFAULT_EXE, PROJECT, P, connected, create, register, work


def race_receipts(exe, root, receipt):
    """Only one of two different provider totals can settle the same partial meter."""
    barrier = Barrier(2)

    def submit(pair):
        args = [exe, "--data-dir", root, "agent", "budget", PROJECT, *receipt,
                "--input-tokens", str(pair[0]), "--output-tokens", str(pair[1])]
        barrier.wait(timeout=10)
        return subprocess.run(args, timeout=30, capture_output=True, encoding="utf-8")

    options = [(24, 16), (26, 15)]
    with ThreadPoolExecutor(max_workers=2) as pool:
        results = list(pool.map(submit, options))
    assert sorted(r.returncode for r in results) == [0, 1], results
    chosen, = [pair for pair, result in zip(options, results) if result.returncode == 0]
    return chosen


def probe(exe, root, port=None, real_expiry=False):
    def cli(*args, fail=False):
        run = subprocess.run([exe, "--data-dir", root, *args], capture_output=True,
                             timeout=30, encoding="utf-8")
        assert bool(run.returncode) == fail, (args, run.stderr)
        if not fail:
            return json.loads(run.stdout)

    def budget(*args, **kwargs):
        return cli("agent", "budget", PROJECT, *args, **kwargs)

    with ExitStack() as stack:
        def connect():
            return stack.enter_context(connected(exe, root))

        clients = {name: connect() for name in ("alpha", "beta", "qa")}
        assert len({c.proc.pid for c in clients.values()}) == 3
        qa = clients["qa"]
        qa.call_tool("project_create", {"name": PROJECT})
        assert budget("--limit-microusd", "10000")["remaining_microusd"] == 10000
        for name, client in clients.items():
            register(client, name, ["tester"] if name == "qa" else ["developer", "tester"])
        create(qa, "Проверить доступность API")
        create(qa, "Измерить задержку ответа")
        qa.call_tool("task_create", dict(P, subject="Подготовить заключение", status="pending",
                                         blocked_by=[1], work_type="development"))
        ids = {"alpha": 1, "beta": 2}

        def action(who, op, *, deny=False, task=None, attempt=1, **fields):
            if op != "take":
                fields["attempt"] = attempt
            request = work(who, op, id=task or ids[who], **fields)
            if deny:
                result = clients[who].call_tool_raw("agent_work", request)
                assert result.get("isError"), (op, result)
                return
            return clients[who].call_tool("agent_work", request)

        def status(**fields):
            return qa.call_tool("team_status", dict(P, **fields))

        for a in ids:
            action(a, "take", lease_ttl=300)
        action("beta", "take", task=3, deny=True)
        action("alpha", "wait", reason="external")
        action("alpha", "wait", reason="bogus", deny=True)
        action("beta", "wait", task=1, reason="resume", deny=True)
        assert status()["queue"][0]["wait_reason"] == "wait_external"

        barrier = Barrier(2)

        def compete(name):
            barrier.wait(timeout=10)
            return clients[name].call_tool_raw("agent_work", work(
                name, "reserve", id=ids[name], attempt=1, event_id="race", max_microusd=7000))

        with ThreadPoolExecutor(2) as pool:
            results = dict(zip(ids, pool.map(compete, ids)))
        winners = [name for name, r in results.items() if not r.get("isError")]
        assert len(winners) == 1, results
        winner, = winners
        other = next(name for name in ids if name != winner)
        view = status(budget=True)
        assert view == budget() and view["reserved_microusd"] == 7000 and view["pending_calls"] == 1
        assert view["remaining_microusd"] == 3000
        budget("--disable", fail=True)
        for invalid in [dict(budget=True, id=1), dict(critical_path=True, stats=True),
                        dict(critical_path=True, timeline=True)]:
            assert qa.call_tool_raw("team_status", dict(P, **invalid))["isError"]

        # Lose the process after the write. The same event can be settled but cannot launch twice.
        clients[winner].proc.kill()
        clients[winner].proc.wait(timeout=5)
        clients[winner] = connect()
        action(winner, "reserve", event_id="race", max_microusd=7000, deny=True)
        action(other, "usage", event_id="race", cost_microusd=1, deny=True)
        action(winner, "usage", event_id="race", model="../not-a-model", cost_microusd=0, deny=True)
        assert budget() == view
        event = dict(event_id="race", model="lab/coder", input_tokens=21, output_tokens=9,
                     cost_microusd=4000)
        for _ in range(2):
            action(winner, "usage", **event)
        action(winner, "usage", **dict(event, cost_microusd=0), deny=True)
        action(other, "reserve", event_id="race", max_microusd=6000)
        partial = dict(event_id="race", model="lab/reader", failed=True, input_tokens=8, output_tokens=1)
        original = dict(input_tokens=8, output_tokens=1, pending=False, cost_microusd=None)
        schema = qa.request("tools/list", {})["tools"]
        assert "usage_before_reconcile" not in json.dumps(schema)
        action(other, "usage", **partial, usage_before_reconcile=original, deny=True)
        action(other, "usage", **partial)
        unknown = budget()
        assert unknown["unknown_calls"] == 1 and unknown["pending_calls"] == 0
        assert unknown["blocked"] and unknown["remaining_microusd"] is None
        action(winner, "reserve", event_id="denied", max_microusd=1, deny=True)
        receipt = ("reconcile", "--id", str(ids[other]), "--attempt", "1", "--event-id", "race")
        budget(*receipt, "--not-started", fail=True)
        for _ in range(2):
            assert budget(*receipt, "--cost-microusd", "1000")["remaining_microusd"] == 5000
        # A price can be known before the full token counts arrive. Neither
        # duplicate delivery nor an operator race can create a second charge.
        assert status(stats=True)["totals"]["input_tokens"] == 29
        priced = (*receipt, "--cost-microusd", "1000")
        budget(*priced, "--input-tokens", "24", fail=True)
        budget(*priced, "--output-tokens", "16", fail=True)
        budget(*priced, "--input-tokens", "7", "--output-tokens", "16", fail=True)
        incoming, outgoing = race_receipts(exe, root, priced)
        counts = ("--input-tokens", str(incoming), "--output-tokens", str(outgoing))
        snapshot = root / PROJECT / "tasks.json"
        settled = snapshot.read_bytes()
        recorded, = json.loads(settled)["work"]["assignments"][str(ids[other])][0]["usage"]
        assert recorded["usage_before_reconcile"] == dict(original, price_only=True) and recorded["failed"]
        assert budget(*priced, *counts)["remaining_microusd"] == 5000
        assert budget(*priced)["known_microusd"] == 5000
        budget(*receipt, "--cost-microusd", "1001", *counts, fail=True)
        budget(*priced, "--input-tokens", "31", "--output-tokens", "22", fail=True)
        budget(*priced, "--verified", *counts, fail=True)
        # Exact retry after lost delivery, plus the price-bearing retry supported by older clients.
        action(other, "usage", **partial)
        action(other, "usage", **dict(partial, cost_microusd=1000))
        action(other, "usage", **dict(partial, cost_microusd=999), deny=True)
        action(other, "usage", **dict(partial, input_tokens=31, cost_microusd=1000), deny=True)
        assert snapshot.read_bytes() == settled
        totals = status(stats=True)["totals"]
        assert (totals["calls"], totals["failed_calls"], totals["cost_microusd"]) == (2, 1, 5000)
        assert totals["input_tokens"] == 21 + incoming and totals["output_tokens"] == 9 + outgoing
        assert totals["fully_reported"] == cli("agent", "stats", PROJECT)["totals"]["fully_reported"]
        assert len(status(stats=True)["models"]) == 2
        print("OK  conflicting receipts raced, original meter retained, cost and call count unchanged")
        action("alpha", "reserve", event_id="cancel", max_microusd=1000)
        cancel = ("reconcile", "--id", "1", "--attempt", "1", "--event-id", "cancel")
        budget(*cancel, fail=True)
        budget(*cancel, "--cost-microusd", "1", "--not-started", fail=True)
        for supplied in (counts, counts[:2], counts[2:]):
            budget(*cancel, "--not-started", *supplied, fail=True)
        assert budget()["pending_calls"] == 1
        budget(*cancel, "--not-started")
        action("alpha", "reserve", event_id="cancel", max_microusd=1, deny=True)
        print("OK  two processes raced, one reservation, no double charge after kill/restart")

        for who, text in [("alpha", "API работает. p95 = 120 мс."),
                          ("qa", "API не работает. p95 = 180 мс. <img src=x onerror=alert(1)>")]:
            clients[who].call_tool("task_comment_add", dict(
                P, id=1, author=who, role="tester" if who == "qa" else "developer",
                text=text, client_message_id="test-" + who))
        before = snapshot.read_bytes()
        conflicts = qa.call_tool("task_conflicts", dict(P, id=1))
        assert conflicts == cli("task", "conflicts", PROJECT, "1")
        assert conflicts["human_review"] and {p["kind"] for p in conflicts["items"]} == {"number", "polarity"}
        for pair in conflicts["items"]:
            assert {pair[side]["comment_id"] for side in ("left", "right")} == {1, 2}
        limited = qa.call_tool("task_conflicts", dict(P, id=1, include=[2], limit=1))
        assert limited["truncated"] and len(limited["items"]) == 1
        assert before == snapshot.read_bytes()
        # Wait for a complete one-second observation on the real clock.
        time.sleep(1.1)
        path = status(critical_path=True, id=3)
        assert path["by_reason"]["wait_external"] >= 1, path
        assert any(s["chain"] == [3, 1] and s["source"] == "reported" for s in path["path"])
        assert sum(s["seconds"] for s in path["path"]) == path["elapsed_seconds"]
        assert cli("agent", "team", PROJECT, "--critical-path", "--id", "3")["by_reason"]["wait_external"] >= 1
        if port is not None:
            with subprocess.Popen([exe, "--data-dir", root, "ui", "--port", str(port)]) as server:
                try:
                    input("Press Enter to stop the temporary board.\n")
                finally:
                    server.terminate()
            return

        action("alpha", "wait", reason="resume")
        assert "wait_reason" not in status()["queue"][0]
        action("alpha", "handoff", to="testing", summary="Проверить доступность")
        action("alpha", "take", deny=True)
        action("qa", "take", task=1)
        action("alpha", "wait", reason="external", deny=True)
        action("alpha", "reserve", event_id="late", max_microusd=1, deny=True)
        action("qa", "finish", task=1, attempt=2, result="Проверка завершена")
        action("beta", "take", task=3, lease_ttl=60)
        action("beta", "wait", task=3, reason="resource")
        action("beta", "reserve", task=3, event_id="orphan", max_microusd=5000)
        if real_expiry:
            time.sleep(60.1)
            expired = status(critical_path=True, id=3)
            assert 0 < expired["by_reason"]["wait_resource"] <= 60, expired
        else:
            # Accelerate downtime only in the disposable fixture, with all writers idle.
            data = json.loads(snapshot.read_bytes())
            next(t for t in data["tasks"] if t["id"] == 3)["lease_until"] = "2000-01-01T00:00:00Z"
            snapshot.write_text(json.dumps(data), encoding="utf-8")
        action("beta", "wait", task=3, reason="resume", deny=True)
        action("beta", "usage", task=3, event_id="orphan", cost_microusd=0, deny=True)
        assert action("alpha", "take", task=3)["attempt"] == 2
        action("alpha", "reserve", task=3, attempt=2, event_id="new", max_microusd=1, deny=True)
        final = budget("reconcile", "--id", "3", "--attempt", "1", "--event-id", "orphan",
                       "--cost-microusd", "5500", "--input-tokens", "33", "--output-tokens", "0")
        assert final["blocked"] and final["overrun_microusd"] == 500 and final["pending_calls"] == 0
        assert status(stats=True)["budget"]["known_microusd"] == 10500
        expired = status(timeline=True, id=3)["totals"]
        assert (expired["input_tokens"], expired["output_tokens"]) == (33, 0)
        assert expired["fully_reported"]["input_tokens"] is None  # the new holder has no measurements
        print("OK  evidence, critical path, waits, independent handoff, lease expiry and overrun")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, default=Path(DEFAULT_EXE))
    parser.add_argument("--board", type=int)
    parser.add_argument("--real-expiry", action="store_true", help="Wait the full 60 second lease")
    args = parser.parse_args()
    if args.board is not None and (args.board == 7878 or not 1024 <= args.board <= 65535):
        parser.error("choose a free test port other than 7878")
    with tempfile.TemporaryDirectory(prefix="taskcraft-insights-") as folder:
        base = Path(folder)
        os.environ["TASKCRAFT_LOCAL_DIR"] = str(base / "local")
        probe(args.exe.resolve(), base / "team", args.board, args.real_expiry)
