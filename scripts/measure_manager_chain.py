"""Paired offline test of the board's explicit dependency approvals.

A is the published ready-only build. B approves all offered successors once.
Only local CLI processes and fixed client replies are used. See
docs/manager-chain-experiment.md for the protocol and interpretation.
"""
import argparse
import csv
import json
import math
import statistics
import time
from collections import Counter
from datetime import datetime
from pathlib import Path

from board_fixture import local_board
from plan_review_fixture import workspace
from probe_board_manager import prepare_profiles, request, terminal
from probe_coordination import P, PROJECT, connected

# id 1 is the coordinator. Each tuple defines profile and required input ids.
# The last case starts with a previously delivered #2.
TYPES = {"analysis": "analysis", "dev": "development", "qa": "testing", "design": "design"}
CASES = (
    ("two", [("dev",), ("qa", 2)]),
    ("three", [("analysis",), ("dev", 2), ("qa", 3)]),
    ("four", [("analysis",), ("design", 2), ("dev", 3), ("qa", 4)]),
    ("join2", [("analysis",), ("dev",), ("qa", 2, 3)]),
    ("join3", [("analysis",), ("design",), ("dev",), ("qa", 2, 3, 4)]),
    ("split", [("dev",), ("analysis", 2), ("qa", 2)]),
    ("diamond", [("analysis",), ("dev", 2), ("design", 2), ("qa", 3, 4)]),
    ("independent", [("analysis",), ("dev",), ("design", 2), ("qa", 3)]),
    ("unequal", [("analysis",), ("dev", 2), ("design", 2), ("dev", 4), ("qa", 3, 5)]),
    ("closed", [("analysis",), ("dev",), ("qa", 2, 3)]),
)


def graph(case):
    name, rows = case
    return {i: row for i, row in enumerate(rows, 2) if name != "closed" or i != 2}


def waves(case):
    """Independent expected frontiers for A, excluding a pre-closed input."""
    left = graph(case)
    batches = []
    while left:
        ready = {i for i, (_, *deps) in left.items() if left.keys().isdisjoint(deps)}
        assert ready, "cyclic fixture"
        batches.append(ready)
        for i in ready:
            del left[i]
    return batches


def prepare(exe, root, case):
    name, rows = case
    with connected(exe, root / "projects") as admin:
        admin.call_tool("project_create", {"name": PROJECT})
        admin.call_tool("task_create", dict(P, subject="Check basket totals", work_type="coordination"))
        for i, (role, *deps) in enumerate(rows, 2):
            done = name == "closed" and i == 2
            admin.call_tool("task_create", dict(P, subject=f"Step {i} {role}", work_type=TYPES[role],
                                                parent=1, blocked_by=deps, status="completed" if done else "pending"))
            if done:
                admin.call_tool("task_update", dict(P, id=i, result="Already delivered"))
        admin.call_tool("task_create", dict(P, subject="Outside this plan", work_type="development"))
    config = prepare_profiles(root, range(2, 2 + len(rows)), design=True)
    for role in TYPES:
        (root / role / "mode").write_text("chain")
    return config


def saved(root):
    return json.loads((root / "projects" / PROJECT / "tasks.json").read_bytes())


def jobs(root):
    path, = (root / "local").rglob("dispatch.json")
    return json.loads(path.read_bytes())


def launches(root):
    return Counter({p.parent.relative_to(root).as_posix(): len(p.read_text().splitlines())
                    for p in root.rglob("launches")})


def stamp(value):
    dt = datetime.fromisoformat(value.replace("Z", "+00:00"))
    assert dt.tzinfo is not None
    return dt


def verify(root, case, variant, starts):
    steps = graph(case)
    record = saved(root)
    tasks = {t["id"]: t for t in record["tasks"]}
    history = record["work"]["assignments"]
    journal = jobs(root)
    assert all(not t["human_accepted"] and not t["claimed_by"] for t in tasks.values())
    assert tasks[1]["status"] == "pending" and tasks[1]["work_type"] == "coordination"
    assert tasks[max(tasks)]["status"] == "pending" and not tasks[max(tasks)]["result"]
    if case[0] == "closed":
        assert tasks[2]["status"] == "completed" and tasks[2]["result"] == "Already delivered"
    assert set(map(int, history)) == {1, *steps}
    assert len(history["1"]) == starts
    assert all(a["outcome"] == "→ coordination" and "result from fixture" in a["notes"][-1]
               for a in history["1"])
    actual = launches(root)
    expected = Counter(row[0] for row in steps.values())
    assert actual == expected + Counter({".": starts}), actual
    assert sorted(j["task_id"] for j in journal) == sorted(steps)
    position = {j["task_id"]: index for index, j in enumerate(journal)}
    if variant == "B":
        assert len({j["board_run"] for j in journal}) == 1 and all(j["board_result"] for j in journal)
    gaps, results = [], {}
    for job in journal:
        i = job["task_id"]
        role, *deps = steps[i]
        attempt, = history[str(i)]
        assert job["agent"] == job["profile"] == attempt["agent"] == role
        assert job["expected_attempt"] == attempt["number"] == 1
        assert job["worker_generation"] == attempt["runner_registration_id"]
        assert job["state"] == attempt["outcome"] == tasks[i]["status"] == "completed"
        assert attempt["work_type"] == tasks[i]["work_type"] == TYPES[role]
        assert "saved by " + role in tasks[i]["result"]
        results[i] = (attempt["agent"], tasks[i]["work_type"], tasks[i]["status"], tasks[i]["result"])
        inputs = [p for p in deps if p in steps]
        if inputs:
            # The journal also checks causal order when timestamps tie.
            assert all(position[p] < position[i] for p in inputs)
            last = max(stamp(history[str(p)][0]["ended_at"]) for p in inputs)
            gap = (stamp(attempt["started_at"]) - last).total_seconds()
            assert gap >= 0 and gap.is_integer(), (i, gap)
            gaps.append((i, int(gap)))
    return results, dict(trace="|".join(str(j["task_id"]) for j in journal),
                         workers=sum(actual.values()) - actual["."], managers=actual["."],
                         gaps_s="|".join(f"{i}={gap}" for i, gap in sorted(gaps)))


