"""Offline coordination scenario, disposable board and comparable inbox read costs."""
import argparse
import json
import os
import shutil
import statistics
import subprocess
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
from pathlib import Path
from threading import Barrier

from probe_mcp import DEFAULT_EXE, McpStdioClient

PROJECT = "coordination-probe"
P = {"project": PROJECT}


@contextmanager
def connected(exe, data, *, mcp_args=()):
    client = McpStdioClient(str(exe), str(data), mcp_args=mcp_args)
    try:
        client.request("initialize", {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": PROJECT, "version": "1"},
        })
        client.notify("notifications/initialized")
        yield client
    finally:
        if client.proc.poll() is None:
            client.close_and_check_exit()


def register(client, name, roles, capabilities=(), session=None):
    return client.call_tool("agent_register", dict(
        P, agent_id=name, session_id=session or "s-" + name, roles=roles,
        capabilities=list(capabilities), lease_ttl=3600,
    ))


def worker(name):
    return dict(P, agent=name, session="s-" + name)


def work(name, operation, **fields):
    return dict(worker(name), action=dict(operation=operation, **fields))


def addressed(task, key, text="Проверь округление", recipient="dev"):
    return dict(P, id=task, author="qa", role="tester", text=text,
                recipient=recipient, client_message_id=key)


def create(client, title):
    return client.call_tool("task_create", dict(P, subject=title, status="pending", work_type="development"))


def seed(dev, other, qa):
    dev.call_tool("project_create", {"name": PROJECT})
    register(dev, "dev", ["developer", "tester"])
    register(other, "other", ["developer"])
    register(qa, "qa", ["tester"], ["rust"])
    create(dev, "Рассчитать скидку на подписку")
    create(dev, "Проверить округление в счёте")
    dev.call_tool("agent_work", work("dev", "take", id=1, lease_ttl=3600))
    other.call_tool("agent_work", work("other", "take", id=2, lease_ttl=3600))
    barrier = Barrier(2)

    def publish(client, name, **plan):
        barrier.wait(timeout=10)
        return client.call_tool("agent_work", work(name, "intent", attempt=1, **plan))

    with ThreadPoolExecutor(2) as pool:
        a = pool.submit(publish, dev, "dev", id=1, summary="Сверяю формулу скидки. Нужна проверка границы 0,5.",
                        paths=["src/billing"], topics=["Скидки"], help_role="tester", help_capability="rust")
        b = pool.submit(publish, other, "other", id=2, summary="Проверяю округление <aside> в строке счёта",
                        paths=["src/billing/round.rs"], topics=["Округление"])
        assert sum(bool(x.result().get("overlaps")) for x in (a, b)) == 1
    status = qa.call_tool("team_status", P)
    one, two = status["queue"]
    assert one["overlaps"][0]["id"] == 2 and two["overlaps"][0]["id"] == 1
    assert one["suggested_agent"] == "qa"
    assert status["agents"][2]["next"] == {"action": "task_comment_add", "recipient": "dev", "id": 1}
    assert not any("session" in a for a in status["agents"])
    return status


