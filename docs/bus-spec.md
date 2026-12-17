# taskcraft v0.5 — шина координации агентов (umbrella #42)

Утверждено лидером pt-taskcraft 2026-11-30. Спека-таска: #45. Потребители: #46 (claim/next/release), #47 (комментарии back-end), #48 (комментарии UI), #49 (task_wait), #50 (lease/heartbeat), #51 (агент-раннер), #52 (приёмка). Изменения схемы — только дельтой к этому файлу и к docs/storage-and-tools-spec.md §12 одновременно.

Назначение: taskcraft перестаёт быть «доской для одной команды» и становится шиной координации нескольких НЕЗАВИСИМЫХ агент-процессов. Менеджер/человек ставит задачу в трекер; агент-процесс (любой, не обязательно in-process тиммейт Qwen) подхватывает её через MCP, работает и закрывает; обсуждение идёт комментариями с ролью автора.

## 0. Журнал решений
- Д12. Транспорт: **stdio-first**. Каждый агент-процесс поднимает собственный `taskcraft-cli.exe mcp`. Сетевой режим (`mcp --listen 127.0.0.1:<port>`) — задел, реализуется отдельной таской ПОСЛЕ стабилизации claim, в скоуп #45–#52 не входит.
- Д13. Захват задачи: **свободный атомарный claim** (`task_claim`) + опция «только после назначения owner» через флаг `require_owner`. Назначение owner и захват — разные вещи и хранятся раздельно.
- Д14. Доставка событий: **long-poll** (`task_wait`). MCP-notifications/push — отложено (в stdio привязаны к жизни клиентской сессии и не переживают перезапуск агента).
- Д15. Комментарии: **append-only**, отдельный файл на задачу (`comments/<task_id>.json`), не внутри tasks.json. Правка = новый комментарий.
- Д16. Lease брошенной задачи: **10 минут** по умолчанию, настраивается (`lease_ttl`, 60..86400 с).
- Д17. Идентичность: `agent_id` — свободная строка (1..64, `A-Za-z0-9._-`), уникальность обеспечивается операцией claim, а не реестром. `role` — фиксированный набор (§2.4), живёт в комментариях и CLI-флагах.
- Д18. Границы: одна машина, localhost, один data-dir. Сеть между машинами, авторизация агентов, квоты — вне скоупа v0.5.
- Д19. Тул-сюрфейс растёт поэтапно: **8 → 11 → 13 → 14 → 15 → 17 (#72) → 22 (#73)**. Каждая фаза обновляет probe_mcp.py (точный список, не «≥») и README в той же таске.
- Д20. Все три claim-поля (`claimed_by`, `claimed_at`, `lease_until`) вводятся одной миграцией в T2 (#46); в T6 (#50) добавляется только логика истечения и heartbeat. Формат файла меняется один раз.
- Д21. Брошенную задачу подхватывают `task_next`/`task_wait`: критерий = статус ∈ {pending, in_progress} И захват свободен (`claimed_by` null либо `lease_until` < now, RFC3339 UTC); claim-контракт §3.1 не расширяется — `in_progress` с живым lease по-прежнему не claim-статус.
- Д22. #72 добавляет `project_get`/`project_update` (17 tools); #73 добавляет per-project `agents.json` и пять identity tools (интегрированный итог 22), но не меняет Task, claim/next/wait/release/task_heartbeat или их обязательные аргументы. Registration lease независим от task lease; registration expiry/drain/deregister не трогают claims. Routing и workflow-матрица остаются следующим этапом. Д17 дополняется реестром только для нового identity-контура, legacy agent_id остаётся совместимым.

## 1. Транспорт

1.1. Базовый режим (реализован, менять не нужно): MCP stdio, newline-delimited JSON-RPC, stdout — только протокол, логи в stderr (см. §2 storage-and-tools-spec). Один процесс сервера на один агент-процесс; живой handshake и 8 инструментов подтверждены прямым пробоем (bug-mcp-teammates-0.29.1.md §5.1).

1.2. Почему stdio, а не демон сразу:
| Критерий | stdio на агент (выбрано) | один демон + HTTP-MCP (задел) |
|---|---|---|
| Число процессов | N агентов → N коротких серверов | 1 долгоживущий процесс |
| Источник истины | tasks.json + лок каталога | тот же (обязательно) |
| Push-уведомления | нет (long-poll) | возможны |
| Латентность вызова | минимум (локальный pipe) | + сокет, но локально незаметно |
| Изоляция падений | падение агента не вредит другим | падение демона = остановка всех |
| Риск двух писателей | нет (лок) | есть, если демон кэширует состояние |
| Сложность | уже работает | нужен транспорт, health-чек, рестарт |
| Windows-специфика | нет слушающего порта | порт, firewall-исключения |

1.3. Второй режим (задел, НЕ реализуется в #45–#52): `taskcraft-cli.exe mcp --listen 127.0.0.1:7881` — streamable HTTP/SSE MCP, тот же tool-набор, тот же store, bind только на loopback, порт по умолчанию 7881 (не пересекается с доской 7878). Требования при реализации: (а) никакого кэша задач в памяти — каждый вызов читает файл; (б) запись только через существующий лок; (в) поведение при deadlock/зависшем клиенте — таймаут запроса, не блокировка шины; (г) отчёт о ресурсах (один процесс на N агентов).

1.4. Инварианты транспорта (обязательны для любого режима): единственный источник истины — `data/<project>/tasks.json`; порядок письма — tmp+rename; читатели лок не берут; ни один транспорт не вводит собственного состояния, которое влияет на решения claim.

## 2. Идентичность агента и модель данных

2.1. Три разных понятия, не смешивать:
- `owner` (есть с v0.1, §1) — НАЗНАЧЕНИЕ задачи человеком или менеджером. Меняется через `task_update --owner`.
- `claimed_by` (новое, v0.5) — ФАКТИЧЕСКИЙ захват задачи агентом через `task_claim`. Снимается через `task_release` или истечением lease.
- `role` (новое, v0.5) — тип автора в комментарии (`analyst`/`developer`/`человек`/…). К задаче не приписывается.

2.2. Новые поля Task (serde `default`, читаются из старых файлов):
- `claimed_by: string | null` — agent_id захватившего, null если не захвачена;
- `claimed_at: string | null` — RFC 3339 UTC, время захвата;
- `lease_until: string | null` — RFC 3339 UTC, до какого момента захват считается живым.

2.3. Финальный key order Task в файле (v0.5, обязателен при записи):
`id, project, subject, description, result, status, priority, human_accepted, owner, claimed_by, claimed_at, lease_until, blocked_by, created_at, updated_at`
Правило: при частичной миграции недостающие новые ключи пишутся как `null` (не опускаются) — иначе формат «плавает».

2.4. Фиксированный набор `role`: `человек`, `leader`, `manager`, `analyst`, `designer`, `developer`, `tester`, `agent`, `system`. Расширение — только дельтой спеки.

2.5. Комментарий (v0.5, задача #41/#47):
```json
{ "id": 1, "author": "developer2", "role": "developer", "text": "…", "created_at": "2026-11-30T10:00:00Z" }
```
Файл `data/<project>/comments/<task_id>.json`:
```json
{ "task_id": 45, "next_id": 3, "comments": [Comment] }
```
Правила: `author` — свободная строка (кто именно), `role` — из §2.4, `text` непустой после trim, `created_at` при добавлении; `id` из `next_id`, не переиспользуется; порядок в файле — по возрастанию id; запись под локом каталога проекта, tmp+rename; отсутствие файла = пустой список; комментарии НЕ меняют `updated_at` задачи и не пишутся в tasks.json.

2.6. Ответы и доставка комментариев

- `task_comment_add` принимает дополнительные поля `reply_to`, `recipient`, `client_message_id`. Они сохраняются только при наличии. Родитель должен существовать в этой задаче. На одну реплику можно ответить несколько раз. Адресат — публичная метка до 100 символов. В CLI и MCP её задают явно.
- Ключ отправки содержит от 1 до 80 символов из `A-Za-z0-9._-`. Область уникальности — проект, задача и автор. Под локом повтор с теми же данными возвращает созданную запись. Изменение текста, роли, родителя или адресата при том же ключе вызывает конфликт. Без ключа каждая отправка создаёт запись.
- Без курсора `task_comments_read` возвращает историю по времени и ID, `limit` выбирает хвост. С `after_id` возвращаются первые `limit` записей с большим ID в порядке добавления (1–500, по умолчанию 100). Начало — 0. Курсор за концом ленты отклоняется. Поле ответа `after_id` указывает на последнюю просмотренную запись, включая пропущенные по фильтру. При отсутствии новых записей курсор сохраняется.
- Только с курсором доступны точный фильтр `recipient` и ожидание `wait_ms` от 0 до 30000 мс. По истечении времени возвращается пустая страница. Чтение не захватывает лок проекта.

## 3. Claim-контракт

3.1. `task_claim { project, id, agent, require_owner? }` (require_owner по умолчанию false)
| Состояние до | После | Результат |
|---|---|---|
| status=pending, claimed_by=null (или lease истёк), owner=null или ==agent | status=in_progress, claimed_by=agent, claimed_at=now, lease_until=now+lease_ttl, updated_at=now | Task, isError=false |
| status=pending, require_owner=true, owner задан и != agent | без изменений | `task #N is assigned to '<owner>', not '<agent>'` |
| status=pending, require_owner=false, owner задан и != agent | как в первой строке (owner сохраняется) | Task |
| status=in_progress, claimed_by==agent, lease живой | без изменений | Task (no-op, updated_at НЕ меняется) |
| status=in_progress, claimed_by!=agent, lease живой | без изменений | `task #N already claimed by '<agent>'` |
| status=in_progress, lease истёк (логика T6) | перезахват: claimed_by=agent, коммент `role=system` «lease expired, re-claimed from '<old>'» | Task |
| status=refinement / backlog / blocked / completed / deleted | без изменений | `invalid status for claim: '<st>' (allowed: pending)` |
| задачи нет | без изменений | `task not found: #<id> in project '<name>'` |
| agent невалиден | без изменений | `invalid agent: '<v>' (allowed: 1..64 chars of A-Za-z0-9._-)` |

Примечание: claim выполняется из `pending`; `in_progress` не является claim-статусом — перезахват возможен лишь по истечении lease (решение #46 не меняется).

3.2. `task_release { project, id, agent, force? }`
| До | После | Результат |
|---|---|---|
| in_progress, claimed_by==agent | status=pending, claimed_by/claimed_at/lease_until=null, updated_at=now | Task |
| in_progress, claimed_by!=agent, lease живой | без изменений | `task #N is not claimed by '<agent>'` |
| in_progress, lease истёк, force=true | как первая строка | Task |
| status != in_progress | без изменений | `task #N is not in progress` |

`force` доступен только CLI (`task release <project> <id> --agent <a> --force`), в MCP-схеме отсутствует. As-built T6 (#50): forced release аудируется system-комментарием `released by force from '<old>' (lease expired)`; обычный release (свой живой захват) комментарий не пишет.

3.3. `task_next { project, agent, role?, require_owner? }` → Task | null
Критерии выбора: `status == pending` **либо** (`status == in_progress` **и** lease истёк, т.е. `lease_until` < now); «истёк» вычисляется сравнением `lease_until` (RFC3339, UTC) с текущим временем при каждом снапшоте — включая каждый тик `poll_ms` внутри long-poll `task_wait` (§4.1), а не один раз на входе в вызов; все `blocked_by` в `completed` (или `deleted`); захват свободен либо lease истёк; при `require_owner=true` — owner null или == agent; если задан `role` — учитывается как подсказка (фильтр по совпадению с subject-префиксом не делаем, роль только для логов/сортировки). Порядок: priority (critical > high > medium > low), затем id по возрастанию. Пустой результат — `null`, isError=false (это не ошибка, а «нет работы»).

3.4. `task_heartbeat { project, id, agent }` (T6, #50)
| До | После | Результат |
|---|---|---|
| in_progress, claimed_by==agent | lease_until=now+lease_ttl, updated_at=now | Task |
| in_progress, claimed_by!=agent | без изменений | `task #N is not claimed by '<agent>'` |
| status != in_progress | без изменений | `task #N is not in progress` |

As-built T6 (#50): `lease_ttl` — параметр claim/heartbeat (`--lease-ttl`, MCP-поле, дефолт 600, 60..86400), НЕ поле задачи (Д20 — формат `tasks.json` меняется один раз); фактический ttl = `lease_until − claimed_at`. Heartbeat продлевает и свой истёкший захват (`claimed_by == agent`) — это не перезахват, system-комментарий не пишется; `claimed_at`/`status`/`claimed_by` не меняются.

3.5. Общие ошибки фазы: `invalid lease_ttl: <n> (allowed: 60..86400)`; тексты §2 storage-and-tools-spec (project not found, task not found, storage busy, corrupt file) используются без изменений.

## 4. Доставка событий: task_wait (long-poll)

4.1. `task_wait { project, agent, timeout_ms?, role?, require_owner?, poll_ms? }` → `{ "task": Task|null, "waited_ms": n }`
- `timeout_ms` по умолчанию 60000, допустимо 1..300000; `poll_ms` по умолчанию 250, допустимо 50..5000.
- Реализация: цикл «прочитать tasks.json → применить фильтр §3.3 → при совпадении вернуть немедленно → иначе спать poll_ms». Лок НЕ берётся ни на одном шаге (читатели лок не берут, §1).
- Таймаут — не ошибка: `{"task": null, "waited_ms": <фактически>}`, isError=false.
- Отмена: клиент закрывает stdio — сервер обязан завершить wait и выйти в пределах poll_ms.
- Ошибки: `invalid timeout_ms: <n> (allowed: 1..300000)`, `invalid poll_ms: <n> (allowed: 50..5000)`, остальные — как §3.
- НЕ является захватом: полученную задачу агент обязан взять через `task_claim`. При гонке (claim вернул `already claimed`) — вернуться к `task_wait`.
- Требование к нагрузке: N агентов × 1/poll_ms чтений маленького JSON. Оценка: 5 агентов при 250 мс ≈ 20 чтений/с — приемлемо; при >20 агентах переходить на event-файл (вне скоупа).

4.2. Push (отложено). Если появится: MCP-нотификации поверх stdio только в пределах живой сессии; сетевой режим (§1.3) — отдельно. Инвариант: появление push не меняет ни одного правила claim из §3.

## 5. Tool-сюрфейс, CLI, UI/API по фазам

5.1. MCP-инструменты (после #72/#73 = **22**):
| № | Инструмент | Фаза | Таска |
|---|---|---|---|
| 1 | project_list | v0.1 | — |
| 2 | project_create | v0.1 | — |
| 3 | task_create | v0.1 | — |
| 4 | task_update | v0.1 | — |
| 5 | task_list | v0.1 | — |
| 6 | task_get | v0.1 | — |
| 7 | journal_append | v0.1 | — |
| 8 | journal_read | v0.1 | — |
| 9 | task_claim | v0.5 | #46 |
| 10 | task_release | v0.5 | #46 |
| 11 | task_next | v0.5 | #46 |
| 12 | task_comment_add | v0.5 | #47 |
| 13 | task_comments_read | v0.5 | #47 |
| 14 | task_wait | v0.5 | #49 |
| 15 | task_heartbeat | v0.5 | #50 |
| 16 | project_get | project page | #72 |
| 17 | project_update | project page | #72 |
| 18 | agent_register | identity | #73 |
| 19 | agent_heartbeat | identity | #73 |
| 20 | agent_drain | identity | #73 |
| 21 | agent_deregister | identity | #73 |
| 22 | agent_list | identity | #73 |
Промежуточные числа для probe по фазам: после #46 — 11, после #47 — 13, после #49 — 14, после #50 — 15, после #72 — 17, после #73 — 22. probe_mcp.py сверяет ТОЧНЫЙ список имён и число; «≥8» не допускается.

5.2. CLI:
- `taskcraft-cli task claim <project> <id> --agent <a> [--require-owner]`
- `taskcraft-cli task release <project> <id> --agent <a> [--force]`
- `taskcraft-cli task next <project> --agent <a> [--require-owner]` (пусто → exit 0, stdout пуст)
- `taskcraft-cli task heartbeat <project> <id> --agent <a>`
- `taskcraft-cli task wait <project> --agent <a> [--timeout <ms>] [--poll <ms>]`
- `taskcraft-cli task comment add <project> <id> --author <a> --role <r> --text <text>`
- `taskcraft-cli task comment list <project> <id> [--limit <n>]`
- `taskcraft-cli agent register <project> --agent-id <id> [--session-id <id>] --role <r> [--capability <c> ...] [--lease-ttl <sec>]`
- `taskcraft-cli agent heartbeat <project> --agent-id <id> --session-id <id> [--capability <c> ...] [--lease-ttl <sec>]`
- `taskcraft-cli agent drain|deregister <project> --agent-id <id> --session-id <id>`
- `taskcraft-cli agent list <project>`
Коды: 0 — успех (в т.ч. «нет работы»), 1 — домовая ошибка (текст в stderr), 2 — ошибка аргументов.

5.3. UI/API:
- Чтение: `GET /api/tasks?project=` — в JSON задачи появляются `claimed_by`, `claimed_at`, `lease_until` как есть (аддитивно, существующие потребители не ломаются).
- `GET /api/tasks/{id}/comments` → 200 `{ "task_id": n, "comments": [Comment] }`, 404 если задачи нет.
- Для доски `GET /api/tasks/{id}/comments?project=lab&after_id=0` выдаёт до 100 записей и следующий курсор без ожидания.
- `POST /api/tasks/{id}/comments` принимает `{author, role, text, reply_to?, recipient?, client_message_id?}`. Прочие поля отклоняются. Действуют проверки §11 для Content-Type, Origin и Host. При успехе ответ 201 с комментарием, при конфликте ключа 409. Отказ не меняет файл.
- Карточка/колонка: `claimed_by` показывается бейджем «взято агентом» отдельно от owner (реализация — #48, поведение — здесь).

## 6. Обратная совместимость и миграция

6.1. Старый tasks.json без `claimed_*`/`lease_until` читается без ошибок (serde default → None). Отсутствие каталога `comments/` = пустой список комментариев.
6.2. Миграция ленивая: при первой же записи задачи в неё добавляются отсутствующие новые ключи как `null` в порядке §2.3. Файл после миграции остаётся валидным для v0.1-потребителей (лишние ключи игнорируются, но порядок ключей обязателен).
6.3. Формат файлов: UTF-8 без BOM, LF, отступ 2 пробела, задачи по возрастанию id, пустая строка в конце; `comments/<task_id>.json` — те же правила, `next_id` монотонно растёт.
6.4. .gitignore: `data/**/*.lock`, `data/**/*.tmp` (без изменений). .gitattributes: добавить `data/**/comments/*.json text eol=lf`.
6.5. Запрещено: менять смысл существующих полей и статусов, переиспользовать id, писать комментарии в tasks.json, вводить второе хранилище состояния (БД/кэш).

## 7. Границы, риски, что НЕ входит

7.1. Не входит в v0.5: сетевой транспорт (§1.3 — отдельная таска), push-уведомления, авторизация агентов, приоритезация очередей сверх priority, несколько data-dir/машин, оркестратор-планировщик, UI-редактирование задач (#2, v0.2).

7.2. Риски:
- R1. Шина не лечит дефект in-process тиммейтов Qwen 0.29.1 (#44) — это архитектура для независимых процессов, не обход для текущей команды.
- R2. `lease` = 10 мин: слишком коротко — ложные перезахваты долгих задач; слишком длинно — простой после падения агента. Дефолт настраиваем, наблюдаем на #52.
- R3. Long-poll читает файл N раз в секунду: при росте агентов нужен event-файл (вне скоупа), интерфейс `task_wait` при этом не меняется.
- R4. Комментарии отдельными файлами: много задач × много комментариев = много мелких файлов; для v0.5 приемлемо (задача = один файл), отказ от ротации.
- R5. Частичная миграция: файл, где часть задач с `claimed_*`, часть без — валиден; тест на это обязателен в #46.
- R6. Живая доска 7878 и data/ с прогоном #34: все прогоны приёмки только на temp data-dir, порт демона (когда появится) 7881.
## 8. Дельта #5: `work_type` и role-aware eligibility

Д23 (после #70/#71/#73, перекрывает Д22 в части неизменности Task/routing). В Task добавлен `work_type` с default `general`; key order и полный машинный контракт — `docs/storage-and-tools-spec.md` §19. Независимых `required_role`/`required_capabilities` нет. Матрица — `docs/workflow-roles.md` §5; роль берётся только из `agents.json`, а не из имени или self-declared `role`.

Claim сохраняет атомарность, статусы, lease, owner guard и priority. Для не-general работы claim и expired reclaim дополнительно требуют active non-draining registration с разрешённой ролью. `task_claim`, `task_next`, `task_wait` принимают optional `session_id` для точной сверки с текущей session; без него разрешается текущая active registration данного `agent_id`. Ошибки роли/session происходят до мутации и system recovery comment. Повторный no-op текущего живого держателя не отзывается изменением registration. Claim по-прежнему не меняет owner.

`task_next` и каждый poll `task_wait` фильтруют typed задачи по текущей active session и её ролям. Параметр `role` остаётся информационной подсказкой, а не фильтром. Пустой результат/таймаут не являются ошибками. `general` сохраняет прежний unregistered путь. Изменение roles или drain влияет только на последующие выдачи; существующие task lease, heartbeat, release и completion не получают новых session-обязанностей в этом срезе.

UI/manual status и edit используют ту же итоговую owner-проверку; UI create форсирует `general`. `human_accepted`, forced release и claim-статусы не изменены. MCP tool count остаётся **22**; меняются только additive input properties и поля Task.

## 9. Адресные сообщения и координация между задачами

Д24. В текущем наборе 31 инструмент MCP. `agent_inbox` объединяет адресные реплики из §2.6 по имени зарегистрированного исполнителя во всех неудалённых карточках проекта. Чтение не двигает курсор. Агент явно подтверждает обработанные пары ID задачи и комментария, начиная с первого непрочитанного для каждой задачи. Пачка применяется целиком под блокировкой проекта. Повтор тех же подтверждений безопасен. Курсоры хранятся в `agents.json` по имени участника и ID задачи. Они независимы от клиентских курсоров `task_comments_read`. При смене имени старый курсор не переносится.

Д25. После обрыва до подтверждения возможна повторная доставка. Для исходящих сообщений клиент использует стабильный `client_message_id`, для собственных внешних эффектов ведёт учёт обработки. Адресат публичен, роль и автор реплики заявлены отправителем. Каждое сообщение остаётся данными. Код не пересылает их автоматически и не исполняет полученные указания. При автоматическом ответе задавайте `reply_to`, `recipient` и `max_reply_depth` (1–64, корень 0). Ограничение длины ветки не ограничивает число новых веток.

Д26. `agent_work` с `inbox:true` дополняет непустую квитанцию адресными выдержками после выполнения операции. Сбой чтения не отменяет сделанную запись. Новая операция `intent` сохраняет план в открытой попытке. Перед запуском действий прочтите `team_status`, сопоставьте `overlaps`, `next` и запросы помощи с собственным заданием. Передать работу можно штатной операцией `handoff`. Для ограничения длины цепочки при `take` доступен `max_handoffs`.

Д27. Проверка независимости учитывает имя и сессию автора сдачи, в том числе при неявном выборе текущей регистрации. Правило действует также для подсказок и подбора замены после истечения срока. Обработка помощи не меняет `owner`, `claimed_by`, попытку или результаты проверки. Назначение не служит резервированием файлов.

Схемы, лимиты, состояние при ошибках и порядок вывода описаны в [§26 спецификации](storage-and-tools-spec.md). Для воспроизведения сценария с тремя процессами используйте `python scripts/probe_coordination.py` после сборки release.

Д28. Вызовы `agent_work` с `action.operation="wait"`, `reserve` и `usage` требуют действующей регистрации и текущего захвата по имени, сессии и попытке. Они доступны также для активной попытки проверяемого процесса. Событие ожидания не продлевает захват. `team_status.queue[].wait_reason` есть только для действующей пометки. Смена попытки обрывает ожидание.

Д29. Для платного вызова в проекте с лимитом сначала получите положительную квитанцию `reserve` с новым `event_id`. Только затем вызывайте модель. Второй запрос резерва с тем же ключом отклоняется. При потере ответа не запускайте модель повторно, прочтите `team_status` с `budget:true`. Повтор идентичного `usage` в действующей попытке безопасен. Значения сессии и ID вызовов разных попыток не взаимозаменяемы.

Д30. `task_conflicts` и `team_status` с `critical_path:true` читают данные без изменения очереди, вердиктов и курсоров. Цитаты и советы агентов остаются недоверенными. Назначение, сдача, проверка версии и приёмка выполняются отдельно. Поля и примеры приведены в [§27 спецификации](storage-and-tools-spec.md) и [руководстве](agent-context.md).
