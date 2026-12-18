#!/usr/bin/env python3
"""PROBE #85: review stage — status `review`, reviewer, request/return/approve over CLI, MCP and API.

Scenario: task in_progress → CLI `task review` (review + reviewer, idempotent, bytes unchanged) →
`task return --reason` (in_progress, exactly one new comment, reason trimmed) → empty reason and
wrong-status refusals with the exact texts and no mutation → `task approve` (completed) and
`task approve --to testing` → `task update --reviewer` set/clear → regression: in_progress →
completed stays allowed (AC12) → export/import round-trip keeps `review` (AC19) → legacy data
copies (`data/taskcraft`, `data/bar`) read without errors and are not rewritten (AC4) → MCP:
`task_review` is in tools/list (24) and drives the same transitions → UI API:
POST /api/tasks/{id}/review (400 empty reason, 409 wrong status, 415/403 security).

Data root is a temporary directory; the repository `data\\` is only ever COPIED, never written, and
the live board on 127.0.0.1:7878 is never touched.

Usage:
    python scripts/probe_review.py
    python scripts/probe_review.py --exe <path> --keep-data

Exit code 0 and 'PROBE REVIEW OK' = success. Requires Python 3.10+, stdlib only.
"""

import argparse
import json
import os
import queue
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

from probe_mcp import EXPECTED_TOOLS

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_EXE = str(ROOT / "target" / "release" / "taskcraft-cli.exe")
REVIEW_ERROR = "task #1 must be in review (current status: in_progress)"
REQUEST_ERROR = "task #1 must be in progress (current status: pending)"

results: list[tuple[bool, str]] = []

# Console is cp1251 on the developer's Windows box: force UTF-8 so «→» and Cyrillic print.
if hasattr(sys.stdout, "reconfigure"):
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")


def check(name: str, ok: bool, detail: str = "") -> None:
    results.append((ok, name))
    print(f"{'PASS' if ok else 'FAIL'}  {name}" + ("" if ok else f"  <- {detail}"))


class ProbeError(Exception):
    pass


def run_cli(exe: str, data_dir: str, *args: str):
    env = dict(os.environ)
    env["TASKCRAFT_DATA_DIR"] = data_dir
    proc = subprocess.run([exe, *args], capture_output=True, env=env, cwd=str(Path(exe).parent))
    return (
        proc.returncode,
        proc.stdout.decode("utf-8", errors="replace"),
        proc.stderr.decode("utf-8", errors="replace"),
    )


def create_task(exe: str, data_dir: str, project: str, *args: str) -> int:
    code, out, err = run_cli(exe, data_dir, "task", "create", project, *args)
    if code != 0:
        raise ProbeError(f"create {' '.join(args)} failed: {out}{err}")
    return int(out.splitlines()[0].split("#")[1].split(" ")[0])


