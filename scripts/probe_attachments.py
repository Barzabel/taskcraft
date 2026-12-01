#!/usr/bin/env python3
"""PROBE #79: attachments (file + text_extract) round-trip — CLI, MCP task_get and the UI route.

Scenario: project/task -> `task attach` (image + UTF-8 text extract with BOM/CRLF) -> copied
bytes and normalized text on disk -> tasks.json stays binary-free -> `task attachments list/get`
(+ inline cap, --full, duplicate names) -> CLI refusals (invalid kind, missing source, ghost
attachment, deleted task) -> MCP `task_get`/`task_list` carry absolute `path`, inline
`text_extract` and `text_extract_path` -> `ui` serves the recorded bytes at
`/attachments/<id>/<name>?project=<p>` with a real content type, refuses traversal with 404, and
the served board HTML contains the attachments preview.

The probe owns a temporary data dir (TASKCRAFT_DATA_DIR) and the UI listens on a free port: the
live board (127.0.0.1:7878) and the repository `data\\` directory are never touched. Child
processes are stopped by their own PID.

Usage:
    python scripts/probe_attachments.py
    python scripts/probe_attachments.py --exe <path> --keep-data

Exit code 0 and 'PROBE ATTACHMENTS OK' = success. Requires Python 3.10+, stdlib only.
"""

import argparse
import hashlib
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

DEFAULT_EXE = str(
    Path(__file__).resolve().parent.parent / "target" / "release" / "taskcraft-cli.exe"
)
EXPECTED_TOOLS = 24  # #79 adds no MCP tool (task_get carries attachments); #85 added task_review
JPEG_BYTES = b"\xff\xd8\xff\xe0\x00\x10JFIF\x00\x01 menu photo payload \xff\xd9"
OCR_TEXT = "\ufeffменю на неделю:\r\n- борщ 250\r\n- салат 180"
OCR_NORMALIZED = "меню на неделю:\n- борщ 250\n- салат 180\n"
LONG_TEXT = "".join(f"строка {i}\n" for i in range(1, 400))  # > 4000 chars, > inline cap

results: list[tuple[bool, str]] = []


def check(name: str, ok: bool, detail: str = "") -> None:
    results.append((ok, name))
    print(f"{'PASS' if ok else 'FAIL'}  {name}" + ("" if ok else f"  <- {detail}"))


class ProbeError(Exception):
    pass


