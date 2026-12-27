# Хранилище, MCP, CLI и локальный API TaskCraft

Ниже приведены исходные контракты и история их расширения. При расхождениях более поздний раздел уточняет прежнее поведение. Текущие правила выбора проекта, загрузки обзора, личных действий и переноса данных описаны в [разделе 35](#35-workspace).

## 0. Журнал решений

Данные проекта живут в обычных файлах. Тексты задач находятся в `tasks.json`. Журнал не используется для восстановления их состояния. Зависимости `blocked_by` хранятся в карточке. Обратные связи `blocks` вычисляются. Имена полей используют `snake_case`. Удалённые задачи скрыты. Локальные данные, привязки и настройки не входят в публичный исходный код. Для тестов используются временные каталоги.

## 1. Хранилище

Корень данных задаётся флагом `--data-dir` или переменной `TASKCRAFT_DATA_DIR`. Правила выбора по умолчанию приведены в [разделе 35](#35-workspace).

<data-root>\<project>\project.json   { "name": "taskcraft", "created_at": "…" }   — служебный
<data-root>\<project>\tasks.json     { "project": "taskcraft", "next_id": 4, "tasks": [Task] }
<data-root>\<project>\JOURNAL.md     append-only Markdown
Имя проекта: 1–100 символов, без \ / : * ? " < > |, не «.»/«..», без точки и пробела в конце.

Task в файле:
{ "id": 1, "project": "taskcraft", "subject": "Схема хранения", "description": "", "status": "in_progress", "owner": "analyst", "blocked_by": [2, 3], "created_at": "2026-11-29T12:00:00Z", "updated_at": "2026-11-29T12:00:00Z" }
owner — null, если не назначен. В ответах MCP и API UI добавляется вычисляемое "blocks": [5, 6].

Правила:
- id — целое ≥ 1, из next_id, по порядку в проекте, уникален, не переиспользуется никогда (в том числе после удаления).
- project в задаче справочный; истина — имя каталога, при чтении подменяется им.
- Поля criteria нет — UI деградирует по своей спеке.
- blocked_by хранится (истина): id задач того же проекта, сортируются по возрастанию, дубликаты убираются; нельзя ссылаться на себя и на удалённую задачу. blocks — производное (id задач, чьё blocked_by содержит данную), в файл не пишется, вычисляется при чтении. Циклы в v0.1 допускаются.
- При переводе задачи в deleted её id удаляется из blocked_by всех задач проекта той же записью.
- status — 7 значений; перевод любой → любой, без state-machine, только через CLI/MCP:
  backlog — идея, не готова к проработке | колонка «Бэклог»
  refinement — уточняется | «В проработке»
  pending — готова к взятию | «Очередь»
  in_progress — в работе | «В работе»
  blocked — явно заблокирована | «Заблокированы»
  completed — готово | «Готово»
  deleted — удалена: в task_list нет, в UI не показывается, task_get возвращает
- При создании status — любой из 6, кроме deleted; по умолчанию pending (Д11).
- Время — RFC 3339 UTC с точностью до секунды: YYYY-MM-DDTHH:MM:SSZ. created_at — при создании; updated_at — при последнем фактическом изменении (no-op обновление не меняет).
- Формат файлов: UTF-8 без BOM, LF, отступ 2 пробела, порядок ключей постоянный, задачи по возрастанию id, пустая строка в конце.

Текущая политика Git заменяет раннее решение Д10. Рабочий каталог `data/`, настройки основного проекта, профили клиентов и локальные сборки исключены из репозитория. Тесты и интеграционные сценарии работают с временными данными. Для публикации проверяйте индекс и историю с помощью `scripts/check_public.py --history --identity`.

JOURNAL.md — инструмент только дополняет файл, никогда не переписывает. Запись = строка `## <YYYY-MM-DDTHH:MM:SSZ>` с необязательным ` — <author>` (парсер принимает тире и дефис), пустая строка, тело (в том числе многострочное), пустая строка. Тело читается до следующей такой строки; строки до первой записи (шапка файла) игнорируются. Чтение — в порядке файла, limit = последние N. Изменения задач в журнал автоматически не пишутся (Д8).

**Целостность и параллельная запись (Д7)**

- Перед записью процесс берёт исключительную блокировку ОС на постоянном пустом файле `tasks.json.guard.lock`. Затем создаёт `tasks.json.lock` через `create_new` с префиксом `taskcraft-v2 `, PID и временем. В конце операции, включая ошибки, удаляется временная метка, затем освобождается блокировка ОС. Постоянный файл нельзя заменять или удалять при работающих клиентах. Он не содержит данных проекта.
- После завершения владельца ОС освобождает блокировку. Следующий владелец может сразу удалить осиротевшую метку с полным префиксом. Возраст метки работающего нового клиента не даёт другому новому клиенту права записи. Старые и неопознанные метки снимаются по прежнему порогу в 10 секунд. Повтор через 20 мс, общее ожидание до 5 секунд, включая ошибку удаления. При тайм-ауте возвращается `storage busy`.
- При явном ответе ОС, что файловые блокировки не поддерживаются, сохраняется прежний протокол с меткой без префикса. Ошибка доступа не даёт права обходить защиту. Для полной защиты обновите все пишущие процессы, включая длительно работающие MCP и UI. Старый бинарник по-прежнему ориентируется на возраст файла.
- Читатели работают без блокировки. Для записи `tasks.json`, `project.json`, `ABOUT.md` и основной настройки процесс создаёт уникальный временный файл в том же каталоге через `create_new`, записывает данные, закрывает дескриптор и переименовывает файл поверх целевого. При ошибке удаляется только собственная временная копия. Читатель видит старое или новое состояние отдельного файла. Это не гарантия записи на физический носитель при потере питания.
- Ошибка разбора tasks.json → инструменты возвращают ошибку, файл не трогается.
- Каталог проекта создаётся атомарно (create_dir без проверки exists) — при гонке второй вызов получает `project already exists`; project.json пишется последним, каталоги без него в project_list не попадают.

## 2. MCP (stdio, newline-delimited JSON-RPC; stdout — только протокол, логи в stderr)
initialize → protocolVersion, capabilities.tools, serverInfo.name = "taskcraft". tools/list → ровно 8 инструментов с inputSchema.
Успех: isError false, structuredContent = значение, content[0].text = тот же JSON. Ошибка домена: isError true, text = сообщение по шаблонам ниже. Неизвестный инструмент или аргументы не по схеме → JSON-RPC error (invalid params, −32602).
Типы: Project = {name, created_at}; Task — как в п.1 + blocks; JournalEntry = {ts, author, text}.

1. `project_list` без аргументов или с `{}` → `Project[]`. Вариант `{"overview":true}` описан в разделе 35.
2. `project_create` с `{name}` → `Project`. При выбранном основном проекте возвращается отказ.
3. task_create: {project, subject, description?, status?, owner?, blocked_by?} → Task. Умолчания: description "", status "pending", owner null, blocked_by []
4. task_update: {project, id, subject?, description?, status?, owner?, blocked_by?} → Task
5. task_list: {project, status?, owner?} → Task[] по возрастанию id
6. task_get: {project, id} → Task (в том числе deleted)
7. journal_append: {project, text, author?} → JournalEntry (ровно одна запись дописана)
8. journal_read: {project, limit?} → JournalEntry[] (пустой журнал → [])

task_update: отсутствующее поле = без изменений; owner null = снять; description "" = очистить; blocked_by = замена списка целиком; нет изменений → задача возвращается без записи.
task_list: по умолчанию без deleted; явный status "deleted" возвращает только удалённые.

Ошибки (isError):
- `project not found: '<name>'`
- `project already exists: '<name>'`
- `invalid project name: <причина>`
- `task not found: #<id> in project '<name>'`
- `task subject must not be empty`
- `invalid status: '<v>' (allowed: backlog, refinement, pending, in_progress, blocked, completed, deleted)`
- `invalid status for create: 'deleted'`
- `invalid blocked_by: task #<id> not found in project '<name>'`
- `invalid blocked_by: task #<id> is deleted`
- `task #<id> cannot block itself`
- `corrupt file: data\<project>\tasks.json — <ошибка разбора>`
- `storage busy: lock timeout in data\<project>\`
- `journal text must not be empty`; `invalid limit: <n>`

## 3. CLI
taskcraft-cli mcp
taskcraft-cli project list
taskcraft-cli project create <name>
taskcraft-cli task create [<project>] <subject> [--status <st>] [--description <text>] [--owner <name>] [--blocked-by <id,id>]
taskcraft-cli task update [<project>] <id> [--subject <text>] [--description <text>] [--status <st>] [--owner <name>] [--blocked-by <id,id>]
taskcraft-cli task list [<project>] [--status <st>] [--owner <name>] [--markdown]
taskcraft-cli task get [<project>] <id>
taskcraft-cli task export [<project>] --markdown [--status <st> ...]
taskcraft-cli task import [<project>] <file|-> [--status <st>] [--owner <name>] [--author <name>] [--dry-run] [--no-skip-duplicates]
taskcraft-cli task claim [<project>] <id> --agent <a> [--require-owner] [--lease-ttl <sec>]
taskcraft-cli task release [<project>] <id> --agent <a> [--force]
taskcraft-cli task next [<project>] --agent <a> [--role <r>] [--require-owner]
taskcraft-cli task comment add [<project>] <id> --author <a> --role <r> --text <text>
taskcraft-cli task comment list [<project>] <id> [--limit <n>]
taskcraft-cli journal append [<project>] <text> [--author <name>]
taskcraft-cli journal read [<project>] [--limit <N>]
Глобально --data-dir <path> (env TASKCRAFT_DATA_DIR). Явный positional `<project>` всегда приоритетен. Если он опущен без явного data-dir, CLI идёт от cwd вверх и выбирает ближайший `<ancestor>/data/<имя-каталога-ancestor>/project.json`; store получает и это имя, и `<ancestor>/data`. Если data-dir задан флагом или TASKCRAFT_DATA_DIR, допускается только точное совпадение `<data-dir>/<basename-cwd>/project.json`. Единственный проект с другим именем не выбирается; несколько проектов без совпадения → `ambiguous project detection ... pass <project> explicitly`; отсутствие совпадения → понятная ошибка с cwd и подсказкой задать project/data-dir. Для команд с одним обязательным operand единственный positional — это operand (`subject`, `id`, `file` или `text`), а не project; два positional сохраняют прежний порядок `project operand`. Вывод — в stdout (`#<id> [<status>] <subject>` + owner, если есть), ошибки — в stderr с кодом ≠ 0; в режиме mcp на stdout только протокол. Ненайденный проект (DEF-4, #60) — сообщение `project '<name>' not found in data dir '<abs path>' (set --data-dir <path> or TASKCRAFT_DATA_DIR; list projects: taskcraft-cli project list)` в stderr / в тексте ошибки MCP-инструмента и в теле 404 UI; поведение поиска не менялось.

## 4. API для ui (#6)
- GET /api/projects → 200 [{"name","created_at","task_count"}], task_count без deleted.
- GET /api/tasks?project=<name> → 200 {"project":"<name>","tasks":[Task]} без deleted; 404 {"error":"project not found: '<name>'"}; 500 {"error":"<текст ошибки чтения tasks.json>"} (уходит в баннер по docs\ui-spec.md). Поля skipped нет.
- 6 колонок прямо по status; blocks добавляет сервер. Слушает только 127.0.0.1 и печатает URL; порт — фиксированный по умолчанию + --port; всё, кроме GET, → 405; внешних ресурсов нет (HTML/JS/CSS вшиты в бинарник).
- docs\ui-spec.md читать с маппингом на эту схему: blockedBy → blocked_by, createdAt/updatedAt → created_at/updated_at; в подсказке пустого состояния команда `taskcraft-cli project create <name>`.

## 5. README
Блок mcpServers для Qwen:
{
  "mcpServers": {
    "taskcraft": {
      "command": "<absolute path to>/target/release/taskcraft-cli.exe",
      "args": ["mcp"],
      "env": { "TASKCRAFT_DATA_DIR": "<absolute path to>/data" }
    }
  }
}
Плюс: команда сборки (cargo build --release), точные команды запуска probe и проверки параллельной записи, примеры CLI. Сам конфиг Qwen не править — только пример. Probe сам подставляет временный TASKCRAFT_DATA_DIR и не зависит от переменной окружения.

## 6. Критерии приёмки
Критерии из ТЗ — «Done when»:
1. Build: cargo build --release в корне репозитория → код 0, существует target\release\taskcraft-cli.exe (--version → taskcraft-cli 0.1.0).
2. Test: cargo test → код 0, все test result ok, failed 0; есть юнит-тесты хранилища и MCP-обработчиков каждого из 8 инструментов.
3. Probe: точная команда от разработчика (в README) → код 0 и PROBE OK: initialize → tools/list ровно 8 → task_create возвращает id → task_list содержит id с тем же subject.
4. Персистентность: данные переживают перезапуск процесса (повторный запуск с тем же TASKCRAFT_DATA_DIR возвращает задачу первого запуска); tasks.json и JOURNAL.md читаются без инструмента — в Блокноте как UTF-8 текст без искажений.
5. README: блок mcpServers — валидный JSON, command существует после сборки, args ["mcp"], env.TASKCRAFT_DATA_DIR абсолютный.
6. UI: taskcraft-cli ui слушает 127.0.0.1, доска показывает реальные задачи из data\<project>\tasks.json, 6 колонок-статусов.

Расширенные проверки (обязательные):
Р.1 Параллельная запись: 2 процесса сервера, по 5 одновременных task_create → ровно 10 задач с уникальными id, ни одной ошибки; 10 повторов подряд. Команда — в README.
Р.2 Кириллица в probe: задача с кириллическим subject и description — точное равенство строк в ответах task_create → task_get → task_list; кириллическая запись журнала дописана и прочитана без искажений.
Р.3 UTF-8 bytes: probe принимает stdin/stdout сервера как bytes и декодирует UTF-8 явно (текст по умолчанию на машине декодится в cp1251); файлы данных декодируются строгим UTF-8, без BOM (первые 3 байта ≠ EF BB BF), кириллица побайтно равна введённой. Assert'ы — внутри probe.
Р.4 Чистота stdout и завершение: каждая строка stdout сервера за сессию — JSON-RPC, логи только в stderr; после EOF на stdin процесс выходит с кодом 0 не дольше 5 с, висящих taskcraft-cli.exe нет.
Р.5 Изоляция проектов: задача проекта A не видна в task list проекта B; project list возвращает оба.
Р.6 Независимость от cwd: одинаковый project list при запуске сервера из двух разных каталогов с примером из README.
Р.7 Битый tasks.json: инструменты возвращают ошибку, файл остаётся байт-в-байт прежним (тест с хэшем до/после).
Р.8 Чистота репозитория: после тестов и probe git status --porcelain не показывает изменений в data\; ≥ 1 локальный коммит, git remote -v пуст, /target в .gitignore, *.lock и *.tmp не попадают в коммит.
Р.9 UI-детали: в netstat только 127.0.0.1:<порт>; не-GET → 405; задача, созданная при открытом UI через CLI/MCP, видна на доске ≤ 6 с; внешних хостов в HTML/JS/CSS нет.

## 7. Порядок работ
store (схема из п.1) → mcp и cli (п.2–3, README, probe) → ui (п.4). Тестирование #4 — после mcp/cli, #7 — после ui.

## 8. Импорт задач (ПОСЛЕ v0.1 — отдельная таска, в скоуп #3/#6 НЕ входит)
Решения лидера 2026-11-29: (а) после v0.1; (б) отдельная таска разработчику после приёмки Кр.1–6; (в) умолчание backlog; (г) пропуск дубликатов по subject; (д) --markdown-экспорт — да.
Команда: taskcraft-cli task import <project> <file> [--status <st>] [--owner <name>] [--dry-run] [--no-skip-duplicates]. Вместо файла `-` — stdin как UTF-8 байты (на Windows для кириллицы надёжен только файл: конвейер PowerShell калечит кодировку).
Формат — Markdown-чеклист, UTF-8 (строго, ошибка с позицией байта; BOM в начале допускается; CRLF/LF):
# Заголовки игнорируются
- [ ] Короткая формулировка задачи
    Описание: строки с отступом переносятся в description как есть.
- Вторая задача
Разбор:
- Задача начинается строкой `- ` без отступа. Префикс чекбокса `- [ ]` / `- [x]` допускается и отбрасывается; статус задаёт только --status.
- Description — блок строк с отступом сразу после строки задачи; общий отступ снимается, форматирование внутри сохраняется. Если блока нет — "".
- Заголовки `#` и пустые строки игнорируются. Любая другая строка без отступа вне задачи — ошибка с номером строки (забытое описание не должно теряться молча).
Правила:
- Умолчания: status = backlog (импорт — посев backlog'а), owner = null, blocked_by = [].
- Повтор: задача с тем же subject (точное совпадение), не удалённая, уже есть в проекте → пропускается со ссылкой на её id; --no-skip-duplicates отключает.
- Всё или ничего: сначала разбор и проверки, при любой ошибке ничего не пишется. Затем одна блокировка каталога (Д7) и одна атомарная запись — все задачи получают подряд идущие id.
- Импортированные задачи — обычные задачи: те же проверки, что в task_create; created_at / updated_at = время импорта. Зависимости задаются после импорта через task_update.
- Вывод при успехе: `imported 25 tasks: #12–#36` и список пропущенных, код 0. При ошибке: stderr `import failed: line 17: <причина>`, код ≠ 0. --dry-run печатает то же без записи.
- Экспорт в тот же формат: `taskcraft-cli task export <project> --markdown [--status <st> ...]` (он же `task list <project> --markdown`) — цикл «выгрузил → правил в редакторе → импортировал новое»; метаданные таски (status/priority/owner) едут в однострочном комментарии `<!-- taskcraft: {json} -->` над задачей, см. as-built §8.2.
- MCP не меняется: остаётся 8 инструментов; агент без shell создаёт задачи последовательными task_create.
Проверки приёмки: (1) импорт файла из 25 пунктов → 25 задач с подряд идущими id, одна запись в tasks.json; (2) повторный импорт того же файла → 0 создано, 25 пропущено; (3) файл с ошибкой в строке 17 → код ≠ 0, tasks.json байт-в-байт прежний; (4) кириллица в subject и description без искажений; (5) --dry-run не меняет файлы.

### 8.1. Решения лидера по граничным вопросам (2026-11-29, приняты рекомендации аналитика целиком)
1. Границы description: блок закрывается ТОЛЬКО непустой строкой без отступа; пустые строки внутри блока сохраняются, хвостовые отсекаются; строка с отступом вне блока → ошибка `line N`.
2. Блокировка: разбор/синтаксис — до захвата; чтение tasks.json + проверка повторов + выделение id — под блокировкой каталога. Добавить проверку приёмки: параллельный task_create во время импорта не теряется.
3. Вывод: `imported 0 tasks` — код 0; пропущенные — по строке `skipped: line N → #id`; пустой файл без ошибок — код 0.
4. Дубли subject внутри одного файла: пропускать со ссылкой на строку первого вхождения.
5. Несуществующий проект: ошибка (те же проверки, что в task_create), НЕ создавать.
6. Журнал: одна запись в JOURNAL.md на импорт (создано/пропущено, author); --dry-run — не пишет.
7. Модульные тесты парсера/импорта в cargo test — обязательны: CRLF, BOM, кириллица, вложенный отступ, номер строки ошибки.

### 8.2. Реализация среза 1 — `task import` (таска #55, developer2, 2026-11-30)

Реализовано ТОЛЬКО импортирование; `--markdown`-экспорт НЕ реализован (отдельная backlog-таска #57, blocked_by #55 — AC 14/P15). Срез 2 (экспорт) — см. §8.3.

Код: парсер и строгая UTF-8 декодировка — `src/import.rs` (`decode_input`, `parse_checklist`, модульные тесты: CRLF, BOM, кириллица, вложенный отступ, номер строки ошибки, пустой файл, `- [ ]`/`- [x]`, чужой bracket `[WIP]`, позиция байта); хранение — `Store::task_import` в `src/store.rs` (типы `ImportReport`, `ImportSkip`, `ImportSkipTarget`); CLI — `TaskCmd::Import` и `print_import_report` в `src/main.rs`. MCP не менялся: инструментов по-прежнему 8. UI не менялся.

As-built контракт:
- `taskcraft-cli task import <project> <file|-> [--status <st>] [--owner <name>] [--author <name>] [--dry-run] [--no-skip-duplicates]`; `-` вместо файла = stdin как UTF-8 байты.
- Умолчания импортированной таски: `status=backlog` (или `--status`), `priority=medium`, `owner=null` (или `--owner`), `blocked_by=[]`, `result=""`, `human_accepted=false`, `created_at=updated_at` = время импорта. `--status deleted` отклоняется (как в create).
- Порядок: разбор и все синтаксические проверки — ДО захвата блокировки; затем одна блокировка каталога, одно чтение tasks.json, подряд идущие id, ОДНА атомарная запись (tmp+rename). Параллельный `task create` во время импорта не теряется (P12 проверен: 400 импортированных + 10 параллельных = 410 записей, id уникальны).
- Проект обязан существовать: при `project not found` ничего не создаётся (каталог не появляется).
- Пропуск дублей по точному subject среди неудалённых тасок; `--no-skip-duplicates` отключает. Дубль внутри одного файла ссылается на строку первого вхождения.
- Вывод (stdout): `imported <N> tasks: #<a>–#<b>` (N>0, en dash) либо `imported <N> tasks` (N=0); на каждый пропуск строка `skipped: line <N> → #<id>` (дубль с существующей таской) или `skipped: line <N> → line <M> (#<id>)` / `skipped: line <N> → line <M>` (дубль внутри файла; id в скобках, если первое вхождение создано этим же импортом). `--dry-run` печатает ТОТ ЖЕ вывод и не пишет ни tasks.json, ни JOURNAL.md.
- Ошибки (stderr, код ≠ 0): `import failed: line <N>: <причина>` для синтаксиса и `import failed: invalid UTF-8 at byte <N>` для невалидного UTF-8; прочие ошибки хранилища — общий формат `error: <текст>`. При ошибке tasks.json байт-в-байт прежний.
- Журнал: ровно одна запись на импорт (`--dry-run` не пишет), текст `import: created <N> task(s) (#<a>–#<b>), skipped <M>`, author — из `--author` (без флага — без автора). Запись делается ПОСЛЕ снятия блокировки tasks.json (блокировка каталога не реентерабельна).

Проверки: `cargo test` — 84 passed (12 тестов парсера + 9 тестов `task_import`); `cargo build --release` — 0; `cargo clippy --all-targets` — 0 errors, 6 warnings, все предсуществующие (`src/store.rs:299,300,656`, `src/ui.rs:293,326,483` — чужой код, не трогал); `cargo fmt --check` НЕ проходит и до этих правок (репозиторий не fmt-чист: диффы в `src/mcp.rs`, `src/ui.rs`), поэтому fmt не запускался, чтобы не перезаписывать чужие файлы. E2E-прогон P1–P13/P15 на TEMP-каталогах: 24/24 PASS (скрипт `<tmp>/pilot_e2e_import.py`).

### 8.3. Реализация среза 2 — `--markdown`-экспорт (таска #57, developer3, 2026-11-30)

Код: рендерер — `src/export.rs` (`render_checklist`, модульные тесты: формат, пустой проект, roundtrip через `Store`, фильтр статусов); выборка — `Store::task_export` в `src/store.rs`; CLI — `TaskCmd::Export` и флаг `--markdown` у `TaskCmd::List` в `src/main.rs`; расширение парсера импорта — `src/import.rs` (`ImportMeta`, `parse_meta_json`, HTML-комментарии) и `Store::task_import` (per-task статус/приоритет/owner). MCP не менялся: инструментов по-прежнему 15. UI не менялся.

As-built контракт:
- `taskcraft-cli task export <project> --markdown [--status <st> ...]` — чеклист в stdout; `--status` повторяемый; без `--status` — все неудалённые таски (удалённые только по явному `--status deleted`); порядок — по возрастанию id. Флаг `--markdown` у `task export` обязателен по смыслу: без него `error: export: only --markdown is supported (task export <project> --markdown)`, код 1.
- `taskcraft-cli task list <project> [--status <st>] [--owner <name>] [--priority <p>] --markdown` печатает ровно тот же чеклист (общий рендерер, байт-в-байт равно `task export` без фильтров).
- Формат вывода: заголовок `# <project> — task export (<N> task(s))`, пустая строка, однострочный комментарий-подсказка; далее на каждую таску комментарий-метаданные `<!-- taskcraft: {"id":<id>,"status":"<st>","priority":"<p>","owner":<"name"|null>} -->`, строка задачи `- [ ] <subject>` (для `completed` — `- [x]`), затем description блоком с отступом 4 пробела (общий отступ, который импорт снимает; вложенный отступ и пустые строки внутри сохраняются), пустая строка между тасками. Пустой проект — только заголовок и комментарий (импорт такого файла → `imported 0 tasks`, код 0).
- Метаданные импорта (§8 + расширение #57): однострочный HTML-комментарий `<!-- taskcraft: {...} -->` НЕПОСРЕДСТВЕННО перед строкой задачи задаёт этой таске `status`/`priority`/`owner` и перекрывает `--status`/`--owner`; `"owner": null` = без owner (даже при заданном `--owner`); неизвестные ключи (в т.ч. `id`) игнорируются. Прочие HTML-комментарии и `#`-заголовки игнорируются. Ошибки разбора — с номером строки: `taskcraft metadata is not valid JSON: …`, `taskcraft metadata: invalid status: '<v>' (allowed: …)`, `taskcraft metadata: 'priority' must be a string`, `taskcraft metadata: 'owner' must be a string or null`, `taskcraft metadata comment must be followed by a '- ' task line`, `taskcraft metadata comment is not followed by a task`, `unterminated HTML comment (multi-line comments are not supported)`. `status: deleted` в метаданных отклоняется как `--status deleted` (`invalid status for create: 'deleted'`).
- Roundtrip export → import (temp-каталоги): сохраняются `subject`, `status`, `priority`, `owner`, `description`; id НЕ сохраняются (импорт выдаёт подряд идущие). Повторный импорт того же файла → `imported 0 tasks` + по строке `skipped: line N → #id`, tasks.json байт-в-байт прежний. BOM+CRLF на входе импорта работают (§8).
- Экспорт read-only: не пишет JOURNAL.md и не меняет tasks.json. Осознанное отличие от формулировки backlog-таски #57 «одна запись JOURNAL.md на экспорт»: экспорт идемпотентен и не мутирует проект (журнал — только у мутирующих операций, запись делает `import`). Если нужна запись на экспорт — отдельное решение лидера.
- Ограничения формата (следствие грамматики §8): subject, начинающийся с `[x]`/`[ ]`, импортируется без этого префикса (чекбокс отбрасывается); переводы строк в subject при экспорте заменяются пробелами; хвостовые переводы строк в description отсекаются импортом (§8.1 п.1).

Проверки (#57): `cargo test` — 122 passed (в т.ч. новые: 4 рендерера/roundtrip/фильтра в `export.rs`, 5 парсера в `import.rs`, 1 store на текст ошибки data-dir, 1 store на `task_export`); `cargo build --release` — 0. E2E-прогон на TEMP-каталогах (скрипт `%TEMP%\run3_probe.py`, 26 проверок): PASS — экспорт/импорт 4 тасок с кириллицей и вложенным отступом (поля совпали), CRLF+BOM, `--status`-фильтр, `task list --markdown == task export`, пустой проект, повторный импорт (0 создано, 4 skipped, sha не изменился), одна запись журнала на импорт, неизвестный проект (код 1 + data-dir в тексте). `probe_mcp` → `PROBE OK`, «exactly 15 tools» (MCP не менялся). Живая доска на 127.0.0.1:7878 (taskcraft-live.exe PID 9604) — `GET /api/projects` 200 до и после прогона; сборки только с `--target-dir` в `%TEMP%`.

## 9. Дельта v0.2: priority + статус testing + колонка «В разработке» (лидер-анализ, 2026-11-29; перекрывает conflicting места §1–6)

### 9.1. Priority
- Новое поле Task `priority` (snake_case в файле), позиция после `status`. Значения: `low | medium | high | critical`, по умолчанию `medium`.
- Обратная совместимость: `#[serde(default)]` (Default = Medium) — старые tasks.json без priority читаются без ошибок; при следующей записи поле появляется.
- `Priority` enum по образцу `Status` (as_str/parse/Display, serde snake_case). Ошибка: `invalid priority: '<v>' (allowed: low, medium, high, critical)` (StoreError::InvalidPriority).
- store: `task_create(..., priority: Option<&str>)` (None → medium), `task_update(..., priority: Option<&str>)` (отсутствует = без изменений), `task_list(..., priority: Option<&str>)` фильтр.
- MCP: `TaskCreateArgs.priority`, `TaskUpdateArgs.priority`, `TaskListArgs.priority` — Option<String>, serde(default), doc-комментарии для inputSchema; handlers пробрасывают. Число инструментов НЕ меняется (8).
- CLI: `--priority <p>` для task create/update/list.
- UI: чип приоритета на карточке (нейтральный, в graphite-системе, без новых оттенков — семантические цвета зарезервированы за статусами); сортировка внутри колонки: critical > high > medium > low, затем id по возрастанию.

### 9.2. Статус testing
- Новое значение статуса `testing` («На тестировании») между `in_progress` и `blocked`. Итого 8 значений с deleted: backlog, refinement, pending, in_progress, testing, blocked, completed, deleted.
- Обновить: Status enum, ALLOWED_STATUSES, тексты ошибок invalid status, UI-колонки.
- Колонка in_progress переименовывается: «В работе» → «В разработке» (значение статуса НЕ меняется).
- UI 7 колонок: Бэклог → В проработке → Очередь → В разработке → На тестировании → Заблокированы → Готово.

### 9.3. Критерии приёмки дельты (дополняют §6)
7. cargo build --release → 0; cargo test — все проходят + новые тесты: priority default/invalid/update/фильтр/старый файл без priority; статус testing create/update/list.
8. probe_mcp.py → PROBE OK, probe_parallel.py → PARALLEL OK, probe_ui.py → UI PROBE OK (регрессия).
9. MCP: task_create priority=high → high; без priority → medium; invalid → isError с точным текстом; task_update меняет priority; task_list фильтрует по priority; testing создаётся/обновляется/фильтруется.
10. UI: чип приоритета + сортировка в колонке; 7 колонок, «В разработке» и «На тестировании».
11. Старый tasks.json без priority читается без ошибок (тест).
- Коммит локальный, БЕЗ push. README обновляет лидер после приёмки.

## 10. Дельта v0.3: поле result — ответ исполнителя (лидер-анализ, 2026-11-29; таска #14)

- Новое поле Task `result: String` (свободный текст, итог исполнителя для последующего изучения), позиция после `description`. Default "" ; `#[serde(default)]` — старые tasks.json без result читаются без ошибок.
- `task_create` result НЕ принимает (всегда "" при создании). `task_update(..., result: Option<&str>)`: отсутствует = без изменений, "" = очистить; изменение result обновляет updated_at и участвует в no-op правиле.
- MCP: `TaskUpdateArgs.result` Option<String>, serde(default), doc-комментарий «Executor's final answer: files, evidence, commands (absent = unchanged, "" = clear)»; handler пробрасывает. Число инструментов не меняется (8).
- CLI: `task update <project> <id> --result <text>`; `task get` печатает result после description (пустой — не печатается); `task list` без изменений.
- UI: секция drawer «Ответ исполнителя» — уже в docs/ui-spec.md §4.2/§6 (после description, pre-wrap, пустой result — секция скрыта, на карточке ничего).
- Новых ошибок нет (result — свободный текст).
- Тесты: default "", update/clear через MCP и CLI, старый файл без result, updated_at/no-op.
- Критерии приёмки: cargo build --release 0; cargo test все + result-тесты; probe_mcp PROBE OK / probe_parallel PARALLEL OK / probe_ui UI PROBE OK; drawer показывает result (проверяет лидер). Коммит локальный, БЕЗ push.
- Дисциплина workflow (скилл product-team, действует сразу): description = полная постановка, owner = конкретный агент, итог в result при завершении (до внедрения поля — journal_append).

## 11. Дельта v0.4: human-in-the-loop — человек заводит/передаёт/подтверждает таски через UI (анализ analyst, 2026-11-29; team-таска #6)
Скоуп-срез: UI перестаёт быть строго read-only — три узких write-действия человека (create backlog / transfer / human accept). Полное UI-редактирование — трекер-таска «UI-редактирование тасок (v0.2)», вне среза. Создание проекта из UI — вне среза. Дельта записывается в docs/ ДО кода; один писатель developer3.
Модель и хранилище:
- Новое поле Task human_accepted: bool — «Подтверждено человеком»: финальная приёмка человеком, агентский PASS и человеческое подтверждение — разные вещи. Default false; #[serde(default)] — старые tasks.json без поля читаются без ошибок. Позиция в key order: после priority, до owner (key order — часть формата файла).
- Store: отдельный метод task_set_human_accepted(project, id, accepted: bool) — НЕ через task_update (у MCP/CLI физически нет пути записи поля). Обновляет updated_at, участвует в no-op правиле (равенство текущему → без изменения updated_at).
- task_update: при переходе статуса completed → любой другой human_accepted автоматически сбрасывается в false (переоткрыл таску — подтверждение сбрасывается). No-op update не сбрасывает.
- task_create: human_accepted не принимает, всегда false.
Write API (только 127.0.0.1, без внешних сервисов, без авторизации):
- Ровно 3 write-маршрута: POST /api/tasks (create), POST /api/tasks/{id}/transfer, POST /api/tasks/{id}/accept. Прочие методы/пути — как раньше (GET доска/API; 404/405).
- Create payload строго {project, subject, description?, priority?} (deny_unknown_fields): запрещённые ключи (status/owner/blocked_by/human_accepted/result и пр.) → 400 точная ошибка. Сервер форсирует status=backlog, owner=None, human_accepted=false; priority default medium. Валидация и тексты ошибок — store: пустой subject → «task subject must not be empty»; невалидный priority → «invalid priority: '<v>' (allowed: …)»; несуществующий проект → ошибка store.
- Transfer payload {owner: String} (непустой после trim). Переводит ТОЛЬКО backlog → in_progress («В разработке») + назначает owner. Не-backlog или пустой owner → точная ошибка без мутации файла. updated_at обновляется.
- Accept payload {accepted: bool}. Ставит/снимает human_accepted ТОЛЬКО у completed-таски; не-completed → точная ошибка без мутации. updated_at по no-op правилу.
- Security write-запросов: Content-Type=application/json обязателен (иначе 415); Origin (если присутствует) ∈ {http://127.0.0.1:7878, http://localhost:7878} иначе 403; Host ∈ {127.0.0.1:7878, localhost:7878} иначе 403 (anti-CSRF/DNS-rebind). При отказе файл не мутируется. Bind только 127.0.0.1 как раньше. **Уточнение #59/DEF-10 (§14):** 7878 здесь — значение по умолчанию; фактический allowlist вычисляется из порта, на котором сервер слушает (`--port`), и тексты 403 параметризованы тем же портом.
- Write идёт через тот же Store (lock-файл, atomic write, валидация); параллельная запись UI+MCP не корраптит файл.
- Граница enforcement: write-эндпоинты без авторизации (localhost-only, как весь сервер). Защита семантики «только человек» — отсутствие поля записи в MCP/CLI + дисциплина агентов; прямой HTTP-вызов локальным процессом технически возможен — принятый риск локального инструмента.
MCP/CLI (human_accepted — read-only):
- MCP: task_get/task_list JSON содержит human_accepted (bool). TaskUpdateArgs получает явный human_accepted: Option<bool> (serde default); handler при Some(_) → точная ошибка «human_accepted can only be set by human via UI», поле не меняется (без явного поля serde молча игнорировал бы параметр — агент думал бы, что поставил). TaskCreateArgs без human_accepted. Число инструментов НЕ меняется (8). Новых ошибок store нет; ошибка отказа — на уровне MCP-handler.
- CLI: task get печатает «  human_accepted: true|false» после строки priority; task list без изменений; флага установки human_accepted НЕТ. CLI-write путь отсутствует: установка только человеком через UI.
UI: см. дельту ui-spec.md (форма создания в backlog, действие «Передать в разработку» с обязательным owner, чекбокс «Подтверждено человеком» в drawer completed-таски + бейдж на карточке когда true, метка режима обновлена). На карточке result по-прежнему не показывается.
Тесты: serde default false (старый файл без поля); key order и сохранность полей после записи; task_set_human_accepted set/unset/no-op + updated_at; auto-reset при уходе из completed; route-тесты 3 write-маршрутов + прежние 405/404; strict create-payload (запрещённый ключ / пустой subject / невалидный priority / несуществующий проект); transfer только backlog + обязательный owner; accept только completed; security-отказы 415/403 + sha256 файла неизменен; параллельная запись UI+MCP; MCP-reject human_accepted; CLI get печать. TDD RED→GREEN→PROVE обязателен.
Критерии приёмки (бинарные, PASS/FAIL):
1. Task.human_accepted: bool, #[serde(default)] default false, позиция после priority; юнит-тест: старый tasks.json без поля читается, значение false, чтение не перезаписывает файл.
2. После любой записи все таски файла содержат human_accepted (bool), прежние значения остальных полей не потеряны (фикстура без поля).
3. task_set_human_accepted обновляет updated_at только при реальном изменении; set/unset/no-op покрыты юнит-тестами.
4. task_update при переходе completed→другой статус сбрасывает human_accepted=false (тест); no-op update не сбрасывает.
5. Ровно 3 write-маршрута (POST /api/tasks, /api/tasks/{id}/transfer, /api/tasks/{id}/accept); прочие методы/пути — 405/404 как раньше (тесты route()).
6. Create: запрещённый/лишний ключ payload → 400 точная ошибка; пустой subject → 400 «task subject must not be empty»; невалидный priority → 400 «invalid priority: '<v>' (allowed: …)»; несуществующий проект → ошибка store; успех → status=backlog, owner=None, human_accepted=false, priority из формы (default medium).
7. Transfer: только backlog→in_progress, owner непустой после trim; не-backlog или пустой owner → точная ошибка, файл не меняется; успех → updated_at изменён (тесты).
8. Accept: только completed-таска; не-completed → точная ошибка без мутации; успех → human_accepted=accepted, updated_at по no-op правилу (тесты).
9. Security-отказы: не-JSON Content-Type → 415; чужой Origin → 403; чужой Host → 403; sha256 tasks.json до/после отказанного запроса неизменен (тест).
10. Сервер слушает только 127.0.0.1 (netstat); тест index_html_has_no_external_urls зелёный, новые формы/скрипты без внешних URL.
11. Write через тот же Store (lock+atomic): тест параллельной записи UI+MCP не корраптит файл; probe_parallel PARALLEL OK.
12. Форма создания (проект=текущий селектор, subject, description, priority select low/medium/high/critical default medium): submit → таска в tasks.json (backlog) и в колонке «Бэклог» без ручной перезагрузки (≤6s); ошибки сервера видны в UI текстом store.
13. Действие «Передать в разработку» на backlog-таске с обязательным полем owner: после submit карточка в «В разработке» с owner; переживает перезапуск сервера.
14. Чекбокс «Подтверждено человеком» в drawer completed-таски: установка/снятие сохраняется в tasks.json и переживает перезапуск сервера; на карточке бейдж когда true; на не-completed поставить нельзя (чекбокс disabled/скрыт).
15. MCP task_update с human_accepted=любое значение → точная ошибка «human_accepted can only be set by human via UI», значение не изменилось (юнит-тест handler); CLI help не содержит флага установки human_accepted.
16. Read-пути: MCP task_get/task_list JSON содержит human_accepted; CLI task get печатает «  human_accepted: true|false» после строки priority; GET /api/tasks содержит поле; UI трактует отсутствие поля как false.
17. Метка режима в шапке обновлена (не вводящий в заблуждение «read-only»); регрессий #10 нет: 7 колонок, чипы priority, сортировка critical>low, drawer (браузерные assert'ы tester + probe_ui).
18. cargo build --release код 0; cargo test все зелёные + новые тесты (модель/route/security/MCP-reject/UI); TDD RED→GREEN→PROVE зафиксирован developer3.
19. probe_mcp PROBE OK (8 инструментов), probe_parallel PARALLEL OK, probe_ui UI PROBE OK расширен create/transfer/accept + security-отказы.
20. §11 и дельта ui-spec записаны в docs/ ДО кода; README обновлён; коммит локальный БЕЗ push; git status чист.
Дисциплина workflow: сабтаски дублировать в taskcraft (description=полная постановка, owner=конкретный агент); итог таски — в result (после внедрения §10), journal_append — для журнала проекта.
Out of scope (deferred): полное UI-редактирование subject/description/priority/status/blocked_by, удаление, drag-n-drop (трекер «UI-редактирование v0.2»); создание проекта из UI; установка human_accepted через MCP/CLI (никогда — семантика человеческого подтверждения); авторизация/многопользовательность; WebSocket; внешние сервисы. V2-кандидат (отложено юзером, НЕ требование): автоподхват таски менеджером из «готово к работе».

## 12. Дельта v0.5: шина координации агентов — claim, комментарии, long-poll (спека #45, umbrella #42)

Полный документ: docs/bus-spec.md. Здесь — только машинные контракты, меняющие §1–§4.
12.1. Task: новые поля `claimed_by`, `claimed_at`, `lease_until` (все `Option`, `#[serde(default)]`), позиции: после `owner`, до `blocked_by`. Финальный key order: `id, project, subject, description, result, status, priority, human_accepted, owner, claimed_by, claimed_at, lease_until, blocked_by, created_at, updated_at`. При записи недостающие новые ключи пишутся как `null`.
12.2. Новые статусные правила: `task_claim` переводит pending→in_progress и ставит claimed_by/claimed_at/lease_until; `task_release` возвращает in_progress→pending и чистит все три; смена статуса через `task_update` НЕ трогает claimed_* (кроме перевода в completed/deleted — тогда claimed_* чистятся той же записью).
12.3. MCP: +7 инструментов (итог 15): task_claim, task_release, task_next (#46), task_comment_add, task_comments_read (#47), task_wait (#49), task_heartbeat (#50). Точные inputSchema — в bus-spec §3–§5. Ошибки — по таблицам bus-spec §3, добавляются к списку §2.
12.4. CLI: `task claim|release|next|heartbeat|wait`, `task comment add|list` (флаги — bus-spec §5.2; коды 0/1/2).
12.5. Хранилище: новый каталог `data/<project>/comments/` с файлами `<task_id>.json` `{task_id, next_id, comments[]}`; запись под локом каталога проекта, tmp+rename, append-only; отсутствие файла = пустой список; комментарии не меняют updated_at задачи.
12.6. API UI: +`GET /api/tasks/{id}/comments`, +`POST /api/tasks/{id}/comments` (write, security §11). В GET /api/tasks поля claimed_* отдаются аддитивно.
12.7. Обратная совместимость: старый tasks.json без новых полей читается; отсутствие comments/ = пусто; v0.1-потребители не ломаются.
12.8. Критерии приёмки дельты (по фазам): #46 — build 0, cargo test + ≥6 новых тестов, 2 конкурентных claim → 1 успех, probe_mcp=11, probe_parallel OK; #47 — комментарии с ролью, append-only, probe_mcp=13; #49 — task_wait таймаут/появление задачи из второго процесса, probe_mcp=14; #50 — lease/перезахват/heartbeat, probe_mcp=15; #52 — сквозной сценарий + все probe зелёные + живой data/ не изменён.

### 12.9. Реализация фазы #46 (claim/release/next) — as-built, 2026-11-30

Код: поля и методы — `src/store.rs` (`claimed_by/claimed_at/lease_until`, `validate_agent`, `validate_lease_ttl`, `lease_until_from`, `lease_expired`, `priority_rank`, `clear_claim_if_finished`, `task_claim/task_release/task_next`); MCP — `src/mcp.rs` (`TaskClaimArgs/TaskReleaseArgs/TaskNextArgs`, 3 инструмента, итог 11); CLI — `src/main.rs` (`TaskCmd::Claim/Release/Next`).
- Миграция Д20 выполнена одним шагом: три поля добавлены в `Task` после `owner` (key order §2.3), `#[serde(default)]` — старые файлы читаются; при любой записи недостающие ключи сериализуются как `null` (без `skip_serializing_if`), т.е. частичная миграция (R5) схлопывается при первой же записи задачи.
- `lease_ttl`: настраиваемый (Д16) — `--lease-ttl <sec>` в CLI и опциональное поле `lease_ttl` в MCP-схеме `task_claim`; валидация 60..86400, дефолт 600. `lease_until = claimed_at + ttl`, оба в RFC 3339 UTC с точностью до секунды (сравнение строк лексикографически эквивалентно хронологическому).
- Истечение lease: в #46 реализована ТОЛЬКО тривиальная проверка для `release --force` (§3.2 строка 3). Перезахват истёкшей задачи в `claim`/`next` и `heartbeat` — T6 (#50): до этого истёкший lease считается живым (консервативно), `lease_until == null` трактуется как «не истёк».
- `--force` есть только в CLI; в MCP-схеме `task_release` поля `force` нет (сервер всегда вызывает `task_release(..., force=false)`).
- §13-правило «owner is required for in_progress» к `claim` НЕ применяется (claim — не ручная смена статуса, идёт отдельным методом, не через `task_set_status`).
- `claimed_*` чистятся при переводе в `completed`/`deleted` — и в `task_update`, и в `task_set_status` (UI-маршрут), чтобы завершённая задача не держала захват (§12.2).
- CLI-вывод `task get` печатает `claimed_by`/`claimed_at`/`lease_until` ТОЛЬКО у захваченной задачи — вывод для незахваченных байт-в-байт прежний (контракт строки не сломан).
- `task next` без работы: пустой stdout, exit 0 (MCP: `null`, isError=false).
- Тексты ошибок — дословно по §3.1/§3.2/§3.5; в `already claimed by '<agent>'` подставляется ТЕКУЩИЙ держатель захвата (а не запрашивающий агент).
- probe_mcp.py обновлён в этом же коммите: точный список 11 инструментов + сценарий claim/no-op/чужой захват/invalid agent/invalid lease_ttl/require_owner/release/blocked_by/priority-порядок.

### 12.10. Реализация фазы #47 (комментарии, back-end) — as-built, 2026-11-30

Код: модель и хранилище — `src/store.rs` (`Comment`, `CommentsFile {task_id, next_id, comments[]}`, `CommentsView {task_id, comments}`, `ALLOWED_ROLES`, `validate_role`, `comment_add`, `comments_read`, `load_comments`); MCP — `src/mcp.rs` (`task_comment_add`, `task_comments_read`; итог **13** инструментов, Д19); CLI — `src/main.rs` (`task comment add|list`); API — `src/ui.rs` (`GET|POST /api/tasks/{id}/comments`, `WriteRoute::Comment`, `CommentPayload` с `deny_unknown_fields`). HTML/JS доски НЕ менялись — это #48.

- Файл: `data/<project>/comments/<task_id>.json` = `{task_id, next_id, comments[]}`; отсутствие файла или каталога = пустой список (§6.1), не ошибка. Запись под тем же локом каталога проекта, tmp+rename внутри `comments/`; формат §6.3 (UTF-8 без BOM, LF, отступ 2, пустая строка в конце).
- `id` берётся из `next_id`, монотонен, не переиспользуется; порядок в файле — по возрастанию id; выдача сортируется по `created_at` затем `id` (секундная точность → id как тай-брейкер); `limit` = последние N.
- Валидация и точные тексты ошибок: `role` только из набора §2.4 → `invalid role: '<v>' (allowed: человек, leader, manager, analyst, designer, developer, tester, agent, system)`; `text` непустой после trim → `comment text must not be empty`; `author` непустой после trim → `comment author must not be empty` (в спеке явно не оговорено — введено как защита от анонимных записей); задача должна существовать → `task not found: #<id> in project '<p>'`. Правки и удаления комментария нет (Д15: правка = новый комментарий).
- Комментарии НЕ меняют `updated_at` задачи и не пишутся в tasks.json (проверено sha256 tasks.json до/после).
- API (§5.3): `GET` → 200 `{task_id, comments[]}`, 404 если задачи нет, 400 без `project`; `POST` → **201** с созданным комментарием, payload строго `{author, role, text}` (лишний ключ → 400 `unknown field`), security по §11-паттерну (415 media type, 403 Origin, 403 Host) — при отказе файл не мутируется; `PUT/DELETE/PATCH` → 405 `Allow: GET, POST`.
- `.gitattributes`: добавлена строка `data/**/comments/*.json text eol=lf` (§6.4; фактически покрывается общим `*.json text eol=lf`, указана явно по спеке).
- Пробы: `probe_mcp.py` — точный список 13 инструментов + сценарий комментариев (пустой список, add, порядок, limit, кириллица, tasks.json байт-в-байт, 4 точных ошибки; отсутствие обязательного `role` → tool-result `isError: true` с текстом `failed to deserialize parameters: missing field \`role\`` — обязательные поля утверждены в `inputSchema.required`, отказ единообразен для всех инструментов, свойство обёрки rmcp, НЕ JSON-RPC -32602; формулировка исправлена по spot-check tester2 2026-11-30); `probe_ui.py` — блок из 20 проверок API комментариев (200/201/400/404/403/405/415, sha256 при отказах, `updated_at` задачи не меняется).
- Тесты: 6 новых в `src/store.rs` — валидация role/author/text БЕЗ создания файла и каталога, несуществующая задача, отсутствие файла = пустой список, порядок/id/limit/форма файла/«не в tasks.json», кириллица + неизменность `updated_at` + формат файла (BOM/CRLF/отступ/trailing newline), отдельные файлы на задачу и append-only (повтор текста = новый id).

## 13. Дельта: ручная смена статуса через доску (таска #35, срез A)

Полный скоуп-пакет (матрица 7×7, UI-дельта §9, AC A1–A18): product-teams/taskcraft/spec-35-status-change.md (вне репо). Здесь — машинный контракт.
13.1. Новый write-маршрут `POST /api/tasks/{id}/status?project=<name>`: payload строго `{ "status": "<st>", "owner": "<name>"? }` (deny_unknown_fields). Ответ 200 — Task целиком. Security без изменений от §11 (Content-Type 415, Origin/Host 403, при отказе файл не мутируется). ИТОГ: write-маршрутов ЧЕТЫРЕ (create, transfer, accept, status) — формулировка §11 «ровно 3» и probe_ui правятся в таске #35; прочие методы/пути → 405/404 как раньше.
13.2. Валидация: status ∈ {backlog, refinement, pending, in_progress, testing, blocked, completed}; `deleted` → 400 `invalid status for manual change: 'deleted'`; перевод в текущий статус → 400 `task #N already has status '<st>'` (без мутации, updated_at не меняется); →in_progress требует owner (существующий или в payload, непустой после trim) иначе 400 `owner is required for in_progress`; owner ставится той же записью; claimed_* НЕ заполняются (claim — §12). Прочие переходы разрешены свободно (матрица — в скоуп-пакете), включая де-эскалацию в backlog и blocked без blocked_by.
13.3. Запись ТОЛЬКО через тот же путь store, что task_update (авто-reset human_accepted при уходе из completed сохраняется; прямая запись статуса в обход store запрещена). Перевод в completed НЕ ставит human_accepted=true; непустой result для completed НЕ требуется (решение лидера по делегированию юзера 2026-11-30).
13.4. Ошибки store — точные тексты §2 + новые из 13.2. UI-контракт — docs/ui-spec.md §9.

## 14. Дельта: Host/Origin allowlist вычисляется из фактического --port (таска #59, DEF-10)

Перекрывает §11 (строка про Origin/Host) и §13.1 в части «Security без изменений от §11»: значения и тексты allowlist больше не зашиты на 7878.
14.1. Правило: allowlist определяется портом, на котором сервер ФАКТИЧЕСКИ слушает (`--port`, дефолт 7878). Разрешены Host ∈ {127.0.0.1:&lt;port&gt;, localhost:&lt;port&gt;} и Origin ∈ {http://127.0.0.1:&lt;port&gt;, http://localhost:&lt;port&gt;}; всё прочее — включая заголовки дефолтного порта, отправленные серверу на другом порту, — → 403. Bind по-прежнему только 127.0.0.1.
14.2. Точные тексты 403 параметризованы портом:
- `forbidden Origin: only http://127.0.0.1:<port> and http://localhost:<port> are allowed`
- `forbidden Host: only 127.0.0.1:<port> and localhost:<port> are allowed`
При port=7878 тексты байт-в-байт равны прежним (§11) — обратная совместимость сохранена, существующие проверки и живая доска не затрагиваются.
14.3. Порядок проверок не изменился: Content-Type (415) → Origin, если присутствует (403) → Host (403). Security выполняется ДО парсинга payload; при отказе файлы не мутируются.
14.4. Read-маршруты (`GET /`, `/api/projects`, `/api/tasks`, `/api/tasks/{id}/comments`) allowlist не проверяют — как и раньше.
14.5. Мотивация (DEF-10, high, testability): независимая UI-приёмка на временном порту была возможна только с подменой заголовков (фиктивный `Host: 127.0.0.1:7878` / page.route), что делало проверку security фиктивной. После дельты `scripts/probe_ui.py` на temp-порту работает БЕЗ подмены (allowlist и ожидаемые тексты 403 вычисляются из `--port`) и дополнительно проверяет, что заголовки дефолтного порта на temp-сервере отклоняются 403 с фактическим портом в тексте, а GET-маршруты от allowlist не зависят.
14.6. DEF-19 (low): барьер probe_ui.py (явный `--port 7878` без `--allow-live-port`) завершает скрипт кодом **2** с сообщением в stderr — отдельный сигнал «прогон не начинался», отличный от кода 1 («есть проваленные проверки»).
14.7. Альтернатива `--allow-origin <list>` НЕ реализована: allowlist производен от порта, расширение — только новой дельтой спеки.
14.8. Реализация: `src/ui.rs` — `Request.server_port` (не парсится из провода, проставляется из listener), `err_origin(port)`/`err_host(port)` вместо констант, `write_security` берёт порт из запроса, порт проброшен `serve → handle_conn → read_request`; тест `security_allowlist_follows_the_bind_port` (свой порт принимается, чужой/дефолтный — 403, тексты для 7878 неизменны). `src/ui/index.html` не менялся.

## 15. Дельта: drag-and-drop карточек (таска #53)

15.1. Backend и формат хранения не меняются. Перенос использует существующий `POST /api/tasks/{id}/status?project=<name>` и валидацию §13: новых write-маршрутов нет; переход в `in_progress` без owner выполняется только после заполнения существующей UI-формы исполнителя, drop сам запроса не отправляет.

15.2. Клиентская реализация — `src/ui/index.html`: draggable `.card`, drop-target `.col`, оптимистичное локальное перемещение, применение Task из успешного ответа и немедленный refetch. При ошибке локальный статус откатывается, затем читается авторитетное состояние; текст ошибки выводится в `.form-error.card-error`. Ответы запросов старого проекта после переключения селектора не применяются.

15.3. Полный UI/focus/reduced-motion контракт и B1–B6 — `docs/ui-spec.md` §11. Статические проверки добавлены в `scripts/probe_ui.py`; реальный drag/drop и откат проверяются браузерным прогоном на TEMP data-dir и отдельном порту.

15.4. Проверка реализации: `cargo test` — 122 passed / 0 failed; `cargo build --release` — 0; `cargo fmt --all --check` и `git diff --check` — 0; clippy — 0 errors, 7 предсуществующих warnings. `probe_mcp` — PROBE OK (15 tools), `probe_parallel` — PARALLEL OK, `probe_ui` — UI PROBE OK (138 checks). Playwright на TEMP data-dir и порту 7951 — 14/14 сценариев: реальный POST и перенос, сохранение owner без claim, owner-guard и его submit из non-backlog через `/status`, rollback + точный текст 400, промежуточный polling при delayed POST, отсутствие захвата фокуса из drawer, игнорирование stale response после A→B→A, focus/Escape, 7 option в keyboard-drawer, reduced motion, неожиданных console/page errors нет. Временные браузер и сервер остановлены; живая доска 7878 не использовалась для прогонов.

## 16. Дельта: абсолютный путь в ошибке повреждённого tasks.json (таска #6)

16.1. Сообщение `corrupt file: <path> — <parse error>` всегда содержит абсолютный `<path>`, в том числе когда data-root задан относительным путём. Нормализация выполняется через `std::path::absolute` в `src/store.rs::corrupt`; при редкой ошибке нормализации сохраняется исходный путь. Поведение чтения, код ошибки UI 500 и правило «повреждённый файл не изменяется» не меняются.

16.2. Регрессионный тест `corrupt_error_uses_absolute_path_for_relative_data_dir` вызывает формирование ошибки с относительным путём и сравнивает полный текст с абсолютным. Существующий тест `corrupt_tasks_json_error_and_file_untouched` продолжает проверять байтовую неизменность файла.

## 17. Дельта: редактируемая страница проекта (таска #72)

17.1. Хранение остаётся человекочитаемым и разделённым по назначению. `project.json` по-прежнему содержит обязательные `name`, `created_at` и опционально `description: string`, `links: string[]`, `updated_at: string|null`, `author: string|null`; `ABOUT.md` содержит актуальный Markdown. `JOURNAL.md` остаётся append-only и не используется как редактируемое описание. Отсутствие новых полей/`ABOUT.md` означает `description=""`, `links=[]`, `about=""`, `updated_at=null`, `author=null`. Создание проекта сохраняет прежний минимальный `project.json`; чтение ничего не переписывает. `project_list` и CLI cwd detection не меняются.

17.2. MCP получает ровно два новых инструмента (итог 17): `project_get {project}` → `{name, created_at, description, links, about, updated_at, author}` и `project_update {project, author, role, description?, links?, about?}` → тот же объект. Все payload strict (`deny_unknown_fields`). В `project_update` отсутствующее содержимое означает «не менять», пустые строки/список очищают значение, `links` заменяется целиком. `author` обязателен и непустой после trim; MCP запись разрешена только при `role="manager"`, остальные роли получают `project info can only be edited by role=manager via MCP`. Это декларируемая роль локального клиента, а не авторизация против враждебного процесса.

17.3. UI получает `GET /api/project?project=<name>` и human-only `POST /api/project/edit?project=<name>` со strict payload `{author, description?, links?, about?}`. Ответ 200 — объект `project_get`. Общие правила §11/§14 применяются до разбора payload: JSON Content-Type (415), Origin/Host фактического порта (403); прочие методы на write-path — 405. Произвольного file path, удаления проекта и CLI-команды записи страницы нет.

17.4. `description` и `about` — свободный текст; `about` записывается как UTF-8 без BOM с LF и завершающим LF, если непустой. Каждая ссылка — абсолютный `http://` или `https://` URL без whitespace/control characters; порядок сохраняется. Пустой author → `project author must not be empty`; невалидная ссылка → `invalid project link: '<value>' (allowed: absolute http:// or https:// URL)`.

17.5. Запись идёт под существующим `tasks.json.lock`; `project.json` заменяется через существующий tmp+rename, `ABOUT.md` — тем же атомарным механизмом для текста. No-op не меняет `updated_at`, `author` и байты файлов. Фактическое изменение выставляет серверные `updated_at=now` и `author` из payload. Два файла защищены одним lock и каждый атомарен, но межфайловой транзакции нет: при редкой IO-ошибке между двумя rename возможен частичный срез; это принятое ограничение минимального файлового формата. `tasks.json`, комментарии и журнал операция не меняет.

17.6. Обязательные проверки: legacy read без записи; UI/MCP roundtrip с кириллицей и многострочным Markdown; manager allowed и все остальные роли denied без мутации; strict/validation/security отказы; no-op hash; сохранность tasks API, edit/status/drag/comments/accept и CLI detection; `probe_mcp.py`/`probe_ui.py` и реальный browser-сценарий на TEMP data-dir/порту.

## 18. Дельта: per-project identity registry (#70 этап 1, #73)

18.1. Новый необязательный файл `data/<project>/agents.json`: `{ "project": "<name>", "agents": [AgentRegistration] }`. Отсутствие файла = пустой список, а не ошибка. Запись и key order:
`agent_id, session_id, roles, capabilities, state, registered_at, last_seen_at, registration_expires_at`.
`state` = `active|draining`; timestamps — RFC 3339 UTC с секундной точностью. Просроченные записи сохраняются для диагностики; `agent_list` только читает и не материализует отдельное состояние `expired`.

18.2. Все registry mutations выполняются под существующим `tasks.json.lock`, чтение — без lock; файл пишется tmp+rename, UTF-8 без BOM, LF, отступ 2, trailing newline. Невалидный JSON → обычная `corrupt file: <absolute path> — <parse error>` без перезаписи. Identity operations не читают и не мутируют `tasks.json`, task lease или claims.

18.3. MCP (прежние 15 не меняются, итог **22** после #72/#73):
- `agent_register { project, agent_id, session_id?, roles, capabilities?, lease_ttl? }` → AgentRegistration. `session_id` нужен для идемпотентного повтора; без него создаётся UUID v4. Повтор своей live session обновляет метаданные/lease и сохраняет state/registered_at. Другая live session того же agent_id → `agent '<id>' already has a live session`. Expired запись заменяется новой random session, даже если caller повторил прежний session_id.
- `agent_heartbeat { project, agent_id, session_id, capabilities?, lease_ttl? }` → AgentRegistration. Продлевает только совпавшую live session; capabilities absent = unchanged, TTL absent = текущий TTL; state и registered_at сохраняются. Unknown → `agent not registered: '<id>'`; другой session → `stale session for agent '<id>'`; expired → `agent session expired: '<id>'`.
- `agent_drain { project, agent_id, session_id }` → AgentRegistration, active→draining; повтор — no-op без записи. `agent_deregister` с теми же аргументами удаляет только свою session (в том числе expired) и возвращает удалённую запись.
- `agent_list { project }` → AgentRegistration[] по agent_id, включая expired. Все ошибки — `isError=true` без мутации; invalid arguments — существующий механизм rmcp.

18.4. CLI: `agent register|heartbeat|drain|deregister|list [<project>]`; identity = `--agent-id`, session = `--session-id`, повторяемые `--role`/`--capability`, TTL = `--lease-ttl`. Правила omitted project/data-dir общие с task commands. `agent heartbeat` без `--capability` не очищает список; чтобы задать пустой список через MCP, передать `capabilities: []` (CLI очистка списка отдельным флагом не вводится).

18.5. Валидация: agent_id — прежний 1..64 `A-Za-z0-9._-`; caller-supplied session_id — 1..128 `A-Za-z0-9._-`; roles непустой, только `leader, manager, analyst, designer, developer, tester, agent`; capability — 1..128 `A-Za-z0-9._:-`, неизвестные id разрешены; roles/capabilities сортируются и дедуплицируются. Registration lease_ttl = default 120, диапазон 1..86400; ошибка `invalid registration lease_ttl: <n> (allowed: 1..86400)`. Пустой roles → `agent roles must not be empty`; остальные ошибки — `invalid agent role`, `invalid capability`, `invalid session_id` с allowed-набором.

18.6. Совместимость и граница этапа #73: старые проекты не требуют agents.json; прежние 15 tools и все legacy task/claim вызовы сохраняют поведение. На этом этапе route-поля Task и role-aware eligibility ещё не добавлялись; последующая дельта #5 описана в §19. UI/API реестра, client info и labels по-прежнему не добавляются. MCP identity mutations пишут JSON-события в stderr с request_id и сокращённым session_id; stdout остаётся только JSON-RPC.

18.7. Проверки: store lifecycle/validation, гонка 8 register одного agent_id → ровно один успех, независимые agent_id, expiry→new session + stale fencing, byte-integrity tasks/claims и corrupt registry, legacy operations поверх corrupt registry; MCP exact-22 + handler lifecycle; CLI lifecycle на temp data-dir. `probe_mcp.py` проверяет exact-22, identity lifecycle, UTF-8/LF, cross-process persistence и сокращение session в событиях; `probe_bus_agent.py`/runner обновлены на exact-22. Все данные тестов/probes — TEMP.

## 19. Дельта: production-валидация `work_type`, owner и ролевого claim (#5 после #70/#71/#73)

19.1. В `Task` добавлено `work_type: general|analysis|design|development|testing|coordination|acceptance`, `#[serde(default)]` = `general`. Позиция — после `status`, до `priority`. Новый финальный key order:
`id, project, subject, description, result, status, work_type, priority, human_accepted, owner, claimed_by, claimed_at, lease_until, blocked_by, created_at, updated_at`.
Старый файл читается без записи; первая запись добавляет `work_type` всем задачам, сохраняя остальные поля. Независимого `required_role` нет: mapping вычисляется из `work_type` одной версией кода политики. Неизвестный тип отклоняется `invalid work_type: '<v>' (allowed: general, analysis, design, development, testing, coordination, acceptance)`.

19.2. Единственный источник ролей — существующий `agents.json`, точное совпадение `owner == agent_id`; имя, префикс, comment role и параметр `role` ничего не доказывают. Для typed owner используются роли текущей записи даже если registration offline/expired: назначение не равно выдаче работы. Пустой/неизвестный набор ролей fail-closed. Матрица:

| `work_type` | owner roles из registry | claimant roles |
|---|---|---|
| `general` | не проверяется (legacy, любая строка) | legacy: регистрация не нужна |
| `analysis` | `analyst` | `analyst` |
| `design` | `designer` | `designer` |
| `development` | `developer` | `developer` |
| `testing` | `tester` | `tester` |
| `coordination` | `leader`, `manager` | `leader`, `manager` |
| `acceptance` | `человек` в целевой матрице | никто |

Текущий registry намеренно не регистрирует `человек`, поэтому assigned human-owned `coordination`/`acceptance` пока не представимы без отдельного participant directory. Такие задачи можно создать с `owner=null`; роль по имени не угадывается. Это явное ограничение среза, а не скрытый human bypass.

19.3. `task_create`, `task_update` и `task_import` проверяют итоговую пару `work_type + owner` под существующим `tasks.json.lock` до записи. Update сначала применяет все поля к копии и проверяет именно итог; import (включая dry-run) проверяет каждую создаваемую запись и при любой ошибке не меняет ни `tasks.json`, ни `JOURNAL.md`. Ручной UI status/edit проходит ту же проверку. Смена owner либо типа typed-задачи при живом claim отклоняется `task #N owner/work_type cannot change while its claim is live`; после release разрешена. Для `general` прежнее поведение, включая смену owner при live claim, сохраняется. Ошибки не меняют файл и `updated_at`.

19.4. Новые typed claim и перезахват expired lease требуют registration `active`, не expired и подходящую роль. `draining`, expired и отсутствующая registration не получают typed работу. Generic `agent` не wildcard; specialist сохраняет доступ к `general`. `acceptance` не выдаётся агентам. Повторный claim текущего держателя с живым task lease остаётся no-op и не отзывается из-за последующего drain/expiry регистрации. `require_owner`, owner guard, blocked_by, статусы, priority/id ordering и recovery-аудит не изменены.

`task_claim`, `task_next`, `task_wait` получают optional `session_id`; если он задан для typed работы, должен совпасть с текущей session (`stale session for agent '<id>'`). Без него используется текущая активная запись данного `agent_id` (локальная self-declared модель, не authentication). Next/wait не выдают typed задачу при отсутствии подходящей active session; wait перечитывает tasks и registry на каждом poll. Legacy `general` без typed-кандидатов не читает registry и продолжает работать даже при его отсутствии/повреждении.

19.5. MCP остаётся ровно **22 tools**. `task_create.work_type`, `task_update.work_type` optional; `task_claim/task_next/task_wait.session_id` optional. CLI: `--work-type` у create/update/import и `--session-id` у claim/next/wait. `task get` печатает `work_type` только для не-general, сохраняя прежний текст legacy-вывода. UI create не принимает тип и создаёт `general`; read API отдаёт `work_type` всегда. `human_accepted` остаётся UI-only, поведение accept/reopen не изменено.

19.6. Markdown export metadata включает `"work_type"`; import принимает его рядом со status/priority/owner, а CLI `--work-type` задаёт default для строк без metadata. Roundtrip typed owner в другой проект требует такой же совместимой записи в destination `agents.json`. Ошибки metadata сохраняют `line N`: `taskcraft metadata: invalid work_type: ...` либо `taskcraft metadata: 'work_type' must be a string`.

19.7. Основные доменные ошибки: `owner '<id>' is not registered for work_type '<type>'`; `owner '<id>' roles [...] are not compatible with work_type '<type>' (allowed owner roles: ...)`; `agent '<id>' roles [...] are not compatible with work_type '<type>' for claim (allowed claimant roles: ...)`; `agent session is draining: '<id>'`; плюс существующие not registered/expired/stale session. Для пустого claimant allowed-набора выводится `<none>`.

## 20. Создание проекта через UI

Базовый запрос `POST /api/projects` с `{"name":"shop"}` возвращает `201` и метаданные проекта. При конфликте имён возвращается `409`. Правила выбора основного проекта и расширения тела запроса приведены в [разделе 35](#35-workspace). Проверки происхождения запроса, строгого набора полей и доступности каталога сохраняются.

## 21. Дельта: вложения — файл + text_extract + превью в UI (таска #79)

21.1. Три слоя, бинарники вне JSON. Оригинал копируется в `data/<project>/attachments/<task_id>/<name>`; рядом кладётся `text_extract` (UTF-8 текст OCR/выписки); в `tasks.json` остаётся только лёгкая запись. В `Task` добавлено `attachments: [Attachment]`, `#[serde(default)]`, позиция после `result`. Key order записи: `file, kind, caption, text_extract, sha256, added_by, added_at`. `file` и `text_extract` — пути относительно каталога проекта, всегда с `/` (`attachments/<id>/<name>`), поэтому скопированный каталог проекта остаётся валидным. `kind` = `image|screenshot|document`; `text_extract` = `null`, если текста нет. Файлы без ключа читаются как `[]` и при чтении не переписываются; любая следующая запись добавляет `"attachments": []` ко всем задачам файла (миграция одним шагом). `sha256` — lowercase hex от скопированных байтов, считается собственным zero-dep SHA-256 (`src/sha256.rs`, FIPS 180-4, тесты на NIST-векторах); новые внешние зависимости не добавлялись.

21.2. Нормализация. Имя файла санитизируется: запрещённые Windows-символы и разделители (`< > : " | ? * / \`), control-символы → `_`, обрезка пробелов/точек по краям, 1..120 символов (длинное имя усекается с сохранением расширения); `.`/`..`/пустое имя отклоняются. Занятое имя не перезаписывается: `menu.jpg` → `menu-2.jpg`, текст → `<stem>.txt` (тоже с суффиксом). `kind` по расширению: `png/jpg/jpeg/gif/webp/bmp/tif/tiff/heic/avif` → `image`, всё остальное → `document`; `screenshot` задаётся только явно. `text_extract` пишется как UTF-8 без BOM, с LF и завершающим LF.

21.3. Store (`src/store.rs`): `task_attach(project, id, file, text, caption, kind, author)`, `task_attachments(project, id)`, `attachment_read(project, id, name, full_text)` (по относительному пути или bare-имени), `attachment_path(project, id, name)` для UI. Источник проверяется до захвата lock (несуществующий/каталог — ошибка без мутации), затем один lock, копирование файлов, одна атомарная запись tasks.json с `updated_at=now` и одной append-only строкой в `JOURNAL.md` (журнал берёт свой lock уже после записи). Удалённая задача вложений не принимает. `attachment_path` отдаёт только файлы, названные записью задачи, и только внутри `attachments/<id>/`; traversal, чужое имя и исчезнувший файл → `attachment not found`.

21.4. Read-view (`AttachmentView`): запись + `path` (абсолютный путь оригинала — мультимодальный клиент читает файл сам), `text_extract` инлайн с лимитом `ATTACHMENT_TEXT_INLINE_LIMIT = 4000` символов + `text_extract_truncated`, `text_extract_path` (абсолютный путь полного текста). `TaskView` сериализуется вручную: сохранённая запись `attachments` заменяется read-view, дубля ключа в JSON нет; `blocks` и `attachments` идут после полей задачи.

21.5. CLI: `task attach <project> <id> --file <путь> [--text <путь>] [--caption <текст>] [--kind image|screenshot|document] [--author <имя>]`; `task attachments list <project> <id>`; `task attachments get <project> <id> --file <имя|путь> [--full]`. `task get` добавляет строки `attachment N: <file> (<kind>)` (+caption, text_extract) только при наличии вложений — вывод задач без вложений прежний. `--full` печатает весь извлечённый текст, без него — инлайновый срез и `text_truncated: true`.

21.6. MCP: количество инструментов не меняется (**23**), отдельного tool для вложений нет — `task_get` и `task_list` несут тот же read-view, поэтому агент получает путь и текст одним вызовом; описание `task_get` уточнено.

21.7. UI: `GET /attachments/<task_id>/<name>?project=<p>` — байты записанного файла с типом по расширению (`image/*`, `application/pdf`, `text/plain; charset=utf-8`, иначе `application/octet-stream`) и `X-Content-Type-Options: nosniff`; не-записанное имя/traversal → 404, отсутствие `project` → 400, неизвестный проект → 404. Drawer: секция «Вложения» после «Ответ исполнителя» — превью картинки (`image`/`screenshot`) ссылкой на оригинал, caption, строка `kind · имя · sha256 <12> · автор`, сворачиваемый блок «Текст» (`<details>`, «Текст (обрезан)» при усечении). Стили — только существующие токены темы, без внешних URL.

21.8. Точные тексты ошибок: `attachment file not found: <path>`; `attachment source is not a file: <path>`; `invalid attachment kind: '<v>' (allowed: image, screenshot, document)`; `invalid attachment name: '<name>' (allowed: 1..120 chars, no path separators)`; `attachment text extract must be UTF-8: <path>`; `task #<id> is deleted: attachments are closed`; `attachment not found: '<name>' in task #<id>`. Все отказы не меняют `tasks.json`.

21.9. Проверки реализации (developer, 2026-12-01): `cargo test` — 184 passed / 0 failed (8 новых: 7 store + 1 ui route); `probe_attachments.py` — 26/26 PASS (CLI attach/list/get/--full/отказы/legacy, MCP `task_get`/`task_list`, UI route + traversal, HTML доски); `probe_mcp.py` — PROBE OK (23 tools); `probe_ui.py` — 189 checks OK (контракт `TASK_KEYS` дополнен `attachments`); `probe_parallel.py` — PARALLEL OK. TDD: тесты store/ui написаны до реализации, GREEN зафиксирован, PROVE — мутация отключения инлайнового лимита роняет `attach_text_extract_is_normalized_and_inlined_with_limit`, после отката снова 184/0.

## 22. Дельта: периодические таски — `repeat` и автогенерация следующего инстанса (таска #80)

22.1. Модель. В `Task` добавлены два аддитивных поля: `repeat: { interval_days: 1..365, anchor: completion|scheduled } | null` и `recurring_from: number | null` (id закрытого инстанса, из которого сгенерирована запись; `null` = задача создана руками). Оба с `#[serde(default)]`, позиция в key order — `…, lease_until, repeat, recurring_from, blocked_by, …`. Файлы без этих ключей читаются как `null` и при чтении не переписываются; любая последующая запись добавляет оба ключа всем задачам файла (миграция одним шагом). `anchor` записывается как есть; сегодня генерация всегда событийная (демона нет), `scheduled` — маркер для будущего планировщика, поведение идентично `completion`.

22.2. Генерация. Ровно на переходе статуса В `completed` (`task_update`, ручная смена через доску `task_set_status`, `workflow`-действие `verify` с вердиктом passed) в ТОЙ ЖЕ атомарной записи `tasks.json` добавляется следующий инстанс:
- копируются `subject`, `description`, `owner`, `work_type`, `priority`, `repeat`;
- новый `id` (из `next_id`), `status = pending`, `result = ""`, `human_accepted = false`, `attachments = []`, `claimed_by/claimed_at/lease_until = null`, `created_at/updated_at = now`;
- `blocked_by` НЕ копируется (решение лидера 2026-12-01: id прошлого цикла указывают на уже закрытые задачи, и новый инстанс остался бы заблокированным навсегда);
- `workflow = null` (цикл разработки→тестирования принадлежит закрытому инстансу), `recurring_from = <id закрытого>`.
Дублей нет по построению: если в файле уже есть задача с `recurring_from == <id закрытого>` (в любом статусе, `deleted` включительно), повторная генерация не выполняется — поэтому reopen → повторное закрытие не создаёт второй инстанс, а удаление сгенерированного инстанса не «воскрешает» его при следующем закрытии. История закрытого цикла (его `result`, комментарии, вложения и файлы вложений, журнал) остаётся у него.

22.3. Журнал. Одна append-only строка на генерацию: `recurring task #<id> completed: next instance #<new> created (every <N> days, anchor <anchor>)`. Лок каталога отпускается до `journal_append` (журнал берёт свой лок), ошибка записи журнала не откатывает уже созданный инстанс.

22.4. CLI. `--repeat <N>d|<N>|off` (1..365, `off`/`none` снимает периодичность), `--repeat-anchor completion|scheduled` (только вместе с `--repeat`). `task create --repeat` создаёт задачу и сразу ставит правило (две записи; `updated_at` в пределах секунды). `task update --repeat` применяется ДО смены статуса, поэтому `--repeat 7d --status completed` в одной команде закрывает цикл уже с новым правилом. `task list --recurring` фильтрует только периодические; короткий список помечает их маркером ` [repeat <N>d]`. `task get` печатает `repeat: <N>d (anchor <anchor>)` и `recurring_from: #<id>` только когда они заданы — вывод задач без периодичности не меняется.

22.5. MCP. Число инструментов не меняется (**23**): `repeat` и `recurring_from` едут в shape задачи, `task_get`/`task_list` возвращают их как есть. Write-путь `repeat` остаётся в CLI (расширение MCP-схем ТЗ не требовало).

22.6. Store API: `task_set_repeat(project, id, Option<Repeat>)` — атомарная запись под существующим локом; no-op правило (то же значение → без записи и без `updated_at`); удалённая задача отклоняется. Валидация `repeat.validate()` (1..365) выполняется и на создании правила, и в CLI-парсере.

22.7. Точные тексты ошибок: `invalid repeat: '<v>' (allowed: <days>d in 1..=365, or 'off')`; `invalid repeat interval: <n> (allowed: 1..365 days)`; `invalid repeat anchor: '<v>' (allowed: completion, scheduled)`; `task #<id> is deleted: repeat cannot be changed`; в CLI отдельно `--repeat-anchor requires --repeat`. Все отказы не меняют `tasks.json` — в том числе потому, что в `task create` правило разбирается и валидируется ДО создания задачи (см. 22.7a).

22.7a. Порядок валидации в `task create` (фикс D1 из приёмки #87, таска #91): `--repeat` и `--repeat-anchor` разбираются и валидируются ДО создания задачи, поэтому опечатка в правиле (`0d`, `366`, `неделя`, неверный anchor) возвращает ошибку и НЕ оставляет полу-созданную таску — `tasks.json` остаётся байт-в-байт прежним. Регресс-тест `cli_create_with_invalid_repeat_creates_nothing` покрывает набор `0d`, `abc`, `-1d`, `366`, `неделя` (через `--repeat=<v>`, чтобы clap не читал `-1d` как флаг), неверный anchor вместе с валидным `--repeat 7d`, а также `--repeat-anchor` БЕЗ `--repeat`; в каждом случае проверяются exit-код, байт-в-байт неизменный `tasks.json` и отсутствие новой задачи, а контрольный `--repeat 7d` создаёт ровно одну периодическую таску. Проверка `D1 (#91)` в `probe_recurring.py` дополнительно сравнивает СПИСОК id задач до/после каждой невалидной попытки (`probe_recurring` — 25/25). PROVE: перенос разбора `--repeat` после создания роняет тест с «no task may be created for --repeat 0d».

22.8. Проверки реализации (developer, 2026-12-01): `cargo test` — 191 passed / 0 failed (7 новых: парсинг аргумента, set/clear/no-op/legacy, генерация при завершении, отсутствие дублей при reopen, отсутствие копирования `blocked_by`/вложений, генерация из UI-маршрута, генерация из пройденной проверки workflow); `probe_recurring.py` — 24/24 PASS (CLI create/list/--recurring/complete/reopen/off/anchors/отказы, журнал, legacy, MCP `task_get`/`task_list`); `probe_mcp.py` — PROBE OK (23), `probe_attachments.py` — 26/26, `probe_ui.py` — 189 checks OK (`TASK_KEYS` дополнен `repeat`/`recurring_from`), `probe_parallel.py` — PARALLEL OK. PROVE: снятие guard-а «инстанс уже есть» роняет `reopen_and_recomplete_does_not_duplicate` (3 задачи вместо 2), после отката снова 191/0.

22.9. Известные ограничения и deferred (решения менеджера 2026-12-01): MCP write-путь `repeat` НЕ добавляется — чтения в `task_get`/`task_list` достаточно, расширение схемы инструментов = отдельная дельта; UI-редактирование `repeat` вне scope; `anchor = scheduled` — только маркер для будущего планировщика (поведение идентично `completion`, демона нет); `reviewed_at`, счётчик раундов, эскалации и уведомления — deferred (см. §23).

## 23. Дельта: стадия ревью после разработки (таска #85, спека #83)

23.1. Модель. Добавлен девятый статус `review` (метка в UI — «Ревью», ключ `review`); `ALLOWED_STATUSES` = `backlog, refinement, pending, in_progress, review, testing, blocked, completed, deleted` (порядок — часть контракта: `review` между `in_progress` и `testing`). Поле `Task.reviewer: Option<String>` — `#[serde(default, skip_serializing_if = "Option::is_none")]`, позиция сразу после `owner`; пока значение не задано, ключа в файле нет, поэтому legacy-файлы читаются без изменений и не переписываются. Семантика обновления как у `owner`: поле отсутствует — не меняем, `null`/`""` — сброс, строка — установка; запись через `task_update`-совместимый путь (`task_update_with_reviewer`) сохраняет no-op правило (то же значение → без записи и без `updated_at`).

23.2. Операции (все — под существующим локом и одной атомарной записью `tasks.json`):
- **request**: `in_progress → review`, `reviewer = актор`. Идемпотентно: пока задача уже в `review`, повторный request ничего не пишет и не меняет `updated_at`. Иначе — ошибка `task #<id> must be in progress (current status: <X>)`.
- **return**: `review → in_progress` с ОБЯЗАТЕЛЬНЫМ непустым (после trim) комментарием-причиной. Причина пишется той же append-only лентой (`comments/<id>.json`) через `comment_add_locked` — то есть под ТЕМ ЖЕ локом, что и смена статуса. Это ДВЕ атомарные записи под одним локом, а не транзакция: сначала комментарий, затем `tasks.json` (при отказе второй записи остаётся «осиротевший» комментарий, но задача никогда не остаётся без причины). Любая валидационная ошибка не меняет ни `tasks.json`, ни файл комментариев. Неверный статус → `task #<id> must be in review (current status: <X>)`; пустая причина → `review reason must not be empty`.
- **approve**: `review → completed` по умолчанию, `review → testing` с `--to testing` (MCP `to`, API `to`). `human_accepted` не меняется (одобрение ревьюера ≠ подтверждение человеком); claim-поля очищаются; если задача периодическая, закрытие цикла порождает следующий инстанс ровно как в §22.2. Неверный статус → тот же текст, что у return; недопустимая цель → `invalid review target: '<v>' (allowed: testing)`.
- Актор (`agent`) обязателен по смыслу и записывается в `reviewer`; пустой после trim → `review actor must not be empty`; в комментарии-причине роль берётся из существующего набора `ALLOWED_ROLES` (новых ролей не вводим).

23.2a. Роутинг-guard (уточнение A5, analyst2/лидер 2026-12-01). Все три review-операции ОТКЛОНЯЮТ задачу, идущую по verified-workflow: при `workflow.is_some()` возвращается тот же отказ, что у ручной смены статуса — `use task workflow to change a routed task`, задача не меняется (ни статус, ни `reviewer`). Двум моделям (workflow development→testing→acceptance и review) нельзя пересечься на одной карточке. Тест: `review_operations_refuse_routed_tasks` (все три операции, routed-карточка не тронута, обычная карточка работает).

23.3. Переходы не гейтятся. Матрица остаётся any-any (соглашение, AC12): `in_progress → completed` по-прежнему разрешён через `task_update` и через доску, `review` тоже достижим обычной сменой статуса. Стадия ревью добавляет операции, а не запреты.

23.4. Ортогональность verified-workflow. `workflow`-роутинг (`development → testing → acceptance`, `store/workflow.rs::queue`) НЕ меняется; `review` живёт вне него. `task_claim` по-прежнему берёт только `pending`, `task_next` выдаёт только `pending` или `in_progress` с истёкшим lease, поэтому задача в `review` не захватывается и не выдаётся агенту. `workflow`-задача может пройти ревью только обычным переходом статуса и не смешивается с проверками.

23.5. Поверхности.
- CLI: `task review <project> <id> [--agent <a>]`; `task approve <project> <id> [--to testing] [--agent <a>]`; `task return <project> <id> --reason <текст> [--agent <a>] [--role <r>]`; `--agent` по умолчанию `agent`. `task update --reviewer <имя>` ставит поле, `--reviewer ""` сбрасывает. `task get` печатает `reviewer: <имя>` только когда поле задано (legacy-вывод не меняется).
- MCP: ровно ОДИН новый инструмент — `task_review { project, id, action, agent?, reason?, to?, role? }` (`action = request|approve|return`); итог **24** инструмента. `reviewer` виден в `task_get`/`task_list` (часть shape задачи).
- API: `POST /api/tasks/{id}/review?project=<p>` со strict payload `{action, reason?, to?, author?, role?}` (`author`/`role` по умолчанию `человек`). Успех — `200` и объект задачи; неизвестный action/пустая причина/неизвестные ключи → `400`; неверный статус задачи → `409`; security как §11 (`Content-Type: application/json` → иначе `415`, чужой `Origin`/`Host` → `403`), отказ ничего не мутирует.

23.6. Точные тексты ошибок: `task #<id> must be in review (current status: <X>)`; `task #<id> must be in progress (current status: <X>)`; `review reason must not be empty`; `review actor must not be empty`; `invalid review target: '<v>' (allowed: testing)`; `invalid review action: '<v>' (allowed: request, approve, return)`; `invalid status: '<v>' (allowed: … review …)`.

23.7. UI по гайду #84 — отдельная дельта §24 ниже.

23.8. Проверки backend+UI среза (developer, 2026-12-01): `cargo test` — 202 passed / 0 failed (11 новых: статус/парсер/список, additive `reviewer` + семантика обновления, read-shape `reviewer: null`, идемпотентный request, return с причиной и без, approve completed/testing + отказы, approve порождает повторный инстанс, routed-guard A5, any-any регресс, MCP `task_review`, API-маршрут); `probe_review.py` — 32/32 PASS (CLI, MCP, API, round-trip export→import с `review`, чтение копий живых `data/taskcraft` и `data/bar` без перезаписи); `probe_mcp.py` — PROBE OK (24 tools); `probe_ui.py` — 190 checks OK (8 колонок + «ревьюер» в drawer); `probe_attachments.py` — 26/26; `probe_recurring.py` — 24/24; `probe_parallel.py` — PARALLEL OK; `cargo fmt --all -- --check` чисто. PROVE: снятие проверки непустой причины роняет `review_return_needs_a_reason_and_appends_exactly_one_comment`, после отката снова 202/0.

## 24. Дельта: UI стадии ревью (таска #85, гайд #84; источник — analyst2, designer2 не сдал)

24.1. Доска. `STATUSES` в `src/ui/index.html` получает восьмую колонку `{ key: 'review', label: 'Ревью', dot: 'accent' }` сразу после «В разработке» (`in_progress`) и перед «На тестировании» (`testing`). Порядок колонок — массив, новых контролов сортировки/фильтра нет; счётчик карточек в колонке работает существующим механизмом (`columns` Map), потому что он строится из `STATUSES`.

24.2. Drawer и карточка. Статус-селект (`statusField`) получает `review` рядом с остальными статусами. При заданном `reviewer` в meta-строке drawer-а печатается `ревьюер: <имя>` рядом с claim-бейджем (оба рендерера: обычный и с блоком передачи в разработку), а на самой карточке — чип статуса `.card-chip.card-review-status` с текстом «Ревью» (виден только при `status = review`) и отдельный чип `.card-claim.card-reviewer` с текстом `ревьюер: <имя>` (скрыт, пока ревьюер не назначен; стиль переиспользует claim-чип, новых бейджей приоритета/приёмки нет). Счётчик колонки «Ревью» — существующий `.col-count`, он строится из `STATUSES` и не требует отдельного кода.

24.3. Панель ревью в drawer (AC16 спеки #83, решение лидера 2026-12-01 — главнее гайда #84, где кнопок не было). Секция «Ревью» показывается только у обычных карточек (у routed/verified карточки её нет — §23.2a):
- статус `in_progress` → кнопка **«На ревью»** (`POST /api/tasks/{id}/review {action:"request"}` → `review`);
- статус `review` → кнопка **«Одобрить»** (`{action:"approve"}` → `completed`) с галочкой **«→ На тестирование»** (`{action:"approve", to:"testing"}` → `testing`), и **«Вернуть в разработку»** (`{action:"return", reason}` → `in_progress`).
Форма причины — textarea в той же секции; кнопка «Вернуть в разработку» **disabled, пока причина пуста после trim** (включается на `input`, пробелы не считаются причиной); это основной UX-барьер. Дополнительно в обработчике остаётся защитная проверка: если причину стёрли без `input`-события, клик показывает инлайн-ошибку `причина возврата обязательна` и **НЕ отправляет HTTP-запрос** (оба пути проверены браузерным прогоном с перехватом request-событий). Комментарий-причина после успешного возврата виден в существующей ленте комментариев (`commentsField`), отдельной ленты не вводится. Ошибки сервера (`400`/`409`) показываются штатным `.form-error` под секцией. Drag-and-drop между колонками продолжает работать через `POST /api/tasks/{id}/status` (any→any, §23.3), `reviewer` при нём не пишется.

24.4. Read-shape для доски. `TaskView` всегда содержит ключ `reviewer` (`null`, пока ревьюер не назначен), при этом в `tasks.json` ключ отсутствует, пока значение не задано (`skip_serializing_if = "Option::is_none"`, §23.1). Именно поэтому `probe_ui.py` снова сравнивает набор ключей задачи ТОЧНО (`set(task) == TASK_KEYS`), а `TASK_KEYS` дополнен `reviewer`.

24.5. Проверки UI-среза: `probe_ui.py` — `LABELS` из 8 колонок (`Бэклог, В проработке, Очередь, В разработке, Ревью, На тестировании, Заблокированы, Готово`), проверка «8 колонок-статусов в HTML», статическая проверка кнопок/формы/строки ревьюера в drawer (`id: 'review-request' | 'review-approve' | 'review-return' | 'review-to-testing'`, `причина возврата обязательна`) и HTTP-сценарий ревью (`request` → `review` с reviewer=человек; `return` без причины → `400`; `return` с причиной → `in_progress`; `approve` вне review → `409` с точным текстом; `approve to=testing` → `testing`) — статические проверки чипа ревьюера и чипа «Ревью» на карточке (`.card-claim.card-reviewer`, `.card-chip.card-review-status`) и правила `sendBack.disabled = reason.value.trim() === ''` — итог **198 checks OK**. Браузерный прогон (Playwright, системный Chromium, TEMP data-dir, свободный порт, 12/12): в drawer у `in_progress` есть «На ревью»; после клика карточка в `review`, видны «Одобрить»/«Вернуть», строка `ревьюер: человек` в drawer, одноимённый чип и чип «Ревью» на карточке, счётчик колонки «Ревью» = 1; «Вернуть в разработку» disabled на пустом вводе, пробелы кнопку не включают, и ни один из путей не делает HTTP-запроса (перехват request-событий), защитный инлайн-путь показывает ошибку; с причиной — возврат в `in_progress`, комментарий виден в ленте; «Одобрить» ведёт в «Готово»; консоль без ошибок. Скрипт браузерного прогона разовый (в репозиторий не добавлен) — повторяемая API/HTML-часть живёт в `probe_ui.py`.

## 25. Дельта: кнопочная панель ревью — раскрывающаяся причина и человеческие ошибки (таска #90)

25.1. Таска #90 уточняет UI-дельту §24 (AC16 из #83). Backend §23 не менялся вовсе: `POST /api/tasks/{id}/review` уже отдаёт `400` на пустую причину/неизвестный action и `409` на неверный статус с точными английскими текстами — эти тексты остаются контрактом API/CLI/MCP и не переписываются.

25.2. Форма причины возврата раскрывается: в drawer-секции «Ревью» блок возврата — `<details id="review-return-form">` с summary «Вернуть в разработку»; до клика textarea скрыта, после клика раскрывается. Кнопка «Вернуть в разработку» внутри формы `disabled`, пока причина пуста после trim (включается на `input`; пробелы причиной не считаются). Защитная инлайн-проверка в обработчике сохранена: если причину стёрли без `input`-события, показывается `причина возврата обязательна` и HTTP-запрос НЕ отправляется. «Одобрить» и «Одобрить → На тестирование» остаются кнопкой с галочкой `to=testing`.

25.3. Серверные отказы в панели ревью показываются человеческим текстом (`reviewErrorText`): `task #N must be in review (current status: X)` → «Задача уже не на ревью (сейчас: <метка статуса>). Обновите доску.»; `task #N must be in progress (current status: X)` → «На ревью отправляют только из «В разработке» (сейчас: <метка>). Обновите доску.»; `review reason must not be empty` → «Причина возврата обязательна.»; `invalid review target` → «Одобрить можно только в «Готово» или «На тестировании».»; `invalid review action` → «Неизвестное действие ревью — обновите страницу.»; сетевая ошибка — «Сервер taskcraft ui не отвечает». Метки статусов берутся из `STATUS_BY_KEY`, поэтому текст совпадает с подписями колонок.

25.4. Проверки: `probe_ui.py` — **200 checks OK**, добавлены статические проверки раскрывающейся формы (`id: 'review-return-form'`) и наличия человеческих текстов (`function reviewErrorText`, «Задача уже не на ревью», «Причина возврата обязательна.», «Одобрить можно только…»); прежние проверки §24 (8 колонок, чипы «Ревью»/reviewer, disabled-на-пустом, HTTP request/return 400/200/approve 409/approve to=testing) зелёные. Браузерный прогон (Playwright, системный Chromium, TEMP data-dir, свободный порт) — **14/14**: форма свёрнута до клика, кнопка disabled на пустом и на пробелах, ни один пустой путь не делает HTTP, 409 от «чужого» актора показывается человеческим текстом «Задача уже не на ревью (сейчас: Готово)…», возврат с причиной → `in_progress` + комментарий в ленте, «Одобрить» → «Готово», счётчик колонки и чипы карточки на месте, консоль без ошибок. `cargo test` — 202/0, backend-пробы (`probe_review` 32/32, `probe_mcp` 24 tools, `probe_attachments` 26/26, `probe_recurring` 24/24, `probe_parallel`) без изменений, `cargo fmt --check` чисто.

## 26. Координация независимых процессов

На первом этапе добавлен `agent_inbox`. На втором этапе (§27) добавлен `task_conflicts`. С `agent_sync` (§28), `task_review_packet` (§31), `task_plan` (§36) и `task_plan_review` (§37) в обычном профиле 35 инструментов MCP. Ранние контракты сохраняют исторические номера и число инструментов на момент реализации. Текущий список проверяет `scripts/probe_mcp.py`.

### 26.1. Доставка и подтверждение

Хранилище реплик по-прежнему задаёт [§2.5 шины](bus-spec.md). После первого подтверждения в `agents.json` рядом с `agents` появляется `inbox_cursors`. Например, `{"dev":{"2":3,"6":8}}` означает, что агент `dev` обработал адресованные ему сообщения вплоть до комментариев №3 и №8 соответственно. Вложенные ключи — строковые представления ID задач, значения — числа. Отсутствующий курсор равен нулю. Карта переживает снятие регистрации и смену сессии, выдача `agent_list` её не содержит. Отдельных копий текста сообщений нет.

| Вход `agent_inbox` | Правило |
|---|---|
| `project`, `agent`, `session` | Точное совпадение с живой регистрацией получателя, включая `draining`. CLI принимает `agent inbox [project] --agent NAME` и `--session ID` либо `--local` |
| `limit` | 1–50, по умолчанию 10. Ограничивает выдержки, счётчики охватывают все прочитанные обсуждения |
| `wait_ms` | 0–30 000, по умолчанию 0. Ожидание до первого непрочитанного или недоступного обсуждения, без продления сроков |
| `ack` | Массив до 50 пар `{task_id,comment_id}`. В CLI повторяемое `--ack TASK:COMMENT` |

Под блокировкой проекта проверяются сессия и вся пачка. Указанные ID для каждой задачи должны образовывать начало ещё не подтверждённой адресной ленты. Другие адресаты не образуют пропусков. Подтверждённые ранее ID того же адресата и повторы допустимы. Чужая реплика, разрыв, отсутствующая или удалённая задача, повреждённое обсуждение либо просроченная сессия отклоняют всю запись. Изменение курсоров сохраняется одной атомарной заменой `agents.json`. Повтор без изменений файл не переписывает.

Затем выполняется отдельное чтение. При потере результата подтверждение можно повторить. Ожидание не держит блокировку и сравнивает имена и размеры файлов примерно каждые 350 мс. На границе таймаута выполняется повторное чтение. Это выборка текущих файлов, параллельная отправка может стать видна на следующем запросе.

Ответ содержит `project`, `agent`, `unread`, `unread_tasks`, `items`, `unavailable`. Учитываются все неудалённые задачи и точное совпадение `recipient`. Сначала выводится первая непрочитанная реплика каждой задачи по ID задачи, затем вторые и далее. Порядок внутри задачи определяется ID комментария. В `unavailable` перечислены ID нечитаемых обсуждений, их реплики в счётчики не входят.

Элемент `items` содержит `task_id`, `comment_id`, `unread_on_task`, `author` (до 100 символов), `role`, `created_at`, `reply_to`, `text` (до 512 символов) и `truncated` для текста. Исходник доступен через `task_comments_read` с `id=task_id`, `after_id=comment_id-1`, `limit=1`.

Верхнеуровневый `agent_work.inbox=true` или `agent work … --inbox` добавляет в непустую квитанцию `inbox` с максимум тремя выдержками. Ошибка дополнительного чтения возвращается в `inbox.error`. Успешная рабочая операция сохраняет свой результат. `take` без подходящей работы по-прежнему возвращает `null`.

В `task_comment_add`, CLI `task comment add --max-reply-depth` и HTTP `POST /api/tasks/{id}/comments` допускается `max_reply_depth` от 1 до 64. Проверяются предки в этой задаче под тем же локом. Корень имеет глубину 0. Неверный диапазон даёт ошибку входа, превышение глубины новой реплики — конфликт. Проверка повтора по `client_message_id` предшествует обходу предков. Лимит не сохраняется и не участвует в сравнении реплик.

### 26.2. План текущей попытки

`agent_work` принимает `action` с `operation="intent"`, `id`, `attempt` и полями плана. В CLI — `agent work … intent --id N --attempt A --summary TEXT`. Проверяются текущий держатель, точная сессия, роль, срок захвата и номер как для записи в обычную или проверяемую попытку. Последний план хранится в её необязательном поле `intent`. Повтор после нормализации не переписывает файл. Изменение плана не меняет сроки, статус и `updated_at` карточки.

| Поле | Ограничение |
|---|---|
| `summary` | Одна непустая строка до 240 символов после обрезки краёв |
| `paths` | Относительные пути внутри проекта, разделитель `/`, длина 1–240. Запрещены пустые компоненты, `.`, `..`, двоеточие и обратная косая черта. Один конечный `/` убирается |
| `topics` | Темы по 1–80 символов после обрезки краёв и перевода в нижний регистр |
| `help_role`, `help_capability` | Необязательная роль из реестра. Один дополнительный навык допустим только вместе с ролью и сравнивается точно |

Всего до 12 путей и тем до удаления повторов. CLI принимает повторяемые `--path` и `--topic`. Сравнение путей учитывает границы компонентов без учёта регистра ASCII, совпадают равные пути и родительский каталог. Доступа к файлам нет. При совпадении тем учитывается полная нормализованная строка. По каждой другой действующей попытке возвращается одно пересечение `{id,agent,kind,scope}`, путь имеет приоритет. `scope` взят из собственного объявления. В квитанции для текущего плана поле `overlaps` при отсутствии пересечений может быть опущено. Закрытая или истёкшая попытка остаётся в истории и перестаёт участвовать в сопоставлении.

### 26.3. Предложения и предел передач

В обычной выдаче `team_status`, `agent team` и `GET /api/team` строки агентов содержат `held` (ID действующих захватов) и `next` (объект или `null`). В очереди могут присутствовать `intent`, `overlaps`, `suggested_agent`, `handoffs`, `repeated_stage`. Поле `available` по-прежнему отражает всех подходящих для захвата, включая занятых. Правила для свободных исполнителей описаны в [матрице ролей](workflow-roles.md). Предложение ничего не записывает. `team_status` по `id` выдаёт последний план каждой попытки внутри `attempts` или `checks`, без идентификаторов сессий.

`agent_work` с `operation="take"` и `agent run` принимают `max_handoffs` (CLI `--max-handoffs`) от 1. Считаются обычные передачи после последнего завершения, включая повторный переход на тот же тип работы. `repeated_stage` отмечает этап, с которого уже передавали работу в этом цикле. При достижении лимита выбор пропускает карточку. Адресный новый захват или возобновление через запускатель отклоняются до начала новой попытки. Возврат квитанции уже открытой попытки по её ID остаётся возможным. Лимит действует на указанный вызов. Запись итогов текущей работы и обязательный процесс проверки доступны независимо от него.

#### Атомарный подбор между свободными исполнителями

По умолчанию `agent_work` с `operation="take"` сохраняет порядок по приоритету и ID. Необязательное `balanced:true` соответствует `agent work ... take --balanced` или `agent run --balanced`. Режим несовместим с явным ID, возобновлением и `any_owner:true`. Для одной сессии учитываются захваты под всеми именами. Занятая сессия получает `null`.

В одной транзакции выбора и захвата определяется старшая доступная исполнителю группа приоритета. Для обычных карточек этой группы применяется [алгоритм рекомендаций](workflow-roles.md#16-подбор-свободного-участника-и-независимая-проверка). Исключаются пропуски текущего запуска, повторяющиеся продолжения пропущенных карточек и задачи, достигшие лимита передач. Подбор использует роли и назначения точного имени вызывающего. Он меняет исходный выбор, только если другую сессию можно направить на первую задачу, а вызывающему назначить другую допустимую. Записывается один захват. Новая сессия другого агента пересчитывает выбор самостоятельно. Зарегистрированный участник может фактически бездействовать, поэтому резервирования для него нет.

`task_next`, `task_wait`, подсказки и адресный повтор `take` сохраняют прежний контракт. Сценарий `python scripts/probe_balanced.py` сравнивает оба порядка захвата и конкурентные запросы CLI и MCP.

#### Предложение подзадач

`task_create.parent` и `task create --parent N` необязательны. Карточка и связь в `work.parents` записываются под одной блокировкой. При ошибке (нет родителя, удаление или цикл) ID остаётся свободным. В представлении карточки `parent` выдаётся при наличии связи. Это то же дерево, которое редактируют в разделе «Процессы». Проверка `blocked_by` независима от него.

1. Если у занятого участника есть собственные подходящие подзадачи, а у команды есть свободная совместимая сессия без обычной работы и других рекомендаций, `team_status.queue` и `agent_sync.held` показывают на родителе `offerable_children`. Это до 16 номеров в порядке приоритета и ID. При наличии уже опубликованного набора подсказка скрыта.
2. Владелец передаёт `agent_work.action` с `operation="offer"`, `id` родителя, `attempt` и `children` из 1–16 уникальных ID. Допустимо одно требование `capability` на набор. Отзыв использует `withdraw:true` без списка и навыка. Каждый вызов заменяет набор целиком. Ошибка любого элемента отменяет всю запись. Повтор неизменного набора не пишет данные. Ответ и `held[].offered_children` показывают ещё действующие номера, пустой список в `held` опускается. Публикация не продлевает аренду.
3. Родитель должен находиться в обычной активной попытке автора без чужого назначения, нерешённых зависимостей и незакрытого вызова исполнителя. Обязательны действующие регистрация, роль, сессия и аренда. Подходит только непосредственный лист дерева в `pending`, назначенный самому автору, типа `general`, `analysis`, `design` или `development`. Исключены начатые и повторяющиеся задачи, проверка, приёмка, привязка к PR, результаты, решения и сдачи материалов. Зависимости должны быть разрешены.
4. Предложения хранятся только в родительской попытке `work.assignments`. Проверяется SHA-256 от ID родителя, хранимой карточки и книги источников с ревизией. Содержимое внешних ссылок не читается. При сохранении проекта отзываются потерявшие силу элементы, в том числе после правки и возврата прежнего текста. При чтении и захвате заново проверяются срок, попытка и регистрация. Необязательный `registration_id` записи `agents.json` отличает новую регистрацию после удаления даже при повторе явного `session_id` в ту же секунду. Старые файлы без этих полей читаются. После смены регистрации предложение нужно опубликовать заново.
5. У готовой дочерней карточки появляется `offer={agent,parent,attempt,capability?,suggested_agent?}`. Поле `available` по-прежнему относится к обычному захвату. В `agent_sync.next` и `suggestions` рекомендация помощнику содержит `action="agent_work"`, `id` подзадачи, `balanced:true`, `accept_offers:true` и `offer`. Для захвата отправляют `operation="take"` с обоими флагами **без ID**. Простое чтение, запрос совета и комментарий прав на карточку не дают.
6. Под блокировкой выбора сначала проверяется обычная работа, включая доступность под другим именем той же сессии. Для предложений используется тот же подбор, что для рекомендаций. Свободный помощник без рекомендации может первым забрать подходящую подзадачу. Применяются роль, навык, независимость, ограничения запуска и лимит передач. В `agent run` повторяемый `--capability` задаёт навыки новой регистрации. При возобновлении повторно проверяется навык исходного предложения. Флаг `--accept-offers` требует `--balanced`.
7. Право на исключение из фильтра владельца расходуется первым захватом. У подзадачи сохраняется `owner` и появляется отдельный `claimed_by`, аренда и попытка. В квитанции, активном захвате и истории `delegation` содержит `agent`, `parent`, родительский `attempt` и необязательный `capability`. После возврата обычный фильтр владельца снова действует. Старое предложение не восстанавливается. Остальные права, проверка ревизии и человеческая приёмка прежние.

#### Повторы и отсутствие новых отметок

`progress_alert={kind,count,attempt}` возвращается при наличии [одного из пяти наблюдаемых признаков](agent-context.md#как-проверить-повторы). Поле доступно в очереди и деталях `team_status`, в `agent_sync.held` текущей сессии и в `attention` с `reason="progress"`. Причина очереди остаётся прежней. Сводка проекта отдельно содержит строку внимания. На доске данные приходят в `activity[id].progress_alert`. Если реестр недоступен, доска и история сохраняют доступ к данным без вычисляемых подсказок.

Счёт идёт по записям конкретной попытки. Сравнение заметок игнорирует внешние пробелы. В обычной попытке новая ревизия Git, смена признака незаписанных изменений или набора, доступности и хешей файлов на момент заметки прерывают серию. Одно лишь новое время снимка этого не делает. В проверяемой попытке соседние одинаковые заметки не добавляются повторно. Порядок сигналов внутри попытки — три одинаковые заметки, три ошибки подряд, шесть вызовов без новой заметки. `usage` учитывается по уникальному `event_id`. Запись из ручного закрытия незавершённого резерва обрывает последовательность. Неизвестные токены и цены остаются неизвестными.

Необязательные индексы `progress` в истории попытки разделяют массивы заметок и вызовов на момент последней перемены. Для старых записей с заметками и неизвестным порядком отсчёт вызовов начинается с первой новой квитанции. Ожидание, вопрос, несогласованный материал, просьба о помощи, блокировка, потеря связи, истёкшая аренда, незакрытый вызов и ожидающий разбора ответ подавляют активный сигнал. Завершение явного ожидания, получение ответа, решение по материалам и снятие просьбы о помощи открывают новую серию. Повтор `resume` без ожидания счёт не сбрасывает.

В очереди сравниваются последовательные попытки самой карточки. Для возвратов нужны три одинаковые причины на одном этапе без промежуточных отметок. Ручное закрытие с повторным открытием разрывает серию. Для проверок нужны две последовательные пары сдачи и неуспешной проверки с совпадающими ревизией, проверкой, наблюдением и кодом выхода. Отклонение без измерения не учитывается. Ни один сигнал не доказывает отсутствие работы, не меняет состояние и не отменяет захват.

### 26.4. Наблюдаемые интервалы

Доска использует `GET /api/team?project=lab&timeline=1` с необязательными `&id=1` и `&before=4%3Ao%3A6`. Укажите границу из `next_before` предыдущего ответа. При смене фильтра начните с первой страницы. HTTP возвращает 400 для `before` без `timeline=1`, другого значения `timeline` или сочетания со `stats` либо `brief_chars`. Несуществующая граница в текущей выборке даёт 409, удалённая или отсутствующая карточка в фильтре даёт 404.

`agent team [project] --timeline [--id N] [--before КУРСОР]` или `team_status` с `timeline:true`, необязательными `id` и `before` несовместимы с режимами `brief_chars` и `stats`. Возвращаются `project`, `id` или `null`, `as_of`, `agents`, `totals`, `entries`, `omitted`, `omitted_active` и `next_before`. Каждая запись интервала содержит `id`, `agent`, `work_type`, `verified`, `attempt`, `started_at`, `until` и `state` из `active|expired|completed|handoff|resumed|released|failed|passed`. При равном времени начала сортировка идёт по ID задачи, а для одной задачи сохраняется порядок попыток. Страница содержит до 100 интервалов. Для перехода к более ранним передайте `next_before` в `before` с тем же фильтром. Значение `null` завершает обход. Число более ранних интервалов указано в `omitted`, действующих среди них в `omitted_active`. Недействительная граница вызывает ошибку, в этом случае повторите обход с начала. Итоги рассчитаны по всем найденным попыткам неудалённых задач. У связанной сдачи зеркало `from_team` не добавляет второго интервала и второго расхода. `totals.pending_calls` относится к попыткам из этой выборки, включая те, которые остались на других страницах. В [бюджете проекта](team-budget.md) `pending_calls` охватывает и удалённые карточки. Их резервы по-прежнему уменьшают доступный остаток.

В статистике и на шкале `span_seconds` измеряет промежуток от первого начала до последнего наблюдаемого конца. `gap_seconds = span_seconds - busy_seconds`. У действующей попытки конец ограничен текущим временем и сроком захвата. Если нет интервалов или `missing_time > 0`, оба новых показателя равны `null`. Явно объявленные ожидания внутри попытки показаны отдельно в `observed.clock` и могут пересекаться у разных исполнителей.

В `fully_reported` итог `cost_microusd` известен, только если у каждой попытки есть хотя бы одно событие и у каждого события указана цена. Аналогично для пары `input_tokens`, `output_tokens` требуются оба показателя у всех событий. Без событий значения равны `null`. Прежние частичные суммы и счётчики покрытия сохранены. Полнота касается переданных сведений, проверить наличие пропущенных вызовов провайдера по этим данным нельзя.

Все поля хранилища добавлены с пустыми значениями по умолчанию. При совместном доступе обновите все пишущие бинарники, старый сериализатор может удалить незнакомые поля. Примеры — в [руководстве](agent-context.md), проверка отказов — `scripts/probe_coordination.py` и `scripts/probe_continuity.py`.

## 27. Зависимости во времени, расходы и сопоставление выводов

Схема дополняет существующий `tasks.json`. Пустые поля по умолчанию позволяют читать старые проекты. На одном каталоге используйте одинаковую версию всех пишущих процессов. Смешивание со старым сериализатором может стереть историю и резервы. Ни один новый отчёт не запускает внешнюю модель.

### 27.1. Наблюдения

`work.timing.events` хранит изменения по ID задачи. Время в секундах Unix соответствует общей транзакции сохранения. Записываются статус, тип работы, блокеры, сигналы вопроса и материала, захват и явное ожидание. Ключ захвата содержит имя, начало, срок и признак проверяемого процесса с номером попытки при наличии. Продление живого захвата обновляет срок без создания события на каждый heartbeat. Тексты и сессии не копируются. Очередь по-прежнему строится из текущих задач и регистраций.

`agent_work` с операцией `wait` принимает `id`, `attempt` и `reason` из `answer|review|external|resource|resume`. Последнее значение снимает пометку. Сроки регистрации и задачи не продлеваются. Причины `wait_*` показывают слова исполнителя. Остальные состояния отражают наблюдаемые признаки. Старые данные до первого наблюдения, пропуски, противоречивые времена и циклы ограничивают полноту.

`team_status` принимает один из режимов `stats:true`, `timeline:true`, `critical_path:true`, `budget:true`, `brief_chars:N`, `risk_chars:N`. Для истории без режима и двух временных отчётов допустим `id`. В [критическом пути](critical-path.md) `path` делит весь интервал без повторного учёта параллельных ветвей. `tasks[].signals_seconds` может пересекаться. Сумма `observed_seconds + unknown_seconds` равна `elapsed_seconds`.

### 27.2. Бюджет

`work.budget` содержит `limit_microusd`, открытые `holds` и ключи подтверждённых отмен `cancelled`. Расходы выводятся из событий `usage` обычных и проверяемых попыток, включая удалённые задачи. Переход `from_team` не создаёт второго расхода. Лимит и сверка доступны локальному оператору через CLI. У MCP и HTTP только чтение отчёта и штатные действия держателя захвата.

Ключ резерва в проекте — `(id, verified, attempt, event_id)`. Операция `reserve` требует `max_microusd` от 1 до 10¹². Сверка с остатком и вставка выполняются под одной блокировкой проекта, которая снимается до внешнего вызова. Повтор ключа возвращает ошибку. При включённом лимите запись `usage` без резерва запрещена. Событие с известной ценой в той же транзакции заменяет резерв. Реальное превышение принимается целиком. При неизвестной цене новые расходы ограниченного проекта блокируются. Отмена допускается только при подтверждённом отсутствии запуска. Истечение захвата сохраняет резерв. Подробности и восстановление приведены в [правилах бюджета](team-budget.md).

`priced_calls` и `known_microusd` показывают число и сумму подтверждённых цен. При отсутствии цен нулевая сумма не означает бесплатное выполнение. `pending_calls` считает резервы без записи об исходе. Такие вызовы исключают полное покрытие токенов и цены попытки в `fully_reported`. `unknown_calls` считает события без цены, в том числе до включения лимита. `remaining_microusd` может быть `null`. Количество резервов и событий вместе не может превысить 1024 на попытку.

Оператор может передать в `agent budget … reconcile` оба абсолютных итога `--input-tokens` и `--output-tokens` вместе с `--cost-microusd`. Сумма и каждый счётчик ограничены диапазоном 0..10¹². Ключ вызова и подтверждённая цена неизменны. Допускается заполнить пропуски, а при `failed:true` также увеличить частичные показания. Пара подтверждается один раз под блокировкой проекта. Точное повторение не меняет файл. Конфликт отклоняет всю запись. Отмена через `--not-started` исключает все три числовых параметра.

Одна запись `usage` соответствует одному вызову клиента. Необязательные целые поля `provider_requests` и `classifier_requests` в `agent_work` и флаги `--provider-requests` и `--classifier-requests` в CLI задают общий счётчик и его часть для классификатора. Действует ограничение 0 ≤ classifier_requests ≤ provider_requests ≤ 10¹². Второй счётчик требует первого. Поля не влияют на стоимость, резервирование и число событий. В CLI `agent budget … reconcile` их можно дополнить вместе с ценой независимо от пары токенов. Уточнять уже записанное число запросов или передавать счётчики с `--not-started` нельзя. Правила чтения полей Qwen описаны в [спецификации бюджета](team-budget.md).

В отчётах `stats` и `timeline` у итогов, исполнителей и моделей одноимённые поля показывают известные суммы, `calls_with_provider_requests` и `calls_with_classifier_requests` — число событий с известным показателем. В `fully_reported` требуется покрытие всех событий и отсутствие неучтённых попыток в соответствующей выборке. В `entries[].observed.calls` учитываются только события исполнителя, каждый показатель доступен при полном покрытии этих событий. Нет показаний — `null`.

При первом изменении события в `usage_before_reconcile` сохраняются исходные `input_tokens`, `output_tokens`, `cost_microusd`, известные счётчики запросов и признак `pending`. Если оба счётчика токенов были известны, а оператор подтвердил только цену или запросы, `tokens_unconfirmed:true` сохраняет возможность отдельного подтверждения пары. После подтверждения флаг отсутствует. Старые снимки с полной парой остаются подтверждёнными. Если события ещё нет, закрытие резерва создаёт снимок с `pending:true` даже при наличии только цены. Такой расход разрывает серию вызовов для `progress_alert`. Позднее подтверждение обоих счётчиков сохраняет исходный снимок и позицию события. Старые расходы без снимка сохраняют прежнее поведение, поскольку по одному `failed:true` нельзя восстановить происхождение записи.

Снимок не участвует в суммировании. Агентское `usage` не может задать снимок. В действующей попытке повтор исходного события с данными, совпадающими со снимком и неизменяемыми полями вызова, не откатывает сверку. Для совместимости допустим также повтор исходных показаний с добавлением цены, если первая сверка добавила только эту цену (`price_only:true`). При одновременной сверке цены и счётчиков требуется точный исходный набор. Изменять показания в повторе нельзя. Проверки сессии и срока захвата сохраняются. Дополнительных прав MCP и HTTP нет.

### 27.3. Результаты и доказательства

Операция `usage` принимает необязательный публичный псевдоним `model` до 128 байт. Разделитель частей — `/`, каждая начинается с буквы ASCII или цифры. Допустимы также `-_.:`, последовательность `:/` запрещена. В `stats` и `timeline` массив `models` объединяет зафиксированные вызовы по модели и виду работы. В `review_pairs` входят только вердикты `passed` и `failed` по сдаче с независимой проверкой. Несколько разных успешных моделей, отсутствие псевдонима или отсутствие успешных вызовов дают `null`. Неудачные вызовы сохраняют собственные расходы. Совпадение псевдонимов не заменяет проверку независимости по участнику и сессии.

`task_conflicts` принимает `project`, `id`, необязательные `include` до 20 ID и `limit` от 1 до 50. Сопоставляются записи карточки и прямые закреплённые источники. В каждой паре доступны обе цитаты с происхождением, `revision_match` и причина. Проверяйте `warnings`, `truncated`, `limitations` и исходные записи. Ограничения и типы сравнений приведены в [описании поиска расхождений](conflicts.md). Никакого автоматического исполнения, возврата или принятия по цитате нет.

## 28. Персональная сводка и принадлежность захвата

Вызов MCP `agent_sync` принимает `{"project":"lab","agent":"dev","session":"d1","limit":3}`. В CLI используйте `taskcraft-cli agent sync lab --agent dev --session d1 --limit 3`. Для локальной регистрации вместо `--session d1` укажите `--local`. Истёкшая регистрация или несовпадение сессии приводят к ошибке. Поля `ack`, `wait_ms` и `action` недопустимы.

| Поле ответа | Содержание |
|---|---|
| `project`, `agent`, `as_of`, `state`, `last_seen_at`, `expires_at` | Имя проекта и агента, время расчёта и состояние регистрации без идентификатора сессии |
| `held` | Свои действующие захваты с привязкой `current`. В строке есть `id`, `attempt`, `lease_until`, `verified` и краткая `subject` до 120 символов. Возможны `progress_alert`, `delegation`, `offerable_children` или `offered_children` с полным `offered_child_count`. Вложенные списки номеров также ограничены `limit` |
| `next`, `suggestions` | Личное предложение или `null` и список командных предложений с именем `agent`. Действия описаны в [матрице ролей](workflow-roles.md) |
| `inbox` | Проекция адресной почты из §26 без подтверждения, включая `items`, `unread`, `unread_tasks` и `unavailable` |
| `attention` | Строки с `id`, `work_type` и `reason`. Готовое тестирование отмечается `testing`, запрос помощи — `help` с `help_role` и `recipient`, ожидание — `wait`, сигнал повторов — `progress` с `progress_alert`. При совмещении у помощи приоритет, `wait_reason` сохраняется. Прочие готовые и обычные рабочие задачи пропускаются. Для остальных строк сохраняется причина очереди. У `dependencies` есть список нерешённых ID `blockers` и их полное число `blocker_count` |
| `counts` | `queue` по исходным причинам, `registrations` по состояниям, `busy`, `waiting_plans` и `idle` по уникальным активным сессиям. Полные размеры `held`, `attention`, `suggestions`, `unavailable` до ограничения выдачи |

`limit` ограничивает каждый список отдельно, включая `blockers` каждой строки. Допустимы 1–50, по умолчанию 3. Срез хотя бы одного списка даёт `truncated:true`. Недоступные обсуждения дают `partial:true` независимо от среза. Остальные сообщения доступны. Чтение не меняет данные на диске, не продлевает сроки и не гарантирует атомарности между файлами. Для полной очереди запросите `team_status`, для подтверждения обработанных сообщений — `agent_inbox`.

В обычной очереди `team_status` у захвата отдельно показаны `lease_expired` и `session_binding`. У обычной и проверяемой попытки `current` означает совпадение с действующей регистрацией, `expired` — совпадение с истёкшей, `replaced` — другую сессию того же имени, `missing` — отсутствие регистрации, `unbound` — отсутствие соответствующей открытой попытки. До окончания захвата старая и замещающая сессии исключаются из свободных. Это ограничение рекомендаций не сужает `available`.

После окончания захвата с незакрытым `runner_call` исходная сессия всё ещё занята для рекомендаций и `take --balanced`. Другая сессия под тем же именем не наследует её занятость. Активная регистрация исходной сессии входит в `counts.busy`. Просроченный захват виден в `attention` и исключён из `held`. Прав на запись по истёкшей попытке это не даёт.

В `agents.json` регистрация ожидающего процесса `agent run --plan` может содержать `plan_wait={reason,task_id,since}`. Допустимы `dependencies`, `busy` и `idle`. Номер указывает на пример задачи, `since` — начало ожидания с этой причиной и номером в UTC. Это наблюдение по последней выдаче. Оно не даёт прав, не создаёт попыток и не продлевает захват или регистрацию. Запись происходит при переходе в ожидание или изменении пары. Неизменные опросы не пишут на диск. Штатный heartbeat восстанавливает поле с прежней меткой после записи старым клиентом. Чтение пропускает незнакомый формат этого необязательного поля.

В `team_status.agents[]` и персональном `agent_sync.plan_wait` наблюдение видимо только для активной регистрации без занятости. Сначала считаются сессии `busy`, затем `waiting_plans`, затем оставшиеся `idle`. Все псевдонимы сессии исключаются из рекомендаций на время ожидания. Проверка выдачи по плану остаётся независимой от рекомендаций. При выдаче отметка очищается под блокировкой до записи задания. При сбое между записями может пропасть только подсказка. Завершение регистрации и явное возобновление работы снимают отметку.

Встроенный исполнитель сверяет `registration_id` с исходным поколением регистрации при опросе, выдаче, продлении и снятии с регистрации. Новые управляемые попытки в `work.assignments` сохраняют `runner_registration_id` для проверки записи, резервирования и прав инструментов. Повторное использование того же `session_id` после снятия регистрации даёт `session_binding=replaced`. Явное возобновление с локальным подтверждением создаёт новую попытку. Для старых записей и ручных захватов без этой привязки действуют прежние проверки сессии и попытки. Идентификатор поколения не включается в представление попытки на доске.

### Проверка персональной сводки

После сборки release запустите `python scripts/probe_sync.py`. Три независимых MCP-процесса работают во временном проекте. Сценарий проверяет три разных совета, замену регистрации, сохранность кириллицы в заголовках и сообщениях, повторное чтение после перезапуска и явное подтверждение. Отдельно проверяется срез четырёх нерешённых зависимостей до трёх ID с сохранением `blocker_count:4`.

Для замера используются 12 задач, три регистрации, два захвата, три адресных сообщения получателю и одно другому участнику. В двух прогонах release получились одинаковые размеры полных строк ответов JSON-RPC в UTF-8 с переводом строки.

| Чтение | Вызовов | Байт в ответах |
|---|---:|---:|
| `team_status` и `agent_inbox` | 2 | 10 696 |
| `agent_sync` | 1 | 3 278 |

Запросы, инициализация и подтверждение исключены. В обоих случаях получатель видит те же три сообщения. Сводка опускает подробности полной очереди. Замер характеризует объём ответа на конкретных данных, без оценки задержек или стоимости модели.

## 29. Профиль MCP и отчёт исполнителя

### 29.1. Границы одного процесса

Обычный `taskcraft-cli mcp` сохраняет все 35 инструментов. Для модели `agent run` запускает этот же бинарник с пятью параметрами. Пример для первой попытки исполнителя `dev` приведён ниже.

```sh
taskcraft-cli mcp --runner-project lab --runner-task 1 --runner-agent dev --runner-role developer --runner-attempt 1
```

Допускается полный набор параметров или отсутствие всех пяти. ID задачи и номер попытки положительны. Роль должна входить в список ролей регистрации. `--dry-run` может показать нули как обозначение ещё не выданных номеров. Исполнение такой команды MCP отклоняется. Для каждого вызова модели передаётся номер захвата TaskCraft из квитанции, в том числе после `resume`. Переход на запасную модель внутри захвата этот номер не меняет. Секрет сессии не передаётся в параметрах профиля.

Параметр Qwen Code `--mcp-config` указывает на `mcp.json` во временном каталоге вызова. Обёртки, заданные через `--qwen-bin`, должны поддерживать эту форму аргумента. При штатном выходе каталог удаляется. Имена проектов со специальными символами остаются внутри JSON и не интерпретируются командной оболочкой.

| Операция | Ограничение |
|---|---|
| `tools/list`, поиск инструмента, `tools/call` | Общий разрешённый набор. Прямой вызов инструмента за его пределами отклоняется. |
| `project_get`, `task_get`, `task_list`, `task_search`, `task_context`, `task_plan_review`, `task_review_packet`, `task_conflicts`, `task_comments_read`, `journal_read`, `team_status` | Только указанный `project`. Можно читать смежные карточки этого проекта. |
| `runner_inbox` | Только для текущей попытки выданного исполнителя. Аргументы `project`, необязательные `limit` от 1 до 50 (по умолчанию 3) и `requests_after`. Чтение непрочитанного и открытых запросов без сдвига курсора. |
| `task_comment_add` | Обязательны совпадения `project`, `id`, `author` и `role` с выданным профилем. |

При записи под блокировкой проекта проверяются актуальная регистрация, разрешённая для работы роль, совпадение сессии с последней открытой обычной попыткой, номер попытки, исполнитель, состояние карточки и срок захвата. Даже повтор по `client_message_id` сначала проходит эту проверку. Применяются прежние правила `recipient`, `reply_to` и `max_reply_depth`. Отказ не добавляет комментария. Одиннадцать инструментов общего чтения проекта остаются доступными без действующего захвата. Для `runner_inbox` требуется активная попытка. В ограниченном профиле всего 13 инструментов. Ограничение действует только в этом процессе MCP. Параметры профиля публичны. Доступ к файлам, оболочке и другим клиентам контролируется отдельно.

### 29.2. Итог запуска

Для каждого запуска `agent run` переводит `providers.<id>.timeout_s` (целое положительное число секунд, по умолчанию 300) в миллисекунды и задаёт в окружении дочернего процесса `QWEN_CODE_API_TIMEOUT_MS` и `QWEN_STREAM_IDLE_TIMEOUT_MS`. [Qwen Code](https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/) раздельно ограничивает ожидание ответа API и паузы между порциями данных потока. Значение ограничено сверху 2 147 483 647 мс по [правилам таймеров Node.js](https://nodejs.org/api/timers.html). При смене провайдера применяются его настройки. Общий предел `max_wall_time` для процесса, бюджет и продление захвата действуют независимо.

`agent run --strict-report` принимает в единственном итоговом сообщении Qwen верхнего уровня типа `result` объект `structured_result`. При отсутствии этого поля или `null` допускается строка `result` ровно с одним JSON-объектом, при желании внутри одной ограды Markdown с меткой `json`. Некорректный непустой `structured_result` нельзя заменить текстовой версией. Если обе формы содержат отчёты с разными вердиктами, сдача отклоняется. Требуются `outcome` из `done|blocked|failed` и непустая строка `summary`. Необязательные `checks` и `risks` принимают массивы строк или объектов. Объекты сохраняются в виде текста. Данные отчёта не исполняются.

```json
{"outcome":"done","summary":"Проверил округление","checks":["Тест для 0,5 прошёл"],"risks":[]}
```

По умолчанию обычное завершение по-прежнему допускает свободный текст. Для `--handoff-to` и `--verify-output` нужен распознанный отчёт, в совместимом режиме он может находиться внутри пояснения. Некорректный или оборванный внешний объект с ключом `"outcome"` не позволяет завершить задачу по вложенному примеру. Ошибка формата ответа даёт `attempt_finished.outcome="protocol_error"` и `task_released.reason="protocol_error"` со стандартным `diagnostic` без копии ответа. Выполненный вызов учитывается как неудачный, заявленные токены и цена сохраняются. Автоматического перехода на запасную модель при ошибке отчёта нет. Ошибка клиента или провайдера обрабатывается по политике `fallback_on`. Неизвестная цена остаётся неизвестной.

После `run_started` штатные пути выхода, включая отказ регистрации или возобновления, пишут `run_finished` в JSONL запуска. Прерванный процесс либо ошибка записи могут оставить журнал неполным. Для восстановления проверяйте текущую карточку и регистрацию.

При `attempt_finished.outcome="error"` поле `started` указывает, удалось ли создать дочерний процесс. Только прямой отказ ОС при создании процесса даёт `false`. В этом случае запускатель отменяет собственный резерв по ключу `(id, false, attempt, event_id)`, если резерв запрошен, и пропускает запись `Usage`. Уже учтённый вызов отменить нельзя. Класс ошибки `transport` и политика запасных моделей сохраняются. После успешного создания процесса любая неопределённость стоимости сохраняется до сверки. Отсутствие `started` в прежних журналах не доказывает отказ ОС.

Служебный комментарий запускателя записывается отдельно от операции над назначением. Если комментарий записать не удалось, в stderr выводится предупреждение, а в журнал попадает `comment_failed` с `task_id` и `action` без текста комментария и ошибки хранилища. Значения `action` включают `task_completed`, `task_handed_off`, `fallback`, `blocked`, `failed`, `protocol_error`, `runner_error` и `model_error`. Повторной отправки нет. Продолжают действовать исходные правила возврата, передачи, продления, смены модели и снятия регистрации. Ошибки записи самого результата, резерва или расхода по-прежнему возвращаются вызывающей стороне.

| Поля `run_finished` | Значение |
|---|---|
| `completed`, `handed_off`, `released` | Число задач, завершённых, переданных (включая сдачу на проверку) и освобождённых без сдачи. Запасные модели не увеличивают количество задач. |
| `blocked`, `failed`, `protocol_errors` | Подмножества `released` по вердиктам модели и ошибкам отчёта. Остальные возвраты возможны, например при исчерпании цепочки моделей. |
| `reports_pending` | Подмножество `released`. Найден цельный ответ после обрыва. Карточка переходит в `blocked` до решения менеджера и явной смены статуса. |
| `strict_report`, `loop_ok`, `ok` | Режим проверки, успех исполнения цикла и итоговый успех команды. `ok = loop_ok && reports_pending == 0 && (!strict_report || released == 0)`. |

В строгом режиме любой возврат даёт ненулевой код после штатной очистки. Пустая очередь и успешная передача сами по себе ошибками не считаются. В цикле обработанная карточка повторно не подхватывается. Возобновление использует существующую локальную регистрацию и сохраняет её. В обычном запуске сбой сохранения локальной регистрации до захвата снимает только вновь созданную регистрацию.

Для проверки выполните `python scripts/probe_runner.py` после сборки release. [Разбор эксперимента](flash-research.md) содержит замеры и границы применимости.

### 29.3. Продление после возобновления и при смене модели

`agent run --resume-attempt N` продолжает обычную работу в новой попытке. До смены номера попытки проверяются те же диапазоны, что и для нового захвата. Допустимы `--lease-ttl` от 60 до 86 400 секунд и `--registration-ttl` от 1 до 86 400 секунд. При неверных параметрах карточка и регистрация остаются без изменений.

Хранилище берёт длительность захвата из прежнего назначения и обновляет существующую регистрацию. Параметры перезапуска не заменяют эти сроки. Для новой работы период равен трети меньшего из двух заданных TTL. При возобновлении он дополнительно ограничен третью меньшего из оставшихся интервалов до `registration_expires_at` и `lease_until`. Если по этим полям нельзя определить положительный интервал, модель не запускается.

Один фоновый поток обслуживает всю попытку TaskCraft, включая подготовку запуска, учёт расхода и переходы по `fallback_on`. Каждое продление проверяет регистрацию и отдельно выполняет `agent_work` с операцией `renew` для прежнего номера попытки. Результаты обеих операций попадают в `heartbeat` как `agent_ok` и `task_ok`. Перед завершением, передачей, сдачей на проверку или возвратом карточки поток останавливается. При ошибке выхода он также завершается. У каждой модели остаётся собственный резерв.

Сбой продления сам по себе не останавливает дочерний процесс. Позднюю запись отклоняет хранилище по действующим правилам сессии, попытки и захвата. Проверка `python scripts/probe_runner.py --real-expiry` пересекает настоящий срок в 60 секунд с двумя локальными имитаторами моделей и конкурирующим клиентом MCP. [Результаты до и после](ergo-research.md).

### 29.4. Повторное открытие зависимостей и восстановление ответа

При каждом `reserve` после проверки полномочий и до изменения бюджета под блокировкой проверяются зависимости. Это относится к обычной и проверяемой попыткам через CLI и MCP, а также к допуску нового запуска `agent run`, включая запасную модель и проекты без лимита. При открытом препятствии возвращается `task dependencies have reopened`. Ранее начатые обращения по-прежнему можно учесть через `usage` и сверить через `agent budget reconcile`. Изменение зависимости не прерывает уже идущий процесс.

Если `done` получен и расход записан, но `finish`, `handoff` или `submit` отклонены с ошибкой правил workflow, запускатель пробует один `checkpoint` с префиксом `Unaccepted model report` и содержимым подготовленного ответа. Применяются исходные ограничения регистрации, роли, сессии, захвата и попытки. При успехе отметка продлевает захват по обычным правилам. Она не устанавливает `result`, не создаёт кандидата и не завершает работу. Для записи этого черновика не нужен повторный снимок Git. Поле `evidence` сохраняет прежнее значение. При ошибке ввода-вывода с неопределённым исходом записи дополнительная операция не выполняется.

Запуск возвращает исходную ошибку. События `report_checkpointed` и `report_checkpoint_failed` содержат `task_id` и `work_attempt` без текста ответа. Описание восстановления есть в [руководстве исполнителя](agent-context.md#сохранённый-ответ-при-отказе-в-сдаче). Форма проектов и команд не изменилась.

### 29.5. Привязка исполнителя при `--verify-output`

При запуске разработчика TaskCraft сохраняет в памяти локальную привязку из `project bind`. Корень рабочей копии должен совпадать с каноническим путём `--workdir`. Проверка охватывает каталог и упорядоченный перечень настроенных артефактов. При новом захвате, перед каждым запуском клиента и при `submit` текущая привязка должна совпасть с исходной. Изменять код и создавать коммиты в исходной рабочей копии можно. Снимок сдачи читается по исходной привязке. Сдача по-прежнему требует чистого каталога.

При несовпадении возвращается `checkout binding changed during verified work`. Для ошибки чтения файла привязки используется `cannot read local checkout binding` без локального пути. Если модель уже вернула результат и учёт завершён, применяется §29.4. Второй каталог не служит доказательством работы в первом. Локальная привязка не добавляется в данные карточки, журнал или схему MCP. Сопоставление в точках проверки не защищает от временных изменений с восстановлением между ними.

Ручная операция `agent work submit` и её аналог в MCP требуют свежего снимка из привязанной рабочей копии при каждой сдаче. Ранее сохранённый `checkpoint` не заменяет отсутствующую привязку. Отказ сохраняет состояние попытки. Восстановив привязку и убедившись в правильности файлов, исполнитель с действующими полномочиями может повторить сдачу.

### 29.6. Просмотр и восстановление после обрыва клиента

В режиме `agent run --stream-recovery` Qwen получает `--output-format stream-json`. По умолчанию сохраняется `json`. Сообщения с непустой ссылкой `parent_tool_use_id` принадлежат дочерней работе и не завершают задание. Для штатной сдачи нужен один `result` в конце последовательности верхнего уровня. Даже при ненулевом коде выхода его вердикт имеет силу. Два корневых итога дают `protocol_error` без выбора цены. Если корневой итог один, а за ним пришло другое корневое сообщение, цена единственного итога остаётся в учёте. Текст ошибок клиента, произвольные поля и строки из `usage` в журнал запуска не переносятся.

| Источник `report_recovery.source` | Условие |
|---|---|
| `interrupted_json` | В полном массиве нет итогового сообщения, но есть заключительный `assistant` с отчётом. Допускается также обрыв сразу после законченного `assistant` или `result` перед последней `]`. |
| `interrupted_stream` | Последняя полная корневая строка потока — `assistant` с одним текстовым блоком. Финального `result` нет. |
| `adapter` | Отдельный ответ из временного файла `TASKCRAFT_REPORT_PATH`, доступного обёртке при `--stream-recovery`. Используется при отсутствии готового ответа, в том числе при ошибке клиента или пустом содержимом `result`. Попытка читает только исходный открытый файл. |
| `operator_file` | Явный импорт локальным менеджером через `--from-file`. Соответствие запроса файлу проверяет оператор. Идентификатор `runner-N` и признак `failed` сами по себе не доказывают обрыв. |
| `recovered_stream` | После остановки родителя найден нормализованный полный отчёт из последнего подходящего корневого `assistant` или `result`. |
| `recovered_adapter` | После остановки родителя найден отчёт в исходном файле адаптера. Известного противоречащего вердикта в потоке нет. |

Восстанавливается только цельный объект `done` с непустой сводкой. Нормализованный отчёт и входные файлы ограничены 64 КиБ каждый. Полный вердикт `blocked` или `failed`, успешная сдача и конфликт итогов имеют приоритет над файлом адаптера. Старые реплики, вложенные примеры, рассуждения и фрагменты текста не достраиваются. Повреждённая строка потока останавливает автоматический выбор отчёта и запасной модели.

Автоматическое сохранение под блокировкой проекта проверяет текущую обычную попытку, сессию, регистрацию, роль и срок захвата. В одной записи `tasks.json` учитывается вызов с `failed=true`, к назначению добавляется необязательное `report_recovery`, попытка закрывается как `released`, захват снимается, карточка получает статус `blocked`. Старые записи без нового поля читаются как прежде. В журнале `attempt_finished.outcome = interrupted` и `task_released.reason = report_pending` с номерами рабочей попытки и вызова. Цикл останавливается с ненулевым кодом, в том числе без `--strict-report`. Другой процесс не может забрать карточку или изменить защищённые поля до решения.

`agent recover-report PROJECT --manager M --id ID --attempt A --event-id runner-N` выполняет только просмотр. Нужен активный локальный менеджер с иным именем и сессией. Проверяется последняя освобождённая обычная попытка того же типа, без захвата и workflow, и её последний сбойный вызов. Исключение составляют `recovered_stream` и `recovered_adapter`, когда расход уже записан с признаком успеха перед остановкой родителя. Для файла оператора допускается также карточка в `pending`. Просмотр с `--from-file FILE` и подтверждение с тем же файлом не заменяют уже захваченный отчёт.

`--confirm SHA256` сохраняет черновик в истории. `--discard SHA256` удаляет текст автоматически найденного отчёта. Хеш связывает нормализованный ответ с его источником, проектом, карточкой, попыткой, событием расхода, исполнителем и регистрацией менеджера. Изменение карточки или сверка расходов между просмотром и записью требуют нового просмотра. Повтор того же решения идемпотентен. Противоположное решение отклоняется. В записи остаются менеджер, время, хеш и выбор. Статус, приёмка, результат, проверка Git и бюджет при этом не меняются.

`agent team` и MCP `team_status` возвращают метаданные в `queue[].report_recovery`, с `id` — в `attempts[].report_recovery`. Состояния — `pending`, `confirmed`, `discarded`. Только после подтверждения подробная история раскрывает `report`, а `task_context` получает черновик как недоверенный материал. Текст до решения хранится в файле проекта, доступ к нему и копиям ограничивает ОС. Решений через HTTP или MCP нет. [Действия менеджера](agent-context.md#восстановление-ответа-после-обрыва-клиента) и проверка `python scripts/probe_report_recovery.py`.

### 29.7. Остановка самого процесса TaskCraft

В режиме `--stream-recovery` до запуска клиента создаётся локальный каталог одного вызова в области данных проекта. TaskCraft открывает и блокирует файл владельца, создаёт пустой файл адаптера и вторую жёсткую ссылку на него. Если это невозможно, запуск и резервирование отменяются. В одной записи `tasks.json` фиксируются резерв и необязательное поле `runner_call` текущего обычного назначения с `event_id`, псевдонимом модели и случайным `nonce`. Старым данным это поле не требуется.

Адрес каталога вычисляется из области проекта и хеша идентификаторов карточки, попытки, исполнителя, сессии и вызова. Проект не задаёт локальные пути. До передачи промпта фиксируется запуск клиента. Поток читается по мере поступления. Локальная запись содержит привязку, отметку старта и последний допустимый отчёт либо признак запрета на его восстановление. В неё не копируются история чата, результаты инструментов и ключи. Повторное чтение файла адаптера идёт по сохранённой ссылке, даже если клиент заменил имя файла. Данные адаптера и отчёта остаются недоверенными.

Блокировка файла действует до сохранения расхода и результата. Запись результата, передача, сдача на независимую проверку или сохранение отклонённой сдачи в контрольную точку снимают `runner_call` в той же операции. При неудачном вызове отметка снимается вместе с записью расхода. Если ОС отказала в создании процесса, отметка и резерв снимаются вместе. Сбой между шагами не разрешает повторный захват. При нормальном завершении служебные файлы удаляются.

`agent recover-runs PROJECT [--id ID]` не вызывает модель. Та же проверка выполняется перед регистрацией и получением работы в `agent run`, кроме `--dry-run`. При `--task ID` проверяется только указанная карточка. Под блокировкой проекта проверяются текущее назначение и доступность исключительной блокировки файла без ожидания. Работающий родитель сохраняет права. Если он остановлен и обнаружен связанный с вызовом отчёт, одна запись добавляет `report_recovery`, снимает захват и переводит карточку в `blocked`. Повторный скан пропускает обработанный вызов. Конец попытки ограничен сроком захвата. Уже учтённые суммы, токены и успешность вызова сохраняются. При известном запуске без записанного расхода учитывается один сбой с неизвестными показателями.

В ответе возвращается массив `{id, attempt, event_id, state}`. Состояния и явное снятие защиты через `--abandon-by` описаны в [инструкции оператора](agent-context.md#если-остановился-сам-taskcraft). Без полного отчёта защита остаётся после истечения захвата. Для ручной остановки нужны точная попытка, событие и отдельный активный локальный менеджер. Карточка остаётся в `blocked`, в попытке сохраняется запись о решении. Блокировка на другой машине недоступна для проверки. До ручного разрешения нужно проверить исходную машину. [Сверка расходов](team-budget.md) выполняется независимо.

Сведения `runner_call` в очереди, истории, `agent_sync.held` и `agent_sync.attention` ограничены идентификатором вызова и моделью. При ожидании решения `attention` включает `attempt` и `report_recovery` без текста. `agent resume` показывает `can_resume=false` для незакрытого вызова. Контракт проверяет `python scripts/probe_runner_crash.py --real-expiry`.

## 30. Условия запуска и записи независимой проверки

В `task run-check` перед запуском команды проверяются действующие захват, регистрация, роль, номер попытки, зависимости, стадия тестирования и ревизия кандидата. Задача и её зависимости читаются из одной версии `tasks.json`. Проверка выполняется без удержания блокировки проекта. При записи результата хранилище повторно проверяет допуск под блокировкой. Заново открытая зависимость препятствует запуску, если видна на первом чтении, и записи, если остаётся открытой на втором.

| Состояние при сдаче | Состояние при проверке | Условие записи |
|---|---|---|
| Сохранён снимок Git | Есть привязка | Чистый каталог, совпадают ревизия и снимки настроенных файлов |
| Сохранён снимок Git | Нет привязки | Отказ до восстановления привязки |
| Внешняя сдача без снимка | Есть привязка | Чистый каталог, полный хеш совпадает с ревизией кандидата |
| Внешняя сдача без снимка | Нет привязки | Совпадает внешний идентификатор ревизии. Состояние Git не подтверждено |

Для локальной команды путь запуска и исходный снимок получаются из одной привязки. До записи проверяются сохранность привязки, каталог, ревизия, чистота и содержимое настроенных файлов по правилам `Snapshot::matches`. Каталог хранится в памяти процесса. Сопоставляются два наблюдения. Изменения с полным восстановлением между ними могут остаться незамеченными. При расхождении отчёт отклоняется без завершения попытки.

При обычном `task workflow start` внешний `task_workflow verify` по-прежнему допустим для независимого тестировщика. У него `captured_by_cli=false`. После `agent work submit` обязательна команда `run-check`. Оба варианта сохраняют раздельную человеческую приёмку. Схема хранения и параметры клиентов не изменились. Автономная проверка — `python scripts/probe_continuity.py`.

## 31. Длительная работа и восстановление

Все изменения аддитивны. Клиенты без новых аргументов могут читать старые проекты. Перед записью новых полей в общем каталоге обновите все пишущие процессы. Старый сериализатор при перезаписи может потерять неизвестные поля.

- В `agent_work` действие `checkpoint` сохраняет прежнюю заметку и необязательные структурированные поля текущей попытки. Повтор с тем же `client_checkpoint_id` и содержанием не добавляет запись и не продлевает сроки. При наличии привязки запись со структурированными полями сохраняет `checkout.revision` и `checkout.clean_digest`. Для чистой копии это SHA-256 сериализованной тройки из ревизии, описаний артефактов и отсутствующих файлов. Предпросмотр `agent resume` отдельно сравнивает `checkpoint_origin` с текущим снимком. См. [поля, лимиты и восстановление](structured-checkpoints.md).
- У попыток проверяемого процесса внутри хранилища сохраняется необязательная длина аренды `ttl` в секундах. Новая текстовая контрольная точка, явное продление и `resume` применяют эту длину. Точный повтор последней заметки не продлевает аренду. Старые попытки используют 600 секунд и сохраняют более поздний срок.
- В `comments/<id>.json` добавляется только необязательный маркер `exchange`. Для него требуются адресат и уникальный ключ повтора. Параметр `session` используется только для проверки. Порядок доставки, отдельное перелистывание `requests` и ошибки приведены в [контракте запросов](peer-requests.md).
- `task_review_packet(project,id,max_chars?)` возвращает `project,id,ids,text,chars,truncated,warnings,trusted`. Лимит текста от 500 до 24 000 символов, по умолчанию 6000. `trusted=false`. Чтение не вызывает изменения состояния. [Пакет](review-packet.md) доступен в обоих профилях MCP. [Доска](board-shift.md) читает его через `GET /api/review-packet?project=lab&id=7`.
- `team_status(timeline=true)` показывает `entries[].observed`. Новые отметки прогресса и длительности локальной проверки могут отсутствовать в старых данных. Правила неизвестных значений и пересечения интервалов описаны в [наблюдениях](observed-progress.md).
- [Список разрешённых ID](agent-plan.md) действует только в запущенном процессе. Фильтр применяется при выдаче под блокировкой, включая подбор по нагрузке и предложения. Повторный запуск учитывает актуальный статус, активную попытку и открытые резервы. Текущее ожидание видно в регистрации и составе команды. Переходы и причина остановки отражаются в журнале запуска. Отдельного хранилища очереди нет.

## 32. Наблюдение за PR в справках

Доска настраивает наблюдение через `POST /api/tasks/2/pr-watch?project=lab`. Поля первой связи лежат в `pr_watch` на прежних местах. Остальные связи хранятся в необязательном массиве `pr_watch.additional`. Каждый элемент описывает отдельный PR без вложенных списков. Старую запись без `relation` читаем как `required`. Перед добавлением нескольких связей обновите все процессы записи в общий каталог. Старые версии могут потерять незнакомые поля при сохранении.

| Действие | Поля и результат |
|---|---|
| `schedule` | `url`, `minutes` от 1 до 10 080, необязательная `relation`. Без `version` создаёт только первую запись на пустой карточке. С `version` обновляет только выбранную связь и сохраняет тип связи, если он пропущен. |
| `add` | `url`, `minutes`, необязательная `relation` со значением `required` по умолчанию. Добавляет отдельную связь. |
| `stop` | `version`. Останавливает проверку выбранного PR с сохранением истории. |
| `remove` | `version`. Удаляет эту связь с её историей. После удаления первой записи следующая занимает её место со своей версией. После удаления последней поле отсутствует или пусто. |

У каждого PR своя `version`. Изменение настройки и остановка вручную меняют версию. Устаревшая версия и повтор одного PR дают HTTP 409. Сопоставление учитывает организацию и репозиторий без учёта регистра и числовой номер PR. Внешнее чтение происходит вне блокировки. При записи под блокировкой сверяются версия и ключ захвата. Процесс `ui` запускает локальный `gh pr view`. При смене URL или возобновлении остановленного наблюдения начинается новый отсчёт. История событий с их URL остаётся в карточке. Изменение интервала действующего наблюдения сохраняет состояние и последнюю ошибку.

Счётчик слитых включает только связи `required` с прочитанным состоянием `MERGED`. Связи `related` видны отдельно. `status.head` хранит полный идентификатор коммита, когда он получен от GitHub. `baseline` задаёт число старых событий до последнего перезапуска этой связи. `checked_at` хранит время последней попытки в секундах Unix, включая неудачную. При ошибке `status` может относиться к более раннему успешному чтению. `next_at=null` означает остановку опроса. Остановка возможна вручную, при закрытии задачи и при состоянии PR `CLOSED` или `MERGED`. Смена статуса PR не меняет этап работы, отчёт проверки или `human_accepted`.

Обычная справка `task_context` без фокуса для данной карточки, `task_review_packet` и `team_status(brief_chars=…)` читают снимок из того же файла задач. В пределах бюджета текста они показывают счётчики, до четырёх наблюдений с приоритетом проблемных обязательных PR, номер PR, первые десять символов известной ревизии, признак остановки, состояние, черновик, решение ревью, агрегат CI и время попытки в UTC, когда эти значения известны. При ошибке строка сообщает о сбое без прежних статусов. При пропуске срока опроса видна подсказка об обновлении. В строку попадают только известные коды. Адрес, текст ошибки, внутренний ключ захвата опроса и история остаются за пределами этой строки. Полный снимок доступен через `task_get`. Сетевых запросов, записи и запуска `gh` при чтении справок нет. Проверки есть в `scripts/probe_review_packet.py` и `scripts/probe_pr_links.py --real-interval`.

## 33. Общая очередь решений

`GET /api/decisions` сохраняет поля `open` (открытые вопросы с проектом и заголовком карточки) и `unavailable` (имена проектов, для которых не удалось прочитать задачи). Только значение `materials=1` добавляет массив `materials`. Каждая строка содержит `project`, `task`, `subject`, `version`, `author` и `at` в секундах Unix. Текст сдачи и файлы остаются в исходном проекте.

Для каждого проекта сервер читает один снимок задач и применяет те же условия отбора, что и `GET /api/tasks?project=demo&attention=1`. В выборку входит только последняя версия без решения. После возврата или принятия предыдущие версии не всплывают. Вопросы и материалы отсортированы от старых к новым внутри каждого массива. Между проектами нет общей транзакции. Клиент группирует строки по паре `(project, task)`. Ошибка чтения одного проекта не мешает вернуть данные других.

Общая очередь доступна через локальный HTTP доски. Контракты CLI и MCP не меняются. Запись ответа или решения о конкретной версии по-прежнему идёт через `POST /api/processes?project=demo` исходного проекта с проверками хранилища. Чтение очереди ничего не подтверждает. Проверка `python scripts/probe_decisions.py` сверяет результат с отдельными проектами.

## 34. Черновик рисков проекта

`agent team lab --risks [--since N] [--max-chars 6000] [--json]`, MCP `team_status` с `risk_chars` и HTTP `GET /api/team?project=lab&risk_chars=6000` читают одни и те же данные задач и регистраций. Диапазон текста от 500 до 24 000 символов. Режим исключает `id`, `before` и другие представления команды. Необязательное `risk_since` (CLI `--since`) задаёт нижнюю границу интервала в секундах Unix, от нуля до текущего времени включительно. Параметр допустим только для этого режима.

- `as_of` и `since` задают время чтения и начало сравнения. Для активного состояния время наблюдения общее. `items[].at`, когда известно, хранит время постановки вопроса, передачи версии, попытки чтения PR или события. Время правки задачи не используется как начало ожидания.
- `counts.affected` считает уникальные неудалённые задачи с текущими признаками. `blockers`, `decisions`, `pulls`, `support` и `changes` внутри `counts` считают пункты соответствующих разделов до ограничения объёма. `counts.budget_blocked` отражает блокировку из `team_status(budget:true)` на уровне проекта. Стоимость без данных остаётся неизвестной. Дополнительный сигнал бюджета не приписывается отдельной карточке.
- `text` содержит черновик Markdown, `chars` его длину, `items` выведенные пункты в том же порядке, `ids` номера карточек без повторов. У пункта есть `id`, `group`, `kind`, `detail` и `source`. Ссылки `task_get` и `team_status` относятся к выбранной карточке или её строке очереди, `work.*` указывает на поля общего файла задач. Для нескольких PR проверяйте также актуальный адрес связи. Индекс может измениться после удаления.
- Лимит применяется к тексту, не к размеру JSON. Пункты выдаются целиком по очереди из разделов, текущие задачи в порядке приоритета и номера, изменения от свежих к старым. `omitted` показывает число не вошедших пунктов. `truncated` отмечает пропуски или сокращение заголовка. Имена и списки зависимостей в описаниях изначально краткие. `trusted:false` напоминает проверять пользовательские данные.
- При сравнении для задачи берётся последнее изменение статуса, вида работы, зависимостей, наличия открытых вопросов или материалов из `work.timing.events`. Первая запись без предшественника ничего не доказывает. У каждого обязательного PR отдельно берётся последнее изменение за текущий период наблюдения. Задержка опроса отмечается через минуту после планового времени. Удалённые задачи не включаются. События, по которым нет истории, не восстанавливаются по косвенным признакам.

Чтение не запускает внешние команды и не пишет в хранилище. Проверки `scripts/probe_risks.py` и `scripts/probe_pr_links.py --real-interval` работают с временными данными.

## 35. Workspace

### 35.1. Основной проект и выбор каталога

`.taskcraft-workspace.json` в корне данных содержит только `{"primary":"shop"}`. Отсутствие файла означает отсутствие предпочтения. Задачи, сообщения, связи, аренды и регистрации остаются в своих проектах. Файл настроек, его резервные копии и каталог `.taskcraft-workspace.lock` не публикуются.

| Условие | Выбор данных |
| --- | --- |
| Задан `--data-dir` или `TASKCRAFT_DATA_DIR` | Флаг имеет приоритет. Обхода предков нет. Для команды без проекта проверяется основной проект, затем совпадение с именем текущего каталога. |
| Запуск внутри Git без явного корня | По пути от текущего каталога до ближайшего `.git` включительно проверяются каталоги `data`. Файл и каталог `.git` задают одинаковую границу. Ближайшая рабочая настройка даёт CLI, MCP и UI один корень. Ближняя старая база без настройки останавливает переход к более старшему проекту. |
| Настройка отсутствует или запуск вне Git | Обычный корень для UI, MCP, команд управления проектами и CLI с явным проектом — `data` текущей папки. У команд без имени сохраняется поиск основного проекта или совпадения имени папки по предкам. |
| Повреждённая или отсутствующая цель | Неявное определение проекта возвращает ошибку. Для недоступной настройки в родительской папке укажите корень явно. При прямом доступе можно посмотреть состояние и восстановить выбор. |

Имя проекта, указанное явно, не заменяется основным. Клиенту, которому нужен конкретный набор данных независимо от рабочей папки, следует указывать корень. Выбор основной доски предотвращает случайное создание проекта клиентом. Он не ограничивает возможности пользователя с правом записи файлов.

- `project primary` печатает имя или `(none)`. `project primary NAME` выбирает существующий проект. `--clear` снимает выбор. При ошибке формата CLI сохраняет копию `.taskcraft-workspace.json.<id>.bak`. Ошибка чтения требует устранить её причину.
- `POST /api/workspace` принимает строки `primary` и `expected`. Пустая строка обозначает отсутствие выбора. Под блокировкой проверяется, совпадает ли прежнее имя. Успех возвращает `200 {"ok":true}`. Конфликт возвращает `409`.
- `POST /api/projects` принимает `name` и необязательные логические поля `first`, `primary` и `separate`. `first:true` требует отсутствия других проектов даже при `primary:false`. `primary:true` выбирает создаваемый первый проект. `separate:true` явно создаёт независимый проект, несовместим с первыми двумя флагами. Для старого `{name}` действует прежнее поведение до выбора основного проекта.
- `project create NAME --primary` и `project create NAME --separate` предоставляют те же варианты CLI. В полном MCP `project_create` допускает только `name`. При выбранном основном проекте клиент получает отказ с подсказкой. Для подзадач указывается `task_create.parent`.
- Создание и выбор защищены общей блокировкой корня. Записи в отдельные файлы происходят последовательно. При сбое записи настройки после появления `project.json` доска получает `201` с дополнительным полем `primary_warning: "not_set"` и открывает проект без отметки основного. CLI завершает `project create NAME --primary` с ненулевым кодом и пояснением. После прерывания проверьте `project list` и при необходимости выберите существующий проект командой `project primary NAME`. Заново переносить задачи не требуется.

Для автоматических обходов учитываются обычные каталоги с согласованным именем. Ссылки на каталоги не обходятся. Ссылку вместо `project.json` или `tasks.json` нельзя использовать для чтения или изменения файла проекта. На Windows эта проверка также охватывает точки повторного анализа. Это защита от уже существующих перенаправлений в локальных данных. Между проверкой пути и открытием файла внешняя программа с правами на каталог всё ещё может заменить файл.

### 35.2. Каталог и обзор

Старые `GET /api/projects` и `project_list` без аргументов сохраняют формат массива метаданных. `project_list` с `{"overview":true}` и `GET /api/workspace` возвращают объект с `primary` (имя или `null`), `projects` и, при неисправности настройки, `settings_error` (`invalid` или `unreadable`).

В каждом элементе есть `name`, `created_at`, признаки `primary` и `unavailable`, значения `task_count`, `open_count`, `blocked_count`, `inbox_count` и `latest_at`. Открытые задачи исключают завершённые и удалённые, блокировки считаются по статусу `blocked`. Последняя отметка берётся из `updated_at` видимых карточек. Счётчики недоступного проекта нельзя интерпретировать как отсутствие работы.

Только `GET /api/workspace?tasks=1` добавляет `tasks` с полями `id`, `subject`, `status`, `priority`, `owner`, `updated_at`, `parent` и необязательными `jira_key` и `jira_site`. Сайт включает проверенный HTTPS-адрес установки с учётом пути. Параметры запроса и фрагменты не передаются. Текст результата, подробности обсуждений, снимок заголовка и статуса Jira и содержимое вложений запрашиваются отдельно. Идентификатор строки — пара «проект, номер». Каждый проект читается из собственного снимка. Глобальной транзакции между независимыми проектами нет.

При построении полного списка обратные зависимости группируются за один проход по `blocked_by`. Этот вспомогательный индекс существует только на время чтения. Отдельный файл, фоновый процесс и миграция старых карточек не нужны.

### 35.3. Действия человека

`POST /api/tasks` принимает необязательный номер `parent` из того же проекта. Человек создаёт задачу в `backlog`. В MCP перед публикацией критерия проверки указывайте этот статус явно. Общая схема работы и пример вызовов есть в [руководстве](workspace.md).

`POST /api/tasks/{id}/personal?project=…` требует `action`, `expected_status`, `expected_owner` (явный `null` для свободной задачи), `expected_updated_at` и `expected_result`. Поле `result` разрешено только для `finish`. Под блокировкой сервер повторно сравнивает прочитанные значения и проверяет ограничения.

| Действие | Исходное состояние | Итог |
| --- | --- | --- |
| `take` | Свободная обычная карточка в `backlog` или `pending`, либо следующий личный повтор без результата | `in_progress`, исполнитель **Я** |
| `finish` | Личная карточка в `in_progress` | `completed`, непустой итог заменяет старый |
| `reopen` | Личная карточка в `completed` | `in_progress`, результат остаётся, приёмка снимается |

Личный путь не регистрирует агента. Он исключает специализированные типы, процессы проверки, наблюдение за PR, рецензента, записи захвата или попыток, незакрытые зависимости, вопросы и материалы. Конфликт возвращает `409`. Имя **Я** не является удостоверением личности.

`POST /api/tasks/{id}/transfer` проверяет принадлежность к бэклогу в той же критической секции, где записывает исполнителя. `POST /api/tasks/{id}/accept` проверяет завершение. Доска отправляет вместе с `accepted` объект `expected` с `updated_at`, `result` и `revision` (либо `null` для обычной задачи). Устаревший просмотр не подтверждает другую ревизию или результат, даже если время с точностью до секунды совпало. Старый запрос только с `accepted` поддерживается, но не проверяет версию. Реализованные проверки не передают агенту право принимать собственную работу.

### 35.4. Локальный перенос из Jira

Вызовы `task jira [project] FILE [--site URL] [--apply TOKEN]` и `POST /api/jira?project=…` используют `Store::jira_import`. JSON содержит `text` и необязательные `base_url` и `apply`. Поддерживаются файлы UTF-8, `-` для стандартного ввода, [списки и CSV](workspace.md#взять-задачи-из-jira). За один раз принимаются до 2 МиБ текста и до 1 000 записей. Заголовок ограничен 1 024 символами, статус — 256. Протокол HTTPS обязателен. Приложение разбирает адрес локально.

1. Без `apply` сервер возвращает план. В ответе есть `base_url`, `token` и `rows`. CLI дополнительно выводит `project` и `applied`. Для каждой строки доступны `line`, `key`, `summary`, `status`, `action` и `id`. Предложенные новые номера предварительны.
2. `create` создаёт обычную свободную карточку в бэклоге. При отсутствии заголовка начальным названием становится ключ. `update` меняет только снимок Jira в `work.jira` внутри `tasks.json`. Пустое значение источника при повторе сохраняет ранее полученное. Действия `unchanged`, `duplicate` и `deleted` ничего не записывают. Разные данные для повторяющегося ключа останавливают весь перенос.
3. Только у строк `create` на этапе просмотра возможен массив `matches` с примерами `{project,id}`. Сравнение использует адрес установки и ключ в верхнем регистре. До трёх найденных неудалённых задач могут включать завершённые. На всю партию каждый доступный соседний проект читается не более одного раза. Соседи не участвуют в проверке токена.
4. Для подтверждения повторите запрос, добавив `apply` со значением `token`. Под блокировкой целевого проекта повторно строится план. Токен SHA-256 учитывает проект, сайт, исходный текст, предлагаемые строки и предыдущее состояние затронутых карточек и снимков. Неактуальный токен возвращает конфликт до записи. Токен служит для проверки актуальности, прав доступа он не даёт.
5. Все изменения партии сохраняются одной заменой `tasks.json`. Отдельная запись в журнал может не удаться. В этом случае успешный ответ содержит `journal_warning`. Сверьте результат на доске перед повторной попыткой.

При чтении через `task_get` и HTTP необязательное поле `jira` содержит `base_url`, `key`, `summary`, `status`. Поиск понимает ключ и прямую ссылку. Загрузка и подтверждение импорта доступны через CLI и локальный интерфейс. Новые инструменты MCP, база данных и постоянная фоновая синхронизация не требуются. Перед первой записью новых полей обновите все пишущие процессы. Старые файлы без этих полей поддерживаются.

### 35.5. Проверки

- `scripts/probe_workspace.py` проверяет CLI, HTTP и два процесса MCP, конкурентный захват и повторный запуск.
- `scripts/probe_workspace_roots.py` запускает клиентов из подпапок и вложенного репозитория без заданного каталога данных.
- `scripts/probe_jira.py` проверяет предпросмотр, подтверждение, поиск, повторы и конкурентные изменения.
- `scripts/probe_intake.py` проводит одну гипотезу от аналитика через ревизии исправления до независимой проверки и моделирует действия человека на временных данных.
- [Браузерные проверки и локальные измерения](workspace.md#проверить-на-временных-данных) используют те же контракты.

## 36. Подзадачи из плана

Одна операция для существующей неудалённой карточки. [Синтаксис и пример](workspace.md#подзадачи-из-плана) общие для трёх клиентов.

* CLI `task plan [<project>] <file-or-dash> --parent <id> [--verify] [--apply <token>]` читает файл UTF-8 или stdin и возвращает JSON.
* Полный MCP `task_plan` принимает `project`, `parent`, `text` и необязательные `verify`, `apply`. У исполнителей с ограниченной областью и у диспетчера этого инструмента нет.
* HTTP `POST /api/tasks/{id}/plan?project=<name>` принимает JSON с `text`, `verify` и `apply` по тем же правилам. Действуют обычные ограничения на имя хоста, источник и тип содержимого. Неизвестные поля отклоняются.

### 36.1. Предпросмотр

Без `apply` запись не происходит и номера не резервируются. В ответе есть `project`, `parent`, `parent_subject`, `priority`, `verify`, `skipped_lines`, `rows`, `applied=false` и `token`. У строки `number` означает порядковый номер пункта с учётом отмеченных, `line` — номер исходной строки с единицы. В `id` и `blocked_by` уже стоят предлагаемые номера карточек проекта. Остальные поля строки — `subject`, `description` и `expected`.

До 50 пунктов, суммарно до 64 КиБ текста. Для описаний снимается общий отступ. Поля зависимостей и условий читаются на этом уровне. Вложенные примеры остаются текстом. Ссылки возможны только на предыдущие создаваемые пункты, поэтому циклов не возникает. Повтор заголовка в списке или среди неудалённых прямых детей после приведения к нижнему регистру и нормализации пробелов отклоняет весь запрос.

### 36.2. Подтверждение

Тот же запрос с `apply=token` повторно строит предложение под блокировкой проекта. Токен учитывает адресата, время создания и обновления родителя, его заголовок, описание, результат, статус, приоритет, режим, исходный текст и предложенные строки. Даже постороннее создание задачи меняет номера и требует нового просмотра. Токен проверяет актуальность, прав на запись он не даёт.

По умолчанию создаются свободные карточки `backlog/general`. Текст ожидаемого результата остаётся в описании. В режиме `verify=true` для каждого создаваемого пункта обязателен точный однострочный вывод. Общий код `task_workflow(start)` переводит их в `pending/development` до первой записи. Сохраняются связи с родителем, приоритет и зависимости. Выполненные пункты не создаются. Приёмка, назначение и запуск процессов в эту операцию не входят.

Одна замена `tasks.json` сохраняет весь набор. В ответе `applied=true` и те же `rows`, без нового токена. При потере ответа клиент перечитывает детей перед следующей попыткой. [Сквозная проверка](../scripts/probe_task_plan.py) охватывает повтор, двух писателей, устаревший запрос и независимое тестирование.

## 37. Сводка по подзадачам

CLI `task plan-review [<project>] --parent <id>` и MCP `task_plan_review` с обязательными `project`, `parent` читают один снимок проекта. Неизвестные аргументы MCP отклоняются. Ограниченный процесс допускает только назначенный проект. Несуществующий или удалённый родитель даёт ошибку. Для существующего без детей возвращаются пустой массив и нулевые счётчики.

В ответе `project`, `parent`, `total`, `completed`, `verified`, `accepted`, `blocked`, `attention` и массив `children` по возрастанию ID. Включаются только прямые неудалённые подзадачи независимо от способа создания. У каждой есть `id`, `subject`, `status`, `work_type`, `human_accepted` и следующие поля.

| Поле | Смысл |
|---|---|
| `check` | `none` — без workflow, `development` — разработка без текущей сдачи, `awaiting_test` — сдано без отчёта, `previous_report` — после отчёта задачу открыли снова или сдали повторно, `changes_requested` — вернули разработчику, `inconsistent` — нельзя подтвердить состояние по истории, `passed` — последняя сдача прошла проверку |
| `check_source` | Только у `passed`. `cli` означает, что вывод записан локальной командой TaskCraft, `external` — передан тестировщиком |
| `blockers` | Уникальные номера неразрешённых зависимостей по возрастанию, включая отсутствующие в файле. Завершённые и удалённые зависимости разрешены |
| `blocked` | Статус `blocked` или непустой `blockers` |
| `needs_attention` | Блокировка, ревью, шаг на приёмке или завершение без приёмки, старый отчёт, возврат или противоречие в истории. Несколько причин учитываются один раз |

Только `passed` входит в `verified`. Нужны `completed/acceptance`, последняя сдача разработчика для текущего кандидата и последняя попытка с отчётом после этой сдачи. Проверяет другой тестировщик в другой сессии. Ревизии совпадают, указана проверка, код выхода нулевой, фактическое значение после обрезки краёв совпадает с критерием. Сравнение отчёта и сдачи общее с §31. `completed` и `accepted` считаются независимо по статусу и отметке человека.

В `GET /api/tasks?project=<name>&attention=1` поле `plan_review` содержит эти дополнительные признаки по ID подзадач. Массив `tasks` и формат файла не меняются. Запрос не читает checkout, не раскрывает сессии, не запускает команды и не меняет проект. Заголовки подзадач остаются недоверенными данными.
