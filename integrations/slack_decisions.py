"""Optional Socket Mode bridge for one TaskCraft project and one Slack channel."""

import argparse
from contextlib import closing, contextmanager
import json
import logging
import os
import sqlite3
import time
import uuid
from pathlib import Path
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import Request, urlopen


def plain(text):
    return {"type": "plain_text", "text": text}


def blocks(question, subject, answered=None):
    title = f"#{question['task']} {subject} · {question['assignee']}"
    result = [{"type": "section", "text": plain(title[:2900])}]
    text = question["question"]
    result.extend(
        {"type": "section", "text": plain(text[i : i + 2800])}
        for i in range(0, len(text), 2800)
    )
    if answered:
        message = f"Ответ · {answered['actor']}\n{answered['text']}"
        result.extend(
            {"type": "section", "text": plain(message[i : i + 2800])}
            for i in range(0, len(message), 2800)
        )
    elif question["choices"]:
        # Full option text is shown above the menu; values are stable numeric indices.
        options = question["choices"]
        result.append(
            {
                "type": "section",
                "text": plain(
                    "\n".join(f"{i+1}. {choice}" for i, choice in enumerate(options))
                ),
            }
        )
        result.append(
            {
                "type": "actions",
                "block_id": question["id"],
                "elements": [
                    {
                        "type": "static_select",
                        "action_id": "tc_choose",
                        "placeholder": plain("Выберите ответ"),
                        "options": [
                            {"text": plain(f"{i+1}. {c}"[:75]), "value": str(i)}
                            for i, c in enumerate(options)
                        ],
                    }
                ],
            }
        )
    else:
        result.append(
            {
                "type": "actions",
                "block_id": question["id"],
                "elements": [
                    {
                        "type": "button",
                        "action_id": "tc_write",
                        "text": plain("Ответить"),
                        "value": question["id"],
                    }
                ],
            }
        )
    return result


