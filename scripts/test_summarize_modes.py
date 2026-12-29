"""Offline acceptance checks for comparison of coding workflows."""

import copy
import io
import sys
import unittest
from unittest.mock import patch

import summarize_modes as trial


def run(task, mode, ms, passed=True, prompt="equal", attempts=1, cost=None):
    return dict(task=task, mode=mode, total_ms=ms, passed=passed, prompt=prompt,
                attempts=attempts, cost_microusd=cost)


def group(task):
    return [run(task, "qwen", 30), run(task, "deepseek", 27), run(task, "codex", 21)]


class Pairs(unittest.TestCase):
    def test_interleaved_tasks_and_zero(self):
        z, a = group("z"), group("a")
        z[0]["total_ms"] = 0
        a[2]["passed"] = False
        for r in a:
            r["prompt"] = "other"
        rows = [z[0], a[2], a[0], z[2], a[1], z[1]]
        before = copy.deepcopy(rows)
        result = trial.paired(rows)
        self.assertEqual(list(result), ["z", "a"])
        self.assertEqual(result, {"z": ["qwen"], "a": ["deepseek"]})
        self.assertEqual(rows, before)

    def test_equal_winners_and_failed_fastest(self):
        rows = group("pr")
        rows[0]["total_ms"] = 21
        rows[1].update(total_ms=1, passed=False)
        self.assertEqual(trial.paired(rows), {"pr": ["codex", "qwen"]})
        rows[1].update(total_ms=21, passed=True)
        self.assertEqual(trial.paired(rows), {"pr": ["codex", "deepseek", "qwen"]})

    def test_none_passed(self):
        rows = [dict(r, passed=False) for r in group("pr")]
        self.assertEqual(trial.paired(rows), {"pr": []})

    def test_reject_empty_and_incomplete(self):
        rows = group("z")
        for bad in ([], rows[:1], rows[:2], rows + group("a")[1:]):
            with self.subTest(count=len(bad)), self.assertRaises(ValueError):
                trial.paired(bad)

    def test_reject_duplicate_and_unexpected_mode(self):
        rows = group("z")
        for extra in [rows[1], dict(rows[1], mode="extra", passed=False)]:
            for bad in (rows + [extra], rows[1:] + [extra]):
                with self.subTest(mode=extra["mode"], count=len(bad)), self.assertRaises(ValueError):
                    trial.paired(bad)

    def test_validate_rejected_runs_and_later_tasks(self):
        for change in (dict(total_ms=-1), dict(prompt="not-equal"), dict(mode="other")):
            rows = group("x") + group("y")
            rows[-1].update(passed=False, **change)
            with self.subTest(change=change), self.assertRaises(ValueError):
                trial.paired(rows)


class Totals(unittest.TestCase):
    def test_unavailable_price_includes_failed_and_does_not_change_other_modes(self):
        rows = [run("z", "qwen", 55), run("z", "codex", 4, cost=0),
                run("a", "qwen", 1, passed=False, attempts=2, cost=14)]
        before = copy.deepcopy(rows)
        result = trial.mode_totals(rows)
        self.assertEqual(list(result), ["qwen", "codex"])
        self.assertEqual(result["qwen"], dict(runs=2, passed=1, first_pass=1, retries=1, total_ms=56,
                                               median_ms=55, cost_microusd=None))
        self.assertEqual(result["codex"]["cost_microusd"], 0)
        self.assertEqual(rows, before)

    def test_only_failure_cost_unknown(self):
        rows = [run("a", "qwen", 10, cost=42), run("b", "qwen", 5, passed=False)]
        self.assertIsNone(trial.mode_totals(rows)["qwen"]["cost_microusd"])

    def test_failed_attempts_still_count(self):
        rows = [run("a", "x", 6, passed=False, attempts=2, cost=11),
                run("b", "x", 9, passed=False, attempts=3, cost=15)]
        self.assertEqual(trial.mode_totals(rows),
                         {"x": dict(runs=2, passed=0, first_pass=0, retries=3, total_ms=15,
                                    median_ms=None, cost_microusd=26)})

    def test_even_number_of_passing_runs(self):
        rows = [run("a", "x", 73, cost=40), run("b", "x", 24, attempts=3, cost=11),
                run("c", "x", 150, passed=False, cost=42), run("d", "x", 0, cost=0),
                run("e", "x", 53, cost=15)]
        self.assertEqual(trial.mode_totals(rows),
                         {"x": dict(runs=5, passed=4, first_pass=3, retries=2, total_ms=300,
                                    median_ms=38.5, cost_microusd=108)})

    def test_odd_number_of_passes_and_zero_duration(self):
        rows = [run(str(n), "q", ms) for n, ms in enumerate([8, 0, 0, 15, 0])]
        self.assertEqual(trial.mode_totals(rows)["q"]["median_ms"], 0)

    def test_large_integers_remain_exact_in_sums(self):
        n = 2 ** 54
        result = trial.mode_totals([run("a", "q", n, cost=n), run("b", "q", 3, cost=1)])
        self.assertEqual(result["q"]["total_ms"], n + 3)
        self.assertEqual(result["q"]["cost_microusd"], n + 1)


