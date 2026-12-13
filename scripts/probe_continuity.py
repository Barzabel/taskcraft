"""Black-box checks with separate processes, a temporary Git repository and isolated local state."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def probe(exe, base):
    root, repo = base / "projects", base / "sample"
    repo.mkdir()
    env = dict(os.environ, TASKCRAFT_LOCAL_DIR=str(base / "local"))
    for name in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"):
        env.pop(name, None)

    def cli(*args, error=None, local=None):
        result = subprocess.run(
            [exe, "--data-dir", root, *args], capture_output=True, timeout=30,
            env=env if not local else dict(env, TASKCRAFT_LOCAL_DIR=str(local)),
            text=True, encoding="utf-8",
        )
        if error is not None:
            assert result.returncode and error in result.stderr, (args, result.stderr)
        else:
            assert not result.returncode, (args, result.stderr)
        return result.stdout

    def git(*args):
        return subprocess.check_output(
            ["git", "-c", "user.name=TaskCraft", "-c", "user.email=check@example.invalid",
             "-c", "commit.gpgsign=false", "-c", "core.autocrlf=false", *args],
            cwd=repo, env=env, encoding="utf-8",
        ).strip()

    git("init", "--quiet")
    (repo / ".gitignore").write_bytes(b"output.bin\n")
    git("add", ".gitignore")
    git("commit", "-qm", "start")
    initial = git("rev-parse", "HEAD")
    cli("project", "create", "lab")
    bind = ["project", "bind", "lab", "--repo", repo, "--artifact"]
    cli(*bind, "../outside", error="relative file")
    cli(*bind, "output.bin", "--artifact", "OUTPUT.bin", error="distinct")
    assert json.loads(cli(*bind, "output.bin"))["missing"] == ["output.bin"]
    for who, session, role in (("dev", "secret-dev", "developer"),
                               ("qa", "secret-qa", "tester"),
                               ("alias", "secret-dev", "tester")):
        cli("agent", "register", "lab", "--agent-id", who, "--session-id", session,
            "--role", role, "--lease-ttl", "3600", *(["--role", "tester"] if who == "dev" else []))
    create = ["task", "create", "lab"]
    development = ["--work-type", "development", "--status", "pending"]
    cli(*create, "Build and test", *development)
    dev = ["agent", "work", "lab", "--agent", "dev", "--session", "secret-dev"]
    cli(*dev, "take", "--id", "1")
    source = repo / "input.txt"
    source.write_bytes(b"answer")
    submit = [*dev, "submit", "--id", "1", "--attempt", "1", "--summary", "Ready", "--expected", "answer"]
    cli(*submit, error="clean checkout")
    build = ["project", "build", "lab", "--", sys.executable, "-c"]
    cli(*build, "pass", error="clean checkout")
    git("add", "input.txt")
    git("commit", "-qm", "implementation")
    revision = git("rev-parse", "HEAD")
    cli(*build, "exit(2)", error="failed")
    cli(*build, "pass", error="did not produce")
    artifact = repo / "output.bin"
    artifact.write_bytes(b"old")
    cli(*build, "pass", error="stale artifact")
    result = json.loads(cli(*build, "from shutil import copyfile; copyfile('input.txt','output.bin')"))
    assert result["revision"] == revision
    assert result["artifacts"][0]["sha256"] == hashlib.sha256(b"answer").hexdigest()
    cli(*submit)
    history = ["agent", "team", "lab", "--id", "1"]
    view = json.loads(cli(*history))["attempts"][0]
    assert view["start"]["revision"] == initial
    assert view["evidence"]["build_at"] == result["at"]
    assert view["evidence"]["revision"] == revision
    claim = ["task", "claim", "lab", "1", "--agent"]
    for who in ("dev", "alias"):
        cli(*claim, who, "--session-id", "secret-dev", error="independent tester")
    assert "secret-" not in cli(*claim, "qa", "--session-id", "secret-qa")
    worker = ["--agent", "qa", "--session", "secret-qa", "--attempt", "2"]
    check = ["task", "run-check", "--project", "lab", "1", *worker, "--revision", revision,
             "--", sys.executable, "-c"]
    actual = "from pathlib import Path;print(Path('output.bin').read_text())"
    artifact.write_bytes(b"stale")
    cli(*check, actual, error="artifacts changed")
    artifact.write_bytes(b"answer")
    cli(*check, actual + ";Path('output.bin').write_bytes(b'changed')", error="artifacts changed")
    artifact.write_bytes(b"answer")
    cli(*check, actual)
    assert "secret-" not in cli(*history)
    assert "secret-" not in cli("task", "get", "lab", "1")
    checked = json.loads(cli(*history))["checks"][0]
    assert checked["outcome"] == "passed" and checked["captured_by_cli"]
    brief = json.loads(cli("agent", "team", "lab", "--brief", "--json", "--max-chars", "500"))
    assert brief["build"] == result and revision[:12] in brief["text"] and brief["chars"] <= 500
    print("OK  clean Git revision, fresh build, independent tester, pre/post fingerprints")
    cli(*create, "Ordinary handoff", *development)
    cli(*dev, "take", "--id", "2")
    cli(*dev, "handoff", "--id", "2", "--attempt", "1", "--to", "testing", "--summary", "Check")
    cli(*dev, "take", "--id", "2", error="independent tester")
    print("OK  ordinary handoff excludes the author")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, default=Path("target/release/taskcraft-cli.exe"))
    with tempfile.TemporaryDirectory(prefix="taskcraft-continuity-") as directory:
        probe(parser.parse_args().exe.resolve(), Path(directory))