class Bridge:
    def __init__(self, path, project, team, channel, users):
        self.path, self.project, self.team, self.channel, self.users = (
            path,
            project,
            team,
            channel,
            users,
        )
        with self.db() as db:
            db.execute(
                "CREATE TABLE IF NOT EXISTS config (key TEXT PRIMARY KEY, value TEXT NOT NULL)"
            )
            scope = json.dumps([project, team, channel])
            db.execute("INSERT OR IGNORE INTO config VALUES ('scope',?)", (scope,))
            if (
                db.execute("SELECT value FROM config WHERE key='scope'").fetchone()[0]
                != scope
            ):
                raise ValueError(
                    "Use a separate state file for this project, workspace and channel"
                )
            db.execute(
                """CREATE TABLE IF NOT EXISTS delivery (
                id TEXT PRIMARY KEY, actor TEXT, slack_user TEXT, choices TEXT,
                ts TEXT, answer TEXT, done INTEGER DEFAULT 0)"""
            )

    @contextmanager
    def db(self):
        with closing(sqlite3.connect(self.path, timeout=5)) as connection, connection:
            yield connection

    def row(self, decision):
        with self.db() as db:
            return db.execute(
                "SELECT actor,slack_user,choices,ts,answer,done FROM delivery WHERE id=?",
                (decision,),
            ).fetchone()

    def authorized(self, row, user):
        return row and not row[5] and row[1] == user and self.users.get(row[0]) == user

    def record(self, decision, user, answer):
        answer = answer.strip()
        if not answer or len(answer) > 4000:
            return False
        row = self.row(decision)
        if not self.authorized(row, user):
            return False
        with self.db() as db:
            return bool(
                db.execute(
                    """UPDATE delivery SET answer=? WHERE id=? AND slack_user=?
                AND done=0 AND (answer IS NULL OR answer=?)""",
                    (answer, decision, user, answer),
                ).rowcount
            )

    def interaction(self, payload, web):
        user = payload.get("user", {}).get("id")
        if payload.get("team", {}).get("id") != self.team:
            return
        if payload.get("type") == "view_submission":
            view = payload["view"]
            if view.get("callback_id") != "tc_answer":
                return
            decision = view["private_metadata"]
            row = self.row(decision)
            if self.authorized(row, user) and not json.loads(row[2]):
                self.record(
                    decision, user, view["state"]["values"]["answer"]["text"]["value"]
                )
            return
        if (
            payload.get("type") != "block_actions"
            or payload.get("channel", {}).get("id") != self.channel
        ):
            return
        action = payload["actions"][0]
        decision = action["block_id"]
        row = self.row(decision)
        if not self.authorized(row, user) or row[3] != payload.get("message", {}).get(
            "ts"
        ):
            return
        if action["action_id"] == "tc_choose":
            opt = action["selected_option"]["value"]
            choices = json.loads(row[2])
            if opt.isascii() and opt.isdecimal() and int(opt) < len(choices):
                self.record(decision, user, choices[int(opt)])
        elif action["action_id"] == "tc_write" and not json.loads(row[2]):
            web.views_open(
                trigger_id=payload["trigger_id"],
                view={
                    "type": "modal",
                    "callback_id": "tc_answer",
                    "private_metadata": decision,
                    "title": plain("Ответ в TaskCraft"),
                    "submit": plain("Отправить"),
                    "blocks": [
                        {
                            "type": "input",
                            "block_id": "answer",
                            "label": plain("Ответ"),
                            "element": {
                                "type": "plain_text_input",
                                "multiline": True,
                                "action_id": "text",
                                "max_length": 3000,
                            },
                        }
                    ],
                },
            )

    def sync(self, overview, post_answer, web):
        tasks = {t["id"]: t["subject"] for t in overview["tasks"]}
        for d in overview["decisions"]:
            try:
                self.sync_decision(d, tasks, post_answer, web)
            except Exception as exc:
                logging.warning(
                    "Decision %s sync failed (%s); retrying",
                    d["id"],
                    type(exc).__name__,
                )

    def close_message(self, web, ts, text, content):
        try:
            web.chat_update(channel=self.channel, ts=ts, text=text, blocks=content)
        except Exception as exc:
            response = getattr(exc, "response", None)
            if response is None or response.get("error") != "message_not_found":
                raise

    def sync_decision(self, d, tasks, post_answer, web):
        key, actor = d["id"], d["assignee"]
        user = self.users.get(actor)
        if not user:
            return
        row = self.row(key)
        if not row:
            if d["answer"] or d.get("cancelled_at") or d["task"] not in tasks:
                return
            with self.db() as db:
                db.execute(
                    "INSERT OR IGNORE INTO delivery(id,actor,slack_user,choices) VALUES (?,?,?,?)",
                    (key, actor, user, json.dumps(d["choices"])),
                )
            row = self.row(key)
        if row[5]:
            return
        if row[1] != user:
            with self.db() as db:
                db.execute(
                    "UPDATE delivery SET slack_user=?,answer=NULL WHERE id=?",
                    (user, key),
                )
            row = self.row(key)
        if d.get("cancelled_at") or d["task"] not in tasks:
            if row[3]:
                self.close_message(
                    web,
                    row[3],
                    text="Задача удалена",
                    content=[{"type": "section", "text": plain("Задача удалена")}],
                )
            with self.db() as db:
                db.execute("UPDATE delivery SET done=1 WHERE id=?", (key,))
            return
        if d["answer"]:
            if row[3]:
                self.close_message(
                    web,
                    row[3],
                    text="Решение записано в TaskCraft",
                    content=blocks(d, tasks[d["task"]], d["answer"]),
                )
            with self.db() as db:
                db.execute("UPDATE delivery SET done=1 WHERE id=?", (key,))
        elif row[4]:
            try:
                post_answer(
                    {
                        "action": "answer",
                        "decision": key,
                        "actor": actor,
                        "text": row[4],
                        "channel": "slack",
                    }
                )
            except HTTPError as exc:
                if exc.code != 409:
                    raise
                # A concurrent board answer is authoritative. Re-read it next poll.
        elif not row[3]:
            message = web.chat_postMessage(
                channel=self.channel,
                client_msg_id=str(uuid.UUID(key)),
                text=f"<@{user}> · Вопрос TaskCraft",
                blocks=[
                    {
                        "type": "section",
                        "text": {"type": "mrkdwn", "text": f"<@{user}>"},
                    }
                ]
                + blocks(d, tasks[d["task"]]),
            )
            with self.db() as db:
                db.execute("UPDATE delivery SET ts=? WHERE id=?", (message["ts"], key))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--project", required=True)
    parser.add_argument("--channel", required=True)
    parser.add_argument(
        "--users",
        required=True,
        type=Path,
        help="JSON mapping TaskCraft addressee names to Slack user IDs",
    )
    parser.add_argument("--state", required=True, type=Path)
    parser.add_argument("--port", default=7878, type=int)
    args = parser.parse_args()
    from slack_sdk import WebClient
    from slack_sdk.socket_mode import SocketModeClient
    from slack_sdk.socket_mode.response import SocketModeResponse

    web = WebClient(token=os.environ["SLACK_BOT_TOKEN"], timeout=8)
    team = web.auth_test()["team_id"]
    users = json.loads(args.users.read_text(encoding="utf-8-sig"))
    if not isinstance(users, dict) or not all(
        isinstance(k, str) and k and isinstance(v, str) and v for k, v in users.items()
    ):
        raise ValueError("Invalid user mapping")
    bridge = Bridge(args.state, args.project, team, args.channel, users)
    url = f"http://127.0.0.1:{args.port}/api/processes?" + urlencode(
        {"project": args.project}
    )

    def board(body=None):
        req = Request(
            url,
            data=None if body is None else json.dumps(body).encode(),
            headers={"Content-Type": "application/json"},
        )
        with urlopen(req, timeout=8) as response:
            return json.load(response)

    client = SocketModeClient(app_token=os.environ["SLACK_APP_TOKEN"], web_client=web)

    def listener(socket, req):
        if req.type == "interactive":
            bridge.interaction(req.payload, web)
        socket.send_socket_mode_response(
            SocketModeResponse(envelope_id=req.envelope_id)
        )

    client.socket_mode_request_listeners.append(listener)
    client.connect()
    try:
        while True:
            try:
                bridge.sync(board(), board, web)
            except Exception as exc:
                logging.warning(
                    "Decision sync failed (%s); retrying", type(exc).__name__
                )
            time.sleep(5)
    finally:
        client.close()


if __name__ == "__main__":
    main()
