#!/usr/bin/env python3
"""Parallel-write check (docs/storage-and-tools-spec.md Р.1 + §11 AC11).

Part 1 (Р.1): 2 server processes x 5 concurrent task_create each -> exactly 10
tasks with unique ids and zero errors; 10 rounds in a row.
Part 2 (§11 AC11): UI server (HTTP POST /api/tasks from 5 threads) + 10
concurrent MCP task_create into the SAME temp data dir -> 15 unique ids,
UI-created tasks forced to backlog with human_accepted=false, tasks.json stays
valid; 3 rounds on a TEMPORARY port (default 7879). Since #59/§14 the server's
Host/Origin allowlist is derived from the actual --port, so this probe sends the
real Host header of its own port — no spoofing of 127.0.0.1:7878 (DEF-24).
Temporary data dir per round; the repository data\\ directory is never touched.

Safety barrier (DEF-21, same contract as probe_ui.py): 7878 is the LIVE BOARD
port — the UI rounds POST real writes, so running against it is REFUSED with
exit code 2 unless --allow-live-port is given explicitly.

Usage:
    python scripts/probe_parallel.py
    python scripts/probe_parallel.py --exe <path> --rounds 10 --ui-rounds 3 --port 7879

Exit codes: 0 = 'PARALLEL OK'; 1 = a check failed; 2 = refused to start (live
board port without --allow-live-port). Requires Python 3.10+, stdlib only.
"""

import argparse
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time

from probe_mcp import DEFAULT_EXE, McpStdioClient, ProbeError
from probe_ui import build_post, listeners, parse_response, raw_request, set_allowlist

#: Порт живой доски (§11). Запуск probe на нём без явного флага запрещён (DEF-21).
LIVE_BOARD_PORT = 7878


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


