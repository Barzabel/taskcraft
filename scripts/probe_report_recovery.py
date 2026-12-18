"""Offline recovery across an interrupted Qwen process, CLI manager and MCP reader."""
import argparse
import json
import os
import re
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Barrier

from probe_runner import DEFAULT_EXE, P, PROJECT, connected, create, fake_qwen, offline_config


def interrupted_client(root):
    launcher = fake_qwen(root)
    (root / "fake.py").write_text("""
import json, os, sys
from pathlib import Path

sys.stdin.buffer.read()
fmt = sys.argv[sys.argv.index('--output-format') + 1]
with open('calls', 'a') as log:
    print(os.environ['TASKCRAFT_ATTEMPT'], fmt, file=log)
report = Path('report').read_text(encoding='utf8')
if os.environ['TASKCRAFT_ATTEMPT'] == '2':
    print(json.dumps(dict(type='result', result=json.dumps(dict(outcome='done', summary='Backup')),
                          total_cost_usd=0.000011)), flush=True)
    os._exit(0)
init = dict(type='system', subtype='init', tools=[], session_id='offline')
usage = dict(input_tokens=13, output_tokens=5, total_tokens=18)
if Path('adapter').is_file():
    mode = Path('adapter').read_text()
    path = Path(os.environ['TASKCRAFT_REPORT_PATH'])
    assert path.exists() and path.stat().st_size == 0
    Path('cleanup').write_text(str(path), encoding='utf8')
    path.write_text(report[:-1] if mode == 'partial' else report, encoding='utf8')
    if mode == 'error':
        print(json.dumps(dict(type='result', is_error=True, result='HTTP 429 PRIVATE_ERROR',
                              usage=usage, total_cost_usd=0.000007)), flush=True)
    elif mode in ('blank', 'truncated'):
        print(json.dumps(dict(type='result', result='' if mode == 'blank' else report[:-1],
                              usage=usage, total_cost_usd=0.000007)), flush=True)
    elif mode == 'conflict':
        print(json.dumps(dict(type='result', structured_result=json.loads(report),
                              result=json.dumps(dict(outcome='blocked', summary='pause')),
                              usage=usage, total_cost_usd=0.000007)), flush=True)
    elif mode in ('noisy', 'extra-line', 'previous-error'):
        if mode == 'noisy':
            print('bad JSON')
        if mode == 'previous-error':
            print(json.dumps(dict(type='tool_result', is_error=True)))
        print(json.dumps(dict(type='result', result=json.dumps(dict(outcome='blocked', summary='pause')))))
        if mode == 'extra-line':
            print()
        sys.stdout.flush()
    elif mode in ('done', 'blocked', 'failed'):
        result = json.dumps(dict(outcome=mode, summary='actual verdict'))
        print(json.dumps(dict(type='result', result=result, usage=usage)), flush=True)
    print('HTTP 429 PRIVATE_STDERR', file=sys.stderr, flush=True)
    os._exit(17)
if fmt == 'stream-json':
    print(json.dumps(init))
    print(json.dumps(dict(type='stream_event', event=dict(type='goal_state'))))
    for block in [dict(type='thinking', thinking='PRIVATE_THINKING'), dict(type='text', text=report)]:
        message = dict(type='message', role='assistant', content=[block], usage=usage, stop_reason=None)
        print(json.dumps(dict(type='assistant', session_id='offline', parent_tool_use_id=None, message=message)))
else:
    result = dict(type='result', subtype='success', session_id='offline', is_error=False,
                  result=report, usage=usage, total_cost_usd=0.000007)
    print(json.dumps([init, result])[:-1])  # Only the closing array bracket was lost.
sys.stdout.flush()
print('HTTP 429 rate limit', file=sys.stderr, flush=True)
os._exit(17)
""", encoding="utf8")
    return launcher


def probe_unlimited(exe, root, baseline=False):
    """A budget cannot mask an accidental retry here. Use the very same interrupted client."""
    root.mkdir()
    data = root / "data"
    os.environ.update(TASKCRAFT_DATA_DIR=str(data), TASKCRAFT_LOCAL_DIR=str(root / "local"))
    launcher = interrupted_client(root)
    cfg = offline_config(root, ["primary", "backup"])
    (root / "report").write_text(json.dumps(dict(outcome="done", summary="Primary")))
    with connected(exe, data) as reader:
        tool = reader.call_tool
        tool("project_create", {"name": PROJECT})
        create(reader, "No budget")
        run = subprocess.run([exe, "--data-dir", data, "--model-config", cfg, "agent", "run", PROJECT,
                              "--role", "developer", "--agent-id", "runner", "--approval-mode", "auto",
                              "--task", "1", "--workdir", root, "--qwen-bin", launcher],
                             cwd=root, capture_output=True, timeout=30)
        row = tool("task_get", dict(P, id=1))
        budget = tool("team_status", dict(P, budget=True))
        calls = (root / "calls").read_text().splitlines()
        print("BASELINE" if baseline else "UNLIMITED", {"launches": len(calls), "status": row["status"],
              "known_microusd": budget["known_microusd"], "unknown_calls": budget["unknown_calls"]})
        if not baseline:
            assert run.returncode and row["status"] == "blocked" and calls == ["1 json"]
            assert budget["known_microusd"] == 7 and budget["unknown_calls"] == 0


