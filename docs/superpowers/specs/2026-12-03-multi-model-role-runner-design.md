# Дизайн: мультимодельный ролевой раннер taskcraft

Дата: 2026-12-03. Статус: **согласован**. Выбранный подход: №1 (раннер поверх headless Qwen Code).

Решения владельца: конфиг глобально `~/.taskcraft/models.json`; локальный smoke симулируется fake-провайдером (chat-модель пока не скачиваем); при `outcome=done` раннер переводит задачу в `completed`.

Локальный кандидат на будущее (проверено 2026-12-03): установлен Strata (`strata` в PATH), OpenAI-совместимый API `http://127.0.0.1:8080/v1`. Из каталога на RTX 3090 24GB / RAM 16GB реалистичен Inkling-2-Mini SQ-10 (download 10.5 GB, model 11.7 GB, engine usable); Qwen3.8-Flash/Coder требуют ~58–64 GB и для этой машины не подходят. SQ-10 скачан, но запуск на этой машине не удался: 32k/16k — CUDA OOM, 8k + `vram-experts-gb=4` — `[InkHybrid] host expert arena … (avail≈3.4 GB)`, повтор даёт тот же результат. Причина — мало свободной RAM под expert offload при текущей загрузке машины; для локального smoke нужно освободить память или более лёгкий рантайм. Решение: локальную ветку в P1–P3 симулируем fake-провайдером, Strata остаётся целью P4.

## 1. Зачем

 taskcraft уже умеет маршрутизировать работу «задача → роль»: `work_type` детерминированно задаёт допустимые роли, реестр `agents.json` подтверждает роль/сессию, claim/lease дают атомарный захват. Но роль не связана с моделью: все агенты фактически работают на той модели, которую им случайно выдали при запуске. Из-за этого нельзя осознанно разложить работу по уровням — локальная модель для черновой/проверяемой работы, дешёвая для рутины, сильная для сложной разработки — и нельзя пережить 429/5xx без ручного перезапуска.

Цель: сделать taskcraft инструментом, который по роли задачи сам выбирает модель (включая локальную OpenAI-совместимую), выполняет работу через готовый агентский движок и честно фиксирует, какая модель что сделала. Человек ставит задачу и принимает результат; модели и fallback — забота раннера.

## 2. Цели, не-цели, анти-цели

**Цели**

1. Единый контракт `роль → упорядоченная цепочка моделей → fallback`, пригодный для локальных, бесплатных и платных моделей.
2. Запуск реальной работы по задаче без ручной сборки env/настроек под каждую модель.
3. Наблюдаемость: в задаче видно запрошенную роль, выбранную модель, попытки, причину fallback, итог.
4. Секреты не попадают в конфиг-файлы задач, журналы, trace и промпты; бесплатным/локальным моделям не передаются лишние env.

**Не-цели первого среза**

- Нативный LLM tool-loop внутри taskcraft (правки файлов, shell, approvals) — его даёт Qwen Code.
- Центральный диспетчер/демон, сетевой режим, multi-host.
- Автоматический выбор owner, изменение `work_type`, cross-role handoff одной карточкой.
- Точный биллинг. Usage берём из отчёта движка, неизвестное остаётся `null`, а не нулём.

**Анти-цели**

- Молча подменить модель и выдать результат за работу запрошенной.
- Хранить API-ключи в `models.json`, `tasks.json`, комментариях или логах.
- Переписать существующие claim/registry/workflow контракты.
- Гонять credentials/клиентские данные через free/local endpoint без явного разрешения.

## 3. Ограничения и факты

