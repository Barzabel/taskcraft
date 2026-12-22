"""Kill only our own agent run after a synthetic reply, then recover from a separate process."""
import argparse
import json
import os
import subprocess
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
from pathlib import Path
from threading import Barrier

from probe_coordination import DEFAULT_EXE, P, PROJECT, connected, create, register, work
from probe_runner import fake_qwen, offline_config


def watch_windows_child(pid):
    """Keep the original process handle so PID reuse cannot satisfy the assertion."""
    import ctypes
    from ctypes import wintypes

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
    kernel.WaitForSingleObject.restype = wintypes.DWORD
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    handle = kernel.OpenProcess(0x00100000, False, pid)  # SYNCHRONIZE only
    if not handle:
        raise ctypes.WinError(ctypes.get_last_error())
    assert kernel.WaitForSingleObject(handle, 0) == 258, "fixture already exited"

    def assert_stopped():
        try:
            assert kernel.WaitForSingleObject(handle, 5000) == 0, "orphaned client after runner crash"
        finally:
            kernel.CloseHandle(handle)
    return assert_stopped


def client(root):
    launcher = fake_qwen(root)
    (root / "fake.py").write_text("""
import json, os, sys, time
from pathlib import Path

sys.stdin.buffer.read()
with open("calls", "a") as log:
    print(os.getpid(), file=log)
if Path("ready").exists():
    print(json.dumps(dict(type="result", total_cost_usd=0.000011,
                          structured_result=dict(outcome="done", summary="Second call"))))
    sys.exit(0)
text = json.dumps(dict(outcome="done", summary="PRIVATE_FIRST", checks=["offline"], risks=[]))
if Path("stream").exists():
    print(json.dumps(dict(type="system", subtype="init", session_id="offline")))
    message = dict(role="assistant", type="message", content=[dict(type="text", text=text)], stop_reason=None)
    print(json.dumps(dict(type="assistant", session_id="offline", parent_tool_use_id=None, message=message)),
          flush=True)
else:
    with open(os.environ["TASKCRAFT_REPORT_PATH"], "w", encoding="utf8") as report:
        report.write(text)
        report.flush()
        os.fsync(report.fileno())
    if Path("refusal").exists():
        print(json.dumps(dict(type="tool_result", is_error=True)))
        print(json.dumps(dict(type="result", result=json.dumps(dict(outcome="blocked", summary="Stop")))),
              flush=True)
Path("ready").touch()
for _ in range(600):
    if Path("stop").exists(): break
    time.sleep(.05)
Path("stopped").touch()
os._exit(17)
""", encoding="utf8")
    return launcher


