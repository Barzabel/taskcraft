"""Offline allow-listed workers on a disposable diamond graph."""
import argparse
import json
import subprocess
import tempfile
import time
from contextlib import ExitStack, contextmanager
from pathlib import Path

from probe_coordination import P, PROJECT
from probe_mcp import DEFAULT_EXE
from probe_runner import fake_qwen, offline_config
from probe_team_load import act, create, team


def events(path):
    # Readers can catch a partial line while workers are still appending.
    return [json.loads(line) for line in path.read_bytes().splitlines(keepends=True)
            if line.endswith(b"\n")]


@contextmanager
def worker(exe, root, name, plan, *args, deadline=120):
    directory = root / name
    directory.mkdir(exist_ok=True)
    launcher = fake_qwen(directory)
    cfg = offline_config(directory, ["offline"])
    (directory / "reply").write_text(json.dumps(dict(
        type="result", total_cost_usd=0.000007,
        structured_result=dict(outcome="done", summary="Fixture completed"))))
    command = [exe, "--model-config", cfg, "agent", "run", PROJECT,
               "--role", "developer", "--agent-id", name, "--strict-report",
               "--registration-ttl", "15", "--qwen-bin", launcher, "--workdir", directory,
               "--plan", ",".join(map(str, plan)), "--deadline-secs", str(deadline), *args]
    with subprocess.Popen(command, cwd=directory, stderr=subprocess.PIPE) as process:
        try:
            yield process
        finally:
            if process.poll() is None:
                process.kill()


def stop(process, success=True):
    _, stderr = process.communicate(timeout=20)
    assert (process.returncode == 0) == success, (process.returncode, stderr)
    return stderr


def limits(exe):
    with tempfile.TemporaryDirectory(prefix="plan-limits-") as temp:
        root = Path(temp)
        with team(exe, root) as (admin, _, _, _):
            outside = create(admin, priority="high")
            first, second = create(admin), create(admin)
            with worker(exe, root, "limit", [first, second], "--max-tasks", "1") as process:
                assert b"max_tasks" in stop(process)
            assert admin.call_tool("task_get", dict(P, id=first))["status"] == "completed"
            assert admin.call_tool("task_get", dict(P, id=second))["status"] == "pending"

            # Both offers are real and valid. The more urgent child is out of scope.
            parent = create(admin, owner="a")
            act(admin, "a", "take", id=parent)
            urgent = create(admin, parent=parent, owner="a", priority="high")
            child = create(admin, parent=parent, owner="a", priority="low")
            act(admin, "a", "offer", id=parent, attempt=1, children=[urgent, child], capability="rust")
            flags = ["--balanced", "--accept-offers", "--capability", "rust"]
            with worker(exe, root, "helper", [child], *flags, deadline=5) as process:
                assert b"completed" in stop(process)
            row = admin.call_tool("task_get", dict(P, id=child))
            assert row["owner"] == "a" and row["status"] == "completed"
            attempt, = admin.call_tool("team_status", dict(P, id=child))["attempts"]
            assert attempt["delegation"]["parent"] == parent

            x = create(admin)
            y = create(admin, blocked_by=[x])
            admin.call_tool("task_update", dict(P, id=x, blocked_by=[y]))
            with worker(exe, root, "cycle", [x, y], deadline=1) as process:
                assert b"deadline" in stop(process, success=False)
            for task in [x, y, outside, urgent, second]:
                assert not admin.call_tool("team_status", dict(P, id=task))["attempts"]
            assert {a["agent_id"] for a in admin.call_tool("agent_list", P)} == {"a", "b", "c"}
            print("OK limits: max tasks, balanced offers, dependency cycle, registration cleanup")


def diamond(exe, real):
    with tempfile.TemporaryDirectory(prefix="chain-") as temp:
        root = Path(temp)
        runs = root / "projects" / PROJECT / "runs"
        with team(exe, root) as (admin, _, _, _), ExitStack() as workers:
            outside = create(admin, priority="high")
            a = create(admin, "A", owner="a")
            act(admin, "a", "take", id=a, lease_ttl=600)
            b = create(admin, "B", blocked_by=[a])
            c = create(admin, "C", blocked_by=[a])
            d = create(admin, "D", blocked_by=[b, c])
            left = workers.enter_context(worker(exe, root, "left", [b, d]))
            right = workers.enter_context(worker(exe, root, "right", [c]))
            limit = time.monotonic() + 15
            while time.monotonic() < limit:
                traces = list(runs.glob("*.jsonl"))
                if len(traces) == 2 and all(any(e.get("reason") == "dependencies"
                                               for e in events(t)) for t in traces):
                    break
                time.sleep(.1)
            else:
                raise AssertionError([events(t) for t in traces])
            start = time.monotonic()
            if real:
                time.sleep(77)
            assert left.poll() is None and right.poll() is None
            for task in [outside, b, c, d]:
                assert admin.call_tool("task_get", dict(P, id=task))["status"] == "pending"
            delay = time.monotonic() - start
            act(admin, "a", "finish", id=a, attempt=1, result="Open the graph")
            stop(left)
            stop(right)
            for trace in traces:
                rows = events(trace)
                assert rows[-1]["plan_stop"] == "completed"
                if real:
                    assert delay > 75 and any(e["event"] == "plan_heartbeat" for e in rows)
            with worker(exe, root, "left", [b, c, d]) as restarted:
                stop(restarted)
            for task in (b, c, d):
                attempt, = admin.call_tool("team_status", dict(P, id=task))["attempts"]
                assert attempt["calls"] == 1 and attempt["agent"] == ("right" if task == c else "left")
                row = admin.call_tool("task_get", dict(P, id=task))
                assert row["status"] == "completed" and not row["human_accepted"]
            assert not admin.call_tool("team_status", dict(P, id=outside))["attempts"]
            print(f"OK diamond: waited {delay:.1f}s, 3 calls including restart, urgent outsider untouched")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, default=Path(DEFAULT_EXE))
    parser.add_argument("--real-expiry", action="store_true", help="wait 77s across registration renewals")
    options = parser.parse_args()
    limits(options.exe.resolve())
    diamond(options.exe.resolve(), options.real_expiry)
