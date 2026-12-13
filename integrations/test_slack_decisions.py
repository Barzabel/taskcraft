import tempfile
import unittest
import uuid
from pathlib import Path
from unittest.mock import Mock

from slack_decisions import Bridge


class SlackDecisionTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.state = Path(directory.name) / "bridge.sqlite"
        self.bridge = self.connect()
        self.web = Mock()
        self.web.chat_postMessage.return_value = {"ts": "123.4"}
        self.post = Mock()
        self.q = dict(
            id=str(uuid.uuid4()),
            task=1,
            question="Publish?",
            assignee="Ed",
            choices=["Now", "Later"],
            answer=None,
        )
        self.board = {"tasks": [{"id": 1, "subject": "Article"}], "decisions": [self.q]}

    def connect(self, user="U1"):
        return Bridge(self.state, "p", "T1", "C1", {"Ed": user})

    def sync(self):
        self.bridge.sync(self.board, self.post, self.web)

    def choose(self, user="U1", channel="C1", ts="123.4"):
        self.bridge.interaction(
            {
                "type": "block_actions",
                "team": {"id": "T1"},
                "user": {"id": user},
                "channel": {"id": channel},
                "message": {"ts": ts},
                "actions": [
                    {
                        "block_id": self.q["id"],
                        "action_id": "tc_choose",
                        "selected_option": {"value": "1"},
                    }
                ],
            },
            self.web,
        )

    def test_choice_validates_routing_and_survives_restart(self):
        self.sync()
        self.choose(user="U2")
        self.choose(channel="C2")
        self.choose(ts="other")
        self.assertIsNone(self.bridge.row(self.q["id"])[4])
        self.choose()
        self.choose()
        self.bridge = self.connect()
        self.sync()
        self.post.assert_called_once_with(
            {
                "action": "answer",
                "decision": self.q["id"],
                "actor": "Ed",
                "text": "Later",
                "channel": "slack",
            }
        )
        self.q["answer"] = {"actor": "Ed", "text": "Later"}
        self.sync()
        self.sync()
        self.web.chat_update.assert_called_once()
        self.web.chat_postMessage.assert_called_once()

    def test_reassignment_and_free_text_modal(self):
        self.q["choices"] = []
        self.sync()
        self.bridge.record(self.q["id"], "U1", "Old")
        self.bridge = self.connect(user="U2")
        self.sync()
        self.post.assert_not_called()
        self.bridge.interaction(
            {
                "type": "block_actions",
                "team": {"id": "T1"},
                "user": {"id": "U2"},
                "channel": {"id": "C1"},
                "message": {"ts": "123.4"},
                "trigger_id": "trigger",
                "actions": [{"block_id": self.q["id"], "action_id": "tc_write"}],
            },
            self.web,
        )
        view = self.web.views_open.call_args.kwargs["view"]
        view["state"] = {"values": {"answer": {"text": {"value": "Ready"}}}}
        for user in ["U1", "U2"]:
            self.bridge.interaction(
                {
                    "type": "view_submission",
                    "team": {"id": "T1"},
                    "user": {"id": user},
                    "view": view,
                },
                self.web,
            )
            self.assertEqual(
                self.bridge.row(self.q["id"])[4], None if user == "U1" else "Ready"
            )

    def test_missing_closed_message_does_not_starve_next_question(self):
        self.sync()
        error = Exception("deleted")
        error.response = {"error": "message_not_found"}
        self.web.chat_update.side_effect = error
        self.q["cancelled_at"] = 123
        other = {**self.q, "id": str(uuid.uuid4()), "cancelled_at": None}
        self.board["decisions"].append(other)
        self.sync()
        self.assertTrue(self.bridge.row(self.q["id"])[5])
        self.assertEqual(self.web.chat_postMessage.call_count, 2)
