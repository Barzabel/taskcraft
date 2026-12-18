"""Exercise Jira import offline through the CLI, loopback HTTP and a live MCP reader."""
import argparse
import json
import os
import shutil
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Barrier
from unittest.mock import patch

from board_fixture import local_board
from probe_coordination import DEFAULT_EXE, connected
from probe_ui import http, post_json

PROJECT = "jira-probe"
SITE = "https://jira.example.test"
OTHER = "https://other.example.test"
PRIVATE = "not-for-import-982"
TASK = {"project": PROJECT, "id": 1}
CSV = (
    "\ufeffStatus,Summary,Issue key,Comment,Comment,Assignee,Description\r\n"
    f'Open,"Поиск, ""точный""",test-1,"{PRIVATE}\r\nзаметка",{PRIVATE},{PRIVATE},{PRIVATE}\r\n'
    'Open,"Поиск, ""точный""",TEST-10,,,,\r\n'
    'Open,"Поиск, ""точный""",TEST-1,,,,\r\n'
)


def snapshot(data):
    """Check rewrites as well as content. The interprocess guard can outlive a lock."""
    return {p.relative_to(data): (p.stat().st_mtime_ns, p.read_bytes())
            for p in data.rglob("*") if p.is_file() and not p.name.endswith(".guard.lock")}


def get(port, path):
    status, _, body = http("GET", path, port)
    assert status == 200 and PRIVATE.encode() not in body, (path, status)
    return json.loads(body)


def post(port, payload, expected=200, *, project=PROJECT, origin=None, host=None):
    origin = origin or f"http://127.0.0.1:{port}"
    status, value, body = post_json(port, f"/api/jira?project={project}", payload,
                                    extra_headers=[f"Origin: {origin}"], host=host)
    assert PRIVATE.encode() not in body, "A discarded field reached the HTTP response"
    assert status == expected, (status, expected, value)
    if status != 200:
        assert value.get("error"), value
    return value


def invalid_batches(port, cli, data):
    before = snapshot(data)
    for line, text in [
        (1, f"Issue id,Summary\n123,{PRIVATE}"),
        (1, f"Issue key,Key,Summary\nA-1,A-2,{PRIVATE}"),
        (3, f'Key,Summary\nA-1,Valid\nA-2,"{PRIVATE}'),
        (3, f"Key,Summary\nA-1,Valid\na-1,{PRIVATE}"),
        (4, f'Key,Summary\nA-1,"Valid\nrow"\nA-2,Invalid,{PRIVATE}'),
    ]:
        error = post(port, dict(base_url=SITE, text=text), 400)["error"]
        assert f"Строка {line}." in error, error
        failure = cli("task", "jira", PROJECT, "-", "--site", SITE, text=text, fail=True)
        assert f"Строка {line}." in failure, failure
    post(port, dict(base_url=f"https://{PRIVATE}@jira.example.test", text="A-1"), 400)
    post(port, dict(base_url=f"{SITE}//jira", text="A-1"), 400)
    post(port, dict(text=f"{SITE}/jira//browse/A-1"), 400)
    post(port, dict(base_url="https://127.1", text="A-1"), 400)
    post(port, dict(base_url=SITE, text=f"A-1 {OTHER}/browse/A-2"), 400)
    post(port, dict(base_url=SITE, text="A-1", extra=PRIVATE), 400)
    post(port, dict(base_url=SITE, text="A-1 " * 1001), 400)
    assert snapshot(data) == before, "Rejected inputs changed project files"


def first_import(port, cli, root, data):
    file = root / "export.csv"
    file.write_bytes(CSV.encode())
    before = snapshot(data)
    args = ("task", "jira", PROJECT, file.name, "--site", SITE)
    preview = json.loads(cli(*args))
    assert preview["project"] == PROJECT and preview["applied"] is False
    payload = dict(base_url="https://JIRA.EXAMPLE.test:443/", text=CSV)
    plan = post(port, payload)
    assert plan["base_url"] == SITE and plan["token"] == preview["token"]
    assert plan["rows"] == preview["rows"]
    assert [(r["line"], r["key"], r["action"], r["id"]) for r in plan["rows"]] == [
        (2, "TEST-1", "create", 1), (4, "TEST-10", "create", 2), (5, "TEST-1", "duplicate", 1)]
    assert snapshot(data) == before, "Preview wrote project files"

    confirmation = dict(payload, apply=plan["token"])
    post(port, confirmation, 403, origin="https://outside.invalid")
    post(port, confirmation, 403, host="outside.invalid")
    status, _, _ = http("POST", f"/api/jira?project={PROJECT}", port,
                        json.dumps(confirmation).encode(), {"Content-Type": "text/plain"})
    assert status == 415
    post(port, confirmation, 409, project="separate")
    post(port, dict(confirmation, base_url=OTHER), 409)
    post(port, dict(confirmation, text=CSV.replace("Open", "Closed")), 409)
    cli("task", "jira", PROJECT, file.name, "--site", OTHER, "--apply", plan["token"], fail=True)
    assert snapshot(data) == before, "Rejected confirmations changed project files"

    committed = post(port, confirmation)
    assert committed == plan
    after = snapshot(data)
    post(port, confirmation, 409)
    repeat = json.loads(cli(*args))
    assert [r["action"] for r in repeat["rows"]] == ["unchanged", "unchanged", "duplicate"]
    no_op = json.loads(cli(*args, "--apply", repeat["token"]))
    assert no_op["applied"] is True
    assert snapshot(data) == after, "Replay or no-op import rewrote project files"


