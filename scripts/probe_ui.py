# -*- coding: utf-8 -*-
"""taskcraft ui probe: Кр.6 и Р.9 из docs/storage-and-tools-spec.md + §11 (v0.4).

Запускает `taskcraft-cli ui` с временным каталогом данных (через --data-dir),
готовит данные обычным CLI и проверяет HTTP-API доски, привязку к 127.0.0.1
и остановку сервера. Проверяет human write-маршруты project-create/task-create/transfer/accept/status/comments,
strict edit пяти полей (#2), создание проекта из header/empty state (#75), security-отказы 415/403 и транспорт:
тела >1 КБ (кириллица), Expect: 100-continue, второй запрос на том же соединении,
"visyashchiy" klient ne blokiruet ostalnykh. S fazy D4 dopolnitelno: UI-kontrakt
v served HTML (deystvie "Peredat v razrabotku", chekboks "Podtverzhdeno chelovekom",
beydzh "podtverzhdeno chelovekom", klaviaturnaya tsel .card-subject vmesto role=button),
forma redaktirovaniya i chelovecheskiy potok create -> transfer -> accept.
Brauzernuyu chast (otrisovku, drawer, polling) probe ne zamenyaet — ee proveryaet
Playwright na vremennom data-dir.

    python scripts/probe_ui.py [--exe <taskcraft-cli.exe>] [--port 7879] [--keep-data]

Kod vozvrata 0 i stroka `UI PROBE OK` — uspekha.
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
LABELS = ["Бэклог", "В проработке", "Очередь", "В разработке", "Ревью", "На тестировании", "Заблокированы", "Готово"]
TASK_KEYS = {
    "id", "project", "subject", "description", "result", "status", "work_type", "priority",
    "human_accepted", "owner", "blocked_by", "created_at", "updated_at", "blocks",
    # v0.5 шина (#46, §12.6): отдаются аддитивно, у незахваченной задачи = null
    "claimed_by", "claimed_at", "lease_until",
    # #79 вложения: read-view (path + inline text_extract), у задачи без файлов = []
    "attachments",
    # #80 периодические: правило повтора и ссылка на закрытый цикл (null у обычных задач)
    "repeat", "recurring_from",
    # #85 стадия ревью: read-shape всегда отдаёт ключ (null, пока ревьюер не назначен),
    # в файле ключ появляется только когда задан (skip_serializing_if none).
    "reviewer",
}
RES_TEXT = "Итог: строка 1\nстрока 2"
# §11: точные тексты security-ошибок (assert'ы на полное равенство)
ERR_MEDIA_TYPE = "unsupported media type: Content-Type must be application/json"
ERR_ORIGIN = "forbidden Origin: only http://127.0.0.1:7878 and http://localhost:7878 are allowed"
ERR_HOST = "forbidden Host: only 127.0.0.1:7878 and localhost:7878 are allowed"
# Host-allowlist (§11) с #59/DEF-10 СЛЕДУЕТ за фактическим --port: probe на temp-порту
# больше не подменяет заголовки на 127.0.0.1:7878 (set_allowlist вызывается в main).
ALLOWED_HOST = "127.0.0.1:7878"


def set_allowlist(port: int) -> None:
    """Привязать allowlist и точные тексты 403 к фактическому порту сервера (#59/DEF-10)."""
    global ERR_ORIGIN, ERR_HOST, ALLOWED_HOST
    ALLOWED_HOST = f"127.0.0.1:{port}"
    ERR_ORIGIN = (
        f"forbidden Origin: only http://127.0.0.1:{port} "
        f"and http://localhost:{port} are allowed"
    )
    ERR_HOST = f"forbidden Host: only 127.0.0.1:{port} and localhost:{port} are allowed"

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


def http(method, path, port, data=None, headers=None):
    """(status, headers, body) — тело как bytes, декодируем UTF-8 явно."""
    req = urllib.request.Request(f"http://127.0.0.1:{port}{path}", method=method,
                                 data=data, headers=headers or {})
    try:
        with urllib.request.urlopen(req, timeout=5) as r:
            return r.status, dict(r.headers), r.read()
    except urllib.error.HTTPError as e:
        return e.code, dict(e.headers), e.read()


def raw_request(port, request_bytes, timeout=5):
    """Raw-сокет: отправить всё, прочитать ответ до закрытия соединения."""
    s = socket.create_connection(("127.0.0.1", port), timeout=timeout)
    try:
        s.sendall(request_bytes)
        chunks = []
        while True:
            b = s.recv(65536)
            if not b:
                break
            chunks.append(b)
        return b"".join(chunks)
    finally:
        s.close()


def raw_request_expect_continue(port, head_bytes, body_bytes, timeout=10):
    """Отправить заголовки с Expect: 100-continue, дождаться interim, отправить тело."""
    s = socket.create_connection(("127.0.0.1", port), timeout=timeout)
    try:
        s.sendall(head_bytes)
        interim = b""
        while b"100 Continue" not in interim:
            b = s.recv(4096)
            if not b:
                raise AssertionError("connection closed before 100 Continue")
            interim += b
        s.sendall(body_bytes)
        chunks = [interim]
        while True:
            b = s.recv(65536)
            if not b:
                break
            chunks.append(b)
        return b"".join(chunks)
    finally:
        s.close()


def parse_response(raw):
    """(status, headers, body-bytes) из raw-ответа; interim 100 Continue пропускается."""
    while raw.startswith(b"HTTP/1.1 100 Continue"):
        raw = raw.split(b"\r\n\r\n", 1)[1]
    head, _, body = raw.partition(b"\r\n\r\n")
    lines = head.decode("utf-8", "replace").split("\r\n")
    status = int(lines[0].split()[1])
    headers = {}
    for line in lines[1:]:
        k, _, v = line.partition(":")
        headers[k.strip().lower()] = v.strip()
    return status, headers, body


def build_post(path, body_obj, extra_headers=(), expect_continue=False, host=None):
    """(head_bytes, body_bytes) POST-запроса; Host по умолчанию — фактический allowlist §11.

    #59/DEF-10: дефолт берётся в момент вызова (ALLOWED_HOST привязан к --port),
    а не в момент определения функции.
    """
    host = host or ALLOWED_HOST
    body = json.dumps(body_obj, ensure_ascii=False).encode("utf-8")
    lines = [
        f"POST {path} HTTP/1.1",
        f"Host: {host}",
        "Content-Type: application/json",
        f"Content-Length: {len(body)}",
        "Connection: close",
        *extra_headers,
    ]
    if expect_continue:
        lines.insert(4, "Expect: 100-continue")
    head = ("\r\n".join(lines) + "\r\n\r\n").encode("utf-8")
    return head, body


def post_json(port, path, body_obj, **kw):
    """POST через raw-сокет -> (status, parsed-json-or-None, raw-body-bytes)."""
    head, body = build_post(path, body_obj, **kw)
    st, _, rb = parse_response(raw_request(port, head + body))
    try:
        return st, json.loads(rb.decode("utf-8")), rb
    except ValueError:
        return st, None, rb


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
    ap.add_argument("--port", type=int, default=7879,
                    help="default 7879; live board occupies 7878 — probe aborts if the port is in use; Host/Origin allowlist follows the selected port")
    ap.add_argument("--allow-live-port", action="store_true",
                    help="Allow running on port 7878 (live board port). DANGER: may mutate real user data. Use only if you know 7878 is free.")
    ap.add_argument("--keep-data", action="store_true")
    a = ap.parse_args()

    exe = Path(a.exe)
    if not exe.is_file():
        raise SystemExit(f"not found: {exe} (run cargo build --release)")
    port = a.port

    # Safety barrier: refuse to run on live board port (7878) without explicit flag.
    # DEF-19: барьер — ОТДЕЛЬНЫЙ сигнал, exit code 2 (не 1, которым заканчиваются
    # проваленные проверки); сообщение уходит в stderr.
    if port == 7878 and not a.allow_live_port:
        # Also check if 7878 is actually in use
        busy_7878 = [r for r in listeners(7878) if r[1].upper() == "LISTENING"]
        in_use = " (PORT IN USE by live board!)" if busy_7878 else ""
        print(
            f"REFUSED: port 7878 is the live board port. Running probe on it may mutate real user data.\n"
            f"Use --port <other> (e.g. 17879) for safe parallel runs, or --allow-live-port if 7878 is truly free.{in_use}",
            file=sys.stderr,
        )
        raise SystemExit(2)

    # If allow-live-port given, still check if port is already in use
    busy = [r for r in listeners(port) if r[1].upper() == "LISTENING"]
    if busy:
        raise SystemExit(f"port {port} is already in use: {busy}")

    # #59/DEF-10: allowlist Host/Origin и точные тексты 403 — от фактического порта.
    set_allowlist(port)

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
        help_top = run_cli(exe, data_dir, "--help")
        help_ui = run_cli(exe, data_dir, "ui", "--help")
        check("CLI help без «read-only» (AC17)",
              "read-only" not in help_top and "read-only" not in help_ui,
              (help_top[:200], help_ui[:200]))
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
        # Защита от stale include_str! (sccache): бинарник обязан отдавать текущий исходник.
        src_html = (ROOT / "src" / "ui" / "index.html").read_bytes()

        def norm_eol(raw: bytes) -> bytes:
            """DEF-26 (#65): рабочее дерево живёт с core.autocrlf=true (LF), а `git archive`
            отдаёт CRLF-байты — сравниваем содержимое с точностью до переводов строк."""
            return raw.replace(b"\r\n", b"\n")

        check("served HTML равен src/ui/index.html с точностью до EOL (бинарник не stale, DEF-26)",
              norm_eol(body) == norm_eol(src_html), (len(body), len(src_html)))
        check("HTML вшит, внешних хостов нет",
              html.lstrip().lower().startswith("<!doctype html>")
              and "http://" not in html.replace("http://www.w3.org/2000/svg", "")
              and "https://" not in html)
        check("8 колонок-статусов в HTML", all(label in html for label in LABELS))
        check("drawer показывает ревьюера (#85)", "ревьюер: ' + t.reviewer" in html)
        check("HTML #76: graphite contrast, responsive shell и claim отдельно от owner",
              "--text-3: #65707A;" in html and "width: min(520px, 100%);" in html
              and "grid-template-columns: auto minmax(0, 1fr) auto;" in html
              and "class: 'card-claim'" in html and "text: 'взято агентом'" in html
              and "text: 'Взял в работу ' + t.claimed_by" in html
              and 'class="drawer-time project-meta"' in html
              and ".card:focus-within" in html)
        check("HTML: «Ответ исполнителя» ровно один раз (drawer, не карточка)",
              html.count("Ответ исполнителя") == 1)
        check("HTML: кнопка «Новая задача» и метка «запись: человек» (§8.1)",
              "Новая задача" in html and "запись: человек" in html)
        check("HTML: без вводящего в заблуждение «read-only» (AC17)",
              "read-only" not in html)
        check("HTML: форма создания — dialog + поля + .form-error (§8.2)",
              'aria-labelledby="form-title"' in html and 'id="form-subject"' in html
              and 'id="form-description"' in html and 'id="form-priority"' in html
              and 'class="form-error"' in html)
        check("HTML #2: drawer редактирует ровно subject/description/priority/owner/blocked_by",
              all(x in html for x in (
                  'id="drawer-edit"', "id: 'edit-form'", "id: 'edit-subject'",
                  "id: 'edit-description'", "id: 'edit-priority'", "id: 'edit-owner'",
                  "id: 'edit-blocked-by'", "id: 'edit-submit'", "id: 'edit-cancel'",
                  "id: 'edit-error'", "'/edit?project='",
                  "owner: owner.value.trim() || null", "blocked_by: blocked_by_ids"))
              and "method: 'DELETE'" not in html)
        check("HTML #2: polling не стирает edit-форму, focus-trap исключает скрытую кнопку",
              "if (editingTaskId === id) { markOpen(id); return; }" in html
              and "tabStops(el.drawerRoot)" in html
              and "button:enabled" in html and "n.getClientRects().length" in html)
        check("HTML #2 fix: no-op явно renderDrawer; stale POST изолирован edit session token",
              "function invalidateEditSession()" in html
              and "const activeEdit = editSessionGeneration === session" in html
              and "syncTasks(state.tasks.map((task) => task.id === t.id ? updated : task), true, !activeEdit)" in html
              and "renderDrawer(updated);" in html)
        check("HTML: drawer не превращает отсутствующие секции в текст null",
              "function replaceDrawerChildren(...children)" in html
              and "children.flat(Infinity).filter((c) => c !== null && c !== undefined && c !== false)" in html
              and html.count("el.drawerBody.replaceChildren(") == 1)
        check("HTML #72: страница проекта, форма и безопасные ссылки",
              all(x in html for x in (
                  'id="project-page-btn"', 'id="project-page"', 'id="project-back"',
                  'id="project-edit"', 'id="project-form"', 'id="project-author"',
                  'id="project-description-input"', 'id="project-links-input"',
                  'id="project-about-input"', 'id="project-save"', 'id="project-cancel"',
                  'id="project-form-error"', "'/api/project?project='",
                  "'/api/project/edit?project='", "noreferrer noopener",
                  "function safeProjectLink(value)", "new URL(value)",
                  "url.protocol === 'http:'", "url.protocol === 'https:'",
                  "url.hostname", ".map(safeProjectLink).filter(Boolean)",
                  "const generation = projectEditGeneration"))
              and html.count("generation !== projectEditGeneration") >= 2
              and "method: 'DELETE'" not in html)
        check("HTML #75: создание проекта в header/empty state, strict POST и keyboard/focus",
              all(x in html for x in (
                  'id="new-project-btn"', "id: 'empty-project-create'", "id: 'empty-task-create'",
                  'id="project-create-root"', 'id="project-create-form"',
                  'id="project-create-name"', 'id="project-create-submit"',
                  'id="project-create-cancel"', 'id="project-create-error"',
                  "postJson('/api/projects', { name, first: !separate, separate, primary })", "Создать первую задачу",
                  "projectCreateReturnFocus", "projectCreateGeneration",
                  "let projectsRequestSequence = 0;", "const sequence = ++projectsRequestSequence;",
                  "if (sequence !== projectsRequestSequence) return;", "projectsRequestSequence += 1;",
                  "await loadProjects(!state.started || state.projects.length === 0)",
                  "el.projectCreateClose.focus();",
                  "el.projectCreateRoot.addEventListener('keydown'"))
              and "method: 'DELETE'" not in html)

        # --- §11 D4: UI-контракт v0.4 в served HTML (transfer / accept / бейдж / клавиатура) ---
        check("HTML: отдельные действия для человека и очереди команды (§8.3)",
              "card-action" in html and "Назначить человеку" in html and "В очередь" in html
              and "team.canPublish(t)" in html and "publish.open = true" in html
              and ".card-action { display: block; margin-top: 8px; text-align: left; "
              "font: 400 12px/1.4 var(--font); color: var(--text-2); }" in html
              and ".card-action:hover { color: var(--text); text-decoration: underline; }" in html
              and ".card-action:focus-visible { outline: 2px solid var(--accent); "
              "outline-offset: 2px; }" in html)
        check("HTML: блок передачи в drawer — .transfer margin-top 24 + POST /transfer (§8.3)",
              ".transfer { margin-top: 24px; padding-top: 20px; border-top: 1px solid var(--border); }" in html
              and "/transfer?project=" in html
              and "transfer-owner" in html)
        check("HTML: чекбокс «Подтверждено человеком» + POST /accept (§8.4)",
              "accept-label" in html and "Подтверждено человеком" in html
              and "/accept?project=" in html
              and ".accept-label { display: flex; align-items: center; gap: 8px; "
              "min-height: 32px; cursor: pointer; }" in html
              and ".accept-box { display: inline-flex; width: 18px; height: 18px; "
              "flex-shrink: 0; align-items: center; justify-content: center; "
              "border-radius: var(--radius-chip); border: 1.5px solid var(--border); "
              "background: var(--surface); transition: border-color 120ms ease, "
              "background-color 120ms ease; }" in html
              and ".accept-flag:checked + .accept-box { border-color: var(--accent); "
              "background: var(--accent); }" in html
              and ".accept-flag:focus-visible + .accept-box { outline: 2px solid var(--accent); "
              "outline-offset: 2px; }" in html
              and ".accept-flag:disabled + .accept-box { opacity: .55; cursor: default; }" in html)
        check("HTML: бейдж «подтверждено человеком» только при human_accepted=true (§4.1)",
              "card-accepted" in html and "подтверждено человеком" in html
              and ".card-accepted { display: inline-block; margin-top: 8px; "
              "margin-right: 4px; padding: 1px 6px 2px; border-radius: 4px; "
              "border: 1px solid var(--border); background: transparent; "
              "font-family: var(--mono); font-variant-numeric: tabular-nums; "
              "font-size: 12px; color: var(--text-2); }" in html
              and "t.human_accepted !== true" in html)
        check("HTML: клавиатурный контракт v0.4 — карточка не role=button, цель .card-subject (§4.1)",
              "role: 'button'" not in html and 'role="button"' not in html
              and "tabindex: '0'" not in html
              and "h('button', { type: 'button', class: 'card-subject'" in html
              and ".card:focus-within { outline: 2px solid var(--accent); "
              "outline-offset: 2px; }" in html
              and "querySelector('.card-subject')" in html)

        # --- §11/#53: drag&drop карточек тем же POST /status (slice B) ---
        check("B1/B6: draggable-контейнер и drop-таргеты используют существующий POST /status",
              "draggable: 'true'" in html and "installDropTarget(col, s.key)" in html
              and "async function moveTaskToStatus(id, status)" in html
              and "'/api/tasks/' + id + '/status?project='" in html
              and "addEventListener('dragstart'" in html
              and "addEventListener('drop'" in html)
        check("B2: drop в in_progress без owner открывает знакомую форму исполнителя без POST",
              "if (status === 'in_progress' && !task.owner)" in html
              and "openDrawer(id, subject);" in html
              and "showTransferForStatusChange(id);" in html)
        check("B3: optimistic-move + rollback + дословная .form-error на карточке",
              "const optimistic = state.tasks.map" in html
              and "syncTasks(optimistic, true)" in html
              and "const rolledBack = state.tasks.map" in html
              and "syncTasks(rolledBack, false)" in html
              and "class: 'form-error card-error'" in html
              and "showFieldError(currentEntry.el.querySelector('.card-error'), e)" in html)
        check("B4/B5: фокус на subject после drop; статичный индикатор без drag-анимаций",
              "currentSubject.focus()" in html
              and ".col.is-drop-target .lane" in html
              and ".card.is-dragging" in html
              and "@media (prefers-reduced-motion: reduce)" in html)
        check("B2/B4 review: owner submit через /status, polling guard, generation и focus guard",
              "if (pendingTransferForStatus === id && state.byId.get(id)?.status !== 'backlog')" in html
              and "{ status: 'in_progress', owner }" in html
              and "async function refreshTasks(preserveMoves = true)" in html
              and "const visibleTasks = preserveMoves ? tasks.map" in html
              and "await refreshTasks(false)" in html
              and "generation !== boardGeneration" in html
              and "pendingMoves.get(key) === generation" in html
              and "const focusStayedOnMove" in html
              and "el.drawerRoot.hidden && el.formRoot.hidden && focusStayedOnMove" in html)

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

        # --- #75: создание проекта через strict localhost write API ---
        created_name = "ui-created"
        st, created, _ = post_json(port, "/api/projects", {"name": created_name},
                                   extra_headers=[f"Origin: http://localhost:{port}"],
                                   host=f"localhost:{port}")
        check("POST /api/projects -> 201 ProjectMeta через Store::project_create",
              st == 201 and set(created or {}) == {"name", "created_at"}
              and created.get("name") == created_name and bool(created.get("created_at")), (st, created))
        created_meta = data_dir / created_name / "project.json"
        created_tasks = data_dir / created_name / "tasks.json"
        check("созданный проект имеет project.json и пустой tasks.json",
              created_meta.is_file() and created_tasks.is_file()
              and json.loads(created_tasks.read_text(encoding="utf-8"))["tasks"] == [])
        st, _, body = http("GET", "/api/projects", port)
        listed = {p["name"]: p for p in json_body(body)}
        check("GET /api/projects содержит новый проект с task_count=0 и прежними 3 полями",
              st == 200 and listed.get(created_name, {}).get("task_count") == 0
              and set(listed.get(created_name, {})) == {"name", "created_at", "task_count"}, listed.get(created_name))
        st, _, body = http("GET", f"/api/tasks?project={created_name}", port)
        check("GET /api/tasks нового проекта -> пустая доска",
              st == 200 and json_body(body) == {"project": created_name, "tasks": []}, body)

        meta_sha = hashlib.sha256(created_meta.read_bytes()).hexdigest()
        tasks_sha = hashlib.sha256(created_tasks.read_bytes()).hexdigest()
        st, rejected, _ = post_json(port, "/api/projects", {"name": created_name})
        check("project create дубль -> 409 точная ошибка, файлы не изменены",
              st == 409 and rejected == {"error": f"project already exists: '{created_name}'"}
              and hashlib.sha256(created_meta.read_bytes()).hexdigest() == meta_sha
              and hashlib.sha256(created_tasks.read_bytes()).hexdigest() == tasks_sha, (st, rejected))
        for payload, expected in (
            ({"name": ""}, "invalid project name: must not be empty"),
            ({"name": "bad/name"}, "invalid project name: must not contain"),
            ({"name": "strict", "description": "x"}, "unknown field `description`"),
            ({}, "missing field `name`"),
        ):
            st, rejected, _ = post_json(port, "/api/projects", payload)
            check(f"project create rejection: {expected}",
                  st == 400 and expected in (rejected or {}).get("error", ""), (st, rejected))
        check("invalid project create не создал каталоги", not (data_dir / "bad").exists()
              and not (data_dir / "strict").exists())
        payload = json.dumps({"name": "refused"}).encode("utf-8")
        no_ct = (b"POST /api/projects HTTP/1.1\r\nHost: " + ALLOWED_HOST.encode()
                 + b"\r\nContent-Length: " + str(len(payload)).encode()
                 + b"\r\nConnection: close\r\n\r\n" + payload)
        st, _, rb = parse_response(raw_request(port, no_ct))
        check("project create без Content-Type -> 415 точная ошибка",
              st == 415 and json.loads(rb.decode("utf-8")) == {"error": ERR_MEDIA_TYPE}, rb[:120])
        st, rejected, _ = post_json(port, "/api/projects", {"name": "refused"},
                                    extra_headers=["Origin: http://evil.example"])
        check("project create чужой Origin -> 403 точная ошибка",
              st == 403 and rejected == {"error": ERR_ORIGIN}, (st, rejected))
        st, rejected, _ = post_json(port, "/api/projects", {"name": "refused"},
                                    host="evil.example:7878")
        check("project create чужой Host -> 403 точная ошибка; отказов на диске нет",
              st == 403 and rejected == {"error": ERR_HOST}
              and not (data_dir / "refused").exists(), (st, rejected))
        st, hd, _ = http("DELETE", "/api/projects", port)
        check("DELETE /api/projects -> 405; удаление проекта не добавлено",
              st == 405 and hd.get("Allow") == "GET, POST" and created_meta.is_file(), (st, hd))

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
              and all(tasks.get(1, {}).get(k) is None
                      for k in ("claimed_by", "claimed_at", "lease_until"))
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
        check('legacy файл без result/work_type -> API result="", work_type=general',
              st == 200 and len(lt) == 1 and lt[0].get("result") == ""
              and lt[0].get("work_type") == "general", body)

        # --- #72: read/edit страницы проекта, strict/security/no-op, tasks.json не меняется ---
        page_meta = data_dir / "alpha" / "project.json"
        page_about = data_dir / "alpha" / "ABOUT.md"
        alpha_tasks = data_dir / "alpha" / "tasks.json"
        tasks_sha = hashlib.sha256(alpha_tasks.read_bytes()).hexdigest()
        legacy_meta_sha = hashlib.sha256(page_meta.read_bytes()).hexdigest()
        st, _, body = http("GET", "/api/project?project=alpha", port)
        page = json_body(body)
        check("GET /api/project: legacy metadata + пустой ABOUT, чтение без записи",
              st == 200 and page.get("name") == "alpha" and page.get("description") == ""
              and page.get("links") == [] and page.get("about") == ""
              and page.get("updated_at") is None and page.get("author") is None
              and hashlib.sha256(page_meta.read_bytes()).hexdigest() == legacy_meta_sha
              and not page_about.exists(), (st, page))
        st, page, _ = post_json(port, "/api/project/edit?project=alpha", {
            "author": "Андрей",
            "description": "Контекст для человека и manager",
            "links": ["https://example.com/docs"],
            "about": "# Правила\n\n- сначала прочитать ABOUT.md",
        })
        check("POST /api/project/edit: человек сохраняет description/links/about + audit",
              st == 200 and page.get("description") == "Контекст для человека и manager"
              and page.get("links") == ["https://example.com/docs"]
              and page.get("about") == "# Правила\n\n- сначала прочитать ABOUT.md\n"
              and page.get("author") == "Андрей" and bool(page.get("updated_at")), (st, page))
        check("project page: ABOUT.md UTF-8/LF, tasks.json не изменён",
              "Правила".encode("utf-8") in page_about.read_bytes()
              and b"\r" not in page_about.read_bytes()
              and hashlib.sha256(alpha_tasks.read_bytes()).hexdigest() == tasks_sha)
        st, _, body = http("GET", "/api/project?project=alpha", port)
        check("GET /api/project возвращает сохранённую страницу",
              st == 200 and json_body(body) == page, (st, body[:200]))
        meta_sha = hashlib.sha256(page_meta.read_bytes()).hexdigest()
        about_sha = hashlib.sha256(page_about.read_bytes()).hexdigest()
        st, noop, _ = post_json(port, "/api/project/edit?project=alpha", {
            "author": "другой", "description": "Контекст для человека и manager",
            "links": ["https://example.com/docs"],
            "about": "# Правила\n\n- сначала прочитать ABOUT.md\n",
        })
        check("project edit no-op: audit и sha256 обоих файлов неизменны",
              st == 200 and noop.get("author") == "Андрей"
              and noop.get("updated_at") == page.get("updated_at")
              and hashlib.sha256(page_meta.read_bytes()).hexdigest() == meta_sha
              and hashlib.sha256(page_about.read_bytes()).hexdigest() == about_sha, (st, noop))
        for payload, expected in (
            ({"author": "h", "path": "../tasks.json"}, "unknown field `path`"),
            ({"author": "h", "links": ["file:///etc/passwd"]}, "invalid project link:"),
            ({"author": " ", "description": "x"}, "project author must not be empty"),
        ):
            st, rejected, _ = post_json(port, "/api/project/edit?project=alpha", payload)
            check(f"project edit rejection: {expected}",
                  st == 400 and expected in (rejected or {}).get("error", "")
                  and hashlib.sha256(page_meta.read_bytes()).hexdigest() == meta_sha
                  and hashlib.sha256(page_about.read_bytes()).hexdigest() == about_sha,
                  (st, rejected))
        st, rejected, _ = post_json(port, "/api/project/edit?project=alpha",
                                    {"author": "h", "description": "forbidden"},
                                    extra_headers=["Origin: http://evil.example"])
        check("project edit чужой Origin -> 403 без мутации",
              st == 403 and rejected == {"error": ERR_ORIGIN}
              and hashlib.sha256(page_meta.read_bytes()).hexdigest() == meta_sha, (st, rejected))
        st, rejected, _ = post_json(port, "/api/project/edit?project=alpha",
                                    {"author": "h", "description": "forbidden"},
                                    host="evil.example:7878")
        check("project edit чужой Host -> 403 без мутации",
              st == 403 and rejected == {"error": ERR_HOST}
              and hashlib.sha256(page_meta.read_bytes()).hexdigest() == meta_sha, (st, rejected))
        st, hd, _ = http("DELETE", "/api/project/edit?project=alpha", port)
        check("DELETE /api/project/edit -> 405, удаление проекта не добавлено",
              st == 405 and hd.get("Allow") == "GET, POST", (st, hd))
        st, _, body = http("GET", "/api/projects", port)
        check("project_list/API сохраняет прежние ровно 3 поля после edit",
              st == 200 and all(set(p) == {"name", "created_at", "task_count"}
                                for p in json_body(body)), body[:200])

        # --- §4: ошибки и методы ---
        st, _, body = http("GET", "/api/tasks?project=ghost", port)
        # DEF-4/#60: the 404 message names the searched data dir, so match the prefix.
        check("404 {error} для чужого проекта",
              st == 404 and json_body(body).get("error", "").startswith(
                  "project 'ghost' not found in data dir '"), body)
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
        for m in ("PUT", "DELETE", "PATCH"):
            st, hd, body = http(m, "/api/tasks?project=alpha", port)
            check(f"{m} /api/tasks -> 405, Allow: GET, POST, {{error}}",
                  st == 405 and hd.get("Allow") == "GET, POST" and "error" in json_body(body), (st, hd))
        st, hd, body = http("POST", "/api/projects", port)
        check("POST /api/projects без Content-Type -> 415, {error}",
              st == 415 and json_body(body) == {"error": ERR_MEDIA_TYPE}, (st, hd, body))
        st, hd, body = http("POST", "/nope", port)
        check("POST /nope -> 405, Allow: GET (как раньше)",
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

        # --- §11 write API: create / transfer / accept + security + транспорт ---
        run_cli(exe, data_dir, "project", "create", "w")
        wfile = data_dir / "w" / "tasks.json"

        st, t, _ = post_json(port, "/api/tasks",
                             {"project": "w", "subject": "из UI", "description": "d"})
        check("POST /api/tasks -> 200: backlog/general, owner null, human_accepted false, priority medium",
              st == 200 and t.get("status") == "backlog" and t.get("owner") is None
              and t.get("work_type") == "general"
              and t.get("human_accepted") is False and t.get("priority") == "medium"
              and t.get("id") == 1, (st, t))

        sha_before = hashlib.sha256(wfile.read_bytes()).hexdigest()
        st, t, _ = post_json(port, "/api/tasks",
                             {"project": "w", "subject": "x", "status": "completed"})
        check("create с запрещённым ключом status -> 400 unknown field",
              st == 400 and (t or {}).get("error", "").startswith("unknown field `status`"), (st, t))
        st, t, _ = post_json(port, "/api/tasks",
                             {"project": "w", "subject": "x", "human_accepted": True})
        check("create с запрещённым ключом human_accepted -> 400 unknown field",
              st == 400 and (t or {}).get("error", "").startswith("unknown field `human_accepted`"),
              (st, t))
        st, t, _ = post_json(port, "/api/tasks", {"project": "w", "subject": "   "})
        check("create пустой subject -> 400 точная ошибка store",
              st == 400 and t == {"error": "task subject must not be empty"}, (st, t))
        st, t, _ = post_json(port, "/api/tasks",
                             {"project": "w", "subject": "x", "priority": "urgent"})
        check("create невалидный priority -> 400 точная ошибка store",
              st == 400 and t == {"error": "invalid priority: 'urgent' "
                                           "(allowed: low, medium, high, critical)"}, (st, t))
        st, t, _ = post_json(port, "/api/tasks", {"project": "ghost-x", "subject": "x"})
        check("create несуществующий проект -> 404 точная ошибка store",
              st == 404 and t.get("error", "").startswith(
                  "project 'ghost-x' not found in data dir '"), (st, t))
        check("отклонённые create не мутировали tasks.json (sha256)",
              hashlib.sha256(wfile.read_bytes()).hexdigest() == sha_before)

        # --- #2: strict edit пяти человеческих полей, без удаления и служебных полей ---
        run_cli(exe, data_dir, "project", "create", "e")
        run_cli(exe, data_dir, "task", "create", "e", "исходная", "--status", "completed",
                "--owner", "analyst", "--description", "старое описание")
        run_cli(exe, data_dir, "task", "create", "e", "блокер", "--status", "pending")
        run_cli(exe, data_dir, "task", "update", "e", "1", "--result", "не трогать")
        st, t, _ = post_json(port, "/api/tasks/1/accept?project=e", {"accepted": True})
        check("edit fixture: completed + human_accepted=true", st == 200 and t.get("human_accepted") is True)
        efile = data_dir / "e" / "tasks.json"
        st, t, _ = post_json(port, "/api/tasks/1/edit?project=e", {
            "subject": "отредактировано из UI",
            "description": "строка 1\nстрока 2",
            "priority": "high",
            "owner": None,
            "blocked_by": [2, 2],
        })
        check("POST /edit -> 200: пять полей сохранены, owner=null, blocked_by нормализован",
              st == 200 and t.get("subject") == "отредактировано из UI"
              and t.get("description") == "строка 1\nстрока 2" and t.get("priority") == "high"
              and t.get("owner") is None and t.get("blocked_by") == [2], (st, t))
        check("POST /edit не меняет status/human_accepted/result/claim",
              t.get("status") == "completed" and t.get("human_accepted") is True
              and t.get("result") == "не трогать"
              and all(t.get(k) is None for k in ("claimed_by", "claimed_at", "lease_until")), t)
        st, _, body = http("GET", "/api/tasks?project=e", port)
        edited = {x["id"]: x for x in json_body(body).get("tasks", [])}.get(1, {})
        check("GET после /edit: редактирование персистентно, служебные поля прежние",
              st == 200 and edited.get("subject") == "отредактировано из UI"
              and edited.get("human_accepted") is True and edited.get("result") == "не трогать"
              and edited.get("blocked_by") == [2], edited)
        st, t, _ = post_json(port, "/api/tasks/1/edit?project=e", {"priority": "critical"})
        check("частичный /edit меняет только priority",
              st == 200 and t.get("priority") == "critical"
              and t.get("subject") == "отредактировано из UI" and t.get("blocked_by") == [2], (st, t))

        edit_rejections = [
            ({"subject": "x", "status": "deleted"}, "unknown field `status`"),
            ({"subject": "x", "human_accepted": False}, "unknown field `human_accepted`"),
            ({"subject": "   "}, "task subject must not be empty"),
            ({"priority": "urgent"}, "invalid priority: 'urgent'"),
            ({"blocked_by": [1]}, "task #1 cannot block itself"),
            ({"blocked_by": [99]}, "invalid blocked_by: task #99 not found"),
        ]
        for payload, expected in edit_rejections:
            sha_before = hashlib.sha256(efile.read_bytes()).hexdigest()
            st, t, _ = post_json(port, "/api/tasks/1/edit?project=e", payload)
            check(f"edit rejection {expected} -> 400 без записи",
                  st == 400 and expected in (t or {}).get("error", "")
                  and hashlib.sha256(efile.read_bytes()).hexdigest() == sha_before, (st, t))
        sha_before = hashlib.sha256(efile.read_bytes()).hexdigest()
        st, t, _ = post_json(port, "/api/tasks/1/edit?project=e", {"subject": "запрещено"},
                             extra_headers=["Origin: http://evil.example"])
        check("edit чужой Origin -> 403 точная ошибка, файл не изменён",
              st == 403 and t == {"error": ERR_ORIGIN}
              and hashlib.sha256(efile.read_bytes()).hexdigest() == sha_before, (st, t))
        st, t, _ = post_json(port, "/api/tasks/1/edit?project=e", {"subject": "запрещено"},
                             host="evil.example:7878")
        check("edit чужой Host -> 403 точная ошибка, файл не изменён",
              st == 403 and t == {"error": ERR_HOST}
              and hashlib.sha256(efile.read_bytes()).hexdigest() == sha_before, (st, t))
        payload = json.dumps({"subject": "запрещено"}, ensure_ascii=False).encode("utf-8")
        text_ct = (b"POST /api/tasks/1/edit?project=e HTTP/1.1\r\nHost: " + ALLOWED_HOST.encode()
                   + b"\r\nContent-Type: text/plain\r\nContent-Length: " + str(len(payload)).encode()
                   + b"\r\nConnection: close\r\n\r\n" + payload)
        st, _, rb = parse_response(raw_request(port, text_ct))
        check("edit Content-Type: text/plain -> 415 точная ошибка, файл не изменён",
              st == 415 and json.loads(rb.decode("utf-8")) == {"error": ERR_MEDIA_TYPE}
              and hashlib.sha256(efile.read_bytes()).hexdigest() == sha_before, rb[:120])
        st, hd, _ = http("DELETE", "/api/tasks/1/edit?project=e", port)
        check("DELETE /edit -> 405; удаление не добавлено",
              st == 405 and hd.get("Allow") == "GET, POST"
              and "отредактировано из UI" in efile.read_text(encoding="utf-8"), (st, hd))

        # transfer: успех, только backlog, owner trim, точные ошибки, без мутаций
        st, t, _ = post_json(port, "/api/tasks/1/transfer?project=w", {"owner": "  dev  "})
        check("transfer backlog -> 200: in_progress + owner 'dev' (trim)",
              st == 200 and t.get("status") == "in_progress" and t.get("owner") == "dev", (st, t))
        sha_before = hashlib.sha256(wfile.read_bytes()).hexdigest()
        st, t, _ = post_json(port, "/api/tasks/1/transfer?project=w", {"owner": "x"})
        check("transfer не-backlog -> 409 точная ошибка",
              st == 409 and t == {"error": "task #1 must be in backlog to transfer "
                                           "(current status: 'in_progress')"}, (st, t))
        st, t, _ = post_json(port, "/api/tasks/1/transfer?project=w", {"owner": "   "})
        check("transfer пустой owner -> 400 точная ошибка",
              st == 400 and t == {"error": "transfer owner must not be empty"}, (st, t))
        st, t, _ = post_json(port, "/api/tasks/9/transfer?project=w", {"owner": "x"})
        check("transfer несуществующая задача -> 404 точная ошибка store",
              st == 404 and t == {"error": "task not found: #9 in project 'w'"}, (st, t))
        check("отклонённые transfer не мутировали tasks.json (sha256)",
              hashlib.sha256(wfile.read_bytes()).hexdigest() == sha_before)

        # accept: только completed, no-op, успех виден в GET
        run_cli(exe, data_dir, "task", "update", "w", "1", "--status", "completed")
        st, t, _ = post_json(port, "/api/tasks", {"project": "w", "subject": "вторая"})
        check("create второй задачи -> 200, id=2", st == 200 and t.get("id") == 2, (st, t))
        st, t, _ = post_json(port, "/api/tasks/2/accept?project=w", {"accepted": True})
        check("accept не-completed -> 409 точная ошибка",
              st == 409 and t == {"error": "task #2 must be completed to change human_accepted "
                                           "(current status: 'backlog')"}, (st, t))
        st, t, _ = post_json(port, "/api/tasks/1/accept?project=w", {"accepted": True})
        check("accept completed -> 200 human_accepted=true",
              st == 200 and t.get("human_accepted") is True, (st, t))
        st, _, gb = http("GET", "/api/tasks?project=w", port)
        check("GET /api/tasks отдаёт human_accepted=true после accept",
              st == 200 and any(x["id"] == 1 and x["human_accepted"] is True
                                for x in json_body(gb).get("tasks", [])), gb[:200])
        sha_before = hashlib.sha256(wfile.read_bytes()).hexdigest()
        st, t, _ = post_json(port, "/api/tasks/1/accept?project=w", {"accepted": True})
        check("accept no-op (то же значение) -> 200, файл не изменён (sha256)",
              st == 200 and t.get("human_accepted") is True
              and hashlib.sha256(wfile.read_bytes()).hexdigest() == sha_before, (st, t))
        st, t, _ = post_json(port, "/api/tasks/1/accept?project=w", {})
        check("accept без accepted -> 400 missing field",
              st == 400 and "missing field `accepted`" in (t or {}).get("error", ""), (st, t))
        st, t, _ = post_json(port, "/api/tasks/1/accept?project=w", {"accepted": True, "x": 1})
        check("accept с лишним ключом -> 400 unknown field, файл не изменён (sha256)",
              st == 400 and (t or {}).get("error", "").startswith("unknown field `x`")
              and hashlib.sha256(wfile.read_bytes()).hexdigest() == sha_before, (st, t))

        # --- §10.4/#48: лента комментариев и форма ввода в served HTML ---
        check("HTML §10.1: секция «Комментарии» в drawer (лента + empty + скелеты)",
              "text: 'Комментарии'" in html and "comment-list" in html
              and "Комментариев пока нет" in html and "comment-skel" in html
              and "commentsField(t)" in html,
              "commentsField/лента/empty/скелеты")
        check("HTML §10.1: лента — блоки (не карточки), meta = role-чип + mono author + mono time",
              ".comment-list { display: flex; flex-direction: column; gap: 16px; }" in html
              and ".comment-meta { display: flex; flex-wrap: wrap; align-items: baseline; "
                  "gap: 8px; margin-bottom: 4px; }" in html
              and ".comment-author { font-family: var(--mono); font-size: 12px; "
                  "color: var(--text-3); overflow-wrap: anywhere; }" in html
              and ".comment-time { font-family: var(--mono); font-size: 12px; "
                  "color: var(--text-3); font-variant-numeric: tabular-nums; }" in html)
        check("HTML §10.1: role-чип нейтральный (копия id-чипа, без семанческого цвета)",
              ".comment-role { max-width: 100%; overflow-wrap: anywhere; "
              "padding: 2px 6px; border-radius: var(--radius-chip); "
              "background: var(--bg); font-family: var(--mono); font-size: 12px; "
              "font-weight: 400; color: var(--text-2); }" in html)
        check("HTML §10.1: текст комментария 14/400, pre-wrap, overflow-wrap anywhere",
              ".comment-text { margin: 0; font-size: 14px; font-weight: 400; line-height: 1.5; "
              "color: var(--text); white-space: pre-wrap; overflow-wrap: anywhere; }" in html)
        check("HTML §10.2: changed-сигнал 600 мс (--changed) и погашен при prefers-reduced-motion",
              ".comment { padding-left: 12px; border-left: 1px solid var(--border); border-radius: 0; "
              "transition: background-color 600ms ease; }" in html
              and ".comment.is-changed { background: var(--changed); transition: none; }" in html
              and ".comment.is-changed { background: transparent; }" in html
              and "node.classList.add('is-changed')" in html)
        check("HTML §10.2: ошибка чтения ленты — .form-error под лентой (drawer жив)",
              "showFieldError(errEl, e)" in html and "list.hidden = true" in html)
        check("HTML §10.3: форма — label «Комментарий», textarea.input.comment-input (72/vertical), "
              "кнопка «Отправить» (.btn.btn-primary) в футере gap 8 mt 12",
              "text: 'Комментарий'" in html
              and ".comment-input { min-height: 72px; resize: vertical; line-height: 1.5; }" in html
              and "class: 'input comment-input'" in html
              and "class: 'btn btn-primary', text: 'Отправить'" in html
              and ".comment-form-footer { display: flex; justify-content: flex-end; gap: 8px; "
                  "margin-top: 12px; }" in html
              and ".comment-form { margin-top: 20px; }" in html)
        check("HTML §10.3: disabled + aria-busy, пока текст пуст после trim или запрос в полёте",
              "send.disabled = send.getAttribute('aria-busy') === 'true' "
              "|| input.value.trim() === '';" in html
              and "send.setAttribute('aria-busy', 'true')" in html
              and "send.removeAttribute('aria-busy')" in html)
        check("HTML §10.3: роль «человек», ключ повтора и родитель ответа",
              "const COMMENT_HUMAN = 'человек';" in html
              and "payload.client_message_id" in html and "payload.reply_to" in html
              and "{ author: COMMENT_HUMAN, role: COMMENT_HUMAN, text }" in html
              and "'/api/tasks/' + t.id + '/comments?project='" in html
              and "comment-role-select" not in html
              and "comment-form" in html,
              "роль захардкожена «человек», селектора роли в форме нет")
        check("HTML §10.3: Ctrl/Cmd+Enter отправляет, Esc/focus-trap не сломаны; PUT/DELETE/PATCH в коде нет",
              "if ((ev.ctrlKey || ev.metaKey) && ev.key === 'Enter')" in html
              and "Escape" in html
              and "method: 'PUT'" not in html and "method: 'DELETE'" not in html
              and "method: 'PATCH'" not in html)
        check("HTML §10.1: комментариев нет на карточке (лента только в drawer)",
              "card-comment" not in html and ".card .comment" not in html)

        # --- #65: D2/D3/D4 (fix-раунд по spot-check #48) ---
        _wt = html.split("function renderDrawerWithTransfer(t) {", 1)
        _wt_body = _wt[1].split("\n  function ", 1)[0] if len(_wt) == 2 else ""
        check("HTML §10/D2: передача использует полную карточку с обсуждением и вложениями",
              "renderDrawer(t)" in _wt_body and "commentsField(t)" in html and "attachmentsField(t)" in html,
              "передача теряет содержимое карточки")
        check("HTML §10.3/D3: textarea.input.comment-input перебивает 96px формы -> computed 72px",
              "textarea.input.comment-input { min-height: 72px; }" in html)
        check("HTML §8.2/D3: форма создания сохраняет min-height 96px",
              "textarea.input { height: auto; min-height: 96px;" in html)
        check("HTML §5/D4: focus-trap drawer держит select/textarea (Tab не глотается)",
              "tabStops(el.drawerRoot)" in html and "tabStops(el.formRoot)" in html
              and all(field in html[html.index("function tabStops("):].split("}", 1)[0]
                      for field in ("textarea:enabled", "select:enabled", "summary", "a[href]")))

        # --- v0.5 #47: комментарии — GET/POST /api/tasks/{id}/comments (§5.3) ---
        run_cli(exe, data_dir, "task", "create", "w", "для комментариев", "--status", "pending")
        cid = 3
        cfile = data_dir / "w" / "comments" / f"{cid}.json"
        st, _, body = http("GET", f"/api/tasks/{cid}/comments?project=w", port)
        doc = json.loads(body.decode("utf-8"))
        check("GET /api/tasks/{id}/comments -> 200 {task_id, comments[]}, без файла пусто",
              st == 200 and doc == {"task_id": cid, "comments": []}, (st, doc))
        st, t, _ = post_json(port, f"/api/tasks/{cid}/comments?project=w",
                             {"author": "Андрей", "role": "человек", "text": "Первый — «ёлочки»"})
        check("POST /api/tasks/{id}/comments -> 201 с комментарием (id, author, role, text, created_at)",
              st == 201 and t.get("id") == 1 and t.get("author") == "Андрей"
              and t.get("role") == "человек" and t.get("text") == "Первый — «ёлочки»"
              and bool(t.get("created_at")), (st, t))
        check("комментарий лежит в comments/<id>.json, а НЕ в tasks.json",
              cfile.exists() and "Первый" not in wfile.read_text(encoding="utf-8")
              and "comments" not in json.loads(wfile.read_text(encoding="utf-8")))
        st, t, _ = post_json(port, f"/api/tasks/{cid}/comments?project=w",
                             {"author": "developer2", "role": "developer", "text": "Второй"})
        st, _, body = http("GET", f"/api/tasks/{cid}/comments?project=w", port)
        doc = json.loads(body.decode("utf-8"))
        check("GET отдаёт оба комментария в порядке добавления",
              st == 200 and [c["id"] for c in doc["comments"]] == [1, 2]
              and doc["comments"][1]["role"] == "developer", (st, doc))
        st, t, _ = post_json(port, f"/api/tasks/{cid}/comments?project=w",
                             {"author": "x", "role": "Dev", "text": "t"})
        check("POST с ролью вне набора §2.4 -> 400 точная ошибка",
              st == 400 and t == {"error": "invalid role: 'Dev' (allowed: человек, leader, manager, "
                                           "analyst, designer, developer, tester, agent, system)"}, (st, t))
        st, t, _ = post_json(port, f"/api/tasks/{cid}/comments?project=w",
                             {"author": "x", "role": "developer", "text": "   "})
        check("POST с пустым text -> 400 точная ошибка",
              st == 400 and t == {"error": "comment text must not be empty"}, (st, t))
        st, t, _ = post_json(port, f"/api/tasks/{cid}/comments?project=w",
                             {"author": "x", "role": "developer", "text": "t", "id": 9})
        check("POST с лишним ключом -> 400 unknown field (deny_unknown_fields)",
              st == 400 and (t or {}).get("error", "").startswith("unknown field `id`"), (st, t))
        st, t, _ = post_json(port, f"/api/tasks/{cid}/comments",
                             {"author": "x", "role": "developer", "text": "t"})
        check("POST comments без project -> 400 missing query parameter",
              st == 400 and t == {"error": "missing query parameter: project"}, (st, t))
        st, t, _ = post_json(port, "/api/tasks/99/comments?project=w",
                             {"author": "x", "role": "developer", "text": "t"})
        check("POST comments на несуществующую задачу -> 404 точная ошибка store",
              st == 404 and t == {"error": "task not found: #99 in project 'w'"}, (st, t))
        st, _, body = http("GET", "/api/tasks/99/comments?project=w", port)
        check("GET comments несуществующей задачи -> 404", st == 404, (st, body[:80]))
        sha_before = hashlib.sha256(cfile.read_bytes()).hexdigest()
        st, t, _ = post_json(port, f"/api/tasks/{cid}/comments?project=w",
                             {"author": "x", "role": "developer", "text": "t"},
                             extra_headers=["Origin: http://evil.example"])
        check("POST comments с чужим Origin -> 403 точная ошибка",
              st == 403 and t == {"error": ERR_ORIGIN}, (st, t))
        st, t, _ = post_json(port, f"/api/tasks/{cid}/comments?project=w",
                             {"author": "x", "role": "developer", "text": "t"},
                             host="evil.example:7878")
        check("POST comments с чужим Host -> 403 точная ошибка",
              st == 403 and t == {"error": ERR_HOST}, (st, t))
        payload = json.dumps({"author": "x", "role": "developer", "text": "t"}).encode("utf-8")
        text_ct = (f"POST /api/tasks/{cid}/comments?project=w HTTP/1.1\r\nHost: ".encode("utf-8")
                   + ALLOWED_HOST.encode() + b"\r\nContent-Type: text/plain\r\nContent-Length: "
                   + str(len(payload)).encode() + b"\r\nConnection: close\r\n\r\n" + payload)
        st, _, rb = parse_response(raw_request(port, text_ct))
        check("POST comments с Content-Type: text/plain -> 415 точная ошибка",
              st == 415 and json.loads(rb.decode("utf-8")) == {"error": ERR_MEDIA_TYPE}, rb[:120])
        check("security-отказы не мутировали файл комментариев (sha256)",
              hashlib.sha256(cfile.read_bytes()).hexdigest() == sha_before)
        st, hd, body = http("PUT", f"/api/tasks/{cid}/comments?project=w", port)
        check("PUT /comments -> 405, Allow: GET, POST",
              st == 405 and hd.get("Allow") == "GET, POST" and "error" in json_body(body), (st, hd))
        path = f"/api/tasks/{cid}/comments?project=w"
        payload = dict(author="qa", role="tester", text="D1", reply_to=1, client_message_id="qa-1")
        st, sent, _ = post_json(port, path, payload)
        repeated, same, _ = post_json(port, path, payload)
        check("HTTP retry returns same comment", st == repeated == 201 and sent == same and sent["id"] == 3)
        conflict, _, _ = post_json(port, path, dict(payload, text="other"))
        check("HTTP retry with changed text conflicts", conflict == 409)
        before = cfile.read_bytes()
        blocked, _, _ = post_json(port, path, dict(payload, client_message_id="qa-2", reply_to=3, max_reply_depth=1))
        invalid, _, _ = post_json(port, path, dict(payload, max_reply_depth=65))
        check("HTTP bounded replies reject excessive depth without writing",
              blocked == 409 and invalid == 400 and cfile.read_bytes() == before, (blocked, invalid))
        st, _, body = http("GET", path + "&after_id=2", port)
        check("HTTP cursor returns one reply", st == 200 and json_body(body) == {
            "task_id": cid, "comments": [sent], "after_id": 3})
        st, _, body = http("GET", "/api/tasks?project=w", port)
        tasks_w = {x["id"]: x for x in json.loads(body.decode("utf-8"))["tasks"]}
        check("комментарии не меняют задачу: status и updated_at прежние",
              tasks_w[cid]["status"] == "pending"
              and tasks_w[cid]["updated_at"] == tasks_w[cid]["created_at"],
              (tasks_w[cid]["created_at"], tasks_w[cid]["updated_at"]))

        # --- §13/#35: write-маршрут POST /api/tasks/{id}/status (slice A) ---
        # A1: backlog -> pending
        run_cli(exe, data_dir, "task", "create", "w", "для статуса", "--status", "backlog")
        st, t, _ = post_json(port, "/api/tasks/2/status?project=w", {"status": "pending"})
        check("A1: POST /status backlog->pending -> 200, status=pending, updated_at новее",
              st == 200 and t.get("status") == "pending"
              and t.get("updated_at") > "2026-11-29T12:00:00Z", (st, t))
        # A2: deleted -> 400
        sha_before = hashlib.sha256(wfile.read_bytes()).hexdigest()
        st, t, _ = post_json(port, "/api/tasks/2/status?project=w", {"status": "deleted"})
        check("A2: status=deleted -> 400 invalid status for manual change: 'deleted', sha неизменен",
              st == 400 and t == {"error": "invalid status for manual change: 'deleted'"}
              and hashlib.sha256(wfile.read_bytes()).hexdigest() == sha_before, (st, t))
        # A3: same status -> 400
        sha_before = hashlib.sha256(wfile.read_bytes()).hexdigest()
        st, t, _ = post_json(port, "/api/tasks/2/status?project=w", {"status": "pending"})
        check("A3: то же значение -> 400 task #2 already has status 'pending', sha неизменен",
              st == 400 and t == {"error": "task #2 already has status 'pending'"}
              and hashlib.sha256(wfile.read_bytes()).hexdigest() == sha_before, (st, t))
        # A4: in_progress без owner -> 400
        sha_before = hashlib.sha256(wfile.read_bytes()).hexdigest()
        st, t, _ = post_json(port, "/api/tasks/2/status?project=w", {"status": "in_progress"})
        check("A4: in_progress без owner -> 400 owner is required for in_progress, sha неизменен",
              st == 400 and t == {"error": "owner is required for in_progress"}
              and hashlib.sha256(wfile.read_bytes()).hexdigest() == sha_before, (st, t))
        # A5: in_progress с owner -> 200, claimed_* = null
        st, t, _ = post_json(port, "/api/tasks/2/status?project=w", {"status": "in_progress", "owner": "developer"})
        check("A5: in_progress с owner -> 200, status=in_progress, owner=developer, claimed_* = null",
              st == 200 and t.get("status") == "in_progress" and t.get("owner") == "developer"
              and t.get("claimed_by") is None and t.get("claimed_at") is None and t.get("lease_until") is None,
              (st, t))
        # A6: completed -> in_progress сбрасывает human_accepted
        run_cli(exe, data_dir, "task", "update", "w", "2", "--status", "completed")
        st, t, _ = post_json(port, "/api/tasks/2/accept?project=w", {"accepted": True})
        check("подготовка A6: accept -> human_accepted=true", st == 200 and t.get("human_accepted") is True, (st, t))
        st, t, _ = post_json(port, "/api/tasks/2/status?project=w", {"status": "in_progress", "owner": "dev2"})
        check("A6: completed+accepted -> in_progress: human_accepted=false (auto-reset)",
              st == 200 and t.get("status") == "in_progress" and t.get("human_accepted") is False, (st, t))
        # A7: completed -> human_accepted остаётся false (use fresh task #3)
        run_cli(exe, data_dir, "task", "create", "w", "для A7", "--status", "completed")
        st, t, _ = post_json(port, "/api/tasks/3/status?project=w", {"status": "completed"})
        check("A7: ->completed: human_accepted остаётся false",
              st == 200 and t.get("status") == "completed" and t.get("human_accepted") is False, (st, t))
        # A8: blocked при пустом blocked_by -> 200
        st, t, _ = post_json(port, "/api/tasks/3/status?project=w", {"status": "blocked"})
        check("A8: ->blocked при пустом blocked_by -> 200",
              st == 200 and t.get("status") == "blocked", (st, t))
        # A9: security на новом маршруте (raw requests, post_json adds CT)
        sha_before = hashlib.sha256(wfile.read_bytes()).hexdigest()
        # A9a: no Content-Type
        payload = json.dumps({"status": "pending"}).encode("utf-8")
        head = (b"POST /api/tasks/3/status?project=w HTTP/1.1\r\nHost: " + ALLOWED_HOST.encode()
                + b"\r\nContent-Length: " + str(len(payload)).encode() + b"\r\nConnection: close\r\n\r\n" + payload)
        st, _, rb = parse_response(raw_request(port, head))
        check("A9a: status без CT -> 415, sha неизменен",
              st == 415 and json.loads(rb.decode("utf-8")) == {"error": ERR_MEDIA_TYPE}
              and hashlib.sha256(wfile.read_bytes()).hexdigest() == sha_before, (st, rb[:80]))
        # A9b: foreign Origin
        head = (b"POST /api/tasks/3/status?project=w HTTP/1.1\r\nHost: " + ALLOWED_HOST.encode()
                + b"\r\nContent-Type: application/json\r\nContent-Length: " + str(len(payload)).encode()
                + b"\r\nOrigin: http://evil.example\r\nConnection: close\r\n\r\n" + payload)
        st, _, rb = parse_response(raw_request(port, head))
        check("A9b: status чужой Origin -> 403, sha неизменен",
              st == 403 and json.loads(rb.decode("utf-8")) == {"error": ERR_ORIGIN}
              and hashlib.sha256(wfile.read_bytes()).hexdigest() == sha_before, (st, rb[:80]))
        # A9c: foreign Host
        head = (b"POST /api/tasks/3/status?project=w HTTP/1.1\r\nHost: evil.example:7878\r\n"
                b"Content-Type: application/json\r\nContent-Length: " + str(len(payload)).encode()
                + b"\r\nConnection: close\r\n\r\n" + payload)
        st, _, rb = parse_response(raw_request(port, head))
        check("A9c: status чужой Host -> 403, sha неизменен",
              st == 403 and json.loads(rb.decode("utf-8")) == {"error": ERR_HOST}
              and hashlib.sha256(wfile.read_bytes()).hexdigest() == sha_before, (st, rb[:80]))
        # A9d: unknown field
        payload2 = json.dumps({"status": "pending", "extra": 1}).encode("utf-8")
        head = (b"POST /api/tasks/3/status?project=w HTTP/1.1\r\nHost: " + ALLOWED_HOST.encode()
                + b"\r\nContent-Type: application/json\r\nContent-Length: " + str(len(payload2)).encode()
                + b"\r\nConnection: close\r\n\r\n" + payload2)
        st, _, rb = parse_response(raw_request(port, head))
        check("A9d: status лишний ключ -> 400, sha неизменен",
              st == 400 and json.loads(rb.decode("utf-8")).get("error", "").startswith("unknown field `extra`")
              and hashlib.sha256(wfile.read_bytes()).hexdigest() == sha_before, (st, rb[:80]))
        # A10 + #2: известные write-маршруты; /edit добавлен отдельно, удаления нет
        write_routes = ["/api/tasks", "/api/projects", "/api/tasks/1/transfer", "/api/tasks/1/accept",
                        "/api/tasks/1/status", "/api/tasks/1/edit", "/api/project/edit"]
        for r in write_routes:
            st, t, _ = post_json(port, r + "?project=w", {})
            check(f"A10: {r} принимает POST", st in (200, 400, 409), (r, st))
        for m in ("PUT", "DELETE", "PATCH"):
            st, _, _ = http(m, "/api/tasks/1/status?project=w", port)
            check(f"A10: {m} /status -> 405", st == 405, (m, st))
        # POST /unknown -> 405 (как POST /nope: не-write-путь, только GET разрешён)
        st, hd, _ = http("POST", "/api/tasks/1/unknown?project=w", port)
        check("A10: POST /unknown -> 405 Allow: GET", st == 405 and hd.get("Allow") == "GET", (st, hd))

        # --- §11 D4: человеческий поток create -> transfer -> accept, данные бейджа (AC13/14) ---
        run_cli(exe, data_dir, "project", "create", "h")
        hfile = data_dir / "h" / "tasks.json"
        st, t, _ = post_json(port, "/api/tasks", {"project": "h", "subject": "поток человека"})
        hid = (t or {}).get("id")
        check("поток: create из UI -> backlog, owner null, human_accepted false",
              st == 200 and t.get("status") == "backlog" and t.get("owner") is None
              and t.get("human_accepted") is False, (st, t))
        st, t, _ = post_json(port, f"/api/tasks/{hid}/transfer?project=h", {"owner": "developer"})
        check("поток: transfer -> in_progress + owner developer",
              st == 200 and t.get("status") == "in_progress" and t.get("owner") == "developer",
              (st, t))
        run_cli(exe, data_dir, "task", "update", "h", str(hid), "--status", "completed")
        st, t, _ = post_json(port, f"/api/tasks/{hid}/accept?project=h", {"accepted": True})
        check("поток: accept у completed -> human_accepted true",
              st == 200 and t.get("human_accepted") is True, (st, t))
        raw = hfile.read_bytes()
        check("поток: tasks.json на диске — owner, completed, human_accepted true (переживёт рестарт)",
              b'"owner": "developer"' in raw and b'"status": "completed"' in raw
              and b'"human_accepted": true' in raw, raw[:400])
        st, _, gb = http("GET", "/api/tasks?project=h", port)
        got = {x["id"]: x for x in json_body(gb).get("tasks", [])}
        check("поток: GET отдаёт human_accepted=true — данные для бейджа на карточке (§4.1)",
              st == 200 and got.get(hid, {}).get("human_accepted") is True
              and got.get(hid, {}).get("owner") == "developer", gb[:200])
        st, t, _ = post_json(port, f"/api/tasks/{hid}/accept?project=h", {"accepted": False})
        check("поток: снятие подтверждения -> human_accepted false (бейдж исчезает)",
              st == 200 and t.get("human_accepted") is False, (st, t))

        # security-отказы на новых маршрутах (transfer/accept): точные тексты, файл не мутируется
        sha_before = hashlib.sha256(hfile.read_bytes()).hexdigest()
        payload = json.dumps({"owner": "x"}).encode("utf-8")
        text_ct = (f"POST /api/tasks/{hid}/transfer?project=h HTTP/1.1\r\nHost: ".encode("utf-8")
                   + ALLOWED_HOST.encode() + b"\r\nContent-Type: text/plain\r\nContent-Length: "
                   + str(len(payload)).encode() + b"\r\nConnection: close\r\n\r\n" + payload)
        st, _, rb = parse_response(raw_request(port, text_ct))
        check("transfer с Content-Type: text/plain -> 415 точная ошибка",
              st == 415 and json.loads(rb.decode("utf-8")) == {"error": ERR_MEDIA_TYPE}, rb[:120])
        st, t, _ = post_json(port, f"/api/tasks/{hid}/accept?project=h", {"accepted": True},
                             extra_headers=["Origin: http://evil.example"])
        check("accept с чужим Origin -> 403 точная ошибка",
              st == 403 and t == {"error": ERR_ORIGIN}, (st, t))
        st, t, _ = post_json(port, f"/api/tasks/{hid}/transfer?project=h", {"owner": "x"},
                             host="evil.example:7878")
        check("transfer с чужим Host -> 403 точная ошибка",
              st == 403 and t == {"error": ERR_HOST}, (st, t))
        check("security-отказы на transfer/accept не мутировали tasks.json (sha256 + human_accepted)",
              hashlib.sha256(hfile.read_bytes()).hexdigest() == sha_before
              and b'"human_accepted": false' in hfile.read_bytes())

        # security: 415 / 403 с точными текстами; отказ не мутирует файл
        sha_before = hashlib.sha256(wfile.read_bytes()).hexdigest()
        payload = json.dumps({"project": "w", "subject": "s"}).encode("utf-8")
        no_ct = (b"POST /api/tasks HTTP/1.1\r\nHost: " + ALLOWED_HOST.encode()
                 + b"\r\nContent-Length: " + str(len(payload)).encode()
                 + b"\r\nConnection: close\r\n\r\n" + payload)
        st, _, rb = parse_response(raw_request(port, no_ct))
        check("POST без Content-Type -> 415 точная ошибка",
              st == 415 and json.loads(rb.decode("utf-8")) == {"error": ERR_MEDIA_TYPE}, rb[:120])
        text_ct = (b"POST /api/tasks HTTP/1.1\r\nHost: " + ALLOWED_HOST.encode()
                   + b"\r\nContent-Type: text/plain\r\nContent-Length: "
                   + str(len(payload)).encode() + b"\r\nConnection: close\r\n\r\n" + payload)
        st, _, rb = parse_response(raw_request(port, text_ct))
        check("POST с Content-Type: text/plain -> 415 точная ошибка",
              st == 415 and json.loads(rb.decode("utf-8")) == {"error": ERR_MEDIA_TYPE}, rb[:120])
        st, t, _ = post_json(port, "/api/tasks", {"project": "w", "subject": "s"},
                             extra_headers=["Origin: http://evil.example"])
        check("чужой Origin -> 403 точная ошибка", st == 403 and t == {"error": ERR_ORIGIN}, (st, t))
        st, t, _ = post_json(port, "/api/tasks", {"project": "w", "subject": "s"},
                             host="evil.com:7878")
        check("чужой Host -> 403 точная ошибка", st == 403 and t == {"error": ERR_HOST}, (st, t))
        check("security-отказы не мутировали tasks.json (sha256)",
              hashlib.sha256(wfile.read_bytes()).hexdigest() == sha_before)
        st, t, _ = post_json(port, "/api/tasks", {"project": "w", "subject": "s"},
                             extra_headers=[f"Origin: http://localhost:{port}"],
                             host=f"localhost:{port}")
        check(f"разрешённые Origin+Host (localhost:{port}) -> 200",
              st == 200 and t.get("subject") == "s", (st, t))
        # #59/DEF-10: allowlist вычисляется из фактического --port, поэтому заголовки
        # дефолтного порта на temp-сервере теперь ЧУЖИЕ (раньше probe на 7879 проходил
        # только благодаря подмене Host на 127.0.0.1:7878).
        if port != 7878:
            st, t, _ = post_json(port, "/api/tasks", {"project": "w", "subject": "s2"},
                                 host="127.0.0.1:7878")
            check("DEF-10: Host:127.0.0.1:7878 на temp-порту -> 403, текст называет фактический порт",
                  st == 403 and t == {"error": ERR_HOST} and str(port) in (t or {}).get("error", ""),
                  (st, t))
            st, t, _ = post_json(port, "/api/tasks", {"project": "w", "subject": "s3"},
                                 extra_headers=["Origin: http://127.0.0.1:7878"])
            check("DEF-10: Origin:7878 при своем Host на temp-порту -> 403",
                  st == 403 and t == {"error": ERR_ORIGIN}, (st, t))
            st, _, body = http("GET", "/api/projects", port)
            check("DEF-10: read-маршруты не зависят от allowlist (GET -> 200)", st == 200, (st, body[:60]))

        # транспорт (a): тело >1 КБ, кириллица, UTF-8 байты
        long_desc = "длинное описание — кириллица " * 100  # >4 КБ в UTF-8
        head, body = build_post("/api/tasks",
                                {"project": "w", "subject": "длинная", "description": long_desc})
        st, _, rb = parse_response(raw_request(port, head + body))
        tid = json.loads(rb.decode("utf-8")).get("id")
        _, _, gb = http("GET", "/api/tasks?project=w", port)
        saved = next((x for x in json_body(gb).get("tasks", []) if x.get("id") == tid), {})
        check("тело >1 КБ (кириллица) принято целиком, description побайтно равен",
              st == 200 and len(body) > 1024
              and saved.get("description", "").encode("utf-8") == long_desc.encode("utf-8"),
              (st, tid, len(body)))

        # транспорт (b): Expect: 100-continue — interim + финальный ответ, без зависания
        head, body = build_post("/api/tasks",
                                {"project": "w", "subject": "expect", "description": long_desc},
                                expect_continue=True)
        st, _, rb = parse_response(raw_request_expect_continue(port, head, body))
        t = json.loads(rb.decode("utf-8"))
        check("Expect: 100-continue -> interim + финальный 200, тело >1 КБ прочитано",
              st == 200 and t.get("subject") == "expect" and t.get("description") == long_desc,
              (st, rb[:80]))

        # транспорт (c1): второй запрос на том же соединении — сервер закрыл, зависания нет
        s = socket.create_connection(("127.0.0.1", port), timeout=5)
        try:
            s.sendall(b"GET /api/projects HTTP/1.1\r\nHost: " + ALLOWED_HOST.encode()
                      + b"\r\nConnection: close\r\n\r\n")
            resp1 = b""
            while True:
                b = s.recv(65536)
                if not b:
                    break
                resp1 += b
            try:
                s.sendall(b"GET /api/projects HTTP/1.1\r\nHost: " + ALLOWED_HOST.encode()
                          + b"\r\n\r\n")
                after = s.recv(65536)
            except OSError:
                after = b""  # соединение закрыто сервером — второй запрос отбит сразу
            check("два запроса на одном соединении: после ответа сервер закрыл, зависания нет",
                  resp1.startswith(b"HTTP/1.1 200") and after == b"", (resp1[:40], after[:40]))
        finally:
            s.close()

        # транспорт (c2): «висящий» клиент без данных не блокирует остальных
        hang = socket.create_connection(("127.0.0.1", port), timeout=5)
        try:
            t0 = time.time()
            st, _, _ = http("GET", "/", port)
            dt = time.time() - t0
            check("«висящий» клиент без данных не блокирует остальных (GET / -> 200 быстро)",
                  st == 200 and dt < 3, (st, round(dt, 2)))
        finally:
            hang.close()

        rows = listeners(port)
        own = [r for r in rows if r[2] == str(proc.pid)]
        check("netstat: сервер слушает только 127.0.0.1:<port> (один сокет, pid процесса)",
              len(own) == 1 and own[0][0] == f"127.0.0.1:{port}"
              and all(r[0].startswith("127.0.0.1:") for r in rows), rows)

        # --- #85 (AC16): панель ревью в drawer + API-переходы ---
        review_cli = run_cli(exe, data_dir, "task", "create", "alpha", "Ревью UI",
                             "--status", "in_progress")
        review_id = review_cli.splitlines()[0].split("#")[1].split(" ")[0]
        check("HTML #85: кнопки ревью и форма причины в drawer",
              all(s in html for s in [
                  "id: 'review-request'", "id: 'review-approve'", "id: 'review-return'",
                  "id: 'review-to-testing'", "причина возврата обязательна",
                  "/review?project=", "text: 'На ревью'", "text: 'Одобрить'",
                  "text: 'Вернуть в разработку'"]))
        check("HTML #85: чип ревьюера на карточке",
              "class: 'card-claim card-reviewer'" in html
              and "ревьюер: ' + reviewer" in html)
        check("HTML #85: чип «Ревью» на карточке и submit, disabled на пустом вводе",
              "class: 'card-chip card-review-status'" in html
              and "sendBack.disabled = reason.value.trim() === ''" in html)
        check("HTML #90: раскрывающаяся форма причины возврата",
              "id: 'review-return-form'" in html
              and "h('summary', { text: 'Вернуть в разработку' })" in html)
        check("HTML #90: 400/409 ревью — человеческим текстом",
              all(s in html for s in [
                  "function reviewErrorText",
                  "Задача уже не на ревью",
                  "Причина возврата обязательна.",
                  "Одобрить можно только в «Готово» или «На тестировании».",
              ]))
        st, body, _ = post_json(port, f"/api/tasks/{review_id}/review?project=alpha",
                                {"action": "request"})
        check("API #85: request -> review + ревьюер-человек",
              st == 200 and body.get("status") == "review" and body.get("reviewer") == "человек",
              (st, body))
        st, body, _ = post_json(port, f"/api/tasks/{review_id}/review?project=alpha",
                                {"action": "return"})
        check("API #85: return без причины -> 400 без мутации",
              st == 400 and body.get("error") == "review reason must not be empty", (st, body))
        st, body, _ = post_json(port, f"/api/tasks/{review_id}/review?project=alpha",
                                {"action": "return", "reason": "нужен тест"})
        check("API #85: return с причиной -> in_progress",
              st == 200 and body.get("status") == "in_progress", (st, body))
        st, body, _ = post_json(port, f"/api/tasks/{review_id}/review?project=alpha",
                                {"action": "approve"})
        check("API #85: approve вне review -> 409 с точным текстом",
              st == 409 and body.get("error") ==
              f"task #{review_id} must be in review (current status: in_progress)", (st, body))
        post_json(port, f"/api/tasks/{review_id}/review?project=alpha", {"action": "request"})
        st, body, _ = post_json(port, f"/api/tasks/{review_id}/review?project=alpha",
                                {"action": "approve", "to": "testing"})
        check("API #85: approve to=testing -> testing",
              st == 200 and body.get("status") == "testing", (st, body))

        # --- остановка ---
        proc.terminate()
        out, err = proc.communicate(timeout=5)
        lines = out.decode("utf-8").splitlines()
        check("stdout при старте: URL и подсказка, ничего лишнего",
              lines[:2] == [f"taskcraft ui: http://127.0.0.1:{port}/",
                            "write: human via UI; Ctrl+C to stop"], lines)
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
