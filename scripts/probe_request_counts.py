"""Verify request counts and one charge per usage event on disposable CLI/MCP projects."""
import argparse
import json
import os
import subprocess
import tempfile
import time
from pathlib import Path
from unittest.mock import patch

from probe_coordination import DEFAULT_EXE, P, PROJECT, connected, create, register, work
from probe_runner import fake_qwen, offline_config


LIMIT = 10**12
UNKNOWN = (None, None)


def counts(row):
    values = row["provider_requests"], row["classifier_requests"]
    assert all(v is None or type(v) is int for v in values), row
    return values


def check_totals(row, calls, known, full, cost):
    assert row["calls"] == calls and row["cost_microusd"] == cost, row
    assert counts(row) == known and counts(row["fully_reported"]) == full, row
    for key, amount, total in zip(("provider_requests", "classifier_requests"), known, full):
        coverage = row["calls_with_" + key]
        assert 0 <= coverage <= calls, row
        assert (coverage > 0) == (amount is not None), row
        assert (coverage == calls > 0) == (total is not None), row


def probe_usage(exe, root):
    data = root / "data"

    def cli(*args, fail=False):
        proc = subprocess.run([exe, "agent", *args], capture_output=True, encoding="utf8", timeout=20)
        assert proc.returncode in ((1, 2) if fail else (0,)), (args, proc.stdout, proc.stderr)
        if not fail:
            return json.loads(proc.stdout)

    def request(op, event, **fields):
        return work("dev", op, id=1, attempt=1, event_id=event, **fields)

    def check(client, n, known, full, cost):
        stats = client.call_tool("team_status", dict(P, stats=True))
        timeline = client.call_tool("team_status", dict(P, timeline=True, id=1))
        for row in (stats["totals"], *stats["agents"], *stats["models"], timeline["totals"],
                    cli("stats", PROJECT)["totals"]):
            check_totals(row, n, known, full, cost)
        observed = timeline["entries"][0]["observed"]["calls"]
        assert observed["count"] == n and counts(observed) == full, observed
        return observed

    usage = ["work", PROJECT, "--agent", "dev", "--session", "s-dev", "usage",
             "--id", "1", "--attempt", "1", "--event-id"]
    original = request("usage", "bill", provider_requests=6, classifier_requests=3)
    replay = [*usage, "bill", "--provider-requests", "6", "--classifier-requests", "3"]
    settle = ["budget", PROJECT, "reconcile", "--id", "1", "--attempt", "1", "--event-id"]
    reconcile = [*settle, "bill", "--cost-microusd", "7"]
    with connected(exe, data) as client:
        client.call_tool("project_create", {"name": PROJECT})
        cli("budget", PROJECT, "--limit-microusd", "100")
        register(client, "dev", ["developer"])
        create(client, "Request counters")
        client.call_tool("agent_work", work("dev", "take", id=1))
        check(client, 0, UNKNOWN, UNKNOWN, None)
        client.call_tool("agent_work", request("reserve", "bill", max_microusd=20))
        for provider, classifier in [(None, 0), (1, 2), (LIMIT + 1, 0), (LIMIT, LIMIT + 1),
                                     (-1, 0), (1, -1), (0.5, 0), (1, 0.5)]:
            fields = {"classifier_requests": classifier}
            if provider is not None:
                fields["provider_requests"] = provider
            result = client.call_tool_raw("agent_work", request("usage", "bill", **fields))
            assert result["isError"], (fields, result)
            cli(*usage, "bill", *(f"--{k.replace('_', '-')}={v}" for k, v in fields.items()), fail=True)
        client.call_tool("agent_work", original)
        cli(*replay)
        before = check(client, 1, (6, 3), (6, 3), None)
        budget = client.call_tool("team_status", dict(P, budget=True))
        assert budget["unknown_calls"] == 1 and budget["known_microusd"] == 0, budget
        assert budget["reserved_microusd"] == 20 and budget["blocked"], budget

    cli(*reconcile)
    with connected(exe, data) as client:
        for tokens in (False, True):
            if tokens:
                cli(*reconcile, "--input-tokens", "11", "--output-tokens", "5")
            cli(*replay)
            client.call_tool("agent_work", original)
            cli(*replay, "--cost-microusd", "8", fail=True)
            for provider, classifier in [(7, 3), (6, 0), (6, None)]:
                changed = request("usage", "bill", provider_requests=provider, classifier_requests=classifier)
                client.expect_tool_error("agent_work", changed, "conflicting usage for this event id")
            assert check(client, 1, (6, 3), (6, 3), 7) == before
            totals = cli("stats", PROJECT)["totals"]
            assert totals["input_tokens"] == (11 if tokens else None), totals
            assert totals["output_tokens"] == (5 if tokens else None), totals
            budget = client.call_tool("team_status", dict(P, budget=True))
            assert budget["priced_calls"] == 1 and budget["known_microusd"] == 7, budget
            assert budget["remaining_microusd"] == 93 and not budget["unresolved"], budget

        for n, (event, flags, known, full) in enumerate([
            ("zero", ["--provider-requests", "0", "--classifier-requests", "0"], (6, 3), (6, 3)),
            ("max", ["--provider-requests", str(LIMIT), "--classifier-requests", str(LIMIT)],
             (LIMIT + 6, LIMIT + 3), (LIMIT + 6, LIMIT + 3)),
            ("partial", ["--provider-requests", "2"], (LIMIT + 8, LIMIT + 3), (LIMIT + 8, None)),
            ("legacy", ["--failed"], (LIMIT + 8, LIMIT + 3), UNKNOWN),
        ], start=2):
            client.call_tool("agent_work", request("reserve", event, max_microusd=1))
            cli(*usage, event, "--cost-microusd", "0", *flags)
            check(client, n, known, full, 7)
        totals = cli("stats", PROJECT)["totals"]
        assert totals["calls_with_provider_requests"] == 4, totals
        assert totals["calls_with_classifier_requests"] == 3, totals

        # Late receipts can fill gaps but cannot overwrite even failed calls or leak partial changes.
        before = check(client, 5, (LIMIT + 8, LIMIT + 3), UNKNOWN, 7)
        time.sleep(1.05)  # Ensure a timestamp rewrite would be visible at one-second precision.
        late = [*settle, "legacy", "--cost-microusd", "0", "--provider-requests", "5"]
        cli(*late, "--classifier-requests", "6", fail=True)
        cli(*settle, "legacy", "--cost-microusd", "1", "--provider-requests", "5", fail=True)
        assert cli("stats", PROJECT)["totals"]["provider_requests"] == LIMIT + 8
        cli(*late)
        cli(*late, "--classifier-requests", "3")
        cli(*late, "--classifier-requests", "3")
        cli(*late, "--classifier-requests", "2", "--input-tokens", "8", "--output-tokens", "9", fail=True)
        assert cli("stats", PROJECT)["totals"]["token_calls"] == 1
        partial = [*settle, "partial", "--cost-microusd", "0", "--provider-requests"]
        cli(*partial, "3", "--classifier-requests", "1", fail=True)
        cli(*partial, "2", "--classifier-requests", "1")
        client.call_tool("agent_work", request("usage", "legacy", failed=True, cost_microusd=0))
        cli(*usage, "partial", "--cost-microusd", "0", "--provider-requests", "2")
        complete = (LIMIT + 13, LIMIT + 7)
        after = check(client, 5, complete, complete, 7)
        assert after["last_recorded_at"] == before["last_recorded_at"], after

        # A recovered reservation is a charge, but never an agent-reported event.
        for event in ("cancel", "pending"):
            client.call_tool("agent_work", request("reserve", event, max_microusd=10))
        cli(*settle, "cancel", "--not-started", "--provider-requests", "0", fail=True)
        cli(*settle, "cancel", "--not-started")
        pending = [*settle, "pending", "--cost-microusd", "4"]
        cli(*pending, "--provider-requests", str(LIMIT + 1), fail=True)
        cli(*pending, "--classifier-requests", "0", fail=True)
        assert cli("budget", PROJECT)["pending_calls"] == 1
        receipt = [*pending, "--provider-requests", "2", "--classifier-requests", "0"]
        settled = cli(*receipt)
        assert cli(*receipt) == settled
        cli(*settle, "pending", "--not-started", fail=True)
        timeline = client.call_tool("team_status", dict(P, timeline=True, id=1))
        recovered = (LIMIT + 15, LIMIT + 7)
        check_totals(timeline["totals"], 6, recovered, recovered, 11)
        assert timeline["entries"][0]["observed"]["calls"] == dict(after, recovered_reservations=1)
        budget = cli("budget", PROJECT)
        assert budget["remaining_microusd"] == 89 and not budget["unresolved"], budget


