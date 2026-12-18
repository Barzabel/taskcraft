"""Offline checks for the manual public source audit."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from check_public import PRIVATE, checks


class PublicAudit(unittest.TestCase):
    def test_workspace_local_settings(self):
        for path in (b".taskcraft-workspace.json", b"x/.taskcraft-workspace.json.random.bak",
                     b"x/.taskcraft-workspace.lock/holder", b"tmp/.taskcraft-workspace.json.tmp"):
            self.assertIsNotNone(PRIVATE.search(path))
        self.assertIsNone(PRIVATE.search(b"docs/workspace.md"))

    def test_examples(self):
        for value in (b"user" + b"@example.invalid", b"42+demo" + b"@users.noreply.github.com",
                      b"https://example.org/users/test/docs", b"docs/agent-context.md"):
            self.assertEqual(list(checks(value)), [])
        for value, reason in [
            (b"file:" + b"///sample", "local path"),
            (b"z:" + b"\\work\\example", "local path"),
            (b"/" + b"home" + b"/person/src", "local path"),
            (b"z" + b"--users-test", "local path"),
            (b"test" + b"@example.org", "email"),
            (b"sk-" + b"0" * 25, "possible credential"),
            (b"123456789:" + b"x" * 35, "possible credential"),
            (b"SQLite format 3\0" + bytes(8), "local data"),
        ]:
            self.assertIn(reason, checks(value))

    def test_index_history_and_redaction(self):
        script = Path(__file__).with_name("check_public.py").resolve()
        with tempfile.TemporaryDirectory() as tmp:
            env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
            email = "test" + "@example.org"
            env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
                       GIT_AUTHOR_NAME="Fixture", GIT_AUTHOR_EMAIL=email,
                       GIT_COMMITTER_NAME="Fixture", GIT_COMMITTER_EMAIL="fixture@example.invalid")

            def git(*args):
                subprocess.run(["git", *args], cwd=tmp, env=env, check=True, capture_output=True)

            def audit(*args, expected):
                r = subprocess.run([sys.executable, "-B", script, *args], cwd=tmp, env=env,
                                   capture_output=True, text=True)
                self.assertEqual(r.returncode, expected, r.stderr)
                self.assertNotIn(email, r.stdout + r.stderr)
                self.assertNotIn("sensitive-example", r.stdout + r.stderr)
                return r.stdout

            git("init", "-q")
            f = Path(tmp, "note.md")
            f.write_text("file:" + "///sensitive-example", encoding="utf8")
            git("add", "note.md")
            f.write_text("clean", encoding="utf8")
            self.assertIn("local path", audit(expected=1))
            git("commit", "-qm", "test fixture")
            git("add", "note.md")
            audit(expected=0)
            self.assertIn("email", audit("--identity", expected=1))
            env["GIT_AUTHOR_EMAIL"] = "fixture@example.invalid"
            git("commit", "-qm", "clean fixture")
            audit("--identity", expected=0)
            report = audit("--history", expected=1)
            self.assertIn("email", report)
            self.assertIn("local path", report)
            for name in ("telegram-users.json", "delivery.sqlite", "delivery.sqlite-wal", ".env"):
                Path(tmp, name).write_text("empty")
                git("add", "-f", name)
                self.assertIn("local data", audit(expected=1))
                git("reset", "-q", "--", name)


if __name__ == "__main__":
    unittest.main()
