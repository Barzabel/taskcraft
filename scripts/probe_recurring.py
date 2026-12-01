#!/usr/bin/env python3
"""PROBE #80: recurring tasks — `repeat`, one spawned instance per completed cycle, reopen safety.

Scenario: `task create --repeat 7d` → list marker + `--recurring` filter → comment/result on the
cycle → `task update --status completed` spawns EXACTLY ONE pending instance (`recurring_from`,
owner/priority/work_type/repeat copied, result/claims/`blocked_by` cleared) → old cycle keeps its
result, comments and journal line → reopen + re-complete does not duplicate → `--repeat off`
stops generation → `--repeat-anchor scheduled` and the refusal texts → legacy `tasks.json`
without `repeat` reads and is not rewritten → MCP `task_get`/`task_list` return the rule
(tool count unchanged).

The probe owns a temporary data dir (TASKCRAFT_DATA_DIR) and never touches the repository
`data\\` directory or the live board on 127.0.0.1:7878.

Usage:
    python scripts/probe_recurring.py
    python scripts/probe_recurring.py --exe <path> --keep-data

Exit code 0 and 'PROBE RECURRING OK' = success. Requires Python 3.10+, stdlib only.
"""

import argparse
import json
import os
import queue
import shutil
import subprocess
import sys
import tempfile
import threading
from pathlib import Path

DEFAULT_EXE = str(
    Path(__file__).resolve().parent.parent / "target" / "release" / "taskcraft-cli.exe"
)
EXPECTED_TOOLS = 24  # #80 adds no MCP tool (`repeat` rides on the task shape); #85 added task_review
WEEKLY = {"interval_days": 7, "anchor": "completion"}

results: list[tuple[bool, str]] = []


def check(name: str, ok: bool, detail: str = "") -> None:
    results.append((ok, name))
    print(f"{'PASS' if ok else 'FAIL'}  {name}" + ("" if ok else f"  <- {detail}"))


class ProbeError(Exception):
    pass


def run_cli(exe: str, data_dir: str, *args: str):
    env = dict(os.environ)
    env["TASKCRAFT_DATA_DIR"] = data_dir
    proc = subprocess.run(
        [exe, *args], capture_output=True, env=env, cwd=str(Path(exe).parent)
    )
    return (
        proc.returncode,
        proc.stdout.decode("utf-8", errors="replace"),
        proc.stderr.decode("utf-8", errors="replace"),
    )


