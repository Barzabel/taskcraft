"""taskcraft ui probe: Кр.6 и Р.9 из docs/storage-and-tools-spec.md.

Запускает `taskcraft-cli ui` с временным каталогом данных (через --data-dir),
готовит данные обычным CLI и проверяет HTTP-API доски, привязку к 127.0.0.1
и остановку сервера. Браузерную часть (отрисовку, drawer, polling) probe не
заменяет — её смотрят глазами на той же странице.

    python scripts/probe_ui.py [--exe <taskcraft-cli.exe>] [--port 7878] [--keep-data]

Код возврата 0 и строка `UI PROBE OK` — успех.
"""

import argparse
import hashlib
import json
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_EXE = ROOT / "target" / "release" / "taskcraft-cli.exe"
LABELS = ["Бэклог", "В проработке", "Очередь", "В разработке", "На тестировании", "Заблокированы", "Готово"]
TASK_KEYS = {
    "id", "project", "subject", "description", "result", "status", "priority",
    "human_accepted", "owner", "blocked_by", "created_at", "updated_at", "blocks",
}
RES_TEXT = "Итог: строка 1\nстрока 2"

results = []


def check(name, cond, detail=""):
    results.append((name, bool(cond)))
    line = ("ok   " if cond else "FAIL ") + name
    if detail and not cond:
        line += " -- " + str(detail)
    print(line)
    return bool(cond)


def run_cli(exe, data_dir, *args):
    """CLI-команда во временном хранилище; аргументы и вывод — UTF-8."""
    p = subprocess.run(
        [str(exe), "--data-dir", str(data_dir), *args],
        capture_output=True,
        cwd=str(ROOT),
    )
    if p.returncode != 0:
        raise SystemExit(f"cli failed: {args}: {p.stderr.decode('utf-8', 'replace')}")
    return p.stdout.decode("utf-8")


def http(method, path, port):
    """(status, headers, body) — тело как bytes, декодируем UTF-8 явно."""
    req = urllib.request.Request(f"http://127.0.0.1:{port}{path}", method=method)
    try:
        with urllib.request.urlopen(req, timeout=5) as r:
            return r.status, dict(r.headers), r.read()
    except urllib.error.HTTPError as e:
        return e.code, dict(e.headers), e.read()


def listeners(port):
    """Строки netstat TCP с локальным портом port: (local, state, pid)."""
    p = subprocess.run(["netstat", "-ano", "-p", "TCP"], capture_output=True)
    rows = []
    for line in p.stdout.decode("ascii", errors="replace").splitlines():
        parts = line.split()
        if len(parts) >= 5 and parts[0].upper() == "TCP" and parts[1].endswith(f":{port}"):
            rows.append((parts[1], parts[3], parts[4]))
    return rows