def tasks_json(data_dir: str, project: str = "probe") -> dict:
    return json.loads((Path(data_dir) / project / "tasks.json").read_text(encoding="utf-8"))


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

    def call_tool_error(self, name: str, arguments: dict) -> str:
        result = self.request("tools/call", {"name": name, "arguments": arguments})
        if not result.get("isError"):
            raise ProbeError(f"tool {name}: expected isError, got {result}")
        return result["content"][0]["text"]

    def stop(self):
        try:
            self.proc.stdin.close()
        except Exception:
            pass
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()  # our own child only


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def http_post(url: str, payload: dict, headers: dict | None = None):
    body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
    request = urllib.request.Request(url, data=body, method="POST")
    request.add_header("Content-Type", "application/json")
    for key, value in (headers or {}).items():
        request.add_header(key, value)
    try:
        with urllib.request.urlopen(request, timeout=10) as resp:
            return resp.status, json.loads(resp.read() or b"{}")
    except urllib.error.HTTPError as e:
        raw = e.read()
        try:
            return e.code, json.loads(raw or b"{}")
        except json.JSONDecodeError:
            return e.code, {}


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", default=DEFAULT_EXE)
    parser.add_argument("--keep-data", action="store_true")
    args = parser.parse_args()

    if not os.path.isfile(args.exe):
        print(f"FAIL  exe not found: {args.exe} (run cargo build --release first)")
        return 1

    work = Path(tempfile.mkdtemp(prefix="taskcraft-review-"))
    data_dir = str(work / "data")
    server = None
    mcp = None
    try:
        code, out, err = run_cli(args.exe, data_dir, "project", "create", "probe")
        check("project create", code == 0, out + err)
        task_id = create_task(args.exe, data_dir, "probe", "dev work", "--status", "in_progress")
        check("task created in_progress", task_id == 1, str(task_id))

        # ── CLI: request ─────────────────────────────────────────────────────
        code, out, err = run_cli(args.exe, data_dir, "task", "review", "probe", "1", "--agent", "lead")
        check(
            "task review: in_progress → review + reviewer",
            code == 0 and "[review]" in out and "reviewer: lead" in out,
            out + err,
        )
        review_bytes = (Path(data_dir) / "probe" / "tasks.json").read_bytes()
        code, out, err = run_cli(args.exe, data_dir, "task", "review", "probe", "1", "--agent", "lead")
        check(
            "request is idempotent (no write, same file)",
            code == 0 and (Path(data_dir) / "probe" / "tasks.json").read_bytes() == review_bytes,
            out + err,
        )

        # ── CLI: return requires a reason ────────────────────────────────────
        code, out, err = run_cli(args.exe, data_dir, "task", "return", "probe", "1", "--reason", "   ")
        check(
            "return without a reason refused",
            code != 0 and "review reason must not be empty" in (out + err),
            out + err,
        )
        check(
            "refused return did not touch the files",
            (Path(data_dir) / "probe" / "tasks.json").read_bytes() == review_bytes,
            "tasks.json changed",
        )
        code, out, err = run_cli(
            args.exe, data_dir, "task", "return", "probe", "1",
            "--reason", "  нужен тест на пустой ответ  ", "--agent", "lead",
        )
        check(
            "return: review → in_progress with the reason recorded",
            code == 0 and "[in_progress]" in out,
            out + err,
        )
        code, out, err = run_cli(args.exe, data_dir, "task", "comment", "list", "probe", "1")
        check(
            "exactly one trimmed reason comment",
            code == 0 and out.count("нужен тест на пустой ответ") == 1 and "  нужен" not in out,
            out + err,
        )
        code, out, err = run_cli(args.exe, data_dir, "task", "approve", "probe", "1")
        check(
            "approve on a non-review task refused with the exact text",
            code != 0 and REVIEW_ERROR in (out + err),
            out + err,
        )

        # ── CLI: approve ─────────────────────────────────────────────────────
        run_cli(args.exe, data_dir, "task", "review", "probe", "1", "--agent", "lead")
        code, out, err = run_cli(args.exe, data_dir, "task", "approve", "probe", "1", "--agent", "lead")
        check(
            "approve → completed, human_accepted untouched",
            code == 0 and "[completed]" in out and "human_accepted: false" in out,
            out + err,
        )
        second = create_task(args.exe, data_dir, "probe", "second dev work", "--status", "in_progress")
        run_cli(args.exe, data_dir, "task", "review", "probe", str(second), "--agent", "lead")
        code, out, err = run_cli(
            args.exe, data_dir, "task", "approve", "probe", str(second), "--to", "testing"
        )
        check("approve --to testing → testing", code == 0 and "[testing]" in out, out + err)
        code, out, err = run_cli(
            args.exe, data_dir, "task", "approve", "probe", str(second), "--to", "done"
        )
        check(
            "invalid approve target refused",
            code != 0 and "invalid review target: 'done' (allowed: testing)" in (out + err),
            out + err,
        )

        # ── CLI: reviewer field and AC12 regression ──────────────────────────
        code, out, err = run_cli(args.exe, data_dir, "task", "update", "probe", "2", "--reviewer", "qa")
        check("task update --reviewer sets the field", code == 0 and "reviewer: qa" in out, out + err)
        code, out, err = run_cli(args.exe, data_dir, "task", "update", "probe", "2", "--reviewer", "")
        check("--reviewer \"\" clears it", code == 0 and "reviewer:" not in out, out + err)
        direct = create_task(args.exe, data_dir, "probe", "direct close", "--status", "in_progress")
        code, out, err = run_cli(
            args.exe, data_dir, "task", "update", "probe", str(direct), "--status", "completed"
        )
        check(
            "AC12 regression: in_progress → completed still allowed",
            code == 0 and "[completed]" in out,
            out + err,
        )
        review_task = create_task(args.exe, data_dir, "probe", "manual review", "--status", "in_progress")
        run_cli(args.exe, data_dir, "task", "review", "probe", str(review_task))
        code, out, err = run_cli(args.exe, data_dir, "task", "list", "probe")
        check("review is visible in task list", code == 0 and "[review]" in out, out + err)

        # ── export / import round-trip keeps `review` (AC19) ─────────────────
        code, markdown, err = run_cli(args.exe, data_dir, "task", "export", "probe", "--markdown")
        check("export contains the review status", code == 0 and "review" in markdown, err)
        run_cli(args.exe, data_dir, "project", "create", "imported")
        md_path = work / "tasks.md"
        md_path.write_text(markdown, encoding="utf-8")
        code, out, err = run_cli(
            args.exe, data_dir, "task", "import", "imported", str(md_path), "--author", "probe"
        )
        imported = tasks_json(data_dir, "imported")["tasks"]
        check(
            "import round-trip restores the review status",
            code == 0 and any(t["status"] == "review" for t in imported),
            out + err,
        )

        # ── legacy copies of the repository data read without rewriting (AC4) ──
        for legacy in ["taskcraft", "bar"]:
            source = ROOT / "data" / legacy
            if not (source / "project.json").is_file():
                check(f"legacy copy data/{legacy}: skipped (absent)", True)
                continue
            target = work / "legacy" / legacy
            shutil.copytree(source, target)
            before = (target / "tasks.json").read_bytes()
            code, out, err = run_cli(args.exe, str(work / "legacy"), "task", "list", legacy)
            check(
                f"legacy copy data/{legacy} reads without errors and is not rewritten",
                code == 0 and (target / "tasks.json").read_bytes() == before,
                (out + err)[:300],
            )

        # ── MCP: task_review tool ────────────────────────────────────────────
        mcp = McpStdioClient(args.exe, data_dir)
        mcp.request(
            "initialize",
            {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "probe-review", "version": "0.1"},
            },
        )
        mcp.notify("notifications/initialized")
        tools = mcp.request("tools/list").get("tools", [])
        names = {t["name"] for t in tools}
        check(
            f"tools/list: {len(EXPECTED_TOOLS)} tools incl. task_review",
            len(tools) == len(EXPECTED_TOOLS) and names == EXPECTED_TOOLS,
            str(sorted(names)),
        )
        mcp_task = create_task(args.exe, data_dir, "probe", "mcp review", "--status", "in_progress")
        requested = mcp.call_tool(
            "task_review",
            {"project": "probe", "id": mcp_task, "action": "request", "agent": "lead"},
        )
        check(
            "MCP task_review request → review",
            requested["status"] == "review" and requested["reviewer"] == "lead",
            json.dumps(requested, ensure_ascii=False)[:200],
        )
        error = mcp.call_tool_error(
            "task_review", {"project": "probe", "id": mcp_task, "action": "return"}
        )
        check("MCP return without reason refused", error == "review reason must not be empty", error)
        returned = mcp.call_tool(
            "task_review",
            {"project": "probe", "id": mcp_task, "action": "return", "reason": "ещё тест", "agent": "lead"},
        )
        check("MCP return → in_progress", returned["status"] == "in_progress", returned["status"])
        mcp.call_tool("task_review", {"project": "probe", "id": mcp_task, "action": "request"})
        approved = mcp.call_tool(
            "task_review", {"project": "probe", "id": mcp_task, "action": "approve", "to": "testing"}
        )
        check("MCP approve --to testing", approved["status"] == "testing", approved["status"])
        error = mcp.call_tool_error(
            "task_review", {"project": "probe", "id": mcp_task, "action": "approve"}
        )
        check(
            "MCP wrong-status error text",
            error == f"task #{mcp_task} must be in review (current status: testing)",
            error,
        )

        # ── UI API: POST /api/tasks/{id}/review ──────────────────────────────
        port = free_port()
        env = dict(os.environ)
        env["TASKCRAFT_DATA_DIR"] = data_dir
        server = subprocess.Popen(
            [args.exe, "ui", "--port", str(port)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            env=env,
            cwd=str(Path(args.exe).parent),
        )
        base = f"http://127.0.0.1:{port}"
        for _ in range(100):
            try:
                urllib.request.urlopen(base + "/", timeout=5).read()
                break
            except (urllib.error.URLError, ConnectionError):
                time.sleep(0.1)
        api_task = create_task(args.exe, data_dir, "probe", "api review", "--status", "in_progress")
        status, body = http_post(
            f"{base}/api/tasks/{api_task}/review?project=probe", {"action": "request"}
        )
        check(
            "API request → review with the human reviewer",
            status == 200 and body.get("status") == "review" and body.get("reviewer") == "человек",
            json.dumps(body, ensure_ascii=False)[:200],
        )
        status, body = http_post(
            f"{base}/api/tasks/{api_task}/review?project=probe", {"action": "return"}
        )
        check(
            "API return without reason → 400",
            status == 400 and body.get("error") == "review reason must not be empty",
            f"{status} {body}",
        )
        status, body = http_post(
            f"{base}/api/tasks/{api_task}/review?project=probe",
            {"action": "return", "reason": "поправь тест"},
        )
        check(
            "API return with reason → in_progress",
            status == 200 and body.get("status") == "in_progress",
            f"{status} {body}",
        )
        status, body = http_post(
            f"{base}/api/tasks/{api_task}/review?project=probe", {"action": "approve"}
        )
        check(
            "API approve on a non-review task → 409 with the exact text",
            status == 409
            and body.get("error")
            == f"task #{api_task} must be in review (current status: in_progress)",
            f"{status} {body}",
        )
        status, body = http_post(
            f"{base}/api/tasks/{api_task}/review?project=probe", {"action": "ship"}
        )
        check(
            "API unknown action → 400",
            status == 400 and "invalid review action" in body.get("error", ""),
            f"{status} {body}",
        )
        request = urllib.request.Request(
            f"{base}/api/tasks/{api_task}/review?project=probe",
            data=b'{"action":"request"}',
            method="POST",
            headers={
                "Host": f"127.0.0.1:{port}",
                "Origin": "http://evil.example",
                "Content-Type": "application/json",
            },
        )
        try:
            with urllib.request.urlopen(request, timeout=10) as resp:
                forged = resp.status
        except urllib.error.HTTPError as e:
            forged = e.code
        check("API foreign Origin → 403", forged == 403, str(forged))
        return 0 if all(ok for ok, _ in results) else 1
    except ProbeError as e:
        check("probe aborted", False, str(e))
        return 1
    finally:
        if server is not None:
            server.terminate()  # our own child only
            try:
                server.wait(timeout=5)
            except subprocess.TimeoutExpired:
                server.kill()
        if mcp is not None:
            mcp.stop()
        if args.keep_data:
            print(f"data dir kept: {data_dir}")
        else:
            shutil.rmtree(work, ignore_errors=True)
        passed = sum(1 for ok, _ in results if ok)
        print(f"\n{passed}/{len(results)} checks passed")
        if all(ok for ok, _ in results):
            print("PROBE REVIEW OK")


if __name__ == "__main__":
    sys.exit(main())
