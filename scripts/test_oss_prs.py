"""Offline checks for the GitHub inventory. No git changes or API requests."""
import io
import json
import subprocess
import sys
import unittest
from unittest.mock import patch

import oss_prs


def row(n=3):
    return dict(number=n, headRefOid="a" * 40, mergeable="MERGEABLE",
                reviewDecision="REVIEW_REQUIRED", updatedAt="2026-12-27T00:00:00Z",
                reviewThreads={"totalCount": 0, "nodes": []},
                reviews={"nodes": []}, comments={"nodes": []})


def source(count):
    return {"repository": {"isPrivate": False},
            "active": {"issueCount": count, "nodes": [row(i+1) for i in range(count)]},
            "merged": {"nodes": []}}


class Inventory(unittest.TestCase):
    def test_limit_is_strict_and_counts_all_prs(self):
        for size in [0, 19, 20, 21]:
            r = oss_prs.inventory(source(size), 20)
            self.assertEqual(r["open"], size)
            self.assertEqual(r["below_limit"], size < 20)
            self.assertEqual(r["complete"], True)

    def test_incomplete_or_private_input_cannot_clear_the_queue(self):
        data = source(1)
        data["repository"]["isPrivate"] = True
        with self.assertRaises(ValueError):
            oss_prs.inventory(data, 20)
        data = source(1)
        data["active"]["nodes"][0]["reviewThreads"]["totalCount"] = 120
        self.assertFalse(oss_prs.inventory(data, 20)["complete"])
        data = source(1)
        data["active"]["nodes"].clear()
        self.assertFalse(oss_prs.inventory(data, 20)["complete"])

    def test_keep_old_open_threads_and_separate_stale_requests_from_conflicts(self):
        data = source(3)
        a,b,c = data["active"]["nodes"]
        a["reviewThreads"] = {"totalCount": 2, "nodes": [
            {"isResolved": True, "isOutdated": False},
            {"isResolved": False, "isOutdated": True}]}
        b.update(mergeable="CONFLICTING")
        c["reviewDecision"] = "CHANGES_REQUESTED"
        c["reviews"]["nodes"] = [{"state": "COMMENTED", "commit": {"oid":"a"*40},
                                  "bodyText": "excluded", "url":"review"}]
        c["comments"]["nodes"] = [{"url":"comment","bodyText":"excluded"}]
        r = oss_prs.inventory(data,20)
        self.assertEqual(r["open_threads"],1)
        self.assertEqual(r["conflicts"],[2])
        self.assertEqual(r["changes_requested"],[3])
        self.assertEqual(r["prs"][2]["latest_review"],"review")
        self.assertEqual(r["prs"][2]["latest_comment"],"comment")
        self.assertNotIn("excluded",str(r))

    def test_reject_search_operators_before_running_gh(self):
        with patch.object(oss_prs.subprocess, "run") as call:
            with self.assertRaises(ValueError):
                oss_prs.fetch("repo/one is:private")
            call.assert_not_called()


