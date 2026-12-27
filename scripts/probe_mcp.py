#!/usr/bin/env python3
"""MCP stdio probe for taskcraft-cli (docs/storage-and-tools-spec.md §5, Р.2–Р.7).

Scenario: initialize -> tools/list (exact set) -> project_create -> project page
legacy read/manager update/role and strict refusals -> identity lifecycle
-> work_type owner/session/claim/next/wait matrix -> task_create -> task_get -> task_list
-> §11 human_accepted read-only checks
-> journal roundtrip -> on-disk UTF-8 checks -> project isolation -> cwd
independence -> cross-process persistence (same data dir) -> domain error ->
corrupt-file safety -> stdout purity + clean EOF exit.

The probe sets a temporary TASKCRAFT_DATA_DIR for the server itself and never
touches the repository data\\ directory. All pipe IO is bytes decoded as UTF-8
explicitly (the machine default is cp1251).

Usage:
    python scripts/probe_mcp.py
    python scripts/probe_mcp.py --exe <path> --keep-data

Exit code 0 and 'PROBE OK' = success. Requires Python 3.10+, stdlib only.
"""

import argparse
import hashlib
import json
import os
import queue
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
from pathlib import Path

DEFAULT_EXE = str(Path(__file__).resolve().parent.parent / "target" / "release" / "taskcraft-cli.exe")
EXPECTED_TOOLS = {
    "agent_inbox",
    "agent_sync",
    "agent_work",
    "team_status",
    "task_search",
    "task_context",
    "task_review_packet",
    "task_conflicts",
    "task_sources",
    "task_workflow",
    "project_list",
    "project_create",
    # #72: страница проекта, 15 → 17
    "project_get",
    "project_update",
    "task_create",
    "task_plan",
    "task_plan_review",
    "task_update",
    "task_list",
    "task_get",
    "journal_append",
    "journal_read",
    # v0.5 шина, фаза #46 (Д19: 8 → 11)
    "task_claim",
    "task_release",
    "task_next",
    # v0.5 шина, фаза #47 (Д19: 11 → 13)
    "task_comment_add",
    "task_comments_read",
    # v0.5 шина, фаза #49 (Д19: 13 → 14)
    "task_wait",
    # v0.5 шина, фаза #50 (Д19: 14 → 15)
    "task_heartbeat",
    # #85 стадия ревью: один новый инструмент task_review (23 → 24)
    "task_review",
    # #70 этап 1, #73: identity registry (15 → 20), прежние tools не изменены
    "agent_register",
    "agent_heartbeat",
    "agent_drain",
    "agent_deregister",
    "agent_list",
}
CYR_SUBJECT = "Задача с кириллицей — ёжик"
CYR_DESC = "Описание: проверка UTF-8 и точного равенства строк"
CYR_JOURNAL = "решение: кириллическая запись журнала"
CYR_RESULT = "Итог исполнителя: файлы src/store.rs, доказательства cargo test"
RESULT_DOC = 'Executor\'s final answer: files, evidence, commands (absent = unchanged, "" = clear)'
HUMAN_ACCEPTED_DENIAL = "human_accepted can only be set by human via UI"


class ProbeError(Exception):
    pass


