"""Cross-client acceptance checks for task plans. Only touches disposable workspaces."""
import argparse
import json
import os
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Barrier
from unittest.mock import patch

from board_fixture import local_board
from probe_coordination import DEFAULT_EXE, P, PROJECT, connected, register
from probe_ui import post_json
from probe_workspace import post


REPO = Path(__file__).resolve().parents[1]
CHECKLIST = """# Корзина
- [ ] Сохранить скидку
    При цене 100 и скидке 10% обновить страницу.
    Ожидается: 90
- [ ] Сверить чек
    После: 1
    Expected: оплачено
"""
PATH = f"/api/tasks/1/plan?project={PROJECT}"


def check_numbering(client):
    """Derive expected IDs and edges independently of the parser at every supported size."""
    for size in range(1, 51):
        lines, rows, skipped = ["# Приёмка"], [], []
        for n in range(1, size + 1):
            marker = (f"{n}.", "*", f"{n})", "-")[n % 4]
            done = n % 5 == 0
            box = "[X]" if done else "[ ]"
            title = f"Пункт {n}"
            lines.append(f"{marker} {box} {title}")
            if done:
                skipped.append(len(lines))
                continue
            earlier = rows[-2:]
            rows.append(dict(number=n, line=len(lines), id=2 + len(rows), subject=title,
                             description="Пример", expected=str(n),
                             blocked_by=[r["id"] for r in earlier]))
            lines.extend(["  Пример", f"  Ожидается: {n}"])
            if earlier:
                lines.append("  После: " + ", ".join(str(r["number"]) for r in earlier))
        request = dict(P, parent=1, text="\r\n".join(lines), verify=True)
        proposal = client.call_tool("task_plan", request)
        assert proposal["rows"] == rows and proposal["skipped_lines"] == skipped