class ReviewLinks(unittest.TestCase):
    @staticmethod
    def thread(key, resolved=False, outdated=False):
        return dict(id=key, isResolved=resolved, isOutdated=outdated)

    @staticmethod
    def details(key, url):
        return dict(id=key, isResolved=False,
                    comments=dict(nodes=[dict(url=url, body="private reviewer text")]))

    def queue(self, *groups):
        result = source(len(groups))
        for pr, group in zip(result["active"]["nodes"], groups):
            pr["reviewThreads"] = dict(nodes=group, totalCount=len(group))
        return result

    def run_queue(self, data, replies, error=None):
        def answer(body):
            return subprocess.CompletedProcess([], 0, stdout=json.dumps(body))
        answers = [answer({"data": data})] + [answer(doc) for doc in replies]
        with patch.object(oss_prs.subprocess, "run", side_effect=answers) as call, \
                patch.object(sys, "argv", ["oss_prs.py", "owner/project"]), \
                patch("sys.stdout", new_callable=io.StringIO) as stdout:
            if error:
                with self.assertRaisesRegex(SystemExit, error):
                    oss_prs.main()
            else:
                oss_prs.main()
        requests = [json.loads(c.kwargs["input"]) for c in call.call_args_list]
        self.assertTrue(all(c.args[0] == ["gh", "api", "graphql", "--input", "-"]
                            for c in call.call_args_list))
        return (json.loads(stdout.getvalue()) if stdout.getvalue() else None), requests

    def test_links_follow_their_threads_across_prs(self):
        data = self.queue([self.thread("a"), self.thread("skip", True), self.thread("old", outdated=True)],
                          [self.thread("b")])
        data["active"]["nodes"][0]["comments"]["nodes"] = [{"url": "unrelated"}]
        links = {k: "https://github.com/owner/project/pull/" + n + "#discussion_r" + i
                 for k, n, i in [("a", "1", "123"), ("old", "1", "124"), ("b", "2", "333")]}
        reply = [self.details(k, links[k]) for k in ("b", "old", "a")]
        report, requests = self.run_queue(data, [{"data": {"nodes": reply}}])
        self.assertEqual(len(requests), 2)
        self.assertEqual(set(requests[1]["variables"]["ids"]), set(links))
        self.assertNotIn("body", str(requests))
        self.assertNotIn("private reviewer text", str(report))
        self.assertEqual(report["open_threads"], 3)
        first, second = report["prs"]
        self.assertEqual(first["open_thread_urls"], [links["a"], links["old"]])
        self.assertEqual(first["outdated_open"], 1)
        self.assertEqual(first["latest_comment"], "unrelated")
        self.assertEqual(second["open_thread_urls"], [links["b"]])

    def test_incomplete_plan_keeps_a_thread_without_a_link(self):
        report, _ = self.run_queue(self.queue([self.thread("lost")]),
                                   [{"data": {"nodes": []}}], "Incomplete")
        self.assertEqual(report["review_plan"], {"action": "rescan", "items": [
            {"number": 1, "reasons": ["thread"], "urls": []}
        ]})

    def test_review_plan_includes_status_without_extra_requests(self):
        data = self.queue([], [self.thread("current")])
        data["active"]["nodes"][0].update(mergeable="UNKNOWN")
        data["active"]["nodes"][1].update(reviewDecision="CHANGES_REQUESTED")
        report, requests = self.run_queue(data, [{"data": {"nodes": [self.details("current", "url")]}}])
        self.assertEqual(len(requests), 2)
        self.assertEqual(report["review_plan"], {"action": "review", "items": [
            {"number": 2, "reasons": ["thread", "changes"], "urls": ["url"]},
            {"number": 1, "reasons": ["unknown"], "urls": []}
        ]})

    def test_clean_report_can_suggest_a_feature_only_under_limit(self):
        for size, action in [(19, "feature_candidate"), (20, "at_limit")]:
            with self.subTest(count=size):
                report, requests = self.run_queue(source(size), [])
                self.assertEqual(len(requests), 1)
                self.assertEqual(report["review_plan"], {"action": action, "items": []})

    def test_no_followup_without_unresolved_threads(self):
        report, requests = self.run_queue(self.queue([self.thread("done", True)]), [])
        self.assertEqual(report["prs"][0]["open_thread_urls"], [])
        self.assertEqual(len(requests), 1)
        self.assertNotIn("comments(first:1)", "".join(requests[0]["query"].split()))

    def test_missing_or_changed_threads_keep_counts_but_mark_incomplete(self):
        for nodes in ([], [None], [self.details("not-it", "unrelated")],
                      [dict(id="a", comments=dict(nodes=[dict(url="unchecked")]))],
                      [dict(id="a", isResolved=False, comments=dict(nodes=[]))],
                      [dict(self.details("a", "link"), isResolved=True)]):
            with self.subTest(nodes=nodes):
                data = self.queue([self.thread("a")])
                report, _ = self.run_queue(data, [{"data": {"nodes": nodes}}], "Incomplete")
                self.assertFalse(report["complete"])
                self.assertEqual(report["open_threads"], 1)
                self.assertEqual(report["prs"][0]["open_thread_urls"], [])

    def test_batched_query_does_not_repeat_the_initial_scan(self):
        keys = [f"thread-{i}" for i in range(101)]
        data = self.queue([self.thread(k) for k in keys[:100]], [self.thread(keys[-1])])
        responses = [{"data": {"nodes": [self.details(k, "url-" + k) for k in group]}}
                     for group in (keys[:100], keys[100:])]
        report, requests = self.run_queue(data, responses)
        self.assertEqual([len(r["variables"]["ids"]) for r in requests[1:]], [100, 1])
        self.assertEqual(report["prs"][1]["open_thread_urls"], ["url-thread-100"])

    def test_out_of_batch_result_cannot_replace_the_final_state(self):
        keys = [f"thread-{i}" for i in range(101)]
        data = self.queue([self.thread(k) for k in keys[:100]], [self.thread(keys[-1])])
        first = [self.details(k, "url-" + k) for k in keys]
        closed = dict(first[-1], isResolved=True)
        replies = [{"data": {"nodes": first}}, {"data": {"nodes": [closed]}}]
        report, _ = self.run_queue(data, replies, "Incomplete")
        self.assertFalse(report["complete"])
        self.assertEqual(len(report["prs"][0]["open_thread_urls"]), 100)
        self.assertEqual(report["prs"][1]["open_thread_urls"], [])

    def test_lookup_error_does_not_publish_a_complete_report(self):
        data = self.queue([self.thread("a")])
        report, _ = self.run_queue(data, [{"errors": [{"message": "failure"}]}], "Cannot read")
        self.assertIsNone(report)


if __name__ == "__main__":
    unittest.main()