- База: Rust, один бинарь `taskcraft-cli`; `tasks.json` — источник истины; `agents.json` — identity/role; `work_type` — роль работы. Новый слой аддитивен.
- Qwen Code 0.29.3 проверен: есть `--bare`, `--model`, `--fallback-model`, `--auth-type openai`, `--openai-base-url`, `--openai-api-key`, `--mcp-config`, `--output-format json`, `--json-schema`, `--max-wall-time`, `--max-tool-calls`, `--approval-mode yolo`, `--system-prompt`/`--append-system-prompt`, `--session-id`. `QWEN_HOME` изолирует настройки (подтверждено исходниками `B:\code\qwen-code`).
- **P2 smoke-факт:** `--bare` игнорирует `modelProviders` из settings.json. Endpoint передаётся флагом `--openai-base-url`, ключ — env `OPENAI_API_KEY` (значение копируется из `api_key_env`, в argv не попадает). `QWEN_HOME` остаётся для изоляции сессий. `--json-schema` оказался нестабилен (модель иногда отвечает текстом, Qwen выходит 1), поэтому раннер парсит финальный `result` и извлекает JSON-объект из текста; при отсутствии JSON outcome считается `done`.
- `--exclude-tools` подтверждён как enforcement: модель получала отказ permission policy на `task_update`/`agent_heartbeat`. Реальный smoke пройден на OpenRouter `deepseek/deepseek-v4.1-flash-1017`; QwenCloud Token Plan на момент smoke исчерпан (429).
- `--fallback-model` Qwen работает только внутри одного auth/baseUrl, поэтому fallback **между провайдерами** остаётся ответственностью taskcraft.
- На машине есть LM Studio (`lms.exe`), но локальный сервер не запущен и chat-модели не скачаны (только embedding). Живой локальный smoke требует скачивания модели — отдельное согласование.
- Существующие docs (`docs/agent-workflow-effectiveness.md`, `docs/multi-agent-architecture.md`) требуют тонкий harness поверх MCP stdio, без параллельного оркестратора. Дизайн им следует.

## 4. Рассмотренные подходы

| Подход | Плюсы | Минусы | Решение |
|---|---|---|---|
| **1. Раннер поверх headless Qwen Code** | Готовые file/shell/MCP tools, approvals, sandbox; локальные модели через OpenAI-совместимый API; маленькие аддитивные изменения taskcraft | Нужен установленный `qwen`; cold start на задачу; разбор вывода CLI | **Выбран** |
| 2. Нативный LLM tool-loop в Rust | Полный контроль usage/cost/fallback, один бинарь без внешних CLI | Переписывание coding-agent инструментов и sandbox; противоречит принятой архитектуре тонкого раннера | Отклонён для текущего этапа |
| 3. Только резолвер `роль → модель` | Минимальный объём, быстрая польза для текущих скриптов | Нет lifecycle задачи, fallback и учёта результата в taskcraft | Становится первым срезом подхода 1 |

## 5. Контракт: роль → модель → fallback

### 5.1. Файл конфигурации

Один JSON-файл, по умолчанию `%USERPROFILE%\.taskcraft\models.json` (Windows) / `~/.taskcraft/models.json`. Переопределение: `--model-config <path>` или `TASKCRAFT_MODELS`. Отсутствие файла — понятная ошибка только для команд, которым он нужен (`model *`, `agent run`); остальные команды taskcraft работают как раньше.

```json
{
  "version": 1,
  "providers": {
    "lmstudio": {
      "kind": "openai",
      "base_url": "http://127.0.0.1:1234/v1",
      "api_key_env": null,
      "timeout_s": 300
    },
    "qwencloud": {
      "kind": "openai",
      "base_url": "https://token-plan.maas.qwencloudapi.com/compatible-mode/v1",
      "api_key_env": "QWENCLOUD_TOKEN_PLAN_API_KEY",
      "timeout_s": 300
    },
    "openrouter": {
      "kind": "openai",
      "base_url": "https://openrouter.ai/api/v1",
      "api_key_env": "OPENROUTER_API_KEY",
      "timeout_s": 300
    }
  },
  "models": {
    "local-coder": {
      "provider": "lmstudio",
      "model": "qwen2.5-coder-7b-instruct",
      "tier": "local",
      "context": 32768
    },
    "deepseek-flash-free": {
      "provider": "openrouter",
      "model": "deepseek/deepseek-chat-v3.1:free",
      "tier": "free",
      "context": 65536
    },
    "deepseek-pro": {
      "provider": "openrouter",
      "model": "deepseek/deepseek-v4-pro",
      "tier": "strong",
      "context": 131072
    }
  },
  "roles": {
    "developer": {
      "chain": ["local-coder", "deepseek-flash-free", "deepseek-pro"],
      "max_attempts": 3,
      "fallback_on": ["capacity", "timeout", "server", "transport"]
    },
    "tester": {
      "chain": ["local-coder", "deepseek-flash-free"],
      "max_attempts": 2,
      "fallback_on": ["capacity", "timeout", "server", "transport"]
    },
    "analyst": {
      "chain": ["deepseek-pro"],
      "max_attempts": 1,
      "fallback_on": []
    }
  },
  "defaults": {
    "chain": ["deepseek-flash-free"],
    "max_attempts": 1,
    "fallback_on": ["capacity", "timeout", "server", "transport"],
    "max_wall_time": "20m",
    "max_tool_calls": 200
  }
}
```

Правила файла:

- `providers.*.kind`: в первом срезе только `openai` (OpenAI-совместимый chat/completions). `api_key_env` — **имя** переменной окружения, не значение. `null` допустим для локального endpoint без ключа.
- `models.*.tier`: `local | free | cheap | strong`. `local` обязан указывать на loopback (`127.0.0.0/8`, `::1`, `localhost`); `free` — удалённый бесплатный; `cheap`/`strong` — платные уровни. Tier нужен политике и отчётам, а не «качеству».
- `roles`: ключи — существующие worker-роли (`leader`, `manager`, `analyst`, `designer`, `developer`, `tester`, `agent`). Роль без записи использует `defaults`.
- `chain`: непустой список алиасов моделей, порядок = приоритет. Дубликаты запрещены.
- `max_attempts`: 1..=длина chain. Повтор той же модели не делается: одна попытка = одна модель из chain.
- `fallback_on`: подмножество `capacity` (429/503/529), `timeout`, `server` (5xx), `transport` (connection/DNS/TLS), `context` (превышен контекст — можно перейти к модели с большим окном). Ошибки `auth` (401/403), `bad_request` (400), `policy` (запрет локальной политики) fallback не вызывают.

### 5.2. Резолвер

`resolve(role) -> Vec<ResolvedModel>` возвращает цепочку, где каждый элемент уже содержит `alias`, `tier`, `provider_id`, `kind`, `base_url`, `api_key_env`, `model`, `context`, `timeout_s`. Неизвестная роль не ошибка: используется `defaults`. Ошибка только при битой ссылке/схеме.

`classify(exit_code, stderr, http_status?) -> ErrorClass` — чистая функция, покрытая тестами. Признаки: 429/503/529 → `capacity`; 5xx → `server`; exit 55/`max-wall-time`/`max-tool-calls` → `timeout`; connection/DNS/TLS → `transport`; 401/403 → `auth`; 400 → `bad_request`; превышение контекста → `context`. Неизвестная ошибка → `unknown`: fallback не выполняется, задача освобождается с диагностикой (никаких бесконечных повторов).

Инвариант: фактическая модель каждой попытки записывается в комментарий задачи и trace; итог содержит `requested_role`, `chain`, `attempts[{model, error_class, duration_ms}]`, `final_model`. Молчание о fallback запрещено.

### 5.3. Безопасность

- Ключ читается из env только в момент запуска и передаётся дочернему процессу через env (`api_key_env` пробрасывается как есть; для Qwen дополнительно формируется изолированный `QWEN_HOME`). В файлы taskcraft ключ не пишется.
- В trace/stderr/комментарии ключ не попадает; при запуске дочернего процесса командная строка не содержит ключа (используем env, не `--openai-api-key`).
- `local`/`free` модели по умолчанию получают очищенное окружение: только системно необходимые переменные + `TASKCRAFT_*` + `QWEN_HOME`; `api_key_env` для local отсутствует. Для `cheap/strong` пробрасывается только их собственный `api_key_env`.
- `tier=local` — только loopback; `tier=free` не используется для задач/проектов с меткой `sensitive` (метка — следующий срез; в первом срезе запрет фиксируется как требование к политике перед добавлением такой метки).
- Дочерний агент запускается с `--approval-mode yolo` только в явно указанном `--workdir`; runner не делает commit/push/merge и не меняет data-dir вне обычных store-операций.

## 6. Раннер: `taskcraft agent run`

### 6.1. CLI

```text
taskcraft-cli agent run [project]
  --role <role>                 роль работы (обязательна)
  --agent-id <id>               стабильный id; default: run-<role>-<pid>
  --task <id>                   конкретная задача; иначе wait/claim по роли
  --model-config <path>         default: env/стандартный путь
  --qwen-bin <path>             default: qwen из PATH
  --workdir <dir>               default: cwd; каталог, где агент работает с кодом
  --once                        обработать не больше одной задачи и выйти
  --dry-run                     показать резолв и команду запуска, не стартуя модель
  --lease-ttl <sec>             task lease, default 600
```

`--role` обязательна и должна совпадать с `work_type` задачи по существующей матрице. Runner не понижает typed-задачу до `general` и не меняет owner/work_type.

### 6.2. Жизненный цикл одной задачи

