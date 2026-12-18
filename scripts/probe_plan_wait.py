"""Offline plan visibility and capacity checks against independent CLI and MCP clients."""
import argparse
import json
import tempfile
import time
from datetime import datetime, timedelta
from pathlib import Path

from probe_chain import DEFAULT_EXE, P, PROJECT, act, create, events, stop, team, worker
from probe_coordination import register, worker as identity


def probe(exe, real_expiry):
    with tempfile.TemporaryDirectory(prefix="plan-wait-") as tmp:
        root = Path(tmp)
        registry = root / "projects" / PROJECT / "agents.json"
        with team(exe, root) as (admin, observer, reader, cli):
            def counts(waiting, busy, idle):
                view = reader.call_tool("agent_sync", identity("c"))
                assert view.get("plan_wait") is None
                row = view["counts"]
                assert (row["waiting_plans"], row["busy"], row["idle"]) == (waiting, busy, idle), row

            def registration(name):
                row, = [a for a in admin.call_tool("agent_list", P) if a["agent_id"] == name]
                return row

            def key_for(row):
                return dict(P, agent_id=row["agent_id"], session_id=row["session_id"])

            def inspect(board, name, state="active"):
                row, = [a for a in board["agents"] if a["agent"] == name]
                assert "session_id" not in row and "session" not in row
                assert row["state"] == state and not row["held"] and row["next"] is None, name
                assert all(q.get("suggested_agent") != name for q in board["queue"])
                return row.get("plan_wait")

            def waiting(process, name, task, reason):
                end = time.monotonic() + 6
                while time.monotonic() < end:
                    assert process.poll() is None, "plan exited early"
                    board = observer.call_tool("team_status", P)
                    row = next((a for a in board["agents"] if a["agent"] == name), {})
                    wait = row.get("plan_wait") or {}
                    if wait.get("reason") == reason:
                        assert wait == dict(reason=reason, task_id=task, since=wait["since"]), wait
                        assert datetime.fromisoformat(wait["since"].replace("Z", "+00:00")).utcoffset() == timedelta(0)
                        assert inspect(board, name) == inspect(json.loads(cli("agent", "team", PROJECT)), name)
                        return wait
                    time.sleep(.05)
                raise AssertionError(f"missing plan_wait for {name}: {reason}")

            gate = create(admin, owner="a")
            act(admin, "a", "take", id=gate)
            act(admin, "a", "intent", id=gate, attempt=1, summary="Need specialist",
                help_role="developer", help_capability="solo")
            target = create(admin, blocked_by=[gate])
            outside = create(admin, priority="high")
            flags = ("--balanced", "--capability", "solo")
            with worker(exe, root, "watch", [target], *flags) as proc:
                first = waiting(proc, "watch", target, "dependencies")
                counts(1, 1, 2)
                modified = registry.stat().st_mtime_ns
                time.sleep(1.1)  # Two polls, before the first registration heartbeat.
                assert waiting(proc, "watch", target, "dependencies") == first
                assert registry.stat().st_mtime_ns == modified
                trace, = (registry.parent / "runs").glob("*.jsonl")
                transitions = [e for e in events(trace) if e["event"] == "plan_wait"]
                assert [(e["reason"], e["task_id"]) for e in transitions] == [("dependencies", target)]
                assert not observer.call_tool("team_status", dict(P, id=target))["attempts"]
                assert not observer.call_tool("team_status", dict(P, stats=True))["totals"]["calls"]
                fixture = root / "watch"
                assert not (fixture / "capture").exists()
                # An alias cannot offer the waiting session as spare capacity.
                key = key_for(registration("watch"))
                own = reader.call_tool("agent_sync", dict(P, agent="watch", session=key["session_id"]))
                assert own["plan_wait"] == first and own["next"] is None
                register(admin, "mirror", ["developer"], ["solo"], session=key["session_id"])
                counts(1, 1, 2)
                assert inspect(observer.call_tool("team_status", P), "mirror") is None
                admin.call_tool("agent_deregister", dict(key, agent_id="mirror"))
                # Pause the fake client to inspect the claim before deregistration.
                stub = fixture / "fake.py"
                stub.write_text("import time, pathlib\npathlib.Path('started').touch()\n"
                                "for _ in range(160):\n"
                                "    if pathlib.Path('finish').exists(): break\n"
                                "    time.sleep(.05)\n" + stub.read_text(encoding="utf8"), encoding="utf8")
                try:
                    act(admin, "a", "finish", id=gate, attempt=1, result="Open")
                    end = time.monotonic() + 6
                    while not (fixture / "started").exists():
                        assert proc.poll() is None and time.monotonic() < end, "no balanced pickup"
                        time.sleep(.05)
                    row, = [r for r in observer.call_tool("team_status", P)["agents"] if r["agent"] == "watch"]
                    assert row["held"] == [target] and row.get("plan_wait") is None
                    counts(0, 1, 3)
                finally:
                    (fixture / "finish").touch()
                    result = stop(proc)
                assert b"completed" in result
            attempt, = observer.call_tool("team_status", dict(P, id=target))["attempts"]
            assert attempt["agent"] == "watch" and attempt["calls"] == 1
            assert not observer.call_tool("team_status", dict(P, id=outside))["attempts"]
            counts(0, 0, 3)

            owned = create(admin, owner="b")
            with worker(exe, root, "lost", [owned], *flags, registration_ttl=3) as proc:
                waiting(proc, "lost", owned, "idle")
                act(observer, "b", "take", id=owned)
                act(observer, "b", "intent", id=owned, attempt=1, summary="Need specialist",
                    help_role="developer", help_capability="solo")
                waiting(proc, "lost", owned, "busy")
                counts(1, 1, 2)
                proc.kill()
                proc.wait(timeout=5)
            counts(1, 1, 2)
            if real_expiry:
                time.sleep(3.1)
            else:
                # Only advance the killed registration in this disposable project.
                data = json.loads(registry.read_bytes())
                lost, = [r for r in data["agents"] if r["agent_id"] == "lost"]
                lost["registration_expires_at"] = "2000-01-01T00:00:00Z"
                registry.write_text(json.dumps(data), encoding="utf8")
            assert inspect(observer.call_tool("team_status", P), "lost", "expired") is None
            assert all(not a.get("plan_wait") for a in admin.call_tool("agent_list", P))
            counts(0, 1, 2)

            with worker(exe, root, "drain", [owned], *flags) as proc:
                waiting(proc, "drain", owned, "busy")
                proc.kill()
                proc.wait(timeout=5)
            key = key_for(registration("drain"))
            admin.call_tool("agent_drain", key)
            assert inspect(observer.call_tool("team_status", P), "drain", "draining") is None
            counts(0, 1, 2)
            admin.call_tool("agent_deregister", key)
            register(admin, "drain", ["tester"])
            assert inspect(json.loads(cli("agent", "team", PROJECT)), "drain") is None
            counts(0, 1, 3)

            # Replace a live waiter between polls, deliberately reusing its session.
            gate = create(admin, owner="a")
            target = create(admin, blocked_by=[gate])
            with worker(exe, root, "swap", [target], *flags, registration_ttl=3) as proc:
                waiting(proc, "swap", target, "dependencies")
                if real_expiry:
                    time.sleep(.55)  # Swap after the first poll, before the one-second heartbeat.
                old = registration("swap")
                observer.call_tool("agent_deregister", key_for(old))
                new = register(observer, "swap", ["developer"], session=old["session_id"])
                assert new["session_id"] == old["session_id"] and new["registration_id"] != old["registration_id"]
                assert proc.poll() is None, "replacement missed the polling interval"
                if real_expiry:
                    # Leave the gate shut through the first scheduled heartbeat if still running.
                    end = time.monotonic() + 1.6
                    while proc.poll() is None and time.monotonic() < end:
                        time.sleep(.05)
                    assert new in admin.call_tool("agent_list", P), "stale heartbeat modified registration"
                admin.call_tool("task_update", dict(P, id=gate, status="completed"))
                proc.wait(timeout=7)
            effects = dict(launched=(root / "swap" / "capture").exists(),
                           attempts=len(observer.call_tool("team_status", dict(P, id=target))["attempts"]),
                           changed=new not in admin.call_tool("agent_list", P))
            assert not any(effects.values()), effects
            print("OK plan wait: CLI/MCP, stable polls, balanced pickup, expiry, drain and replacement")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=Path(DEFAULT_EXE))
    parser.add_argument("--real-expiry", action="store_true", help="wait for actual registration expiry")
    args = parser.parse_args()
    probe(args.exe.resolve(), args.real_expiry)