def probe(exe, root):
    data = root / "data"
    local = root / "local"
    os.environ.update(TASKCRAFT_DATA_DIR=str(data), TASKCRAFT_LOCAL_DIR=str(local))
    launcher = interrupted_client(root)
    cfg = offline_config(root, ["primary", "backup"])

    def cli(*args):
        return subprocess.run([exe, "--data-dir", data, "--model-config", cfg, "agent", *args],
                              cwd=root, capture_output=True, timeout=30)

    def launches():
        return (root / "calls").read_text().splitlines()

    with connected(exe, data) as reader:
        tool = reader.call_tool
        tool("project_create", {"name": PROJECT})
        cli("budget", PROJECT, "--limit-microusd", "300").check_returncode()
        cli("register", PROJECT, "--agent-id", "lead", "--role", "manager",
            "--lease-ttl", "600").check_returncode()
        expected = []
        for decision, stream in (("confirm", False), ("discard", False), ("race", False), ("confirm", True)):
            task = create(reader, "Interrupted report")["id"]
            card = dict(P, id=task)
            marker = f"PRIVATE_{task}_"
            report = dict(outcome="done", summary=marker + "итог", checks=[marker + "check"], risks=[marker + "risk"])
            (root / "report").write_text(json.dumps(report, ensure_ascii=False), encoding="utf8")
            run = cli("run", PROJECT, "--role", "developer", "--agent-id", "runner", "--once",
                      "--task", str(task), "--workdir", root, "--qwen-bin", launcher,
                      "--approval-mode", "auto", "--strict-report", "--reserve-microusd", "100",
                      *(["--stream-recovery"] if stream else []))
            assert run.returncode != 0
            expected.append("1 stream-json" if stream else "1 json")
            assert launches() == expected, launches()

            def inspect(state):
                row = tool("task_get", card)
                assert row["status"] == "blocked" and not row.get("claimed_by"), (task, row["status"])
                assert not row.get("result") and not row.get("human_accepted")
                history = tool("team_status", card)
                attempt, = history["attempts"]
                assert attempt["calls"] == 1 and attempt["attempt"] == 1
                recovery = attempt["report_recovery"]
                assert recovery["state"] == state and recovery["event_id"] == "runner-1"
                context = tool("task_context", card)["text"]
                team = tool("team_status", P)
                held = next(row for row in team["queue"] if row["id"] == task)
                assert held["reason"] == "blocked" and held["report_recovery"]["state"] == state
                assert not held.get("suggested_agent") and "report" not in held["report_recovery"]
                risks = tool("team_status", dict(P, risk_chars=6000))
                pending = [i for i in risks["items"] if i["id"] == task and i["kind"] == "recovery"]
                assert len(pending) == int(state == "pending")
                assert marker not in json.dumps(risks) and report["summary"] not in risks["text"]
                public = [row, attempt["notes"], tool("task_comments_read", card), team]
                if state == "confirmed":
                    assert recovery["report"]["summary"] == report["summary"] and report["summary"] in context
                else:
                    assert not recovery.get("report")
                    public.extend([history, context])
                trace = b"".join(p.read_bytes() for p in (data / PROJECT / "runs").glob("*.jsonl"))
                visible = json.dumps(public).encode() + trace
                assert marker.encode() not in visible and b"PRIVATE_THINKING" not in visible

            inspect("pending")
            budget = tool("team_status", dict(P, budget=True))
            totals = tool("team_status", dict(P, stats=True))["totals"]
            assert totals["calls"] == totals["failed_calls"] == task
            assert budget["known_microusd"] == 7 * (task - int(stream))
            assert budget["unknown_calls"] == int(stream) and budget["pending_calls"] == 0
            assert budget["reserved_microusd"] == (100 if stream else 0)
            assert budget["blocked"] == stream
            assert tool("team_status", dict(P, risk_chars=6000))["counts"]["budget_blocked"] == stream
            identify = ["recover-report", PROJECT, "--manager", "lead", "--id", str(task),
                        "--attempt", "1", "--event-id", "runner-1"]
            preview = cli(*identify)
            preview.check_returncode()
            value = json.loads(preview.stdout)
            digest = value["sha256"]
            assert re.fullmatch("[0-9a-f]{64}", digest)
            assert value["report"]["summary"] == report["summary"] and b"PRIVATE_THINKING" not in preview.stdout
            assert cli(*identify, "--confirm", "0" * 64).returncode != 0
            if task == 1:
                # No new paid attempt while a draft awaits a decision.
                retry = cli("run", PROJECT, "--role", "developer", "--agent-id", "other", "--once",
                            "--task", str(task), "--workdir", root, "--qwen-bin", launcher,
                            "--approval-mode", "auto", "--reserve-microusd", "100")
                assert retry.returncode and launches() == expected
                for flag, target in [("--status", "pending"), ("--work-type", "analysis")]:
                    edit = subprocess.run([exe, "--data-dir", data, "task", "update", PROJECT, str(task),
                                           flag, target], cwd=root, capture_output=True, timeout=15)
                    assert edit.returncode and b"recover-report" in edit.stderr
                # An actual card edit also invalidates a previously correct digest.
                subprocess.run([exe, "--data-dir", data, "task", "update", PROJECT, str(task),
                                "--subject", "Updated scope"], cwd=root, capture_output=True, timeout=15, check=True)
                assert cli(*identify, "--confirm", digest).returncode != 0
                fresh = json.loads(cli(*identify).stdout)["sha256"]
                assert fresh != digest
                digest = fresh
            inspect("pending")

            # Independent processes retry a decision or race with opposite choices.
            barrier = Barrier(2)

            def decide(choice):
                barrier.wait(timeout=5)
                return cli(*identify, "--" + choice, digest).returncode

            choices = ("confirm", "discard") if decision == "race" else (decision, decision)
            with ThreadPoolExecutor(2) as pool:
                codes = list(pool.map(decide, choices))
            assert 0 in codes, (task, codes)
            if decision == "race":
                assert codes.count(0) == 1, codes
                decision = choices[codes.index(0)]
            else:
                assert codes == [0, 0], codes
            opposite = "--discard" if decision == "confirm" else "--confirm"
            assert cli(*identify, opposite, digest).returncode != 0
            inspect(decision + "ed")
            if decision == "discard":
                assert marker.encode() not in (data / PROJECT / "tasks.json").read_bytes()
            assert tool("team_status", dict(P, budget=True)) == budget
            assert launches() == expected
            print(f"OK task {task}: {decision}, one failed call, known={budget['known_microusd']}, "
                  f"unknown={budget['unknown_calls']}")


