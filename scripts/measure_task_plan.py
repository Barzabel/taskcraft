"""Paired, offline MCP experiment. See docs/plan-experiment.md for the fixed protocol."""
import argparse
import csv
import hashlib
import json
import math
import os
import random
import shutil
import statistics
import subprocess
import tempfile
import time
from collections import defaultdict
from pathlib import Path
from unittest.mock import patch

from probe_coordination import DEFAULT_EXE, P, PROJECT, connected
from probe_mcp import McpStdioClient

SEED = 271226
SIZES = (1, 4, 12)
PAIRS = 40
BACKGROUND = 100


class Measured(McpStdioClient):
    """Same encoding as the probe client. Count bytes actually written and read."""
    sent = 0

    def request(self, method, params=None, timeout=120):
        # A long disk stall must stay in the distribution, not become a missing pair.
        return super().request(method, params, timeout)

    def _send(self, obj):
        line = (json.dumps(obj, ensure_ascii=False) + "\n").encode()
        self.sent += self.proc.stdin.write(line)
        self.proc.stdin.flush()


def seed(exe, data):
    with connected(exe, data) as c:
        c.call_tool("project_create", {"name": PROJECT})
        c.call_tool("task_create", dict(P, subject="Проверить заказ", description="Цена 100, скидка 10%.",
                                       status="backlog", work_type="analysis", priority="high"))
        c.call_tool("task_update", dict(P, id=1, result="Скидка теряется при обновлении.", status="completed"))
    batch = "".join(f"- Каталог, регион {i}\n    Проверить срок доставки.\n" for i in range(BACKGROUND))
    subprocess.run([exe, "--data-dir", data, "task", "import", PROJECT, "-"], input=batch.encode(),
                   cwd=data.parent, check=True, capture_output=True, timeout=120)


def fixture(size, verify, number):
    titles = ["Сохранить скидку", "Рассчитать доставку", "Обновить итог", "Сверить чек"]
    values = ["90", "5", "95", "оплачено"]
    steps = []
    markdown = []
    for i in range(size):
        offset, j = divmod(i, 4)
        after = [[], [], [i - 2, i - 1], [i - 1]][j]  # zero based
        subject = f"{titles[j]} для заказа {1000 + number * 3 + offset}"
        description = "Проверить корзину после обновления страницы."
        expected = values[j] if verify else None
        steps.append((subject, description, after, expected))
        markdown.extend([f"- [ ] {subject}", f"  {description}"])
        if after:
            markdown.append("  После: " + ", ".join(str(x + 1) for x in after))
        if verify:
            markdown.append("  Ожидается: " + expected)
    return steps, dict(P, parent=1, text="\n".join(markdown), verify=verify)


def original(client, steps):
    ids = []
    for subject, description, after, _ in steps:
        task = client.call_tool("task_create", dict(P, subject=subject, description=description,
                                status="backlog", priority="high", parent=1, blocked_by=[ids[i] for i in after]))
        ids.append(task["id"])
    for task_id, (_, _, _, expected) in zip(ids, steps):
        if expected is not None:
            client.call_tool("task_workflow", dict(P, id=task_id, action=dict(operation="start", expected=expected)))


def candidate(client, args):
    preview = client.call_tool("task_plan", args)
    result = client.call_tool("task_plan", dict(args, apply=preview["token"]))
    if not result["applied"]:
        raise AssertionError("plan not applied")


