"""Paired MCP reads of immutable fixtures. See docs/plan-review.md for the protocol."""
import argparse
import csv
import hashlib
import json
import math
import random
import statistics
import time
from collections import defaultdict
from contextlib import contextmanager
from pathlib import Path

from measure_task_plan import Measured
from plan_review_fixture import fixture, validate, workspace
from probe_coordination import DEFAULT_EXE, connected

SEED = 271227
PROTOCOL = "2025-06-18"
GROUPS = [(n, background) for n in (1, 4, 12) for background in (0, 100)]


def baseline(tasks, project):
    """Reduce only the public fields available in A. No hidden session access."""
    completed = {t["id"] for t in tasks if t["status"] == "completed"}
    children = []
    for t in tasks:
        if t.get("parent") != 1:
            continue
        child = {k: t[k] for k in ("id", "subject", "status", "work_type", "human_accepted")}
        check = "none"
        if flow := t.get("workflow"):
            attempts = flow["attempts"]
            assert all("session" not in a for a in attempts)
            if not flow.get("candidate"):
                outcomes = [a["outcome"] for a in attempts if a["outcome"] in ("failed", "passed")]
                if outcomes:
                    check = "changes_requested" if outcomes[-1] == "failed" else "previous_report"
                else:
                    check = "development"
            else:
                # All measured histories have well-formed submissions from distinct sessions.
                active = flow["candidate"]
                latest = max(i for i, a in enumerate(attempts) if a["outcome"] == "submitted")
                dev = attempts[latest]
                assert (active["developer"], active["revision"]) == (dev["agent"], dev["revision"])
                check = "previous_report" if any(a.get("report") for a in attempts[:latest]) else "awaiting_test"
                if latest + 1 < len(attempts):
                    qa = attempts[-1]
                    report = qa["report"]
                    assert qa["work_type"] == "testing" and qa["agent"] != dev["agent"]
                    assert qa["outcome"] == "passed" and qa["revision"] == report["revision"] == dev["revision"]
                    assert report["check"] and report["exit_code"] == 0
                    assert report["observed"].strip() == flow["expected"].strip()
                    check = "passed"
                    child["check_source"] = "cli" if qa["captured_by_cli"] else "external"
        blockers = sorted(set(t["blocked_by"]) - completed)
        blocked = t["status"] == "blocked" or bool(blockers)
        attention = (blocked or t["status"] == "review" or check in ("previous_report", "changes_requested")
                     or t["id"] in completed and not t["human_accepted"]
                     or t["work_type"] == "acceptance" and t["status"] in ("pending", "in_progress")
                     and not t["human_accepted"])
        children.append(dict(child, check=check, blockers=blockers, blocked=blocked, needs_attention=attention))
    return dict(project=project, parent=1, total=len(children), children=children,
                completed=sum(t["id"] in completed for t in children),
                verified=sum(t["check"] == "passed" for t in children),
                accepted=sum(t["human_accepted"] for t in children),
                blocked=sum(t["blocked"] for t in children),
                attention=sum(t["needs_attention"] for t in children))


@contextmanager
def server(exe, root, variant, protocol):
    c = Measured(str(exe), str(root / "projects"), cwd=str(root))
    try:
        info = c.request("initialize", dict(protocolVersion=protocol, capabilities={},
                                           clientInfo=dict(name="plan-review", version="1")))
        assert info["protocolVersion"] == protocol, info["protocolVersion"]
        c.notify("notifications/initialized")
        before = c.sent
        names = {t["name"] for t in c.request("tools/list", {})["tools"]}
        assert ("task_plan_review" in names) == (variant == "B")
        yield c, c.sent - before + len(c.raw_lines[-1])
    finally:
        c.close_and_check_exit()


def read(server_info, variant, project, steps):
    c, tools = server_info
    tool, args = (("task_list", dict(project=project)) if variant == "A" else
                  ("task_plan_review", dict(project=project, parent=1)))
    c.raw_lines.clear()
    before = c.sent
    start = time.perf_counter_ns()
    value = c.call_tool(tool, args)
    elapsed = time.perf_counter_ns() - start
    reply, = c.raw_lines
    metrics = dict(ns=elapsed, sent=c.sent - before, received=len(reply), tools=tools,
                   structured=int("structuredContent" in json.loads(reply)["result"]))
    if variant == "A":
        value = baseline(value, project)
    validate(value, project, steps)
    return metrics