class Receipts(unittest.TestCase):
    def setUp(self):
        self.rows = trial.load(trial.RECEIPTS)

    def test_trial_and_clocks(self):
        result = trial.summarize(self.rows)
        self.assertEqual(result["fastest"], {key: ["deepseek"] for key in ("pr", "pairs", "cost")})
        self.assertEqual(result["total"]["codex"]["total_ms"], 120663)
        self.assertEqual(result["total"]["deepseek"]["total_ms"], 56793)
        qwen = result["total"]["qwen"]
        self.assertEqual(qwen["total_ms"], 102733)
        self.assertEqual(qwen["backend_ms"], 43110)
        self.assertEqual(qwen["open_to_send_ms"], 81960)
        self.assertEqual(qwen["review_ms"], 14448)
        self.assertIsNone(qwen["cost_microusd"])
        self.assertIsNone(result["total"]["codex"]["backend_ms"])
        self.assertEqual(result["total"]["deepseek"]["cost_microusd"], 366)
        self.assertEqual(sum(r["within_120"] for r in result["total"].values()), 4)
        self.assertEqual(sum(r["extra_cases"] for r in result["total"].values()), 2160)

    def test_cannot_change_prompt_even_across_entire_group(self):
        rows = [dict(r, prompt="a" * 64) if r["task"] == "cost" else r for r in self.rows]
        with self.assertRaises(ValueError):
            trial.summarize(rows)

    def test_reject_broken_series_or_time_overlap(self):
        for bad in [self.rows[:-3], self.rows + [self.rows[-1]], self.rows[::-1], [],
                    [dict(r, mode="unknown") for r in self.rows]]:
            with self.subTest(count=len(bad)), self.assertRaises(ValueError):
                trial.summarize(bad)
        for i, change in [(0, dict(backend_ms="50000")), (0, dict(total_ms="1")),
                          (0, dict(tests_ms="9000")), (1, dict(cost_microusd="0")),
                          (2, dict(cost_microusd="")), (1, dict(selected="1")),
                          (1, dict(code_sha256="bad")), (1, dict(mode="deepseek")),
                          (2, dict(to_read_ms="-1")), (0, dict(passed="2"))]:
            with self.subTest(change=change), self.assertRaises(ValueError):
                rows = self.rows.copy()
                rows[i] = dict(rows[i], **change)
                trial.summarize(rows)

    def test_text_output_when_no_codex_answer_passed(self):
        rows = [dict(r, passed="0") if r["mode"] == "codex" else r for r in self.rows]
        with patch.object(trial, "load", return_value=rows), patch.object(sys, "argv", ["summary"]), \
                patch("sys.stdout", new_callable=io.StringIO) as stdout:
            trial.main()
        line = next(s for s in stdout.getvalue().splitlines() if s.startswith("codex"))
        self.assertIn("0/3", line)
        self.assertEqual(line.count("n/a"), 2)

    def test_summary_reacts_to_cost_change(self):
        self.rows[2]["cost_microusd"] = "148"
        self.assertEqual(trial.summarize(self.rows)["total"]["deepseek"]["cost_microusd"], 377)


if __name__ == "__main__":
    unittest.main()
