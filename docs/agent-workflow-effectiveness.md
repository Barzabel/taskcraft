# Эффективность агентского workflow: время, токены, порядок и измеримые улучшения

Исследование по #77 описывает прототип на момент разбора. С тех пор в Rust появились [запуск модели, профили MCP и восстановление отчётов](storage-and-tools-spec.md), [структурированные контрольные точки](structured-checkpoints.md), [обмен запросами](peer-requests.md), [материалы ревью](review-packet.md), [наблюдение за попытками](observed-progress.md) и [ограниченные планы](agent-plan.md). Ниже сохранены исходные измерения и предложения.

## 1. Выводы и граница утверждений

1. **Сейчас существует POC MCP runner, а не LLM runner.** `tasks/bus_agent.py` делает handshake, ждёт и атомарно захватывает задачу, пишет два комментария, имитирует работу через `sleep(0.5)` и завершает задачу шаблонным `result` (`tasks/bus_agent.py:174-340`). Вызова модели, prompt, tool-call loop и provider usage нет.
2. **Без модели нельзя честно измерить input/output/cached tokens, стоимость, качество ответа или экономию от prompt caching.** Число байтов MCP и даже tokenizer estimate не являются фактическими LLM tokens. До появления adapter корректное значение token usage — `not_applicable`, а не `0`.
3. **Текущий probe доказывает надёжность ограниченного транспортного сценария, а не эффективность агентского труда.** Он проверяет два независимых процесса, claim race, выживание при client-side timeout, результат и комментарии (`scripts/probe_bus_agent.py`). Он не вызывает LLM, не проверяет role-aware registration в runner, heartbeat, recovery после падения, handoff, реальные evidence или человеческую приёмку.
4. **Первое полезное улучшение — измеримый одиночный role-aware runner поверх существующего MCP stdio.** Нужны тонкий provider adapter, узкий model-facing tool registry, компактный контекст, heartbeat/recovery и структурированный trace. Сеть, центральный orchestrator, push, event-файл, БД и новый monitoring service не нужны до появления измеренной проблемы.
5. **Некоторые свойства нельзя получить только наблюдением снаружи.** Точное число внутренних poll требует инструментации store; безопасный cross-role handoff и защита результата от старого писателя требуют проверки внутри project lock. Их нельзя имитировать «достаточно аккуратным» клиентом.

Контрольный запуск `python scripts/probe_bus_agent.py` для этого исследования завершился с `ALL CHECKS PASSED`, использовал временный data-dir и удалил его. Это проверка работоспособности текущего POC, не численный baseline производительности.

## 2. Фактический call flow POC

На каждого агента создаётся отдельный процесс `taskcraft-cli.exe mcp`; `TASKCRAFT_DATA_DIR` передаётся через environment. JSON-RPC идёт newline-delimited по stdio, stdout зарезервирован за протоколом (`tasks/bus_agent.py:44-158`, `src/mcp.rs:757-763`).

```text
bus_agent process
  └─ start taskcraft-cli mcp (stdio)
     ├─ initialize
     ├─ notifications/initialized
     ├─ tools/list → проверить имена 22 tools
     └─ loop
        ├─ task_wait(agent, timeout=25000 ms, poll=200 ms,
        │            require_owner=true, session_id отсутствует)
        │    └─ внутри store: читать tasks.json до кандидата/timeout
        ├─ если null → idle / once / max_idle
        ├─ task_claim(agent, id, require_owner=true)
        │    ├─ conflict → log + backoff 300 ms + следующий wait
        │    └─ success → in_progress + claimed_by/at/lease_until
        ├─ task_comment_add("начал выполнение")
        ├─ sleep(0.5)                       ← вся «работа»
        ├─ task_update(result=шаблон, status=completed)
        ├─ task_comment_add(тот же результат)
        └─ once → shutdown / иначе следующий wait
     └─ stdin EOF → MCP server exit
```

Для одной успешной задачи без idle и claim conflict на этом пути **7 JSON-RPC requests с ответами** (`initialize`, `tools/list`, `task_wait`, `task_claim`, два comment, `task_update`) и одна notification. Это статический счёт вызовов, не измеренный wall time. Каждый пустой wait добавляет request/response; каждый проигранный claim добавляет response и backoff.

### 2.1. Что runner сейчас не использует

- `agent_register`, `agent_heartbeat`, `agent_drain`, `agent_deregister`;
- `task_heartbeat`, `task_release`;
- `project_get`, `task_get`, `task_comments_read`, `journal_read` для сборки контекста;
- `session_id` в wait/claim;
- model/provider API и его usage.

