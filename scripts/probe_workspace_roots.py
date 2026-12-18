"""Launch independent CLI, MCP and UI clients in disposable subdirectories."""
import argparse
import os
import subprocess
import tempfile
from contextlib import contextmanager
from pathlib import Path
from unittest.mock import patch

from board_fixture import local_board
from probe_mcp import DEFAULT_EXE, McpStdioClient
from probe_workspace import get, post


@contextmanager
def from_folder(exe, cwd):
    client = McpStdioClient(str(exe), None, cwd=str(cwd))
    try:
        client.request("initialize", {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "workspace-roots", "version": "1"},
        })
        client.notify("notifications/initialized")
        yield client
    finally:
        client.close_and_check_exit()


def probe(exe, root):
    (root / ".git").mkdir()
    nested = root / "src" / "screens"
    nested.mkdir(parents=True)
    data = root / "data"

    def cli(*args, folder=nested, override=None, fails=False):
        env = dict(os.environ)
        if override is not None:
            env["TASKCRAFT_DATA_DIR"] = str(override)
        r = subprocess.run([exe, *args], cwd=folder, env=env, encoding="utf-8", capture_output=True, timeout=10)
        assert bool(r.returncode) == fails, (args, r.stdout, r.stderr)
        return r.stderr if fails else r.stdout

    cli("project", "create", "shop", "--primary", folder=root)
    cli("project", "create", "other", "--separate", folder=root)
    cli("task", "create", "other", "Other project", folder=root)
    cli("task", "create", "First observation", "--status", "backlog")
    assert cli("project", "primary").strip() == "shop"
    assert "First observation" in cli("task", "get", "shop", "1")
    assert "Other project" in cli("task", "get", "other", "1")
    cli("project", "create", "extra", fails=True)
    with from_folder(exe, nested) as worker, local_board(exe, root, discover_from=nested) as port:
        overview = worker.call_tool("project_list", {"overview": True})
        assert overview["primary"] == "shop" and len(overview["projects"]) == 2
        assert get(port, "/api/workspace") == overview
        assert worker.call_tool_raw("project_create", {"name": "extra"}).get("isError")
        post(port, "/api/projects", {"name": "extra"}, 409)
        child = worker.call_tool("task_create", {"project": "shop", "parent": 1, "subject": "Reproduce",
                                                 "status": "backlog"})
        assert child["id"] == 2
        board = get(port, "/api/tasks?project=shop")
        assert board["tasks"][1]["parent"] == 1 and board["tasks"][1]["subject"] == "Reproduce"
    assert "Reproduce" in cli("task", "get", "2", folder=root)
    assert not (nested / "data").exists() and not (data / "extra").exists()

    isolated = root / "explicit"
    cli("project", "create", "isolated", "--primary", override=isolated)
    assert cli("project", "primary", override=isolated).strip() == "isolated"
    assert cli("--data-dir", str(data), "project", "primary", override=isolated).strip() == "shop"
    for marker in ("file", "directory"):
        inner = nested / marker
        cwd = inner / "module"
        cwd.mkdir(parents=True)
        if marker == "file":
            (inner / ".git").write_text("gitdir: ../.git/worktrees/example\n", encoding="utf8")
        else:
            (inner / ".git").mkdir()
        assert "shop" not in cli("project", "list", folder=cwd)
        cli("task", "get", "1", folder=cwd, fails=True)
        with from_folder(exe, cwd) as worker:
            assert worker.call_tool("project_list", {}) == []
        with local_board(exe, root, discover_from=cwd) as port:
            assert get(port, "/api/workspace")["projects"] == []

    legacy = nested / "legacy"
    legacy.mkdir()
    cli("--data-dir", str(legacy / "data"), "project", "create", "separate")
    assert "shop" not in cli("project", "list", folder=legacy)
    cli("task", "get", "1", folder=legacy, fails=True)

    marker = data / ".taskcraft-workspace.json"
    previous = marker.read_bytes()
    for broken in (b"{", b'{"primary":"missing"}'):
        marker.write_bytes(broken)
        cli("task", "create", "Must not escape", fails=True)
        cli("project", "create", "extra", fails=True)
        assert not (nested / "data").exists() and marker.read_bytes() == broken
        assert "First observation" in cli("--data-dir", str(data), "task", "get", "shop", "1")
    marker.write_bytes(previous)
    assert cli("project", "primary").strip() == "shop"
    print("PASS subdirectory CLI, MCP and UI share one workspace, Git boundaries, explicit roots, damaged preferences")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=Path(os.getenv("TASKCRAFT_TEST_EXE", DEFAULT_EXE)))
    binary = parser.parse_args().exe.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="workspace-roots-") as directory:
        temp = Path(directory)
        env = {k: os.environ[k] for k in ("SystemRoot", "SYSTEMROOT", "PATH") if k in os.environ}
        env.update(TEMP=directory, TMP=directory, TMPDIR=directory, NO_PROXY="127.0.0.1",
                   TASKCRAFT_LOCAL_DIR=str(temp / "local"))
        with patch.dict(os.environ, env, clear=True):
            probe(binary, temp)
