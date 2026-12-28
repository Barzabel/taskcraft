"""Two data roots, same host. Local fake clients, no external traffic."""
import argparse
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import time

from probe_mcp import DEFAULT_EXE


def until(get, name):
    stop = time.monotonic() + 14
    while time.monotonic() < stop:
        if result := get():
            return result
        time.sleep(0.08)
    raise AssertionError(f"timeout waiting for {name}")


def probe(exe, root):
    local = root / "local"
    local.mkdir()
    # The crash test kills the runner before it can drop its temporary MCP
    # directory. Keep that directory inside the fixture owned by this process.
    scratch = root / "worker-temp"
    scratch.mkdir()
    env = dict(os.environ, TASKCRAFT_LOCAL_DIR=str(local),
               TEMP=str(scratch), TMP=str(scratch), TMPDIR=str(scratch))
    settings = local / "station.json"
    cfg = root / "models.json"
    cfg.write_text(json.dumps(dict(version=1, providers={"local": {
        "kind": "openai", "base_url": "http://127.0.0.1:1/v1"}},
        models={"fixture": {"provider": "local", "model": "not-a-model", "tier": "local"}},
        roles={}, defaults=dict(chain=["fixture"], max_attempts=1))), encoding="utf-8")
    a, b = root / "db1", root / "db2"
    procs = []

    def args(db, *rest):
        return [exe, "--data-dir", db, "--model-config", cfg, *rest]

    def cli(*rest, db=a, fail=False):
        result = subprocess.run(args(db, *rest), cwd=root, env=env, capture_output=True,
                                encoding="utf-8", timeout=12)
        assert bool(result.returncode) == fail, (rest, result.stderr[:500])
        return result.stderr if fail else result.stdout

    def snapshot(db=a):
        return json.loads(cli("agent", "station", db=db))

    def start(db, project):
        workdir = root / project
        workdir.mkdir()
        (workdir / "hold.py").write_text("""
import json, sys, time
from pathlib import Path
sys.stdin.read()
Path("started").touch()
for _ in range(600):
    if Path("continue").exists(): break
    time.sleep(.05)
else: sys.exit(3)
print(json.dumps(dict(type="result", structured_result=dict(
    outcome="done", summary="Synthetic result", checks=[], risks=[]))))
""", encoding="utf-8")
        if os.name == "nt":
            binary = workdir / "client.cmd"
            binary.write_text('@echo off\n"' + sys.executable + '" -B hold.py\n', encoding="utf-8")
        else:
            binary = workdir / "client.sh"
            binary.write_text("#!/bin/sh\nexec " + shlex.quote(sys.executable) + " -B hold.py\n")
            binary.chmod(0o700)
        proc = subprocess.Popen(args(db, "agent", "run", project, "--task", "1",
            "--agent-id", "tester", "--role", "developer", "--strict-report", "--once",
            "--workdir", workdir, "--qwen-bin", binary), cwd=root, env=env,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, encoding="utf-8")
        procs.append((workdir, proc))
        return workdir, proc

    def settle(workdir, proc):
        (workdir / "continue").touch()
        out, err = proc.communicate(timeout=10)
        assert not proc.returncode, (out[:300], err[:300])

    for db, project in [(a, "alpha"), (b, "beta"), (a, "gamma"), (a, "delta"), (a, "paused")]:
        cli("project", "create", project, db=db)
        cli("task", "create", project, "Check", "--status", "pending", "--work-type", "development", db=db)
    try:
        first, one = start(a, "alpha")
        until(lambda: (first / "started").exists(), "first worker")
        second, two = start(b, "beta")
        time.sleep(0.8)
        assert not (second / "started").exists(), "second client ran while another project held the host"
        state = until(lambda: (s if len((s := snapshot())["jobs"]) == 2 else None), "queued worker")
        assert [j["state"] for j in state["jobs"]] == ["running", "waiting"], state
        assert state["jobs"][0]["project"] == "alpha"
        assert state["jobs"][1]["project"] is None and "beta" not in json.dumps(state)
        assert snapshot(b)["jobs"][1]["project"] == "beta"
        assert "pending" in cli("task", "get", "beta", "1", db=b)
        settle(first, one)
        until(lambda: (second / "started").exists(), "promoted worker")
        settle(second, two)
        assert snapshot()["jobs"] == []
        print("OK serialized across data roots, no early claim, scoped visibility")

        assert json.loads(cli("agent", "station", "--pause", db=b))["paused"]
        held, pending = start(a, "paused")
        until(lambda: snapshot()["jobs"], "paused request")
        assert snapshot()["jobs"][0]["reason"] == "paused"
        assert not (held / "started").exists() and "pending" in cli("task", "get", "paused", "1")
        assert not json.loads(cli("agent", "station", "--resume", db=b))["paused"]
        until(lambda: (held / "started").exists(), "resume")
        settle(held, pending)
        print("OK pause applies across roots and resume releases a queued request")

        settings.write_text(json.dumps({"min_ram_mib": 999999999, "wait_secs": 1}), encoding="utf-8")
        third, three = start(a, "gamma")
        _, err = three.communicate(timeout=9)
        assert three.returncode and "memory" in err.lower() and not (third / "started").exists(), err
        assert "pending" in cli("task", "get", "gamma", "1") and not snapshot()["jobs"]
        settings.write_text('{"wait_secs":0}', encoding="utf-8")
        assert "wait_secs" in cli("agent", "station", fail=True)
        settings.unlink()
        print("OK low-memory block and invalid policy never launch a client")

        fourth, four = start(a, "delta")
        until(lambda: (fourth / "started").exists(), "worker before crash")
        four.kill()
        four.communicate(timeout=5)
        (fourth / "continue").touch()
        assert not snapshot()["jobs"], "stale OS lock was retained"
        assert "in_progress" in cli("task", "get", "delta", "1")
        print("OK process death frees capacity without reassigning the task")
    finally:
        for directory, process in procs:
            (directory / "continue").touch(exist_ok=True)
            if process.poll() is None:
                process.communicate(timeout=10)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=DEFAULT_EXE)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="taskcraft-station-") as directory:
        probe(args.exe.resolve(strict=True), Path(directory))
