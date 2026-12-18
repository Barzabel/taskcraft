"""Offline Telegram delivery and confirmation tests, no bot credentials."""

from contextlib import closing
from io import BytesIO
import json
from pathlib import Path
import sqlite3
import tempfile
import unittest
from unittest.mock import Mock, patch

from telegram_decisions import Board, Bridge, TTL, Unavailable, main, users_from


USER, BOT = 1001, 3001
ACTOR = "Reviewer"


class Chat:
    def __init__(self):
        self.sent = []
        self.callbacks = []
        self.inbox = []
        self.serial = 0
        self.offset = 0

    def __call__(self, method, **payload):
        if method == "getUpdates":
            self.offset = payload["offset"]
            assert payload["allowed_updates"] == ["message", "callback_query"]
            self.inbox = [row for row in self.inbox if row["update_id"] >= self.offset]
            return list(self.inbox)
        if method == "answerCallbackQuery":
            self.callbacks.append(payload["callback_query_id"])
            return True
        assert method == "sendMessage" and payload["chat_id"] == USER
        assert payload["link_preview_options"]["is_disabled"] and payload["protect_content"]
        assert "parse_mode" not in payload and len(payload["text"].encode("utf-16-le")) <= 8192
        assert all(
            1 <= len(btn["callback_data"].encode()) <= 64
            for row in payload.get("reply_markup", {}).get("inline_keyboard", [])
            for btn in row
        )
        index = len(self.sent) + 1
        message = dict(
            payload, message_id=index, chat={"id": USER, "type": "private"}, **{"from": {"id": BOT}}
        )
        self.sent.append(message)
        return message

    def event(self, key, body):
        self.serial += 1
        return {"update_id": self.serial, key: body}

    def say(self, text="/questions", reply=None, user=USER, chat=USER, kind="private"):
        return self.event(
            "message",
            {
                "from": {"id": user, "is_bot": False},
                "chat": {"id": chat, "type": kind},
                "text": text,
                "reply_to_message": reply,
            },
        )

    def click(self, row=0, col=0, source=None, user=USER):
        source = source or self.sent[-1]
        button = source["reply_markup"]["inline_keyboard"][row][col]
        return self.event(
            "callback_query",
            {
                "id": str(self.serial + 1),
                "from": {"id": user, "is_bot": False},
                "message": source,
                "data": button["callback_data"],
            },
        )


class FakeBoard:
    project, port = "demo", 7878

    def __init__(self, count=1):
        self.reads, self.writes = 0, []
        self.rows = [
            dict(
                id=str(i),
                task=1,
                question=f"Check {i}?",
                choices=["Yes", "No"],
                assignee=ACTOR,
                asked_at=1,
                answer=None,
            )
            for i in range(count)
        ]

    def __call__(self, body=None):
        if body:
            self.writes.append(body)
        self.reads += 1
        return dict(tasks=[dict(id=1, status="review")], decisions=self.rows)