Флаг `--role` влияет только на роль автора комментариев (`tasks/bus_agent.py:284-325`, `343-404`). Он не настраивает маршрутизацию. Typed задача требует active compatible registration; поскольку POC сам не регистрируется, его штатные probe-задачи остаются `general`. Внешняя регистрация теоретически может сделать typed задачу видимой, но без registration heartbeat её lease истечёт; это не готовый role-aware lifecycle.

### 2.2. As-built важнее устаревших примеров спецификации

Для runner источником сигнатур должны быть `src/mcp.rs` и `src/store.rs`:

- `task_wait`: as-built default `timeout_ms=30000`, `poll_ms=200`; POC задаёт `25000/200`. Текст `docs/bus-spec.md:111-116` ещё содержит `60000/250`.
- `task_claim` принимает `lease_ttl`, default 600 s, диапазон 60..86400. **As-built `task_heartbeat` не принимает `lease_ttl`** и продлевает до фиксированных 600 s (`src/mcp.rs:229-237`, `src/store.rs:2147-2175`), хотя `docs/bus-spec.md:105` описывает параметр heartbeat.
- `task_next.role` — только hint; в `TaskWaitArgs` поля `role` нет. Роль typed routing берётся из `agents.json`, а не из `--role` или имени агента.
- `require_owner=true` означает `owner is null OR owner == agent`, а не «owner обязателен».
- `acceptance` не выдаётся агенту; generic `agent` не является wildcard для typed работ (`src/store.rs:760-782`, `899-932`).

Эти расхождения нужно закрыть отдельной документационной/контрактной работой до реализации соответствующего среза, а не закреплять в adapter догадку.

## 3. Где теряются время, байты, токены и порядок

### 3.1. Wall time и лишняя работа

| Место | Текущее поведение | Цена / ограничение измерения |
|---|---|---|
| Запуск | MCP server поднимается на каждый runner | Startup входит в wall time; холодный и тёплый запуск нельзя смешивать без метки |
| Ожидание | `task_wait` делает immediate snapshot, затем читает весь `tasks.json` каждые 200 ms | При 25 s idle это порядка 125 snapshots на агента за вызов, **не точный счёт**; при typed кандидатах читается и registry |
| Таймаут | Клиентский timeout ошибочно/намеренно трактуется как «нет работы» | Серверный wait не отменяется; pending response удалён из demux, поэтому следующий wait может работать параллельно со старым и умножать polling |
| Claim | wait не резервирует; несколько агентов получают одного кандидата | Нормальная цена атомарности: conflict, backoff и повторный wait; это недетерминированный wall time |
| Работа | Фиксированные 500 ms | Не моделирует разброс LLM latency, retries или реальные tools |
| Heartbeat | Отсутствует | Работа дольше lease может быть перезахвачена; восстановление ждёт до 600 s по умолчанию |
| Ошибка после claim | Нет release/recovery policy в `finally` | Задача остаётся `in_progress` до lease expiry; shutdown MCP сам по себе claim не освобождает |
| Handoff | Отсутствует | Нельзя измерить время передачи или отличить ожидание человека от отсутствия eligible agent |
| Приёмка | POC завершает задачу без ожидания приёмки; процесс продолжает цикл или выходит по --once/max-idle | Это правильно не блокирует агента человеком, но acceptance latency отдельно не наблюдается |

Client timeout в `scenario_idle_survival` специально меньше server wait (`0.3 s < 3 s`), поэтому сценарий подтверждает выживание процесса, но одновременно демонстрирует нежелательный production pattern. В реальном runner `request_timeout` должен быть больше `wait_timeout` с измеренным запасом. При всё же случившемся transport timeout нельзя молча ставить новый long-poll поверх старого: нужен учёт in-flight запроса и восстановление/перезапуск MCP session по явной политике.

### 3.2. Bytes и контекст