def probe_adapter(exe, root, board=None):
    """The adapter can retain the answer even if Qwen never delivers stdout."""
    root.mkdir()
    data = root / "data"
    os.environ.update(TASKCRAFT_DATA_DIR=str(data), TASKCRAFT_LOCAL_DIR=str(root / "local"))
    launcher = interrupted_client(root)
    cfg = offline_config(root, ["primary", "backup"])
    cmd = [exe, "--data-dir", data, "--model-config", cfg, "agent"]
    marker = 'PRIVATE_RELAY_ANSWER <img src=x onerror="alert(1)">'
    (root / "report").write_text(json.dumps(dict(outcome="done", summary=marker, checks=["check"],
                                                risks=["risk"], cost_usd=3, input_tokens=999)))

    with connected(exe, data) as reader:
        tool = reader.call_tool
        tool("project_create", {"name": PROJECT})
        subprocess.run([*cmd, "register", PROJECT, "--agent-id", "lead", "--role", "manager"],
                       cwd=root, timeout=15, capture_output=True, check=True)
        priced = 0
        for mode in ("empty", "error", "done", "blocked", "failed", "partial", "blank", "truncated",
                     "conflict", "noisy", "extra-line", "previous-error"):
            title = {"empty": "Проверить отчёт по расходам", "error": "Сверить результаты по журналу вызовов"}
            task = create(reader, title.get(mode, "Saved at the adapter · " + mode))["id"]
            card = dict(P, id=task)
            (root / "adapter").write_text(mode)
            run = subprocess.run([*cmd, "run", PROJECT, "--role", "developer", "--agent-id", "runner",
                                  "--approval-mode", "auto", "--once", "--task", str(task),
                                  "--workdir", root, "--qwen-bin", launcher, "--stream-recovery"],
                                 cwd=root, capture_output=True, timeout=30)
            assert (root / "calls").read_text().splitlines() == ["1 stream-json"] * task
            path = Path((root / "cleanup").read_text(encoding="utf8"))
            assert not path.exists() and not path.parent.exists()
            row = tool("task_get", card)
            history = tool("team_status", card)
            attempt, = history["attempts"]
            budget = tool("team_status", dict(P, budget=True))
            priced += int(mode in ("error", "blank", "truncated", "conflict"))
            assert budget["known_microusd"] == 7 * priced
            assert budget["unknown_calls"] == task - priced
            assert "PRIVATE_" not in json.dumps([row, history, tool("task_comments_read", card)])
            if mode in ("empty", "error", "blank", "truncated"):
                assert run.returncode != 0 and row["status"] == "blocked"
                assert attempt["report_recovery"]["source"] == "adapter"
                check = subprocess.run([*cmd, "recover-report", PROJECT, "--manager", "lead", "--id",
                                        str(task), "--attempt", "1", "--event-id", "runner-1"],
                                       cwd=root, capture_output=True, timeout=15, check=True)
                preview = json.loads(check.stdout)
                assert preview["report"]["summary"] == marker and not preview["trusted"]
                assert "cost_usd" not in preview["report"]
                assert preview["cost_microusd"] == (None if mode == "empty" else 7)
            else:
                assert "report_recovery" not in attempt
                assert row["status"] == ("completed" if mode == "done" else "pending")
                if mode == "done":
                    assert "actual verdict" in row["result"] and run.returncode == 0
                elif mode in ("partial", "conflict", "noisy", "extra-line"):
                    assert b"protocol_error" in run.stderr
            print(f"ADAPTER OK {mode}: one call, status={row['status']}, no leaked text")

    if board is not None:
        prepare_board(exe, root)
        print(f"Open the disposable server on port {board} with ?project={PROJECT}", flush=True)
        subprocess.run([exe, "--data-dir", data, "ui", "--port", str(board)], cwd=root, check=True)


