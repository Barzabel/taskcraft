"""Paired CLI/board runs with installed Codex clients and a local Responses fixture.

Read docs/board-manager-experiment.md first. Use trusted executables only.
No provider credentials are needed. All projects are disposable.
"""
import argparse
import csv
import json
import math
import os
import random
import socket
import statistics
import subprocess
import threading
import time
from contextlib import contextmanager
from http.server import ThreadingHTTPServer
from pathlib import Path

from plan_review_fixture import workspace
from probe_board_manager import ACTIVE, request
from probe_coordination import P, PROJECT, connected
from probe_dispatch_clients import Fixture, tools

SEED = 271228
ROLES = [("development", "developer", "dev"), ("analysis", "analyst", "research"),
         ("design", "designer", "design"), ("testing", "tester", "qa")]


def saved(path):
    return json.loads(path.read_bytes())


class Model(ThreadingHTTPServer):
    """The CLI manager already knows the correct assignments. No discovery calls."""
    requests = manager_steps = child_steps = 0
    reviewed = False
    failure = None

    def next_step(self, body):
        try:
            return self.respond(body)
        except Exception as error:
            if self.failure is None:
                self.failure = error
            return None, {}

    def respond(self, body):
        names = list(tools(body))

        def find(key):
            return next((v for v in names if v.endswith(key)), None)

        dispatch = find("agent_dispatch")
        if body["model"] == "gpt-5.4-mini":
            assert find("task_get") and not dispatch, "unexpected worker tools"
            self.child_steps += 1
            return None, {}
        assert body["model"] == "gpt-5.4" and find("task_plan_review"), "unexpected manager tools"
        assert bool(dispatch) == (self.variant == "A"), "incorrect manager scope"
        evidence = [item["output"] for item in body.get("input", [])
                    if item.get("type") == "function_call_output"]
        latest = str(evidence[-1]) if evidence else ""
        self.manager_steps += 1
        assignments = len(self.roles) if dispatch else 0
        if 1 < self.manager_steps <= assignments + 1:
            assert "queued" in latest, latest[:250]
        if self.manager_steps <= assignments:
            i = self.manager_steps + 1
            return dispatch, dict(task_id=i, profile=self.roles[i - 2][2], request_id=f"step-{i}")
        if self.manager_steps == assignments + 1:
            # Give A a free status observer. It polls only the local journal,
            # never asks the manager to make a model or MCP call for status.
            end = time.monotonic() + 85
            jobs = []
            while time.monotonic() < end:
                try:
                    jobs = saved(next((self.root / "local").rglob("dispatch.json")))
                    if len(jobs) == len(self.roles) and all(j["state"] == "completed" for j in jobs):
                        break
                    if any(j["state"] not in ("queued", "running", "cancelling", "completed") for j in jobs):
                        raise AssertionError(f"Unsuccessful dispatch: {job_states(jobs)}")
                except (StopIteration, OSError, ValueError):
                    pass
                time.sleep(.05)
            else:
                raise AssertionError(f"Workers did not settle in 85 s: {job_states(jobs)}")
            return find("task_plan_review"), dict(P, parent=1)
        assert self.manager_steps == assignments + 2
        assert all(word in latest for word in ("human_accepted", "completed", "Wait for dependency")), latest[:250]
        self.reviewed = True
        return None, {}


def job_states(jobs):
    return [(job["task_id"], job["state"], job.get("reason")) for job in jobs]


