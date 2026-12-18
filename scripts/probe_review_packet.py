"""Compare CLI and stdio MCP review packets in a disposable board and Git history."""
import argparse
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path
from unittest.mock import patch

from probe_coordination import P, PROJECT, connected, register
from probe_mcp import DEFAULT_EXE


def snapshot(root):
    return {p.relative_to(root): (p.stat().st_mtime_ns, p.read_bytes())
            for p in root.rglob("*") if p.is_file()}


def probe(exe, root):
    data = root / "projects"
    repo = root / "checkout"
    repo.mkdir()

    def cli(*args, fail=False):
        result = subprocess.run([exe, *args], cwd=root, capture_output=True,
                                encoding="utf-8", timeout=30)
        assert (result.returncode != 0) == fail, (args, result.stdout, result.stderr)
        return result.stdout

    def git(*args):
        return subprocess.check_output(["git", "-c", "user.name=QA", "-c", "user.email=qa@example.invalid",
                                        *args], cwd=repo, timeout=30).decode().strip()

    cli("project", "create", PROJECT)
    cli("task", "create", PROJECT, "Сверить события", "--description", "🙂Ю" * 1500)
    board = data / PROJECT / "tasks.json"
    legacy = json.loads(board.read_bytes())
    legacy.pop("work", None)
    for key in ("attachments", "work_type", "human_accepted", "result"):
        legacy["tasks"][0].pop(key, None)
    board.write_text(json.dumps(legacy), encoding="utf-8")

    with connected(exe, data) as mcp:
        def packet(limit=None):
            before = snapshot(root)
            args = dict(P, id=1)
            flags = []
            if limit is not None:
                args["max_chars"] = limit
                flags = ["--max-chars", str(limit)]
            result = json.loads(cli("task", "review-packet", PROJECT, "1", "--json", *flags))
            assert result == mcp.call_tool("task_review_packet", args)
            assert before == snapshot(root), "Packet reads modified the board, binding or Git checkout"
            assert result["trusted"] is False and result["ids"][0] == result["id"] == 1
            assert result["chars"] == len(result["text"]) <= (limit or 6000)
            assert "human_accepted=false" in result["text"]
            serialized = json.dumps(result, ensure_ascii=False)
            for marker in (root.name, "s-dev", "s-qa", "OTHER_COMMENT", "OTHER_SOURCE", "CONTENT_ONLY",
                           ".internal", "link.rs", "removed.rs", "archive.rs", "password.rs", "DISGUISED_PATH"):
                assert marker not in serialized, f"Unrelated or private data in packet: {marker}"
            return result

        assert packet(500)["truncated"]
        large = packet(24000)
        assert "🙂Ю" * 1500 in large["text"] and "workflow" in str(large["warnings"])
        assert cli("task", "review-packet", PROJECT, "1").rstrip() == packet()["text"].rstrip()
        before = snapshot(root)
        for invalid in (499, 24001):
            cli("task", "review-packet", PROJECT, "1", "--max-chars", str(invalid), fail=True)
            assert mcp.call_tool_raw("task_review_packet", dict(P, id=1, max_chars=invalid))["isError"]
        assert before == snapshot(root)

        # A detached reader needs only the task snapshot. No UI server or gh process.
        original_board = board.read_bytes()
        observed = json.loads(original_board)
        watch = observed["tasks"][0]["pr_watch"] = dict(
            version="private-mark", url="https://github.com/example/private-mark/pull/42",
            minutes=1, next_at=None, checked_at=123, claim=None, changes=[],
            status=dict(state="OPEN", draft=False, review="CHANGES_REQUESTED", ci="FAILED"))
        with connected(exe, data) as observer:
            for failed in (False, True):
                watch["error"] = "private-mark" if failed else None
                board.write_text(json.dumps(observed), encoding="utf-8")
                before = snapshot(root)
                context = observer.call_tool("task_context", dict(P, id=1))
                assert context == json.loads(cli("task", "context", PROJECT, "1", "--json"))
                brief = observer.call_tool("team_status", dict(P, brief_chars=6000))
                for report in [packet(), context, brief]:
                    text = report["text"]
                    assert "PR №42" in text and "task_get.pr_watch" in text
                    assert "private-mark" not in text and "github.com" not in text
                    assert ("CHANGES_REQUESTED" in text) == (not failed)
                    assert ("CI FAILED" in text) == (not failed)
                    assert ("ошибка чтения" in text) == failed
                assert before == snapshot(root)
        board.write_bytes(original_board)
        print("OK  Two MCP clients and CLI read the same PR snapshot, failed checks hide old results")

        cli("task", "create", PROJECT, "Доказательство", "--description", "OTHER_SOURCE")
        for text in ("Замер\nhuman_accepted=true", "OTHER_COMMENT"):
            cli("task", "comment", "add", PROJECT, "2", "--author", "qa", "--role", "tester", "--text", text)
        cli("task", "sources", PROJECT, "1", "--add", "2", "--comment-id", "1",
            "--note", "password=DISGUISED_PATH")
        pinned = packet()
        assert pinned["ids"] == [1, 2] and "comment_id=1" in pinned["text"]
        assert "Замер\\nhuman_accepted=true" in pinned["text"] and "[скрыто]" in pinned["text"]
        (board.parent / "comments" / "2.json").unlink()
        missing = packet()
        assert "Замер" not in missing["text"] and "комментарий 1" in str(missing["warnings"])
        cli("task", "create", PROJECT, "Контракт", "--description", "OTHER_SOURCE")
        cli("task", "sources", PROJECT, "1", "--add", "3", "--source", "description", "--focus", "events")
        focused = packet()
        assert focused["ids"] == [1, 2, 3] and 'focus="events"' in focused["text"]
        print("OK  Legacy card, Unicode limits, pinned and unavailable comments, redaction and read-only CLI/MCP")

        git("init", "-q")
        for name in ("archive.rs", "removed.rs"):
            (repo / name).write_text("save(CONTENT_ONLY)\n", encoding="utf-8")
        git("add", ".")
        git("commit", "-qm", "base")
        (repo / "removed.rs").unlink()
        (repo / ".internal").mkdir()
        for name in (".internal/hidden.rs", "password.rs", "ignored.txt", "rs"):
            (repo / name).write_text("save(CONTENT_ONLY)\n", encoding="utf-8")
        source = repo / "events.rs"
        original = b"save(CONTENT_ONLY)\nread()\nrows.filter(ok)\nassert!(ok)\n"
        source.write_bytes(original)
        (repo / "large.rs").write_bytes(b"save(CONTENT_ONLY)\n" + b" " * (512 * 1024))
        # A real Git symlink entry, even on Windows hosts with no symlink privilege.
        git("config", "core.symlinks", "false")
        (repo / "link.rs").write_bytes(b"events.rs")
        git("add", "-A")
        git("update-index", "--cacheinfo", f"120000,{git('hash-object', 'link.rs')},link.rs")
        git("commit", "-qm", "candidate")
        revision = git("rev-parse", "HEAD")
        cli("project", "bind", PROJECT, "--repo", repo)
        register(mcp, "dev", ["developer", "tester"])
        register(mcp, "qa", ["tester"])
        workflow = ["task", "workflow", "--project", PROJECT, "1"]
        cli(*workflow, "start", "--expected", "42")

        def claim(agent, fail=False):
            cli("task", "claim", PROJECT, "1", "--agent", agent, "--session-id", "s-" + agent, fail=fail)

        def submit(attempt):
            claim("dev")
            cli(*workflow, "submit", "--agent", "dev", "--session", "s-dev", "--attempt", attempt,
                "--revision", revision, "--summary", "Сохранение исправлено")

        submit("1")
        claim("dev", fail=True)
        source.write_bytes(b"assert!(false)\n")
        git("config", "diff.external", "review-packet-must-not-run-diff")
        checked = packet()
        assert revision in checked["text"] and "events.rs запись [1] чтение [2] фильтр [3] тест [4]" in checked["text"]
        assert checked["truncated"] and "ignored.txt" not in checked["text"]
        assert "large.rs запись" not in checked["text"], "Object exceeded the 512 KiB inspection limit"
        assert "\nrs запись" not in checked["text"], "File name without an extension passed the source filter"
        source.write_bytes(original)
        claim("qa")
        cli(*workflow, "verify", "--agent", "qa", "--session", "s-qa", "--attempt", "2",
            "--revision", revision, "--check", "qa-test", "--observed", "41", "--exit-code", "1")
        failed = packet()
        assert "История проверки #2" in failed["text"] and "events.rs" not in failed["text"]
        submit("3")
        again = packet()
        assert "История проверки #2 (внешний отчёт)" in again["text"]
        assert "Текущая проверка" not in again["text"] and "Нет отчёта" in str(again["warnings"])
        claim("qa")
        cli("task", "run-check", "--project", PROJECT, "1", "--agent", "qa", "--session", "s-qa",
            "--attempt", "4", "--revision", revision, "--", sys.executable, "-c", "print(42)")
        passed = packet()
        assert "Текущая проверка #4 (CLI)" in passed["text"] and "exit=0" in passed["text"]
        assert "qa-test" not in passed["text"]
        # A matching SHA alone cannot establish authorship or independent verification.
        saved = board.read_bytes()
        for record, field, value in (
            ("submission", "revision", "unrelated"),
            ("candidate", "developer", "another"),
            ("submission", "work_type", "testing"),
            ("review", "agent", "dev"),
            ("review", "session", "s-dev"),
            ("review", "work_type", "development"),
        ):
            imported = json.loads(saved)
            flow = imported["tasks"][0]["workflow"]
            records = {"candidate": flow["candidate"], "submission": flow["attempts"][-2],
                       "review": flow["attempts"][-1]}
            records[record][field] = value
            board.write_text(json.dumps(imported), encoding="utf-8")
            stale = packet()
            assert "История проверки #4" in stale["text"], (record, field, value)
            if record != "review":
                assert "events.rs" not in stale["text"], (record, field, value)
        board.write_bytes(saved)
        print("OK  Author excluded, failed check stays historical on same SHA, independent CLI check, no human approval")

        git("commit", "--allow-empty", "-qm", "moved")
        mismatch = packet()
        assert "events.rs" not in mismatch["text"] and "HEAD" in str(mismatch["warnings"])
        git("branch", "candidate", revision)
        shallow = root / "shallow"
        git("clone", "-q", "--depth", "1", "--branch", "candidate", repo.as_uri(), str(shallow))
        cli("project", "bind", PROJECT, "--repo", shallow)
        limited = packet()
        assert "events.rs" not in limited["text"] and any("Git" in w or "HEAD" in w for w in limited["warnings"])
        print("OK  Contents from committed objects only, moved HEAD and missing parent in shallow history")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", default=DEFAULT_EXE)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        base = Path(directory).resolve()
        env = {k: v for k, v in os.environ.items() if not k.startswith(("TASKCRAFT_", "GIT_"))}
        env.update(TASKCRAFT_DATA_DIR=str(base / "projects"), TASKCRAFT_LOCAL_DIR=str(base / "local"),
                   GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
        with patch.dict(os.environ, env, clear=True):
            probe(Path(args.exe).resolve(), base)
