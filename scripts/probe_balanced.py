"""Offline comparison of ordinary and balanced take across real CLI and MCP processes."""
import argparse
import json
import os
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Barrier

from probe_coordination import DEFAULT_EXE, P, PROJECT, connected, register, work


def probe(exe, data, mode):
    os.environ.update(TASKCRAFT_DATA_DIR=str(data), TASKCRAFT_LOCAL_DIR=str(data.parent / "local"))

    def cli(*options):
        return subprocess.run([exe, "--data-dir", data, "agent", "work", PROJECT, "--agent", "dev",
                               "--session", "s-dev", "take", "--balanced", *options],
                              cwd=data.parent, capture_output=True, timeout=15)

    with connected(exe, data) as dev, connected(exe, data) as analyst:
        dev.call_tool("project_create", {"name": PROJECT})
        register(dev, "dev", ["developer", "tester"])
        register(analyst, "ana", ["analyst"])

        def create(kind, priority="medium"):
            return dev.call_tool("task_create", dict(P, subject=kind, work_type=kind,
                                                     status="pending", priority=priority))["id"]

        general = create("general", "high" if mode == "priority" else "medium")
        specialized = create("development")
        balanced = {} if mode == "ordinary" else {"balanced": True}
        if mode == "developer-first":
            files = [data / PROJECT / name for name in ("tasks.json", "agents.json")]
            before = [f.read_bytes() for f in files]
            assert cli("--id", str(general)).returncode != 0
            assert cli("--any-owner").returncode != 0
            for invalid in (work("dev", "take", balanced=True, id=general),
                            work("dev", "take", balanced=True, any_owner=True),
                            dict(work("dev", "take", balanced=True), session="invalid")):
                assert dev.call_tool_raw("agent_work", invalid).get("isError")
            assert [f.read_bytes() for f in files] == before

        def take(name):
            client = dev if name == "dev" else analyst
            return client.call_tool("agent_work", work(name, "take", **balanced))

        if mode in ("race", "mixed"):
            barrier = Barrier(2)

            def concurrent(name):
                barrier.wait(timeout=5)
                if name == "dev" and mode == "mixed":
                    result = cli()
                    result.check_returncode()
                    return json.loads(result.stdout)
                return take(name)

            with ThreadPoolExecutor(2) as pool:
                first, second = pool.map(concurrent, ("dev", "ana"))
        elif mode == "analyst-first":
            second = take("ana")
            first = take("dev")
        else:
            first = take("dev")
            second = take("ana")

        if mode in ("ordinary", "priority"):
            assert first["id"] == general and second is None, (mode, first, second)
            print(f"{mode}: developer took general, analyst idle (1/2)")
            return
        assert (first["id"], second["id"]) == (specialized, general), (mode, first, second)
        for task, name in ((specialized, "dev"), (general, "ana")):
            assert analyst.call_tool("task_get", dict(P, id=task))["claimed_by"] == name
        print(f"{mode}: developer took development, analyst took general (2/2)")
        if mode != "developer-first":
            return

        # There is more eligible work. Neither the holder nor another name may double-book the session.
        extra = create("development")
        register(dev, "alias", ["developer", "tester"], session="s-dev")
        assert take("dev") is None
        alias = dict(work("alias", "take", balanced=True), session="s-dev")
        assert analyst.call_tool("agent_work", alias) is None
        dev.proc.kill()
        dev.proc.wait(timeout=5)
        with connected(exe, data) as restarted:
            assert restarted.call_tool("agent_work", work("dev", "take", id=specialized)) == first
            log = analyst.call_tool("team_status", dict(P, id=specialized))
            assert len(log["attempts"]) == 1
            restarted.call_tool("agent_work", work("dev", "handoff", id=specialized, attempt=1,
                                                  to="testing", summary="Ready for independent review"))
            # Even the higher-ranked testing handoff is off limits to the author's session.
            assert restarted.call_tool("agent_work", alias)["id"] == extra
            completed = work("alias", "finish", id=extra, attempt=1, result="Other work complete")
            restarted.call_tool("agent_work", dict(completed, session="s-dev"))
            assert restarted.call_tool("agent_work", alias) is None
            register(analyst, "qa", ["tester"])
            assert analyst.call_tool("agent_work", work("qa", "take", balanced=True, max_handoffs=1)) is None
            assert analyst.call_tool("agent_work", work("qa", "take", balanced=True))["id"] == specialized


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, default=Path(os.getenv("TASKCRAFT_TEST_EXE", DEFAULT_EXE)))
    exe = parser.parse_args().exe.resolve()
    for mode in ("ordinary", "developer-first", "analyst-first", "race", "mixed", "priority"):
        with tempfile.TemporaryDirectory(prefix="taskcraft-balanced-") as directory:
            probe(exe, Path(directory) / "data", mode)
