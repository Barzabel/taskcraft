"""Small saved plans for the MCP comparison, API checks and the loopback board."""
import json
import os
import tempfile
from contextlib import contextmanager
from pathlib import Path
from unittest.mock import patch

# Independent labels: status, check, source, human acceptance, open blockers, attention.
TRUTH = [
    ("completed", "none", None, True, [], False),
    ("completed", "passed", "cli", False, [], True),
    ("pending", "previous_report", None, False, [], True),
    ("pending", "development", None, False, [4], True),
    ("pending", "awaiting_test", None, False, [], False),
    ("pending", "changes_requested", None, False, [], True),
    ("blocked", "none", None, False, [], True),
    ("pending", "development", None, False, [], False),
    ("review", "none", None, False, [], True),
    ("completed", "passed", "external", True, [], False),
    ("pending", "previous_report", None, False, [], True),
    ("completed", "none", None, False, [], True),
]


@contextmanager
def workspace():
    if not __debug__:
        raise RuntimeError("Run without -O so validation remains enabled")
    with tempfile.TemporaryDirectory(prefix="plan-review-") as directory:
        root = Path(directory)
        data = root / "projects"
        data.mkdir()
        env = {k: os.environ[k] for k in ("SystemRoot", "SYSTEMROOT", "PATH") if k in os.environ}
        env.update(TEMP=directory, TMP=directory, TMPDIR=directory, NO_PROXY="127.0.0.1",
                   TASKCRAFT_LOCAL_DIR=str(root / "local"), TASKCRAFT_DATA_DIR=str(data),
                   TOKIO_WORKER_THREADS="2")
        with patch.dict(os.environ, env, clear=True):
            yield root


def fixture(client, root, project, size, background):
    """Create one new disposable project. Never edit an existing project."""
    data = root / "projects"
    assert 1 <= size <= len(TRUTH) and data == Path(os.environ["TASKCRAFT_DATA_DIR"])
    assert project and project.isalnum() and not (data / project).exists()
    client.call_tool("project_create", {"name": project})
    client.call_tool("task_create", dict(project=project, subject="Проверить расчёт корзины",
                                         status="completed", work_type="analysis"))
    path = data / project / "tasks.json"
    record = json.loads(path.read_bytes())
    parent, = record["tasks"]
    assert parent["id"] == 1
    timestamp = parent["created_at"]
    dev = dict(id=1, agent="dev", session="private-dev", work_type="development", started_at=timestamp,
               ended_at=timestamp, outcome="submitted", revision="r1", checkpoints=["Исправлено"])
    qa = dict(id=2, agent="qa", session="private-qa", work_type="testing", started_at=timestamp,
              ended_at=timestamp, outcome="passed", revision="r1", checkpoints=[], captured_by_cli=True,
              report=dict(revision="r1", check="check-total", observed="90", exit_code=0))
    failed = dict(qa, outcome="failed", report=dict(qa["report"], observed="100"))
    candidate = dict(developer="dev", revision="r1")

    def flow(*attempts, current=True):
        return dict(expected="90", candidate=candidate if current else None, attempts=list(attempts))

    def child(title, status="pending", stage="general", **kwargs):
        return dict(parent, result="", subject=title, status=status, work_type=stage, **kwargs)

    steps = [
        child("Уточнить условия скидки", "completed", human_accepted=True),
        child("Сохранить скидку при обновлении", "completed", "acceptance", workflow=flow(dev, qa)),
        child("Пересчитать стоимость доставки", stage="testing", workflow=flow(dev, failed, dict(dev, id=3))),
        child("Сверить итоговую сумму в чеке", stage="development", blocked_by=[2, 3, 4], workflow=flow(current=False)),
        child("Проверить цену в письме", stage="testing", workflow=flow(dev)),
        child("Применить промокод", stage="development", workflow=flow(dev, failed, current=False)),
        child("Согласовать срок акции", "blocked"),
        child("Округлить итог до копеек", stage="development", workflow=flow(current=False)),
        child("Сверить текст уведомления", "review"),
        child("Проверить повторный заказ", "completed", "acceptance", human_accepted=True,
              workflow=flow(dev, dict(qa, captured_by_cli=False))),
        child("Повторить расчёт после возврата", stage="development", workflow=flow(dev, qa, current=False)),
        child("Обновить памятку кассира", "completed"),
    ]
    for i, step in enumerate(steps[:size], 2):
        record["tasks"].append(dict(step, id=i))
        record["work"]["parents"][str(i)] = 1
    for i in range(background):
        record["tasks"].append(dict(parent, id=len(record["tasks"]) + 1, subject=f"Каталог, регион {i}",
                                    description="Проверить срок доставки.", result="",
                                    status="backlog", work_type="general"))
    record["next_id"] = len(record["tasks"]) + 1
    path.write_text(json.dumps(record, ensure_ascii=False, indent=2) + "\n", encoding="utf-8", newline="\n")
    # Finish setup through the store. A raw JSON import lacks timing events
    # and defaults that the board would otherwise fill in on first startup.
    client.call_tool("task_update", dict(project=project, id=1,
                                         result="После обновления страницы скидка пропадает."))
    return path, steps[:size]


def validate(value, project, steps):
    expected = TRUTH[:len(steps)]
    assert value["project"] == project and value["parent"] == 1
    assert value["total"] == len(value["children"]) == len(expected)
    counters = dict(completed=0, verified=0, accepted=0, blocked=0, attention=0)
    for i, (row, step, fact) in enumerate(zip(value["children"], steps, expected), 2):
        status, check, source, accepted, blockers, attention = fact
        blocked = status == "blocked" or bool(blockers)
        want = dict(id=i, subject=step["subject"], status=status, work_type=step["work_type"],
                    check=check, human_accepted=accepted, blockers=blockers, blocked=blocked,
                    needs_attention=attention)
        if source:
            want["check_source"] = source
        assert row == want, (row, want)
        counters["completed"] += status == "completed"
        counters["verified"] += check == "passed"
        counters["accepted"] += accepted
        counters["blocked"] += blocked
        counters["attention"] += attention
    for field, count in counters.items():
        assert value[field] == count, (field, value[field], count)