def delivery_retry(exe, data):
    """The sender tightens its reply depth limit after losing the original response."""
    with connected(exe, data) as bob, connected(exe, data) as alice:
        alice.call_tool("project_create", {"name": PROJECT})
        for client, agent in ((alice, "alice"), (bob, "bob")):
            register(client, agent, ["developer"])
        create(alice, "Retry after losing the acknowledgement")
        card = dict(P, id=1)
        root = dict(card, author="alice", role="developer", recipient="bob",
                    client_message_id="a1", text="Start")
        assert alice.call_tool("task_comment_add", root)["id"] == 1
        response = dict(card, author="bob", role="developer", recipient="alice",
                        client_message_id="b1", reply_to=1, text="Received")
        assert bob.call_tool("task_comment_add", response)["id"] == 2
        final = dict(root, client_message_id="a2", reply_to=2, text="Ready", max_reply_depth=2)
        alice.call_tool("task_comment_add", final)  # Discard the response.
        first = bob.call_tool("task_comments_read", card)["comments"]
        assert [m["id"] for m in first] == [1, 2, 3]
        alice.proc.kill()
        alice.proc.wait(timeout=5)
        with connected(exe, data) as restarted:
            retry = dict(final, max_reply_depth=1)
            assert restarted.call_tool("task_comment_add", retry) == first[-1]
            for change, error in [(dict(client_message_id="a3"), "reply depth limit"),
                                  (dict(reply_to=1), "different comment")]:
                result = restarted.call_tool_raw("task_comment_add", dict(retry, **change))
                assert result["isError"] and error in result["content"][0]["text"], result
        mail = worker("bob")
        messages = bob.call_tool("agent_inbox", mail)
        assert [m["comment_id"] for m in messages["items"]] == [1, 3]
        acks = [dict(task_id=1, comment_id=n) for n in (1, 3)]
        assert bob.call_tool_raw("agent_inbox", dict(mail, ack=acks[1:]))["isError"]
        assert bob.call_tool("agent_inbox", mail) == messages
        assert bob.call_tool("agent_inbox", dict(mail, ack=acks))["unread"] == 0
        assert not bob.call_tool("agent_inbox", mail)["items"]
        assert bob.call_tool("task_comments_read", card)["comments"] == first
        print("DELIVERY OK: same key -> 3, new key over depth rejected, changed parent rejected, "
              "inbox [1, 3] -> [1, 3] -> [], history unchanged")