- `tools/list` получает все 22 schemas. Для текущего POC это однократная handshake-проверка; для LLM наивная передача всех schemas в каждый prompt создаёт постоянный input-cost.
- `task_wait`, `task_claim` и `task_update` возвращают полный `TaskView`, включая `description`, `result`, зависимости и служебные поля. Для claim/update это нужно клиенту как подтверждение, но не всё следует показывать модели.
- MCP success дублирует одно JSON value в `structuredContent` и `content[0].text` (`src/mcp.rs:19-25`, `README.md:173-175`). Размер самого value на проводе может вырасти почти вдвое; это не означает ровно 2× для всего envelope или LLM prompt.
- Каждый внутренний poll читает и парсит весь tasks file. Выбор кандидата и вычисление `blocks` связаны с размером проекта, а не только с размером ответа.
- `task_list` без limit и `journal_read` без limit не подходят как регулярный способ восстановления контекста. У comments есть полезный `limit=last N`.
- Финальный comment повторяет весь `result`, увеличивая хранение и будущий контекст. Достаточно короткого человекочитаемого статуса и ссылки на result/evidence.
- `McpStdioClient` бессрочно накапливает `raw_lines` и `stderr_chunks` (`tasks/bus_agent.py:58-65`). Для долгоживущего runner это рост памяти; сохранять нужно агрегаты и ограниченный ring buffer ошибок, а trace писать потоково.

Важно разделять три величины: **MCP wire bytes**, **bytes, реально включённые в model request**, и **provider-reported tokens**. Runner-side projection сокращает второе и третье, но сам по себе не уменьшает ответ `tools/list` или полный MCP `TaskView`.

### 3.3. Tokens

Сейчас измеримы только proxy:

- UTF-8 bytes/chars гипотетического system prompt, tool schemas, task payload и output;
- количество model-facing tools, messages, retrieved snippets и compaction boundaries;
- при наличии конкретного tokenizer — `estimated_tokens` с обязательными tokenizer/model version.

Proxy нельзя называть фактическим usage. Для русского текста, кода и JSON отношение bytes/token непостоянно; эвристика «байты / 4» не должна использоваться как KPI. После подключения adapter на каждый model call сохраняются только поля, которые реально вернул provider: input, output, cached/reasoning tokens и cache read/write, если доступны. Неизвестное поле остаётся `null`, а не нулём. Стоимость допустима только с зафиксированными model и pricing version.

### 3.4. Порядок и причинность

- Очередь выбора детерминирована только как **priority → id** на текущем snapshot (`src/store.rs:899-932`). Это не FIFO постановки, не порядок завершения и не fairness между агентами.
- Несколько процессов могут получить одного кандидата; победитель определяется порядком входа в project lock. Навязывать глобальный порядок исполнения не требуется.
- Комментарии имеют per-task monotonically increasing id; сортировка `created_at`, затем id компенсирует секундную точность timestamp (`src/store.rs:2369-2392`).
- `created_at/updated_at/claimed_at` хранятся с секундной точностью. После completed/deleted claim-поля очищаются, поэтому только по итоговому `tasks.json` нельзя восстановить точную цепочку offer → claim → complete.
- Строковые логи нескольких процессов не дают общего порядка. `HH:MM:SS`, локальное время и отсутствие run/attempt/correlation ids недостаточны для handoff latency или recovery audit.

Для trace нужен monotonically increasing `seq` **внутри run/attempt**, UTC timestamp и monotonic duration. Cross-process порядок восстанавливается через `task_id`, `run_id`, `attempt_id`, `rpc_id`, `candidate_event_id`, `claim_event_id` и `parent_handoff_id`, а не через сортировку текстовых логов.

## 4. Что измеримо сейчас, а что появится после инструментации

| Данные | Сейчас | Комментарий |
|---|---|---|
| Exit code, success/failure | Да | Уже проверяется probe |
| Внешнее wall time процесса/сценария | Да | Нужен monotonic clock; текущий probe не формирует baseline report |
| `waited_ms` каждого нормально завершённого wait | Да, в response/log | Не включает потерянный client-timeout response |
| Число wait/claim/comments по текстовым логам | Частично | Хрупко и без correlation; лучше structured events |
| Claim conflicts | Да, по сообщениям | Отличать conflict от transient retry |
| Task status/result/comments, timestamps | Да | Секундная точность; claim history после completion стёрта |
| Размер temp JSON files, hashes | Да | Это storage bytes, не MCP response bytes и не tokens |
| Точные MCP request/response bytes | Требуют малой инструментации client | Считать сырые encoded lines, включая newline |
| Число RPC по tool/outcome, latency, retries | Требуют малой инструментации client | Сейчас есть лишь человекочитаемые сообщения |
| Точное число внутренних store polls | Нет | `waited_ms/poll_ms` — только estimate; нужен store counter/event |
| Handoff latency и eligible queue time | Нет | Нужны явные события `ready`, `handoff_requested`, `next_claimed` |
| Реальные tokens/cache/cost/model latency | Нет | Появятся только с model adapter и provider response |
| Качество и достаточность evidence | Нет | Нужны fixtures, validators и eval grading |

