"""Optional one-project Telegram adapter. No external calls without --run."""

import argparse
import hashlib
import http.client
import json
import logging
import os
from pathlib import Path
import re
import secrets
import sqlite3
import time
from contextlib import closing, contextmanager
from urllib.parse import urlencode

PAGE = 5
TTL = 15 * 60
REFRESH = "Этот выбор больше не действует. Откройте /questions."


class Unavailable(Exception):
    """A retry is safe. Never surface a request URL, token or a provider response."""


class Rejected(Exception):
    """Stale board action or undeliverable message."""


def request(connection, path, body):
    with closing(connection):
        data = json.dumps(body).encode() if body is not None else None
        connection.request("POST" if data else "GET", path, data, {"Content-Type": "application/json"})
        response = connection.getresponse()
        if response.status in (400, 403, 404, 409):
            raise Rejected()
        if response.status != 200:
            raise Unavailable()
        return json.load(response)


class Board:
    def __init__(self, project, port):
        if not project.strip() or not 1 <= port <= 65535:
            raise ValueError("Invalid board")
        self.project, self.port = project, port
        self.path = "/api/processes?" + urlencode({"project": project})

    def __call__(self, body=None):
        # No environment proxies, user-specified origins or redirects.
        try:
            data = request(http.client.HTTPConnection("127.0.0.1", self.port, timeout=8), self.path, body)
        except Rejected as exc:
            if body is not None:
                raise
            raise Unavailable() from exc
        if body is None and data.get("project") != self.project:
            raise Unavailable()
        return data


class Telegram:
    def __init__(self, token):
        if not re.fullmatch(r"[1-9][0-9]*:[A-Za-z0-9_-]+", token):
            raise ValueError("Invalid bot token")
        self.token = token

    def __call__(self, method, **payload):
        conn = http.client.HTTPSConnection("api.telegram.org", timeout=40 if method == "getUpdates" else 10)
        result = request(conn, "/bot" + self.token + "/" + method, payload)
        if result.get("ok") is not True:
            raise Unavailable()
        return result["result"]


def users_from(path):
    def mapping(pairs):
        users = {}
        for actor, user in pairs:
            if (
                not actor
                or actor != actor.strip()
                or len(actor) > 100
                or actor in users.values()
                or type(user) is not int
                or not 0 < user < 2**52
                or user in users
            ):
                raise ValueError("Invalid or duplicate addressee")
            users[user] = actor
        return users

    users = json.loads(path.read_text("utf-8"), object_pairs_hook=mapping)
    if not isinstance(users, dict) or not users:
        raise ValueError("Expected a non-empty object")
    return users


def fingerprint(decision):
    # Bind a choice to the content shown, even if a file is restored while the bot is running.
    fields = [decision[k] for k in ("id", "task", "assignee", "asked_at", "question", "choices")]
    return hashlib.sha256(json.dumps(fields).encode()).hexdigest()


def brief(text):
    line = " ".join(text.split())
    return line if len(line) <= 56 else line[:55] + "…"


def authorized(update, users, bot):
    query = update.get("callback_query")
    sender = query if query else update.get("message") or {}
    message = (query.get("message") or {}) if query else sender
    author, chat = sender.get("from") or {}, message.get("chat") or {}
    user = author.get("id")
    if (
        type(user) is not int
        or user not in users
        or author.get("is_bot") is not False
        or chat.get("type") != "private"
        or type(chat.get("id")) is not int
        or chat["id"] != user
        or message.get("via_bot")
        or message.get("forward_origin")
        or query
        and (message.get("from") or {}).get("id") != bot
    ):
        return None
    return user


