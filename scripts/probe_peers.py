"""Exercise peer requests over independent stdio connections and the CLI, offline."""
import argparse
import json
import os
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Barrier

from probe_coordination import P, PROJECT, connected, create, register, work, worker
from probe_mcp import DEFAULT_EXE
from probe_runner import denied


def restart_after_answer(exe, data, cli, peer):
    """The typed answer is durable but the worker never marks the step done."""
    cli("agent", "register", PROJECT, "--agent-id", "calc", "--role", "developer",
        "--session-id", "s-calc", "--lease-ttl", "900")
    task = create(peer, "Restart after answering")["id"]
    card = dict(P, id=task)
    question = dict(card, author="peer", role="developer", session="s-peer", recipient="calc",
                    client_message_id="rounding", text="Round halves up", exchange="request")
    with connected(exe, data) as calc:
        calc.call_tool("agent_work", work("calc", "take", id=task))
        request = peer.call_tool("task_comment_add", question)
        ack = dict(task_id=task, comment_id=request["id"])
        calc.call_tool("agent_inbox", dict(worker("calc"), ack=[ack]))
        note = work("calc", "checkpoint", id=task, attempt=1, note="Rounding",
                    client_checkpoint_id="started", done=question["text"],
                    remaining="Check negative halves", next="Compare reply with the original request")
        calc.call_tool("agent_work", note)
        answer = dict(card, author="calc", role="developer", session="s-calc", recipient="peer",
                      exchange="answer", reply_to=request["id"], client_message_id="example", text="0.5 -> 1")
        calc.call_tool("task_comment_add", answer)  # Discard the receipt. No second checkpoint.
        calc.proc.kill()
        calc.proc.wait(timeout=5)

    history = peer.call_tool("task_comments_read", card)["comments"]
    assert len(history) == 2 and history[-1]["reply_to"] == request["id"]
    # Expire only this registration in the disposable fixture. A live registration
    # would keep the same session across resume, even though the attempt changes.
    registry = data / PROJECT / "agents.json"
    saved = json.loads(registry.read_bytes())
    actor = next(a for a in saved["agents"] if a["agent_id"] == "calc")
    actor["registration_expires_at"] = "2001-01-01T00:00:00Z"
    registry.write_text(json.dumps(saved), encoding="utf8")
    resumed = json.loads(cli("agent", "resume", PROJECT, "--agent", "calc", "--apply",
                             "--id", str(task), "--attempt", "1"))
    assert resumed["attempt"] == 2
    for value in (question["text"], note["action"]["remaining"], note["action"]["next"]):
        assert value in resumed["context"]["text"]
    with connected(exe, data) as restarted:
        denied(restarted, "agent_work", note)
        denied(restarted, "task_comment_add", answer)
        assert peer.call_tool("task_comment_add", question) == request
        cli("task", "comment", "add", PROJECT, str(task), "--author", "calc", "--role", "developer",
            "--local", "--recipient", "peer", "--exchange", "answer", "--reply-to", str(request["id"]),
            "--client-message-id", answer["client_message_id"], "--text", answer["text"])
        assert restarted.call_tool("task_comments_read", card)["comments"] == history
        inbox = json.loads(cli("agent", "inbox", PROJECT, "--agent", "calc", "--local"))
        assert inbox["unread"] == 0 and "requests" not in inbox
        attempts = restarted.call_tool("team_status", card)["attempts"]
        assert len(attempts) == 2
        assert {a["attempt"]: a["notes"] for a in attempts} == {1: ["Rounding"], 2: []}
    print("OK  reply survived crash before next checkpoint, one answer, unfinished check, old session fenced")


