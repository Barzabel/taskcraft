#!/usr/bin/env python3
"""Probe for model routing P0: config check + role resolve (no network)."""

import http.server
import json
import os
import subprocess
import sys
import tempfile
import threading
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
EXE = ROOT / "target" / "release" / (
    "taskcraft-cli.exe" if os.name == "nt" else "taskcraft-cli"
)

CONFIG = {
    "version": 1,
    "providers": {
        "strata": {
            "kind": "openai",
            "base_url": "http://127.0.0.1:8080/v1",
            "api_key_env": None,
            "timeout_s": 300,
        },
        "paid": {
            "kind": "openai",
            "base_url": "https://example.com/v1",
            "api_key_env": "PAID_API_KEY",
            "timeout_s": 60,
        },
    },
    "models": {
        "local-inkling": {
            "provider": "strata",
            "model": "Inkling-2-Mini-SQ-10",
            "tier": "local",
            "context": 32768,
        },
        "strong": {
            "provider": "paid",
            "model": "big-model",
            "tier": "strong",
            "context": 131072,
        },
    },
    "roles": {
        "developer": {
            "chain": ["local-inkling", "strong"],
            "max_attempts": 2,
            "fallback_on": ["capacity", "timeout", "server", "transport"],
        }
    },
    "defaults": {"chain": ["strong"], "max_attempts": 1, "fallback_on": []},
}


def run(args, env):
    return subprocess.run(
        [str(EXE), *args],
        capture_output=True,
        text=True,
        encoding="utf-8",
        env=env,
    )


class ProbeHandler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = b'{"data": []}'
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


def main():
    if not EXE.exists():
        print(f"missing binary: {EXE}", file=sys.stderr)
        return 1
    with tempfile.TemporaryDirectory() as tmp:
        cfg = Path(tmp) / "models.json"
        cfg.write_text(json.dumps(CONFIG), encoding="utf-8")
        base_args = ["--model-config", str(cfg), "model"]

        env = dict(os.environ)
        env["PAID_API_KEY"] = "secret-value"

        check = run([*base_args, "check"], env)
        assert check.returncode == 0, check.stderr
        assert "secret-value" not in check.stdout

        resolved = run([*base_args, "resolve", "developer", "--json"], env)
        assert resolved.returncode == 0, resolved.stderr
        chain = json.loads(resolved.stdout)
        assert [m["alias"] for m in chain] == ["local-inkling", "strong"], chain
        assert chain[0]["tier"] == "local"
        assert "secret-value" not in resolved.stdout

        listed = run([*base_args, "list", "--json"], env)
        assert listed.returncode == 0, listed.stderr
        assert "secret-value" not in listed.stdout
        summary = json.loads(listed.stdout)
        assert summary["providers"]["paid"]["api_key_present"] is True
        assert summary["providers"]["paid"]["api_key_env"] == "PAID_API_KEY"

        env_missing = dict(os.environ)
        env_missing.pop("PAID_API_KEY", None)
        failed = run([*base_args, "check"], env_missing)
        assert failed.returncode != 0
        assert "PAID_API_KEY" in failed.stderr

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), ProbeHandler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        port = server.server_address[1]
        probe_config = {
            "version": 1,
            "providers": {
                "local": {
                    "kind": "openai",
                    "base_url": f"http://127.0.0.1:{port}/v1",
                    "api_key_env": None,
                }
            },
            "models": {
                "m": {"provider": "local", "model": "m", "tier": "local"}
            },
            "roles": {},
            "defaults": {"chain": ["m"], "max_attempts": 1},
        }
        probe_path = Path(tmp) / "probe.json"
        probe_path.write_text(json.dumps(probe_config), encoding="utf-8")
        probed = run(["--model-config", str(probe_path), "model", "check", "--probe"], env)
        server.shutdown()
        assert probed.returncode == 0, probed.stderr
        assert "reachable" in probed.stdout

        probe_config["providers"]["local"]["base_url"] = "http://127.0.0.1:9/v1"
        probe_path.write_text(json.dumps(probe_config), encoding="utf-8")
        unreachable = run(
            ["--model-config", str(probe_path), "model", "check", "--probe"], env
        )
        assert unreachable.returncode != 0
        assert "unreachable" in unreachable.stdout

    print("PROBE MODELS OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())