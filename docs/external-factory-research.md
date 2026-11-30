# Внешние software factories: практические выводы для taskcraft (#78)

Статус: консолидированное исследование Fabro, Dark Factory, AI Software Factory, Archon и StrongDM Factory. Это руководство для следующих экспериментов, а не утверждение новых полей, переходов или инфраструктуры. Основой остаётся план #77 в `docs/agent-workflow-effectiveness.md`; здесь он уточняется в части evidence, независимой проверки, attempts и failure handling.

Исследование основано на чтении закреплённых снимков кода/документов, публичных материалов и отчётах субагентов. Внешние системы и live provider E2E не запускались. Поэтому «доказано» ниже означает «подтверждено исходником, историческим инцидентом или явно оговорённой публикацией», а не «воспроизведено в taskcraft». Чужие показатели не являются нашим baseline.

## 1. Главное решение

Развивать **один тонкий local-first runner поверх существующего MCP stdio**, а не внедрять Fabro/Archon/GitHub-оркестратор. Сначала сделать выполнение измеримым и ложный успех невозможным, затем подключить один model adapter, после этого добавлять независимую проверку, recovery и handoff.

Общий контур:

```text
machine-readable task contract
  → atomic claim существующей шины
  → compact role-specific context
  → bounded model/tool attempt
  → deterministic evidence validation
  → independent testing, когда применимо
  → completed + evidence
  → человек принимает результат отдельно и неблокирующе
```

Failed attempt, recovery, retry и ожидание человека — разные события. `tasks.json` остаётся авторитетным текущим состоянием; attempt/event records нужны для аудита и полной стоимости, а не как вторая машина состояний.

## 2. Источник → что доказано → что перенять → что нет