1. Загрузить и провалидировать конфиг; `resolve(role)`; при `--dry-run` вывести цепочку и остановиться.
2. `agent_register` с ролью и capabilities; получить `session_id`. Без `--task` раннер поллит `task_next_with_session` (тот же store-контракт, что у `task_wait`): typed-задачи отбираются по зарегистрированной роли, `general` доступен любой worker-роли по действующей семантике. Флаг `--require-owner` (default `false`) переключает открытую очередь/персональные назначения; при `true` берутся только `owner=null` или `owner == agent_id`, поэтому для назначенных задач нужен стабильный `--agent-id`. С `--task` выбор пропускается, но claim всё равно проверяет роль/сессию/owner.
3. `task_claim` с `session_id`. Для typed-задачи store повторно проверит роль/сессию. Карточки verified workflow (установлен `workflow`) в P1–P3 **не обрабатываются**: без `--task` они пропускаются до claim, с `--task` — ошибка с указанием использовать `task_workflow`; отдельный срез поддержки возможен позже.
3a. Fallback-попытка продолжается в том же `--workdir` без отката: изменения предыдущей попытки сохраняются, попытки и их модели фиксируются отдельно. Изоляция попыток через git worktree — отдельная опция после P3.
4. Собрать prompt: краткий role-contract + `project/task_id/subject/work_type` + требование прочитать задачу через MCP `task_get`, выполнить работу в `--workdir`, вернуть структурированный итог (summary, изменённые пути, команды/проверки, риски). Description/comments в prompt не дублируем — агент читает их через MCP.
5. Для каждой попытки из цепочки (в пределах `max_attempts`):
   - создать временный `QWEN_HOME` (изоляция сессии) с вспомогательным `settings.json`; фактические endpoint/key передаются флагами/env, потому что `--bare` игнорирует `modelProviders`;
   - сформировать `--mcp-config` с сервером taskcraft: текущий `taskcraft-cli.exe mcp` + `TASKCRAFT_DATA_DIR`;
   - ограничить модель read-mostly поверхностью MCP через `--exclude-tools` (точные имена сверить при реализации): lifecycle (`task_claim/release/heartbeat/update/workflow/review`, `agent_*`, создание задач) остаётся за harness; модели нужны `task_get`, `task_list`, `task_comments_read`, `task_comment_add`, `project_get`, `journal_read`. Это enforcement, а не просьба в prompt; если `--exclude-tools` не покрывает MCP-имена, добавляется read-only режим MCP-сервера (полный набор остаётся 24, read-only — отдельная поверхность);
   - запустить `qwen --bare --approval-mode yolo --auth-type openai --openai-base-url <base_url> --model <model> --output-format json --max-wall-time <...> --max-tool-calls <...> --mcp-config <...> --exclude-tools <lifecycle-tools> --append-system-prompt <role-contract> <prompt>` с cwd=`--workdir`, env: очищенное окружение + `OPENAI_API_KEY` (значение из `api_key_env`) + `QWEN_HOME`;
   - параллельно heartbeat регистрации и task lease (период ≈ TTL/3);
   - разобрать финальный `result` из JSON-вывода; если в тексте есть JSON-объект `{outcome, summary, checks[], risks[]}` — использовать его, иначе `outcome=done` и текст как summary. Финальный result message авторитетен даже при ненулевом exit после него (например, после denied tool call).
6. `outcome=done`: записать `result` (summary/evidence/final_model/attempts), комментарий с моделью, `task_update status=completed`. `outcome=blocked|failed` (если модель вернула JSON с таким outcome): release с комментарием-диагностикой (без fallback — это не инфраструктурный сбой). Fallback выполняется только по классам из `fallback_on`; механический evidence-validator — отдельный срез. `human_accepted` не трогаем.
7. Неуспех с fallback: комментарий «модель X: класс ошибки, переключаюсь на Y», следующая попытка. Неуспех без fallback/исчерпаны попытки: комментарий с диагностикой + `task_release` (задача снова `pending`).
8. `agent_drain`/`agent_deregister`; временный `QWEN_HOME` удалить. Процесс выходит 0 при штатной обработке (включая «нет работы»), ненулевой — при ошибке конфигурации/инфраструктуры.

Heartbeat не показывается модели; claim/complete/release делает harness, не текст модели. Модель работает только с задачей и репозиторием через свои tools.

### 6.3. Границы ответственности

- Harness: register/wait/claim/heartbeat/release/complete, выбор модели, fallback, trace, секреты.
- Модель: чтение задачи, изменения в `--workdir`, проверки, итоговый текст.
- Store: единственный арбитр claim и роль/сессия; runner не обходит его проверки.

## 7. CLI моделей и тесты

```text
taskcraft-cli model list [--model-config <path>] [--json]
taskcraft-cli model resolve <role> [--model-config <path>] [--json]
taskcraft-cli model check [--model-config <path>] [--probe]
```

