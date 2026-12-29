"""Manager entry point. The tests never contact GitHub or a model."""
from contextlib import redirect_stderr, redirect_stdout
import io
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path
import unittest
from unittest.mock import patch

import manager
import oss_prs
from test_oss_prs import source


ROOT = Path(__file__).resolve().parents[1]


class ManagerProfile(unittest.TestCase):
    def test_pins_the_accepted_trial_without_free_or_automatic_routes(self):
        path = ROOT / "profiles" / "manager.json"
        self.assertTrue(path.is_file(), "Missing saved manager profile")
        team = json.loads(path.read_text(encoding="utf-8"))
        self.assertEqual(team["manager"], "codex")
        self.assertEqual(team["interactive"], dict(client="qwen", model="qwen4-max",
                                                  effort="high", mode="interactive"))
        self.assertEqual(team["assist"], dict(action="prepare", route="paid",
                                             model="deepseek/deepseek-v4.1-flash-1214",
                                             reasoning_effort="low", max_tokens=3072))
        self.assertEqual(team["pr_limit"], 20)

    @unittest.skipUnless(os.environ.get("TASKCRAFT_TEST_EXE"), "set TASKCRAFT_TEST_EXE for a real CLI preview")
    def test_real_assist_preview_uses_the_saved_parameters_without_a_key(self):
        from probe_team import fixture_env

        with tempfile.TemporaryDirectory() as tmp:
            env = fixture_env(tmp)

            def cli(*args, request=None):
                return subprocess.run([os.environ["TASKCRAFT_TEST_EXE"], *args], cwd=tmp, env=env,
                                      input=request, capture_output=True, check=True, encoding="utf-8",
                                      timeout=15).stdout

            cli("project", "create", "demo")
            cli("task", "create", "demo", "Review PR")
            assist = json.loads(manager.TEAM.read_text(encoding="utf-8"))["assist"]
            request = dict(assist, purpose="review", public=False, question="Check equality.",
                           excerpt="if now <= due: return False")
            response = cli("agent", "assist", "demo", "1", request=json.dumps(request))
            preview = json.loads(response)
            for key in ("route", "model", "reasoning_effort", "max_tokens"):
                self.assertEqual(preview[key], assist[key])
            self.assertTrue(preview["packet"])

    def test_same_queue_as_the_inventory_command(self):
        data = source(1)
        data["active"]["nodes"][0]["mergeable"] = "CONFLICTING"
        with patch.object(oss_prs, "fetch", return_value=data) as fetch:
            report = oss_prs.scan("owner/project", 20)
        fetch.assert_called_once_with("owner/project")
        self.assertEqual(report["review_plan"]["action"], "review")
        self.assertEqual(report["review_plan"]["items"][0]["reasons"], ["conflict"])


