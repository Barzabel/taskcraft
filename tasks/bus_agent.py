#!/usr/bin/env python3
"""
Minimal MCP client agent for taskcraft bus (POC for task #51).

Connects to taskcraft-cli.exe mcp over stdio, picks up tasks via task_next/task_wait,
claims them, writes a comment with role=agent, sets result, and completes the task.

Usage:
    python tasks/bus_agent.py --data-dir <path> --project <name> --agent <id> [--exe <path>] [--role <role>] [--once]

All runs use a temporary data directory; the live data/ is never touched.
Logs go to stderr. Clean shutdown on stdin EOF.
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
import time
from pathlib import Path


DEFAULT_EXE = str(Path(__file__).resolve().parent.parent / "target" / "release" / "taskcraft-cli.exe")


class McpStdioClient:
    """Newline-delimited JSON-RPC over stdio; thread-safe request demux."""

    def __init__(self, exe: str, data_dir: str, cwd: str | None = None):
        env = dict(os.environ)
        env["TASKCRAFT_DATA_DIR"] = data_dir
        self.proc = subprocess.Popen(
            [exe, "mcp"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=env,
            cwd=cwd,
        )
        self.raw_lines: list[bytes] = []
        self.bad_lines: list[bytes] = []
        self._pending: dict[int, queue.Queue] = {}
        self._lock = threading.Lock()
        self._next_id = 0
        self.stderr_chunks: list[bytes] = []
        threading.Thread(target=self._read_stdout, daemon=True).start()
        threading.Thread(target=self._read_stderr, daemon=True).start()

    def _read_stdout(self):
        for raw in self.proc.stdout:
            self.raw_lines.append(raw)
            line = raw.decode("utf-8", errors="replace").strip()
            if not line:
                continue
            try:
                msg = json.loads(line)
            except json.JSONDecodeError:
                self.bad_lines.append(raw)
                continue
            rid = msg.get("id")
            if rid is None:
                continue  # server notification
            with self._lock:
                q = self._pending.get(rid)
            if q is not None:
                q.put(msg)

    def _read_stderr(self):
        for raw in self.proc.stderr:
            self.stderr_chunks.append(raw)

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
            raise RuntimeError(f"timeout waiting for response to {method}")
        finally:
            with self._lock:
                self._pending.pop(rid, None)
        if "error" in resp:
            raise RuntimeError(f"{method} returned JSON-RPC error: {resp['error']}")
        return resp["result"]

    def call_tool_raw(self, name: str, arguments: dict) -> dict:
        return self.request("tools/call", {"name": name, "arguments": arguments})

    def call_tool(self, name: str, arguments: dict):
        """Success path: isError false; value in structuredContent and/or text."""
        result = self.call_tool_raw(name, arguments)
        if result.get("isError"):
            raise RuntimeError(f"tool {name} unexpectedly returned isError: {result}")
        texts = [c.get("text", "") for c in result.get("content", []) if c.get("type") == "text"]
        if not texts:
            raise RuntimeError(f"tool {name}: no text content: {result}")
        value = json.loads(texts[0])
        sc = result.get("structuredContent")
        if sc is not None and sc != value:
            raise RuntimeError(f"tool {name}: content[0].text != structuredContent: {result}")
        return value

    def close_and_check_exit(self):
        """EOF on stdin -> exit code 0 within 5 s; stdout only JSON-RPC."""
        self.proc.stdin.close()
        try:
            code = self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            raise RuntimeError("server did not exit within 5 s after stdin EOF")
        if code != 0:
            raise RuntimeError(f"server exited with code {code} after EOF (expected 0)")
        if self.bad_lines:
            raise RuntimeError(f"non-JSON-RPC stdout lines: {self.bad_lines[:3]!r}")
        for raw in self.raw_lines:
            line = raw.decode("utf-8").strip()
            if line:
                msg = json.loads(line)
                if msg.get("jsonrpc") != "2.0":
                    raise RuntimeError(f"stdout line is not JSON-RPC 2.0: {line!r}")

    def stderr_text(self) -> str:
        return b"".join(self.stderr_chunks).decode("utf-8", errors="replace")


def log(msg: str):
    """Log to stderr with timestamp."""
    print(f"[{time.strftime('%H:%M:%S')}] {msg}", file=sys.stderr, flush=True)


def run_agent(exe: str, data_dir: str, project: str, agent_id: str, role: str, once: bool) -> int:
    """Run one agent loop. Returns number of tasks completed."""
    log(f"Starting agent {agent_id} for project {project}")
    client = McpStdioClient(exe, data_dir, cwd=os.path.dirname(exe))
    completed = 0
    try:
        # Initialize
        info = client.request(
            "initialize",
            {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": f"taskcraft-bus-agent-{agent_id}", "version": "0.1"},
            },
        )
        log(f"Initialized: {info.get('serverInfo', {}).get('name')} v{info.get('serverInfo', {}).get('version')}")
        client.notify("notifications/initialized")

        # List tools (verify handshake)
        tools = client.request("tools/list").get("tools", [])
        tool_names = {t["name"] for t in tools}
        expected = {
            "project_list", "project_create", "task_create", "task_update", "task_list", "task_get",
            "journal_append", "journal_read", "task_claim", "task_release", "task_next",
            "task_comment_add", "task_comments_read", "task_wait",
        }
        if tool_names != expected:
            log(f"WARNING: tools mismatch. Got {sorted(tool_names)}, expected {sorted(expected)}")
        else:
            log(f"Tools OK: {len(tool_names)} tools")

        while True:
            # Get next available task
            log(f"Agent {agent_id}: waiting for work...")
            wait_result = client.call_tool(
                "task_wait",
                {
                    "project": project,
                    "agent": agent_id,
                    "timeout_ms": 30000,
                    "poll_ms": 200,
                    "require_owner": True,
                },
            )
            task = wait_result.get("task")
            waited_ms = wait_result.get("waited_ms", 0)
            log(f"Agent {agent_id}: wait returned after {waited_ms} ms, task={task}")

            if task is None:
                log(f"Agent {agent_id}: no work available (timeout)")
                if once:
                    break
                continue

            task_id = task["id"]
            log(f"Agent {agent_id}: claimed task #{task_id} ({task['subject']})")

            # Claim the task
            claimed = client.call_tool(
                "task_claim",
                {"project": project, "id": task_id, "agent": agent_id, "require_owner": True},
            )
            log(f"Agent {agent_id}: claim result status={claimed['status']}, claimed_by={claimed.get('claimed_by')}")

            # Add a comment as the agent
            comment_text = f"Агент {agent_id} начал выполнение задачи"
            comment = client.call_tool(
                "task_comment_add",
                {
                    "project": project,
                    "id": task_id,
                    "author": agent_id,
                    "role": role,
                    "text": comment_text,
                },
            )
            log(f"Agent {agent_id}: added comment #{comment['id']}")

            # Simulate some work
            log(f"Agent {agent_id}: doing work...")
            time.sleep(0.5)

            # Set result and complete
            result_text = f"Выполнено агентом {agent_id}. Файлы: задача #{task_id} обработана."
            update_result = client.call_tool(
                "task_update",
                {
                    "project": project,
                    "id": task_id,
                    "result": result_text,
                    "status": "completed",
                },
            )
            log(f"Agent {agent_id}: task completed, status={update_result['status']}, result={update_result['result'][:50]}...")

            # Add completion comment
            client.call_tool(
                "task_comment_add",
                {
                    "project": project,
                    "id": task_id,
                    "author": agent_id,
                    "role": role,
                    "text": f"Задача завершена. {result_text}",
                },
            )

            completed += 1
            log(f"Agent {agent_id}: completed {completed} task(s)")

            if once:
                break

    finally:
        log(f"Agent {agent_id}: shutting down...")
        try:
            client.close_and_check_exit()
        except Exception as e:
            log(f"Agent {agent_id}: shutdown error: {e}")

    return completed


def main() -> int:
    parser = argparse.ArgumentParser(description="taskcraft bus agent (POC)")
    parser.add_argument("--exe", default=DEFAULT_EXE, help="Path to taskcraft-cli.exe")
    parser.add_argument("--data-dir", required=True, help="Data directory (temp, not live)")
    parser.add_argument("--project", required=True, help="Project name")
    parser.add_argument("--agent", required=True, help="Agent ID (A-Za-z0-9._-)")
    parser.add_argument("--role", default="agent", help="Author role for comments")
    parser.add_argument("--once", action="store_true", help="Process one task and exit")
    args = parser.parse_args()

    if not os.path.isfile(args.exe):
        print(f"ERROR: exe not found: {args.exe}", file=sys.stderr)
        return 1

    # Validate agent ID format
    import re
    if not re.match(r"^[A-Za-z0-9._-]{1,64}$", args.agent):
        print(f"ERROR: invalid agent ID: {args.agent} (allowed: 1..64 chars of A-Za-z0-9._-)", file=sys.stderr)
        return 1

    # Validate role
    valid_roles = {"человек", "leader", "manager", "analyst", "designer", "developer", "tester", "agent", "system"}
    if args.role not in valid_roles:
        print(f"ERROR: invalid role: {args.role} (allowed: {', '.join(sorted(valid_roles))})", file=sys.stderr)
        return 1

    completed = run_agent(args.exe, args.data_dir, args.project, args.agent, args.role, args.once)
    log(f"Agent {args.agent} finished: {completed} task(s) completed")
    return 0


if __name__ == "__main__":
    sys.exit(main())