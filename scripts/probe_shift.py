"""Endurance exercise with real CLI/MCP processes, disposable tasks and a fake model."""
import argparse
import json
import tempfile
import time
from contextlib import ExitStack
from datetime import datetime
from pathlib import Path

from probe_chain import events, stop, worker
from probe_coordination import P, PROJECT, connected, work
from probe_mcp import DEFAULT_EXE
from probe_team_load import act, create, team


def mail(client, who, task, to, exchange, text, key, **extra):
    args = dict(P, id=task, author=who, role="developer", recipient=to, text=text,
                session="s-" + who, client_message_id=key, exchange=exchange, **extra)
    received = client.call_tool("task_comment_add", args)
    assert client.call_tool("task_comment_add", args) == received
    return received["id"]


def row(client, task):
    return client.call_tool("task_get", dict(P, id=task))


def verify(client, cli, number):
    """A conflicting observation sends work back. A second check leaves acceptance to a human."""
    task = create(client, f"Check {number}")
    workflow = ["task", "workflow", "--project", PROJECT, str(task)]
    cli(*workflow, "start", "--expected", "42")
    for attempt, observed in [(1, "41"), (3, "42")]:
        revision = f"sample-{number}-{attempt}"
        cli("task", "claim", PROJECT, str(task), "--agent", "dev", "--session-id", "s-dev")
        cli(*workflow, "submit", "--agent", "dev", "--session", "s-dev", "--attempt", str(attempt),
            "--revision", revision, "--summary", "42")
        packet = client.call_tool("task_review_packet", dict(P, id=task))
        assert revision in packet["text"] and "Текущая проверка" not in packet["text"]
        cli("task", "claim", PROJECT, str(task), "--agent", "qa", "--session-id", "s-qa")
        cli(*workflow, "verify", "--agent", "qa", "--session", "s-qa", "--attempt", str(attempt + 1),
            "--revision", revision, "--check", "offline fixture", "--observed", observed, "--exit-code", "0")
        res = row(client, task)
        assert not res["human_accepted"]
        assert res["work_type"] == ("development" if attempt == 1 else "acceptance"), res


def recover(exe, data, admin, peer, cli, task, replace):
    change = f"Updated requirement {task} round up"
    step = f"Test boundary {task}"
    with connected(exe, data) as initial:
        act(initial, "dev", "take", id=task, lease_ttl=60)
        msg = mail(peer, "peer", task, "dev", "request", change, "change")
        ack = dict(P, agent="dev", session="s-dev", ack=[dict(task_id=task, comment_id=msg)])
        page = initial.call_tool("agent_inbox", ack)
        assert page["unread"] == 0 and page["requests"]["incoming"] == 1
        note = dict(id=task, attempt=1, client_checkpoint_id="phase-1", note="Part one",
                    next=step, done=change, evidence=[f"#{task} comment {msg}"])
        receipt = act(initial, "dev", "checkpoint", **note)
        assert act(initial, "dev", "checkpoint", **note) == receipt
        # Terminate just the stdio child created above, leaving a real live attempt.
        initial.proc.kill()
        initial.proc.wait(timeout=10)
    down = time.monotonic()
    if replace:
        expiry = datetime.fromisoformat(row(admin, task)["lease_until"].replace("Z", "+00:00"))
        time.sleep(max(0, expiry.timestamp() - time.time()) + 0.35)
        actor = "fresh"
        picked = act(admin, actor, "take", id=task, context_chars=1600)
    else:
        actor = "dev"
        picked = json.loads(cli("agent", "resume", PROJECT, "--apply", "--agent", actor,
                                "--attempt", "1", "--id", str(task)))
    elapsed = time.monotonic() - down
    assert picked["attempt"] == 2 and step in picked["context"]["text"] and change in picked["context"]["text"]
    with connected(exe, data) as resumed:
        stale = resumed.call_tool_raw("agent_work", work("dev", "checkpoint", **note))
        assert stale.get("isError"), stale
        page = resumed.call_tool("agent_inbox", ack)
        assert page["unread"] == 0 and page["requests"]["incoming"] == 1
        if replace:
            # The replacement has access to evidence, not the old recipient's identity.
            closing = mail(peer, "peer", task, "dev", "withdraw", "Handed over", "close", reply_to=msg)
            seen = dict(ack, ack=[dict(task_id=task, comment_id=closing)])
            assert resumed.call_tool("agent_inbox", seen)["unread"] == 0
            msg = mail(peer, "peer", task, actor, "request", change, "readdress")
        mail(resumed, actor, task, "peer", "answer", step, "confirmed", reply_to=msg)
        assert "requests" not in peer.call_tool("agent_inbox", dict(P, agent="peer", session="s-peer"))
        act(resumed, actor, "finish", id=task, attempt=2, result=step)
    history = admin.call_tool("team_status", dict(P, id=task))["attempts"]
    assert len(history) == 2 and sum(a["notes"].count("Part one") for a in history) == 1, history
    return {"replacement": replace, "restart_s": round(elapsed, 3), "stale_rejected": True}