def json_body(body):
    return json.loads(body.decode("utf-8"))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--exe", default=str(DEFAULT_EXE))
    ap.add_argument("--port", type=int, default=7878)
    ap.add_argument("--keep-data", action="store_true")
    a = ap.parse_args()

    exe = Path(a.exe)
    if not exe.is_file():
        raise SystemExit(f"not found: {exe} (run cargo build --release)")
    port = a.port
    busy = [r for r in listeners(port) if r[1].upper() == "LISTENING"]
    if busy:
        raise SystemExit(f"port {port} is already in use: {busy}")

    data_dir = Path(tempfile.mkdtemp(prefix="taskcraft-ui-probe-"))
    proc = None
    try:
        # --- данные обычным CLI (ids в alpha: 1,2,3,4,5; id 4 удалена) ---
        run_cli(exe, data_dir, "project", "create", "alpha")
        run_cli(exe, data_dir, "project", "create", "проект-тест")
        run_cli(exe, data_dir, "project", "create", "broken")
        run_cli(exe, data_dir, "task", "create", "alpha", "Схема хранения",
                "--status", "completed", "--owner", "analyst",
                "--description", "строка 1\nстрока 2")
        run_cli(exe, data_dir, "task", "create", "alpha", "Данные", "--status", "backlog")
        run_cli(exe, data_dir, "task", "create", "alpha", "Доска",
                "--status", "in_progress", "--owner", "developer", "--blocked-by", "2")
        run_cli(exe, data_dir, "task", "create", "alpha", "Скрытая")
        run_cli(exe, data_dir, "task", "update", "alpha", "4", "--status", "deleted")
        run_cli(exe, data_dir, "task", "create", "alpha", "После удаления", "--status", "refinement")
        cyr = "Кириллица: ёж"
        run_cli(exe, data_dir, "task", "create", "проект-тест", cyr, "--status", "pending")
        # §10 result через CLI: set (таска 1), set+clear (таска 5), absent (no-op по owner)
        run_cli(exe, data_dir, "task", "update", "alpha", "1", "--result", RES_TEXT)
        run_cli(exe, data_dir, "task", "update", "alpha", "5", "--result", "временный")
        run_cli(exe, data_dir, "task", "update", "alpha", "5", "--result", "")
        run_cli(exe, data_dir, "task", "update", "alpha", "1", "--owner", "analyst")
        out1 = run_cli(exe, data_dir, "task", "get", "alpha", "1")
        out2 = run_cli(exe, data_dir, "task", "get", "alpha", "2")
        check("CLI get: result печатается после description, пустой не печатается",
              "result:" in out1 and out1.index("result:") > out1.index("строка 1")
              and "result:" not in out2, (out1, out2))
        # legacy: файл v0.2 без ключа result — API трактует отсутствие как ""
        run_cli(exe, data_dir, "project", "create", "legacy")
        (data_dir / "legacy" / "tasks.json").write_text(
            '{"project":"legacy","next_id":2,"tasks":[{"id":1,"project":"legacy",'
            '"subject":"без result","description":"","status":"pending","priority":"medium",'
            '"owner":null,"blocked_by":[],"created_at":"2026-11-29T12:00:00Z",'
            '"updated_at":"2026-11-29T12:00:00Z"}]}\n',
            encoding="utf-8")
        broken = data_dir / "broken" / "tasks.json"
        broken_bytes = b"{ nope"
        broken.write_bytes(broken_bytes)
        sha_before = hashlib.sha256(broken.read_bytes()).hexdigest()

        # --- запуск ui из другого cwd, данные только через --data-dir ---
        proc = subprocess.Popen(
            [str(exe), "ui", "--data-dir", str(data_dir), "--port", str(port)],
            cwd=tempfile.gettempdir(),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        deadline = time.time() + 10
        while time.time() < deadline:
            if proc.poll() is not None:
                raise SystemExit("server exited early: " + proc.stderr.read().decode("utf-8", "replace"))
            try:
                socket.create_connection(("127.0.0.1", port), timeout=0.5).close()
                break
            except OSError:
                time.sleep(0.1)
        else:
            raise SystemExit("server did not start in 10 s")

        # --- Кр.6: страница и API ---
        st, hd, body = http("GET", "/", port)
        html = body.decode("utf-8")
        check("GET / -> 200, text/html; charset=utf-8",
              st == 200 and hd.get("Content-Type") == "text/html; charset=utf-8", (st, hd))
        check("HTML вшит, внешних хостов нет",
              html.lstrip().lower().startswith("<!doctype html>")
              and "http://" not in html and "https://" not in html)
        check("7 колонок-статусов в HTML", all(label in html for label in LABELS))
        check("HTML: «Ответ исполнителя» ровно один раз (drawer, не карточка)",
              html.count("Ответ исполнителя") == 1)

        st, _, body = http("GET", "/api/projects", port)
        projects = json_body(body)
        names = {p["name"]: p for p in projects}
        check("/api/projects: имена, task_count без deleted, ровно 3 поля",
              st == 200 and set(names) == {"alpha", "проект-тест", "broken", "legacy"}
              and names["alpha"]["task_count"] == 4
              and names["проект-тест"]["task_count"] == 1
              and names["broken"]["task_count"] == 0
              and names["legacy"]["task_count"] == 1
              and all(set(p) == {"name", "created_at", "task_count"} for p in projects),
              body.decode("utf-8", "replace"))

        st, _, body = http("GET", "/api/tasks?project=alpha", port)
        doc = json_body(body)
        tasks = {t["id"]: t for t in doc.get("tasks", [])}
        check("/api/tasks: задачи из tasks.json, deleted скрыты, поля skipped нет",
              st == 200 and doc.get("project") == "alpha"
              and sorted(tasks) == [1, 2, 3, 5] and "skipped" not in doc,
              body.decode("utf-8", "replace"))
        check("поля Task (snake_case) + blocks от сервера",
              all(set(t) == TASK_KEYS for t in tasks.values())
              and tasks.get(2, {}).get("blocks") == [3]
              and tasks.get(3, {}).get("blocked_by") == [2]
              and tasks.get(1, {}).get("owner") == "analyst"
              and tasks.get(1, {}).get("priority") == "medium"
              and tasks.get(1, {}).get("description") == "строка 1\nстрока 2",
              body.decode("utf-8", "replace"))
        check("result в API: непустой побайтно равен (CLI --result set)",
              tasks.get(1, {}).get("result") == RES_TEXT, tasks.get(1))
        check("result в API: пустой у задачи без result; CLI clear и absent корректны",
              tasks.get(2, {}).get("result") == "" and tasks.get(5, {}).get("result") == "",
              (tasks.get(2), tasks.get(5)))

        q = urllib.parse.quote("проект-тест")
        st, _, body = http("GET", f"/api/tasks?project={q}", port)
        subjects = [t["subject"] for t in json_body(body).get("tasks", [])]
        check("кириллический проект через percent-encoding, subject побайтно равен",
              st == 200 and subjects == [cyr], (st, subjects))

        st, _, body = http("GET", "/api/tasks?project=legacy", port)
        lt = json_body(body).get("tasks", [])
        check('legacy файл без result → API result=""',
              st == 200 and len(lt) == 1 and lt[0].get("result") == "", body)

        # --- §4: ошибки и методы ---
        st, _, body = http("GET", "/api/tasks?project=ghost", port)
        check("404 {error} для чужого проекта",
              st == 404 and json_body(body) == {"error": "project not found: 'ghost'"}, body)
        st, _, body = http("GET", "/api/tasks", port)
        check("400 {error} без параметра project",
              st == 400 and json_body(body) == {"error": "missing query parameter: project"}, body)
        st, _, body = http("GET", "/api/tasks?project=broken", port)
        err = json_body(body).get("error", "")
        check("500 {error} при битом tasks.json",
              st == 500 and err.startswith("corrupt file:"), (st, body))
        check("битый tasks.json не изменён (sha256 до/после)",
              hashlib.sha256(broken.read_bytes()).hexdigest() == sha_before
              == hashlib.sha256(broken_bytes).hexdigest())
        st, _, body = http("GET", "/api/projects", port)
        check("селектор работает при битом проекте (/api/projects -> 200)",
              st == 200 and "broken" in {p["name"] for p in json_body(body)})
        for m in ("POST", "PUT", "DELETE", "PATCH"):
            st, hd, body = http(m, "/api/tasks?project=alpha", port)
            check(f"{m} -> 405, Allow: GET, {{error}}",
                  st == 405 and hd.get("Allow") == "GET" and "error" in json_body(body), (st, hd))
        st, hd, body = http("HEAD", "/", port)
        check("HEAD -> 405, Allow: GET", st == 405 and hd.get("Allow") == "GET", (st, hd))
        st, _, body = http("GET", "/nope", port)
        check("неизвестный путь -> 404 {error}",
              st == 404 and json_body(body) == {"error": "not found"}, body)
        st, _, _ = http("GET", "/favicon.ico", port)
        check("/favicon.ico -> 204", st == 204)

        # --- Р.9: задача, созданная при открытом UI, сразу видна серверу ---
        t0 = time.time()
        run_cli(exe, data_dir, "task", "create", "alpha", "Появится при открытом UI", "--status", "in_progress")
        seen = None
        while time.time() - t0 < 6:
            st, _, body = http("GET", "/api/tasks?project=alpha", port)
            if 6 in [t["id"] for t in json_body(body).get("tasks", [])]:
                seen = round(time.time() - t0, 2)
                break
            time.sleep(0.25)
        check("задача из CLI видна серверу <= 6 с (доска опрашивает раз в 5 с)", seen is not None)
        print(f"     задача #6 видна в API через {seen} с; polling доски -- 5 с")

        rows = listeners(port)
        own = [r for r in rows if r[2] == str(proc.pid)]
        check("netstat: сервер слушает только 127.0.0.1:<port> (один сокет, pid процесса)",
              len(own) == 1 and own[0][0] == f"127.0.0.1:{port}"
              and all(r[0].startswith("127.0.0.1:") for r in rows), rows)

        # --- остановка ---
        proc.terminate()
        out, err = proc.communicate(timeout=5)
        lines = out.decode("utf-8").splitlines()
        check("stdout при старте: URL и подсказка, ничего лишнего",
              lines[:2] == [f"taskcraft ui: http://127.0.0.1:{port}/", "read-only; Ctrl+C to stop"], lines)
        check("после остановки порт свободен, висящего процесса нет",
              proc.returncode is not None and not [r for r in listeners(port) if r[2] == str(proc.pid)])
    finally:
        if proc is not None and proc.poll() is None:
            proc.kill()
            proc.communicate()
        if a.keep_data:
            print(f"data kept: {data_dir}")
        else:
            shutil.rmtree(data_dir, ignore_errors=True)

    failed = [name for name, ok in results if not ok]
    if failed:
        print(f"UI PROBE FAIL: {len(failed)} of {len(results)}")
        return 1
    print(f"UI PROBE OK ({len(results)} checks)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