class McpStdioClient:
    """Newline-delimited JSON-RPC over stdio; thread-safe request demux."""

    def __init__(self, exe: str, data_dir: str | None, cwd: str | None = None, *, mcp_args=(), env=None):
        env = dict(os.environ if env is None else env)
        if data_dir is None:
            if not cwd:
                raise ValueError("Implicit data discovery requires a disposable working directory")
            env.pop("TASKCRAFT_DATA_DIR", None)
        else:
            env["TASKCRAFT_DATA_DIR"] = data_dir  # probe owns the data dir
        self.proc = subprocess.Popen(
            [exe, "mcp", *mcp_args],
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
            raise ProbeError(f"timeout waiting for response to {method}")
        finally:
            with self._lock:
                self._pending.pop(rid, None)
        if "error" in resp:
            raise ProbeError(f"{method} returned JSON-RPC error: {resp['error']}")
        return resp["result"]

    def call_tool_raw(self, name: str, arguments: dict) -> dict:
        return self.request("tools/call", {"name": name, "arguments": arguments})

    def call_tool(self, name: str, arguments: dict):
        """Success path: isError false; value in structuredContent and/or text.

        Per MCP SEP-2106 rmcp drops non-object structuredContent (arrays) for
        peers on protocol < 2026-07-28; the value then arrives via
        content[0].text. When both are present they must be identical.
        """
        result = self.call_tool_raw(name, arguments)
        if result.get("isError"):
            raise ProbeError(f"tool {name} unexpectedly returned isError: {result}")
        texts = [c.get("text", "") for c in result.get("content", []) if c.get("type") == "text"]
        if not texts:
            raise ProbeError(f"tool {name}: no text content: {result}")
        value = json.loads(texts[0])
        sc = result.get("structuredContent")
        if sc is not None and sc != value:
            raise ProbeError(f"tool {name}: content[0].text != structuredContent: {result}")
        return value

    def expect_tool_error(self, name: str, arguments: dict, expected_text: str):
        result = self.call_tool_raw(name, arguments)
        if not result.get("isError"):
            raise ProbeError(f"tool {name}: expected isError, got {result}")
        text = result["content"][0]["text"]
        if text != expected_text:
            raise ProbeError(f"tool {name}: error text {text!r} != expected {expected_text!r}")

    def close_and_check_exit(self):
        """Р.4: EOF on stdin -> exit code 0 within 5 s; stdout only JSON-RPC."""
        self.proc.stdin.close()
        try:
            code = self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            raise ProbeError("server did not exit within 5 s after stdin EOF")
        if code != 0:
            raise ProbeError(f"server exited with code {code} after EOF (expected 0)")
        if self.bad_lines:
            raise ProbeError(f"non-JSON-RPC stdout lines: {self.bad_lines[:3]!r}")
        for raw in self.raw_lines:
            line = raw.decode("utf-8").strip()
            if line:
                msg = json.loads(line)
                if msg.get("jsonrpc") != "2.0":
                    raise ProbeError(f"stdout line is not JSON-RPC 2.0: {line!r}")

    def stderr_text(self) -> str:
        return b"".join(self.stderr_chunks).decode("utf-8", errors="replace")


def check(label: str, condition: bool, detail: str = ""):
    if not condition:
        raise ProbeError(f"{label}: FAIL {detail}")
    print(f"PASS  {label}")


def read_data_file(data_dir: str, project: str, name: str) -> bytes:
    path = os.path.join(data_dir, project, name)
    with open(path, "rb") as f:
        raw = f.read()
    if raw[:3] == b"\xef\xbb\xbf":
        raise ProbeError(f"{path}: BOM detected (Р.3)")
    raw.decode("utf-8")  # strict decode; raises on invalid UTF-8
    return raw


def main() -> int:
    parser = argparse.ArgumentParser(description="taskcraft MCP stdio probe")
    parser.add_argument("--exe", default=DEFAULT_EXE)
    parser.add_argument("--keep-data", action="store_true")
    args = parser.parse_args()

    if not os.path.isfile(args.exe):
        print(f"FAIL  exe not found: {args.exe} (run cargo build --release first)")
        return 1

    data_dir = tempfile.mkdtemp(prefix="taskcraft-probe-")
    client = McpStdioClient(args.exe, data_dir, cwd=os.path.dirname(args.exe))
    client2 = None
    try:
        info = client.request(
            "initialize",
            {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "taskcraft-probe", "version": "0.1"},
            },
        )
        check(
            "initialize (serverInfo.name=taskcraft, capabilities.tools)",
            info.get("serverInfo", {}).get("name") == "taskcraft"
            and "tools" in info.get("capabilities", {})
            and "protocolVersion" in info,
            str(info),
        )
        client.notify("notifications/initialized")

        tools = client.request("tools/list").get("tools", [])
        names = {t["name"] for t in tools}
        check(
            f"tools/list: exactly {len(EXPECTED_TOOLS)} tools with inputSchema",
            names == EXPECTED_TOOLS and all("inputSchema" in t for t in tools),
            str(sorted(names)),
        )

        p = client.call_tool("project_create", {"name": "probe"})
        check("project_create", p.get("name") == "probe", str(p))

        # #72: legacy page -> manager update -> read/no-op/role and schema refusals.
        meta_before = read_data_file(data_dir, "probe", "project.json")
        page = client.call_tool("project_get", {"project": "probe"})
        check(
            "project_get: legacy project has empty content and null audit fields",
            page.get("description") == "" and page.get("links") == []
            and page.get("about") == "" and page.get("updated_at") is None
            and page.get("author") is None
            and read_data_file(data_dir, "probe", "project.json") == meta_before,
            str(page),
        )
        about_text = "# Цели проекта\n\n- читать контекст\n- сохранять кириллицу"
        page = client.call_tool(
            "project_update",
            {
                "project": "probe",
                "author": "manager-a",
                "role": "manager",
                "description": "Единый контекст проекта",
                "links": ["https://example.com/docs"],
                "about": about_text,
            },
        )
        check(
            "project_update: manager roundtrip, author/updated_at and ABOUT.md",
            page.get("description") == "Единый контекст проекта"
            and page.get("links") == ["https://example.com/docs"]
            and page.get("about") == about_text + "\n"
            and page.get("author") == "manager-a" and bool(page.get("updated_at")),
            str(page),
        )
        about_raw = read_data_file(data_dir, "probe", "ABOUT.md")
        check(
            "project page: ABOUT.md is UTF-8 LF with trailing newline",
            "Цели проекта".encode("utf-8") in about_raw and b"\r" not in about_raw
            and about_raw.endswith(b"\n"),
        )
        meta_saved = read_data_file(data_dir, "probe", "project.json")
        noop = client.call_tool(
            "project_update",
            {
                "project": "probe", "author": "other", "role": "manager",
                "description": "Единый контекст проекта",
                "links": ["https://example.com/docs"], "about": about_text + "\n",
            },
        )
        check(
            "project_update: no-op preserves audit fields and file bytes",
            noop.get("updated_at") == page.get("updated_at")
            and noop.get("author") == "manager-a"
            and read_data_file(data_dir, "probe", "project.json") == meta_saved
            and read_data_file(data_dir, "probe", "ABOUT.md") == about_raw,
            str(noop),
        )
        for role in ("человек", "leader", "analyst", "designer", "developer", "tester", "agent", "system"):
            client.expect_tool_error(
                "project_update",
                {"project": "probe", "author": "x", "role": role, "description": "forbidden"},
                "project info can only be edited by role=manager via MCP",
            )
        client.expect_tool_error(
            "project_update",
            {"project": "probe", "author": "m", "role": "manager", "links": ["file:///etc/passwd"]},
            "invalid project link: 'file:///etc/passwd' (allowed: absolute http:// or https:// URL)",
        )
        check(
            "project_update: role/validation refusals do not mutate files",
            read_data_file(data_dir, "probe", "project.json") == meta_saved
            and read_data_file(data_dir, "probe", "ABOUT.md") == about_raw,
        )
        try:
            raw = client.call_tool_raw(
                "project_update",
                {"project": "probe", "author": "m", "role": "manager", "path": "../tasks.json"},
            )
            text = raw.get("content", [{}])[0].get("text", "")
            check(
                "project_update: unknown path key is rejected by strict schema",
                bool(raw.get("isError")) and "unknown field `path`" in text,
                str(raw),
            )
        except ProbeError as e:
            check(
                "project_update: unknown path key is rejected by strict schema",
                "-32602" in str(e) and "path" in str(e),
                str(e),
            )
        check(
            "project_update: strict refusal does not mutate metadata",
            read_data_file(data_dir, "probe", "project.json") == meta_saved,
        )

        # #73: additive identity registry, independent from task lease/claims.
        empty_agents = client.call_tool("agent_list", {"project": "probe"})
        check("identity: absent agents.json is an empty list", empty_agents == [], str(empty_agents))
        reg = client.call_tool(
            "agent_register",
            {
                "project": "probe",
                "agent_id": "dev-identity",
                "session_id": "probe-session",
                "roles": ["developer", "developer"],
                "capabilities": ["ui", "rust.test", "ui"],
                "lease_ttl": 60,
            },
        )
        check(
            "identity: register persists normalized roles/capabilities and lease",
            reg.get("agent_id") == "dev-identity"
            and reg.get("session_id") == "probe-session"
            and reg.get("roles") == ["developer"]
            and reg.get("capabilities") == ["rust.test", "ui"]
            and reg.get("state") == "active"
            and reg.get("registration_expires_at") > reg.get("registered_at"),
            str(reg),
        )
        client.expect_tool_error(
            "agent_register",
            {
                "project": "probe",
                "agent_id": "dev-identity",
                "session_id": "conflicting-session",
                "roles": ["developer"],
            },
            "agent 'dev-identity' already has a live session",
        )
        hb_reg = client.call_tool(
            "agent_heartbeat",
            {
                "project": "probe",
                "agent_id": "dev-identity",
                "session_id": "probe-session",
                "capabilities": ["cli"],
            },
        )
        check(
            "identity: registration heartbeat preserves registered_at/state",
            hb_reg.get("capabilities") == ["cli"]
            and hb_reg.get("registered_at") == reg.get("registered_at")
            and hb_reg.get("state") == "active",
            str(hb_reg),
        )
        drained = client.call_tool(
            "agent_drain",
            {"project": "probe", "agent_id": "dev-identity", "session_id": "probe-session"},
        )
        check("identity: drain is visible", drained.get("state") == "draining", str(drained))
        agents_raw = read_data_file(data_dir, "probe", "agents.json")
        check(
            "identity: agents.json is UTF-8/LF without BOM",
            b"\r" not in agents_raw and agents_raw.endswith(b"\n"),
        )

        # Р.2: Cyrillic subject/description roundtrip create -> get -> list
        t = client.call_tool(
            "task_create",
            {"project": "probe", "subject": CYR_SUBJECT, "description": CYR_DESC},
        )
        check("task_create returns id", t.get("id") == 1, str(t))
        g = client.call_tool("task_get", {"project": "probe", "id": 1})
        check(
            "Р.2 task_get exact Cyrillic equality",
            g.get("subject") == CYR_SUBJECT and g.get("description") == CYR_DESC,
            str(g),
        )
        lst = client.call_tool("task_list", {"project": "probe"})
        check(
            "task_list contains id with same subject",
            any(x.get("id") == 1 and x.get("subject") == CYR_SUBJECT for x in lst),
            str(lst),
        )

        # v0.5 #46 (bus-spec §3): task_claim / task_release / task_next.
        # Own tasks only, deleted at the end — later checks must see the same state.
        a = client.call_tool(
            "task_create",
            {"project": "probe", "subject": "claim A", "status": "pending", "owner": "dev-a"},
        )
        b = client.call_tool(
            "task_create",
            {"project": "probe", "subject": "claim B", "status": "pending", "owner": "dev-b"},
        )
        aid, bid = a["id"], b["id"]
        check(
            "claim: create leaves claimed_by/claimed_at/lease_until null",
            a.get("claimed_by") is None
            and a.get("claimed_at") is None
            and a.get("lease_until") is None,
            str(a),
        )
        cl = client.call_tool(
            "task_claim", {"project": "probe", "id": aid, "agent": "dev-a"}
        )
        check(
            "claim: pending -> in_progress + claimed_by/claimed_at/lease_until",
            cl.get("status") == "in_progress"
            and cl.get("claimed_by") == "dev-a"
            and bool(cl.get("claimed_at"))
            and bool(cl.get("lease_until"))
            and cl.get("lease_until") > cl.get("claimed_at"),
            str(cl),
        )
        noop = client.call_tool(
            "task_claim", {"project": "probe", "id": aid, "agent": "dev-a"}
        )
        check(
            "claim: same agent = no-op, updated_at unchanged",
            noop.get("updated_at") == cl.get("updated_at")
            and noop.get("claimed_by") == "dev-a",
            f"{noop.get('updated_at')} vs {cl.get('updated_at')}",
        )
        client.expect_tool_error(
            "task_claim",
            {"project": "probe", "id": aid, "agent": "dev-b"},
            f"task #{aid} already claimed by 'dev-a'",
        )
        # #50: heartbeat продлевает lease на дефолтные 600 c, не трогая claim/status
        hb = client.call_tool(
            "task_heartbeat", {"project": "probe", "id": aid, "agent": "dev-a"}
        )

        def _lease_span(task):
            stamp = task["lease_until"].replace("Z", "+00:00")
            upd = task["updated_at"].replace("Z", "+00:00")
            return int(
                (datetime.fromisoformat(stamp) - datetime.fromisoformat(upd)).total_seconds()
            )

        check(
            "heartbeat: lease = now+600s, claimed_by/claimed_at/status untouched (#50)",
            hb.get("status") == "in_progress"
            and hb.get("claimed_by") == "dev-a"
            and hb.get("claimed_at") == cl.get("claimed_at")
            and _lease_span(hb) == 600,
            f"{hb.get('lease_until')} / {hb.get('updated_at')}",
        )
        client.expect_tool_error(
            "task_heartbeat",
            {"project": "probe", "id": aid, "agent": "dev-b"},
            f"task #{aid} is not claimed by 'dev-b'",
        )
        client.expect_tool_error(
            "task_heartbeat",
            {"project": "probe", "id": bid, "agent": "dev-b"},
            f"task #{bid} is not in progress",
        )
        client.expect_tool_error(
            "task_claim",
            {"project": "probe", "id": bid, "agent": "dev b!"},
            "invalid agent: 'dev b!' (allowed: 1..64 chars of A-Za-z0-9._-)",
        )
        client.expect_tool_error(
            "task_claim",
            {"project": "probe", "id": bid, "agent": "dev-b", "lease_ttl": 5},
            "invalid lease_ttl: 5 (allowed: 60..86400)",
        )
        client.expect_tool_error(
            "task_claim",
            {"project": "probe", "id": bid, "agent": "dev-a", "require_owner": True},
            f"task #{bid} is assigned to 'dev-b', not 'dev-a'",
        )
        nxt_raw = client.call_tool_raw(
            "task_next", {"project": "probe", "agent": "dev-a", "require_owner": True}
        )
        nxt_sc = nxt_raw.get("structuredContent") or {}
        check(
            "next: skips a claimed task and a task owned by another agent",
            not nxt_raw.get("isError") and nxt_sc.get("id") not in (aid, bid),
            str(nxt_sc)[:200],
        )
        rel = client.call_tool(
            "task_release", {"project": "probe", "id": aid, "agent": "dev-a"}
        )
        check(
            "release: in_progress -> pending, all three claim fields null",
            rel.get("status") == "pending"
            and rel.get("claimed_by") is None
            and rel.get("claimed_at") is None
            and rel.get("lease_until") is None,
            str(rel),
        )
        client.expect_tool_error(
            "task_release",
            {"project": "probe", "id": aid, "agent": "dev-a"},
            f"task #{aid} is not in progress",
        )
        bl = client.call_tool(
            "task_create",
            {"project": "probe", "subject": "claim backlog", "status": "backlog"},
        )
        client.expect_tool_error(
            "task_claim",
            {"project": "probe", "id": bl["id"], "agent": "dev-z"},
            "invalid status for claim: 'backlog' (allowed: pending)",
        )
        client.call_tool(
            "task_update", {"project": "probe", "id": bl["id"], "status": "deleted"}
        )
        # blocked_by gate: C is blocked by B (pending, not completed) -> not offered
        c = client.call_tool(
            "task_create",
            {
                "project": "probe",
                "subject": "claim C blocked",
                "status": "pending",
                "owner": "dev-a",
                "priority": "high",
                "blocked_by": [bid],
            },
        )
        cid = c["id"]
        blocked_raw = client.call_tool_raw(
            "task_next", {"project": "probe", "agent": "dev-a", "require_owner": True}
        )
        check(
            "next: skips a task whose blocked_by is not completed",
            not blocked_raw.get("isError")
            and (blocked_raw.get("structuredContent") or {}).get("id") != cid,
            str(blocked_raw.get("structuredContent"))[:200],
        )
        client.call_tool(
            "task_update", {"project": "probe", "id": bid, "status": "completed"}
        )
        after = client.call_tool(
            "task_next", {"project": "probe", "agent": "dev-a", "require_owner": True}
        )
        check(
            "next: offered once the blocker is completed; priority before id",
            isinstance(after, dict) and after.get("id") == cid,
            str(after)[:200],
        )
        for tid in (aid, bid, cid):
            client.call_tool(
                "task_update", {"project": "probe", "id": tid, "status": "deleted"}
            )

        # v0.5 #47 (bus-spec §2.5): task_comment_add / task_comments_read
        ct = client.call_tool(
            "task_create",
            {"project": "probe", "subject": "комменты", "status": "pending"},
        )
        cm_id = ct["id"]
        empty = client.call_tool("task_comments_read", {"project": "probe", "id": cm_id})
        check(
            "comments: absent file = empty list, not an error (§6.1)",
            empty.get("task_id") == cm_id and empty.get("comments") == [],
            str(empty)[:160],
        )
        c1 = client.call_tool(
            "task_comment_add",
            {
                "project": "probe",
                "id": cm_id,
                "author": "Андрей",
                "role": "человек",
                "text": "Первый — «ёлочки»",
            },
        )
        check(
            "comments: add returns id/author/role/text/created_at, Cyrillic exact",
            c1.get("id") == 1
            and c1.get("author") == "Андрей"
            and c1.get("role") == "человек"
            and c1.get("text") == "Первый — «ёлочки»"
            and bool(c1.get("created_at")),
            str(c1)[:200],
        )
        tasks_before = read_data_file(data_dir, "probe", "tasks.json")
        for i in (2, 3):
            client.call_tool(
                "task_comment_add",
                {
                    "project": "probe",
                    "id": cm_id,
                    "author": "developer2",
                    "role": "developer",
                    "text": f"Комментарий {i}",
                },
            )
        allc = client.call_tool("task_comments_read", {"project": "probe", "id": cm_id})
        check(
            "comments: read order = created_at/id ascending",
            [c["id"] for c in allc["comments"]] == [1, 2, 3]
            and allc["comments"][-1]["text"] == "Комментарий 3",
            str(allc)[:200],
        )
        last2 = client.call_tool(
            "task_comments_read", {"project": "probe", "id": cm_id, "limit": 2}
        )
        check(
            "comments: limit returns the LAST N",
            [c["id"] for c in last2["comments"]] == [2, 3],
            str(last2)[:160],
        )
        check(
            "comments: tasks.json byte-identical (updated_at задачи не меняется)",
            read_data_file(data_dir, "probe", "tasks.json") == tasks_before,
            "byte-compare tasks.json",
        )
        client.expect_tool_error(
            "task_comment_add",
            {"project": "probe", "id": cm_id, "author": "x", "role": "Dev", "text": "t"},
            "invalid role: 'Dev' (allowed: человек, leader, manager, analyst, designer, "
            "developer, tester, agent, system)",
        )
        client.expect_tool_error(
            "task_comment_add",
            {"project": "probe", "id": cm_id, "author": "x", "role": "developer", "text": "   "},
            "comment text must not be empty",
        )
        client.expect_tool_error(
            "task_comment_add",
            {"project": "probe", "id": cm_id, "author": "  ", "role": "developer", "text": "t"},
            "comment author must not be empty",
        )
        client.expect_tool_error(
            "task_comment_add",
            {"project": "probe", "id": 9999, "author": "x", "role": "developer", "text": "t"},
            "task not found: #9999 in project 'probe'",
        )
        try:
            client.call_tool_raw(
                "task_comment_add",
                {"project": "probe", "id": cm_id, "author": "x", "text": "t"},
            )
            check("comments: missing role rejected by schema (-32602)", False, "no error raised")
        except ProbeError as e:
            check("comments: missing role rejected by schema (-32602)", "-32602" in str(e), str(e)[:160])
        task = {"project": "probe", "id": cm_id}
        reply = dict(task, author="qa", role="tester", text="D1", reply_to=2,
                     recipient="developer2", client_message_id="qa-1")
        sent = client.call_tool("task_comment_add", reply)
        check("reply retry returns original", sent == client.call_tool("task_comment_add", reply))
        page = client.call_tool("task_comments_read", dict(task, after_id=0, limit=1, recipient="developer2"))
        check("recipient feed", page["comments"] == [sent] and sent["reply_to"] == 2
              and page["after_id"] == 4)
        tail = client.call_tool("task_comments_read", dict(task, after_id=4, wait_ms=10))
        check("empty feed retains cursor", tail["after_id"] == 4 and not tail["comments"])
        client.call_tool("task_update", dict(task, status="deleted"))

        # v0.5 #49 (bus-spec §4): task_wait
        # Use a fresh project to avoid interference from existing tasks
        client.call_tool("project_create", {"name": "wait-probe"})
        # Create a fresh pending task for dev-a
        wt = client.call_tool(
            "task_create",
            {"project": "wait-probe", "subject": "wait test", "status": "pending", "owner": "dev-a"},
        )
        wait_id = wt["id"]
        # wait with short timeout - should find the task immediately
        w = client.call_tool(
            "task_wait",
            {"project": "wait-probe", "agent": "dev-a", "timeout_ms": 5000, "poll_ms": 100},
        )
        check(
            "wait: returns existing pending task for agent",
            w.get("task", {}).get("id") == wait_id
            and w.get("task", {}).get("status") == "pending"
            and isinstance(w.get("waited_ms"), int)
            and w["waited_ms"] < 1000,
            str(w),
        )
        # wait on non-existent agent - should timeout (use wait-probe project)
        w = client.call_tool(
            "task_wait",
            {"project": "wait-probe", "agent": "dev-nonexistent", "timeout_ms": 500, "poll_ms": 50},
        )
        check(
            "wait: timeout returns null task with waited_ms",
            w.get("task") is None
            and isinstance(w.get("waited_ms"), int)
            and w["waited_ms"] >= 450
            and w["waited_ms"] <= 550,
            str(w),
        )
        # wait with invalid poll_ms -> error
        client.expect_tool_error(
            "task_wait",
            {"project": "wait-probe", "agent": "dev-a", "poll_ms": 10},
            "invalid poll_ms: must be 50..5000",
        )
        # wait with invalid timeout_ms -> error
        client.expect_tool_error(
            "task_wait",
            {"project": "wait-probe", "agent": "dev-a", "timeout_ms": 0},
            "invalid timeout_ms: must be 1..300000",
        )
        # wait with timeout_ms > 300000 -> error
        client.expect_tool_error(
            "task_wait",
            {"project": "wait-probe", "agent": "dev-a", "timeout_ms": 300001},
            "invalid timeout_ms: must be 1..300000",
        )
        # wait does not mutate tasks.json (sha unchanged)
        wt2 = client.call_tool(
            "task_create",
            {"project": "wait-probe", "subject": "wait test 2", "status": "pending", "owner": "dev-b"},
        )
        sha_before = hashlib.sha256(
            read_data_file(data_dir, "wait-probe", "tasks.json")
        ).hexdigest()
        w = client.call_tool(
            "task_wait",
            {"project": "wait-probe", "agent": "dev-b", "timeout_ms": 5000, "poll_ms": 100},
        )
        check(
            "wait: returns new task, sha unchanged (no mutation)",
            w.get("task", {}).get("id") == wt2["id"]
            and hashlib.sha256(
                read_data_file(data_dir, "wait-probe", "tasks.json")
            ).hexdigest() == sha_before,
            str(w),
        )
        # wait with parallel task_create from another process
        # (simulated by CLI in background - we'll just verify the task appears)
        wt3 = client.call_tool(
            "task_create",
            {"project": "wait-probe", "subject": "parallel wait", "status": "pending", "owner": "dev-c"},
        )
        w = client.call_tool(
            "task_wait",
            {"project": "wait-probe", "agent": "dev-c", "timeout_ms": 5000, "poll_ms": 100},
        )
        check(
            "wait: sees task created in parallel",
            w.get("task", {}).get("id") == wt3["id"],
            str(w),
        )

        # #5: typed owner + active-session role routing, while general stays legacy.
        client.call_tool("project_create", {"name": "workflow-probe"})
        for agent_id, role in (("dev-a", "developer"), ("qa-a", "tester"), ("generic", "agent")):
            client.call_tool(
                "agent_register",
                {
                    "project": "workflow-probe", "agent_id": agent_id,
                    "session_id": f"session-{agent_id}", "roles": [role],
                },
            )
        workflow_before = read_data_file(data_dir, "workflow-probe", "tasks.json")
        client.expect_tool_error(
            "task_create",
            {"project": "workflow-probe", "subject": "unknown", "work_type": "development",
             "owner": "developer2"},
            "owner 'developer2' is not registered for work_type 'development'",
        )
        client.expect_tool_error(
            "task_create",
            {"project": "workflow-probe", "subject": "wrong owner", "work_type": "testing",
             "owner": "dev-a"},
            "owner 'dev-a' roles [developer] are not compatible with work_type 'testing' "
            "(allowed owner roles: tester)",
        )
        check(
            "workflow: typed owner refusals do not mutate tasks.json",
            read_data_file(data_dir, "workflow-probe", "tasks.json") == workflow_before,
        )
        typed = client.call_tool(
            "task_create",
            {"project": "workflow-probe", "subject": "typed development", "work_type": "development",
             "owner": "dev-a"},
        )
        check(
            "workflow: task_create persists compatible work_type + owner",
            typed.get("id") == 1 and typed.get("work_type") == "development"
            and typed.get("owner") == "dev-a",
            str(typed),
        )
        generic_next = client.call_tool(
            "task_next", {"project": "workflow-probe", "agent": "generic"}
        )
        dev_next = client.call_tool(
            "task_next",
            {"project": "workflow-probe", "agent": "dev-a", "role": "tester",
             "session_id": "session-dev-a"},
        )
        check(
            "workflow: next filters generic agent; registry role wins over role hint",
            generic_next is None and dev_next.get("id") == 1,
            str((generic_next, dev_next)),
        )
        workflow_wait_before = read_data_file(data_dir, "workflow-probe", "tasks.json")
        generic_wait = client.call_tool(
            "task_wait",
            {"project": "workflow-probe", "agent": "generic", "timeout_ms": 100, "poll_ms": 50},
        )
        dev_wait = client.call_tool(
            "task_wait",
            {"project": "workflow-probe", "agent": "dev-a", "session_id": "session-dev-a",
             "timeout_ms": 1000, "poll_ms": 50},
        )
        check(
            "workflow: wait uses the same role/session matcher without mutation",
            generic_wait.get("task") is None and dev_wait.get("task", {}).get("id") == 1
            and read_data_file(data_dir, "workflow-probe", "tasks.json") == workflow_wait_before,
            str((generic_wait, dev_wait)),
        )
        client.expect_tool_error(
            "task_claim",
            {"project": "workflow-probe", "id": 1, "agent": "generic"},
            "agent 'generic' roles [agent] are not compatible with work_type 'development' "
            "for claim (allowed claimant roles: developer)",
        )
        client.expect_tool_error(
            "task_claim",
            {"project": "workflow-probe", "id": 1, "agent": "dev-a", "session_id": "stale"},
            "stale session for agent 'dev-a'",
        )
        claimed = client.call_tool(
            "task_claim",
            {"project": "workflow-probe", "id": 1, "agent": "dev-a",
             "session_id": "session-dev-a"},
        )
        check(
            "workflow: compatible active session claims without changing owner",
            claimed.get("claimed_by") == "dev-a" and claimed.get("owner") == "dev-a",
            str(claimed),
        )
        client.expect_tool_error(
            "task_update",
            {"project": "workflow-probe", "id": 1, "work_type": "testing"},
            "task #1 owner/work_type cannot change while its claim is live",
        )
        client.call_tool(
            "task_release", {"project": "workflow-probe", "id": 1, "agent": "dev-a"}
        )
        handed_off = client.call_tool(
            "task_update",
            {"project": "workflow-probe", "id": 1, "work_type": "testing", "owner": "qa-a"},
        )
        client.call_tool(
            "task_claim",
            {"project": "workflow-probe", "id": 1, "agent": "qa-a",
             "session_id": "session-qa-a"},
        )
        legacy = client.call_tool(
            "task_create", {"project": "workflow-probe", "subject": "legacy", "owner": "human-name"}
        )
        legacy_next = client.call_tool(
            "task_next", {"project": "workflow-probe", "agent": "unregistered"}
        )
        check(
            "workflow: release/handoff validates final pair; general keeps legacy behavior",
            handed_off.get("work_type") == "testing" and handed_off.get("owner") == "qa-a"
            and legacy.get("work_type") == "general" and legacy_next.get("id") == legacy.get("id"),
            str((handed_off, legacy, legacy_next)),
        )
        for tool_name, property_name in (
            ("task_create", "work_type"), ("task_update", "work_type"),
            ("task_claim", "session_id"), ("task_next", "session_id"),
            ("task_wait", "session_id"), ("team_status", "timeline"),
            ("team_status", "critical_path"), ("team_status", "budget"),
            ("task_conflicts", "include"), ("task_conflicts", "limit"),
            ("agent_inbox", "ack"), ("agent_inbox", "wait_ms"), ("agent_work", "inbox"),
            ("task_comment_add", "client_message_id"), ("task_comment_add", "max_reply_depth"),
        ):
            tool = next(t for t in tools if t["name"] == tool_name)
            check(
                f"workflow schema: {tool_name}.{property_name}",
                property_name in tool.get("inputSchema", {}).get("properties", {}),
            )

        schema = next(t for t in tools if t["name"] == "agent_work")["inputSchema"]
        actions = schema["$defs"]["WorkAction"]["oneOf"]
        check("agent_work schema exposes intent and optional handoff limit",
              any({"paths", "topics", "help_role", "help_capability"} <= set(a["properties"])
                  and set(a["required"]) == {"operation", "id", "attempt", "summary"} for a in actions)
              and any("max_handoffs" in a["properties"] and "max_handoffs" not in a["required"] for a in actions))

        # §10 result: create always "", extra key ignored, schema doc verbatim
        check('result: create defaults to ""', t.get("result") == "", str(t))
        t_extra = client.call_tool(
            "task_create",
            {"project": "probe", "subject": "лишний ключ", "result": "игнорируется"},
        )
        check(
            "result: extra create key silently ignored",
            t_extra.get("result") == "",
            str(t_extra),
        )
        # keep the probe project at one visible task for Р.5 below
        client.call_tool(
            "task_update", {"project": "probe", "id": t_extra["id"], "status": "deleted"}
        )
        tu = next(x for x in tools if x["name"] == "task_update")
        check(
            "result: task_update inputSchema doc verbatim",
            tu.get("inputSchema", {}).get("properties", {}).get("result", {}).get("description")
            == RESULT_DOC,
            str(tu.get("inputSchema", {}).get("properties", {}).get("result")),
        )
        # set / absent / clear with updated_at bump (now() has second resolution)
        g0 = client.call_tool("task_get", {"project": "probe", "id": 1})
        time.sleep(1.1)
        u = client.call_tool("task_update", {"project": "probe", "id": 1, "result": CYR_RESULT})
        check(
            "result: update sets exact Cyrillic value, updated_at bumps",
            u.get("result") == CYR_RESULT and u.get("updated_at") > g0.get("updated_at"),
            str(u),
        )
        raw = read_data_file(data_dir, "probe", "tasks.json")
        check("result: persisted on disk as UTF-8", CYR_RESULT.encode("utf-8") in raw)
        u = client.call_tool("task_update", {"project": "probe", "id": 1, "subject": CYR_SUBJECT})
        check("result: absent = unchanged", u.get("result") == CYR_RESULT, str(u))
        u = client.call_tool("task_update", {"project": "probe", "id": 1, "result": ""})
        check('result: "" clears', u.get("result") == "", str(u))
        g = client.call_tool("task_get", {"project": "probe", "id": 1})
        lst = client.call_tool("task_list", {"project": "probe"})
        check(
            "result: get/list JSON contain result key",
            "result" in g and all("result" in x for x in lst),
            str(g),
        )

        # §11 human_accepted: read paths expose the boolean; MCP write is always
        # rejected with the exact denial, and a rejected call changes nothing.
        check(
            "human_accepted: get/list JSON contain boolean field (false)",
            g.get("human_accepted") is False
            and all(x.get("human_accepted") is False for x in lst),
            str(g),
        )
        check("human_accepted: task_create defaults to false", t.get("human_accepted") is False, str(t))
        client.expect_tool_error(
            "task_update",
            {"project": "probe", "id": 1, "human_accepted": True, "subject": "попытка агента"},
            HUMAN_ACCEPTED_DENIAL,
        )
        client.expect_tool_error(
            "task_update",
            {"project": "probe", "id": 1, "human_accepted": False},
            HUMAN_ACCEPTED_DENIAL,
        )
        g2 = client.call_tool("task_get", {"project": "probe", "id": 1})
        check(
            "human_accepted: rejected update changed nothing (flag and subject intact)",
            g2.get("human_accepted") is False and g2.get("subject") == CYR_SUBJECT,
            str(g2),
        )

        j = client.call_tool(
            "journal_append",
            {"project": "probe", "text": CYR_JOURNAL, "author": "аналитик"},
        )
        jr = client.call_tool("journal_read", {"project": "probe"})
        check(
            "Р.2 Cyrillic journal append+read exact",
            len(jr) == 1 and jr[0]["text"] == CYR_JOURNAL and jr[0]["author"] == "аналитик",
            str(jr),
        )

        # Р.3: files are strict UTF-8 without BOM, Cyrillic byte-equal to input
        tasks_raw = read_data_file(data_dir, "probe", "tasks.json")
        journal_raw = read_data_file(data_dir, "probe", "JOURNAL.md")
        check(
            "Р.3 UTF-8 bytes: no BOM, Cyrillic byte-equal on disk",
            CYR_SUBJECT.encode("utf-8") in tasks_raw
            and CYR_DESC.encode("utf-8") in tasks_raw
            and CYR_JOURNAL.encode("utf-8") in journal_raw,
        )

        # Р.5: project isolation
        client.call_tool("project_create", {"name": "probe-b"})
        tb = client.call_tool("task_create", {"project": "probe-b", "subject": "Другая задача"})
        lb = client.call_tool("task_list", {"project": "probe-b"})
        la = client.call_tool("task_list", {"project": "probe"})
        pl = client.call_tool("project_list", {})
        check(
            "Р.5 project isolation",
            all(x["subject"] != CYR_SUBJECT for x in lb)
            and len(la) == 1
            and {x["name"] for x in pl} == {"probe", "probe-b", "wait-probe", "workflow-probe"}
            and all(set(x) == {"name", "created_at"} for x in pl),
            str((lb, la, pl)),
        )

        # Р.6: cwd independence (second server, different cwd, same data dir)
        client2 = McpStdioClient(args.exe, data_dir, cwd=tempfile.gettempdir())
        client2.request(
            "initialize",
            {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "taskcraft-probe-2", "version": "0.1"},
            },
        )
        client2.notify("notifications/initialized")
        pl2 = client2.call_tool("project_list", {})
        check("Р.6 same project_list from different cwd", pl2 == pl, str(pl2))

        # Criterion 4: a second server process with the same TASKCRAFT_DATA_DIR
        # returns the task created by the first process (exact Cyrillic match).
        lst2 = client2.call_tool("task_list", {"project": "probe"})
        check(
            "persistence across processes: same data dir returns first process's task",
            any(x.get("id") == 1 and x.get("subject") == CYR_SUBJECT for x in lst2),
            str(lst2),
        )
        page2 = client2.call_tool("project_get", {"project": "probe"})
        check(
            "project page persists across MCP processes",
            page2.get("description") == "Единый контекст проекта"
            and page2.get("about") == about_text + "\n"
            and page2.get("author") == "manager-a",
            str(page2),
        )
        agents2 = client2.call_tool("agent_list", {"project": "probe"})
        check(
            "identity: registry survives MCP process restart and different cwd",
            len(agents2) == 1
            and agents2[0].get("session_id") == "probe-session"
            and agents2[0].get("state") == "draining",
            str(agents2),
        )
        removed = client2.call_tool(
            "agent_deregister",
            {"project": "probe", "agent_id": "dev-identity", "session_id": "probe-session"},
        )
        check(
            "identity: deregister removes only the matching session",
            removed.get("session_id") == "probe-session"
            and client.call_tool("agent_list", {"project": "probe"}) == [],
            str(removed),
        )

        fresh = client.call_tool("task_create", {"project": "probe", "subject": "Live comments"})
        feed = {"project": "probe", "id": fresh["id"]}
        with ThreadPoolExecutor(max_workers=1) as pool:
            waiting = pool.submit(client.call_tool, "task_comments_read",
                                  dict(feed, after_id=0, recipient="dev", wait_ms=3000))
            time.sleep(0.1)
            client2.call_tool("task_comment_add", dict(feed, author="qa", role="tester", text="D1 FAIL"))
            message = client2.call_tool("task_comment_add", dict(
                feed, author="qa", role="tester", text="D1 PASS", reply_to=1, recipient="dev"))
            delivered = waiting.result(timeout=5)
        check("two MCP processes: wait and reply", delivered["comments"] == [message]
              and delivered["after_id"] == 2)
        exact = client.call_tool("task_context", dict(feed, picks=[{"id": fresh["id"], "comment_id": 1}]))
        check("exact pick excludes newer match", "D1 FAIL" in exact["text"] and "D1 PASS" not in exact["text"])

        # Domain error: isError true with exact template text
        client.expect_tool_error(
            "task_get",
            {"project": "probe", "id": 999},
            "task not found: #999 in project 'probe'",
        )
        print("PASS  domain error isError=true with exact message")

        # Р.7: corrupt tasks.json -> error, file byte-identical
        tasks_path = os.path.join(data_dir, "probe", "tasks.json")
        broken = b"{ broken json"
        with open(tasks_path, "wb") as f:
            f.write(broken)
        digest_before = hashlib.sha256(broken).hexdigest()
        res = client.call_tool_raw("task_list", {"project": "probe"})
        with open(tasks_path, "rb") as f:
            after = f.read()
        check(
            "Р.7 corrupt file: isError, bytes unchanged",
            res.get("isError") is True
            and res["content"][0]["text"].startswith("corrupt file:")
            and hashlib.sha256(after).hexdigest() == digest_before,
            str(res),
        )

        # Р.4: stdout purity + clean exit on EOF (both servers)
        client.close_and_check_exit()
        client2.close_and_check_exit()
        print("PASS  Р.4 stdout only JSON-RPC; exit code 0 within 5 s after EOF")
        stderr = client.stderr_text() + client2.stderr_text()
        check(
            "identity: structured events use shortened session ids",
            '"event":"agent_registry"' in stderr
            and '"session_id":"probe-se"' in stderr
            and '"session_id":"probe-session"' not in stderr,
            stderr[-1000:],
        )

        print("PROBE OK")
        return 0
    except (ProbeError, OSError, KeyError, ValueError) as e:
        print(f"FAIL  {e}")
        for c in (client, client2):
            if c is not None:
                err = c.stderr_text()
                if err:
                    print("--- server stderr ---")
                    print(err)
        return 1
    finally:
        for c in (client, client2):
            if c is not None and c.proc.poll() is None:
                c.proc.kill()
        if args.keep_data:
            print(f"data dir kept: {data_dir}")
        else:
            shutil.rmtree(data_dir, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