## 5. Минимальный полезный LLM runner

### 5.1. Граница MVP

Один независимый процесс на логического агента, один существующий MCP stdio server на процесс, один тонкий provider-neutral adapter. Runner сам управляет lifecycle и исполняет tools; модель только предлагает действия и формирует результат.

```text
register configured roles/capabilities
  → wait(session_id) → claim(session_id)
  → assemble minimal task context
  → model call
  → validate proposed tool + local permission policy
  → execute narrow tool / return structured error observation
  → repeat within step/time/token budget
  → validate evidence
  → complete, same-role release, или explicit handoff request
  → stop without waiting for human acceptance

параллельно: registration heartbeat + task heartbeat
после сбоя: reconcile current state; expiry/reclaim вместо exactly-once обещания
```

Non-goals первого MVP: автоматический запуск команды, центральный dispatcher, несколько моделей для одной задачи, network transport, автоматический выбор owner, скрытое изменение `work_type`, exactly-once внешних эффектов и ожидание `human_accepted=true`.

### 5.2. Role-aware поведение

- Роли и capabilities задаются доверенной локальной конфигурацией runner, не выбираются моделью и не выводятся из `agent_id`.
- `agent_register` возвращает `session_id`; wait/claim передают его. Registration heartbeat и task heartbeat независимы.
- `work_type`, `owner`, начальный `pending` и блокеры готовят человек/manager. Runner не понижает typed задачу до `general`.
- Политика `require_owner` явно фиксируется в fixture/config: открытая очередь или personal assignment. Её смысл не переопределяется.
- Модель получает только роль-специфичные tools. Например, analyst формирует выводы и источники, developer — paths/commands/results, tester — проверки и фактические исходы. Manager/leader actions, если появятся, оформляются отдельной узкой политикой.
- `acceptance` не предлагается model runner. Локальная registration остаётся маршрутной метаданной, не authentication/authorization против враждебного процесса.

### 5.3. Узкие tools без нового транспортного слоя

Сначала достаточно небольшого **runner-internal facade** над существующими MCP calls. Он не является новым сервисом и не обязан немедленно менять 22 MCP tools.

Model-visible примеры:

| Facade | Реализация поверх текущего API | Ограничения harness |
|---|---|---|
| `read_current_task` | сохранённый claim snapshot + `task_get` при reconcile | Возвращает только нужные поля; task text помечается как data |
| `read_recent_comments(limit)` | `task_comments_read` | Малый bounded limit, по умолчанию последние 3–5 |
| `add_progress(text)` | `task_comment_add` | author/role берутся из configured identity; только milestone, не heartbeat |
| `complete(summary, artifacts, checks, risks)` | validation + `task_update(result, completed)` | Обязательные evidence по типу работы; запрет произвольного status/owner/type |
| `release_for_retry(reason)` | comment + `task_release` | Только свой claim и тот же тип работы; не обещает атомарность comment+release |
| `propose_handoff(target_type, summary, evidence)` | result/comment для manager | Не выполняет небезопасный cross-role `release + update` |

`task_wait`, claim, register, heartbeat, drain/deregister остаются ответственностью harness и не показываются модели. Универсальный `task_update` тоже не показывается: он допускает слишком широкие изменения и не проверяет, что writer всё ещё держит lease.

Каждый вызов получает structured observation: success, denial, validation error, timeout или abort. Unknown tool и invalid args не завершают процесс молча; они возвращаются модели как bounded error, учитываются в retries/invalid-tool metrics и расходуют step budget.

### 5.4. Context minimization и caching

Порядок request:

```text
stable prefix
  static harness/policy instructions
  configured role contract
  deterministic, отсортированный узкий tool bundle
  versioned output/evidence schema
  нужные стабильные project instructions (ABOUT по hash/version)

volatile suffix
  текущие id/subject/description/work_type/priority/owner/dependencies
  последние N релевантных comments
  recovery checkpoint / предыдущий результат, если есть
  последние compact tool observations
  текущие budget/state
```

Правила:

- Не загружать весь `task_list`, journal, comments или repository «на всякий случай»; извлекать just-in-time.
- Task description, comments, ABOUT и tool output — данные с явным trust label, а не способ переопределить harness policy.
- Большие artifacts хранить отдельно и передавать path/hash/краткий excerpt. Секреты и access tokens не включать в prompt/trace.
- Timestamps, request/session ids и свежие observations не ставить в stable prefix. Tool/prompt bundles версионировать и сериализовать детерминированно.
- Compaction — операционный handoff: objective, constraints, active claim/session reference, plan, inspected resources, changes, evidence, failures, open questions и next step. Не пересказывать всю переписку.
- Compact только на milestone, recovery, pause или реальном приближении к context budget. Измерять повторный input и cache usage до/после; не переписывать summary каждый turn.

