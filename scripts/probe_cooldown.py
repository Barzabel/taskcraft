"""Exercise free cooldowns with six disposable projects and no network or credentials.

Seed only the local timing file a 429 would leave. Unit tests cover recording
actual transport outcomes. missing_key is the positive control for reaching
the transport here, never a successful model answer.
"""
import argparse
import json
import os
from pathlib import Path
import statistics
import subprocess
import tempfile
import time

from probe_mcp import DEFAULT_EXE


def probe(exe, root):
    local = root / "machine"
    folder = local / "free-limits"
    folder.mkdir(parents=True)
    (local / "station.json").write_text('{"wait_secs":8}', encoding="utf-8")
    env = dict(os.environ, TASKCRAFT_LOCAL_DIR=str(local))
    for key in ("OPENROUTER_API_KEY", "QWENCLOUD_TOKEN_PLAN_API_KEY", "OPENAI_API_KEY", "DEEPSEEK_API_KEY"):
        env.pop(key, None)
    a, b = root / "a", root / "b"
    for db in (a, b):
        db.mkdir()

    def cli(db, *args, body=None, fail=False):
        result = subprocess.run([exe, "--data-dir", db, *args], env=env, cwd=root,
                                input=json.dumps(body) if body else None,
                                capture_output=True, encoding="utf-8", timeout=15)
        assert bool(result.returncode) == fail, (args, result.stderr[:240])
        if not fail and args[0] == "agent":
            return json.loads(result.stdout)

    def state(*option):
        return cli(b, "agent", "station", *option)

    def seed(key, remaining=180000):
        window = dict(until_ms=time.time_ns() // 1_000_000 + remaining,
                      source="reset" if key == "*" else "retry_after")
        temp = folder / "next.json"
        temp.write_text(json.dumps({key: window}), encoding="utf-8")
        temp.replace(folder / "limits.json")

    def send_args(name, packet, client):
        return ["agent", "send", name, "1", "--confirm", packet["packet"], "--client", client]

    hot = dict(action="prepare", purpose="tests", route="free", public=True,
               question="Check one boundary", excerpt="allow(n) = n > 0")
    other = dict(hot, purpose="review")
    cases = []
    for i in range(6):
        db = (a, b)[i % 2]
        name = f"project-{i}"
        cli(db, "project", "create", name)
        cli(db, "task", "create", name, "private subject", "--status", "pending")
        packets = [cli(db, "agent", "assist", name, "1", body=body) for body in (hot, other)]
        assert packets[0]["model"] != packets[1]["model"]
        cases.append((db, name, *packets))

    def wave(index, scope=None):
        times = []
        body = (hot, other)[index]
        for db, name, *packets in cases:
            for client in ("http", "qwen"):
                start = time.perf_counter()
                out = cli(db, *send_args(name, packets[index], client), body=body)
                times.append((time.perf_counter() - start) * 1000)
                assert not out["ok"] and not out["saved"] and out["cost_microusd"] == 0
                assert out["packet"] == packets[index]["packet"] and out["client"] == client
                if scope:
                    assert out["status"] == "cooldown" and out["unsent"] is True
                    assert out["cooldown"]["scope"] == scope
                else:
                    assert out["status"] == "missing_key", out["status"]
        assert state()["jobs"] == []
        return dict(n=len(times), median_ms=round(statistics.median(times), 1), max_ms=round(max(times), 1))

    db, name, first, alt = cases[0]
    model = first["model"]
    results = {}
    assert state("--pause")["paused"]
    seed(model)
    check = cli(db, "agent", "assist", name, "1", body=hot)
    assert check["packet"] == first["packet"] and check["cooldown"]["scope"] == "model"
    assert "cooldown" not in cli(db, "agent", "assist", name, "1", body=other)
    cli(db, *send_args(name, alt, "http"), body=hot, fail=True)
    results["model_paused"] = wave(0, "model")
    assert not state("--resume")["paused"]
    results["unrelated_model"] = wave(1)
    seed("*")
    results["all_free"] = wave(1, "free")
    seed("*", -1)
    results["expired"] = wave(0)

    # Real queue race: a second project's 429 appears while the first is waiting.
    assert state("--pause")["paused"]
    with subprocess.Popen([exe, "--data-dir", db, *send_args(name, first, "http")],
                          env=env, cwd=root, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, encoding="utf-8") as proc:
        try:
            proc.stdin.write(json.dumps(hot))
            proc.stdin.close()
            proc.stdin = None
            stop = time.monotonic() + 6
            while not state()["jobs"]:
                assert time.monotonic() < stop and proc.poll() is None, "sender did not queue"
                time.sleep(0.08)
            seed(model)
            assert not state("--resume")["paused"]
            out, err = proc.communicate(timeout=10)
            assert proc.returncode == 0 and json.loads(out)["status"] == "cooldown", err[:240]
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=5)
    assert state()["jobs"] == [] and not list((local / "station").glob("*.lease"))
    assert not (local / "billing" / "ledger.json").exists()
    for db, name, *_ in cases:
        assert not cli(db, "agent", "assist", name, "1", body={"action": "history"})["items"]
    print(json.dumps(results))
    print("OK rechecked after station wait, empty queue, no leases, no opinions or charges")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=DEFAULT_EXE)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="taskcraft-cooldown-") as directory:
        probe(args.exe.resolve(strict=True), Path(directory))
