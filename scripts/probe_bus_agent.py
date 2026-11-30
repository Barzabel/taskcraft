#!/usr/bin/env python3
"""Probe for task #51: two independent agent processes connect to same data-dir,
pick up tasks via task_wait, claim, comment, set result, complete. No live data touched."""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

DEFAULT_EXE = str(Path(__file__).resolve().parent.parent / "target" / "release" / "taskcraft-cli.exe")
AGENT_SCRIPT = str(Path(__file__).resolve().parent.parent / "tasks" / "bus_agent.py")


def log(msg: str):
    print(f"[{time.strftime('%H:%M:%S')}] {msg}", file=sys.stderr, flush=True)


def run_agent(exe: str, script: str, data_dir: str, project: str, agent_id: str, role: str, once: bool, results: dict, key: str):
    """Run one agent process and capture its output (bytes, decode UTF-8 explicitly)."""
    try:
        proc = subprocess.Popen(
            [sys.executable, script, "--exe", exe, "--data-dir", data_dir, "--project", project, "--agent", agent_id, "--role", role] + (["--once"] if once else []),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        stdout_bytes, stderr_bytes = proc.communicate(timeout=60)
        stdout = stdout_bytes.decode("utf-8", errors="replace")
        stderr = stderr_bytes.decode("utf-8", errors="replace")
        results[key] = {
            "exit_code": proc.returncode,
            "stdout": stdout,
            "stderr": stderr,
        }
        if proc.returncode != 0:
            log(f"Agent {agent_id} FAILED (exit {proc.returncode}): {stderr[:200]}")
        else:
            log(f"Agent {agent_id} OK")
    except subprocess.TimeoutExpired:
        proc.kill()
        results[key] = {"exit_code": -1, "stdout": "", "stderr": "timeout"}
        log(f"Agent {agent_id} TIMEOUT")
    except Exception as e:
        results[key] = {"exit_code": -1, "stdout": "", "stderr": str(e)}
        log(f"Agent {agent_id} ERROR: {e}")


def check(label: str, condition: bool, detail: str = ""):
    if not condition:
        raise RuntimeError(f"{label}: FAIL {detail}")
    print(f"PASS  {label}")


def read_json_file(path: str):
    with open(path, "rb") as f:
        raw = f.read()
    if raw[:3] == b"\xef\xbb\xbf":
        raise RuntimeError(f"{path}: BOM detected")
    return json.loads(raw.decode("utf-8"))


def main() -> int:
    parser = argparse.ArgumentParser(description="Probe for bus agent POC (task #51)")
    parser.add_argument("--exe", default=DEFAULT_EXE)
    parser.add_argument("--agent-script", default=AGENT_SCRIPT)
    parser.add_argument("--keep-data", action="store_true")
    args = parser.parse_args()

    if not os.path.isfile(args.exe):
        print(f"FAIL  exe not found: {args.exe} (run cargo build --release first)")
        return 1
    if not os.path.isfile(args.agent_script):
        print(f"FAIL  agent script not found: {args.agent_script}")
        return 1

    data_dir = tempfile.mkdtemp(prefix="taskcraft-bus-agent-probe-")
    project = "probe-bus"
    log(f"Using temp data dir: {data_dir}")

    try:
        # Start the server once to create project and tasks
        # We'll use the CLI to set up initial state
        cli_exe = args.exe
        subprocess.run(
            [cli_exe, "--data-dir", data_dir, "project", "create", project],
            check=True, capture_output=True, text=True, encoding="utf-8"
        )

        # Create 2 pending tasks with different owners (so each agent can claim one)
        for i, owner in enumerate(["agent-a", "agent-b"], 1):
            subprocess.run(
                [cli_exe, "--data-dir", data_dir, "task", "create", project,
                 f"Task for {owner}", "--status", "pending", "--owner", owner],
                check=True, capture_output=True, text=True, encoding="utf-8"
            )

        log("Created project and 2 pending tasks")

        # Record SHA of tasks.json before agents run
        tasks_path = os.path.join(data_dir, project, "tasks.json")
        sha_before = hashlib.sha256(open(tasks_path, "rb").read()).hexdigest()
        log(f"tasks.json SHA before: {sha_before[:16]}...")

        # Run two agents in parallel
        results = {}
        threads = [
            threading.Thread(target=run_agent, args=(args.exe, args.agent_script, data_dir, project, "agent-a", "agent", True, results, "agent-a")),
            threading.Thread(target=run_agent, args=(args.exe, args.agent_script, data_dir, project, "agent-b", "agent", True, results, "agent-b")),
        ]
        for t in threads:
            t.start()
        for t in threads:
            t.join(timeout=60)

        # Check results
        for agent_id in ["agent-a", "agent-b"]:
            r = results.get(agent_id, {})
            check(f"Agent {agent_id} exited cleanly", r.get("exit_code") == 0, f"stderr: {r.get('stderr', '')[:200]}")

        # Record SHA after
        sha_after = hashlib.sha256(open(tasks_path, "rb").read()).hexdigest()
        log(f"tasks.json SHA after: {sha_after[:16]}...")

        # Verify task states
        tasks_data = read_json_file(tasks_path)
        tasks = tasks_data["tasks"]
        check("Exactly 2 tasks exist", len(tasks) == 2)

        completed = [t for t in tasks if t["status"] == "completed"]
        check("Both tasks completed", len(completed) == 2, f"statuses: {[t['status'] for t in tasks]}")

        # Per bus spec §12.2, claim fields are cleared when task moves to completed/deleted.
        # Verify evidence that agents did the work: result set, comments with role=agent.
        for t in completed:
            check(f"Task #{t['id']} has result", bool(t.get("result")), f"result: {t.get('result')}")
            # claimed_* cleared on completion - this is expected per spec
            check(f"Task #{t['id']} claimed_by cleared on completion", t.get("claimed_by") is None)
            check(f"Task #{t['id']} claimed_at cleared on completion", t.get("claimed_at") is None)
            check(f"Task #{t['id']} lease_until cleared on completion", t.get("lease_until") is None)

        # Verify comments exist
        comments_dir = os.path.join(data_dir, project, "comments")
        check("Comments directory exists", os.path.isdir(comments_dir))
        comment_files = [f for f in os.listdir(comments_dir) if f.endswith(".json")]
        check("Two comment files (one per task)", len(comment_files) == 2)

        for cf in comment_files:
            comments_data = read_json_file(os.path.join(comments_dir, cf))
            check(f"Comments for task {comments_data['task_id']} has entries", len(comments_data["comments"]) >= 2,
                  f"got {len(comments_data['comments'])} comments")
            # First comment should be "started", last should be "completed"
            roles = [c["role"] for c in comments_data["comments"]]
            check(f"All comments have role=agent", all(r == "agent" for r in roles))

        # Verify no double-claim: each task handled by different agent
        # (Check via result text or comments since claimed_by is cleared on completion)
        result_agents = []
        for t in completed:
            # Extract agent from result text: "Выполнено агентом agent-a..."
            result = t.get("result", "")
            if "агентом " in result:
                agent = result.split("агентом ")[1].split(".")[0]
                result_agents.append(agent)
        check("No double claim: unique agents via result", len(set(result_agents)) == 2,
              f"agents from result: {result_agents}")

        # Verify live data dir not touched
        live_data = r"B:\code\taskcraft\data"
        if os.path.exists(live_data):
            live_tasks = os.path.join(live_data, "taskcraft", "tasks.json")
            if os.path.exists(live_tasks):
                live_sha = hashlib.sha256(open(live_tasks, "rb").read()).hexdigest()
                # We can't easily know original SHA, but at least verify it's readable
                log(f"Live data tasks.json readable, SHA: {live_sha[:16]}...")

        print("\nALL CHECKS PASSED — BUS AGENT POC OK")
        return 0

    except Exception as e:
        print(f"FAIL  {e}")
        return 1
    finally:
        if not args.keep_data:
            shutil.rmtree(data_dir, ignore_errors=True)
            log(f"Cleaned up temp data dir")
        else:
            log(f"Kept temp data dir: {data_dir}")


if __name__ == "__main__":
    sys.exit(main())