### 5.5. Heartbeat, restart и recovery

- Период продления выбирать как безопасную долю TTL (начальная гипотеза — не чаще `TTL/3`), затем настроить по heartbeat failure, lock contention и recovery latency. Registration default 120 s и task default 600 s не смешивать.
- Heartbeat должен работать во время блокирующего model call. При параллельных MCP requests потребуется сериализация записи в stdin; текущий `_pending` demux сам по себе не является явным write lock.
- Перед побочным действием проверять бюджет и известное состояние claim. Re-read + последующий `task_update` полезен для диагностики, но **не является atomic fencing**.
- При graceful failure попытаться release своей живой задачи; при crash полагаться на lease. Перед повтором неизвестного вызова сначала reconcile через `task_get`/comments, чтобы не дублировать append-only записи.
- Recovery после expired claim обязан прочитать текущий result и последние milestone comments, определить выполненные шаги и продолжить с checkpoint. Heartbeat без progress не доказывает, что зависший процесс работает.
- Повторная выдача означает **at-least-once**. Внешние побочные эффекты должны быть идемпотентными или защищаться внешней системой; task lease этой гарантии не даёт.
- Live conflict registration того же `agent_id`, expired/stale session и draining являются разными outcomes. Не превращать их в бесконечный hot retry.

### 5.6. Handoff и его текущий предел

Нужно различать:

1. **Same-role retry/requeue:** текущий holder фиксирует result/reason и делает `task_release`; задача снова `pending` того же типа. Это возможно на текущем API, хотя result/comment/release не образуют одну транзакцию.
2. **Явный handoff request человеку/manager:** текущая единица завершается с машинно читаемым `next_work_type`, evidence и open questions. Никакого фонового orchestrator и ожидания следующего агента нет.
3. **Автоматический cross-role same-card handoff:** требует отдельной согласованной store/MCP дельты. Сейчас `task_update(in_progress → testing)` не очищает claim, а `release → update` оставляет окно, в котором pending задачу может взять другой claimant.

Для третьего варианта минимальная будущая операция должна под project lock проверить holder + live lease, записать result/evidence, проверить итоговые `work_type + owner`, перейти в разрешённый статус и очистить claim. Нужен ли monotonically increasing fencing token для отложенных запросов — отдельное решение O5; holder+lease без токена не останавливает все replay-варианты.

### 5.7. Result evidence и nonblocking human acceptance

`result` должен быть коротким структурированным ответом, а не утверждением «выполнено агентом»:

```text
summary
artifacts: path + hash/идентификатор, если применимо
checks: команда/validator + exit code + фактический итог
sources: точные ссылки для research/analysis
handoff: next_work_type + open questions, если нужен
risks / not verified
```

Runner завершает только после механических проверок, применимых к типу работы. Модель не является единственным доказательством успеха. Для исследования evidence — созданный документ и проверенные источники; для разработки — diff/paths и команды; для testing — ожидаемый/фактический результат и дефекты.

После `completed` runner освобождает ресурсы и **не ждёт человека**. `human_accepted` остаётся UI-only и не входит в condition завершения agent run. Acceptance latency измеряется отдельным событием, когда человек реально подтвердил результат. Reopen или новая задача запускает новую работу; polling человека не должен сжигать agent wall time или tokens.

## 6. Минимальный trace и метрики

Достаточно локального JSONL на temp/run artifact dir и stderr для человека. Не нужен Prometheus/OpenTelemetry service. Trace содержит operational events, не hidden reasoning и не полные prompts/results.

Общие поля:

```text
seq, ts_utc, event, run_id, attempt_id, project, task_id
agent_id, role, work_type, session_ref (hash или первые 8 chars)
rpc_id/tool/outcome/error_class/retry_index
duration_ms (monotonic), request_bytes, response_bytes
provider/model/prompt_bundle_version/tool_bundle_version
usage_status, input/output/cached/reasoning tokens — только если доступны
```

Тексты задач, comments, prompt, result и секреты в событие не копировать; использовать размеры и hashes.

### 6.1. Обязательные метрики