@contextmanager
def model(root, roles, variant):
    with Model(("127.0.0.1", 0), Fixture) as server:
        server.root, server.roles, server.variant = root, roles, variant
        thread = threading.Thread(target=server.serve_forever, args=(.05,), daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join(timeout=3)


def prepare(exe, root, codex, server):
    data = root / "projects"
    with connected(exe, data) as admin:
        admin.call_tool("project_create", {"name": PROJECT})
        admin.call_tool("task_create", dict(P, subject="Coordination", status="pending", work_type="coordination"))
        for i, (kind, _, _) in enumerate(server.roles, 2):
            card = admin.call_tool("task_create", dict(P, subject=f"Step {i}", parent=1, status="pending", work_type=kind))
            assert card["id"] == i
        outside = admin.call_tool("task_create", dict(P, subject="Outside", status="pending", work_type="development"))
        admin.call_tool("task_create", dict(P, subject="Wait for dependency", parent=1, work_type="development",
                                            blocked_by=[outside["id"]], status="pending"))
    for name in ("APPDATA", "HOME", "LOCALAPPDATA"):
        path = root / name
        path.mkdir()
        os.environ[name] = str(path)
    os.environ["USERPROFILE"] = os.environ["HOME"]
    work = root / "checkout"
    work.mkdir()
    url = f"http://127.0.0.1:{server.server_port}/v1"
    (root / "models.json").write_text(json.dumps(dict(version=1,
        providers=dict(local=dict(kind="openai", base_url=url, timeout_s=120)),
        models=dict(manager=dict(provider="local", model="gpt-5.4", tier="local"),
                    worker=dict(provider="local", model="gpt-5.4-mini", tier="local")),
        roles=dict(manager=dict(chain=["manager"], max_attempts=1)),
        defaults=dict(chain=["worker"], max_attempts=1))))
    settings = dict(workdir=str(work), model_config="models.json", codex_bin=str(codex))
    profiles = {key: dict(settings, role=role, client="codex", timeout_secs=60)
                for _, role, key in server.roles}
    (root / "dispatch.json").write_text(json.dumps(dict(version=1, project=PROJECT, parent=1, manager="boss",
                                                      profiles=profiles)))
    (root / "board.json").write_text(json.dumps(dict(settings, version=1, dispatch_config="dispatch.json",
                                                   timeout_secs=120)))
    return [exe, "--data-dir", data]


@contextmanager
def resident(args, root):
    # Keep only a small local diagnostic. Never inherit provider credentials.
    with (root / "worker.log").open("wb") as log:
        with subprocess.Popen(args, cwd=root, stdout=subprocess.DEVNULL, stderr=log) as process:
            try:
                yield process
            finally:
                if process.poll() is None:
                    process.terminate()
                    process.wait(timeout=10)


def cli(base, root, codex):
    config = root / "dispatch.json"
    worker = base + ["agent", "dispatch", "--config", config]
    manager = base + ["agent", "run", PROJECT, "--task", "1", "--role", "manager", "--agent-id", "boss",
                      "--dispatch-config", config, "--client", "codex-app-server", "--client-timeout-secs", "120",
                      "--model-config", root / "models.json", "--workdir", root / "checkout",
                      "--handoff-to", "coordination", "--codex-bin", codex]
    with resident(worker, root) as process:
        deadline = time.monotonic() + 15
        while process.poll() is None and time.monotonic() < deadline:
            if b"dispatch worker ready" in (root / "worker.log").read_bytes():
                break
            time.sleep(.05)
        else:
            raise AssertionError((root / "worker.log").read_bytes()[-300:])
        start = time.perf_counter()
        run = subprocess.run(manager, cwd=root, capture_output=True, timeout=160)
        elapsed = time.perf_counter() - start
        assert run.returncode == 0, run.stderr[-400:]
    return elapsed, 0, 0


def board(base, root, roles):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    command = base + ["ui", "--port", str(port), "--manager-config", root / "board.json"]
    with resident(command, root) as process:
        end = time.monotonic() + 15
        while process.poll() is None and time.monotonic() < end:
            if socket_check(port):
                assert request(port)["manager"]["run"] is None
                break
            time.sleep(.05)
        else:
            raise AssertionError((root / "worker.log").read_bytes()[-300:])
        polls = 0
        start = time.perf_counter()
        preview = request(port, dict(action="preview"))
        approved = [(r["id"], r["profile"]) for r in preview["plan"]["steps"] if r["profile"]]
        assert approved == [(i, role[2]) for i, role in enumerate(roles, 2)], approved
        run = request(port, dict(action="start", token=preview["token"]))
        while run["phase"] in ACTIVE and time.perf_counter() - start < 160:
            time.sleep(.1)
            run = request(port)["manager"]["run"]
            polls += 1
        elapsed = time.perf_counter() - start
        assert run["phase"] == "done" and run["summary"] == "Dispatch fixture", run
    return elapsed, 2, polls


def socket_check(port):
    with socket.socket() as sock:
        sock.settimeout(.1)
        return sock.connect_ex(("127.0.0.1", port)) == 0


def verify(root, server):
    roles = server.roles
    n = len(roles)
    expected = ["agent_dispatch"] * (n if server.variant == "A" else 0) + ["task_plan_review"]
    project = root / "projects" / PROJECT
    events = [json.loads(line) for path in (project / "runs").glob("*.jsonl")
              for line in path.read_text(encoding="utf-8").splitlines()]
    calls = [e for e in events if e["event"] == "runner_mcp_call"]
    assert [e["tool"] for e in calls] == expected, calls
    assert all(e["task_id"] == 1 and e["outcome"] == "ok" for e in calls)
    assert server.child_steps == n and server.manager_steps == len(expected) + 1 and server.reviewed
    assert server.requests == server.manager_steps + server.child_steps
    record = saved(project / "tasks.json")
    parent, *tasks = record["tasks"]
    assert len(tasks) == n + 2 and not any(t["human_accepted"] or t["claimed_by"] for t in record["tasks"])
    assert parent["status"] == "pending" and parent["work_type"] == "coordination"
    assert all(t["status"] == "pending" and not t["result"] for t in tasks[n:])
    history = record["work"]["assignments"]
    assert len(history) == n + 1 and all(len(h) == 1 for h in history.values())
    assert history["1"][0]["outcome"] == "→ coordination"
    assert "Dispatch fixture" in history["1"][0]["notes"][-1]
    for i, (kind, _, key) in enumerate(roles, 2):
        task = tasks[i - 2]
        assert task["work_type"] == kind and task["status"] == "completed" and "Dispatch fixture" in task["result"]
        attempt, = history[str(i)]
        assert attempt["outcome"] == "completed" and attempt["agent"] == key
    journal, = (root / "local").rglob("dispatch.json")
    jobs = saved(journal)
    assert [(j["task_id"], j["profile"], j["state"]) for j in jobs] == [
        (i, role[2], "completed") for i, role in enumerate(roles, 2)]
    launches = [e for e in events if e["event"] == "attempt_started"]
    assert len(launches) == n + 1
    return dict(mcp=len(calls), manager_requests=server.manager_steps, clients=len(launches), requests=server.requests)


def session(exe, codex, variant, n):
    with workspace() as root, model(root, ROLES[:n], variant) as server:
        base = prepare(exe, root, codex, server)
        try:
            elapsed, posts, polls = cli(base, root, codex) if variant == "A" else board(base, root, server.roles)
        finally:
            if server.failure:
                server.failure.add_note(f"{variant} steps={n}, manager requests={server.manager_steps}, "
                                        f"worker requests={server.child_steps}")
                log = root / "worker.log"
                if log.is_file():
                    server.failure.add_note(log.read_bytes()[-600:].decode(errors="replace"))
                raise server.failure
        return dict(seconds=round(elapsed, 6), posts=posts, polls=polls, **verify(root, server))


def schedule(pilot=False):
    if pilot:
        return [(1, "AB"), (4, "BA")]
    pairs = [(n, order) for n in (1, 4) for order in ("AB", "BA") for _ in range(3)]
    random.Random(SEED).shuffle(pairs)
    return pairs


def report(path):
    """Recompute the registered estimates from the complete, ordered series."""
    with path.open(encoding="utf-8-sig", newline="") as src:
        rows = list(csv.DictReader(src))
    if [(int(r["pair"]), int(r["steps"]), r["order"]) for r in rows] != [
            (i, n, order) for i, (n, order) in enumerate(schedule(), 1)]:
        raise ValueError("Missing or reordered study pairs")
    for n in (1, 4):
        pairs = [r for r in rows if int(r["steps"]) == n]
        for r in pairs:
            expected = dict(a_mcp=n+1, b_mcp=1, a_clients=n+1, b_clients=n+1,
                            a_manager_requests=n+2, b_manager_requests=2,
                            a_requests=2*n+2, b_requests=n+2, a_posts=0, b_posts=2, a_polls=0)
            if any(int(r[k]) != v for k, v in expected.items()) or int(r["b_polls"]) < 1:
                raise ValueError(f"Trace mismatch in pair {r['pair']}")
        a = [float(r["a_seconds"]) for r in pairs]
        b = [float(r["b_seconds"]) for r in pairs]
        if not all(math.isfinite(x) and x > 0 for x in a + b):
            raise ValueError("Invalid elapsed time")
        changes = [100 * (y / x - 1) for x, y in zip(a, b)]
        change = statistics.median(changes)
        same = sum(d * change > 0 for d in changes)
        by_order = {order: statistics.median(d for d, r in zip(changes, pairs) if r["order"] == order)
                    for order in ("AB", "BA")}
        print(json.dumps(dict(steps=n, pairs=len(pairs), seconds=[statistics.median(a), statistics.median(b)],
                              delta_seconds=statistics.median(y - x for x, y in zip(a, b)),
                              paired_pct=change, by_order=by_order, faster=sum(d < 0 for d in changes),
                              material=abs(change) >= 15 and same >= 5,
                              mcp=[n+1, 1], manager_requests=[n+2, 2], total_requests=[2*n+2, n+2],
                              clients=n+1, polls=statistics.median(int(r["b_polls"]) for r in pairs))))


def main(before_session=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path, help="Validate and summarize a full existing CSV without launching clients")
    for name in ("before", "after", "codex", "output"):
        parser.add_argument("--" + name, type=Path)
    parser.add_argument("--pilot", action="store_true", help="One AB and one BA, separately from the study")
    args = parser.parse_args()
    if args.report:
        return report(args.report)
    if not all((args.before, args.after, args.codex, args.output)):
        parser.error("Provide --before, --after, --codex and --output to run the experiment")
    binaries = {"A": args.before.resolve(strict=True), "B": args.after.resolve(strict=True)}
    codex = args.codex.resolve(strict=True)
    planned = schedule(args.pilot)
    rows = []
    with args.output.open("x", encoding="utf-8", newline="") as output:
        for i, (n, order) in enumerate(planned, 1):
            row = dict(pair=i, steps=n, order=order)
            for variant in order:
                # Optional host resource check outside the timed interval.
                if before_session:
                    before_session()
                observation = session(binaries[variant], codex, variant, n)
                print(f"{i}/{len(planned)} n={n} {variant} {observation}", flush=True)
                row.update({f"{variant.lower()}_{k}": v for k, v in observation.items()})
            if not rows:
                writer = csv.DictWriter(output, fieldnames=sorted(row))
                writer.writeheader()
            writer.writerow(row)
            output.flush()
            rows.append(row)
    if not args.pilot:
        return report(args.output)
    for n in (1, 4):
        pairs = [r for r in rows if r["steps"] == n]
        delta = [100 * (r["b_seconds"] / r["a_seconds"] - 1) for r in pairs]
        print(f"n={n} pairs={len(pairs)} median change {statistics.median(delta):+.1f}% "
              f"faster {sum(d < 0 for d in delta)}/{len(pairs)}")


if __name__ == "__main__":
    main()
