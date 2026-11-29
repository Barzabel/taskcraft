#!/usr/bin/env python3
"""Parallel-write check (docs/storage-and-tools-spec.md Р.1).

2 server processes x 5 concurrent task_create each -> exactly 10 tasks with
unique ids and zero errors; 10 rounds in a row. Temporary data dir per round;
the repository data\\ directory is never touched.

Usage:
    python scripts/probe_parallel.py
    python scripts/probe_parallel.py --exe <path> --rounds 10

Exit code 0 and 'PARALLEL OK' = success. Requires Python 3.10+, stdlib only.
"""

import argparse
import os
import shutil
import sys
import tempfile
import threading

from probe_mcp import DEFAULT_EXE, McpStdioClient, ProbeError


def run_round(exe: str, round_no: int) -> None:
    data_dir = tempfile.mkdtemp(prefix="taskcraft-parallel-")
    clients = [McpStdioClient(exe, data_dir) for _ in range(2)]
    try:
        for c in clients:
            c.request(
                "initialize",
                {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "taskcraft-parallel", "version": "0.1"},
                },
            )
            c.notify("notifications/initialized")
        clients[0].call_tool("project_create", {"name": "p"})

        results: list[dict] = []
        errors: list[str] = []
        lock = threading.Lock()

        def worker(client: McpStdioClient, i: int):
            try:
                t = client.call_tool(
                    "task_create",
                    {"project": "p", "subject": f"parallel task {i}"},
                )
                with lock:
                    results.append(t)
            except Exception as e:  # noqa: BLE001 - report any failure
                with lock:
                    errors.append(str(e))

        threads = []
        for ci, c in enumerate(clients):
            for i in range(5):
                th = threading.Thread(target=worker, args=(c, ci * 5 + i))
                th.start()
                threads.append(th)
        for th in threads:
            th.join(timeout=60)

        if errors:
            raise ProbeError(f"round {round_no}: task_create errors: {errors}")
        ids = sorted(t["id"] for t in results)
        if ids != list(range(1, 11)):
            raise ProbeError(f"round {round_no}: expected ids 1..10, got {ids}")
        listed = clients[0].call_tool("task_list", {"project": "p"})
        listed_ids = sorted(t["id"] for t in listed)
        if listed_ids != list(range(1, 11)):
            raise ProbeError(f"round {round_no}: task_list ids {listed_ids} != 1..10")
        print(f"PASS  round {round_no}: 10 unique ids, 0 errors")
    finally:
        for c in clients:
            try:
                c.proc.stdin.close()
                c.proc.wait(timeout=5)
            except Exception:  # noqa: BLE001
                c.proc.kill()
        shutil.rmtree(data_dir, ignore_errors=True)


def main() -> int:
    parser = argparse.ArgumentParser(description="taskcraft parallel-write probe (Р.1)")
    parser.add_argument("--exe", default=DEFAULT_EXE)
    parser.add_argument("--rounds", type=int, default=10)
    args = parser.parse_args()
    if not os.path.isfile(args.exe):
        print(f"FAIL  exe not found: {args.exe} (run cargo build --release first)")
        return 1
    try:
        for r in range(1, args.rounds + 1):
            run_round(args.exe, r)
    except ProbeError as e:
        print(f"FAIL  {e}")
        return 1
    print("PARALLEL OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