def run(exe, root, rounds, duration, expiry):
    start = time.monotonic()
    data = root / "projects"
    logs = data / PROJECT / "runs"
    results = []
    with team(exe, root) as (admin, peer, observer, cli), ExitStack() as stack:
        for name in ["dev", "peer", "fresh", "qa"]:
            cli("agent", "register", PROJECT, "--agent-id", name, "--session-id", "s-" + name,
                "--lease-ttl", "43200", "--role", "tester" if name == "qa" else "developer")
        outside = create(admin, "Outside", priority="high")
        graph = []
        for i in range(rounds):
            a = create(admin, f"Gate {i}", blocked_by=[graph[-1][-1]] if graph else [])
            b = create(admin, f"Left {i}", blocked_by=[a])
            c = create(admin, f"Right {i}", blocked_by=[a])
            d = create(admin, f"Join {i}", blocked_by=[b, c])
            graph.append((a, b, c, d))
        plans = {"left": [t for _, b, _, d in graph for t in (b, d)], "right": [c for _, _, c, _ in graph]}
        deadline = duration + rounds * 120 + 60
        runners = [stack.enter_context(worker(exe, root, name, plan, deadline=deadline, registration_ttl=120))
                   for name, plan in plans.items()]
        print(json.dumps({"rounds": rounds, "elapsed_target_s": duration, "fixture": "offline"}), flush=True)
        for i, (a, b, c, d) in enumerate(graph):
            # Space out real arrivals. During a long idle spell a worker must maintain its own registration.
            scheduled = start + duration * i / (rounds - 1)
            while time.monotonic() < scheduled:
                assert all(p.poll() is None for p in runners)
                time.sleep(min(20, max(0, scheduled - time.monotonic())))
            assert all(row(observer, t)["status"] == "pending" for t in (a, b, c, d, outside))
            stats = recover(exe, data, admin, peer, cli, a, expiry and i % 2 == 0)
            ready = time.monotonic()
            while row(observer, d)["status"] != "completed":
                assert time.monotonic() - ready < 60 and all(p.poll() in (None, 0) for p in runners)
                time.sleep(0.25)
            stats.update(round=i + 1, elapsed_s=round(time.monotonic() - start, 3),
                         join_s=round(time.monotonic() - ready, 3))
            for t in (b, c, d):
                entry, = observer.call_tool("team_status", dict(P, id=t))["attempts"]
                assert entry["calls"] == 1 and entry["agent"] == ("right" if t == c else "left")
                assert row(observer, t)["status"] == "completed" and not row(observer, t)["human_accepted"]
            verify(admin, cli, i)
            stats["review_returned"] = True
            print(json.dumps(stats), flush=True)
            results.append(stats)
        for p in runners:
            stop(p)
        traces = [events(p) for p in logs.glob("*.jsonl")]
        assert len(traces) == 2 and all(t[-1]["plan_stop"] == "completed" for t in traces)
        pulses = [sum(e["event"] == "plan_heartbeat" for e in t) for t in traces]
        if duration >= 90:
            assert min(pulses) > 0
        for name, plan in plans.items():
            with worker(exe, root, name, plan) as restarted:
                assert b"completed" in stop(restarted)
        assert not observer.call_tool("team_status", dict(P, id=outside))["attempts"]
        claims = [e["task_id"] for t in logs.glob("*.jsonl") for e in events(t) if e["event"] == "task_taken"]
        assert sorted(claims) == sorted(plans["left"] + plans["right"])
        print(json.dumps(dict(elapsed_s=round(time.monotonic() - start, 3), heartbeats=pulses,
                              fixture_calls=len(claims), restarts=len(results), replacements=sum(
                                  r["replacement"] for r in results), early_or_duplicate=0, accepted_by_human=0)), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, default=Path(DEFAULT_EXE))
    parser.add_argument("--rounds", type=int, default=2, choices=range(2, 21))
    parser.add_argument("--duration-secs", type=int, default=0, help="span between the first and last wave")
    parser.add_argument("--real-expiry", action="store_true", help="wait out a real 60s lease every other wave")
    args = parser.parse_args()
    if not 0 <= args.duration_secs <= 21600:
        parser.error("expected duration between 0 and 21600 seconds")
    with tempfile.TemporaryDirectory(prefix="taskcraft-shift-") as directory:
        run(args.exe.resolve(), Path(directory), args.rounds, args.duration_secs, args.real_expiry)