- `model list`: провайдеры, модели, tier, роли и цепочки; ключи не печатаются (только имя env и факт наличия значения).
- `model resolve <role>`: полная цепочка после резолва; неизвестная роль → defaults.
- `model check`: схема, ссылки, loopback для local, наличие env для провайдеров; `--probe` — необязательный HTTP-запрос к `base_url` (без генерации) с таймаутом.

Тесты:

1. Unit: парсинг/валидация конфига, битые ссылки, дубликаты, `local` не loopback, `max_attempts`, defaults, `classify` по таблице признаков, резолв цепочки.
2. Integration без сети: fake `qwen` (скрипт, имитирующий успех/429/5xx/таймаут/битый JSON) — проверка lifecycle, heartbeat, fallback, release, отсутствия секретов в файлах/комментариях.
3. Существующие `cargo test` и probe-скрипты не регрессируют; MCP tool count остаётся 24.
4. Ручной smoke (после согласования): одна реальная облачная модель; локальный smoke — после скачивания chat-модели в LM Studio.

## 8. Поэтапный план

| Срез | Содержание | Критерий приёмки |
|---|---|---|
| P0 | Этот документ, `src/models.rs`, `model list/resolve/check`, unit-тесты | Контракт реализован, резолв/классификация проверены без сети |
| P1 | `agent run --dry-run`, fake-qwen integration, register/wait/claim/heartbeat | Одна задача проходит lifecycle на fake-qwen; fallback по классам ошибок |
| P2 | Реальный `qwen --bare` на одной облачной модели, запись result/attempts, release при ошибке | Реальная задача завершена, в задаче видна модель и попытки |
| P3 | Fallback между разными провайдерами, trace JSONL, `model check --probe` | 429/5xx первой модели не роняют задачу; trace полон |
| P4 | Локальный пресет LM Studio/Ollama + инструкция, `model init` с пресетами local/free/paid | Локальная chat-модель выполняет задачу без ключей |

## 9. Что оставлено билдеру

- Точная форма `settings.json` для изолированного `QWEN_HOME` под текущую версию Qwen (сверить при реализации, не ломая запуск).
- Формат trace JSONL и человекочитаемых комментариев.
- Внутреннее разбиение модулей (`models.rs`, `runner.rs`) и имена helper-функций.
- Таймауты probe и точные тексты ошибок в стиле существующих store-ошибок.
- `--json-schema` проверен в P2 и отклонён: synthetic `structured_output` нестабилен (модель может ответить текстом, Qwen выходит 1). Используется `--output-format json` + извлечение JSON-объекта из финального текста.

## 10. Открытые вопросы к владельцу

1. Где держать конфиг по умолчанию: глобально `~/.taskcraft/models.json` (предложение) или в data-dir рядом с проектами? Влияет на переносимость и изоляцию проектов.
2. Можно ли скачать локальную chat-модель в LM Studio для smoke (сотни МБ — единицы ГБ), и какую предпочитаете? Без этого локальная ветка проверяется только fake-провайдером.
3. Автозавершение задачи раннером при `outcome=done` (`completed`) или остановка в `review`/ожидание человека? Предложение: `completed`, как сейчас у агентов; человек подтверждает отдельно. От этого зависит, считается ли self-report модели с записанными checks достаточным для закрытия.

## 11. Решения по итогам builder-check

Свежий ревьюер читал документ без контекста беседы. Его вопросы и решения:

| Вопрос | Решение |
|---|---|
| Verified workflow карточки | Вне P1–P3: пропуск до claim / ошибка при `--task`; поддержка отдельным срезом (добавлено в §6.2). |
| Состояние `--workdir` между fallback-попытками | Продолжаем в том же дереве без отката; изоляция через worktree — после P3 (добавлено в §6.2). |
| Контракт выбора работы | `--require-owner` default false; typed по роли регистрации, general по действующей семантике; стабильный `--agent-id` для назначенных; lifecycle через `Store` напрямую, не через MCP (§6.2). |
| Может ли модель мутировать taskcraft | Нет: read-mostly MCP через `--exclude-tools`, fallback на read-only режим сервера, если исключение по именам не сработает (§6.2 шаг 5). |
| Что считается успехом | `outcome=done` по JSON-схеме + exit 0; `blocked/failed` → release без fallback; fallback только инфраструктура. Механический evidence-validator — отдельный срез (§6.2 шаг 6). Остаётся вопрос владельцу №3. |