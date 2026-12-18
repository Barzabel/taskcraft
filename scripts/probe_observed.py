"""Offline CLI and MCP checks for observed attempt facts on disposable data."""
import argparse
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path
from unittest.mock import patch

from probe_coordination import DEFAULT_EXE, PROJECT, P, connected, create, register, work


def probe(exe, root):
    command = [str(exe), "--data-dir", str(root)]

    def cli(*args, fail=False):
        run = subprocess.run([*command, *args], capture_output=True, timeout=20, encoding="utf-8")
        assert bool(run.returncode) == fail, (args, run.stdout, run.stderr)
        return run.stdout

    with connected(exe, root) as client:
        client.call_tool("project_create", {"name": PROJECT})
        register(client, "dev", ["developer"])
        register(client, "qa", ["tester"])
        create(client, "Наблюдение")
        create(client, "Проверка")

        def action(op, **fields):
            if op != "take":
                fields["attempt"] = 1
            client.call_tool("agent_work", work("dev", op, id=1, **fields))

        def timeline(task):
            return client.call_tool("team_status", dict(P, id=task, timeline=True))["entries"]

        action("take")
        action("checkpoint", note="private note")
        action("usage", event_id="private-call", duration_ms=1200)
        action("usage", event_id="private-call", duration_ms=1200)
        action("usage", event_id="missing", failed=True)
        action("wait", reason="answer")
        active = timeline(1)[0]["observed"]
        assert active["clock"]["current_wait"] == "wait_answer", active
        assert active["last_checkpoint"]["note_number"] == 1
        assert active["calls"]["last_recorded_at"]
        assert active["calls"]["count"] == 2 and active["calls"]["timed"] == 1
        assert active["calls"]["known_duration_ms"] == 1200
        action("wait", reason="resume")
        action("checkpoint", note="private note")
        action("finish", result="ok")
        entries = timeline(1)
        assert entries == json.loads(cli("agent", "team", PROJECT, "--timeline", "--id", "1"))["entries"]
        done = entries[0]["observed"]
        assert done["last_checkpoint"] == active["last_checkpoint"]
        assert done["clock"]["current_wait"] is None
        assert "private" not in json.dumps(entries)

        flow = ["task", "workflow", "--project", PROJECT, "2"]
        cli(*flow, "start", "--expected", "ok")
        cli("task", "claim", PROJECT, "2", "--agent", "dev", "--session-id", "s-dev")
        dev = ["--agent", "dev", "--session", "s-dev", "--attempt", "1"]
        cli(*flow, "checkpoint", *dev, "--note", "private")
        cli(*flow, "submit", *dev, "--revision", "rev", "--summary", "done")
        qa = ["--agent", "qa", "--session", "s-qa", "--attempt", "2"]
        claim = ["task", "claim", PROJECT, "2", "--agent", "qa", "--session-id", "s-qa"]
        cli(*claim)
        check = ["task", "run-check", "--project", PROJECT, "2"]
        cli(*check, *qa, "--revision", "wrong", "--", sys.executable, "-c", "print('ok')", fail=True)
        assert timeline(2)[-1]["observed"]["check"] is None

        # A command may complete after the tester has released the attempt.
        release = [*command, *flow, "release", *qa]
        code = "import subprocess,sys; subprocess.run(sys.argv[1:], check=True); print('ok')"
        cli(*check, *qa, "--revision", "rev", "--", sys.executable, "-c", code, *release, fail=True)
        stale = timeline(2)[-1]
        assert stale["state"] == "released" and stale["observed"]["check"] is None, stale
        cli(*claim)
        qa[-1] = "3"
        cli(*check, *qa, "--revision", "rev", "--", sys.executable, "-c",
            "import time; time.sleep(.05); print('ok')")
        verified = timeline(2)
        assert verified == json.loads(cli("agent", "team", PROJECT, "--timeline", "--id", "2"))["entries"]
        assert verified[0]["observed"]["last_checkpoint"]["note_number"] == 1
        result = verified[-1]["observed"]["check"]
        assert result["source"] == "run_check" and result["exit_code"] == 0
        assert result["duration_ms"] >= 40 and result["recorded_at"] == verified[-1]["until"]
        assert "private" not in json.dumps(verified)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=DEFAULT_EXE)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        with patch.dict(os.environ, TASKCRAFT_LOCAL_DIR=str(root / "local"),
                        TASKCRAFT_DATA_DIR=str(root / "data")):
            probe(args.exe.resolve(), root / "data")
    print("Observed progress OK")