def run_ui_round(exe: str, round_no: int, port: int) -> None:
    """§11 AC11: одновременные write через UI (HTTP POST create, потоки) и MCP
    task_create на один временный data-dir — id уникальны, файл валиден."""
    busy = [r for r in listeners(port) if r[1].upper() == "LISTENING"]
    if busy:
        raise ProbeError(f"port {port} is already in use: {busy}")
    data_dir = tempfile.mkdtemp(prefix="taskcraft-uiparallel-")
    clients = [McpStdioClient(exe, data_dir) for _ in range(2)]
    proc = None
    try:
        for c in clients:
            c.request(
                "initialize",
                {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "taskcraft-uiparallel", "version": "0.1"},
                },
            )
            c.notify("notifications/initialized")
        clients[0].call_tool("project_create", {"name": "p"})
        proc = subprocess.Popen(
            [exe, "ui", "--data-dir", data_dir, "--port", str(port)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        deadline = time.time() + 10
        while time.time() < deadline:
            if proc.poll() is not None:
                raise ProbeError(
                    "ui server exited early: " + proc.stderr.read().decode("utf-8", "replace")
                )
            try:
                socket.create_connection(("127.0.0.1", port), timeout=0.5).close()
                break
            except OSError:
                time.sleep(0.1)
        else:
            raise ProbeError("ui server did not start in 10 s")

        results: list[dict] = []
        errors: list[str] = []
        lock = threading.Lock()

        def mcp_worker(client: McpStdioClient, i: int):
            try:
                t = client.call_tool("task_create", {"project": "p", "subject": f"mcp {i}"})
                with lock:
                    results.append(t)
            except Exception as e:  # noqa: BLE001 - report any failure
                with lock:
                    errors.append(f"mcp {i}: {e}")

        def ui_worker(i: int):
            try:
                head, body = build_post("/api/tasks", {"project": "p", "subject": f"ui {i}"})
                st, _, rb = parse_response(raw_request(port, head + body, timeout=15))
                if st != 200:
                    raise ProbeError(f"HTTP {st}: {rb[:120]!r}")
                with lock:
                    results.append(json.loads(rb.decode("utf-8")))
            except Exception as e:  # noqa: BLE001 - report any failure
                with lock:
                    errors.append(f"ui {i}: {e}")

        threads = []
        for ci, c in enumerate(clients):
            for i in range(5):
                threads.append(threading.Thread(target=mcp_worker, args=(c, ci * 5 + i)))
        for i in range(5):
            threads.append(threading.Thread(target=ui_worker, args=(i,)))
        for th in threads:
            th.start()
        for th in threads:
            th.join(timeout=60)

        if errors:
            raise ProbeError(f"ui+mcp round {round_no}: {errors}")
        ids = sorted(t["id"] for t in results)
        if ids != list(range(1, 16)):
            raise ProbeError(f"ui+mcp round {round_no}: expected ids 1..15, got {ids}")
        listed = clients[0].call_tool("task_list", {"project": "p"})
        if sorted(t["id"] for t in listed) != list(range(1, 16)):
            raise ProbeError(f"ui+mcp round {round_no}: task_list ids mismatch")
        ui_tasks = [t for t in listed if t["subject"].startswith("ui ")]
        if len(ui_tasks) != 5 or not all(
            t["status"] == "backlog" and t["work_type"] == "general"
            and t["human_accepted"] is False for t in ui_tasks
        ):
            raise ProbeError(f"ui+mcp round {round_no}: forced fields wrong: {ui_tasks}")
        with open(os.path.join(data_dir, "p", "tasks.json"), "rb") as f:
            doc = json.loads(f.read().decode("utf-8"))
        if len(doc["tasks"]) != 15 or any("human_accepted" not in t for t in doc["tasks"]):
            raise ProbeError(f"ui+mcp round {round_no}: tasks.json invalid")
        print(f"PASS  ui+mcp round {round_no}: 15 unique ids (5 UI POST + 10 MCP), file valid")
    finally:
        if proc is not None and proc.poll() is None:
            proc.terminate()
            try:
                proc.communicate(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.communicate()
        for c in clients:
            try:
                c.proc.stdin.close()
                c.proc.wait(timeout=5)
            except Exception:  # noqa: BLE001
                c.proc.kill()
        shutil.rmtree(data_dir, ignore_errors=True)


def main() -> int:
    parser = argparse.ArgumentParser(description="taskcraft parallel-write probe (Р.1 + §11 AC11)")
    parser.add_argument("--exe", default=DEFAULT_EXE)
    parser.add_argument("--rounds", type=int, default=10)
    parser.add_argument("--ui-rounds", type=int, default=3)
    parser.add_argument("--port", type=int, default=7879,
                        help="default 7879. ВНИМАНИЕ: 7878 — порт живой доски, без "
                             "--allow-live-port запуск на нём запрещён (exit 2). "
                             "Host/Origin allowlist сервера вычисляется из этого порта "
                             "(§14/#59), поэтому заголовки не подменяются.")
    parser.add_argument("--allow-live-port", action="store_true",
                        help="Разрешить запуск на 7878 (порт живой доски). ОПАСНО: UI-раунды "
                             "делают реальные POST-записи — использовать только если 7878 "
                             "гарантированно свободен.")
    args = parser.parse_args()
    if not os.path.isfile(args.exe):
        print(f"FAIL  exe not found: {args.exe} (run cargo build --release first)")
        return 1

    # DEF-21: барьер ДО любых запросов — порт живой доски отклоняется отдельным кодом 2
    # (отличие от кода 1 = «есть проваленные проверки»), как в probe_ui.py (DEF-19).
    if args.port == LIVE_BOARD_PORT and not args.allow_live_port:
        busy = [r for r in listeners(LIVE_BOARD_PORT) if r[1].upper() == "LISTENING"]
        in_use = " (PORT IN USE by live board!)" if busy else ""
        print(
            f"REFUSED: port {LIVE_BOARD_PORT} is the live board port. UI rounds POST real "
            f"writes and may mutate user data.\n"
            f"Use --port <other> (default 7879) for safe runs, or --allow-live-port if "
            f"{LIVE_BOARD_PORT} is truly free.{in_use}",
            file=sys.stderr,
        )
        return 2

    # DEF-24/#59: Host/Origin и точные тексты 403 — от фактического порта, без подмены.
    set_allowlist(args.port)

    try:
        for r in range(1, args.rounds + 1):
            run_round(args.exe, r)
        for r in range(1, args.ui_rounds + 1):
            run_ui_round(args.exe, r, args.port)
    except ProbeError as e:
        print(f"FAIL  {e}")
        return 1
    print("PARALLEL OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