def probe_runner(exe, root):
    data = root / "data"
    launcher = fake_qwen(root)
    cfg = offline_config(root, ["offline"])
    done = json.dumps(dict(outcome="done", summary="Offline test", checks=[], risks=[]))
    receipt = dict(type="result", result=done, total_cost_usd=0.000007)
    child = dict(receipt, parent_tool_use_id="child", usage=dict(provider_requests=97, classifier_requests=96))
    models = {"offline": {"api": {"totalRequests": 4}}, "classifier": {"api": {"totalRequests": 2}}}
    usage = dict(provider_requests=6, classifier_requests=3)

    with connected(exe, data) as client:
        client.call_tool("project_create", {"name": PROJECT})

        def run(name, reply, expected, *, stream=False, interrupted=False, cost=7):
            task = create(client, name)["id"]
            (root / "reply").write_text(reply, encoding="utf8")
            cmd = [exe, "--model-config", cfg, "agent", "run", PROJECT, "--role", "developer",
                   "--agent-id", "runner", "--once", "--task", str(task), "--workdir", root,
                   "--qwen-bin", launcher, "--strict-report"]
            proc = subprocess.run(cmd + (["--stream-recovery"] if stream else []),
                                  capture_output=True, timeout=30)
            assert proc.returncode == int(interrupted), (name, proc.stderr)
            timeline = client.call_tool("team_status", dict(P, timeline=True, id=task))
            check_totals(timeline["totals"], 1, expected, expected, cost)
            calls = timeline["entries"][0]["observed"]["calls"]
            assert counts(calls) == expected and calls["count"] == 1, (name, calls)

        explicit = dict(receipt, usage=usage)
        regular = json.dumps(explicit)
        run("Explicit counts in a closed array", json.dumps([child, explicit]), (6, 3))
        zero = dict(provider_requests=0, classifier_requests=0)
        run("Reported zero", json.dumps(dict(receipt, usage=zero)), (0, 0))
        run("No counters", json.dumps(receipt), UNKNOWN)
        native = dict(receipt, stats=dict(models=models))
        run("Ignore child and model names", json.dumps(child) + "\n" + json.dumps(native), (6, None), stream=True)
        run("Matching sources", json.dumps(dict(native, usage=usage)), (6, 3))
        run("Contradictory sources", json.dumps(dict(native, usage=dict(usage, provider_requests=8))), UNKNOWN)
        run("Incomplete stats", json.dumps(dict(receipt, stats=dict(models=dict(models, extra={})))), UNKNOWN)
        run("Invalid subset", json.dumps(dict(receipt, usage=dict(usage, classifier_requests=7))), (6, None))
        # A complete receipt confirms its price, but the open array cannot attest to the final count.
        run("Receipt in interrupted array", "[" + regular, UNKNOWN, interrupted=True)
        run("Truncated terminal event", json.dumps(child) + "\n" + regular[:-1], UNKNOWN,
            stream=True, interrupted=True, cost=None)
        run("Duplicate terminal event", json.dumps([explicit, explicit]), UNKNOWN, interrupted=True, cost=None)
        run("Counts without price", json.dumps(dict(type="result", result=done, usage=usage)),
            (6, 3), stream=True, cost=None)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=DEFAULT_EXE)
    args = parser.parse_args()
    for probe in (probe_usage, probe_runner):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with patch.dict(os.environ, TASKCRAFT_LOCAL_DIR=str(root / "local"),
                            TASKCRAFT_DATA_DIR=str(root / "data")):
                probe(args.exe.resolve(), root)
    print("Request counts OK: CLI, MCP, budget reconciliation and offline Qwen")
