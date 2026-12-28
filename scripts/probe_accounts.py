"""Six projects, two data roots, one local spending limit, fake clients only."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from probe_mcp import DEFAULT_EXE


def probe(exe, root):
    local = root / "local"
    local.mkdir()
    config = root / "models.json"
    endpoint = "https://pay.invalid/v1"
    settings = local / "accounts.json"
    policy = {"accounts": {"shared": {"limit_microusd": 10000, "endpoints": [endpoint]}}}
    settings.write_text(json.dumps(policy), encoding="utf-8")
    def model(url=endpoint, name="model", tier="cheap"):
        config.write_text(json.dumps(dict(version=1, providers={"api": {"kind": "openai", "base_url": url}},
            models={"fixture": {"provider": "api", "model": name, "tier": tier}},
            roles={}, defaults=dict(chain=["fixture"], max_attempts=1))), encoding="utf-8")
    model()
    roots = [root / "db1", root / "db2"]
    def cli(*args, db=0, fail=False):
        result = subprocess.run([exe, "--data-dir", roots[db], "--model-config", config, *args], cwd=root,
                                env=dict(os.environ, TASKCRAFT_LOCAL_DIR=str(local)),
                                capture_output=True, encoding="utf-8", timeout=30)
        if fail is not None:
            assert bool(result.returncode) == fail, (args, result.stderr[:300], result.stdout[:200])
        return result.stdout.strip() if not result.returncode else result.stderr

    def account(db=0):
        return json.loads(cli("agent", "accounts", db=db))["accounts"]["shared"]

    def budget(i):
        return json.loads(cli("agent", "budget", "p" + str(i), db=i % 2))

    def launch(i, cost, ceiling=7000, expected=False):
        project = "p" + str(i)
        work = root / project
        work.mkdir(exist_ok=True)
        marker = work / "sent"
        assert not marker.exists()
        report = {"type": "result", "structured_result": dict(outcome="done",
                  summary="Synthetic result", checks=[], risks=[]), "usage": {"input_tokens": 2, "output_tokens": 2}}
        if cost is not None:
            report["total_cost_usd"] = cost / 1_000_000
        (work / "client.py").write_text("import sys\nfrom pathlib import Path\nsys.stdin.read()\n"
            "Path('sent').touch()\nprint(" + repr(json.dumps(report)) + ")\n", encoding="utf-8")
        if os.name == "nt":
            binary = work / "client.cmd"
            binary.write_text('@echo off\n"' + sys.executable + '" -B client.py\n', encoding="utf-8")
        else:
            binary = work / "client.sh"
            binary.write_text("#!/bin/sh\nexec python3 -B client.py\n", encoding="utf-8")
            binary.chmod(0o700)
        extra = ["--reserve-microusd", str(ceiling)] if ceiling else []
        out = cli("agent", "run", project, "--task", "1", "--agent-id", "tester", "--role",
                  "developer", "--strict-report", "--once", "--workdir", work, "--qwen-bin", binary,
                  *extra, db=i % 2, fail=False if expected else None)
        assert marker.exists() == expected, (i, out[:340])
        return out

    assert account()["remaining_microusd"] == 10000
    for i in range(6):
        project = "p" + str(i)
        cli("project", "create", project, db=i % 2)
        cli("task", "create", project, "Check", "--status", "pending", "--work-type", "development", db=i % 2)
        cli("agent", "budget", project, "--limit-microusd", "10000", db=i % 2)
    launch(0, 4000, expected=True)
    assert budget(0)["known_microusd"] == 4000
    assert account(1)["remaining_microusd"] == 6000
    for i in range(1, 6):
        launch(i, 0)
        assert budget(i)["reserved_microusd"] == 0
    print("OK one priced call, five refused over shared limit, no project hold leaked")

    launch(1, None, ceiling=5000, expected=True)
    blocked = account()
    assert blocked["remaining_microusd"] is None and blocked["blocked"]
    assert "p1" not in json.dumps(blocked)
    row, = account(1)["unresolved"]
    call = row["id"]
    launch(2, 0, ceiling=500)
    args = ("agent", "accounts", "--settle", call, "--cost-microusd")
    cli(*args, "2000", fail=True)
    cli("agent", "budget", "p1", "reconcile", "--id", "1", "--attempt", str(row["attempt"]),
        "--event-id", row["event"], "--cost-microusd", "2000", db=1)
    cli(*args, "0", db=1, fail=True)
    assert account()["remaining_microusd"] is None
    cli(*args, "2000", db=1)
    cli(*args, "2000", db=1)
    cli(*args, "2001", db=1, fail=True)
    assert account()["remaining_microusd"] == 4000
    assert budget(1)["known_microusd"] == 2000 and not budget(1)["blocked"]
    print("OK unpriced blocks retries, correct-root reconciliation is idempotent and fills both budgets")

    cli("agent", "budget", "p2", "--limit-microusd", "1")
    launch(2, 0, ceiling=2000)
    assert account()["remaining_microusd"] == 4000 and not account()["unresolved"]
    launch(3, 0, ceiling=None)
    policy["accounts"]["shared"]["endpoints"].extend([
        "https://openrouter.ai/api/v1", "https://token-plan.maas.qwencloudapi.com/compatible-mode/v1"])
    settings.write_text(json.dumps(policy), encoding="utf-8")
    model("https://openrouter.ai/api/v1", "example/model:free", "free")
    launch(3, 0, ceiling=10)
    model("https://token-plan.maas.qwencloudapi.com/compatible-mode/v1")
    launch(4, 0, ceiling=10)
    model("https://other.invalid/v1")
    launch(5, 0, ceiling=10)
    settings.write_text('{"accounts":{},"bad":true}', encoding="utf-8")
    cli("agent", "accounts", fail=True)
    model()
    settings.write_text(json.dumps(policy), encoding="utf-8")
    launch(5, 1000, ceiling=1500, expected=True)
    assert account()["remaining_microusd"] == 3000
    print("OK second reservation rejected safely, no silent fallback, ordinary runner rejects free and subscription")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=DEFAULT_EXE)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="taskcraft-accounts-") as directory:
        probe(args.exe.resolve(strict=True), Path(directory))