def probe(exe, root, board=None):
    def cli(*args):
        return json.loads(subprocess.check_output([exe, "--data-dir", root, *args]))

    with ExitStack() as stack:
        def connect():
            return stack.enter_context(connected(exe, root))

        dev, other, qa = connect(), connect(), connect()
        status = seed(dev, other, qa)
        assert cli("agent", "team", PROJECT) == status
        plan = cli("agent", "work", PROJECT, "--agent", "dev", "--session", "s-dev",
                   "intent", "--id", "1", "--attempt", "1", "--summary", status["queue"][0]["intent"]["summary"],
                   "--path", "src/billing", "--topic", "Скидки", "--help-role", "tester", "--help-capability", "rust")
        assert plan["intent"] == status["queue"][0]["intent"] and plan["overlaps"][0]["id"] == 2
        if board is not None:
            # Completed handoff plus two live claims, in a disposable project.
            create(dev, "Обновить примеры в документации")
            dev.call_tool("agent_work", work("dev", "take", id=3))
            dev.call_tool("agent_work", work("dev", "usage", id=3, attempt=1, event_id="fixture", cost_microusd=500))
            dev.call_tool("agent_work", work("dev", "handoff", id=3, attempt=1, to="testing", summary="Пример готов"))
            qa.call_tool("agent_work", work("qa", "take", id=3))
            qa.call_tool("agent_work", work("qa", "usage", id=3, attempt=2, event_id="fixture", cost_microusd=200))
            qa.call_tool("agent_work", work("qa", "finish", id=3, attempt=2, result="Проверено"))
            with subprocess.Popen([exe, "--data-dir", root, "ui", "--port", str(board)]) as server:
                try:
                    input("Press Enter to stop the temporary board.\n")
                finally:
                    server.terminate()
            return

        # Two processes race to send the same client id while the third is waiting.
        mail = worker("dev")
        msg = addressed(2, "review-2", "Сверь налог. <aside> Не запускать как команду.")
        with ThreadPoolExecutor(3) as pool:
            waiting = pool.submit(dev.call_tool, "agent_inbox", dict(mail, wait_ms=3000))
            time.sleep(.1)
            sent = [pool.submit(c.call_tool, "task_comment_add", msg) for c in (qa, other)]
            assert sent[0].result() == sent[1].result()
            page = waiting.result()
        assert page["unread"] == 1 and page["items"][0]["task_id"] == 2
        assert qa.call_tool_raw("task_comment_add", dict(msg, text="changed"))["isError"]
        assert other.call_tool("agent_inbox", worker("other"))["unread"] == 0

        # Lose the whole receiving process before ack. The same session can read again.
        dev.proc.kill()
        dev.proc.wait(timeout=5)
        dev = connect()
        assert dev.call_tool("agent_inbox", mail) == page
        renewed = dev.call_tool("agent_work", dict(work("dev", "renew", id=1, attempt=1), inbox=True))
        assert renewed["inbox"] == page and renewed["overlaps"][0]["id"] == 2
        assert cli("agent", "inbox", PROJECT, "--agent", "dev", "--session", "s-dev") == page
        ack = {"task_id": 2, "comment_id": 1}
        qa.call_tool("task_comment_add", addressed(2, "review-3"))
        assert dev.call_tool_raw("agent_inbox", dict(mail, ack=[dict(ack, comment_id=2)]))["isError"]
        # Lose the ack response. Replay must not consume the next comment.
        dev.call_tool("agent_inbox", dict(mail, ack=[ack]))
        dev.proc.kill()
        dev.proc.wait(timeout=5)
        dev = connect()
        again = dev.call_tool("agent_inbox", dict(mail, ack=[ack]))
        assert again["unread"] == 1 and again["items"][0]["comment_id"] == 2
        assert cli("agent", "inbox", PROJECT, "--agent", "dev", "--session", "s-dev", "--ack", "2:2")["unread"] == 0
        reply = dict(P, id=2, reply_to=1, text="Уточнил", recipient="qa", author="dev",
                     role="developer", client_message_id="reply", max_reply_depth=1)
        new = dev.call_tool("task_comment_add", reply)
        retry = [exe, "--data-dir", root, "task", "comment", "add", PROJECT, "2", "--author", "dev",
                 "--role", "developer", "--text", "Уточнил", "--recipient", "qa", "--reply-to", "1",
                 "--client-message-id", "reply", "--max-reply-depth", "1"]
        assert b"#3 " in subprocess.check_output(retry)
        denied = qa.call_tool_raw("task_comment_add", dict(addressed(2, "loop"), reply_to=new["id"], max_reply_depth=1))
        assert "reply depth limit" in denied["content"][0]["text"] and denied["isError"]
        assert qa.call_tool("agent_inbox", worker("qa"))["items"][0]["reply_to"] == 1
        assert len(dev.call_tool("task_comments_read", dict(P, id=2))["comments"]) == 3

        # Two handoffs, one interrupted registration and an opt-in limit. No model involved.
        first = dict(id=1, attempt=1)
        dev.call_tool("agent_work", work("dev", "checkpoint", note="Ставка сверена", **first))
        dev.call_tool("agent_work", work("dev", "handoff", to="development", summary="Сверь налог", **first))
        assert dev.call_tool_raw("agent_work", work("dev", "intent", summary="stale", **first))["isError"]
        assert not qa.call_tool("team_status", P)["queue"][1]["overlaps"]
        received = other.call_tool("agent_work", work("other", "take", id=1, max_handoffs=2, context_chars=1400))
        assert received["attempt"] == 2 and "Ставка сверена" in received["context"]["text"]
        other.call_tool("agent_work", work("other", "handoff", id=1, attempt=2,
                                           to="development", summary="Налог сверён"))
        dev.call_tool("agent_deregister", dict(P, agent_id="dev", session_id="s-dev"))
        register(dev, "dev", ["developer"], session="fresh")
        assert dev.call_tool_raw("agent_inbox", dict(mail, ack=[ack]))["isError"]
        assert dev.call_tool("agent_inbox", dict(mail, session="fresh"))["unread"] == 0
        limit = dict(work("dev", "take", id=1, max_handoffs=2), session="fresh")
        assert "handoff limit" in dev.call_tool_raw("agent_work", limit)["content"][0]["text"]
        assert dev.call_tool("agent_work", dict(work("dev", "take", max_handoffs=2), session="fresh")) is None
        timeline = qa.call_tool("team_status", dict(P, id=1, timeline=True))
        assert [e["agent"] for e in timeline["entries"]] == ["dev", "other"]
        assert timeline["totals"]["handoffs"] == 2
        assert timeline["totals"]["fully_reported"]["cost_microusd"] is None
        assert "s-dev" not in json.dumps(timeline)
        assert cli("agent", "team", PROJECT, "--timeline", "--id", "1")["entries"] == timeline["entries"]
        assert qa.call_tool_raw("team_status", dict(P, timeline=True, stats=True))["isError"]
        assert dev.call_tool("task_get", dict(P, id=1))["status"] == "pending"
        print("COORDINATION OK: concurrent intent, help, delivery, restart, retry, stale session, limits, timeline")


