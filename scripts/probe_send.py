"""Black-box checks for short assignments. Never read credentials or call a provider."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile

from probe_mcp import DEFAULT_EXE


def probe(exe, root):
    local = root / "machine"
    data = root / "db"
    local.mkdir()
    data.mkdir()
    env = dict(os.environ, TASKCRAFT_LOCAL_DIR=str(local))
    env.pop("OPENROUTER_API_KEY", None)

    def cli(*args, body=None, refused=False):
        result = subprocess.run([exe, "--data-dir", data, *args], env=env, cwd=root,
                                input=json.dumps(body) if body else None, capture_output=True,
                                encoding="utf-8", timeout=40)
        assert bool(result.returncode) == refused, (args, result.stderr[:280])
        return result.stdout

    cli("project", "create", "tiny")
    cli("task", "create", "tiny", "PRIVATE_GOAL", "--description", "NEVER_INCLUDE", "--status", "pending")

    def preview(req, refused=False):
        raw = cli("agent", "assist", "tiny", "1", body=req, refused=refused)
        return None if refused else json.loads(raw)

    def send(body, packet, client="http", refused=False):
        raw = cli("agent", "send", "tiny", "1", "--client", client, "--confirm", packet,
                  body=body, refused=refused)
        return None if refused else json.loads(raw)

    public = dict(action="prepare", route="free", purpose="tests", public=True,
                  question="Cover the inclusive boundary.", excerpt="valid(n) = n > 0")
    review = preview(dict(public, purpose="review"))
    tests = preview(public)
    assert tests["purpose"] == "tests" and tests["packet"] != review["packet"]
    assert "PRIVATE_GOAL" not in tests["text"] and "NEVER_INCLUDE" not in tests["text"]
    assert tests["max_microusd"] == 0
    proposal = preview(dict(public, purpose="proposal"))
    triage = preview(dict(public, purpose="triage"))
    assert review["model"] == triage["model"] == "nvidia/nemotron-3-nano-omni-30b-a3b-reasoning:free"
    assert tests["model"] == proposal["model"] == "nvidia/nemotron-3.5-super-vl:free"
    custom = preview(dict(public, purpose="review", model=tests["model"]))
    assert custom["model"] == tests["model"] and custom["packet"] != review["packet"]
    assert "только результат" in triage["text"] and "ответ и обоснование" not in triage["text"]
    assert "question" in triage["text"] and "excerpt" in triage["text"]
    assert len({tests["packet"], review["packet"], proposal["packet"], triage["packet"]}) == 4
    preview(dict(public, purpose="execute"), refused=True)
    preview(dict(public, model="openrouter/auto"), refused=True)
    preview(dict(public, public=False), refused=True)
    for alt in (dict(public, excerpt="valid(n) = n >= 0"), dict(public, purpose="review"),
                dict(public, model="openrouter/free"), dict(public, action="history")):
        send(alt, tests["packet"], refused=True)
    manual = dict(public, route="subscription", public=False)
    send(manual, preview(manual)["packet"], refused=True)
    print("OK preview binds model, exact text and assignment, no subscription automation")

    for client in ("http", "qwen"):
        failure = send(public, tests["packet"], client)
        assert not failure["ok"] and failure["status"] == "missing_key" and not failure["saved"]
    assert not preview({"action": "history"})["items"]
    assert not (local / "billing" / "ledger.json").exists()
    print("OK both transports stop before dispatch without a key, no free charge")

    paid = dict(public, route="paid", public=False)
    offer = preview(paid)
    assert "PRIVATE_GOAL" in offer["text"] and 0 < offer["max_microusd"] <= 50000
    low = dict(paid, reasoning_effort="low", max_tokens=1536)
    nano = dict(paid, model="mistralai/mistral-5-nano")
    large = dict(nano, max_tokens=3072)
    settings = [preview(body) for body in (low, nano, large)]
    assert len({view["packet"] for view in (offer, *settings)}) == 4
    for view, cap in zip(settings, (1536, 1536, 3072)):
        assert view["max_tokens"] == cap and view["reasoning_effort"] == "low"
        assert view["text"] == offer["text"] and view["max_microusd"] == offer["max_microusd"]
    for change in (low, nano, large):
        send(change, offer["packet"], refused=True)
    for bad in (dict(paid, model="example/unknown"), dict(paid, max_tokens=3072),
                dict(low, max_tokens=4096), dict(nano, reasoning_effort="high"),
                dict(public, reasoning_effort="low"), dict(manual, max_tokens=1536)):
        preview(bad, refused=True)
    print("OK confirmed model, effort and token limit are bound to each paid packet")
    send(paid, offer["packet"], refused=True)
    (local / "accounts.json").write_text(json.dumps({"accounts": {"shared": {
        "limit_microusd": 2000000, "endpoints": ["https://openrouter.ai/api/v1"]
    }}}), encoding="utf-8")
    cli("agent", "budget", "tiny", "--limit-microusd", "1")
    send(paid, preview(paid)["packet"], refused=True)
    cli("agent", "budget", "tiny", "--limit-microusd", "100000")
    failure = send(paid, preview(paid)["packet"])
    assert not failure["ok"] and failure["status"] == "missing_key"
    for packet, body in zip(settings, (low, nano, large)):
        failed = send(body, packet["packet"])
        assert failed["status"] == "missing_key" and failed["cost_microusd"] == 0
    assert not preview({"action": "history"})["items"]
    project = json.loads(cli("agent", "budget", "tiny"))
    account = json.loads(cli("agent", "accounts"))["accounts"]["shared"]
    assert account["remaining_microusd"] == 2000000 and project["remaining_microusd"] == 100000
    assert not project["unresolved"] and not account["unresolved"]
    print("OK account required, project denial rolls back, no hold for missing key")

    result = dict(verdict="proposal", evidence="Use n = 0.", check="Expect true.")
    saved = preview(dict(public, action="save", packet=preview(public)["packet"], reply=result))
    assert saved["advisory"]
    preview(dict(public, action="save", purpose="review", packet=review["packet"], reply=result), refused=True)
    assert len(preview({"action": "history"})["items"]) == 1
    send(public, preview(public)["packet"], refused=True)
    print("OK advice only, a reviewed packet cannot be sent again")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=DEFAULT_EXE)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="taskcraft-send-") as directory:
        probe(args.exe.resolve(strict=True), Path(directory))
