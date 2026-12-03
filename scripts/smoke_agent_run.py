#!/usr/bin/env python3
"""Manual P2 smoke: run one real task through `taskcraft agent run`.

Requires a provider key in the environment (default QWENCLOUD_TOKEN_PLAN_API_KEY).
The key is never printed. Uses temporary data/workdir only.
"""

import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
EXE = ROOT / "target" / "release" / (
    "taskcraft-cli.exe" if os.name == "nt" else "taskcraft-cli"
)


def run(args, **kwargs):
    return subprocess.run(
        [str(EXE), *args],
        capture_output=True,
        text=True,
        encoding="utf-8",
        **kwargs,
    )


def main():
    if not EXE.exists():
        print(f"missing binary: {EXE}", file=sys.stderr)
        return 1
    key_env = os.environ.get("QWEN_SMOKE_API_KEY_ENV", "QWENCLOUD_TOKEN_PLAN_API_KEY")
    if not os.environ.get(key_env):
        print(f"SKIP: {key_env} is not set", file=sys.stderr)
        return 2
    model = os.environ.get("QWEN_SMOKE_MODEL", "deepseek-v4.1-flash")
    base_url = os.environ.get(
        "QWEN_SMOKE_BASE_URL",
        "https://token-plan.maas.qwencloudapi.com/compatible-mode/v1",
    )
    qwen_bin = os.environ.get("QWEN_SMOKE_QWEN_BIN", "qwen")

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        data_dir = root / "data"
        workdir = root / "work"
        workdir.mkdir()
        config = {
            "version": 1,
            "providers": {
                "smoke": {
                    "kind": "openai",
                    "base_url": base_url,
                    "api_key_env": key_env,
                    "timeout_s": 300,
                }
            },
            "models": {
                "smoke-model": {
                    "provider": "smoke",
                    "model": model,
                    "tier": "cheap",
                    "context": 131072,
                }
            },
            "roles": {
                "developer": {
                    "chain": ["smoke-model"],
                    "max_attempts": 1,
                    "fallback_on": [],
                    "max_wall_time": "5m",
                    "max_tool_calls": 50,
                }
            },
            "defaults": {"chain": ["smoke-model"], "max_attempts": 1, "fallback_on": []},
        }
        config_path = root / "models.json"
        config_path.write_text(json.dumps(config), encoding="utf-8")

        created = run(["--data-dir", str(data_dir), "project", "create", "smoke"])
        assert created.returncode == 0, created.stderr
        task = run(
            [
                "--data-dir",
                str(data_dir),
                "task",
                "create",
                "smoke",
                "Create hello.txt",
                "--status",
                "pending",
                "--work-type",
                "development",
                "--description",
                "Create a file named hello.txt containing exactly: hi",
            ]
        )
        assert task.returncode == 0, task.stderr

        dry = run(
            [
                "--data-dir",
                str(data_dir),
                "--model-config",
                str(config_path),
                "agent",
                "run",
                "smoke",
                "--role",
                "developer",
                "--task",
                "1",
                "--dry-run",
                "--workdir",
                str(workdir),
                "--qwen-bin",
                qwen_bin,
            ]
        )
        assert dry.returncode == 0, dry.stderr
        assert "smoke-model" in dry.stdout

        result = run(
            [
                "--data-dir",
                str(data_dir),
                "--model-config",
                str(config_path),
                "agent",
                "run",
                "smoke",
                "--role",
                "developer",
                "--agent-id",
                "smoke-dev",
                "--task",
                "1",
                "--once",
                "--workdir",
                str(workdir),
                "--qwen-bin",
                qwen_bin,
            ],
            timeout=420,
        )
        print("--- agent stdout ---")
        print(result.stdout)
        print("--- agent stderr ---")
        print(result.stderr)
        assert result.returncode == 0, result.stderr

        tasks = json.loads((data_dir / "smoke" / "tasks.json").read_text(encoding="utf-8"))
        task_data = next(t for t in tasks["tasks"] if t["id"] == 1)
        print("--- task status ---", task_data["status"])
        print("--- task result ---")
        print(task_data["result"])
        comments_path = data_dir / "smoke" / "comments" / "1.json"
        if comments_path.exists():
            print("--- comments ---")
            print(comments_path.read_text(encoding="utf-8"))
        runs_dir = data_dir / "smoke" / "runs"
        if runs_dir.exists():
            for trace in runs_dir.glob("*.jsonl"):
                print("--- trace ---")
                print(trace.read_text(encoding="utf-8"))

        hello = workdir / "hello.txt"
        assert hello.exists(), "hello.txt was not created"
        assert hello.read_text(encoding="utf-8").strip() == "hi"
        assert task_data["status"] == "completed", task_data["status"]
        assert "final_model: smoke-model" in task_data["result"], task_data["result"]
        print("SMOKE AGENT RUN OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())