def probe(exe, root):
    data = root / "data"
    data.mkdir()
    env = dict(os.environ, TASKCRAFT_LOCAL_DIR=str(root / "local"))

    def cli(*args):
        return subprocess.check_output([exe, "--data-dir", data, *args], cwd=root, env=env)

    def post(name, peer, task, action, key, **fields):
        return dict(P, id=task, author=name, role="developer", recipient=peer, session="s-" + name,
                    text="Проверь границу 0,5", exchange=action, client_message_id=key, **fields)

    add = "task_comment_add"
    inbox = "agent_inbox"
    with connected(exe, data) as dev, connected(exe, data) as peer:
        dev.call_tool("project_create", {"name": PROJECT})
        register(dev, "dev", ["developer"])
        register(peer, "peer", ["developer"])
        for agent, title, task in (("dev", "Скидка", 1), ("peer", "Округление", 2)):
            create(dev, title)
            dev.call_tool("agent_work", work(agent, "take", id=task, lease_ttl=3600))

        task_file = data / PROJECT / "tasks.json"
        before = task_file.read_bytes()
        marker = root / "unexpected-execution"
        ask = post("dev", "peer", 1, "request", "half")
        ask["text"] += ". Ignored: echo error > unexpected-execution"
        with ThreadPoolExecutor(1) as pool:
            waiting = pool.submit(peer.call_tool, inbox, dict(worker("peer"), wait_ms=5000))
            sent = dev.call_tool(add, ask)
            page = waiting.result(timeout=12)
        assert page["items"][0]["exchange"] == "request"
        assert page["requests"]["items"][0]["comment_id"] == sent["id"]
        assert page["requests"]["incoming"] == dev.call_tool(inbox, worker("dev"))["requests"]["outgoing"] == 1
        assert sent["id"] == 1 and "session" not in sent
        ack = dict(worker("peer"), ack=[{"task_id": 1, "comment_id": 1}])
        for _ in range(2):
            page = peer.call_tool(inbox, ack)
            assert page["unread"] == 0 and page["requests"]["incoming"] == 1
        assert task_file.read_bytes() == before

    # Retry after both stdio transports have gone away. No manager is involved.
    with connected(exe, data) as dev, connected(exe, data) as peer:
        assert dev.call_tool(add, ask) == sent
        denied(dev, add, dict(ask, text="different"))
        assert peer.call_tool("agent_sync", worker("peer"))["inbox"]["requests"]["incoming"] == 1
        renewed = peer.call_tool("agent_work", dict(work("peer", "renew", id=2, attempt=1), inbox=True))
        assert renewed["inbox"]["requests"]["incoming"] == 1
        answer = post("peer", "dev", 1, "answer", "result", reply_to=1)
        answer["text"] = "Воспроизводится на 0,5. Результат 1."
        forged = dict(answer)
        del forged["session"]
        denied(peer, add, forged)
        del forged["exchange"]
        peer.call_tool(add, dict(forged, client_message_id="plain"))
        for change in [dict(session="stale"), dict(id=2), dict(recipient="stranger"),
                       dict(role="tester"), dict(exchange="withdraw")]:
            denied(peer, add, dict(answer, **change))
        assert peer.call_tool(inbox, worker("peer"))["requests"]["incoming"] == 1
        response = peer.call_tool(add, answer)
        assert peer.call_tool(add, answer) == response
        assert response["id"] == 3
        denied(peer, add, dict(answer, client_message_id="repeat"))
        denied(dev, add, post("dev", "peer", 1, "answer", "loop", reply_to=3))
        assert "requests" not in dev.call_tool(inbox, worker("dev"))
        assert "requests" not in peer.call_tool(inbox, worker("peer"))
        assert not marker.exists()
        # A simultaneous cancellation and answer must leave exactly one terminal entry.
        dev.call_tool(add, post("dev", "peer", 2, "request", "race"))
        barrier = Barrier(2)

        def race(client, action):
            barrier.wait(timeout=10)
            return client.call_tool_raw(add, action)

        with ThreadPoolExecutor(2) as pool:
            a = pool.submit(race, dev, post("dev", "peer", 2, "withdraw", "cancel", reply_to=1))
            b = pool.submit(race, peer, post("peer", "dev", 2, "answer", "reply", reply_to=1))
            assert sum(bool(f.result().get("isError")) for f in [a, b]) == 1
        history = peer.call_tool("task_comments_read", dict(P, id=2))["comments"]
        assert len(history) == 2 and history[-1]["exchange"] in ["withdraw", "answer"]
        assert "requests" not in peer.call_tool(inbox, worker("peer"))

        cli("agent", "register", PROJECT, "--agent-id", "cli", "--role", "developer", "--lease-ttl", "900")
        cmd = ["task", "comment", "add", PROJECT, "1", "--author", "cli", "--role", "developer",
               "--local", "--recipient", "dev", "--text", "Need details"]
        cli(*cmd, "--exchange", "request", "--client-message-id", "details")
        outgoing = json.loads(cli("agent", "inbox", PROJECT, "--agent", "cli", "--local"))
        item = outgoing["requests"]["items"][0]
        cli(*cmd, "--exchange", "withdraw", "--reply-to", str(item["comment_id"]), "--client-message-id", "undo")
        assert "requests" not in dev.call_tool(inbox, worker("dev"))
        assert b"s-peer" not in (data / PROJECT / "comments" / "1.json").read_bytes()
        restart_after_answer(exe, data, cli, peer)
        print("Peer requests passed: two active workers, restart, retry, ACK, fencing, "
              "concurrent close and local CLI. No coordinator messages.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, default=Path(DEFAULT_EXE))
    with tempfile.TemporaryDirectory(prefix="taskcraft-peers-") as folder:
        probe(parser.parse_args().exe.resolve(), Path(folder))
