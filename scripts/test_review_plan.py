"""Acceptance checks for a read-only next step in the public PR queue."""

import copy
import unittest

import oss_prs


def snapshot(numbers=(), *, complete=True, limit=20):
    return dict(open=len(numbers), limit=limit, below_limit=len(numbers) < limit, complete=complete,
                changes_requested=[], conflicts=[], unknown_mergeability=[],
                prs=[dict(number=n, open_threads=0, outdated_open=0, open_thread_urls=[]) for n in numbers])


def item(number, *reasons, urls=()):
    return dict(number=number, reasons=list(reasons), urls=list(urls))


class ReviewPlan(unittest.TestCase):
    def plan(self, report, action, items):
        before = copy.deepcopy(report)
        result = oss_prs.review_plan(report)
        self.assertEqual(report, before)
        self.assertEqual(result, dict(action=action, items=items))
        for row in result["items"]:
            row["urls"].append("local-only")
        self.assertEqual(report, before)

    def test_strict_limit_and_empty_queue(self):
        for size, limit, expected in [(0, 20, "feature_candidate"), (19, 20, "feature_candidate"),
                                      (20, 20, "at_limit"), (21, 20, "at_limit"), (1, 1, "at_limit")]:
            with self.subTest(count=size, limit=limit):
                self.plan(snapshot(range(1, size + 1), limit=limit), expected, [])

    def test_incomplete_beats_size_even_when_no_visible_problems(self):
        self.plan(snapshot(complete=False), "rescan", [])
        self.plan(snapshot([41], complete=False, limit=1), "rescan", [])

    def test_partial_links_still_show_discussions(self):
        report = snapshot([48, 23], complete=False)
        report["prs"][0].update(open_threads=2, outdated_open=2, open_thread_urls=["surviving"])
        report["prs"][1].update(open_threads=1)
        self.plan(report, "rescan", [item(48, "thread", urls=["surviving"]), item(23, "thread")])

    def test_only_unknown_needs_refresh_at_any_limit(self):
        for limit in (1, 20):
            report = snapshot([11, 3], limit=limit)
            report["unknown_mergeability"] = [3, 11]
            self.plan(report, "refresh", [item(11, "unknown"), item(3, "unknown")])

    def test_multiple_reasons_with_stable_global_priority(self):
        report = snapshot([72, 81, 33, 5, 24, 67, 9, 6, 8])
        report["unknown_mergeability"] = [67, 72]
        report["changes_requested"] = [67, 5, 33, 6]
        report["conflicts"] = [5, 8, 24, 81]
        report["prs"][3].update(open_threads=2, outdated_open=2, open_thread_urls=["b", "a"])
        report["prs"][5].update(open_threads=1, open_thread_urls=["c"])
        self.plan(report, "review", [
            item(5, "thread", "changes", "conflict", urls=["b", "a"]),
            item(67, "thread", "changes", "unknown", urls=["c"]),
            item(33, "changes"), item(6, "changes"),
            item(81, "conflict"), item(24, "conflict"), item(8, "conflict"), item(72, "unknown")
        ])

    def test_all_reason_combinations_with_extraneous_fields(self):
        labels = ["thread", "changes", "conflict", "unknown"]
        for mask in range(16):
            for complete in (False, True):
                with self.subTest(mask=mask, complete=complete):
                    report = snapshot([104], complete=complete, limit=1)
                    report.update(open_threads=bool(mask & 1), recently_merged=[dict(number=104)])
                    report["prs"][0].update(open_threads=int(mask & 1), latest_comment="unrelated")
                    if mask & 2:
                        report["changes_requested"] = [104, 104]
                    if mask & 4:
                        report["conflicts"] = [104]
                    if mask & 8:
                        report["unknown_mergeability"] = [104]
                    reasons = [name for i, name in enumerate(labels) if mask & (1 << i)]
                    action = {0: "at_limit", 8: "refresh"}.get(mask, "review")
                    self.plan(report, action if complete else "rescan", [item(104, *reasons)] if mask else [])


if __name__ == "__main__":
    unittest.main()
