"""The offline scorer must account for every attempt, including bad transport."""
import decimal
import unittest

import summarize_paid as score


def row(role, label="", check="pass", form="raw", model="model/a"):
    return dict(model=model, effort="low", case="one", phase=role, variant="main",
                event_id=f"{model}-{role}", prompt_sha256=role, check=check, form=form,
                expected={"good": "OK", "bad": "B"}.get(role, ""), label=label,
                status="ok", duration_ms="55", cost_microusd="1", cost_usd="0.0000008")


class Offline(unittest.TestCase):
    def test_literal_and_first_line(self):
        for text, value in [("OK", "OK"), ("**B**\n\nОбъяснение", "B"),
                            ("A\nОбъяснение", "A"), ("OK, but C", ""), ("В", ""),
                            ("ОК", ""), ("BAC", ""), ("**B", ""), ("A or B", "")]:
            self.assertEqual(score.first_label(text), value, text)

    def test_metrics_and_bad_inputs(self):
        cells = [row("implementation", form="fence"), row("bad", "B", "format", "format"),
                 row("good", "A", "wrong")]
        summary = score.summarize(cells)[0]
        self.assertEqual((summary["code"], summary["direct"]), (1, 0))
        self.assertEqual((summary["strict"], summary["leading"]), (0, 1))
        self.assertEqual((summary["detected"], summary["false_alarms"]), (1, 1))
        self.assertEqual(summary["micro"], 3)
        self.assertEqual(decimal.Decimal(summary["usd"]), decimal.Decimal("0.0000024"))
        for bad in (cells[:-1], cells + [cells[1]], cells + [dict(cells[0], model="model/b")],
                    [dict(cells[0], cost_microusd="0"), *cells[1:]],
                    [cells[0], cells[1], dict(cells[2], check="pass")]):
            with self.assertRaises(ValueError):
                score.summarize(bad)

    def test_missing_cost_is_not_free(self):
        cells = [dict(row("implementation"), status="http_429", check="http_429",
                      cost_usd="", cost_microusd=""), row("bad", "B"), row("good", "OK")]
        out = score.summarize(cells)[0]
        self.assertIsNone(out["micro"])
        self.assertIsNone(out["usd"])
        self.assertEqual(out["strict"], 2)
        self.assertEqual(out["code"], 0)

    def test_balanced_pairs(self):
        base = row("implementation")
        second = dict(base, variant="explicit", event_id="e2")
        first = dict(base, variant="again", check="fail")
        with self.assertRaises(ValueError):
            score.summarize([first])
        result = score.summarize([first, second])
        self.assertEqual({r["variant"]: r["code"] for r in result},
                         {"again": 0, "explicit": 1})

    def test_limit_replays_match_each_original_and_only_that_original(self):
        a = dict(row("implementation"), variant="1536", original="paid-001")
        b = dict(a, variant="3072", event_id="more", status="length", check="length")
        c = dict(a, original="paid-002", model="model/b", event_id="a2", case="two")
        d = dict(c, variant="3072", event_id="b2")
        out = score.summarize([a, b, d, c])
        self.assertEqual([(g["variant"], g["code"], g["calls"]) for g in out],
                         [("1536", 2, 2), ("3072", 1, 2)])
        for cells in ([a], [b, a, a], [a, dict(b, original="")], [a, dict(b, model="model/b")],
                      [a, dict(b, prompt_sha256="changed")], [a, dict(b, event_id=a["event_id"])],
                      [a, dict(b, variant="again")], [a, b, dict(a, event_id="other"), d],
                      [a, b, dict(a, original="paid-003", event_id="3"),
                       dict(b, original="paid-003", event_id="4")]):
            with self.assertRaises(ValueError):
                score.summarize(cells)

    def test_open_review_preserves_manual_checks_and_accounting(self):
        good = dict(row("good", "OK"), variant="open")
        bad = dict(row("bad", "BUG"), variant="open", check="wrong")
        for r in (good, bad):
            del r["expected"], r["form"]
        other = [dict(r, model="model/b", event_id=r["event_id"] + "2", check="pass")
                 for r in (good, bad)]
        out = score.summarize([good, bad, *other])
        self.assertEqual([(g["verified"], g["pairs"], g["micro"]) for g in out],
                         [(1, 0, 2), (2, 1, 2)])
        for cells in ([good, bad], [good, bad, other[1]],
                      [good, bad, dict(other[0], label="BUG"), other[1]],
                      [good, bad, other[0], dict(other[1], prompt_sha256="changed")],
                      [good, bad, other[0], dict(other[1], cost_microusd="0")],
                      [good, bad, other[0], dict(other[1], effort="none")]):
            with self.assertRaises(ValueError):
                score.summarize(cells)

    def test_expected_and_prompt_identity(self):
        one = [row("implementation"), row("bad", "B"), row("good", "OK")]
        two = [dict(r, model="model/b", event_id="second-" + r["event_id"]) for r in one]
        self.assertEqual(len(score.summarize(one + two)), 2)
        for key in ["case", "prompt_sha256", "expected"]:
            broken = [dict(r) for r in two]
            broken[1][key] = "changed"
            with self.assertRaises(ValueError):
                score.summarize(one + broken)


if __name__ == "__main__":
    unittest.main()