class Delivery(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name) / "state.sqlite"
        self.chat = Chat()
        self.board = FakeBoard()
        self.start()

    def start(self, bot=BOT, actor=ACTOR):
        self.bridge = Bridge(self.path, self.board, self.chat, bot, {USER: actor})
        self.handle = self.bridge.process

    def preview(self):
        self.handle(self.chat.say())
        self.handle(self.chat.click())
        self.handle(self.chat.click())
        self.assertFalse(self.board.writes)

    def test_private_chat_origin_and_untrusted_callback(self):
        for event in [
            self.chat.say(user=88),
            self.chat.say(chat=88),
            self.chat.say(kind="group"),
            self.chat.say(user=True),
            self.chat.say(kind="supergroup"),
        ]:
            self.handle(event)
        self.assertEqual((self.board.reads, self.chat.sent), (0, []))
        self.preview()
        preview = self.chat.sent[-1]
        for field, value in (
            ("from", {"id": 11}),
            ("message_id", 343),
            ("chat", {"id": USER, "type": "group"}),
        ):
            self.handle(self.chat.click(source={**preview, field: value}))
        self.handle(self.chat.click(user=11, source=preview))
        forged = self.chat.click(source=preview)
        forged["callback_query"]["data"] = "other:ok"
        self.handle(forged)
        self.assertFalse(self.board.writes)
        self.assertGreaterEqual(len(self.chat.callbacks), 7)

    def test_scope_and_changed_assignment(self):
        self.preview()
        self.assertRaises(ValueError, self.start, bot=BOT + 1)
        self.board.project = "other"
        self.assertRaises(ValueError, self.start)
        self.board.project = "demo"
        self.start(actor="Other")
        self.handle(self.chat.click())
        self.assertFalse(self.board.writes)
        self.assertNotIn("Check", self.chat.sent[-1]["text"])

    def test_choice_is_bound_to_question_content_and_cancellation(self):
        for field, value in [
            ("choices", ["X"]),
            ("question", "Changed"),
            ("cancelled_at", 123),
            ("assignee", "Other"),
            ("answer", {"text": "No"}),
        ]:
            self.board = FakeBoard()
            self.start()
            self.preview()
            self.board.rows[0][field] = value
            self.handle(self.chat.click())
            self.assertFalse(self.board.writes)

    def test_expired_and_cancelled_confirmations(self):
        with patch("telegram_decisions.time.time", return_value=100):
            self.preview()
        with patch("telegram_decisions.time.time", return_value=100 + TTL):
            self.handle(self.chat.click())
        self.preview()
        old = self.chat.sent[-1]
        self.handle(self.chat.click(col=1))
        self.handle(self.chat.click(source=old))
        self.assertFalse(self.board.writes)

    def test_long_questions_choices_and_pages(self):
        self.board = FakeBoard(7)
        self.board.rows[6]["choices"] = [str(i) + "X" * 190 for i in range(12)]
        self.board.rows[6]["question"] = "🌿" * 4000
        self.start()
        self.handle(self.chat.say())
        self.handle(self.chat.click(-1))
        self.handle(self.chat.click(1))
        self.handle(self.chat.click(11))
        self.assertFalse(self.board.writes)
        self.handle(self.chat.click())
        self.assertEqual(self.board.writes[0]["decision"], "6")
        self.assertEqual(self.board.writes[0]["text"], "11" + "X" * 190)

    def test_reply_requires_an_exact_prompt_and_explicit_confirmation(self):
        self.board.rows[0]["choices"] = []
        self.handle(self.chat.say())
        self.handle(self.chat.click())
        prompt = self.chat.sent[-1]
        self.assertTrue(prompt["reply_markup"]["force_reply"])
        self.handle(self.chat.say("Hi"))
        self.handle(self.chat.say("Hi", reply={**prompt, "message_id": 999}))
        self.handle(self.chat.say("X" * 4001, reply=prompt))
        self.assertFalse(self.board.writes)
        self.handle(self.chat.say("  <tag>\ntry again  ", reply=prompt))
        self.start()
        self.assertFalse(self.board.writes)
        event = self.chat.click()
        self.handle(event)
        self.handle(event)
        self.assertEqual(
            self.board.writes,
            [dict(action="answer", decision="0", actor=ACTOR, text="<tag>\ntry again", channel="telegram")],
        )
        with closing(sqlite3.connect(self.path)) as db:
            self.assertEqual(db.execute("SELECT COUNT(*) FROM dialog").fetchone()[0], 0)

    def test_restart_cursor_and_new_update_sequence_after_idle_week(self):
        self.chat.serial = 5000
        with patch("telegram_decisions.time.time", return_value=10):
            self.chat.inbox.append(self.chat.say())
            self.bridge.poll()
            self.start()
            self.bridge.poll()
            self.assertEqual(self.chat.offset, 5002)
            self.assertEqual(len(self.chat.sent), 1)
        self.chat.serial = 100
        with patch("telegram_decisions.time.time", return_value=8 * 86400):
            self.chat.inbox.append(self.chat.say())
            self.bridge.poll()
            self.assertEqual(self.chat.offset, 0)
            self.assertEqual(len(self.chat.sent), 2)

    def test_revoke_during_poll(self):
        users = self.path.with_suffix(".json")
        self.preview()
        self.chat.inbox.append(self.chat.click())
        users.write_text(json.dumps({"Other": USER}), encoding="utf-8")
        self.assertRaises(ValueError, self.bridge.poll, users)
        self.assertFalse(self.board.writes)

    def test_run_from_get_me_to_recording_over_mock_http(self):
        # Exercise the production JSON encoder, endpoint selection and polling loop.
        steps = iter([self.chat.say, self.chat.click, self.chat.click, self.chat.click])
        seen = []

        def connection(host, timeout):
            self.assertEqual(host, "api.telegram.org")
            conn = Mock()

            def send(method, path, data, headers):
                self.assertEqual(method, "POST")
                self.assertEqual(headers["Content-Type"], "application/json")
                self.assertTrue(path.startswith(f"/bot{BOT}:test/"))
                name = path.split("/")[-1]
                seen.append(name)
                payload = json.loads(data)
                if name == "getMe":
                    result = {"id": BOT, "is_bot": True}
                else:
                    if name == "getUpdates":
                        step = next(steps, None)
                        if step is None:
                            raise KeyboardInterrupt
                        self.chat.inbox.append(step())
                    result = self.chat(name, **payload)
                response = BytesIO(json.dumps({"ok": True, "result": result}).encode())
                response.status = 200
                conn.getresponse.return_value = response

            conn.request.side_effect = send
            return conn

        mapping = self.path.with_suffix(".json")
        mapping.write_text(json.dumps({ACTOR: USER}), encoding="utf-8")
        args = ["--project", "demo", "--users", str(mapping), "--state", str(self.path), "--run"]
        with (
            patch("telegram_decisions.Board", return_value=self.board),
            patch("telegram_decisions.os.umask"),
            patch.dict("os.environ", TELEGRAM_BOT_TOKEN=f"{BOT}:test"),
            patch("http.client.HTTPSConnection", side_effect=connection),
        ):
            self.assertRaises(KeyboardInterrupt, main, args)
        self.assertEqual(seen.count("answerCallbackQuery"), 3)
        self.assertEqual(seen.count("sendMessage"), 4)
        self.assertEqual(len(self.board.writes), 1)
        self.assertEqual(self.board.writes[0]["text"], "Yes")
        self.assertNotIn(f"{BOT}:test".encode(), self.path.read_bytes())

    def test_board_is_loopback_only_and_rejects_redirects_and_wrong_projects(self):
        for status in (302, 200):
            response = BytesIO(b'{"project":"other"}')
            response.status = status
            with patch("http.client.HTTPConnection") as connect:
                connect.return_value.getresponse.return_value = response
                self.assertRaises(Unavailable, Board("demo", 9123))
                connect.assert_called_once_with("127.0.0.1", 9123, timeout=8)

    def test_malformed_or_ambiguous_mapping(self):
        users = self.path.with_suffix(".json")
        for raw in ['{"A":1,"A":2}', '{"A":true}', '{"A":1,"B":1}', '{"A":"1"}', '{"":3}', "[]"]:
            users.write_text(raw, encoding="utf-8")
            self.assertRaises(ValueError, users_from, users)
        users.write_text(json.dumps({ACTOR: USER}), encoding="utf-8")
        self.assertEqual(users_from(users), {USER: ACTOR})


if __name__ == "__main__":
    unittest.main()