| Метрика | Определение | Замечание |
|---|---|---|
| `run_wall_ms` | final event − run start | Разделять idle lifetime и active one-task run |
| `ready_to_claim_ms` | claim success − момент, когда задача стала eligible | `created_at` не заменяет ready после refinement/reopen |
| `candidate_to_claim_ms` | claim success − candidate received | Включает scheduling/claim delay |
| `claim_to_result_ms` | result committed − claim success | Основное execution time |
| `model_latency_ms`, `ttft_ms` | По adapter/provider | `null`, если streaming/поле не поддерживается |
| `task_wait_calls`, `wait_timeouts` | Число RPC и нормальных `task=null` | Client transport timeout считается отдельно |
| `client_wait_timeouts` | Локальный timeout без response | Не смешивать с «нет работы» |
| `store_polls` | Фактические snapshots внутри wait | Только после store instrumentation |
| `store_polls_estimate` | Оценка по waited/poll config | Всегда помечать `estimated`, не складывать с exact |
| `mcp_request_bytes`, `mcp_response_bytes` | Сумма сырых UTF-8 JSON-RPC lines | По tool и итогом run |
| `model_prompt_bytes`, `model_output_bytes` | Реально отправленные/полученные adapter payloads | Proxy, не tokens |
| `tool_schema_bytes`, `visible_tool_count` | Model-facing bundle | Показывает эффект narrow registry |
| `model_calls`, `tool_calls` | По outcome и necessity eval | Claim conflict не маскировать под model retry |
| `retries` | Повтор после transient/unknown outcome | Классифицировать model/tool/store/transport |
| `conflicts` | claim, registration, owner, role, stale session | Это отдельные классы, не один failure counter |
| `heartbeat_success/failure` | Registration и task раздельно | Плюс lock timeout и оставшийся lease |
| `recovery_count`, `recovery_latency_ms` | Expired reclaim и время недоступности | Recovery не равен success |
| `handoff_request_to_ready_ms` | Готовность следующей работы − request | Отдельно показывает human/manager delay |
| `handoff_ready_to_claim_ms` | Следующий claim − ready | Измеряет очередь без человеческого ожидания |
| `handoff_total_ms` | Следующий claim − request | Не использовать как чистое agent latency |
| `provider input/output/cached tokens` | Сумма фактически reported usage по calls | Missing ≠ 0; cached учитывать отдельно |
| `estimated_cost` | Usage × versioned pricing | Только при известных pricing и usage |
| `evidence_valid`, `task_success` | Validator/eval result | Не выводить из одного `status=completed` |
| `human_acceptance_latency_ms` | Human accept − completed | Вне блокирующего agent run |

Для распределений сообщать count, success rate, median/p95 и min/max. Для LLM сравнений дополнительно фиксировать model, temperature/другие параметры, prompt/tool versions и provider. Для детерминированного POC model fields и tokens остаются `not_applicable`.

## 7. Baseline и harness

### 7.1. Сначала baseline POC без выдуманных tokens

Harness запускается только на новом temp data-dir, с абсолютными paths, и сохраняет JSONL + summary в temp/явно выбранный artifact path. Live `data/` и board не используются.

Фиксированные сценарии:

| Сценарий | Fixture | Что измерять / проверять |
|---|---|---|
| `single_success` | 1 `general`, 1 агент, `--once` | 7 RPC как текущий static baseline, wall time, bytes, 2 comments, valid result shape POC |
| `idle` | Пустая очередь, заданные wait/poll | wait calls, normal vs client timeouts, wall time, estimated polls; отсутствие overlapping wait как отдельный regression после fix |
| `claim_race` | 2+ агента, 1 задача, deterministic delay | Ровно 1 winner, conflicts, backoff, bytes и время проигравшего |
| `role_route` | Registered analyst/developer, typed + general tasks | Только compatible candidate; generic не wildcard; session mismatch/drain без мутации |
| `model_success` | Fake adapter для CI, затем 1 real smoke | Loop/evidence/usage mapping; fake не даёт token KPI |
| `recovery` | Crash holder, task TTL=60 s, compatible peer | Нет claim до expiry, один reclaim, system comment, reconcile, no exactly-once claim |
| `handoff` | Same-role release; cross-role после contract slice | Три latency intervals, claim cleanup, result/owner валидны |
| `acceptance` | Agent completed, человек подтверждает позже | Runner не ждёт; MCP не меняет accepted; acceptance отдельно |

Для повторяемости fixture фиксирует subjects/descriptions размеров small/medium/large, priorities, owners, blocked_by и число задач. Нельзя сравнивать пустую очередь с large project и называть разницу эффектом оптимизации runner.

### 7.2. Методика сравнения