def probe(exe, root):
    data = root / "projects"

    def cli(*args, text=""):
        return subprocess.run([exe, "--data-dir", data, *args], cwd=root, input=text.encode(),
                              check=True, capture_output=True, timeout=30).stdout

    cli("project", "create", PROJECT, "--primary")
    file = data / PROJECT / "tasks.json"
    args = dict(P, parent=1, text=CHECKLIST, verify=True)
    with connected(exe, data) as first:
        listed = {t["name"] for t in first.request("tools/list")["tools"]}
        assert "task_plan" in listed, "full MCP does not expose task_plan"
        parent = first.call_tool("task_create", dict(P, subject="Проверить корзину", priority="high",
                                                     status="completed", work_type="analysis"))
        old = file.read_bytes()
        check_numbering(first)
        assert file.read_bytes() == old
        plan = first.call_tool("task_plan", args)
        assert not plan["applied"] and [r["id"] for r in plan["rows"]] == [2, 3]
        assert plan["rows"][1]["blocked_by"] == [2] and plan["rows"][0]["expected"] == "90"
        assert plan["priority"] == "high" and plan["parent"] == parent["id"]
        assert first.call_tool_raw("task_plan", dict(args, text=CHECKLIST + "- Без проверки"))["isError"]
        assert first.call_tool_raw("task_plan", dict(args, apply=plan["token"], verify=False))["isError"]
    # Losing the connection between preview and apply leaves no partial family.
    assert file.read_bytes() == old
    preview = json.loads(cli("task", "plan", "-", "--parent", "1", "--verify", text=CHECKLIST))
    assert preview == plan
    with (connected(exe, data) as a, connected(exe, data) as b, local_board(exe, root) as port):
        assert post(port, PATH, dict(text=CHECKLIST, verify=True)) == plan
        confirmation = dict(text=CHECKLIST, verify=True, apply=plan["token"])
        assert post_json(port, PATH, confirmation, extra_headers=["Origin: https://example.invalid"])[0] == 403
        post(port, PATH, dict(confirmation, owner="someone"), 400)
        post(port, PATH, dict(confirmation, verify=False), 409)
        mixed = "1. [x] Согласовано\n2) Цена\n3. [X] Готово\n4. Чек\n  После: 2"
        preview = post(port, PATH, dict(text=mixed))
        assert preview["skipped_lines"] == [1, 3]
        assert [row["number"] for row in preview["rows"]] == [2, 4]
        assert preview["rows"][1]["blocked_by"] == [preview["rows"][0]["id"]]
        assert file.read_bytes() == old
        barrier = Barrier(2)

        def compete(client):
            barrier.wait(timeout=15)
            return client.call_tool_raw("task_plan", dict(args, apply=plan["token"]))

        with ThreadPoolExecutor(2) as pool:
            outcomes = list(pool.map(compete, [a, b]))
        assert sum(bool(o.get("isError")) for o in outcomes) == 1, outcomes
        receipt = next(o["structuredContent"] for o in outcomes if not o.get("isError"))
        assert receipt["applied"] and receipt["rows"] == plan["rows"]
        saved = file.read_bytes()
        assert a.call_tool_raw("task_plan", dict(args, apply=plan["token"]))["isError"]
        assert a.call_tool_raw("task_plan", args)["isError"]
        assert saved == file.read_bytes()
        assert a.call_tool("task_get", dict(P, id=1)) == parent
        tasks = b.call_tool("task_list", P)
        assert len(tasks) == 3
        first, second = sorted((t for t in tasks if t["id"] != 1), key=lambda t: t["id"])
        assert first["blocks"] == [3] and second["blocked_by"] == [2]
        assert first["description"] == "При цене 100 и скидке 10% обновить страницу."
        for child, value in [(first, "90"), (second, "оплачено")]:
            assert (child["parent"], child["priority"], child["owner"]) == (1, "high", None)
            assert (child["status"], child["work_type"]) == ("pending", "development")
            assert child["workflow"]["expected"] == value and not child["workflow"]["attempts"]
        register(a, "dev", ["developer", "tester"])
        register(b, "qa", ["tester"])
        later = dict(P, id=3, agent="dev", session_id="s-dev")
        assert a.call_tool_raw("task_claim", later)["isError"]
        current = dict(P, id=2)
        a.call_tool("task_claim", dict(current, agent="dev", session_id="s-dev"))
        a.call_tool("task_workflow", dict(current, action=dict(operation="submit", agent="dev",
                     session="s-dev", attempt=1, revision="v1", summary="Скидка сохраняется")))
        review = b.call_tool("task_plan_review", dict(P, parent=1))
        assert review["children"][0]["check"] == "awaiting_test"
        assert review["children"][1]["blockers"] == [2] and review["verified"] == 0
        assert a.call_tool_raw("task_claim", dict(current, agent="dev", session_id="s-dev"))["isError"]
        held = b.call_tool("task_claim", dict(current, agent="qa", session_id="s-qa"))
        passed = b.call_tool("task_workflow", dict(current, action=dict(operation="verify", agent="qa",
                  session="s-qa", attempt=held["workflow"]["attempts"][-1]["id"], revision="v1",
                  check="cart", observed="90", exit_code=0)))
        assert passed["status"] == "completed" and not passed["human_accepted"]
        review = a.call_tool("task_plan_review", dict(P, parent=1))
        assert review["verified"] == 1 and review["accepted"] == 0 and review["attention"] == 1
        assert review["children"][0]["check_source"] == "external" and review["children"][1]["blockers"] == []
        assert a.call_tool("task_claim", later)["claimed_by"] == "dev"

        draft = "- Сверить ссылки\n- Исправить подписи\n  After: 1\n"
        request = dict(text=draft)
        obsolete = post(port, PATH, request)
        a.call_tool("task_update", dict(P, id=1, description="Изменились условия"))
        saved = file.read_bytes()
        assert b.call_tool_raw("task_plan", dict(P, parent=1, **request, apply=obsolete["token"]))["isError"]
        assert file.read_bytes() == saved
        fresh = post(port, PATH, request)
        result = post(port, PATH, dict(request, apply=fresh["token"]))
        assert result["applied"] and result["rows"] == fresh["rows"]
        last = a.call_tool("task_get", dict(P, id=5))
        assert last["status"] == "backlog" and not last.get("workflow") and last["blocked_by"] == [4]

    # Reopen through the CLI with an explicit project, including a UTF-8 BOM.
    path = root / "plan.md"
    path.write_text("- Проверить промокод\n", encoding="utf-8-sig")
    cmd = ["task", "plan", PROJECT, str(path), "--parent", "1"]
    preview = json.loads(cli(*cmd))
    assert json.loads(cli(*cmd, "--apply", preview["token"]))["rows"][0]["id"] == 6
    with connected(exe, data) as c:
        # Exercise the documented file and skill with an empty parent.
        parent = c.call_tool("task_create", dict(P, subject="Новый заказ", status="backlog"))
        examples = REPO / "examples"
        markdown = examples / "cart-plan.md"
        plan = json.loads(cli("task", "plan", PROJECT, markdown, "--parent", str(parent["id"]), "--verify"))
        assert [r["expected"] for r in plan["rows"]] == ["90", "5", "95"]
        assert plan["rows"][2]["blocked_by"] == [r["id"] for r in plan["rows"][:2]]
        skill = (examples / "skills/taskcraft-plan/SKILL.md").read_text(encoding="utf-8")
        example = json.loads(skill.split("```json", 1)[1].split("```", 1)[0])
        assert example["parent"] == parent["id"] and example["project"] == "shop"
        example = c.call_tool("task_plan", dict(example, **P))
        assert not example["applied"] and [r["expected"] for r in example["rows"]] == ["90", "95"]
        assert example["rows"][1]["blocked_by"] == [example["rows"][0]["id"]]
    print("PASS task plans: CLI / HTTP / MCP, interruption, race, stale input, dependency and QA")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=Path(os.getenv("TASKCRAFT_TEST_EXE", DEFAULT_EXE)))
    binary = parser.parse_args().exe.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="plan-probe-") as directory:
        root = Path(directory)
        env = {k: os.environ[k] for k in ("SystemRoot", "SYSTEMROOT", "PATH") if k in os.environ}
        env.update(TEMP=directory, TMP=directory, TMPDIR=directory, NO_PROXY="127.0.0.1",
                   TASKCRAFT_DATA_DIR=str(root / "projects"), TASKCRAFT_LOCAL_DIR=str(root / "local"))
        with patch.dict(os.environ, env, clear=True):
            probe(binary, root)