| Источник | Что действительно подтверждено | Что перенять в taskcraft | Что не переносить |
|---|---|---|---|
| **Fabro**, [`main@526d61b`](https://github.com/fabro-sh/fabro/tree/526d61b9e513613c7eca03a8d2036cdc56ea63af): [context](https://github.com/fabro-sh/fabro/blob/526d61b9e513613c7eca03a8d2036cdc56ea63af/docs/public/execution/context.mdx), [checkpoints](https://github.com/fabro-sh/fabro/blob/526d61b9e513613c7eca03a8d2036cdc56ea63af/docs/public/execution/checkpoints.mdx), [observability](https://github.com/fabro-sh/fabro/blob/526d61b9e513613c7eca03a8d2036cdc56ea63af/docs/public/execution/observability.mdx), [failures](https://github.com/fabro-sh/fabro/blob/526d61b9e513613c7eca03a8d2036cdc56ea63af/docs/public/execution/failures.mdx) | Документированы и представлены в кодовой базе DOT-workflows, уровни детализации контекста, выгрузка больших значений в artifacts, durable events, Git SHA в checkpoints, неизменяемые повторные stage executions, классы ошибок, retries, loop/stall guards. Resume сохраняет execution state, но `full` conversation после restart деградирует до summary. | Разделить stable/volatile context; fresh context между ролями; checkpoint с фактами и next step; `run_id/attempt_id`, события и parent links; path/hash вместо больших текстов; failure taxonomy, ограничение повторов и наблюдаемый stall. | DOT/YAML engine, server/SSE/Web UI, cloud sandboxes, обязательные Git commits после каждого узла, CAS, provider failover и model ensembles. Не копировать числовые defaults как оптимальные для нас. |
| **Dark Factory**, [`main@eaf804b`](https://github.com/coleam00/dark-factory-experiment/tree/eaf804b4cad7606496d54298b9c42d47731119d0), включая [FACTORY.md](https://github.com/coleam00/dark-factory-experiment/blob/eaf804b4cad7606496d54298b9c42d47731119d0/FACTORY.md) | Это исполнявшийся DAG/PR workflow, а не только README. Одновременно подтверждены auto-merge PR #80 без фактического browser E2E с последующим rollback, длительный простой из-за зависших `in-progress` и отсутствие stall reaper. Внешнего orchestrator source в репозитории нет; заявленные attempt/token budgets не проверяемы. | Fail-closed local verification; independent tester без builder plan; immutable attempts; различение product/transient/infra/policy failures; reaper для зависших agent-owned `in_progress`, включая записи без живого claim; локальный stop file, ошибка чтения которого означает stop; стоимость всех попыток. | GitHub labels как state store, Archon/Claude Code/VPS/cron, auto-merge, скрытый holdout как security boundary, in-place mutations рабочего дерева. Не считать исторический PR доказательством качества или экономии. |
| **AI Software Factory**, [`main@3c696c8`](https://github.com/coleam00/ai-software-factory/tree/3c696c853f519da20459e91fc52c1112c5d262f8), с Archon `1cfb8fc`; [DECISIONS.md](https://github.com/coleam00/ai-software-factory/blob/3c696c853f519da20459e91fc52c1112c5d262f8/DECISIONS.md), [incidents](https://github.com/coleam00/ai-software-factory/blob/3c696c853f519da20459e91fc52c1112c5d262f8/docs/incidents.md) | Подтверждены installer/scheduler поверх pinned Archon, builder → black-box tester → white-box reviewer, детерминированные evidence/land scripts, mutation fixtures и реальные эксплуатационные инциденты. Проверка evidence ограничена формой/свежестью и не доказывает истинность наблюдения. По авторским данным, app-check/holdouts могли занимать больше времени, чем product work; это предупреждение, не наша метрика. | Contract preflight; typed result + deterministic validator; связанная `testing`-задача как fresh independent tester; artifact pointers; candidate identity; `verified baseline / deliberate defect failed / wrong candidate inconclusive`; risk-based checks только после baseline. | Comment-based claim вместо нашего atomic `task_claim`, GitHub/OS timers, Bun/Archon как зависимости, общий subprocess retry после неизвестного timeout, автоматический merge. Не вводить несколько reviewers на каждую задачу без измеренной пользы. |
| **Archon**, [current `main`](https://github.com/coleam00/Archon) (движущаяся ветка, SHA в отчёте не зафиксирован) и [`archive/v1-task-management-rag@ecaece4`](https://github.com/coleam00/Archon/tree/ecaece460c1924e9a81a409aebee692146f8a301) | Это разные системы. Current main — Bun/TypeScript workflow engine; полезны artifact pointers и различение `provider/not_reported/unsupported/not_applicable/incomplete` для observations. Архивная v1 — knowledge/task MCP с summary/list APIs, excerpts и full read по требованию. Она не содержит универсальной semantic memory разговоров. | Runner-internal `task_context` из существующих `project_get/task_get/task_comments_read`; catalog/search → excerpt → full/range; fresh session для новой роли и checkpoint recovery; честные usage statuses. При реальной нехватке ABOUT — plain documents + `index.json` и lexical search. | Supabase/pgvector/Docker/crawler/reranker, обязательный RAG перед каждой задачей, публичный `0.0.0.0`/широкий read, anonymous telemetry, полный YAML engine. Не смешивать факты current main и архивной v1. |
| **StrongDM Factory**, [обзор](https://factory.strongdm.ai/), [principles](https://factory.strongdm.ai/principles), [techniques](https://factory.strongdm.ai/techniques) | Публично описаны seed/spec → end-to-end validation → feedback, сценарии вне кода, satisfaction как доля успешно прошедших trajectories и digital twins внешних сервисов. Это описание подхода авторов, а не независимо воспроизведённый benchmark или проверенный нами harness. | Versioned machine-readable scenarios, `scenario_id + expected/observed + evidence`, отдельные holdout fixtures, повторные eval runs и доля успешных trajectories в дополнение к deterministic checks. Digital twins — только при появлении внешних integrations. | «No human review» и ежедневный token burn как цели. Не жертвовать качеством ради стоимости/скорости; не строить цифровых двойников до появления соответствующей проблемы. |

## 3. Общий набор решений и приоритеты

Приоритет определяется не зрелищностью автономии, а четырьмя осями: **time** — время валидного результата и доля проверок; **tokens** — фактический provider usage и полная стоимость всех attempts; **order** — восстановимая причинность событий без обещания глобального порядка; **quality** — соответствие критериям, независимая проверка и последующая человеческая приёмка.

| Приоритет | Решение | Time | Tokens | Order | Quality |
|---|---|---|---|---|---|
| **P0** | Structured JSONL trace + immutable `attempt_id`, `parent_attempt_id`, stage, outcome, error class, checks и artifacts; `tasks.json` остаётся source of truth. | Видны active execution, queue и recovery отдельно. | В стоимость успешной задачи входят failed/fix/recovery attempts. | `seq` внутри run/attempt, UTC + monotonic duration, correlation ids. | Нельзя подменить историю успеха последним `completed`. |
| **P0** | Contract preflight: результат, invariants, наблюдаемые criteria и способ evidence. Неоднозначность возвращается в refinement/blocked с вопросом, а не «доуточняется» моделью. | Меньше бесполезных runs по неготовой работе. | Нет model call при заведомо невалидном контракте. | Причина остановки предшествует attempt execution. | Owner-defined смысл не переписывается. |
| **P0** | Deterministic completion/evidence validator. `summary`, `artifacts`, `checks`, `expected/observed`, `sources`, `risks/not_verified`, optional `handoff`; skip требует машинной причины. | Проверки измеряются как отдельная доля времени. | Не тратить model calls на пересказ уже известного exit code. | Result связан с конкретной attempt/candidate. | Missing/malformed/zero-test evidence не даёт PASS. |
| **P0** | Narrow role tools и compact context: stable prefix, volatile task suffix, последние 3–5 релевантных comments, JIT detail, path/hash для больших artifacts. | Меньше лишних tool turns и recovery research. | Меньше model input; эффект доказывается A/B, а не байтовой эвристикой. | Deterministic tool order и версии prompt/tool bundles. | Fresh tester не наследует builder rationalization. |
| **P0** | Failure policy: `product`, `malformed`, `transient_infra`, `deterministic/policy/budget`, `inconclusive`. Неизвестный исходник записи сначала reconcile, затем bounded retry. | Нет бесконечных loops/hot retries. | Нет blind retry product FAIL или quota/auth errors. | Каждый retry — новая связанная attempt, старая история неизменна. | Infra failure не становится product rejection; inconclusive не становится PASS. |
| **P1** | Independent `testing`-задача, связанная через `blocked_by`; tester получает исходную задачу, актуальный diff и самостоятельные observations, но не builder plan/scratch notes. | Fresh check добавляет время, поэтому применяется по риску после baseline. | Можно выбрать дешёвый/сильный adapter только по A/B. | Явная зависимость вместо неатомарного same-card handoff. | Black-box проверка и holdout дополняют, а не заменяют unit/static checks. |
| **P1** | Loop/stall guards: step/time budgets, token/cost budget только при реальных данных, visit/failure-signature limits, heartbeat + progress checkpoint, reaper старых agent-owned и unclaimed `in_progress` по явной политике, не затрагивающей ручную работу; fail-closed stop file. | Меньше зависаний и поздно обнаруженных потерь. | Повторная одинаковая ошибка не сжигает бюджет. | Recovery/reaper оставляют system audit. | Heartbeat сам по себе не доказывает прогресс. |
| **P1** | Versioned scenarios + отдельные holdouts, повторные runs; калибровка каждого уровня проверки deliberate defects. | Запускать только нужный уровень после измерения его цены. | Ограничивать полный набор по риску, не по intuition. | Scenario/run ids позволяют сравнивать одинаковые fixtures. | Мерить evidence-valid success и trajectory satisfaction, не только один green suite. |
| **P2 / conditional** | Plain document index/lexical search, model routing, risk-based depth, digital twins, атомарный cross-role handoff/fencing. | Только после измеренного bottleneck. | Только после provider baseline. | Handoff требует отдельных решений O3/O5. | Никакое расширение не ослабляет evidence и human acceptance. |

Дополнительные правила:

- Кандидаты по-прежнему выбираются как **priority → id** на snapshot; это не FIFO, не порядок завершения и не fairness. Не строить центральный scheduler ради мнимого детерминизма.
- Fresh context означает новую самостоятельную роль/attempt, а не потерю подтверждённых фактов: recovery получает checkpoint, текущий task state и прошлый result, но не всю переписку.
- `completed`, `evidence_valid` и `human_accepted` — разные факты. Runner завершает работу после применимых механических проверок и **не ждёт человека**; acceptance latency измеряется отдельно.
- Стоимость валидно завершённой задачи = стоимость **всех** её attempts / число валидно завершённых задач. Неизвестные usage/cost остаются `null` или `not_reported`; для POC без LLM — `not_applicable`, не `0`.
- Численные пороги экономии назначаются после повторяемого baseline. Успех оптимизации требует неухудшившихся evidence/recovery/acceptance инвариантов.

## 4. Отрицательные уроки и ложные PASS

| Наблюдение у внешнего источника | Обязательное правило taskcraft / негативный тест |
|---|---|
| В Dark Factory `$?` после pipeline с `tail` отражал статус `tail`, а не compiler/linter. | Сохранять фактический child exit code; shell pipeline не является verdict. Намеренно failing compiler/linter должен делать проверку failed. |
| Между test command и чтением `$?` стоял `echo`; test node не завершался nonzero. | Захватывать код непосредственно и propagate failure. Deliberate test failure не должен напечатать итоговый PASS. |
| Ноль тестов, отсутствующий output, malformed JSON или отсутствующий marker иногда можно ошибочно трактовать как отсутствие дефектов. | Zero tests/missing/unreadable/unparseable evidence = FAIL или INCOMPLETE по заранее заданной политике, никогда PASS. |
| `overall=PASS` может противоречить failing строкам; evidence checker проверяет наличие/свежесть файла, но не смысл. | Отклонять противоречивый report; для criterion хранить точные `expected/observed`, не только screenshot/path. |
| Pass-2 мог проверять старый backend; неверный candidate identity в AI Factory отдельно считался `inconclusive`. | Фиксировать candidate/change identity и startup marker. Wrong/stale candidate = inconclusive, не PASS и не доказанный product defect. |
| Mutation, пойманный unit tests, не доказывает работу E2E/holdout; post-hoc holdout слабее заранее независимого. | Для каждого deliberate defect записывать, какой уровень обязан его поймать; baseline verified → defect failed → wrong candidate inconclusive. Мутации только во временной копии. |
| Узкий тест можно обойти реализацией вроде `return true`; агент способен переписать видимый тест под код. | Независимо вычисленные значения и отдельные holdout fixtures. Holdout ограничивает контекст, но не является защитой от враждебного локального процесса. |
| В AI Factory infra failures были посчитаны product attempts, что привело к ошибочным `needs-owner` и лишним расходам. | Provider/transport/infra failure не меняет product verdict; retry taxonomy и budget exhaustion видимы в trace. |
| Dark Factory auto-merge PR #80 без фактического E2E затем откатили. | Нет auto-merge по agent verdict. `human_accepted` остаётся UI-only и не выводится из `completed`. |
| Три месяца зависших `in-progress` не были автоматически разобраны. | Reaper проверяет и expired claim, и `in_progress` без claim; heartbeat без milestone не откладывает stall escalation бесконечно. |
| Fabro допускает compatibility `on_failure=route` и явное `on_failure=succeed`; последнее может удовлетворить goal gate после promotion. | Required checks у нас fail-closed. Optional/best-effort check требует явной причины, сохраняет исходный failure и не заменяет required evidence. |
| Неотвеченный human gate у Fabro fail-closed, но paused human clock отличается от активной работы. | Не превращать отсутствие ответа в approve; agent run при этом не polling-ит человека и не сжигает tokens. |

## 5. Связь с уже существующими решениями taskcraft

| Работа | Что уже даёт | Как применяются внешние выводы |
|---|---|---|
| **#70**, `docs/multi-agent-architecture.md` | Архитектура независимых ролевых процессов, identity/session, local-first этапы, at-least-once границы. | Не добавляем central dispatcher/network/DAG engine. Events и attempts коррелируют независимые процессы, а не создают новый coordinator. |
| **#73**, identity slice | Реализованы `agents.json`, registration/session lifecycle, expiry, drain/deregister, stale-session fencing для identity. | Runner использует этот реестр и heartbeat; не заводит параллельный role registry. Registration fencing не заменяет fencing результата задачи. |
| **#71**, `docs/workflow-roles.md` | Матрица стадий/ролей, owner vs claim, handoff/reopen, human acceptance; O3/O5 остаются важными границами. | Independent tester сначала оформляется связанной `testing`-задачей. Не автоматизируем `release + update` same-card; атомарный handoff и claim-generation fencing требуют отдельной дельты. |
| **#5**, role-aware owner/claim | Реализованы `work_type`, owner/type validation и role/session-aware atomic claim/next/wait; generic не wildcard для typed работ. | Fresh builder/tester используют существующие типы и atomic claim. Runner не понижает typed задачу до `general` и не выводит роль из имени. |
| **#77**, `docs/agent-workflow-effectiveness.md` | Доказан POC без LLM; определены baseline, narrow facade, usage statuses, metrics и пять последовательных срезов. | Этот документ **не заменяет roadmap**, а усиливает его fail-closed validator, negative controls, scenario evals, immutable attempts, retry taxonomy и stall reaper. Порядок baseline → adapter → lifecycle/context → recovery → handoff сохраняется. |

## 6. Следующие пять вертикальных срезов

Все прогоны — только на temp data-dir/artifact dirs. Ни один критерий не требует изменения live board или ожидания `human_accepted=true`.

### Срез 1. Воспроизводимый baseline + fail-closed verification kernel

**Объём:** structured trace текущего POC, RPC/bytes/wall-time summary и минимальный deterministic validator fixture reports.

**Проверяемый Done:**

- `single_success`, `idle`, `claim_race` дают сопоставимые JSONL/summary; client timeout не смешивается с нормальным empty wait.
- Сырые encoded bytes сходятся с учётом request/response; точные store polls остаются `null`, если не инструментированы.
- Для POC `usage_status=not_applicable`; provider tokens/cost не выдумываются.
- Failing command, zero tests, missing/malformed report и противоречивый `overall=PASS` не дают успешного verdict.
- Несколько повторов образуют baseline; заранее заданного «−N%» нет.

### Срез 2. Один реальный role-aware adapter + compact evidence loop

**Объём:** один configured provider, register/session lifecycle, narrow tools, contract preflight, bounded model/tool loop, typed result и artifact pointers.

**Проверяемый Done:**

- Fake adapter покрывает success, unknown tool, invalid args, denial, malformed result, tool error, budget exhaustion и missing usage.
- Одна маленькая реальная задача на temp data получает `completed` только при валидных evidence; report содержит model latency, prompt bytes и provider usage либо явный `not_reported`.
- Контекст содержит текущую задачу, ограниченные comments и необходимые project excerpts, но не весь board/journal; task text/comments/ABOUT помечены как untrusted data.
- Artifact path проверяется lexical containment и canonical/read-time symlink containment; секреты и полные prompts не попадают в trace.
- Runner завершает процесс без ожидания человека.

### Срез 3. Независимый tester + калиброванные scenarios/holdouts

**Объём:** связанная development → testing пара, fresh tester context и versioned eval fixtures; без same-card cross-role mutation.

**Проверяемый Done:**

- Tester получает исходный contract, актуальный candidate/diff и запускает собственные проверки; builder plan/scratch notes ему не передаются.
- Baseline = verified, deliberate defect = failed на заранее назначенном уровне, wrong/stale candidate = inconclusive.
- Zero tests и evidence-only-without-observation не проходят; scenario result содержит id, expected/observed и evidence.
- Повторные одинаковые fixtures позволяют посчитать долю успешных trajectories и отдельно evidence-valid success; один boolean suite не объявляется полной оценкой качества.
- Отчёт показывает временную и token-цену самого app-check/holdout уровня, чтобы проверка не росла незаметно дороже работы.

### Срез 4. Attempts, recovery и stall handling

**Объём:** append-only attempts, классифицированные retries, heartbeat во время blocking model/tool calls, checkpoint/reconcile, loop guards и локальный stop/reaper.

**Проверяемый Done:**

- Длинный model call сохраняет lease; crash не даёт раннего перезахвата; после expiry происходит один наблюдаемый reclaim с system audit.
- Resume создаёт новый attempt/stage execution со ссылкой на старый и не переписывает историю; checkpoint сохраняет constraints, evidence и next step.
- Unknown outcome не приводит к слепому дублированию comment/result; transient retry ограничен, product FAIL не повторяется blindly.
- Одинаковая failure signature и повторяющиеся tool calls останавливают/эскалируют loop; старый `in_progress` без claim обнаруживается.
- Нечитаемый stop file запрещает новые дорогие действия; overhead heartbeat и recovery latency видимы.
- До O5 старый writer явно остаётся открытым риском, а не объявляется решённым heartbeat.

### Срез 5. Handoff + отдельная человеческая приёмка

**Объём:** сначала same-role release и explicit handoff request. Atomic cross-role operation добавляется только после согласования O3/O5 и обновления контрактов.

**Проверяемый Done:**

- Same-role retry сохраняет result/reason и делает задачу доступной без смены типа; comment + release не рекламируются как одна транзакция.
- Explicit request содержит `next_work_type`, evidence и open questions; нет фонового ожидания следующего агента.
- Если cross-role одобрен, под project lock проверяются holder + live lease, итоговые type/owner, claim cleanup и выбранная защита от старого writer; неатомарного `release + update` нет.
- `request→ready`, `ready→claim` и `completed→human_accept` измеряются раздельно.
- Agent completion оставляет `human_accepted=false`; поздний UI accept работает отдельно и не продлевает agent run.

## 7. Риски, лицензии и открытые вопросы

### Эксплуатационные риски

- **Trace/artifacts содержат чувствительные данные.** Хранить metadata, sizes и hashes; prompts/results/secrets не копировать; задать retention. Fabro прямо отмечает, что prompts могут сохраняться в event stream — это не повод повторять такой default.
- **Artifact paths — граница безопасности.** Нужны project scoping, lexical и canonical containment, безопасное чтение symlink; одной строки `path` недостаточно.
- **Prompt injection.** Task descriptions, comments, ABOUT, crawled pages и tool outputs — untrusted data, не способ сменить harness policy.
- **At-least-once.** После recovery внешний side effect может повториться; lease не обещает exactly-once. Нужны reconcile и идемпотентность внешней системы.
- **Независимость ≠ авторизация.** Fresh same-model tester и hidden holdout улучшают оценку, но локальные процессы одного пользователя не образуют security boundary.
- **Проверки могут доминировать.** Risk-based depth и выбор затронутых holdouts допустимы только после измерения success и стоимости полного набора; нельзя незаметно ослабить качество.
- **Тяжёлая инфраструктура.** Network services, embeddings, model ensembles, provider failover, digital twins и central scheduler требуют отдельного доказанного спроса; они не являются prerequisite полезного runner.

### Лицензии

- **Fabro:** [MIT](https://github.com/fabro-sh/fabro/blob/526d61b9e513613c7eca03a8d2036cdc56ea63af/LICENSE.md) на исследованном snapshot; при копировании сохранить notice, при поставке компонентов проверить third-party notices. Здесь рекомендуется перенос идей, не кода.
- **AI Software Factory:** [MIT](https://github.com/coleam00/ai-software-factory/blob/3c696c853f519da20459e91fc52c1112c5d262f8/LICENSE) на исследованном snapshot; при копировании сохранить copyright/license.
- **Archon:** current main — [MIT](https://github.com/coleam00/Archon/blob/main/LICENSE); архивная v1 — [Archon Community License 1.2](https://github.com/coleam00/Archon/blob/archive/v1-task-management-rag/LICENSE) с ограничениями на платное/hosted использование и распространение в платных продуктах. Нельзя переносить выводы о лицензии между ветками.
- **Dark Factory:** лицензия в исследованном snapshot не указана. Код не копировать без отдельной юридической проверки; использовать только высокоуровневые идеи и наблюдения.
- **StrongDM:** рассмотрены публичные описательные страницы, а не лицензированный для копирования source drop. Переносить концепции, не копировать дизайн, изображения или значительные фрагменты текста.

### Что остаётся неизвестным

- Конкретные attempt/retry budgets, размер и retention локальных artifacts, обязательный evidence для каждого `work_type` и допустимые машинные skip reasons.
- Даёт ли fresh same-model tester достаточно пользы или независимый provider оправдан на одинаковых fixtures.
- Нужны ли отдельные plain documents/lexical search: сначала измерить компактный `project_get + task_get + comments` контекст.
- Оптимальные poll/heartbeat/stall intervals и численные цели time/tokens определяются только после baseline.
- Текущая эксплуатационная живость внешних фабрик, production token/cost totals и реальная применимость заявленных orchestrator limits там, где source/logs отсутствуют, не подтверждены.

**Практический критерий всей программы:** не «больше автономных шагов», а меньшая полная цена и время **валидно завершённой** задачи при проверяемом качестве, восстановимой истории attempts и неблокирующей человеческой приёмке.