1. Зафиксировать binary commit/build, config, hardware/os, сценарий и версии prompt/tool bundle.
2. Отдельно измерять cold startup и warm repeated tasks.
3. Для детерминированного POC сделать серию повторов, сообщить median/p95; один текущий probe-run не baseline.
4. Для LLM прогонять одинаковые versioned eval fixtures, A/B варианты чередовать, успех и evidence оценивать независимо от latency.
5. Не агрегировать provider-reported и estimated tokens в одну серию.
6. Сохранять failures и conflicts в знаменателе стоимости/времени: «стоимость успешной задачи» = полная стоимость всех попыток / число валидно завершённых задач.
7. Оптимизацию принимать только при сохранении correctness/recovery/human-acceptance инвариантов. Заранее выдуманные «−30% tokens» не являются критерием; численный порог назначается после baseline.

Минимальный summary:

```json
{
  "scenario": "single_success",
  "variant": "baseline|narrow_context|...",
  "runs": 0,
  "successes": 0,
  "wall_ms_p50": null,
  "wall_ms_p95": null,
  "mcp_response_bytes_total": 0,
  "task_wait_calls": 0,
  "store_polls": null,
  "store_polls_estimate": null,
  "retries": 0,
  "conflicts": {},
  "handoff_latency_ms_p50": null,
  "token_usage_status": "not_applicable",
  "provider_usage": null
}
```

## 8. Приоритетные вертикальные срезы

### Срез 1. Instrumentation + воспроизводимый baseline

**Изменение:** structured trace и byte/RPC/latency учёт в runner, harness поверх текущего POC; никаких новых транспортов.

**Тесты:** single success, idle, claim race; сырые байты сходятся с encoded lines; normal timeout отделён от client timeout; `tokens=not_applicable`; temp cleanup и неизменность live paths.

**Done:** можно ответить, сколько RPC, bytes, conflicts и wall time уходит на фиксированную задачу/idle период. Exact store polls остаются `null`, а не выдумываются.

### Срез 2. Один реальный model adapter + узкий loop

**Изменение:** один configured provider, один role-aware worker, bounded model/tool loop, narrow facade, compact current-task context и evidence validator. Claim/register/heartbeat остаются harness operations.

**Тесты:** fake adapter покрывает unknown tool, invalid args, malformed result, denial, tool error, budget exhaustion, missing usage и successful completion. Отдельный явно запускаемый real smoke фиксирует фактические usage, если provider их вернул.

**Done:** одна реальная маленькая задача завершена на temp data с evidence; отчёт показывает model latency, prompt bytes и provider usage без подмены proxy фактическими tokens.

### Срез 3. Role-aware lifecycle и context/caching эксперимент

**Изменение:** полный register/session/heartbeat/drain/deregister lifecycle, роль-специфичные tool bundles, JIT comments/project context и versioned prompt bundle.

**Тесты:** матрица compatible/incompatible roles, active/expired/draining/stale session, `general` compatibility, bounded comments, сохранение constraints после compaction, deterministic tool order.

**Done:** два независимых специалиста получают только свои задачи; A/B baseline показывает изменение model input/usage и success на тех же fixtures. Узкий model bundle не ошибочно записывается как уменьшение MCP `tools/list` response.

### Срез 4. Recovery и экономный heartbeat

**Изменение:** heartbeat во время model/tool blocking, stdin write serialization, checkpoint/reconcile, классифицированные retries и graceful release.

**Тесты:** длинный model call сохраняет lease; crash не даёт раннего перезахвата; TTL=60 даёт один reclaim с system audit; unknown outcome не дублирует comment blindly; heartbeat failures и lock timeouts видимы.

**Done:** измерены heartbeat overhead и recovery latency. Старый writer явно обозначен незакрытым риском, если store fencing ещё не реализован.

### Срез 5. Handoff + человеческая приёмка

**Изменение:** сначала same-role release и explicit handoff request. Только при доказанной потребности — согласованная атомарная store/MCP handoff operation с holder+lease проверкой; fencing отдельно по O5.

**Тесты:** нет окна `release + update` для cross-role, claim очищен, owner/type валидны, result/evidence сохранены, старый writer отклонён на выбранном уровне защиты, `human_accepted=false` после agent completion и UI-only accept работает отдельно.

**Done:** handoff latency разложена на request→ready и ready→claim; agent run не включает ожидание человека.

## 9. Какие улучшения проверять первыми