def probe(exe, root, *, stream=False, baseline=False, expiry=False, refusal=False, no_storage=False):
    root.mkdir()
    data = root / "data"
    os.environ.update(TASKCRAFT_DATA_DIR=str(data), TASKCRAFT_LOCAL_DIR=str(root / "local"),
                      TEMP=str(root), TMP=str(root), TMPDIR=str(root))
    if stream:
        (root / "stream").touch()
    if refusal:
        (root / "refusal").touch()
    cmd = [exe, "--data-dir", data, "--model-config", offline_config(root, ["primary", "backup"]), "agent"]
    run = ["run", PROJECT, "--role", "developer", "--task", "1", "--once", "--strict-report",
           "--stream-recovery", "--workdir", root, "--qwen-bin", client(root), "--lease-ttl", "60",
           "--registration-ttl", "180", "--reserve-microusd", "100", "--agent-id"]
    recover = ["recover-runs", PROJECT, "--id", "1"]
    card = dict(P, id=1)

    def cli(*args, check=True):
        return subprocess.run([*cmd, *args], cwd=root, capture_output=True, check=check, timeout=20)

    def calls():
        return len((root / "calls").read_text().splitlines())

    with connected(exe, data) as observer:
        tool = observer.call_tool
        tool("project_create", {"name": PROJECT})
        create(observer, "Survive a runner crash")
        cli("budget", PROJECT, "--limit-microusd", "300")
        cli("register", PROJECT, "--agent-id", "lead", "--role", "manager")
        if no_storage:
            local, = (root / "local").iterdir()
            (local / "inflight").write_text("unavailable")
            failed = cli(*run, "runner", check=False)
            assert failed.returncode != 0 and b"cannot prepare local stream recovery" in failed.stderr
            assert not (root / "calls").exists() and json.loads(cli(*recover).stdout) == []
            budget = tool("team_status", dict(P, budget=True))
            assert budget["reserved_microusd"] == budget["pending_calls"] == 0
            assert tool("task_get", card)["status"] == "pending"
            assert json.dumps(str(root))[1:-1] not in json.dumps(tool("task_comments_read", card))
            print("OK unavailable storage: refused before reservation or client launch")
            return
        with subprocess.Popen([*cmd, *run, "runner"], cwd=root, stdout=subprocess.DEVNULL,
                              stderr=subprocess.DEVNULL) as parent:
            stopped = None
            try:
                deadline = time.monotonic() + 12
                while not (root / "ready").exists():
                    assert parent.poll() is None and time.monotonic() < deadline, "no reply from fixture"
                    time.sleep(.05)
                if stream or refusal:
                    time.sleep(.5)  # Let the reader persist the flushed line.
                if not baseline:
                    live, = json.loads(cli(*recover).stdout)
                    assert live["state"] == "live" and live["attempt"] == 1
                    row, = tool("team_status", P)["queue"]
                    assert row["runner_call"]["event_id"] == "runner-1" and row["runner_call"]["model"]
                    preview = cli("resume", PROJECT, "--agent", "runner", "--id", "1")
                    assert not json.loads(preview.stdout)["work"][0]["can_resume"]
                active = tool("task_get", card)
                assert active["status"] == "in_progress" and calls() == 1 and parent.poll() is None
                if os.name == "nt" and not baseline:
                    stopped = watch_windows_child(int((root / "calls").read_text().strip()))
            finally:
                if parent.poll() is None:
                    parent.kill()
                    parent.wait(timeout=5)
                # The Windows job closes with the parent, including all its
                # descendants. Require actual exit before signalling a fallback.
                if stopped:
                    try:
                        stopped()
                    finally:
                        (root / "stop").touch()
                else:
                    (root / "stop").touch()
                if not stopped and (root / "ready").exists():
                    for _ in range(100):
                        if (root / "stopped").exists():
                            break
                        time.sleep(.05)
                    assert (root / "stopped").exists()

        if not baseline:
            before = (data / PROJECT / "tasks.json").read_bytes()
            cli(*run, "runner", "--dry-run")
            assert (data / PROJECT / "tasks.json").read_bytes() == before and calls() == 1
        if refusal:
            row, = json.loads(cli(*recover).stdout)
            assert row["state"] == "incomplete"
            assert cli(*run, "runner", "--resume-attempt", "1", check=False).returncode != 0
            attempt, = tool("team_status", card)["attempts"]
            assert "report_recovery" not in attempt and calls() == 1
            print("OK refusal: the earlier tool error cannot hide a negative verdict")
            return
        if expiry:
            until = datetime.fromisoformat(active["lease_until"].replace("Z", "+00:00")).timestamp()
            time.sleep(max(0, until - time.time() + 1))
            register(observer, "rival", ["developer"])
            assert tool("agent_work", work("rival", "take")) is None
            assert observer.call_tool_raw("agent_work", work("rival", "take", id=1)).get("isError")
            # A new worker may have different flags. The original call is still guarded.
            run.remove("--stream-recovery")
            assert cli(*run, "other", check=False).returncode != 0
        elif stream:
            gate = Barrier(2)

            def race(args):
                gate.wait(timeout=5)
                return json.loads(cli(*args).stdout)

            with ThreadPoolExecutor(2) as pool:
                scans = list(pool.map(race, (recover, recover[:2])))
            assert [row["state"] for rows in scans for row in rows] == ["pending"], scans
        else:
            restart = cli(*run, "runner", "--resume-attempt", "1", check=False)
            if baseline:
                assert restart.returncode == 0 and calls() == 2, restart.stderr
                assert tool("task_get", card)["status"] == "completed"
                budget = tool("team_status", dict(P, budget=True))
                assert budget["pending_calls"] == 1 and budget["known_microusd"] == 11
                print("BASELINE: 2 launches, second reply completed the task, first reservation still pending")
                return
            assert restart.returncode != 0

        assert calls() == 1 and tool("task_get", card)["status"] == "blocked"
        history = tool("team_status", card)
        attempt, = history["attempts"]
        assert attempt["state"] == "released" and attempt["calls"] == 1
        assert attempt["report_recovery"]["state"] == "pending"
        assert not tool("team_status", P)["queue"][0].get("runner_call")
        assert json.loads(cli(*recover).stdout) == []
        assert tool("team_status", card) == history
        public = [history, tool("task_context", card), tool("task_comments_read", card), tool("task_get", card)]
        assert "PRIVATE_FIRST" not in json.dumps(public)
        assert all(b"PRIVATE_FIRST" not in p.read_bytes() for p in (data / PROJECT / "runs").glob("*.jsonl"))
        budget = tool("team_status", dict(P, budget=True))
        assert budget["blocked"] and budget["unknown_calls"] == 1 and budget["reserved_microusd"] == 100
        totals = tool("team_status", dict(P, stats=True))["totals"]
        assert totals["calls"] == totals["failed_calls"] == 1
        key = ["--id", "1", "--attempt", "1", "--event-id", "runner-1"]
        denied = cli("recover-report", PROJECT, "--manager", "runner", *key, check=False)
        assert denied.returncode != 0 and b"PRIVATE_FIRST" not in denied.stdout + denied.stderr
        review = ["recover-report", PROJECT, "--manager", "lead", *key]
        draft = json.loads(cli(*review).stdout)
        assert draft["report"]["summary"] == "PRIVATE_FIRST"
        for _ in range(2):
            cli(*review, "--confirm", draft["sha256"])
        assert tool("team_status", dict(P, budget=True)) == budget
        assert "PRIVATE_FIRST" in tool("task_context", card)["text"]
        for _ in range(2):
            cli("budget", PROJECT, "reconcile", *key, "--cost-microusd", "7")
        budget = tool("team_status", dict(P, budget=True))
        assert budget["known_microusd"] == 7 and budget["remaining_microusd"] == 293
        final = tool("task_get", card)
        assert final["status"] == "blocked" and not final.get("result") and not final.get("claimed_by")
        assert calls() == 1
        print(f"OK {root.name}: 1 launch, 1 reviewed draft, 7 micro-USD after reconciliation")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, default=Path(os.getenv("TASKCRAFT_TEST_EXE", DEFAULT_EXE)))
    parser.add_argument("--baseline", type=Path, help="Older binary that repeated the call on resume")
    parser.add_argument("--real-expiry", action="store_true", help="Also cross a real 60-second task lease")
    args = parser.parse_args()
    exe = args.exe.resolve()
    with tempfile.TemporaryDirectory(prefix="taskcraft-crash-") as directory:
        base = Path(directory)
        if args.baseline:
            probe(args.baseline.resolve(), base / "baseline", baseline=True)
        probe(exe, base / "adapter")
        probe(exe, base / "assistant", stream=True)
        probe(exe, base / "refusal", refusal=True)
        probe(exe, base / "storage", no_storage=True)
        if args.real_expiry:
            probe(exe, base / "expiry", expiry=True)
