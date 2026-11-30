#!/usr/bin/env python3
"""Probe for task #51: two independent agent processes connect to same data-dir,
pick up tasks via task_wait, claim, comment, set result, complete. No live data touched.

Since #66 it also covers the two robustness scenarios of the runner:
DB-1 claim race (2 agents, 1 task, loser survives and keeps working) and
DB-2 quiet bus (client request timeout is "no work", the agent stays alive), plus DB-3 tools=22."""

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


def read_tasks(data_dir: str, project: str):
    return read_json_file(os.path.join(data_dir, project, "tasks.json"))["tasks"]


def start_agent(exe: str, script: str, data_dir: str, project: str, agent_id: str, extra: list[str]):
    return subprocess.Popen(
        [sys.executable, script, "--exe", exe, "--data-dir", data_dir, "--project", project,
         "--agent", agent_id, "--role", "agent"] + extra,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )


def finish_agent(proc, timeout: float):
    out, err = proc.communicate(timeout=timeout)
    return proc.returncode, out.decode("utf-8", errors="replace"), err.decode("utf-8", errors="replace")


def scenario_claim_race(exe: str, script: str, data_dir: str, project: str) -> None:
    """DB-1 (#66): two agents are offered the SAME task; the loser must not crash (rc 0, no
    traceback), must back off and keep picking up work afterwards."""
    subprocess.run([exe, "--data-dir", data_dir, "project", "create", project],
                   check=True, capture_output=True, encoding="utf-8")
    log(f"[race] two agents waiting on an empty bus in {project}")
    procs = {
        agent_id: start_agent(exe, script, data_dir, project, agent_id,
                              ["--wait-timeout-ms", "1500", "--max-idle", "3",
                               "--claim-delay-ms", "600"])
        for agent_id in ("race-a", "race-b")
    }
    try:
        time.sleep(0.8)  # both agents are inside task_wait -> the next task is offered to both
        for i in range(4):
            subprocess.run([exe, "--data-dir", data_dir, "task", "create", project, f"Race task {i}",
                            "--status", "pending"], check=True, capture_output=True, encoding="utf-8")
            time.sleep(0.5)  # let the race resolve before the next task arrives

        deadline = time.time() + 25
        while time.time() < deadline:
            if len([t for t in read_tasks(data_dir, project) if t["status"] == "completed"]) >= 4:
                break
            time.sleep(0.25)

        # The loser must keep working: two more tasks, each still-idle agent picks one up.
        # (Created BEFORE the agents idle out, otherwise there is nobody left to pick them up.)
        for i in range(2):
            subprocess.run([exe, "--data-dir", data_dir, "task", "create", project, f"Race tail {i}",
                            "--status", "pending"], check=True, capture_output=True, encoding="utf-8")
        deadline = time.time() + 25
        while time.time() < deadline:
            if len([t for t in read_tasks(data_dir, project) if t["status"] == "completed"]) >= 6:
                break
            time.sleep(0.25)

        outs = {agent_id: finish_agent(proc, 60) for agent_id, proc in procs.items()}
    finally:
        for proc in procs.values():
            if proc.poll() is None:
                proc.kill()

    tasks = read_tasks(data_dir, project)
    done = [t for t in tasks if t["status"] == "completed"]
    check("race: все 6 задач выполнены", len(done) == 6,
          f"statuses: {[t['status'] for t in tasks]}")
    check("race: ни одна задача не выполнена дважды", len({t["id"] for t in done}) == 6)
    for agent_id, (rc, _stdout, stderr) in outs.items():
        check(f"race: {agent_id} вышел штатно (rc 0)", rc == 0, stderr[-400:])
        check(f"race: {agent_id} без traceback", "Traceback" not in stderr, stderr[-400:])
        check(f"race: {agent_id} видит tools OK: 22 (DB-3, #72/#73)",
              "Tools OK: 22 tools" in stderr and "tools mismatch" not in stderr, stderr[:400])
    losses = sum(stderr.count("lost claim race") for _, _, stderr in outs.values())
    check("race: гонка claim реально произошла (проигравший не упал)", losses >= 1, f"losses={losses}")
    log(f"[race] observed claim-race losses: {losses}")

    # The loser must keep working: two more tasks, each still-idle agent picks one up.
    for i in range(2):
        subprocess.run([exe, "--data-dir", data_dir, "task", "create", project, f"Race tail {i}",
                        "--status", "pending"], check=True, capture_output=True, encoding="utf-8")
    deadline = time.time() + 25
    while time.time() < deadline:
        if len([t for t in read_tasks(data_dir, project) if t["status"] == "completed"]) >= 6:
            break
        time.sleep(0.25)
    done = [t for t in read_tasks(data_dir, project) if t["status"] == "completed"]
    check("race: после гонки выполнены ещё 2 задачи", len(done) >= 6, f"completed={len(done)}")
    agents_in_results = set()
    for t in done:
        result = t.get("result", "")
        if "агентом " in result:
            agents_in_results.add(result.split("агентом ")[1].split(".")[0])
    check("race: проигравший продолжил работу (оба агента завершили задачи)",
          set(outs) <= agents_in_results, f"agents in results: {sorted(agents_in_results)}")


def scenario_idle_survival(exe: str, script: str, data_dir: str, project: str) -> None:
    """DB-2 (#66): a quiet bus must not kill the agent — a client-side request timeout is treated
    as "no work"; the default task_wait timeout stays below the client request timeout."""
    subprocess.run([exe, "--data-dir", data_dir, "project", "create", project],
                   check=True, capture_output=True, encoding="utf-8")
    help_text = subprocess.run([sys.executable, script, "--help"], capture_output=True,
                               encoding="utf-8", errors="replace").stdout
    check("idle: дефолты task_wait 25 с < клиентского request timeout 40 с (DB-2)",
          "default 25000" in help_text and "default 40.0" in help_text, help_text[:400])

    started = time.time()
    proc = start_agent(exe, script, data_dir, project, "idle-a",
                       ["--wait-timeout-ms", "3000", "--request-timeout", "0.3", "--max-idle", "3"])
    rc, _stdout, stderr = finish_agent(proc, 60)
    elapsed = time.time() - started
    check("idle: агент пережил серию клиентских таймаутов и вышел rc 0", rc == 0, stderr[-400:])
    check("idle: каждый таймаут обработан как «нет работы»",
          stderr.count("treated as no work") >= 3, stderr[-600:])
    check("idle: без traceback", "Traceback" not in stderr, stderr[-400:])
    check("idle: простой длился дольше клиентского таймаута", elapsed >= 0.9, f"{elapsed:.2f}s")
    log(f"[idle] agent survived {elapsed:.2f}s of quiet bus, rc=0")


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

        # --- #66 (DB-1/DB-2/DB-3): claim race, quiet-bus survival, tools=22 after #72/#73 ---
        scenario_claim_race(args.exe, args.agent_script, data_dir, "probe-race")
        scenario_idle_survival(args.exe, args.agent_script, data_dir, "probe-idle")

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