def interruptions(binaries, template, initial):
    """Disconnect a client at every tool boundary and reconnect as a new observer."""
    steps, args = fixture(4, True, 0)

    class Disconnected(Exception):
        pass

    for variant, limit in (("A", 8), ("B", 2)):
        for cut in range(limit + 1):
            with tempfile.TemporaryDirectory(dir=template.parent) as tmp:
                data = shutil.copytree(template, Path(tmp) / "projects")
                with connected(binaries[variant], data) as writer:
                    send = writer.call_tool
                    completed = 0

                    def stop_after_prefix(*params):
                        nonlocal completed
                        if completed == cut:
                            raise Disconnected
                        result = send(*params)
                        completed += 1
                        return result

                    with patch.object(writer, "call_tool", stop_after_prefix):
                        try:
                            if variant == "A":
                                original(writer, steps)
                            else:
                                candidate(writer, args)
                        except Disconnected:
                            assert cut < limit
                        else:
                            assert cut == limit
                        assert completed == cut
                with connected(binaries[variant], data) as observer:
                    saved = json.loads((data / PROJECT / "tasks.json").read_bytes())["tasks"]
                    assert saved[:len(initial)] == initial
                    tasks = [t for t in observer.call_tool("task_list", P) if t.get("parent") == 1]
                    queued = sum(bool(t.get("workflow")) and t["status"] == "pending" for t in tasks)
                    drafts = sum(not t.get("workflow") and t["status"] == "backlog" for t in tasks)
                    assert len(tasks) == drafts + queued == len(saved) - len(initial)
                    if variant == "A":
                        assert (len(tasks), queued) == (min(cut, 4), max(0, cut - 4))
                    else:
                        assert (len(tasks), queued) == ((0, 0) if cut < limit else (4, 4))
                    if cut == limit:
                        check(observer, data, steps, initial)
                    print(f"{variant} after {cut}/{limit} calls: {drafts} backlog, {queued} queued", flush=True)


def check(client, data, steps, initial):
    # Derive the target state from the workload, never from the plan preview.
    saved = json.loads((data / PROJECT / "tasks.json").read_bytes())["tasks"]
    assert saved[:len(initial)] == initial and len(initial) == BACKGROUND + 1
    assert len(saved) == len(initial) + len(steps)
    tasks = {t["id"]: t for t in client.call_tool("task_list", P)}
    first = len(initial) + 1
    for i, (subject, description, after, expected) in enumerate(steps):
        task = tasks[first + i]
        assert task["project"] == PROJECT and task["parent"] == 1
        assert (task["subject"], task["description"], task["priority"]) == (subject, description, "high")
        assert task["blocked_by"] == [first + j for j in after]
        assert task["blocks"] == [first + j for j, step in enumerate(steps) if i in step[2]]
        assert task["owner"] is None and not task["claimed_by"] and not task["human_accepted"]
        if expected is not None:
            assert (task["status"], task["work_type"]) == ("pending", "development")
            flow = task["workflow"]
            assert flow["expected"] == expected and not flow["candidate"] and not flow["attempts"]
        else:
            assert (task["status"], task["work_type"]) == ("backlog", "general") and not task.get("workflow")