def local_work(port, cli, client, data):
    cards = get(port, f"/api/tasks?project={PROJECT}")["tasks"]
    assert len(cards) == 2 and {t["id"] for t in cards} == {1, 2}
    assert all(t["status"] == "backlog" and t["owner"] is None for t in cards)
    assert all(t["subject"] == 'Поиск, "точный"' and not t["description"] for t in cards)
    original = client.call_tool("task_get", TASK)
    assert original == next(t for t in cards if t["id"] == 1)
    assert original["jira"] == dict(base_url=SITE, key="TEST-1", summary=original["subject"], status="Open")

    text = "Ключ;Тема;Статус\nTEST-1;Новая тема;Done"
    payload = dict(base_url=SITE, text=text)
    stale = post(port, payload)
    cli("task", "update", PROJECT, "1", "--subject", "Моя работа", "--description", "Проверить фильтр",
        "--status", "in_progress", "--priority", "high", "--owner", "local", "--result", "Черновик",
        "--blocked-by", "2")
    client.call_tool("task_comment_add", dict(TASK, author="local", role="человек", text="Моя заметка"))
    local = client.call_tool("task_get", TASK)
    assert local["blocked_by"] == [2] and local["owner"] == "local" and local["status"] == "in_progress"
    comments = client.call_tool("task_comments_read", TASK)
    before = snapshot(data)
    post(port, dict(payload, apply=stale["token"]), 409)
    assert snapshot(data) == before

    fresh = post(port, payload)
    applied = json.loads(cli("task", "jira", PROJECT, "-", "--site", SITE, "--apply", fresh["token"],
                             text=text))
    assert applied["applied"] and applied["rows"] == fresh["rows"]
    assert [(r["action"], r["id"]) for r in applied["rows"]] == [("update", 1)]
    updated = client.call_tool("task_get", TASK)
    assert updated == dict(local, jira=dict(base_url=SITE, key="TEST-1", summary="Новая тема", status="Done"))
    assert client.call_tool("task_comments_read", TASK) == comments
    assert f"{SITE}/browse/TEST-1" in cli("task", "get", PROJECT, "1")
    found = client.call_tool("task_search", dict(project=PROJECT, query="test-1", source="jira"))
    assert found["total"] == 1 and found["hits"][0]["id"] == 1
    assert found["hits"][0]["matches"][0]["reference"] == f"{SITE}/browse/TEST-1"
    assert get(port, f"/api/search?project={PROJECT}&q=test-1&source=jira") == found
    assert json.loads(cli("task", "search", PROJECT, "TEST-1", "--json"))["total"] == 1
    assert get(port, "/api/tasks?project=separate")["tasks"] == []
    overview = get(port, "/api/workspace?tasks=1")
    rows = next(p["tasks"] for p in overview["projects"] if p["name"] == PROJECT)
    assert {t["id"]: t["jira_key"] for t in rows} == {1: "TEST-1", 2: "TEST-10"}
    assert all("jira" not in t and "description" not in t for t in rows)


def competing_confirmations(port, client):
    payload = dict(text=f"{SITE}/browse/test-1?share={PRIVATE},TEST-99 "
                        f"{SITE}/browse/TEST-10#context;TEST-98, ABC-2")
    preview = post(port, payload)
    assert [r["action"] for r in preview["rows"]] == ["unchanged", "unchanged", "create"]
    assert preview["rows"][0]["status"] == "Done"
    start = Barrier(2)

    def confirm():
        start.wait(timeout=5)
        status, _, body = post_json(port, f"/api/jira?project={PROJECT}", dict(payload, apply=preview["token"]))
        assert PRIVATE.encode() not in body
        return status

    with ThreadPoolExecutor(2) as pool:
        a, b = pool.submit(confirm), pool.submit(confirm)
        assert sorted([a.result(), b.result()]) == [200, 409]
    cards = client.call_tool("task_list", {"project": PROJECT})
    assert sorted(t["jira"]["key"] for t in cards) == ["ABC-2", "TEST-1", "TEST-10"]


