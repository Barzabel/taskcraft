"""Offline Telegram race and recovery using the actual loopback board and separate MCP readers."""

import argparse
from contextlib import redirect_stdout
from io import StringIO
import json
import os
from pathlib import Path
import sys
import tempfile
from unittest.mock import patch

from board_fixture import local_board
from probe_team_load import DEFAULT_EXE, P, PROJECT, create, team

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "integrations"))
from telegram_decisions import Board, Bridge, main  # noqa: E402
from test_telegram_decisions import ACTOR, BOT, USER, Chat  # noqa: E402


def run(exe):
    with tempfile.TemporaryDirectory(prefix="taskcraft-telegram-") as folder:
        root = Path(folder)
        with team(exe, root) as (a, b, c, cli):
            task = create(a)
            with local_board(exe, root) as port, patch(
                "http.client.HTTPSConnection", side_effect=AssertionError
            ):
                board = Board(PROJECT, port)
                state = root / "state.sqlite"
                users = root / "users.json"
                users.write_text(json.dumps({ACTOR: USER}), encoding="utf-8")
                chat = Chat()

                def ask(text, choices, who=ACTOR):
                    return board(dict(action="ask", question=text, task=task, assignee=who, choices=choices))[
                        "id"
                    ]

                def start():
                    return Bridge(state, board, chat, BOT, {USER: ACTOR})

                ask("Never send this", [], who="Other")
                one = ask("Check again?", ["Yes", "No"])
                out = StringIO()
                with redirect_stdout(out):
                    main(["--project", PROJECT, "--users", str(users), "--port", str(port)])
                assert "1 open" in out.getvalue() and not state.exists()
                worker = start()
                worker.process(chat.say())
                worker.process(chat.click())
                worker.process(chat.click())
                assert all(not d["answer"] for d in board()["decisions"])
                confirm = chat.click()
                chat.inbox.append(confirm)

                with patch("telegram_decisions.request", side_effect=ConnectionError):
                    try:
                        worker.poll()
                    except ConnectionError:
                        pass
                    else:
                        raise AssertionError("Temporary loss before the write was ignored")
                assert all(not d["answer"] for d in board()["decisions"])
                original = Board.__call__
                posted = []

                def drop_after_write(client, body=None):
                    result = original(client, body)
                    if body is not None:
                        posted.append(body)
                        raise ConnectionError("Drop a successful board response")
                    return result

                with patch.object(Board, "__call__", drop_after_write):
                    try:
                        start().poll()
                    except ConnectionError:
                        pass
                    else:
                        raise AssertionError("Lost response not simulated")
                    start().poll()  # same event, new process state, no second POST
                start().poll()
                assert chat.offset == confirm["update_id"] + 1 and len(posted) == 1
                assert posted[0]["decision"] == one
                assert "Never send" not in json.dumps(chat.sent, ensure_ascii=False)

                # A board answer wins between the final read and the adapter's POST.
                two = ask("Release note?", [])
                worker = start()
                worker.process(chat.say())
                worker.process(chat.click())
                worker.process(chat.say("Initial", reply=chat.sent[-1]))
                before = chat.sent[-1]

                def concurrent(client, body=None):
                    if body:
                        original(board, dict(action="answer", decision=two, actor=ACTOR, text="Board wins"))
                    return original(client, body)

                with patch.object(Board, "__call__", concurrent):
                    worker.process(chat.click())
                start().process(chat.click(source=before))
                three = ask("Final check?", [])
                worker.process(chat.say())
                worker.process(chat.click())
                worker.process(chat.say("Confirmed", reply=chat.sent[-1]))
                start().process(chat.click())

                report = board()
                answers = {d["id"]: d["answer"] for d in report["decisions"] if d["answer"]}
                assert (answers[one]["text"], answers[one]["channel"]) == ("Yes", "telegram")
                assert (answers[two]["text"], answers[two]["channel"]) == ("Board wins", "board")
                assert answers[three]["text"] == "Confirmed"
                usage = report["report"]["usage"]
                assert (
                    usage["answered"] == 3 and usage["telegram_answers"] == 2 and usage["slack_answers"] == 0
                )
                assert not b.call_tool("task_get", dict(P, id=task))["human_accepted"]
                summary = c.call_tool("team_status", dict(P, brief_chars=6000))
                assert summary["counts"]["attention"] == 1
                assert "Never send this" in summary["text"]
                print(
                    "Telegram OK: offline preview, private decisions, two interrupted confirmations, "
                    "one POST after retry, competing board answer, independent MCP visibility"
                )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, default=Path(os.getenv("TASKCRAFT_TEST_EXE", DEFAULT_EXE)))
    run(parser.parse_args().exe.resolve())
