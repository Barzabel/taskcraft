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
        print("Peer requests passed: two active workers, restart, retry, ACK, fencing, "
              "concurrent close and local CLI. No coordinator messages.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, default=Path(DEFAULT_EXE))
    with tempfile.TemporaryDirectory(prefix="taskcraft-peers-") as folder:
        probe(parser.parse_args().exe.resolve(), Path(folder))