def schedule(pairs):
    rng = random.Random(SEED)
    jobs = []
    for size, background in GROUPS:
        orders = ["AB", "BA"] * (pairs // 2)
        rng.shuffle(orders)
        jobs.extend((size, background, n, order) for n, order in enumerate(orders))
    rng.shuffle(jobs)
    return jobs


def summary(rows, pairs):
    order = [(int(r["size"]), int(r["background"]), int(r["pair"]), r["order"]) for r in rows]
    if order != schedule(pairs) or len({r["protocol"] for r in rows}) != 1:
        raise ValueError("Check CSV order, protocol and --pairs")
    groups = defaultdict(list)
    for r in rows:
        for variant in "AB":
            assert all(int(r[variant + "_" + k]) > 0 for k in ("ns", "sent", "received", "tools"))
            assert int(r[variant + "_structured"]) in (0, 1)
        groups[int(r["size"]), int(r["background"])].append(r)
    med = statistics.median
    rng = random.Random(SEED)
    for (size, background), group in sorted(groups.items()):
        def values(key):
            return [[int(r[v + "_" + key]) for r in group] for v in "AB"]

        a, b = ([x / 1e6 for x in series] for series in values("ns"))
        changes = [100 * (y / x - 1) for x, y in zip(a, b)]
        ci = sorted(med(rng.choices(changes, k=pairs)) for _ in range(10_000))
        wire = [[x + y for x, y in zip(tx, rx)] for tx, rx in zip(values("sent"), values("received"))]
        delta = [y - x for x, y in zip(*wire)]
        print(json.dumps(dict(size=size, background=background, pairs=pairs, protocol=group[0]["protocol"],
                              wire=list(map(med, wire)), paired_bytes=med(delta),
                              wire_pct=med(100 * d / x for d, x in zip(delta, wire[0])),
                              tools=list(map(med, values("tools"))), structured=list(map(med, values("structured"))),
                              median_ms=[med(a), med(b)], p95_ms=[sorted(x)[math.ceil(.95 * pairs)-1] for x in (a, b)],
                              paired_ms=med(y - x for x, y in zip(a, b)), paired_pct=med(changes),
                              ci95_pct=[ci[249], ci[9749]])))


def board_bytes(a, b, root, projects):
    """Cost of the existing five-second poll, excluding HTTP headers."""
    from board_fixture import local_board
    from probe_ui import http

    before = {}
    for binary in (a, b):
        with local_board(binary, root) as port:
            for (size, background), (project, steps, path, initial) in projects.items():
                status, _, body = http("GET", f"/api/tasks?project={project}&attention=1", port)
                assert status == 200 and path.read_bytes() == initial
                snapshot = json.loads(body)
                if binary == a:
                    assert "plan_review" not in snapshot
                    before[project] = snapshot, len(body)
                    continue
                original, n = before[project]
                assert len(snapshot.pop("plan_review")) == len(steps) and original == snapshot
                print(json.dumps(dict(size=size, background=background, before=n,
                                      after=len(body), extra=len(body) - n)))


def run(args):
    if not __debug__ or args.pairs <= 0 or args.pairs % 2:
        raise ValueError("Use a positive even pair count and do not disable assertions")
    if args.report:
        with args.report.open(encoding="utf-8", newline="") as stream:
            return summary(list(csv.DictReader(stream)), args.pairs)
    if not args.baseline or args.output and args.output.exists():
        raise ValueError("Provide --baseline and a new CSV path for --output")
    a, b = (path.resolve(strict=True) for path in (args.baseline, args.candidate))
    for label, binary in zip("AB", (a, b)):
        print(label, hashlib.sha256(binary.read_bytes()).hexdigest(), flush=True)
    rows = []
    with workspace() as root:
        projects = {}
        with connected(a, root / "projects") as starter:
            for size, background in GROUPS:
                project = f"shop{size:02}{background:03}"
                path, steps = fixture(starter, root, project, size, background)
                projects[size, background] = project, steps, path, path.read_bytes()
        if args.board_bytes:
            return board_bytes(a, b, root, projects)
        with server(a, root, "A", args.protocol) as left, server(b, root, "B", args.protocol) as right:
            clients = {"A": left, "B": right}
            for size, background, number, order in schedule(args.pairs):
                project, steps, _, _ = projects[size, background]
                row = dict(size=size, background=background, pair=number, order=order, protocol=args.protocol)
                for v in order:
                    result = read(clients[v], v, project, steps)
                    row.update({f"{v}_{key}": val for key, val in result.items()})
                rows.append(row)
        assert all(path.read_bytes() == initial for _, _, path, initial in projects.values())
    with args.output.open("x", encoding="utf-8", newline="") as stream:
        writer = csv.DictWriter(stream, fieldnames=list(rows[0]), lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)
    summary(rows, args.pairs)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--candidate", type=Path, default=Path(DEFAULT_EXE))
    parser.add_argument("--pairs", type=int, default=40)
    parser.add_argument("--protocol", default=PROTOCOL)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--output", type=Path)
    mode.add_argument("--report", type=Path)
    mode.add_argument("--board-bytes", action="store_true", help="Compare the response body for a single poll")
    run(parser.parse_args())
