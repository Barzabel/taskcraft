"""Offline checks for the GitHub inventory. No git changes or API requests."""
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


if __name__ == "__main__":
    unittest.main()
