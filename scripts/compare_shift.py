"""Paired offline TaskCraft measurements on disposable projects.

Checkpoint replies are received by the harness and deliberately discarded.
Count one false alert per affected card in the final observer snapshot.
Cold recovery knows the task IDs, actor/session and request/reply convention,
but no local message journal. The legacy reader directly scans the known cards.
A different search strategy or retained journal could cost less. Only successful
MCP tools/call results used for recovery count, serialized once as compact UTF-8
JSON, excluding setup, protocol envelopes, duplicate text and postconditions.
"""
import argparse
import hashlib
import json
import os
import subprocess
import tempfile
import time
from concurrent.futures import ProcessPoolExecutor
from datetime import datetime
from pathlib import Path
from unittest.mock import patch

from probe_coordination import P, PROJECT, connected, worker
from probe_runner import fake_qwen, offline_config
from probe_team_load import act, create, team

WAIT = 77
TASKS = 12
RETRIES = 3
TTL = 60


def check(condition, reason):
    if not condition:
        raise RuntimeError(reason)


def seed_requests(client, typed):
    def post(task, author, recipient, kind, text, **fields):
        if typed:
            fields.update(session="s-" + author, exchange=kind)
        return client.call_tool("task_comment_add", dict(
            P, id=task, author=author, role="developer", recipient=recipient,
            client_message_id=kind, text=text, **fields))["id"]

    ack = []
    expected = []
    for i in range(TASKS):
        task = create(client, f"Check {i}")
        text = f"Request: check invoice {i}"
        message = post(task, "a", "b", "request", text)
        ack.append(dict(task_id=task, comment_id=message))
        if i % 3 == 0:
            post(task, "b", "a", "answer", "Answer: verified", reply_to=message)
        else:
            expected.append((task, message, text))
    check(client.call_tool("agent_inbox", worker("b"))["unread"] == TASKS, "missing requests")
    seen = client.call_tool("agent_inbox", dict(worker("b"), ack=ack))
    check(seen["unread"] == 0, "ack incomplete")
    return [row["task_id"] for row in ack], expected


def recover(client, tasks, typed):
    sizes = []

    def read(name, arguments):
        result = client.call_tool(name, arguments)
        sizes.append(len(json.dumps(result, separators=(",", ":"), ensure_ascii=False).encode("utf8")))
        return result

    if typed:
        page = read("agent_inbox", dict(worker("b"), limit=TASKS))
        requests = page["requests"]
        check(page["unread"] == 0 and requests["incoming"] == len(requests["items"]), "incomplete inbox")
        found = [(item["task_id"], item["comment_id"], item["text"]) for item in requests["items"]]
    else:
        found = []
        for task in tasks:
            comments = read("task_comments_read", dict(P, id=task))["comments"]
            answered = {c["reply_to"] for c in comments if c["author"] == "b" and c["text"].startswith("Answer:")}
            found.extend((task, c["id"], c["text"]) for c in comments if c["recipient"] == "b"
                         and c["text"].startswith("Request:") and c["id"] not in answered)
    return found, dict(tool="agent_inbox" if typed else "task_comments_read",
                       calls=len(sizes), result_bytes=sum(sizes), recovered=len(found))


def lease_time(client, task):
    row = client.call_tool("task_get", dict(P, id=task))
    claimed, expiry = (datetime.fromisoformat(row[k].replace("Z", "+00:00"))
                       for k in ("claimed_at", "lease_until"))
    return int((expiry - claimed).total_seconds())


def mcp_trial(exe, modern, root, timings):
    with team(exe, root) as (admin, _, _, _):
        tools = admin.request("tools/list", {})["tools"]
        schema = next(t["inputSchema"] for t in tools if t["name"] == "task_comment_add")
        check(("exchange" in schema["properties"]) == modern, "expected legacy --before and typed --after")
        tasks, expected = seed_requests(admin, modern)
        task = create(admin, "Checkpoint")
        act(admin, "a", "take", id=task, lease_ttl=TTL)
        initial = lease_time(admin, task)
        check(initial == TTL, "unexpected initial lease")
        fields = dict(id=task, attempt=1, note="Reviewed totals")
        if modern:
            fields.update(client_checkpoint_id="review")
        # Timestamps in task_get have one-second resolution.
        time.sleep(2)
        act(admin, "a", "checkpoint", **fields)
        written = lease_time(admin, task)
        check(written > initial, "first checkpoint did not renew lease")

    # All seeding stdio processes have exited. Recovery cannot consult the oracle.
    with connected(exe, root / "projects") as cold:
        found, recovery = recover(cold, tasks, modern)
        check(sorted(found) == sorted(expected), "wrong open request IDs or text")
        check(cold.call_tool("agent_inbox", worker("b"))["unread"] == 0, "ack lost on restart")
        time.sleep(2)
        for _ in range(RETRIES):
            act(cold, "a", "checkpoint", **fields)
        replayed = lease_time(cold, task)
        check(replayed == written if modern else replayed > written, "unexpected replay renewal")
        lease = dict(initial_s=initial, first_renewed=written > initial, retries_renewed=replayed > written)
        if timings:
            lease.update(first_extension_s=written - initial, retries_extension_s=replayed - written)
        detail = cold.call_tool("team_status", dict(P, id=task))
        attempt, = detail["attempts"]
        records = len(attempt["notes"])
        check(records == (1 if modern else RETRIES + 1) and attempt["notes"] == [fields["note"]] * records,
              "unexpected checkpoint history")
        alerts = [item for item in cold.call_tool("agent_sync", worker("b"))["attention"]
                  if item["id"] == task and item["reason"] == "progress"]
        check(len(alerts) == int(not modern) and all(
            item["progress_alert"]["kind"] == "repeated_checkpoint" for item in alerts), "unexpected progress alerts")
    return dict(recovery=recovery, checkpoint=dict(records=records, false_alerts=len(alerts), lease=lease))