def deleted_source(port, cli, client, data):
    cli("task", "update", PROJECT, "2", "--status", "deleted")
    payload = dict(base_url=SITE, text="TEST-10")
    before = snapshot(data)
    preview = post(port, payload)
    assert [(r["action"], r["id"]) for r in preview["rows"]] == [("deleted", 2)]
    post(port, dict(payload, apply=preview["token"]))
    assert snapshot(data) == before, "Import revived a deleted card"

    # A new preview for a different site must not reuse the deleted identity.
    other = dict(payload, base_url=OTHER)
    preview = post(port, other)
    assert [(r["action"], r["id"]) for r in preview["rows"]] == [("create", 4)]
    post(port, dict(other, apply=preview["token"]))
    assert client.call_tool("task_get", dict(TASK, id=2))["status"] == "deleted"
    assert client.call_tool("task_get", dict(TASK, id=4))["jira"]["base_url"] == OTHER


def exact_links(port, cli, client):
    for path in ("Jira", "jira"):
        payload = dict(text=f"{SITE}/{path}/browse/DEMO-1")
        preview = post(port, payload, project="separate")
        assert preview["rows"][0]["action"] == "create"
        post(port, dict(payload, apply=preview["token"]), project="separate")
    search = dict(project="separate", source="jira")
    assert client.call_tool("task_search", dict(search, query="DEMO-1"))["total"] == 2
    for index, path in enumerate(("Jira", "jira"), 1):
        url = f"https://JIRA.EXAMPLE.test:443/{path}/browse/demo-1?share=ignored"
        response = json.loads(cli("task", "search", "separate", url, "--source", "jira", "--json"))
        assert response == client.call_tool("task_search", dict(search, query=url))
        assert [hit["id"] for hit in response["hits"]] == [index]


def journal_failure(port, cli, data):
    project = "journal-probe"
    cli("project", "create", project)
    # Fail the append independently of file permissions, without touching other projects.
    (data / project / "JOURNAL.md").mkdir()
    payload = dict(base_url=SITE, text="NOTE-1")
    preview = post(port, payload, project=project)
    assert "journal_warning" not in preview
    saved = post(port, dict(payload, apply=preview["token"]), project=project)
    warning = saved.get("journal_warning")
    assert warning and str(data) not in warning and "JOURNAL.md" not in warning
    assert saved["rows"] == preview["rows"]
    before = snapshot(data)
    repeated = post(port, payload, project=project)
    no_op = post(port, dict(payload, apply=repeated["token"]), project=project)
    assert no_op["rows"][0]["action"] == "unchanged" and "journal_warning" not in no_op
    assert snapshot(data) == before
    text = "Key,Summary\nNOTE-1,Update"
    args = ("task", "jira", project, "-", "--site", SITE)
    update = json.loads(cli(*args, text=text))
    result = json.loads(cli(*args, "--apply", update["token"], text=text, warning=warning))
    assert result["applied"] and result["journal_warning"] == warning
    cards = get(port, f"/api/tasks?project={project}")["tasks"]
    assert len(cards) == 1 and cards[0]["jira"]["summary"] == "Update"


def probe(exe, root):
    data = root / "projects"
    data.mkdir()

    def cli(*args, text="", fail=False, warning=None):
        result = subprocess.run([exe, "--data-dir", data, *args], cwd=root,
                                input=text.encode(), capture_output=True, timeout=15)
        assert PRIVATE.encode() not in result.stdout + result.stderr, "CLI returned a discarded field"
        assert (result.returncode != 0) == fail, (args[:2], result.returncode, result.stderr[:300])
        if warning:
            assert warning in result.stderr.decode("utf-8")
        return (result.stderr if fail else result.stdout).decode("utf-8")

    cli("project", "create", PROJECT)
    cli("project", "create", "separate")
    with connected(exe, data) as client, local_board(exe, root) as port:
        invalid_batches(port, cli, data)
        first_import(port, cli, root, data)
        local_work(port, cli, client, data)
        competing_confirmations(port, client)
        deleted_source(port, cli, client, data)
        exact_links(port, cli, client)
        journal_failure(port, cli, data)
        assert not any(PRIVATE.encode() in line for line in client.raw_lines)
    assert not any(PRIVATE.encode() in p.read_bytes() for p in data.rglob("*") if p.is_file())
    print("PASS Jira import through CLI, HTTP and MCP with protected local edits and concurrent confirmation")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=Path(os.getenv("TASKCRAFT_TEST_EXE", DEFAULT_EXE)))
    binary = parser.parse_args().exe.resolve(strict=True)
    target = Path(__file__).resolve().parents[1] / "target"
    target.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="jira-probe-", dir=target) as directory:
        root = Path(directory)
        # Pin one build for the CLI, board and MCP even during a parallel rebuild.
        exe = root / ("probe" + binary.suffix)
        shutil.copy2(binary, exe)
        env = {k: os.environ[k] for k in ("SystemRoot", "SYSTEMROOT", "PATH") if k in os.environ}
        env.update(TEMP=directory, TMP=directory, TMPDIR=directory, NO_PROXY="127.0.0.1",
                   TASKCRAFT_DATA_DIR=str(root / "projects"), TASKCRAFT_LOCAL_DIR=str(root / "local"))
        with patch.dict(os.environ, env, clear=True):
            probe(exe, root)
