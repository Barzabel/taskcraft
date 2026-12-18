"""Check isolation of the recovery fixture. Set TASKCRAFT_TEST_EXE to exercise registrations."""
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

if __package__:
    from . import probe_team
else:
    import probe_team


class TeamIsolation(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="team-isolation-")
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.controls = self.root / "controls"
        env = {}
        for key in ("HOME", "USERPROFILE", "TASKCRAFT_LOCAL_DIR", "TASKCRAFT_DATA_DIR"):
            directory = self.controls / key
            directory.mkdir(parents=True)
            (directory / "sentinel").write_bytes(b"keep")
            env[key] = str(directory)
        parent = patch.dict(os.environ, env)
        parent.start()
        self.addCleanup(parent.stop)

    def snapshot(self):
        return {p.relative_to(self.controls): (p.stat().st_mtime_ns, p.read_bytes() if p.is_file() else None)
                for p in self.controls.rglob("*")}

    @unittest.skipUnless(os.getenv("TASKCRAFT_TEST_EXE"), "set TASKCRAFT_TEST_EXE to run the real CLI")
    def test_positional_fixture_keeps_registrations_out_of_parent_directories(self):
        data = self.root / "fixture"
        before = self.snapshot()
        probe_team.recovery_fixture(os.environ["TASKCRAFT_TEST_EXE"], data)
        self.assertEqual(self.snapshot(), before)
        local = Path(probe_team.fixture_env(data)["TASKCRAFT_LOCAL_DIR"])
        self.assertTrue(local.is_relative_to(data))
        markers = [p for p in local.glob("*/registrations/*") if p.is_file() and len(p.name) == 64]
        self.assertEqual(len(markers), 3)
        self.assertTrue((data / "recovery-probe" / "tasks.json").is_file())

    def test_recovery_board_uses_the_same_disposable_profile(self):
        before = self.snapshot()
        expected = {}

        def capture_profile(_exe, data):
            expected.update(probe_team.fixture_env(data))

        with (patch.object(probe_team, "recovery_fixture", side_effect=capture_profile) as fixture,
              patch.object(probe_team.subprocess, "run") as run):
            probe_team.main(["--exe", sys.executable, "--recovery-board", "18360"])
        exe, data = fixture.call_args.args
        args, kwargs = run.call_args
        self.assertEqual(args[0], [exe, "--data-dir", data, "ui", "--port", "18360"])
        self.assertEqual(kwargs["cwd"], data)
        env = kwargs["env"]
        self.assertEqual(env["TASKCRAFT_DATA_DIR"], str(Path(data).resolve()))
        for key in ("HOME", "USERPROFILE", "TASKCRAFT_LOCAL_DIR"):
            self.assertEqual(env[key], expected[key])
            self.assertTrue(Path(env[key]).is_relative_to(Path(data).resolve()))
        self.assertFalse(Path(data).exists())
        self.assertEqual(self.snapshot(), before)


if __name__ == "__main__":
    unittest.main()