def wait_trial(exe, planned):
    # Separate Python processes because team() sets process-wide data directories.
    with tempfile.TemporaryDirectory(prefix="shift-wait-") as directory:
        root = Path(directory)
        with team(exe, root) as (admin, _, _, _):
            gate = create(admin, "Gate", owner="a")
            act(admin, "a", "take", id=gate)
            target = create(admin, "Target", blocked_by=[gate])
            config = offline_config(root, ["offline"])
            (root / "reply").write_text(json.dumps(dict(
                type="result", structured_result=dict(outcome="done", summary="Fixture completed"))))
            mode = ["--plan", str(target), "--deadline-secs", "120"] if planned else ["--once"]
            command = [exe, "--model-config", config, "agent", "run", PROJECT,
                       "--agent-id", "runner", "--role", "developer", "--strict-report",
                       "--workdir", root, "--qwen-bin", fake_qwen(root), *mode]
            start = time.monotonic()
            with subprocess.Popen(command, cwd=root, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
                try:
                    try:
                        child.communicate(timeout=WAIT)
                        first_exit = round(time.monotonic() - start, 3)
                        check(child.returncode == 0, "runner failed before gate")
                    except subprocess.TimeoutExpired:
                        first_exit = None
                    time.sleep(max(0, WAIT - (time.monotonic() - start)))
                    check(not admin.call_tool("team_status", dict(P, id=target))["attempts"],
                          "target taken before gate")
                    delay = time.monotonic() - start
                    act(admin, "a", "finish", id=gate, attempt=1, result="Ready")
                    if first_exit is None:
                        child.communicate(timeout=30)
                        check(child.returncode == 0, "runner failed after gate")
                    else:
                        subprocess.run(command, cwd=root, capture_output=True, timeout=30, check=True)
                finally:
                    if child.poll() is None:
                        child.kill()
            elapsed = time.monotonic() - start
            attempt, = admin.call_tool("team_status", dict(P, id=target))["attempts"]
            check(attempt["agent"] == "runner" and attempt["calls"] == 1 and (root / "capture").exists(),
                  "expected exactly one offline call")
            check(admin.call_tool("task_get", dict(P, id=target))["status"] == "completed",
                  "target not completed")
            check(delay >= WAIT and (first_exit is None) == planned, "unexpected wait behavior")
            return dict(mode=mode, gate_s=round(delay, 3), first_exit_before_gate_s=first_exit,
                        elapsed_s=round(elapsed, 3), restarts=int(first_exit is not None), calls=attempt["calls"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--before", type=Path, required=True)
    parser.add_argument("--after", type=Path, required=True)
    parser.add_argument("--real-wait", action="store_true", help="also hold both targets for 77 seconds")
    args = parser.parse_args()
    binaries = [args.before.resolve(strict=True), args.after.resolve(strict=True)]
    result = dict(method=dict(
        checkpoint="One send plus three retries. Discard replies. Count final observer alerts per card.",
        lease="Read task expiry 2s after take at first write, then after retries at least 2s later. No expiry wait.",
        recovery="12 known tasks, one acknowledged request per task, four answered. No local journal.",
        bytes="Compact UTF-8 JSON of recovery tool results only, excluding protocol and setup.",
        limitation="A local message journal or different search strategy may require fewer reads.",
        wait="Only the target becomes eligible. Restart an exited worker once the dependency clears."
    ))
    # Restrict child environments to interpreter, OS and temporary directory settings.
    keep = {"PATH", "PATHEXT", "COMSPEC", "SYSTEMROOT", "WINDIR", "TEMP", "TMP", "TMPDIR",
            "LANG", "LC_ALL", "LD_LIBRARY_PATH", "DYLD_LIBRARY_PATH"}
    clean = {k: v for k, v in os.environ.items() if k.upper() in keep}
    labels = ["before", "after"]
    with patch.dict(os.environ, clean, clear=True), tempfile.TemporaryDirectory(prefix="shift-") as temp:
        for label, exe in zip(labels, binaries):
            root = Path(temp) / label
            os.environ["TASKCRAFT_LOCAL_DIR"] = str(root / "local")
            version = subprocess.check_output([exe, "--version"], text=True, timeout=10).strip()
            digest = hashlib.sha256(exe.read_bytes()).hexdigest()
            result[label] = dict(version=version, sha256=digest, wait=None,
                                 **mcp_trial(exe, label == "after", root, args.real_wait))
        if args.real_wait:
            with ProcessPoolExecutor(max_workers=2) as pool:
                for label, trial in zip(labels, pool.map(wait_trial, binaries, [False, True])):
                    result[label]["wait"] = trial
    print(json.dumps(result, sort_keys=True, indent=2))


if __name__ == "__main__":
    main()
