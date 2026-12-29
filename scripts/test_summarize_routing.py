"""Offline checks for the paired, chronological routing study."""

import unittest
from pathlib import Path

import summarize_routing as routing


class RoutingStudy(unittest.TestCase):
    def setUp(self):
        self.rows = routing.load(Path(__file__).resolve().parents[1] / "docs" / "routing-2026-12-29.csv")

    def test_strategies_count_each_case_once(self):
        result = routing.summarize(self.rows)
        self.assertEqual(set(result["strategies"]), {"balanced", "initial", "mistral", "deepseek", "cost", "speed"})
        self.assertEqual(len(result["choices"]), 24)
        for series in result["strategies"].values():
            self.assertEqual(series["n"], 24)
            self.assertEqual(sum(r["n"] for r in series["by_purpose"].values()), 24)
        spend = result["strategies"]["deepseek"]["microusd"] + result["strategies"]["mistral"]["microusd"]
        self.assertEqual(result["total_microusd"], spend)
        self.assertEqual(result, routing.summarize(list(reversed(self.rows))))

    def test_both_arms_require_same_text_and_distinct_models(self):
        for key in ("arm", "model", "position", "cold"):
            with self.subTest(key=key), self.assertRaises(ValueError):
                routing.summarize([{**self.rows[0], key: self.rows[1][key]}, *self.rows[1:]])
        self.rows[0]["prompt_sha256"] = "0" * 64
        with self.assertRaises(ValueError):
            routing.summarize(self.rows)

    def test_previews_cannot_use_unavailable_observations(self):
        for key in ("verified", "previous_passes", "spent_microusd", "quality_bps", "estimated_ms", "eligible"):
            with self.subTest(key=key), self.assertRaises(ValueError):
                routing.summarize([*self.rows[:-1], {**self.rows[-1], key: "9"}])

    def test_missing_duplicate_or_unpriced_observation_is_an_error(self):
        for rows in (self.rows[:-1], self.rows + self.rows[:1], [{**self.rows[0], "cost_microusd": ""}, *self.rows[1:]]):
            with self.assertRaises(ValueError):
                routing.summarize(rows)

    def test_sensitivity_excludes_pairs_after_validation(self):
        result = routing.summarize(self.rows, exclude={"route-05", "route-08", "route-13"})
        self.assertTrue(all(r["n"] == 21 for r in result["strategies"].values()))
        failed = dict(cost_microusd=42, elapsed_ms=12, cli_ms=13, passed=0)
        self.assertIsNone(routing.totals([failed])["microusd_per_pass"])


if __name__ == "__main__":
    unittest.main()