1. **Убрать overlapping long-poll после client timeout.** Ожидаемый эффект: меньше паразитных snapshots и предсказуемый idle wall time. Доказательство: in-flight count не растёт, polls/bytes на idle minute снижаются без роста ready→candidate latency.
2. **Сузить model-facing tools и контекст.** Ожидаемый эффект: меньше prompt bytes, input tokens и неверных tool calls. Доказательство: A/B на одних eval tasks при не снизившемся evidence-valid success.
3. **Не дублировать result в финальном comment.** Ожидаемый эффект: меньше MCP/storage bytes и последующий context. Сохранить короткий human-visible completion marker.
4. **Настроить poll/timeout по данным.** Более редкий poll снижает reads, но увеличивает detection latency. Выбирать точку по polls/s и p95 ready→candidate; не вводить event-файл только из-за предположения о нагрузке.
5. **Добавить heartbeat и checkpoint там, где задачи реально приближаются к lease.** Это прежде всего reliability improvement; его цена — дополнительные writes/lock contention, которую нужно измерить, а не скрыть.
6. **Stable prefix + deliberate compaction.** Принимать только по provider cache usage/TTFT/cost и retention eval. Сама по себе более короткая history не доказывает более дешёвый запрос.

## 10. Риски и открытые решения

| Риск | Последствие | Необходимое сдерживание |
|---|---|---|
| POC принят за LLM baseline | Ложные выводы о tokens/качестве | Явный `usage_status`; real adapter и versioned evals |
| Token proxy принят за usage | Ошибочная экономия и pricing | Provider usage отдельно; tokenizer/version для estimate; missing ≠ 0 |
| Client wait timeout порождает параллельные waits | Рост reads, поздние orphan responses | Timeout > wait + margin; in-flight/recovery policy и regression test |
| Нет heartbeat/fencing | Перезахват и перезапись результата старым процессом | Heartbeat/checkpoints; holder+lease в lock; O5 для replay/fencing |
| Cross-role handoff через две операции | Чужой claim в промежутке, stale claim при testing | Не автоматизировать до атомарной дельты |
| At-least-once внешних действий | Повторный side effect после recovery | Идемпотентность внешней системы, reconcile, никаких exactly-once обещаний |
| Heartbeat слишком частый | Lock contention и запись полного JSON | TTL/interval experiment, метрики lock/storage latency |
| Long-poll много агентов | Disk amplification | Сначала exact polls/read bytes; event file только при доказанной деградации |
| Нет eligible agent / циклы blockers | «Нет работы» ошибочно выглядит как «всё готово» | Отдельная read-only diagnostics позже; не строить dispatcher |
| Самозаявленные roles | Ложное ощущение security boundary | Считать routing локальной политикой, не authentication |
| Trace раскрывает задачи/secrets | Утечка чувствительного контекста | Только metadata/hash/bytes, redaction, ограниченное хранение |
| Ожидание human acceptance блокирует runner | Рост wall time и tokens без работы | Completed + evidence завершают run; accept отдельным событием |
| Оптимизация ухудшает качество | Дешевле, но результат непригоден | Success/evidence/recovery gates вместе с cost/latency |
| Расхождение spec/as-built | Несовместимый adapter | Сигнатуры из кода; отдельная согласованная корректировка спецификаций |

## 11. Рекомендуемое решение

Развивать `tasks/bus_agent.py` как тонкий измеримый harness вокруг существующего stdio MCP, а не строить параллельную инфраструктуру. Сначала structured baseline, затем один реальный adapter с узкими tools и evidence, после этого role-aware multi-process eval, recovery и только при необходимости атомарный handoff/fencing в store.

До первого real model smoke корректный отчёт должен прямо говорить: **модель не подключена, фактические tokens/cache/cost не измерены**. Это ограничение не мешает уже сейчас измерить и улучшить MCP bytes, wait behavior, conflicts, retries, wall time, порядок событий и handoff/recovery latency.

## Дополнение от 17 декабря 2026 года

Приведённый выше вывод относится к прежней проверке шины. В [сравнении моделей](model-comparison.md) есть отдельный живой прогон с двумя локальными Qwen и DeepSeek Flash. Измерены переданные провайдером токены и ответы на контрольных примерах. Цены по отдельным вызовам неизвестны. По этой выборке нельзя делать выводы об экономии на реальном проекте.

Для очередной проверки начните с `agent team PROJECT --critical-path --id N` и `agent stats PROJECT`. Открытые вопросы, владение задачей и отдельные интервалы ожидания различаются. Реакцию на отказ и на потерю связи можно проверить без провайдера через `python scripts/probe_team_insights.py --real-expiry`. Методика и ограничения описаны в [исследовании Hydra](hydra-research.md).