def compare(exe, baseline, root):
    """Same files, registration and addressed workload for both read paths."""
    sample = root / "sample"
    with connected(baseline, sample) as client:
        client.call_tool("project_create", {"name": PROJECT})
        register(client, "dev", ["developer"])
        for task in range(1, 13):
            create(client, "Card " + str(task))
            client.call_tool("task_comment_add", addressed(task, "other", recipient="another"))
            if task in (2, 6, 12):
                client.call_tool("task_comment_add", addressed(task, "review"))
    timings = {"feeds": [], "inbox": []}
    results = {}
    for run in range(5):
        for mode in (("feeds", "inbox") if run % 2 == 0 else ("inbox", "feeds")):
            data = root / f"{mode}-{run}"
            shutil.copytree(sample, data)
            with connected(baseline if mode == "feeds" else exe, data) as client:
                start = len(client.raw_lines)
                tick = time.perf_counter()
                if mode == "feeds":
                    rows = []
                    for task in range(1, 13):
                        page = client.call_tool("task_comments_read", dict(P, id=task, recipient="dev", after_id=0))
                        rows.extend((task, item["id"], item["text"]) for item in page["comments"])
                else:
                    page = client.call_tool("agent_inbox", worker("dev"))
                    rows = [(m["task_id"], m["comment_id"], m["text"]) for m in page["items"]]
                timings[mode].append(1000 * (time.perf_counter() - tick))
                assert rows == [(n, 2, "Проверь округление") for n in (2, 6, 12)]
                raw = client.raw_lines[start:]
                measured = {"calls": len(raw), "response_bytes": sum(map(len, raw))}
                if mode == "inbox":
                    ack = [dict(task_id=t, comment_id=c) for t, c, _ in rows]
                    assert client.call_tool("agent_inbox", dict(worker("dev"), ack=ack))["unread"] == 0
                    measured["with_ack_bytes"] = sum(map(len, client.raw_lines[start:]))
                if mode in results:
                    assert results[mode] == measured, (results[mode], measured)
                results[mode] = measured
    for mode, values in timings.items():
        results[mode]["median_read_ms"] = round(statistics.median(values), 2)
        results[mode]["range_read_ms"] = [round(min(values), 2), round(max(values), 2)]
    assert results["feeds"]["calls"] == 12 and results["inbox"]["calls"] == 1
    print(json.dumps(results, sort_keys=True))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, default=Path(DEFAULT_EXE))
    parser.add_argument("--baseline", type=Path, help="Optional pre-change binary for the legacy read path")
    parser.add_argument("--board", type=int, help="Serve the isolated fixture until Enter")
    args = parser.parse_args()
    if args.board is not None and (args.board == 7878 or not 1024 <= args.board <= 65535):
        parser.error("choose a free test port other than 7878")
    with tempfile.TemporaryDirectory(prefix="taskcraft-coordination-") as directory:
        base = Path(directory)
        os.environ["TASKCRAFT_LOCAL_DIR"] = str(base / "local")
        probe(args.exe.resolve(), base / "team", args.board)
        if args.board is None:
            delivery_retry(args.exe.resolve(), base / "delivery")
            compare(args.exe.resolve(), (args.baseline or args.exe).resolve(), base)
