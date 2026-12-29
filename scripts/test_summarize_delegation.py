"""Offline checks for dispatch, correction and verification accounting."""

import unittest

import summarize_delegation as trial


class Delegation(unittest.TestCase):
    def setUp(self):
        self.rows = trial.load(trial.RECEIPTS)

    def test_trial(self):
        result = trial.summarize(self.rows)
        total = result["total"]
        self.assertEqual((total["calls"], total["passed"], total["first_pass"]), (10, 5, 2))
        self.assertEqual((total["cost_microusd"], total["edited"]), (1446, 1))
        self.assertEqual((total["input_tokens"], total["output_tokens"]), (9070, 19216))
        self.assertEqual((total["elapsed_ms"], total["cli_ms"], total["review_ms"]),
                         (118293, 122375, 329771))
        self.assertEqual(result["span_ms"], 1037396)
        self.assertEqual(result["other_ms"], 585250)
        self.assertEqual(len(result["by_step"]), 5)

    def test_retries_and_rejected_answers_overlap(self):
        result = trial.summarize(self.rows)
        total = result["total"]
        self.assertEqual((total["retries"], total["retry_microusd"]), (5, 815))
        self.assertEqual((total["rejected"], total["rejected_microusd"]), (5, 749))
        self.assertEqual((total["retry_cli_ms"], total["retry_review_ms"]), (59503, 117188))
        task = result["by_project"]["taskcraft"]
        self.assertEqual((task["cost_microusd"], task["retry_microusd"]), (1082, 620))
        self.assertEqual(result["by_step"]["qwen/polish"]["cost_microusd"], 296)
        self.assertEqual(result["by_model"]["mistralai/mistral-5-nano"]["passed"], 0)

    def test_recomputes_from_rows(self):
        self.rows[0].update(cost_microusd="70", review_end_ms="128117")
        total = trial.summarize(self.rows)["total"]
        self.assertEqual((total["cost_microusd"], total["review_ms"]), (1448, 329774))

    def test_reject_incomplete_or_replayed_series(self):
        for rows in [[], self.rows[:-1], self.rows[1:], self.rows[:3] + self.rows[4:],
                     self.rows[:5] + self.rows[4:], self.rows[::-1]]:
            with self.subTest(count=len(rows)), self.assertRaises(ValueError):
                trial.summarize(rows)

    def test_reject_invalid_ledger_or_clocks(self):
        for change in [dict(attempt="3"), dict(cost_microusd=""), dict(cost_microusd="-1"),
                       dict(dispatch_ms="0"), dict(received_ms="330000"), dict(review_start_ms="1"),
                       dict(review_end_ms="330000"), dict(elapsed_ms="17000"), dict(passed="0"),
                       dict(decision="wrong"), dict(answer_sha256="bad"), dict(model=""),
                       dict(model=None), dict(unknown_column="unexpected"), dict(review_end_ms="346707"),
                       dict(prompt_sha256=self.rows[0]["prompt_sha256"])]:
            with self.subTest(change=change), self.assertRaises(ValueError):
                trial.summarize(self.rows[:3] + [{**self.rows[3], **change}] + self.rows[4:])

    def test_cannot_retry_accepted_or_leave_step_unfinished(self):
        for i, decision, passed in [(2, "accepted", "1"), (1, "format", "0")]:
            rows = self.rows.copy()
            rows[i] = dict(rows[i], decision=decision, passed=passed)
            with self.assertRaises(ValueError):
                trial.summarize(rows)


if __name__ == "__main__":
    unittest.main()