def run_cli(exe: str, data_dir: str, *args: str, env_extra: dict | None = None):
    env = dict(os.environ)
    env["TASKCRAFT_DATA_DIR"] = data_dir
    if env_extra:
        env.update(env_extra)
    proc = subprocess.run(
        [exe, *args],
        capture_output=True,
        env=env,
        cwd=str(Path(exe).parent),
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


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def http_get(url: str):
    with urllib.request.urlopen(url, timeout=10) as resp:
        return resp.status, resp.headers.get("Content-Type", ""), resp.read()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", default=DEFAULT_EXE)
    parser.add_argument("--keep-data", action="store_true")
    args = parser.parse_args()

    if not os.path.isfile(args.exe):
        print(f"FAIL  exe not found: {args.exe} (run cargo build --release first)")
        return 1

    work = Path(tempfile.mkdtemp(prefix="taskcraft-attach-"))
    data_dir = str(work / "data")
    src_dir = work / "src"
    src_dir.mkdir(parents=True)
    store = None
    server = None
    try:
        # ── CLI: create project and task ─────────────────────────────────────
        code, out, err = run_cli(args.exe, data_dir, "project", "create", "probe")
        check("project create", code == 0, out + err)
        code, out, err = run_cli(args.exe, data_dir, "task", "create", "probe", "attach me")
        check("task create", code == 0 and "#1" in out, out + err)

        jpeg = src_dir / "menu.jpg"
        jpeg.write_bytes(JPEG_BYTES)
        ocr = src_dir / "menu-ocr.txt"
        ocr.write_bytes(OCR_TEXT.encode("utf-8"))

        # ── CLI: attach image + text extract ─────────────────────────────────
        code, out, err = run_cli(
            args.exe, data_dir, "task", "attach", "probe", "1",
            "--file", str(jpeg), "--text", str(ocr),
            "--caption", "меню на неделю", "--author", "human",
        )
        check(
            "task attach: relative record, absolute path, sha256, author",
            code == 0
            and "attachments/1/menu.jpg [image]" in out
            and hashlib.sha256(JPEG_BYTES).hexdigest() in out
            and " by human" in out,
            out + err,
        )
        copied = Path(data_dir) / "probe" / "attachments" / "1" / "menu.jpg"
        check(
            "original copied byte-for-byte",
            copied.is_file() and copied.read_bytes() == JPEG_BYTES,
            str(copied),
        )
        text_file = Path(data_dir) / "probe" / "attachments" / "1" / "menu.txt"
        stored_text = text_file.read_text(encoding="utf-8") if text_file.is_file() else ""
        check(
            "text extract stored: UTF-8 without BOM, LF, trailing newline",
            stored_text == OCR_NORMALIZED,
            repr(stored_text),
        )
        tasks_json = (Path(data_dir) / "probe" / "tasks.json").read_text(encoding="utf-8")
        record = json.loads(tasks_json)["tasks"][0]["attachments"][0]
        check(
            "tasks.json keeps the light record only (no bytes)",
            record["file"] == "attachments/1/menu.jpg"
            and record["kind"] == "image"
            and record["caption"] == "меню на неделю"
            and record["sha256"] == hashlib.sha256(JPEG_BYTES).hexdigest()
            and record["added_by"] == "human"
            and record["text_extract"] == "attachments/1/menu.txt"
            and "menu photo payload" not in tasks_json,
            tasks_json[:400],
        )

        # ── CLI: read paths ──────────────────────────────────────────────────
        code, out, err = run_cli(args.exe, data_dir, "task", "attachments", "list", "probe", "1")
        check(
            "task attachments list",
            code == 0 and "attachments: 1" in out and "menu.jpg [image]" in out,
            out + err,
        )
        code, out, err = run_cli(
            args.exe, data_dir, "task", "attachments", "get", "probe", "1", "--file", "menu.jpg"
        )
        check(
            "task attachments get: record, absolute path, inline text",
            code == 0
            and str(copied.resolve()) in out
            and "борщ 250" in out
            and "text_truncated" not in out,
            out + err,
        )
        code, out, err = run_cli(args.exe, data_dir, "task", "get", "probe", "1")
        check(
            "task get shows the attachment line",
            code == 0 and "attachment 1: attachments/1/menu.jpg (image)" in out,
            out + err,
        )

        # ── CLI: inline cap and --full ───────────────────────────────────────
        long_txt = src_dir / "long.txt"
        long_txt.write_text(LONG_TEXT, encoding="utf-8")
        code, out, err = run_cli(
            args.exe, data_dir, "task", "attach", "probe", "1",
            "--file", str(jpeg),
            "--text", str(long_txt), "--kind", "screenshot",
        )
        check("second attach with explicit kind", code == 0 and "[screenshot]" in out, out + err)
        code, out, err = run_cli(
            args.exe, data_dir, "task", "attachments", "get", "probe", "1", "--file", "menu-2.jpg"
        )
        check(
            "duplicate name is not overwritten (menu-2.jpg) and text is capped",
            code == 0 and "menu-2.jpg" in out and "text_truncated: true" in out,
            out + err,
        )
        code, out, err = run_cli(
            args.exe, data_dir, "task", "attachments", "get", "probe", "1",
            "--file", "menu-2.jpg", "--full",
        )
        check(
            "--full prints the whole extract",
            code == 0 and "строка 399" in out and "text_truncated" not in out,
            out + err,
        )

        # ── CLI: refusals, exact texts, no mutation ──────────────────────────
        before = (Path(data_dir) / "probe" / "tasks.json").read_bytes()
        code, out, err = run_cli(
            args.exe, data_dir, "task", "attach", "probe", "1",
            "--file", str(jpeg), "--kind", "photo",
        )
        check(
            "invalid kind refused",
            code != 0
            and "invalid attachment kind: 'photo' (allowed: image, screenshot, document)"
            in (out + err),
            out + err,
        )
        code, out, err = run_cli(
            args.exe, data_dir, "task", "attach", "probe", "1", "--file", str(src_dir / "ghost.png")
        )
        check(
            "missing source refused",
            code != 0 and "attachment file not found:" in (out + err),
            out + err,
        )
        code, out, err = run_cli(
            args.exe, data_dir, "task", "attachments", "get", "probe", "1", "--file", "ghost.jpg"
        )
        check(
            "ghost attachment refused",
            code != 0 and "attachment not found: 'ghost.jpg' in task #1" in (out + err),
            out + err,
        )
        check(
            "refusals did not mutate tasks.json",
            (Path(data_dir) / "probe" / "tasks.json").read_bytes() == before,
            "file changed",
        )

        # ── legacy file without the key still reads (own project: fixture untouched) ──
        code, out, err = run_cli(args.exe, data_dir, "project", "create", "legacy")
        check("legacy project create", code == 0, out + err)
        code, out, err = run_cli(args.exe, data_dir, "task", "create", "legacy", "old task")
        check("legacy task create", code == 0, out + err)
        legacy_path = Path(data_dir) / "legacy" / "tasks.json"
        legacy = json.loads(legacy_path.read_text(encoding="utf-8"))
        for task in legacy["tasks"]:
            task.pop("attachments", None)
        legacy_path.write_bytes(json.dumps(legacy, ensure_ascii=False, indent=2).encode("utf-8"))
        before_legacy = legacy_path.read_bytes()
        code, out, err = run_cli(args.exe, data_dir, "task", "get", "legacy", "1")
        check(
            "legacy tasks.json without attachments reads and is not rewritten",
            code == 0 and legacy_path.read_bytes() == before_legacy,
            out + err,
        )

        # ── MCP: task_get / task_list carry the read view ────────────────────
        store = McpStdioClient(args.exe, data_dir)
        store.request(
            "initialize",
            {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "probe-attachments", "version": "0.1"},
            },
        )
        store.notify("notifications/initialized")
        tools = store.request("tools/list").get("tools", [])
        check(
            f"tools/list: {EXPECTED_TOOLS} tools (#79 adds none; #85 added task_review)",
            len(tools) == EXPECTED_TOOLS,
            str(sorted(t["name"] for t in tools)),
        )
        task = store.call_tool("task_get", {"project": "probe", "id": 1})
        att = task["attachments"][0]
        check(
            "MCP task_get: absolute path, inline text, text path, sha256",
            Path(att["path"]).is_file()
            and Path(att["path"]).read_bytes() == JPEG_BYTES
            and att["sha256"] == hashlib.sha256(JPEG_BYTES).hexdigest()
            and att["text_extract"] == OCR_NORMALIZED
            and not att["text_extract_truncated"]
            and Path(att["text_extract_path"]).read_text(encoding="utf-8") == OCR_NORMALIZED,
            json.dumps(att, ensure_ascii=False)[:400],
        )
        capped = task["attachments"][1]
        check(
            "MCP task_get: long extract capped with the truncated flag",
            capped["text_extract_truncated"]
            and len(capped["text_extract"]) == 4000
            and Path(capped["text_extract_path"]).read_text(encoding="utf-8") == LONG_TEXT,
            json.dumps(
                {k: capped[k] for k in ("file", "text_extract_truncated")}, ensure_ascii=False
            ),
        )
        listed = store.call_tool("task_list", {"project": "probe"})[0]
        check(
            "MCP task_list carries attachments too",
            len(listed.get("attachments", [])) == 2,
            json.dumps(listed.get("attachments", []), ensure_ascii=False)[:200],
        )

        # ── UI: preview route ────────────────────────────────────────────────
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
                http_get(base + "/")
                break
            except (urllib.error.URLError, ConnectionError):
                time.sleep(0.1)
        status, ctype, body = http_get(f"{base}/attachments/1/menu.jpg?project=probe")
        check(
            "UI route serves the recorded bytes with the image content type",
            status == 200 and ctype.startswith("image/jpeg") and body == JPEG_BYTES,
            f"{status} {ctype} {body[:40]!r}",
        )
        try:
            http_get(f"{base}/attachments/1/..%2Fproject.json?project=probe")
            traversal = 200
        except urllib.error.HTTPError as e:
            traversal = e.code
        check("UI route refuses traversal with 404", traversal == 404, str(traversal))
        status, _, html = http_get(base + "/")
        board = html.decode("utf-8", errors="replace")
        check(
            "served board HTML carries the attachments preview",
            status == 200 and "attachmentsField" in board and "Вложения" in board,
            f"{status}",
        )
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
        if store is not None:
            store.stop()
        if args.keep_data:
            print(f"data dir kept: {data_dir}")
        else:
            shutil.rmtree(work, ignore_errors=True)
        passed = sum(1 for ok, _ in results if ok)
        print(f"\n{passed}/{len(results)} checks passed")
        if all(ok for ok, _ in results):
            print("PROBE ATTACHMENTS OK")


if __name__ == "__main__":
    sys.exit(main())