class ManagerCommand(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        home = Path(temp.name).resolve()
        self.root = home / "repo & файлы"
        self.root.mkdir()
        (self.root / ".git").mkdir()
        self.registry = home / "projects.json"
        self.project = {"path": str(self.root), "repo": "owner/project"}
        self.origin = "https://github.com/Owner/project.git"
        self.scan = self.enterContext(patch.object(oss_prs, "fetch", return_value=source(0)))
        self.run = self.enterContext(patch.object(subprocess, "run", side_effect=self.child))
        self.enterContext(patch.object(manager.shutil, "which", return_value=sys.executable))
        self.launches = []
        self.enterContext(patch.dict(os.environ, {"OPENROUTER_API_KEY": "test-key"}))

    def child(self, args, **kwargs):
        if "remote" in args:
            return subprocess.CompletedProcess(args, 0, stdout=self.origin)
        self.launches.append((args, kwargs))
        return subprocess.CompletedProcess(args, 17)

    def invoke(self, *args):
        self.registry.write_text(json.dumps({"demo": self.project}), encoding="utf-8")
        output = io.StringIO()
        with redirect_stdout(output), redirect_stderr(output):
            status = manager.main(list(args), registry=self.registry)
        return status, output.getvalue()

    def test_check_prepares_one_queue_with_no_launch(self):
        self.scan.return_value = source(20)
        code, result = self.invoke("demo", "--check")
        self.assertEqual(code, 0, result)
        self.assertIn("20/20", result)
        self.assertIn("at_limit", result)
        self.assertIn("qwen4-max", result)
        self.assertIn("deepseek/deepseek-v4.1-flash-1214", result)
        self.assertNotIn("test-key", result)
        self.scan.assert_called_once_with("owner/project")
        self.assertFalse(self.launches)

    def test_start_passes_a_single_brief_and_never_executes_content_from_github(self):
        data = source(1)
        pr = data["active"]["nodes"][0]
        pr["reviewDecision"] = "CHANGES_REQUESTED"
        pr["comments"]["nodes"].append({"url": "do-something-evil"})
        self.scan.return_value = data
        code, result = self.invoke("demo")
        self.assertEqual(code, 17, result)
        [(args, options)] = self.launches
        self.assertEqual(options["cwd"], self.root)
        self.assertFalse(options.get("shell"))
        self.assertNotIn("OPENROUTER_API_KEY", options["env"])
        self.assertEqual(args[-3:-1], ["-C", str(self.root)])
        self.assertIn("#1", args[-1])
        self.assertIn("changes", args[-1])
        self.assertIn("review", args[-1])
        self.assertIn("agent assist", args[-1])
        self.assertNotIn("do-something-evil", str(args))
        self.assertNotIn("test-key", str(args))
        self.assertNotIn("exec", args)
        self.assertNotIn("--oss", args)

    def test_local_does_not_contact_github_or_offer_external_workers(self):
        code, result = self.invoke("--local", str(self.root))
        self.assertEqual(code, 17, result)
        self.scan.assert_not_called()
        [(args, _)] = self.launches
        self.assertEqual(args[-2], str(self.root))
        self.assertNotIn("deepseek", args[-1].lower())
        self.assertNotIn("qwen4", args[-1].lower())
        self.assertIn("заказчик", args[-1].lower())

    def test_fail_closed_before_network_on_unknown_alias_or_remote_mismatch(self):
        self.origin = "https://github.com/owner/project.git.evil?auth=sensitive"
        for project in ("missing", "demo"):
            code, result = self.invoke(project)
            self.assertNotEqual(code, 0)
            self.assertNotIn("sensitive", result)
        self.scan.assert_not_called()
        self.assertFalse(self.launches)

    def test_partial_or_failed_scan_never_starts_manager(self):
        data = source(0)
        data["active"]["issueCount"] = 1
        self.scan.return_value = data
        code, result = self.invoke("demo")
        self.assertNotEqual(code, 0)
        self.assertIn("rescan", result)
        self.scan.side_effect = subprocess.TimeoutExpired(["gh", "private-arg"], 1)
        code, result = self.invoke("demo")
        self.assertNotEqual(code, 0)
        self.assertNotIn("private-arg", result)
        self.assertFalse(self.launches)

    def test_issue_scope_never_suggests_unrelated_features_or_cleanup(self):
        self.enable_wrapper()
        (self.root.parent / "active" / "fix-42" / ".git").mkdir(parents=True)
        code, result = self.invoke("demo", "--issue", "fix-42", "--check")
        self.assertEqual(code, 0, result)
        self.assertIn("active/fix-42", result)
        self.assertNotIn("выбери одну", result)
        self.assertNotIn("Убери", result)
        self.assertNotIn("Бери фичу", result)

    def test_check_reports_missing_codex_for_all_profiles(self):
        self.enable_wrapper()
        with patch.object(manager.shutil, "which", side_effect=lambda name: None if name == "codex" else sys.executable):
            code, result = self.invoke("demo", "--check")
            self.assertNotEqual(code, 0)
            self.assertIn("Codex", result)
            self.scan.assert_not_called()

    def test_check_lists_unknowns_without_flooding_the_brief(self):
        self.scan.return_value = source(20)
        for pr in self.scan.return_value["active"]["nodes"]:
            pr["mergeable"] = "UNKNOWN"
        code, result = self.invoke("demo", "--check")
        self.assertEqual(code, 0)
        self.assertIn("refresh", result)
        self.assertNotIn("#20 (unknown)", result)
        self.assertIn("20 PR", result)

    def enable_wrapper(self):
        workspace = self.root.parent
        self.project["path"] = str(workspace / "qwen-code")
        self.project["launcher"] = str(workspace / "codex-qwen.ps1")
        Path(self.project["launcher"]).touch()
        (workspace / "qwen-code" / ".git").mkdir(parents=True)
        return workspace

    def test_selected_qwen_copy_uses_the_workspaces_permission_wrapper(self):
        workspace = self.enable_wrapper()
        copy = workspace / "active" / "fix-42"
        copy.mkdir(parents=True)
        (copy / ".git").touch()
        code, result = self.invoke("demo", "--issue", "fix-42")
        self.assertEqual(code, 17, result)
        [(args, options)] = self.launches
        self.assertEqual(options["cwd"], workspace)
        self.assertEqual(args[1:-1], ["-NoProfile", "-File", self.project["launcher"], "-Issue", "fix-42"])
        self.assertIn("active/fix-42", args[-1])
        self.assertIn(str(copy), self.run.call_args_list[0].args[0])

    def test_cannot_broaden_scope_or_select_an_unverified_copy(self):
        for issue in ("../other", "x y", "-x", "missing"):
            code, _ = self.invoke("demo", "--issue=" + issue)
            self.assertNotEqual(code, 0)
        self.project["launcher"] = str(self.root / "codex-qwen.ps1")
        Path(self.project["launcher"]).touch()
        code, _ = self.invoke("demo")
        self.assertNotEqual(code, 0)
        self.scan.assert_not_called()
        self.assertFalse(self.launches)

    def test_passes_a_reusable_profile_to_public_manager(self):
        code, result = self.invoke("demo")
        self.assertEqual(code, 17, result)
        [(args, options)] = self.launches
        self.assertEqual(options["env"].get("TASKCRAFT_MANAGER_PROFILE"), str(manager.TEAM))
        self.assertIn("TASKCRAFT_MANAGER_PROFILE", args[-1])
        self.assertIn("--confirm", args[-1])

    def test_override_for_a_smaller_queue_and_local_alias(self):
        self.project["limit"] = 1
        self.scan.return_value = source(1)
        code, result = self.invoke("demo", "--check")
        self.assertEqual(code, 0, result)
        self.assertIn("1/1", result)
        self.assertIn("at_limit", result)
        self.project.pop("repo")
        self.project.pop("limit")
        code, result = self.invoke("demo", "--check")
        self.assertEqual(code, 0, result)
        self.assertNotIn("OpenRouter", result)
        self.scan.assert_called_once()

    def test_no_fallback_to_default_access_when_wrapper_missing(self):
        self.project["path"] = str(self.root.parent / "qwen-code")
        (Path(self.project["path"]) / ".git").mkdir(parents=True)
        self.project["launcher"] = str(self.root.parent / "codex-qwen.ps1")
        code, _ = self.invoke("demo")
        self.assertNotEqual(code, 0)
        self.scan.assert_not_called()
        self.assertFalse(self.launches)

    def test_list_does_not_contact_services(self):
        code, result = self.invoke("--list")
        self.assertEqual(code, 0)
        self.assertIn("demo", result)
        self.assertIn("owner/project", result)
        self.run.assert_not_called()
        self.scan.assert_not_called()


if __name__ == "__main__":
    unittest.main()