def measure(exe, template, variant, steps, args, initial):
    with tempfile.TemporaryDirectory(dir=template.parent) as tmp:
        data = shutil.copytree(template, Path(tmp) / "projects")
        c = Measured(str(exe), str(data), cwd=tmp)
        try:
            c.request("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                     "clientInfo": {"name": "plan-bench", "version": "1"}})
            c.notify("notifications/initialized")
            tools = c.request("tools/list")["tools"]
            list_bytes = len(c.raw_lines[-1])
            assert ("task_plan" in {t["name"] for t in tools}) == (variant == "B")
            c.call_tool("task_get", dict(P, id=1))
            start_sent, start_read, start_id = c.sent, len(c.raw_lines), c._next_id
            start = time.perf_counter_ns()
            if variant == "A":
                original(c, steps)
            else:
                candidate(c, args)
            duration = time.perf_counter_ns() - start
            calls = c._next_id - start_id
            replies = c.raw_lines[start_read:]
            assert calls == len(replies) == (2 if variant == "B" else len(steps) * (1 + args["verify"]))
            metrics = dict(ns=duration, calls=calls, sent=c.sent - start_sent,
                           received=sum(map(len, replies)), tools=list_bytes)
            check(c, data, steps, initial)
            return metrics
        finally:
            c.close_and_check_exit()


def schedule(pairs):
    rng = random.Random(SEED)
    jobs = []
    for verify in (True, False):
        for size in SIZES:
            orders = ["AB", "BA"] * (pairs // 2)
            rng.shuffle(orders)
            jobs.extend((verify, size, number, order) for number, order in enumerate(orders))
    rng.shuffle(jobs)
    return jobs


def summary(rows, pairs):
    expected = schedule(pairs)
    observed = [(r["mode"] == "verify", int(r["size"]), int(r["pair"]), r["order"]) for r in rows]
    if observed != expected:
        raise ValueError("Incomplete pairs or unexpected assignment. Check --pairs and CSV order.")
    groups = defaultdict(list)
    for row in rows:
        assert row["mode"] in ("verify", "draft")
        for v in "AB":
            assert all(int(row[v + "_" + k]) > 0 for k in ("ns", "sent", "received", "tools"))
        assert int(row["A_calls"]) == int(row["size"]) * (1 + (row["mode"] == "verify"))
        assert int(row["B_calls"]) == 2
        groups[(row["mode"], int(row["size"]))].append(row)
    med = statistics.median
    rng = random.Random(SEED)
    for key, group in sorted(groups.items()):
        def values(field):
            return [int(r[field]) for r in group]

        n = len(group)
        assert len({r["pair"] for r in group}) == n and sum(r["order"] == "AB" for r in group) * 2 == n
        a, b = ([x / 1e6 for x in values(v + "_ns")] for v in "AB")
        changes = [100 * (y / x - 1) for x, y in zip(a, b)]
        bootstrap = sorted(med(rng.choices(changes, k=n)) for _ in range(10000))
        stats = {"mode": key[0], "size": key[1], "pairs": n, "median_ms": [med(a), med(b)],
                 "p95_ms": [sorted(x)[math.ceil(.95 * n) - 1] for x in (a, b)],
                 "paired_ms": med([y - x for x, y in zip(a, b)]), "paired_pct": med(changes),
                 "ci95_pct": [bootstrap[249], bootstrap[9749]]}
        for field in ("calls", "sent", "received", "tools"):
            stats[field] = [med(values(v + "_" + field)) for v in "AB"]
        print(json.dumps(stats))


def run(args):
    if not __debug__:
        raise RuntimeError("Run without -O so validation remains enabled")
    if args.pairs <= 0 or args.pairs % 2:
        raise ValueError("Provide a positive even pair count")
    if args.report:
        with args.report.open(encoding="utf-8", newline="") as stream:
            return summary(list(csv.DictReader(stream)), args.pairs)
    if not args.baseline or not (args.output or args.interruptions):
        raise ValueError("Provide --baseline and either --output or --interruptions")
    if args.output and args.output.exists():
        raise FileExistsError(args.output)
    binaries = {"A": args.baseline.resolve(strict=True), "B": args.candidate.resolve(strict=True)}
    for label, binary in binaries.items():
        print(label, hashlib.sha256(binary.read_bytes()).hexdigest(), flush=True)
    jobs, rows = schedule(args.pairs), []
    with tempfile.TemporaryDirectory(prefix="plan-bench-") as directory:
        root = Path(directory)
        template = root / "template"
        template.mkdir()
        env = {k: os.environ[k] for k in ("SystemRoot", "SYSTEMROOT", "PATH") if k in os.environ}
        env.update(TEMP=directory, TMP=directory, TMPDIR=directory, TASKCRAFT_LOCAL_DIR=str(root / "local"))
        with patch.dict(os.environ, env, clear=True):
            seed(binaries["A"], template)
            initial = json.loads((template / PROJECT / "tasks.json").read_bytes())["tasks"]
            if args.interruptions:
                return interruptions(binaries, template, initial)
            for index, (verify, size, number, order) in enumerate(jobs, 1):
                steps, request = fixture(size, verify, number)
                row = dict(mode="verify" if verify else "draft", size=size, pair=number, order=order)
                for variant in order:
                    m = measure(binaries[variant], template, variant, steps, request, initial)
                    row.update({f"{variant}_{field}": value for field, value in m.items()})
                rows.append(row)
                if index % 20 == 0:
                    print(f"Validated {index}/{len(jobs)} pairs", flush=True)
    with args.output.open("x", encoding="utf-8", newline="") as stream:
        writer = csv.DictWriter(stream, fieldnames=list(rows[0]), lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)
    summary(rows, args.pairs)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--candidate", type=Path, default=Path(DEFAULT_EXE))
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--output", type=Path, help="New CSV for paired results")
    mode.add_argument("--report", type=Path, help="Recompute summary from a completed CSV")
    mode.add_argument("--interruptions", action="store_true", help="Check all MCP call boundaries separately")
    parser.add_argument("--pairs", type=int, default=PAIRS, help="Per group. Use 2 for a smoke run.")
    run(parser.parse_args())
