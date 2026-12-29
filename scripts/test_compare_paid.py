"""Offline checks for the paid trial. No provider or credentials required."""
import copy
import json
import os
import tempfile
import unittest
from decimal import Decimal
from pathlib import Path
from unittest.mock import Mock

import compare_paid as trial
from compare_models import Board


def fixture():
    return dict(id="qwen1", question="Return one.", excerpt="f(){__TASKCRAFT_EDIT__}",
                note="Only one valid output.", scenarios=["first", "second", "third"],
                good="return 1", bad="return 0", defect="B")


def reply(answer="OK"):
    return dict(model=trial.MODELS[0], usage=dict(prompt_tokens=21, completion_tokens=5,
                cost=Decimal("0.000002001")), choices=[
                    dict(finish_reason="stop", message=dict(content=answer))])


class PaidTrial(unittest.TestCase):
    def setUp(self):
        self.plan = trial.schedule([fixture()])
        self.job = self.plan[0]

    def test_paired_prompts_and_order(self):
        cases = [dict(fixture(), id=f"c{i}") for i in range(9)]
        rows = trial.schedule(cases)
        self.assertEqual(len(rows), 243)
        self.assertEqual(rows, trial.schedule(cases))
        for mode in ("implementation", "good", "bad"):
            phase = [row for row in rows if row["phase"] == mode]
            for i in range(0, 81, 9):
                block = phase[i:i+9]
                self.assertEqual(len({trial.prompt(j) for j in block}), 1)
                self.assertEqual({(j["model"], j["effort"]) for j in block},
                                 set(trial.PROFILES))
                self.assertNotIn("defect", trial.prompt(block[0]))
        self.assertNotIn("return 1", trial.prompt(self.job))
        self.assertTrue(all(":free" not in j["model"] for j in rows))
        self.assertEqual(len({j["event_id"] for j in rows}), len(rows))

    def test_digest_binds_cases_route_and_price(self):
        before = trial.digest(self.plan)
        for key, value in (("model", "other"), ("effort", "high")):
            jobs = copy.deepcopy(self.plan)
            jobs[0][key] = value
            self.assertNotEqual(before, trial.digest(jobs))
        self.assertNotEqual(before, trial.digest(trial.schedule([dict(fixture(), good="1")])))
        with unittest.mock.patch.object(trial, "LIMIT", 5500):
            self.assertNotEqual(before, trial.digest(self.plan))

    def test_payload_and_catalog(self):
        body = trial.payload(self.job)
        self.assertFalse(body["provider"]["allow_fallbacks"])
        self.assertEqual(body["provider"]["max_price"]["request"], 0)
        self.assertEqual(body["max_tokens"], 1536)
        self.assertEqual(len(body["messages"]), 1)
        for model in ("auto", "openrouter/free", "other/paid", "test/fake:free"):
            with self.assertRaises(ValueError):
                trial.payload(dict(self.job, model=model))
        row = dict(id=trial.MODELS[0], architecture=dict(output_modalities=["text"]),
                   pricing=dict(prompt="0.00000002", completion="0.0000001"),
                   reasoning=dict(supported_efforts=["low", "none"]),
                   supported_parameters=["reasoning", "max_tokens"])
        trial.verify(row, row["id"], "low")
        for bad in (dict(completion="0"), dict(prompt="-1"), dict(prompt="0.00001"),
                    dict(request="0.01"), dict(prompt="NaN"), dict(extra=[1])):
            altered = dict(row, pricing={**row["pricing"], **bad})
            with self.assertRaises(ValueError):
                trial.verify(altered, row["id"], "low")
        with self.assertRaises(ValueError):
            trial.verify(row, row["id"], "high")

    def test_no_secrets_or_invalid_cases(self):
        for changed in (dict(id="../test"), dict(question="gsk_" + "z" * 36),
                        dict(note="C:/Users/me/file"), dict(excerpt="oops"),
                        dict(scenarios=["only"]), dict(defect="OK"), dict(bad="return 1"),
                        dict(good="a" * 9000)):
            with self.assertRaises(ValueError):
                trial.schedule([dict(fixture(), **changed)])
        with self.assertRaises(ValueError):
            trial.schedule([fixture(), fixture()])

    def test_receipt_identity_and_rounding(self):
        row = trial.decode(reply("return 1"), self.job)
        self.assertEqual(row["outcome"], "received")
        self.assertEqual(row["cost_microusd"], 3)
        self.assertEqual(row["cost_usd"], "0.000002001")
        for cost in (False, None, "NaN", "1e210", "-1"):
            r = reply()
            r["usage"]["cost"] = cost
            with self.assertRaises(ValueError):
                trial.decode(r, self.job)
        for kind in ("different", "length", "tool", "error"):
            r = reply()
            if kind == "different":
                r["model"] = "other"
            elif kind == "length":
                r["choices"][0]["finish_reason"] = "length"
            elif kind == "tool":
                r["choices"][0]["message"]["tool_calls"] = [{}]
            else:
                r["error"] = {"code": 500}
            result = trial.decode(r, self.job)
            self.assertEqual(result["cost_microusd"], 3)
            self.assertNotEqual(result["outcome"], "received")
            self.assertFalse(result.get("answer"))

    def test_witness_and_strict_review(self):
        for phase, correct, wrong in (("bad", "B", "A"), ("good", "OK", "B")):
            job = next(j for j in self.plan if j["phase"] == phase
                       and j["model"] == trial.MODELS[0])
            self.assertEqual(trial.decode(reply(correct), job)["outcome"], "pass")
            self.assertEqual(trial.decode(reply(wrong), job)["outcome"], "wrong")
            self.assertEqual(trial.decode(reply(correct + " because"), job)["outcome"], "format")

    def test_repeated_and_clarified_tasks_are_paired_without_answers(self):
        old = [fixture(), dict(fixture(), id="qwen2")]
        new = [dict(t, question="Extra context. " + t["question"]) for t in old]
        plan = trial.paired(old, new)
        self.assertEqual(len(plan), 36)
        for i in range(0, len(plan), 2):
            first, second = plan[i:i+2]
            self.assertEqual(first["model"], second["model"])
            self.assertEqual(first["effort"], second["effort"])
            self.assertEqual(first["case"], second["case"])
            self.assertEqual({first["variant"], second["variant"]}, {"again", "explicit"})
            self.assertNotEqual(trial.prompt(first), trial.prompt(second))
            self.assertNotIn("return 1", trial.prompt(second))
        for profile in trial.PROFILES:
            pair = [j for j in plan if (j["model"], j["effort"]) == profile]
            self.assertEqual(len(pair), 4)
            self.assertNotEqual(pair[0]["variant"], pair[2]["variant"])
        for bad in (new[:1], new[::-1], old, [dict(new[0], defect="A"), new[1]]):
            with self.assertRaises(ValueError):
                trial.paired(old, bad)

    def test_limit_cannot_be_increased_or_changed_after_preview(self):
        for limit in (2999, 200001, -1):
            with self.assertRaises(ValueError):
                trial.digest(self.plan, limit)
        self.assertNotEqual(trial.digest(self.plan), trial.digest(self.plan, 10_000))

    def test_limit_pairs_only_from_charged_short_completions(self):
        rows = [dict(j, status="length", cost_microusd=9) for j in self.plan]
        rows[1]["status"] = "ok"
        rows[4]["status"] = "http_429"
        paired = trial.length_pairs([fixture()], rows)
        self.assertEqual(len(paired), 14)
        for i in range(0, len(paired), 2):
            a, b = paired[i:i+2]
            self.assertEqual(a["model"], b["model"])
            self.assertEqual(a["effort"], b["effort"])
            self.assertEqual(trial.prompt(a), trial.prompt(b))
            self.assertEqual({trial.payload(j)["max_tokens"] for j in (a, b)}, {1536, 3072})
        for bad in (rows[:-1], list(reversed(rows)),
                    [dict(rows[0], cost_microusd=None), *rows[1:]]):
            with self.assertRaises(ValueError):
                trial.length_pairs([fixture()], bad)
        with self.assertRaises(ValueError):
            trial.payload(dict(paired[0], max_tokens=12345))

    def test_open_review_has_no_supplied_choices_or_answers(self):
        models = [trial.MODELS[0], trial.MODELS[5]]
        plan = trial.open_review([fixture()], models)
        self.assertEqual(len(plan), 4)
        self.assertEqual({(item["phase"], item["model"]) for item in plan},
                         {(kind, m) for m in models for kind in ("good", "bad")})
        for item in plan:
            self.assertNotIn("A. first", trial.prompt(item))
            self.assertNotIn("Only one valid output", trial.prompt(item))
            self.assertIn(item["task"][item["phase"]], trial.prompt(item))
            self.assertEqual(item["effort"], "low")
        job = next(item for item in plan if item["model"] == models[0] and item["phase"] == "bad")
        self.assertEqual(trial.decode(reply("BUG wrong value"), job)["outcome"], "received")
        for bad in ([models[0]], models[:1] * 2, ["anything/free", models[0]]):
            with self.assertRaises(ValueError):
                trial.open_review([fixture()], bad)

    def test_missing_receipt_breaker(self):
        with tempfile.TemporaryDirectory() as tmp:
            board = Mock()
            sender = Mock(side_effect=TimeoutError)
            with self.assertRaises(RuntimeError):
                trial.execute(board, self.plan, sender, Path(tmp) / "rows")
            self.assertEqual(sender.call_count, 3)
            board.settle.assert_not_called()

    def test_no_call_after_refused_reservation(self):
        with tempfile.TemporaryDirectory() as tmp:
            board, sender = Mock(), Mock()
            board.reserve.side_effect = RuntimeError("limit")
            with self.assertRaises(RuntimeError):
                trial.execute(board, [self.job], sender, Path(tmp) / "rows")
            sender.assert_not_called()

    def test_missing_receipt_holds_reservation_and_never_replays(self):
        with tempfile.TemporaryDirectory() as tmp:
            board = Mock()
            sender = Mock(side_effect=TimeoutError)
            out = Path(tmp) / "rows"
            trial.execute(board, [self.job], sender, out)
            self.assertEqual(sender.call_count, 1)
            board.settle.assert_not_called()
            self.assertIsNone(json.loads(out.read_text())["cost_microusd"])
            with self.assertRaises(FileExistsError):
                trial.execute(board, [self.job], sender, out)
            self.assertEqual(sender.call_count, 1)

    @unittest.skipUnless(os.getenv("TASKCRAFT_TEST_EXE"), "set TASKCRAFT_TEST_EXE")
    def test_real_board(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            board = Board(os.environ["TASKCRAFT_TEST_EXE"], root, [trial.MODELS[0]])
            board.run("agent", "budget", "bench", "--limit-microusd", "6100")
            jobs = [j for j in self.plan if j["model"] == trial.MODELS[0]][:3]
            sender = Mock(side_effect=[TimeoutError(), reply("ok"), reply("B")])
            trial.execute(board, jobs, sender, root / "log")
            budget = json.loads(board.run("agent", "budget", "bench"))
            self.assertEqual(budget["pending_calls"], 1)
            self.assertEqual(budget["reserved_microusd"], 3000)
            self.assertEqual(budget["known_microusd"], 6)
            self.assertEqual(sender.call_count, 3)


if __name__ == "__main__":
    unittest.main()