def run(exe, case, variant):
    with workspace() as root:
        config = prepare(exe, root, case)
        batches = waves(case)
        all_steps = graph(case)
        starts = len(batches) if variant == "A" else 1
        with local_board(exe, root, manager_config=config) as port:
            assert request(port)["manager"]["run"] is None
            start = time.perf_counter()
            for batch in batches[:starts]:
                preview = request(port, dict(action="preview"))
                rows = preview["plan"]["steps"]
                assert {r["id"] for r in rows if r["profile"]} == batch
                payload = dict(action="start", token=preview["token"])
                approved = batch
                if variant == "B":
                    later = [r["id"] for r in rows if r.get("later")]
                    assert set(later) == all_steps.keys() - batch
                    payload["deferred"] = later
                    approved = set(all_steps)
                request(port, payload)
                run_state = terminal(port)
                assert run_state["phase"] == "done" and run_state["summary"] == "result from fixture", run_state
                assert {r["id"] for r in run_state["steps"] if r["state"] == "completed"} == approved
            elapsed = time.perf_counter() - start
        results, counters = verify(root, case, variant, starts)
        return results, dict(starts=starts, seconds=round(elapsed, 6), **counters)


def report(path):
    with path.open(encoding="utf-8-sig", newline="") as src:
        rows = list(csv.DictReader(src))
    if len(rows) != len(CASES):
        raise ValueError("Missing or extra pairs")
    gaps = {"a": [], "b": []}
    totals = Counter()
    ratios = []
    for index, (case, row) in enumerate(zip(CASES, rows), 1):
        order = "AB" if index % 2 else "BA"
        assert (int(row["pair"]), row["case"], row["order"]) == (index, case[0], order)
        steps = graph(case)
        assert int(row["matched"]) == len(steps)
        for key in ("a", "b"):
            seconds = float(row[key + "_seconds"])
            assert math.isfinite(seconds) and seconds > 0
            sessions = len(waves(case)) if key == "a" else 1
            for field, expected in (("workers", len(steps)), ("managers", sessions), ("starts", sessions)):
                assert int(row[key + "_" + field]) == expected
                totals[key + "_" + field] += expected
            trace = list(map(int, row[key + "_trace"].split("|")))
            assert sorted(trace) == sorted(steps)
            assert all(trace.index(p) < trace.index(i) for i, (_, *deps) in steps.items() for p in deps if p in steps)
            values = [list(map(int, item.split("="))) for item in row[key + "_gaps_s"].split("|")]
            assert [i for i, n in values if n >= 0] == sorted(set(steps) - waves(case)[0])
            assert all(n >= 0 for i, n in values)
            gaps[key].extend(n for _, n in values)
        ratios.append(100 * (float(row["b_seconds"]) / float(row["a_seconds"]) - 1))
    med = statistics.median
    durations = {k: med(float(r[k + "_seconds"]) for r in rows) for k in ("a", "b")}
    by_order = {order: med(d for d, r in zip(ratios, rows) if r["order"] == order) for order in ["AB", "BA"]}
    print(json.dumps(dict(pairs=len(rows), matched=totals["a_workers"], counts=totals, median_s=durations,
                          faster=sum(d < 0 for d in ratios), median_delta_pct=med(ratios), by_order=by_order,
                          handoffs=len(gaps["a"]), median_gap_s={k: med(v) for k, v in gaps.items()},
                          gap_counts={k: Counter(v) for k, v in gaps.items()})))


def main(before_session=None):
    if not __debug__:
        raise RuntimeError("Run without -O so validation remains enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("before", "after", "output", "report"):
        parser.add_argument("--" + name, type=Path)
    parser.add_argument("--pilot", action="store_true", help="Separate smoke test of two plans")
    args = parser.parse_args()
    if args.report:
        return report(args.report)
    if not all((args.before, args.after, args.output)):
        parser.error("Provide --before, --after and a new --output CSV")
    binaries = {"A": args.before.resolve(strict=True), "B": args.after.resolve(strict=True)}
    if binaries["A"].samefile(binaries["B"]):
        parser.error("Use two distinct builds")
    with args.output.open("x", encoding="utf-8", newline="") as output:
        for index, case in enumerate(CASES, 1):
            if args.pilot and index not in (1, 10):
                continue
            order = "AB" if index % 2 else "BA"
            row = dict(pair=index, case=case[0], order=order)
            saved_results = {}
            for variant in order:
                if before_session:
                    before_session()
                print(f"{index} {case[0]} {variant}", flush=True)
                results, data = run(binaries[variant], case, variant)
                saved_results[variant] = results
                row.update({variant.lower() + "_" + key: value for key, value in data.items()})
            assert saved_results["A"] == saved_results["B"], case[0]
            row["matched"] = len(saved_results["A"])
            if index == 1:
                writer = csv.DictWriter(output, fieldnames=sorted(row), lineterminator="\n")
                writer.writeheader()
            writer.writerow(row)
            output.flush()
    if not args.pilot:
        report(args.output)


if __name__ == "__main__":
    main()