class Bridge:
    def __init__(self, path, board, telegram, bot, users):
        self.path, self.board, self.api, self.bot, self.users = path, board, telegram, bot, users
        scope = json.dumps([bot, board.project, board.port])
        with self.transaction() as db:
            db.execute(
                "CREATE TABLE IF NOT EXISTS cursor (id INTEGER PRIMARY KEY, scope TEXT, offset INTEGER, at INTEGER)"
            )
            db.execute("INSERT OR IGNORE INTO cursor VALUES (1, ?, 0, 0)", (scope,))
            if db.execute("SELECT scope FROM cursor WHERE id=1").fetchone()[0] != scope:
                raise ValueError("Use a separate state file per bot and board project")
            db.execute(
                "CREATE TABLE IF NOT EXISTS dialog (user INTEGER PRIMARY KEY, expires INTEGER, state TEXT)"
            )

    @contextmanager
    def transaction(self):
        with closing(sqlite3.connect(self.path, timeout=15)) as db, db:
            db.execute("PRAGMA secure_delete=ON")
            db.execute("BEGIN IMMEDIATE")
            yield db

    @staticmethod
    def offset(db, now):
        offset, at = db.execute("SELECT offset, at FROM cursor WHERE id=1").fetchone()
        # Telegram can choose a new update_id sequence after a week of inactivity.
        return offset if now - at < 6 * 86400 else 0

    def poll(self, policy=None):
        now = int(time.time())
        with self.transaction() as db:
            db.execute("DELETE FROM dialog WHERE expires <= ?", (now,))
            offset = self.offset(db, now)
        updates = self.api(
            "getUpdates", offset=offset, timeout=25, allowed_updates=["message", "callback_query"]
        )
        for update in sorted(updates, key=lambda u: u["update_id"]):
            if policy is not None and users_from(policy) != self.users:
                raise ValueError("User mapping changed, restart required")
            self.process(update)

    def process(self, update):
        uid, now = update["update_id"], int(time.time())
        query = update.get("callback_query")
        if query and query.get("id"):
            try:
                self.api("answerCallbackQuery", callback_query_id=query["id"])
            except (OSError, http.client.HTTPException, Rejected, Unavailable):
                pass  # Old callbacks may be too late to acknowledge.
        with self.transaction() as db:
            if type(uid) is not int or uid < self.offset(db, now):
                return
            user = authorized(update, self.users, self.bot)
            if user is not None:
                prev = db.execute(
                    "SELECT state FROM dialog WHERE user=? AND expires>?", (user, now)
                ).fetchone()
                state = json.loads(prev[0]) if prev else {}
                if state.get("actor") != self.users[user]:
                    state = {}
                try:
                    next_state = self.handle(user, state, update)
                except Rejected:
                    # Telegram permanently refused delivery (for example the user blocked the bot).
                    next_state = None
                if next_state is not state:
                    db.execute("DELETE FROM dialog WHERE user=?", (user,))
                    if next_state:
                        next_state["actor"] = self.users[user]
                        db.execute(
                            "INSERT INTO dialog VALUES(?,?,?)", (user, now + TTL, json.dumps(next_state))
                        )
            db.execute("UPDATE cursor SET offset=?, at=? WHERE id=1", (uid + 1, now))

    def send(self, user, text, state=None, buttons=(), reply=False):
        extra = {}
        if buttons:
            state["nonce"] = secrets.token_urlsafe(12)
            extra["reply_markup"] = {
                "inline_keyboard": [
                    [{"text": label, "callback_data": state["nonce"] + ":" + action} for label, action in row]
                    for row in buttons
                ]
            }
        elif reply:
            extra["reply_markup"] = {"force_reply": True}
        # Keep the full question, options and confirmation visible. Only the last part is actionable.
        while len(text.encode("utf-16-le")) > 8000:
            self.send(user, text[:1900])
            text = text[1900:]
        receipt = self.api(
            "sendMessage",
            chat_id=user,
            text=text,
            protect_content=True,
            link_preview_options={"is_disabled": True},
            **extra,
        )
        if state is not None:
            state["message"] = receipt["message_id"]
        return state

    def questions(self, user):
        snapshot = self.board()
        visible = {t["id"] for t in snapshot["tasks"] if t["status"] != "deleted"}
        return {
            fingerprint(d): d
            for d in snapshot["decisions"]
            if d["assignee"] == self.users[user] and d["task"] in visible and d.get("cancelled_at") is None
        }

    def listing(self, user, page):
        pending = [(key, d) for key, d in self.questions(user).items() if d["answer"] is None]
        total = len(pending)
        if not total:
            return self.send(user, "Открытых вопросов для вас нет.")
        page = max(0, min(page, (total - 1) // PAGE))
        shown = pending[page * PAGE : (page + 1) * PAGE]
        text = f"{self.board.project} · Вопросы для вас ({total})"
        buttons = [[(f"#{d['task']} · {brief(d['question'])}", str(i))] for i, (_, d) in enumerate(shown)]
        navigation = []
        if page:
            navigation.append(("Назад", "prev"))
        if (page + 1) * PAGE < total:
            navigation.append(("Дальше", "next"))
        if navigation:
            buttons.append(navigation)
        return self.send(user, text, {"mode": "list", "page": page, "keys": [k for k, _ in shown]}, buttons)

    def select(self, user, key, d):
        text = f"{self.board.project} · Задача #{d['task']}\n\nВопрос\n{d['question']}"
        if not d["choices"]:
            return self.send(
                user,
                text + "\n\nОтветьте на это сообщение. Перед записью покажу черновик. Отмена /cancel",
                {"mode": "write", "key": key},
                reply=True,
            )
        buttons = []
        for i, choice in enumerate(d["choices"]):
            text += f"\n\n{i + 1}. {choice}"
            buttons.append([(f"{i + 1}. {brief(choice)}", str(i))])
        buttons.append([("Отмена", "cancel")])
        return self.send(user, text, {"mode": "choose", "key": key}, buttons)

    def handle(self, user, state, update):
        query = update.get("callback_query")
        actor = self.users[user]
        mode = state.get("mode")
        if query:
            nonce, _, action = (query.get("data") or "").partition(":")
            if (
                not nonce
                or state.get("nonce") != nonce
                or query["message"].get("message_id") != state.get("message")
            ):
                self.send(user, REFRESH)
                return state
            if action == "cancel":
                return self.send(user, "Отменено. Вопросы доступны в /questions.")
            if mode == "list" and action in ("next", "prev"):
                return self.listing(user, state["page"] + (1 if action == "next" else -1))
            if mode in ("list", "choose") and re.fullmatch("[0-9]{1,2}", action):
                index = int(action)
                if mode == "list" and index >= len(state["keys"]):
                    return state
            elif mode != "confirm" or action != "ok":
                return state
        else:
            message = update["message"]
            text = (message.get("text") or "").strip()
            if text in ("/questions", "/start"):
                return self.listing(user, 0)
            if text == "/cancel":
                return self.send(user, "Отменено. Вопросы доступны в /questions.")
            reply = message.get("reply_to_message") or {}
            if (
                mode != "write"
                or reply.get("message_id") != state.get("message")
                or (reply.get("from") or {}).get("id") != self.bot
            ):
                self.send(user, "Выберите вопрос в /questions и ответьте на сообщение бота.")
                return state
            if not text or len(text) > 4000:
                self.send(user, "Нужен текст от 1 до 4000 символов. Ответьте снова на сообщение с вопросом.")
                return state

        key = state["keys"][index] if mode == "list" else state["key"]
        d = self.questions(user).get(key)
        if not d:
            return self.send(user, REFRESH)
        if d["answer"] is not None:
            return self.send(user, "На этот вопрос уже ответили. Остальные вопросы в /questions.")
        if mode == "list":
            return self.select(user, key, d)
        if mode == "confirm":
            try:
                self.board(
                    {
                        "action": "answer",
                        "decision": d["id"],
                        "actor": actor,
                        "text": state["draft"],
                        "channel": "telegram",
                    }
                )
            except Rejected:
                return self.send(user, "Ответ не записан. Проверьте состояние вопроса в /questions.")
            return self.send(
                user, f"Ответ на вопрос по задаче #{d['task']} записан. Другие вопросы в /questions."
            )
        if mode == "choose":
            if index >= len(d["choices"]):
                return state
            text = d["choices"][index]
        preview = f"{self.board.project} · Задача #{d['task']}\nВопрос\n{d['question']}\n\nВаш ответ\n{text}"
        return self.send(
            user,
            preview + "\n\nЗаписать ответ в TaskCraft?",
            {"mode": "confirm", "key": key, "draft": text},
            [[("Записать ответ", "ok"), ("Отмена", "cancel")]],
        )


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--project", required=True)
    parser.add_argument(
        "--users", type=Path, required=True, help="JSON mapping of assignee to numeric private user ID"
    )
    parser.add_argument("--port", type=int, default=7878)
    parser.add_argument("--state", type=Path, help="Private local SQLite file, required for --run")
    parser.add_argument("--run", action="store_true", help="Use TELEGRAM_BOT_TOKEN and poll Telegram")
    args = parser.parse_args(argv)
    board = Board(args.project, args.port)
    users = users_from(args.users)
    snapshot = board()
    if not args.run:
        pending = sum(
            d["assignee"] in users.values() and d["answer"] is None and d.get("cancelled_at") is None
            for d in snapshot["decisions"]
        )
        print(f"Local preview: {len(users)} mapped, {pending} open. Telegram disabled.")
        return
    del snapshot
    if not args.state:
        parser.error("--run requires --state")
    os.umask(0o077)
    api = Telegram(os.environ.get("TELEGRAM_BOT_TOKEN", ""))
    me = api("getMe")
    if not me.get("is_bot") or type(me.get("id")) is not int:
        raise ValueError("Bot identity unavailable")
    bridge = Bridge(args.state, board, api, me["id"], users)
    delay = 1
    while True:
        try:
            if users_from(args.users) != users:
                raise ValueError("User mapping changed, restart required")
            bridge.poll(args.users)
            delay = 1
        except (OSError, http.client.HTTPException, Unavailable, sqlite3.OperationalError) as exc:
            logging.warning("Delivery paused (%s). Retrying in %ss.", type(exc).__name__, delay)
            time.sleep(delay)
            delay = min(60, delay * 2)


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        pass
    except Exception as exc:
        # HTTP exceptions can include the request path (and therefore the token).
        raise SystemExit(
            f"Telegram adapter stopped ({type(exc).__name__}). Check configuration and connectivity."
        ) from None