def prepare_board(exe, root):
    for number, decision in [(2, "confirm"), (7, "discard"), (8, "discard")]:
        cli = [exe, "--data-dir", root / "data", "agent", "recover-report", PROJECT,
               "--manager", "lead", "--id", str(number), "--attempt", "1", "--event-id", "runner-1"]
        preview = json.loads(subprocess.check_output(cli, cwd=root, timeout=15))
        subprocess.run([*cli, "--" + decision, preview["sha256"]], cwd=root, check=True,
                       capture_output=True, timeout=15)
    # Render an expired claim without waiting a minute on every browser check.
    # This is a static fixture in the disposable project, before starting HTTP.
    data = root / "data"
    with connected(exe, data) as reader:
        task = create(reader, "Проверить расходы после остановки исполнителя")["id"]
        reader.call_tool("agent_register", dict(P, agent_id="dev", session_id="fixture",
                                               roles=["developer"]))
        reader.call_tool("agent_work", dict(P, agent="dev", session="fixture",
                                           action=dict(operation="take", id=task)))
    file = data / PROJECT / "tasks.json"
    saved = json.loads(file.read_bytes())
    card = next(t for t in saved["tasks"] if t["id"] == task)
    card["lease_until"] = "2001-01-01T00:00:00Z"
    saved["work"]["assignments"][str(task)][-1]["runner_call"] = dict(
        event_id="runner-1", model="primary", nonce="a33b60b6-e807-44f1-9118-5d364fe1a099")
    file.write_text(json.dumps(saved, ensure_ascii=False), encoding="utf8")
    # Verify that CLI hints do not interpolate a project name containing shell metacharacters.
    special = "Test R&D"
    with connected(exe, data) as reader:
        reader.call_tool("project_create", {"name": special})
    saved["project"] = special
    (data / special / "tasks.json").write_text(json.dumps(saved, ensure_ascii=False), encoding="utf8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, default=Path(DEFAULT_EXE))
    parser.add_argument("--baseline", type=Path, help="Also measure the unlimited case on an older binary")
    parser.add_argument("--board", type=int, help="Serve the test board until stopped")
    args = parser.parse_args()
    if args.board is not None and (args.board == 7878 or not 1024 <= args.board <= 65535):
        parser.error("choose a free test port other than 7878")
    with tempfile.TemporaryDirectory(prefix="taskcraft-recovery-") as directory:
        exe = args.exe.resolve()
        if args.baseline:
            probe_unlimited(args.baseline.resolve(), Path(directory) / "before", baseline=True)
        probe_unlimited(exe, Path(directory) / "after")
        probe(exe, Path(directory))
        probe_adapter(exe, Path(directory) / "adapter-test", args.board)
