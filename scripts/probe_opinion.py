"""Independent first judgement tied to one snapshot. No models or external network."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile

from board_fixture import local_board
from probe_mcp import DEFAULT_EXE
from probe_workspace import get, post


def probe(exe, root):
    data = root / "projects"
    data.mkdir()
    env = dict(os.environ, TASKCRAFT_LOCAL_DIR=str(root / "local"))
    def cli(*args, payload=None, failure=False):
        result = subprocess.run([exe, "--data-dir", data, *args], cwd=root,
                                env=env, input=json.dumps(payload) if payload else None,
                                capture_output=True, encoding="utf-8", timeout=30)
        assert bool(result.returncode) == failure, (args, result.stderr[:300])
        return result.stderr if failure else result.stdout

    for p in ("alpha","beta"):
        cli("project", "create", p)
        cli("task", "create", p, "PRIVATE-" + p, "--description", "AUTHOR_VERDICT_OK",
            "--status", "pending")
    def agent(body, p="alpha", failure=False):
        result = cli("agent", "assist", p, "1", payload=body, failure=failure)
        return result if failure else json.loads(result)

    ask = dict(action="prepare", route="subscription", purpose="review",
               question="Check the inclusive boundary for zero.", excerpt="1  if n > 0: valid()")
    first = agent(ask)
    assert first["manual"] and "PRIVATE-alpha" in first["text"]
    assert all(v not in first["text"] for v in ("beta", "AUTHOR_VERDICT", "session", str(root)))
    assert not list((root / "local").glob("**/opinions.json"))
    public = dict(ask, route="free")
    assert agent(public, failure=True)
    public["public"] = True
    second = agent(public)
    assert "PRIVATE" not in second["text"] and "alpha" not in second["text"]
    assert second["stamp"] == first["stamp"] and second["packet"] != first["packet"]
    assert "PRIVATE-alpha" in agent(dict(ask, route="paid"))["text"]
    assert agent(dict(public, model="openrouter/auto"), failure=True)
    assert agent(dict(public, excerpt="Authorization: Bearer sk-FAKE-NEVER-SEND-908"), failure=True)
    assert agent(dict(public, excerpt="  "), failure=True)
    assert agent(dict(public, question="see C:\\private\\folder"), failure=True)
    print("OK subscription first, approved fields only, public opt-in, no author verdict")

    reply = dict(verdict="counterexample", evidence="n=0 is rejected", check="Exercise zero")
    save = dict(ask, action="save", packet=first["packet"], reply=reply)
    fn = data / "alpha/tasks.json"
    before = fn.read_bytes()
    with local_board(exe, root) as port:
        def board(body, status=200):
            return post(port, "/api/assist", dict(project="alpha", id=1, **body), status)
        assert board(ask) == first
        board(dict(save, reply=dict(reply, human_accepted=True)), 400)
        board(dict(save, excerpt="changed"), 409)
        board(dict(ask, action="send"), 400)
        assert agent(save, "beta", True)
        result = board(save)
        assert not result["replay"] and agent(save)["replay"]
        board(dict(save, reply=dict(reply, check="a different claim")), 409)
        rows = board(dict(action="history"))["items"]
        assert len(rows) == 1 and rows[0]["current"] and rows[0]["reply"] == reply
        assert not agent(dict(action="history"), "beta")["items"]
        assert fn.read_bytes() == before and not get(port, "/api/tasks?project=alpha")["tasks"][0]["human_accepted"]
        assert agent(ask) == first
        print("OK neutral input, idempotent result, no mutation or automatic acceptance")
        cli("task", "create", "alpha", "other task")
        assert agent(ask) == first
        cli("task", "update", "alpha", "1", "--subject", "changed")
        board(save, 409)
        assert not board(dict(action="history"))["items"][0]["current"]
    print("OK unrelated change tolerated, stale advice visible but cannot be reused")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=DEFAULT_EXE)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="taskcraft-opinion-") as directory:
        probe(args.exe.resolve(strict=True), Path(directory))