class McpStdioClient:
    """Newline-delimited JSON-RPC over stdio (same framing as probe_mcp.py)."""

    def __init__(self, exe: str, data_dir: str):
        env = dict(os.environ)
        env["TASKCRAFT_DATA_DIR"] = data_dir
        self.proc = subprocess.Popen(
            [exe, "mcp"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=env,
            cwd=str(Path(exe).parent),
        )
        self._pending: dict[int, queue.Queue] = {}
        self._lock = threading.Lock()
        self._next_id = 0
        threading.Thread(target=self._read_stdout, daemon=True).start()

    def _read_stdout(self):
        for raw in self.proc.stdout:
            line = raw.decode("utf-8", errors="replace").strip()
            if not line:
                continue
            try:
                msg = json.loads(line)
            except json.JSONDecodeError:
                continue
            rid = msg.get("id")
            if rid is None:
                continue
            with self._lock:
                q = self._pending.get(rid)
            if q is not None:
                q.put(msg)

    def _send(self, obj: dict):
        self.proc.stdin.write((json.dumps(obj, ensure_ascii=False) + "\n").encode("utf-8"))
        self.proc.stdin.flush()

    def notify(self, method: str, params: dict | None = None):
        msg = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            msg["params"] = params
        self._send(msg)

    def request(self, method: str, params: dict | None = None, timeout: float = 30.0) -> dict:
        with self._lock:
            self._next_id += 1
            rid = self._next_id
            q: queue.Queue = queue.Queue()
            self._pending[rid] = q
        msg = {"jsonrpc": "2.0", "id": rid, "method": method}
        if params is not None:
            msg["params"] = params
        self._send(msg)
        try:
            resp = q.get(timeout=timeout)
        except queue.Empty:
            raise ProbeError(f"timeout waiting for response to {method}")
        finally:
            with self._lock:
                self._pending.pop(rid, None)
        if "error" in resp:
            raise ProbeError(f"{method} returned JSON-RPC error: {resp['error']}")
        return resp["result"]

    def call_tool(self, name: str, arguments: dict):
        result = self.request("tools/call", {"name": name, "arguments": arguments})
        if result.get("isError"):
            raise ProbeError(f"tool {name} unexpectedly returned isError: {result}")
        texts = [c.get("text", "") for c in result.get("content", []) if c.get("type") == "text"]
        if not texts:
            raise ProbeError(f"tool {name}: no text content: {result}")
        return json.loads(texts[0])

    def stop(self):
        try:
            self.proc.stdin.close()
        except Exception:
            pass
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()  # our own child only


def tasks_json(data_dir: str, project: str = "probe") -> dict:
    return json.loads(
        (Path(data_dir) / project / "tasks.json").read_text(encoding="utf-8")
    )


def create_task(exe: str, data_dir: str, *args: str) -> int:
    """Create a probe task and return its id (parsed from `#<id> [status] subject`)."""
    code, out, err = run_cli(exe, data_dir, "task", "create", "probe", *args)
    if code != 0:
        raise ProbeError(f"create {' '.join(args)} failed: {out}{err}")
    return int(out.splitlines()[0].split("#")[1].split(" ")[0])


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", default=DEFAULT_EXE)
    parser.add_argument("--keep-data", action="store_true")
    args = parser.parse_args()

    if not os.path.isfile(args.exe):
        print(f"FAIL  exe not found: {args.exe} (run cargo build --release first)")
        return 1

    work = Path(tempfile.mkdtemp(prefix="taskcraft-recurring-"))
    data_dir = str(work / "data")
    store = None
    try:
        code, out, err = run_cli(args.exe, data_dir, "project", "create", "probe")
        check("project create", code == 0, out + err)
        code, out, err = run_cli(
            args.exe, data_dir, "task", "create", "probe", "weekly audit",
            "--description", "сверить логи", "--priority", "high", "--repeat", "7d",
        )
        check(
            "task create --repeat 7d persists the rule",
            code == 0 and "repeat: 7d (anchor completion)" in out,
            out + err,
        )
        record = tasks_json(data_dir)["tasks"][0]
        check(
            "tasks.json carries {interval_days, anchor} and recurring_from: null",
            record["repeat"] == WEEKLY and record["recurring_from"] is None,
            json.dumps(record.get("repeat"), ensure_ascii=False),
        )

        code, out, err = run_cli(args.exe, data_dir, "task", "list", "probe")
        check(
            "task list marks the recurring task",
            code == 0 and "[repeat 7d]" in out,
            out + err,
        )
        one_off = create_task(args.exe, data_dir, "one-off chore")
        code, out, err = run_cli(args.exe, data_dir, "task", "list", "probe", "--recurring")
        check(
            "--recurring filter returns only recurring tasks",
            code == 0 and "weekly audit" in out and "one-off chore" not in out,
            out + err,
        )

        # cycle history: a comment and a result belong to the closed instance
        run_cli(
            args.exe, data_dir, "task", "comment", "add", "probe", "1",
            "--author", "human", "--role", "человек", "--text", "цикл 1 закрыт",
        )
        run_cli(args.exe, data_dir, "task", "update", "probe", "1", "--result", "итог цикла 1")
        code, out, err = run_cli(
            args.exe, data_dir, "task", "update", "probe", "1", "--status", "completed"
        )
        check("completion exits 0", code == 0, out + err)

        data = tasks_json(data_dir)
        tasks = {t["id"]: t for t in data["tasks"]}
        spawned_id = next(t["id"] for t in data["tasks"] if t.get("recurring_from") == 1)
        check(
            "exactly one next instance is generated",
            sorted(tasks) == [1, one_off, spawned_id] and data["next_id"] == spawned_id + 1,
            str(sorted(tasks)),
        )
        spawned = tasks.get(spawned_id, {})
        check(
            "next instance: pending, linked, copied fields, cleared claims/history",
            spawned.get("status") == "pending"
            and spawned.get("recurring_from") == 1
            and spawned.get("subject") == "weekly audit"
            and spawned.get("description") == "сверить логи"
            and spawned.get("priority") == "high"
            and spawned.get("repeat") == WEEKLY
            and spawned.get("result") == ""
            and spawned.get("blocked_by") == []
            and spawned.get("attachments") == []
            and spawned.get("claimed_by") is None
            and spawned.get("human_accepted") is False,
            json.dumps(spawned, ensure_ascii=False)[:400],
        )
        closed = tasks.get(1, {})
        check(
            "closed cycle keeps its own result and repeat",
            closed.get("status") == "completed"
            and closed.get("result") == "итог цикла 1"
            and closed.get("repeat") == WEEKLY,
            json.dumps(closed, ensure_ascii=False)[:300],
        )
        code, out, err = run_cli(args.exe, data_dir, "task", "comment", "list", "probe", "1")
        check("comments stay on the closed instance", code == 0 and "цикл 1 закрыт" in out, out + err)
        code, out, err = run_cli(args.exe, data_dir, "journal", "read", "probe")
        check(
            "generation is journaled",
            code == 0 and f"next instance #{spawned_id}" in out,
            out + err,
        )

        # reopen + re-complete: the existing link suppresses a duplicate
        run_cli(args.exe, data_dir, "task", "update", "probe", "1", "--status", "pending")
        run_cli(args.exe, data_dir, "task", "update", "probe", "1", "--status", "in_progress")
        run_cli(args.exe, data_dir, "task", "update", "probe", "1", "--status", "completed")
        check(
            "reopen + re-complete does not duplicate the instance",
            sorted(t["id"] for t in tasks_json(data_dir)["tasks"]) == [1, one_off, spawned_id],
            str(sorted(t["id"] for t in tasks_json(data_dir)["tasks"])),
        )

        # a non-recurring task never spawns
        run_cli(args.exe, data_dir, "task", "update", "probe", str(one_off), "--status", "completed")
        check(
            "task without repeat spawns nothing",
            sorted(t["id"] for t in tasks_json(data_dir)["tasks"]) == [1, one_off, spawned_id],
            str(sorted(t["id"] for t in tasks_json(data_dir)["tasks"])),
        )

        # --repeat off stops the recurrence
        code, out, err = run_cli(
            args.exe, data_dir, "task", "update", "probe", str(spawned_id), "--repeat", "off"
        )
        check(
            "--repeat off clears the rule",
            code == 0 and "repeat:" not in out,
            out + err,
        )
        run_cli(
            args.exe, data_dir, "task", "update", "probe", str(spawned_id), "--status", "completed"
        )
        check(
            "after off the completion generates nothing",
            sorted(t["id"] for t in tasks_json(data_dir)["tasks"]) == [1, one_off, spawned_id],
            str(sorted(t["id"] for t in tasks_json(data_dir)["tasks"])),
        )

        # anchor and refusals
        scheduled = create_task(
            args.exe, data_dir, "scheduled audit",
            "--repeat", "30d", "--repeat-anchor", "scheduled",
        )
        code, out, err = run_cli(args.exe, data_dir, "task", "get", "probe", str(scheduled))
        check(
            "--repeat-anchor scheduled is recorded",
            code == 0 and "repeat: 30d (anchor scheduled)" in out,
            out + err,
        )
        # #91/D1: любое невалидное правило отклоняется ДО создания задачи.
        tasks_before = (Path(data_dir) / "probe" / "tasks.json").read_bytes()
        code, out, err = run_cli(args.exe, data_dir, "task", "create", "probe", "bad", "--repeat", "0d")
        check(
            "zero interval refused",
            code != 0 and "invalid repeat interval: 0 (allowed: 1..365 days)" in (out + err),
            out + err,
        )
        tasks_path = Path(data_dir) / "probe" / "tasks.json"
        list_before = sorted(t["id"] for t in tasks_json(data_dir)["tasks"])
        d1_ok = tasks_path.read_bytes() == tasks_before
        for bad in ("0d", "abc", "-1d", "366", "неделя"):
            code, out, err = run_cli(
                args.exe, data_dir, "task", "create", "probe", "bad", "--repeat", bad
            )
            d1_ok = d1_ok and code != 0
            d1_ok = d1_ok and tasks_path.read_bytes() == tasks_before
            d1_ok = d1_ok and sorted(t["id"] for t in tasks_json(data_dir)["tasks"]) == list_before
        code, out, err = run_cli(
            args.exe, data_dir, "task", "create", "probe", "bad",
            "--repeat", "7d", "--repeat-anchor", "weekly",
        )
        d1_ok = (
            d1_ok
            and code != 0
            and "invalid repeat anchor" in (out + err)
            and tasks_path.read_bytes() == tasks_before
        )
        # anchor без --repeat тоже не должен создавать задачу
        code, out, err = run_cli(
            args.exe, data_dir, "task", "create", "probe", "bad",
            "--repeat-anchor", "scheduled",
        )
        d1_ok = (
            d1_ok
            and code != 0
            and "--repeat-anchor requires --repeat" in (out + err)
            and tasks_path.read_bytes() == tasks_before
            and sorted(t["id"] for t in tasks_json(data_dir)["tasks"]) == list_before
        )
        check("D1 (#91): невалидный repeat/anchor не создаёт задачу (tasks.json байт-в-байт)", d1_ok)
        code, out, err = run_cli(args.exe, data_dir, "task", "create", "probe", "bad", "--repeat", "неделя")
        check(
            "non-numeric repeat refused",
            code != 0 and "invalid repeat: 'неделя'" in (out + err),
            out + err,
        )
        code, out, err = run_cli(
            args.exe, data_dir, "task", "update", "probe", "1", "--repeat-anchor", "scheduled"
        )
        check(
            "--repeat-anchor without --repeat refused",
            code != 0 and "--repeat-anchor requires --repeat" in (out + err),
            out + err,
        )

        # blocked_by of the previous cycle is not copied
        blocker = create_task(args.exe, data_dir, "blocker")
        linked_id = create_task(
            args.exe, data_dir, "linked cycle", "--blocked-by", str(blocker), "--repeat", "1d"
        )
        run_cli(args.exe, data_dir, "task", "update", "probe", str(linked_id), "--status", "completed")
        data = tasks_json(data_dir)
        linked = next(t for t in data["tasks"] if t.get("recurring_from") == linked_id)
        check(
            "next instance drops the closed cycle's blocked_by",
            linked["blocked_by"] == [],
            json.dumps(linked.get("blocked_by"), ensure_ascii=False),
        )

        # legacy file without `repeat` reads and is not rewritten
        run_cli(args.exe, data_dir, "project", "create", "legacy")
        run_cli(args.exe, data_dir, "task", "create", "legacy", "old task")
        legacy_path = Path(data_dir) / "legacy" / "tasks.json"
        legacy = json.loads(legacy_path.read_text(encoding="utf-8"))
        for task in legacy["tasks"]:
            task.pop("repeat", None)
            task.pop("recurring_from", None)
        legacy_path.write_bytes(json.dumps(legacy, ensure_ascii=False, indent=2).encode("utf-8"))
        before = legacy_path.read_bytes()
        code, out, err = run_cli(args.exe, data_dir, "task", "get", "legacy", "1")
        check(
            "legacy tasks.json without repeat reads and is not rewritten",
            code == 0 and legacy_path.read_bytes() == before,
            out + err,
        )

        # MCP read paths
        store = McpStdioClient(args.exe, data_dir)
        store.request(
            "initialize",
            {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "probe-recurring", "version": "0.1"},
            },
        )
        store.notify("notifications/initialized")
        tools = store.request("tools/list").get("tools", [])
        check(
            f"tools/list: {EXPECTED_TOOLS} tools (#80 adds none; #85 added task_review)",
            len(tools) == EXPECTED_TOOLS,
            str(sorted(t["name"] for t in tools)),
        )
        task = store.call_tool("task_get", {"project": "probe", "id": 1})
        check(
            "MCP task_get returns repeat and recurring_from",
            task.get("repeat") == WEEKLY and task.get("recurring_from") is None,
            json.dumps({k: task.get(k) for k in ("repeat", "recurring_from")}, ensure_ascii=False),
        )
        listed = store.call_tool("task_list", {"project": "probe"})
        spawned_view = next(t for t in listed if t["id"] == spawned_id)
        check(
            "MCP task_list returns the rule of every task",
            spawned_view.get("repeat") is None and spawned_view.get("recurring_from") == 1,
            json.dumps(
                {k: spawned_view.get(k) for k in ("id", "repeat", "recurring_from")},
                ensure_ascii=False,
            ),
        )
        return 0 if all(ok for ok, _ in results) else 1
    except ProbeError as e:
        check("probe aborted", False, str(e))
        return 1
    finally:
        if store is not None:
            store.stop()
        if args.keep_data:
            print(f"data dir kept: {data_dir}")
        else:
            shutil.rmtree(work, ignore_errors=True)
        passed = sum(1 for ok, _ in results if ok)
        print(f"\n{passed}/{len(results)} checks passed")
        if all(ok for ok, _ in results):
            print("PROBE RECURRING OK")


if __name__ == "__main__":
    sys.exit(main())
