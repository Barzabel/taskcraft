"""Small offline checks for the aggregate-only report audit."""
import json
import unittest

from audit_manager_reports import facts, references
from plan_review_fixture import workspace


class EvidenceAudit(unittest.TestCase):
    def test_completion_text_checks_and_acceptance_are_distinct(self):
        with workspace() as root:
            data = root / "tasks.json"
            record = dict(tasks=[
                dict(id=1, status="completed", result="  ", human_accepted=True),
                dict(id=2, status="completed", result="cargo test failed", workflow={"attempts": []}),
                dict(id=3, status="pending", result="cargo test passed"),
                dict(id=4, status="deleted", human_accepted=True),
            ], work=dict(assignments={"2": [{"number": 1}]}))
            data.write_text(json.dumps(record))
            content, cards, summary = facts(data)
            self.assertEqual(content, data.read_bytes())
            self.assertEqual([1, 2], [c["id"] for c in cards])
            self.assertEqual(summary, dict(completed=2, human_accepted=1, with_result=1,
                                           accepted_without_result=1, with_command_mention=1,
                                           with_workflow=1, with_attempts=1))

    def test_labels_need_one_match_and_paths_are_only_names(self):
        reports = [
            {"result": "src/lib.rs, docs/no.md. commit 1111111"},
            {"result": "scripts\\test.py. Коммит: 2222222"},
            {"result": "3333333 без метки, SHA abcdef0"},
        ]
        index = {"scripts/test.py", "src/lib.rs"}
        commits = ["1" * 40, "2" * 40, "2222222" + "0" * 33, "3" * 40]
        summary = references(reports, index, commits)
        self.assertEqual(summary, dict(with_path=2, with_all_paths_at_head=1,
                                       with_labeled_revision=3, distinct_labels=3,
                                       unique_matches_in_history=1, with_matching_revision=1))


if __name__ == "__main__":
    unittest.main()
