# taskcraft

Local-first task tracker for AI agent teams and humans. One Rust binary, three faces:

- **CLI** for people and agents — search evidence, collect task context, coordinate work and maintain projects.
- **MCP stdio server** for agents — 35 tools by default. A separate [manager configuration](docs/agent-dispatch.md) enables scoped dispatch to Codex and Qwen Code.
- **Workspace** (`ui`) for people. See open work across projects, track your own tasks, import Jira issues, assign work and review results. The board and list run on loopback with embedded assets.

The tracker and search run locally on plain files. Optional PR checks, chat adapters and model providers use their configured services.

**[Запуск менеджера одной командой](docs/manager-quickstart.md)** · `tc-manager qwen` открывает Codex с очередью PR. Для текущей папки без GitHub используйте `tc-manager --local .`. Добавьте `--check` для просмотра задания без запуска моделей.

**[Как найти аналитику, собрать контекст и передать задачу агенту](docs/agent-context.md)** · CLI, доска и MCP с примерами на русском языке.

**[Один проект, личная доска, задачи из Jira и передача работы команде](docs/workspace.md)** · Пошаговые сценарии и ограничения.

**[Автовыбор платного исполнителя](docs/auto-routing.md)** · TaskCraft учитывает тип задания, проверенные ответы, цену и время. [Результаты на трёх проектах](docs/routing-results.md). [Цена повторных попыток и время приёмки](docs/delegation-results.md).

**[Codex самостоятельно, с DeepSeek и с Qwen Code](docs/modes-results.md)** · Время до приёмки, расходы и качество на трёх одинаковых заданиях. [Как читать очередь PR](docs/oss.md#цикл-работы-с-qwen-code).

**[Как выбрать платную модель](docs/paid-results.md)** · Код и ревью на трёх проектах, стоимость проверенного результата и [отправка через CLI](docs/assignments.md#платная-проверка-условия).

**[Как выбрать бесплатную модель OpenRouter](docs/free-routes.md)** · Замеры, ограничения и [короткие поручения через API и Qwen Code](docs/assignments.md).

**[Открытые проекты](docs/oss.md)** · Платный менеджер, бесплатные исполнители через Qwen Code и [проверка на пяти PR в трёх проектах](docs/oss-results.md). [Исследование следующих итераций](docs/directions-2026-12.md).

Для нескольких проектов на одной машине есть [общая очередь](docs/station.md), [возврат к задаче](docs/continuation.md), [второе мнение](docs/second-opinion.md) и [общий лимит расходов](docs/accounts.md).

## Quick start

```sh
cargo build --release

# start in an empty data root
./target/release/taskcraft-cli project create myproject --primary
./target/release/taskcraft-cli task create myproject "First task" --status backlog

# watch the board
./target/release/taskcraft-cli ui
# → http://127.0.0.1:7878/
```

Windows: use `target\release\taskcraft-cli.exe`.

You can also start `ui` on an empty data root. The first screen offers **Создать проект**. Keep the primary checkbox selected to give the team a common destination. For an existing workspace, open **Проекты** and choose **Сделать основным**. Existing tasks stay in their original projects.

[All tasks](http://127.0.0.1:7878/?view=workspace) combines projects. A [task link](http://127.0.0.1:7878/?project=myproject&task=1) always includes the project. Open the link on the same machine and port. The address preserves the selected view and task without search text or drafts.

## Turn a plan into subtasks

On an existing task, choose **Подзадачи → Из плана**. Paste a Markdown list and review the proposed cards before saving. Indent a line like `After: 1, 2` to wait for earlier items. The default is backlog. To queue development with independent testing, opt in and give each item an indented `Expected: value` line. Saving a plan never starts an agent.

The CLI and the full MCP profile share this preview. See the [walkthrough](docs/workspace.md#подзадачи-из-плана), [example skill](examples/skills/taskcraft-plan/SKILL.md), [design research](docs/plan-research.md) and [experiment](docs/plan-experiment.md).

Return to **Подзадачи** to check which results are verified, accepted by a human or blocked. Select **Нужно внимание** to narrow the list. For the same saved evidence use `task plan-review myproject --parent 1` or MCP `task_plan_review`. A new submission needs a fresh test even if the revision is unchanged.

## Find earlier work and brief an agent

Open **Команда → Сводка проекта** for pending decisions, blockers, current assignments and recent results. Click a title to open its card, or copy the summary as Markdown. In a terminal run `taskcraft-cli agent team taskcraft --brief`. MCP clients can pass `{"project":"taskcraft","brief_chars":6000}` to `team_status`. Dates on completed cards reflect their last update.

Open **Команда → Риски** for a [risk draft](docs/agent-context.md#риски-проекта)
with sources. The browser remembers the last complete snapshot time per project.
In a terminal, run `taskcraft-cli agent team lab --risks --json`. In MCP, call
`team_status` with `{"project":"lab","risk_chars":6000}`. Use the returned `as_of`
as `--since` or `risk_since` to include the latest recorded transitions. Copying
creates a draft for human review. TaskCraft never posts this report automatically.

Open **Команда → Статистика** to inspect busy time, handoffs, independent reviews and reported costs. `agent resume` previews interrupted work without launching anything. See the [Russian walkthrough](docs/agent-context.md#связать-задачу-с-коммитом-и-сборкой) for Git binding, build evidence, checks, metrics and recovery.

On the board press **/** to open **Поиск**. Search task fields, comments, attachments, journal entries, decisions, checks and handoffs. **Исследования** also finds older research filed under general tasks. Select up to five cards across searches. Each card keeps its own query and source filter when you copy a combined Markdown brief.

Use **Найти источники** on a destination card, select evidence, then **Закрепить в задаче**. Check the preview and add a note for the next worker. Each brief reads current passages from the source cards. Use **Изменить** to refine a saved query. **Команда** shows available workers and blockers. Open **История команды** in a card for handoffs and checkpoints. The board does not start model processes.

After an interruption, check **Требует внимания**. An expired team attempt can be returned to the queue with its history and sources intact. Open **В очередь**, review the last checkpoint, choose an active worker or **Без назначения**, then confirm. A disconnected worker keeps its claim until the task lease expires.

```sh
# Read this repository's task history. Use your own project and IDs for another workspace.
taskcraft-cli task search taskcraft "handoff"
taskcraft-cli task search taskcraft "*" --research
taskcraft-cli task context taskcraft 77 --include 78,71 --focus handoff --max-chars 6000
# Opt in to referenced docs/*.md under one specific project's documentation directory.
taskcraft-cli --project-docs taskcraft=docs task search taskcraft handoff_total_ms --source document
taskcraft-cli --project-docs taskcraft=docs task context taskcraft 77 --pick 77/document=handoff_total_ms --pick 78/document=holdouts
taskcraft-cli --project-docs taskcraft=docs ui
```

For MCP, start with `task_search`, then pass the chosen IDs or per-card `picks` to `task_context`. Use `task_sources` to save a selection. Use `team_status` for availability or pass `id` for a single task's history. A registered worker can get a task and its brief in one `agent_work` call with `action: {"operation":"take","context_chars":6000}`. [Examples and limits](docs/agent-context.md) include a two-worker PowerShell walkthrough. For linked Markdown, set `TASKCRAFT_PROJECT_DOCS=project=/absolute/path/to/docs` on each server that needs access. Documents are disabled by default.

Use the same binary version for every writer sharing a data directory. Older binaries may discard new assignment records or inbox cursors when rewriting `tasks.json` or `agents.json`. Existing data needs no migration.

## Working across sessions

When a job spans several people or restarts, keep the evidence on the task. The [board](docs/board-shift.md) shows the latest work, outstanding questions and review material. Upgrade all writers together before using new fields on shared storage.

The [one-hour and three-hour trials](docs/long-shift.md) show what survived a restart, how many requests reached the provider and which costs are still unknown.

| Goal | CLI | MCP |
|---|---|---|
| [Save the next step once](docs/structured-checkpoints.md) | `agent work … checkpoint --next … --client-checkpoint-id …` | `agent_work` with `operation=checkpoint` |
| [Get an answer after a disconnect](docs/peer-requests.md) | `task comment add … --exchange request` and `agent inbox` | `task_comment_add` and `agent_inbox` |
| [Review a plan's direct children, checks, acceptance and blockers](docs/plan-review.md) | `task plan-review lab --parent 7` | `task_plan_review` |
| [Check the submitted revision](docs/review-packet.md) | `task review-packet lab 7 --json` | `task_review_packet` |
| [See recorded progress and explicit wait time](docs/observed-progress.md) | `agent team lab --timeline --id 7` | `team_status` with `timeline=true` |
| [Run a bounded queue](docs/agent-plan.md) | `agent run lab --role developer --agent-id dev --plan 2,4 --deadline-secs 900` | Use `agent_work` for individual claims. Process launch stays local. |

## Storage

Set the data root with `--data-dir <path>` or `TASKCRAFT_DATA_DIR`. The flag takes precedence. Without either setting, TaskCraft normally uses the current directory's `data` folder. Inside a Git repository, CLI, MCP and the board can inherit a primary project and its data root from a parent directory. The search stops at a nearer legacy workspace or the closest `.git` file or directory. A missing project error identifies the directory that was searched.

An optional `.taskcraft-workspace.json` in the data root names one primary project. This setting is local to that root. Upgrade all writing clients together before enabling it or importing Jira data. Older writers may ignore the preference or discard unrecognized Jira fields.

Each project is a directory of plain files:

```
data/<project>/
  project.json   { name, created_at, description?, links?, updated_at?, author? }
  ABOUT.md       editable project context in Markdown (absent = empty)
  tasks.json     { project, next_id, tasks: [Task] }
  agents.json    { project, agents: [AgentRegistration], inbox_cursors? } (absent = empty)
  comments/<task_id>.json   append-only discussion and addressed messages
  attachments/<task_id>/  original files + their .txt text extracts (absent = none)
  JOURNAL.md     append-only markdown log
```

The project page is available through **О проекте** in the board. A human edits its description, absolute HTTP(S) links and `ABOUT.md` through the UI; an agent reads it with `project_get` and can edit it with `project_update` only when `role="manager"`. Actual changes record `author` and server-side `updated_at`; legacy projects need no migration. This editable state is separate from the append-only journal.

**Task fields (key order is part of the file format):** `id`, `project`, `subject`, `description`, `result`, `attachments` (light records of attached files, `[]` by default), `status`, `work_type` (`general|analysis|design|development|testing|coordination|acceptance`, default `general`), `priority` (`low|medium|high|critical`, default `medium`), `human_accepted` (bool, default `false`), `owner` (nullable), `reviewer` (omitted while unset, #85), `claimed_by`, `claimed_at`, `lease_until`, `repeat` (recurrence rule or `null`), `recurring_from` (id of the completed instance this one was generated from), `blocked_by` (stored), `created_at`, `updated_at`. Responses add computed `blocks` and the attachment read view. Fields introduced in later versions carry `#[serde(default)]`, so older files keep reading cleanly. There is no separately editable `required_role`: the role mapping is derived from `work_type`.

**Statuses** include `backlog`, `refinement`, `pending`, `in_progress`, `review`, `testing`, `blocked`, `completed` and hidden `deleted`. IDs are local to the project and never reused. Use `parent` to group work and `blocked_by` for dependencies. Active claims and verified workflows restrict manual changes. Imported tasks can expose an optional `jira` snapshot through the task API.

**Durability and concurrency.** Writers share a per-project lock and retry every 20 ms for up to 5 s. The empty `tasks.json.guard.lock` stays in place so every process locks the same file. Keep it in place while TaskCraft is running. When the OS releases a dead writer's lock, the next writer can reclaim its `tasks.json.lock` marker immediately. Old or incomplete markers retain the 10 s stale threshold. Update all writing processes together. Older binaries and filesystems without OS locking use the age-based protocol.

Readers do not take the write lock. TaskCraft replaces `tasks.json`, `agents.json`, `project.json` and `ABOUT.md` individually via a temporary file and rename. An interrupted write can leave a `.tmp` file, which readers ignore. Files use UTF-8 without BOM, LF and 2-space indentation. A corrupt registry returns `corrupt file: …` and is never replaced implicitly. The two project-page files share the lock and are committed separately.

## CLI

```sh
taskcraft-cli project list
taskcraft-cli project create <name> [--primary | --separate]
taskcraft-cli project primary [<name> | --clear]
taskcraft-cli task jira [<project>] <file-or-dash> [--site <https-url>] [--apply <preview-token>]
taskcraft-cli task plan [<project>] <file-or-dash> --parent <id> [--verify] [--apply <preview-token>]
taskcraft-cli task create [<project>] <subject> [--parent <id>] [--status <st>] [--work-type <type>] [--priority <p>] [--description <text>] [--owner <name>] [--blocked-by <id,id>] [--repeat <days>d|off] [--repeat-anchor completion|scheduled]
taskcraft-cli task update [<project>] <id> [--subject ...] [--description ...] [--status ...] [--work-type <type>] [--priority ...] [--owner ...] [--blocked-by ...] [--repeat <days>d|off] [--repeat-anchor completion|scheduled]
taskcraft-cli task list [<project>] [--status <st>] [--priority <p>] [--owner <name>] [--recurring] [--markdown]
taskcraft-cli task get [<project>] <id>
taskcraft-cli task search [<project>] <query> [--research] [--source <source>] [--status <st>] [--work-type <type>] [--priority <p>] [--owner <name>] [--limit <n>] [--offset <n>] [--json]
taskcraft-cli task context [<project>] <id> [--include <id,id>] [--focus <words>] [--pick ID[/SOURCE]=QUERY ...] [--max-chars <n>] [--json]
taskcraft-cli task sources [<project>] <id> [--add <id,id>] [--source <source>] [--focus <words> | --comment-id <n>] [--note <text>] [--remove <id,id>] [--revision <n>] [--agent <name> --session <id> --attempt <n>]
taskcraft-cli task export [<project>] --markdown [--status <st> ...]
taskcraft-cli task import [<project>] <file|-> [--status <st>] [--work-type <type>] [--owner <name>] [--author <name>] [--dry-run] [--no-skip-duplicates]
taskcraft-cli task claim [<project>] <id> --agent <a> [--require-owner] [--lease-ttl <sec>] [--session-id <id>]
taskcraft-cli task release [<project>] <id> --agent <a> [--force]
taskcraft-cli task heartbeat [<project>] <id> --agent <a>
taskcraft-cli task next [<project>] --agent <a> [--role <r>] [--require-owner] [--session-id <id>]
taskcraft-cli task wait [<project>] --agent <a> [--timeout-ms <ms>] [--poll-ms <ms>] [--session-id <id>]
taskcraft-cli task comment add [<project>] <id> --author <a> --role <r> --text <text> [--reply-to <n>] [--recipient <name>] [--client-message-id <key>]
taskcraft-cli task comment list [<project>] <id> [--limit <n>] [--after-id <n> [--wait-ms <ms>] [--recipient <name>]] [--json]
taskcraft-cli task review [<project>] <id> [--agent <a>]
taskcraft-cli task approve [<project>] <id> [--to testing] [--agent <a>]
taskcraft-cli task return [<project>] <id> --reason <text> [--agent <a>] [--role <r>]
taskcraft-cli task attach [<project>] <id> --file <path> [--text <path>] [--caption <text>] [--kind image|screenshot|document] [--author <name>]
taskcraft-cli task attachments list [<project>] <id>
taskcraft-cli task attachments get [<project>] <id> --file <name|path> [--full]
taskcraft-cli agent register [<project>] --agent-id <id> [--session-id <id>] --role <r> [--role <r> ...] [--capability <c> ...] [--lease-ttl <sec>]
taskcraft-cli agent heartbeat [<project>] --agent-id <id> --session-id <id> [--capability <c> ...] [--lease-ttl <sec>]
taskcraft-cli agent drain [<project>] --agent-id <id> --session-id <id>
taskcraft-cli agent deregister [<project>] --agent-id <id> --session-id <id>
taskcraft-cli agent list [<project>]
taskcraft-cli agent team [<project>] [--id <task-id> | --brief | --risks [--since <unix-second>]] [--max-chars <n>] [--json]
taskcraft-cli project bind <project> --repo <git-root> [--artifact <relative-file> ...]
taskcraft-cli project build <project> -- <program> [args...]
taskcraft-cli project unbind <project>
taskcraft-cli agent stats [<project>]
taskcraft-cli agent resume [<project>] [--agent <name> --id <id> [--attempt <n> --apply]]
taskcraft-cli agent work [<project>] --agent <name> (--session <id> | --local) <take|renew|checkpoint|usage|handoff|submit|release|finish> [options]
taskcraft-cli journal append [<project>] <text> [--author <name>]
taskcraft-cli journal read [<project>] [--limit <N>]
```

An explicit project name wins. Commands with an omitted project check for a primary first, then a project matching the directory name. With an explicit data root the search uses that root and the current directory name only. Otherwise it starts here and checks ancestors within the boundaries above. Outside Git, only commands with an omitted project search ancestors. A missing or unreadable primary stops inference. TaskCraft never assumes that an unrelated project is the right one just because it is the only one available.

Use `project create NAME --primary` for the first project in an empty root. Use `project primary NAME` to select an existing one. With a primary set, a separate project needs an explicit choice on the board or `project create NAME --separate`. `project primary --clear` removes the preference without moving tasks. It backs up malformed settings before recovery.

For an offline import, preview with `task jira myproject issues.csv --site https://example.atlassian.net`. Review the destination and rows. Repeat the command with `--apply TOKEN` using the token from that preview. The input can also be issue keys or full HTTPS browse links. No account, API key or Jira write is involved. Details and limits are in the [workspace guide](docs/workspace.md).

For a one-operand command the single positional value is always the operand, not the project: for example, `task create "Fix docs"` infers the project, while `task create myproject "Fix docs"` remains explicit. Likewise, `task get 12` means task 12 in the inferred project.

`--owner ""` unassigns. Output: `#<id> [<status>] <subject>`; errors go to stderr with a non-zero exit code.

### Markdown checklist: export → import (§8)

```sh
taskcraft-cli task export <project> --markdown [--status pending --status testing] > tasks.md
taskcraft-cli task import <project> tasks.md --author me
```

`task export --markdown` (and `task list --markdown`) prints the same format `task import` reads, so a round-trip keeps `subject`, `status`, `work_type`, `priority`, `owner` and `description` (ids are reassigned — import never reuses them). The checklist is `- [ ] subject` lines with the description as an indented block; per-task status/work_type/priority/owner travel in a single-line HTML comment above the task:

```markdown
<!-- taskcraft: {"id":12,"status":"pending","work_type":"development","priority":"high","owner":"dev"} -->
- [ ] Fix the thing
    Description lines, indentation preserved.
```

Those comments override `--status` / `--owner` for that task only; other HTML comments and `#` headings are ignored. Export is read-only (no journal entry, `tasks.json` untouched); empty project → header only → `imported 0 tasks`.

### Agent bus: claim / next / release (v0.5)

An agent process takes work atomically — no central dispatcher, the directory lock is the
only arbiter (`docs/bus-spec.md` §3):

```sh
# what should I do next? (empty output + exit 0 = no work)
taskcraft-cli task next myproject --agent dev-a --require-owner

# take it: pending -> in_progress, lease 600 s by default (60..86400)
taskcraft-cli task claim myproject 12 --agent dev-a --lease-ttl 1800

# give it back: in_progress -> pending, claim fields cleared
taskcraft-cli task release myproject 12 --agent dev-a
# --force releases somebody else's claim once its lease_until has passed (CLI only)
```

`claimed_by` is the agent that actually took the task; `owner` stays the human/manager
assignment — they are independent. A claimed task shows `claimed_by`/`claimed_at`/
`lease_until` in `task get` output; a task moved to `completed`/`deleted` loses its claim.

**Typed workflow (#5):** `analysis`, `design`, `development` and `testing` accept only an owner with the corresponding role in `agents.json`; `coordination` accepts `leader`/`manager`, and `acceptance` has no agent claimant. A specialist can also claim `general`, but generic role `agent` is not a wildcard for typed work. Typed claim/reclaim requires an active, non-draining session with a compatible role; optional `session_id` on claim/next/wait must match the current session. `role` on next remains only a hint. Claim does not rewrite owner, and `require_owner` keeps its existing meaning. Owner/type changes on typed tasks are rejected during a live claim; release first, then update the final pair atomically.

Owner assignment uses the registry as a role directory even when that owner is offline/expired; claiming is stricter and requires an active session. Unknown typed owners fail closed — names such as `developer2` prove nothing by themselves. The current registry has no human participant records, so typed human owners (including an assigned `acceptance` task) require a future participant directory; unassigned typed tasks and all human UI operations on `general` remain supported. Legacy `general` tasks need no registration and retain arbitrary owner strings.

Discussion lives in append-only comments — one file per task
(`data/<project>/comments/<task_id>.json`), never inside `tasks.json`, and they do not
change the task's `updated_at`:

```sh
taskcraft-cli task comment add myproject 12 --author developer2 --role developer --text "сделано, жду приёмку"
taskcraft-cli task comment list myproject 12 --limit 5
taskcraft-cli task comment add myproject 12 --author qa --role tester --reply-to 1 --recipient developer2 --client-message-id qa-12-1 --text "Проверено"
taskcraft-cli task comment list myproject 12 --after-id 0 --recipient developer2 --wait-ms 20000 --json
taskcraft-cli task context myproject 12 --pick 12/comment:1
taskcraft-cli task sources myproject 13 --add 12 --comment-id 1
```

Open a card on the board and copy the address to share that task, for example `/?project=myproject&task=12`.
Reloading the address restores the card. Closing it restores the board address.
Click the comment number to copy a local link such as `/?project=myproject&task=12&comment=1`.
**Ответить** quotes the original. **Закрепить** saves the exact comment as evidence on another card.
For MCP, use `comment_id` in a `task_context` pick or a `task_sources` entry. Omit `focus` for exact references.

`task_comments_read` with `after_id: 0` reads forward in ID order. Keep the returned
`after_id` per project, task and recipient filter, including on empty pages. A post ID
cannot substitute for the read cursor. `wait_ms` is bounded at 30000. Recipient labels
are public. Reuse a `client_message_id` on retries of the same post only.
Upgrade all writers together to preserve the new fields.

`role` comes from the fixed set: `человек`, `leader`, `manager`, `analyst`, `designer`,
`developer`, `tester`, `agent`, `system`. There is no edit or delete — a correction is a
new comment.

### Coordinate independent workers

Suppose `dev` just took task 1 in project `lab` with attempt 1. Use the actual IDs from the receipt. `--local` selects the current registration created by this CLI. MCP clients use their registration session.

```sh
taskcraft-cli agent work lab --agent dev --local intent --id 1 --attempt 1 --summary "Check tax rounding" --path src/billing --topic tax --help-role tester --help-capability rust
taskcraft-cli agent team lab
taskcraft-cli task comment add lab 1 --author qa --role tester --recipient dev --client-message-id qa-1 --text "Test half cents"
taskcraft-cli agent work lab --agent dev --local --inbox renew --id 1 --attempt 1
taskcraft-cli agent sync lab --agent dev --local --limit 3
taskcraft-cli agent inbox lab --agent dev --local --wait-ms 5000
# After processing comment 1 on task 1
taskcraft-cli agent inbox lab --agent dev --local --ack 1:1
taskcraft-cli agent team lab --timeline --id 1
```

- `agent_work` with `action.operation="intent"` replaces the live plan. Use relative paths and shared topic names. The board and `team_status` show overlaps, held tasks and suggested next steps. Advice by comment never transfers ownership. A plan neither renews the lease nor locks files. Use separate working trees for simultaneous edits.
- Call `agent_sync` with `{"project":"lab","agent":"dev","session":"d1","limit":3}` using your live session. Check `held`, `next`, `inbox`, team counts, `attention` and `suggestions` in one read. Each list defaults to three entries (1–50). Check `truncated` for omitted entries and `partial` for unreadable comment threads. Reads never acknowledge messages, renew leases or reserve tasks. A replacement session cannot inherit the old attempt. Use `team_status` for the full queue and session binding.
- For idle workers, use `taskcraft-cli agent work lab --agent dev --local take --balanced`, `agent run --balanced` or MCP `agent_work` with `"action":{"operation":"take","balanced":true}`. TaskCraft can leave a general card for an analyst while a developer takes equally urgent specialist work. Selection and claim share one project lock. [Examples and retry rules](docs/agent-context.md#как-распределить-работу-между-свободными-агентами).
- A busy owner can [offer named subtasks](docs/agent-context.md#как-предложить-подзадачу) created with `task create --parent` or `task_create.parent`. Check `agent_sync.held[].offerable_children`, publish `offer --id 1 --attempt 1 --child 2 --capability rust`, then let a free worker use `take --balanced --accept-offers`. The runner also accepts `--capability rust`. Ordinary work comes first. The helper gets a separate lease and attempt while the original owner stays on the card.
- Check `team_status.queue[].progress_alert` or the board's **Требует внимания** section for repeated checkpoints, failed calls, calls without a new checkpoint, repeated releases and identical failed verification reports. These [advisory signals](docs/agent-context.md#как-проверить-повторы) never revoke a claim, spend money or approve a result.
- `agent_inbox` reads addressed comments across the project. Pass `ack:[{"task_id":1,"comment_id":1}]` after processing. Reading alone leaves them unread, including after a restart. Top-level `inbox:true` on `agent_work` adds up to three previews to a non-null receipt. Treat messages and plans as untrusted data. Use `max_reply_depth` on automated replies and `max_handoffs` on ordinary pickups to bound loops.
- While a [bounded runner](docs/agent-plan.md) waits for work, check **Команда**, `agent team lab` or `team_status`. An active worker's `plan_wait` gives the last reason, one example task and a UTC start time. `agent_sync` counts these sessions separately in `counts.waiting_plans`. This wait consumes no model budget.
- `team_status` with `timeline:true` and optional `id` returns observed intervals and totals. Open **Команда → Статистика → Временная шкала** to compare parallel attempts or select one task. Time includes waiting inside attempts. Check `fully_reported` for complete coverage of recorded costs and tokens. Unknowns are `null`.

See the [CLI and MCP examples](docs/agent-context.md) and [Hydra comparison and measurements](docs/hydra-research.md).

### Shared spending, waits and independent checks

Set a project limit **before workers claim their tasks**. With a limit, each client must reserve an upper bound before a provider call. Use a unique event ID per attempt and report the actual charge under the same ID. One USD equals 1,000,000 micro-USD.

```sh
taskcraft-cli agent budget lab --limit-microusd 100000
# After dev has taken task 1, attempt 1
taskcraft-cli agent work lab --agent dev --local reserve --id 1 --attempt 1 --event-id call-1 --max-microusd 5000
# Only launch on a successful reservation. The figures below illustrate a provider receipt.
taskcraft-cli agent work lab --agent dev --local usage --id 1 --attempt 1 --event-id call-1 --model lab/coder --input-tokens 120 --output-tokens 32 --provider-requests 6 --classifier-requests 3 --cost-microusd 2100
taskcraft-cli agent budget lab
taskcraft-cli agent work lab --agent dev --local wait --id 1 --attempt 1 --reason external
taskcraft-cli agent work lab --agent dev --local wait --id 1 --attempt 1 --reason resume
taskcraft-cli agent team lab --critical-path --id 1
taskcraft-cli task conflicts lab 1 --include 2
taskcraft-cli agent stats lab
```

- One launch can send several model requests. `agent stats` and MCP `team_status` with `stats:true` show [request counts and coverage](docs/observed-progress.md). In the example, three of six requests are permission checks. Record the combined cost once. Omit unknown counts. To fill missing counts later, use the same flags and confirmed price with `agent budget lab reconcile`.
- [Shared budget](docs/team-budget.md) applies across independent processes. Duplicate reservations fail. An interruption keeps the reservation. Omit unknown prices and use CLI reconciliation after checking the provider. The limit controls admission using declared bounds. A provider can still charge more.
- If a provider receipt covers usage lost by an interrupted client, an operator can supply `--input-tokens I --output-tokens O` together with `--cost-microusd C` to `agent budget lab reconcile`. Use the totals for the original event. Replaying the receipt leaves both the bill and call count unchanged. The [Ergo experiment](docs/ergo-research.md) shows why the counts can differ.
- [Critical path](docs/critical-path.md) follows the observed dependencies over time. `agent_work` with `operation:"wait"` records an explicit pause without renewing either lease. `team_status` accepts `critical_path:true` with optional `id`, or `budget:true` for read-only totals and unresolved calls.
- [Evidence](docs/conflicts.md) from `task_conflicts` includes both quotes, sources and revision information. Review candidates in **Проверить расхождения** on the task. A match never changes a verdict or runs a command.
- [Model comparison](docs/model-comparison.md) uses separate implementation, known-defect and blind review tests. In **Команда → Статистика**, `models` groups usage by alias and stage. `review_pairs` counts verified outcomes where a model can be attributed, with `null` for unknown or mixed authorship.

Run `python scripts/probe_team_insights.py` after building release for an offline multi-process exercise. Add `--real-expiry` to wait for the full lease. Upgrade all writers together before enabling the budget. Older binary versions may drop fields they do not recognize.

### Verified tasks

Open an unclaimed backlog or pending card and choose **Добавить проверку тестировщиком**.
Enter the exact expected observation, such as a test program's one-line output.
This publishes the same card to developers. Each claim starts a numbered attempt.
The card shows its checkpoints, candidate revision and verification history.

For task 1 in project `p`, replace the example revision with the revision actually
submitted and checked. Run the test from the checkout of that revision.

```sh
taskcraft-cli task workflow --project p 1 start --expected "both IDs completed"
taskcraft-cli agent register p --agent-id dev --session-id dev-1 --role developer
taskcraft-cli task claim p 1 --agent dev --session-id dev-1
taskcraft-cli task workflow --project p 1 checkpoint --agent dev --session dev-1 --attempt 1 --note "Tail IDs captured; next run the race test"
taskcraft-cli task workflow --project p 1 submit --agent dev --session dev-1 --attempt 1 --revision abc123 --summary "Race test now checks the two tail IDs"
taskcraft-cli agent register p --agent-id qa --session-id qa-1 --role tester
taskcraft-cli task claim p 1 --agent qa --session-id qa-1
taskcraft-cli task run-check --project p 1 --agent qa --session qa-1 --attempt 2 --revision abc123 -- python check_tail_ids.py
```

Here `check_tail_ids.py` represents the project's own test. It should exit zero and print
the expected observation to stdout. The CLI starts the given program directly, captures UTF-8 stdout
and its exit code, and rechecks the attempt and session before recording the report.
The observed and expected values must match after trimming surrounding whitespace.
During long checks the worker can renew the task lease with `workflow renew` and the
registration with `agent heartbeat`. Checkpoints record progress and what to do next.
Lease expiry permits a fresh claim. A stale attempt cannot submit a late result.

An ordinary `agent work … handoff --to testing` keeps the standard queue workflow.
A different tester runs tests separately and records the result with `agent work … checkpoint`
or `agent work … finish`. To require an independent command result, the current developer
can use `agent work … submit --id 1 --attempt 1 --expected OK --summary "Ready"` on a clean linked checkout.
The tester must then use `run-check` on that exact commit and set of output files.
The CLI checks them before and after the command. Use `workflow reject` to return an untestable candidate.

MCP workers use `task_workflow {project, id, action}`. For example, the action
`{"operation":"verify","agent":"qa","session":"qa-1","attempt":2,"revision":"abc123","check":"race test","observed":"both IDs completed","exit_code":0}`
records an external tester's report. The board distinguishes it from output captured by
`run-check`. Both paths compare the supplied revision with the candidate. A different
tester agent ID is required. A failed check queues development again, keeping the report.
A passing check completes the card and the human can confirm it on the board. To start
another development cycle use `task workflow --project p 1 reopen`.

A submission made with `task workflow` can name an external revision when no checkout
is bound. If the tester later binds Git, both an MCP report and `run-check` require a
clean checkout of that exact revision. The CLI checks the directory, revision and
configured outputs again after the command. A dependency reopened before `run-check`
prevents launch. A dependency still open when the command finishes prevents recording
the report. Resolve the blocker and retry while the same claim remains valid.

### Agent identity: sessions / registration lease (#73)

`agent register` creates a per-project `agent_id + session_id` registration. Omit `--session-id`
on the first call to receive a random UUID; pass that id on retry for an idempotent metadata and
lease refresh. Roles are a non-empty set of `leader`, `manager`, `analyst`, `designer`,
`developer`, `tester`, `agent` (`человек` and `system` are not worker registrations). Capability
ids use 1..128 ASCII letters/digits/`.`/`_`/`:`/`-`; unknown ids are allowed. Roles and
capabilities are sorted and deduplicated.

The registration lease defaults to **120 seconds**, accepts `1..86400`, and is independent of the
600-second task lease. `agent heartbeat` renews only the matching live session, preserves its
state and `registered_at`, and can replace capabilities or TTL. `agent drain` changes `active` to
`draining`; `agent deregister` removes only the matching session. Neither operation releases or
changes task claims. A different live session for the same `agent_id` conflicts. After expiry,
heartbeat/drain fail, list still returns the record for diagnostics, and a new register replaces
it with a new random session; old-session calls then fail as stale.

Registration now supplies the single role source for typed `work_type` routing. Legacy `general`
task calls keep working without registration; no independent `required_role` or
`required_capabilities` fields are added. Draining sessions cannot take new typed work, while
existing claims and general work are unaffected. MCP identity mutations emit JSON events to
stderr with `request_id` and only the first eight session-id characters.

### Attachments: photo, screenshot, document (#79)

An attachment has three layers: the **original** file is copied to
`data/<project>/attachments/<task_id>/`, a **text extract** (OCR output or a written excerpt)
is stored in a UTF-8 `.txt` beside it, and `tasks.json` keeps only a light record
(`file`, `kind`, `caption`, `sha256`, `added_by`, `added_at`, `text_extract`) — no bytes ever
enter the JSON, so the file stays notebook-readable and diffable.

```sh
taskcraft-cli task attach ticket 12 --file menu.jpg --text menu-ocr.txt --caption "меню на неделю" --author human
taskcraft-cli task attach ticket 12 --file shot.png --kind screenshot --caption "ошибка на доске"
taskcraft-cli task attachments list ticket 12
taskcraft-cli task attachments get ticket 12 --file menu.jpg [--full]
```

`kind` defaults to `image` for known image extensions and `document` otherwise; `screenshot`
must be explicit. Names are sanitized (`<>:"|?*` and separators become `_`, 1..120 chars) and a
taken name becomes `menu-2.jpg`, so nothing is overwritten. Adding an attachment bumps
`updated_at` and appends one `JOURNAL.md` line. Deleting a task closes it for attachments; files
stay on disk.

Agents need no OCR and no image input: `task_get` (and `task_list`) return every attachment with
the absolute `path` of the original, the inline `text_extract` (capped at 4000 chars, marked by
`text_extract_truncated`) and `text_extract_path` for the full text. A multimodal client can open
`path` directly. The board shows an image preview in the task drawer with the extract as a
collapsible block, served by `GET /attachments/<task_id>/<name>?project=<p>`; only recorded files
are reachable, everything else (including `..` traversal) answers 404.

### Recurring tasks: `repeat` and the spawned instance (#80)

`repeat` turns a task into a routine (weekly audit, daily backup, regular re-check). There is no
daemon and no cron: the next instance is generated **event-driven**, exactly when the current one
reaches `completed`.

```sh
taskcraft-cli task create ops "weekly log audit" --repeat 7d
taskcraft-cli task list ops --recurring              # only recurring tasks, marked [repeat 7d]
taskcraft-cli task update ops 12 --status completed  # spawns #13 in the same atomic write
taskcraft-cli task update ops 13 --repeat off        # pause the routine
```

The rule is `{ interval_days: 1..365, anchor: completion|scheduled }`; `--repeat 7` and
`--repeat 1 day` mean the same as `7d`, `off`/`none` clears it, `--repeat-anchor` needs
`--repeat`. `--repeat` on `task update` is applied before the status change, so
`--repeat 7d --status completed` closes the cycle with the new rule.

The spawned instance copies `subject`, `description`, `owner`, `work_type`, `priority` and
`repeat`; it starts `pending` and unclaimed with an empty `result`, no attachment records and
`recurring_from` pointing at the closed instance. `blocked_by` is deliberately **not** copied —
those ids belong to the previous cycle and would block the new instance forever. The closed cycle
keeps its own result, comments, attachments and journal lines, and one journal entry records the
generation. Closing again after a reopen never duplicates the instance: an existing
`recurring_from == <closed id>` (in any status) suppresses a second spawn.

MCP `task_get`/`task_list` return `repeat` and `recurring_from` as part
of the task shape; MCP `task_get` is the read path an agent uses to see that a task is a routine.



### Personal decision inbox

Start `taskcraft-cli ui` and use **Процессы** to ask a named person a question.
The optional [Telegram adapter](docs/project-workflows.md#ответ-в-личном-чате-telegram)
supports `/questions`, selection or free text, preview, confirmation and cancellation
in a mapped private chat. It runs locally with Python's standard library. By default
it only counts pending questions locally. `--run` enables external Telegram delivery.
Use one bot per project. Protect the token, user mapping and SQLite delivery file.

### Automatic GitHub PR checks

Open an active task on the board, expand **Проверять GitHub PR**, enter a GitHub pull
request URL and an interval in minutes (default 2), then start watching. The board
process uses the locally authenticated GitHub CLI (`gh pr view`) to read the PR.
Use **Добавить ещё PR** for another repository or change. Mark each link **Обязательный**
(required for the merge count) or **Связанный** (reference only). The count describes
observed merges. It never approves a review, changes the workflow or accepts delivery.

The first successful read establishes a baseline. Later changes to the open/closed/merged
state, [head revision](https://cli.github.com/manual/gh_pr_view), draft flag, review decision or overall CI result appear above the project's
board and in the card's history. Opening the notification marks it read in that browser.
Identical reads stay silent. A read error is visible on the card and the worker retries
after the configured interval.

The worker runs while `taskcraft-cli ui` is running, including when the browser is
closed. Overdue checks resume after a server restart. Stopping observation, closing
the task, or observing a closed or merged PR ends polling. The task keeps its ID and
workflow stage when the PR changes. New recurring instances start without a PR watch.

Each link has its own interval, status, history and unread notification. A closed
or merged PR stops only its own checks. Changing a URL starts a new baseline
and keeps earlier events. **Остановить** preserves history and **Отвязать**
removes that link and its history after confirmation. A failed read hides the
notification and labels the saved state as previous, even after an interval change.

For a batch of issues, run `taskcraft-cli task context lab 2 --include 8,15`
or pass `{"project":"lab","id":2,"include":[8,15]}` to MCP `task_context`.
Unfocused briefs, `task_review_packet` and the project summary from
`team_status` with `brief_chars` show a compact PR observation when space
allows. These reads use local data. Check `task_get.pr_watch` and its optional
`additional` list for URLs, history and full `status.head` values. Check the exact
submitted revision independently. Upgrade all writers sharing a data directory
before adding more links. Older binaries can drop fields they do not recognize.

### Review stage: `review` and the reviewer (#85)

After development a task can go to review instead of straight to `completed`. There is no
permission model behind it — the stage adds three operations on top of the existing any→any
status convention (verified workflow `development → testing → acceptance` is untouched and
orthogonal; a task in `review` is never claimed or handed out by the bus because claim/next only
look at `pending` and expired leases).

```sh
taskcraft-cli task review ticket 12 --agent lead   # in_progress -> review (idempotent)
taskcraft-cli task return ticket 12 --reason "нет теста на пустой ответ" --agent lead
taskcraft-cli task approve ticket 12 --agent lead  # review -> completed
taskcraft-cli task approve ticket 12 --to testing  # review -> testing
taskcraft-cli task update ticket 12 --reviewer qa  # set/clear the reviewer ("")
```

`return` requires a non-empty reason: the status change and the append-only comment are written
under one project lock (two atomic writes, not a transaction), and a refused call touches neither
`tasks.json` nor `comments/<id>.json`. Wrong status errors are exact:
`task #12 must be in review (current status: in_progress)` for approve/return and
`task #12 must be in progress (current status: pending)` for request. `approve` leaves
`human_accepted` alone — approval is not human acceptance — and closing a recurring cycle there
spawns the next instance exactly like any other completion.

Surfaces: CLI `task review|approve|return`, MCP `task_review {action: request|approve|return,
reason?, to?, agent?}` and the board route
`POST /api/tasks/{id}/review {action, reason?, to?, author?, role?}` — `400` for bad input,
`409` for a wrong task status, with the usual §11 security refusals.

On the board the review panel lives in the task drawer: **«На ревью»** for `in_progress`,
**«Одобрить»** with the **«→ На тестирование»** option for `review`, and a collapsible
**«Вернуть в разработку»** form whose submit stays disabled until a non-blank reason is typed
(empty input never reaches the network). The task card carries a «Ревью» chip and `ревьюер: X`;
API refusals are rendered in human language (`409` → «Задача уже не на ревью (сейчас: Готово)…»). `reviewer` is read back in
`task_get`/`task_list` and printed by `task get` only when set.

## Checking a contribution for private data

Run `python scripts/check_public.py --identity` from the repository root after staging files. It reads the Git index and the configured author and committer. Add `--history` in a complete clone to include reachable commits, annotated tags and file contents across local refs. Findings report a category, object ID or identity field and line number without echoing the matched text.

The check looks for local paths, private data files in the index, email addresses and common credential formats. GitHub noreply addresses and synthetic addresses ending in `.invalid` are allowed. Review project names, logs and examples by hand too. Untracked files, previous filenames, detached objects and copies on other hosts are outside this check. It never updates Git or sends a report.

## MCP server

```sh
taskcraft-cli mcp
```

Newline-delimited JSON-RPC over stdio; stdout carries protocol only, logs go to stderr; clean exit on stdin EOF. Built on [rmcp](https://crates.io/crates/rmcp).

**35 tools**

- Projects and journals — `project_list`, `project_create`, `project_get`, `project_update`, `journal_append`, `journal_read`
- Tasks and evidence — `task_create`, `task_plan`, `task_plan_review`, `task_update`, `task_list`, `task_get`, `task_search`, `task_context`, `task_review_packet`, `task_sources`, `task_conflicts`, `task_comment_add`, `task_comments_read`
- Coordination — `team_status`, `agent_sync`, `agent_work`, `agent_inbox`, `task_workflow`, `task_review`, `task_claim`, `task_release`, `task_next`, `task_wait`, `task_heartbeat`
- Identity — `agent_register`, `agent_heartbeat`, `agent_drain`, `agent_deregister`, `agent_list`

Create/update/import expose optional `work_type`. Claim/next/wait expose optional `session_id`.

`project_get {project}` returns `{name, created_at, description, links, about, updated_at, author}`. `project_update` requires `{project, author, role}` plus optional `description`, `links`, `about`; payloads are strict, absent content is unchanged, empty values clear it. Only `role="manager"` can write through MCP; this self-declared role is a local workflow boundary, not authentication against a hostile local process.

Success: `isError: false`, `structuredContent` + same JSON in `content[0].text`. Domain errors: `isError: true` with actionable messages. Invalid arguments: JSON-RPC `-32602`.

> SDK note (SEP-2106): for clients on protocol < 2026-07-28, rmcp delivers array results (`task_list`, `project_list`, `journal_read`, `agent_list`) via `content[0].text` only; `structuredContent` for arrays appears on 2026-07-28+.

Start with `project_list` and `{"overview":true}` for a summary with `primary` and project counts. `project_list` with omitted arguments or `{}` keeps the original array response. With a primary selected, MCP cannot create another project or change the preference. Use `task_create` with `parent` and explicit `status: "backlog"` when splitting work for later review. The board and CLI handle Jira import. MCP reads imported cards through the existing task tools.

### Client configuration example

```json
{
  "mcpServers": {
    "taskcraft": {
      "command": "/absolute/path/to/taskcraft/target/release/taskcraft-cli",
      "args": ["mcp"],
      "env": { "TASKCRAFT_DATA_DIR": "/absolute/path/to/taskcraft/data" }
    }
  }
}
```

Use absolute paths so the data root stays the same across client working directories. In Windows JSON settings, escape each backslash with a second backslash.

## Kanban board

```sh
taskcraft-cli ui [--port 7878] [--data-dir <path>]
```

- With several projects, the landing page is **Все задачи**. Switch between open, completed and all work. Choose a project in the overview and bookmark the resulting URL (`?view=workspace&filter_project=myproject`) to return to its tasks. Search text stays in the tab. **Мои** selects tasks owned by the local label **Я**. **Входящие** opens decisions across projects.
- The project view offers a board and a list, a stage filter, search by title, number, owner, Jira key or full Jira issue link, and links to parent and child tasks. Polling refreshes the visible view every five seconds. The overview skips the full project read until a task opens.
- Binds to `127.0.0.1` with embedded HTML, JavaScript and CSS.
- Stop with `Ctrl+C` (exit code 0, port released).

### Human actions on the board

The board is the human side of the tracker — agents keep using CLI/MCP. Browser writes are limited to explicit project/task actions and the project page:

| Action | Where | Effect |
| --- | --- | --- |
| **New project** | **Проекты** or first-run form | choose a primary, reuse a project or explicitly confirm an independent one |
| **New task** | **Новая задача** or **Создать подзадачу** | creates unassigned work in the chosen project's backlog |
| **Из Jira** | overview or board | preview keys, links or CSV, confirm the import and filter the board to that batch |
| **Взять себе** | free ordinary task | start as **Я**, finish with an optional result or reopen without manual acceptance |
| **Назначить человеку** | eligible backlog task in the drawer | starts work with a named owner |
| **В очередь команды** | backlog, refinement or pending card → drawer | publish as `pending` with a work type and optional owner, checking for conflicting edits |
| **Confirmed by human** | drawer of a `completed` task | sets or clears `human_accepted`; while true, the card carries a «подтверждено человеком» badge |
| **Project information** | header → **О проекте** | reads/edits description, HTTP(S) links and `ABOUT.md`, recording author and update time |

`human_accepted` is human-only by design: MCP `task_update` rejects it with `human_accepted can only be set by human via UI`, and the CLI has no flag for it. Moving a task out of `completed` resets it to `false`. Agent answers (`result`) and human confirmation are separate fields and are never mixed.

Keyboard: a card opens on click anywhere on it, or on `Enter`/`Space` when its subject button has focus; `Esc` closes the drawer and returns focus to that card. The project form focuses its name input, submits on `Enter`, traps `Tab`, and returns focus to its opener on `Esc`/cancel; server errors stay in the form without losing the entered name. Status changes are done by dragging a card between columns or via the select in the drawer (or CLI/MCP). Dropping into `in_progress` without an owner opens the existing owner form and does not change the task.

### Write API

```
POST /api/workspace                             { primary, expected }
POST /api/projects                              { name, first?, primary?, separate? }
POST /api/jira?project=<name>                   { text, base_url?, apply? }
POST /api/project/edit?project=<name>           { author, description?, links?, about? }
POST /api/tasks                                 { project, subject, description?, priority?, parent? }
POST /api/tasks/{id}/personal?project=<name>    { action, expected_status, expected_owner, expected_updated_at, expected_result, result? }
POST /api/tasks/{id}/transfer?project=<name>    { owner }
POST /api/tasks/{id}/accept?project=<name>      { accepted, expected? }
POST /api/tasks/{id}/status?project=<name>      { status, owner? }
POST /api/tasks/{id}/edit?project=<name>        { subject?, description?, priority?, owner?, blocked_by? }
POST /api/tasks/{id}/review?project=<name>      { action, reason?, to?, author?, role? }
```

- Unknown fields return `400`. Project creation returns `201` or `409` on a conflict. Transfers recheck backlog status under lock. Acceptance checks completion and, when provided, the exact result, timestamp and revision in `expected`. See the [storage and API contracts](docs/storage-and-tools-spec.md#35-workspace).
- Anti-CSRF / DNS-rebind: `Content-Type: application/json` is required (else `415`); `Origin` (when present) and `Host` must match the actual listener on `127.0.0.1:<port>` or `localhost:<port>` (else `403`). A refused request never touches the files.
- Writes go through the same store as CLI/MCP (per-project lock file + atomic replace), so board and agent writes cannot corrupt the files.
- Read API: `GET /api/projects`, `GET /api/project?project=<name>`, `GET /api/tasks?project=<name>`. Task JSON includes `work_type` and the attachment read view (`[]` when none); legacy files report `general`. Attachments are served by `GET /attachments/<task_id>/<name>?project=<name>` — recorded files only, content type by extension, traversal → `404`, missing `project` → `400`. Any other method or path → `405` / `404`. Errors are `{ "error": "..." }`. UI create/edit payloads do not accept `work_type`; edits to existing typed tasks still validate the resulting owner through the same store path.

## Model routing (P0)

`taskcraft-cli model list|resolve|check` reads a local model/provider registry. The same registry supplies role and fallback choices to `agent run`.

Config path: `--model-config <path>` (global flag), then env `TASKCRAFT_MODELS`, then `~/.taskcraft/models.json` (`%USERPROFILE%\.taskcraft\models.json` on Windows). A missing file affects only `model *` commands.

```json
{
  "version": 1,
  "providers": {
    "strata": { "kind": "openai", "base_url": "http://127.0.0.1:8080/v1", "api_key_env": null, "timeout_s": 300 },
    "paid":   { "kind": "openai", "base_url": "https://example.com/v1", "api_key_env": "PAID_API_KEY" }
  },
  "models": {
    "local-inkling": { "provider": "strata", "model": "Inkling-2-Mini-SQ-10", "tier": "local", "context": 32768 },
    "strong":        { "provider": "paid", "model": "big-model", "tier": "strong", "context": 131072 }
  },
  "roles": {
    "developer": { "chain": ["local-inkling", "strong"], "max_attempts": 2, "fallback_on": ["capacity", "timeout", "server", "transport"] }
  },
  "defaults": { "chain": ["strong"], "max_attempts": 1, "fallback_on": [] }
}
```

- `model list [--json]` prints providers, models, tiers and role chains. `api_key_env` is an env **name**; the value is never stored or printed, only `set`/`missing`.
- `model resolve <role> [--json]` prints the ordered chain; an unknown role uses `defaults`.
- `agent run` applies each provider's `timeout_s` (default 300 seconds) to both the API request and gaps between stream chunks in [Qwen Code](https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/). A fallback uses its own provider's timeout. Use `max_wall_time` to limit the entire client run.
- `model check` validates the file and fails if a referenced env var is unset. `model check --probe` additionally checks each provider's `/models` endpoint through the system `curl` (any HTTP status means reachable).
- `tier: local` is accepted only with a loopback `base_url`; `free`/`cheap`/`strong` describe policy/reporting, not quality.

### Dispatch from a manager

For a [confirmed run from the board](docs/board-manager.md), provide a trusted local policy with `ui --manager-config /path/to/board.json`. Open the configured parent, choose **Запустить менеджера** and check the roles and client access before confirming. Only ready steps run by default. To include a dependent step, check it under **После выполнения**. It starts only after all approved inputs have been delivered and rechecked. The board runs the approved workers one at a time, then asks a read-only Codex manager for a summary. Human acceptance stays separate. Without this option the board has no manager launch controls.

To [start a manager from the CLI](docs/agent-dispatch.md#запустить-менеджера-или-исполнителя-из-taskcraft), prepare a `coordination` parent and eligible direct children. Set `parent` in the operator profile, start the dispatch worker, then use `agent run` with `--role manager`, the matching `--agent-id`, `--task` and `--dispatch-config`. Ordinary dispatch takes unclaimed `pending` work. Cards with an active verification workflow follow `task workflow`.

An existing Codex session can request work through a dedicated Taskcraft MCP server. The operator supplies a local [profile file](examples/dispatch/manager.json) and [model registry](examples/dispatch/models.json). Set the project, allowed task IDs, provider, credentials and checkout before starting the worker. The example grants write access to its Codex developer.

```sh
taskcraft-cli --data-dir /path/to/data agent dispatch --config /path/to/manager.json --check
taskcraft-cli --data-dir /path/to/data agent dispatch --config /path/to/manager.json
# Configure a separate stdio MCP server in the manager with this command
taskcraft-cli --data-dir /path/to/data mcp --dispatch-config /path/to/manager.json
```

Use `agent_dispatch_status({})` to see profiles and worker availability. Submit an eligible task with `agent_dispatch`, reuse the request ID on retries, then check `agent_dispatch_status` or request interruption with `agent_dispatch_cancel`. Workers cannot recursively dispatch through their assigned MCP server. See [setup, scope, billing, recovery and local tests](docs/agent-dispatch.md).

On Windows, `--check` and task pickup probe the default MXC sandbox for Codex write profiles before starting a model. On incompatible hosts, use a read-only developer profile for proposed patches and review them in a separate checkout. The assigned MCP server checks `max_tool_calls` before each request across reconnects. Inspect `runner_mcp_call` records in the run trace for tool names and outcomes.

### Agent run (P1–P3)

`taskcraft-cli agent run [project] --role <role>` registers a worker and claims work using the role's model plan. The default `--client qwen` uses headless Qwen Code. Select `codex` for one-shot Codex, `codex-app-server` for its native protocol, or `codex-acp` and `qwen-acp` for the ACP v1 pilot. Codex requires a Responses-compatible provider. Taskcraft handles renewals, usage, delivery and release. New clients use strict reports, local recovery and a 600-second invocation limit by default. Override it with `--client-timeout-secs`.

```sh
# show the resolved chain and command without touching the task
taskcraft-cli --model-config models.json agent run myproject --role developer --task 12 --dry-run

# run one task (Qwen Code must be on PATH; --qwen-bin overrides it)
taskcraft-cli --model-config models.json agent run myproject --role developer --task 12 --once --workdir . --approval-mode auto --reserve-microusd 25000 --strict-report
```

- `--task <id>` targets a specific card. Otherwise the worker atomically takes eligible work via the session-bound assignment protocol. By default it respects owner assignments (`--require-owner` remains accepted). Use `--any-owner` to explicitly opt out.
- With `--balanced --accept-offers`, an idle worker can pick up a named subtask offered by its owner. Register a required skill with `--capability rust`. Repeat the flag for additional skills. This mode conflicts with `--task`, `--resume-attempt` and `--any-owner`. Resume uses the capabilities already on the registration.
- For a bounded shift, use `--plan 2,4 --deadline-secs 900` and optionally `--max-tasks 2`. The worker waits for dependencies and renews its registration. The deadline controls new claims. Active calls keep their own timeouts. Inspect `plan_stop` in the run log.
- `--once` stops after one task. Otherwise the runner works until idle, skipping cards already attempted in this run and new repeats it just spawned.
- After stopping the old process, inspect `agent resume myproject`. To continue an eligible ordinary attempt, supply the same `--agent-id`, `--task` and the old `--resume-attempt N` to `agent run`. The new attempt keeps the original lease length. The runner schedules renewals from the actual deadlines and keeps renewing across model changes.
- `--approval-mode auto` enables the [Qwen Code classifier](https://qwenlm.github.io/qwen-code-docs/en/users/features/approval-mode/). Scoped Taskcraft reads are pre-approved. Explicit manager and dispatch profiles also allow their scoped comment and coordination tools. Standalone headless Qwen retains its original `yolo` default. Use an isolated working directory. The runner sends the multiline brief over stdin.
- `--reserve-microusd N` covers **one client invocation**, including its internal tool loop and any classifier requests. Each fallback needs a new reservation. Set a realistic upper bound and provider-side limits. If the OS refuses to start the client, the runner cancels that reservation without recording a model call. Once a process has started, an unknown bill blocks further launches in a limited project until reconciliation.
- `--max-handoffs N` skips ordinary tasks with at least N transfers since completion, including transfers before restart. An explicit target at the limit fails before model execution. Inspect its history and decide how to continue.
- `--handoff-to testing` places a successful task in the next role's queue with a structured report. Without a handoff, success completes the task. Use the verified workflow for mandatory independent checks.
- `--verify-output "OK"` requires a developer in the project's bound checkout. The developer may create a new commit. Changing the checkout directory or the configured output files during the run can prevent submission. Restore the original binding and review any saved draft before proceeding.
- Verified-workflow cards are skipped; use `task workflow` for them.
- `--strict-report` is opt-in. Use it in automation to require one JSON report and get a nonzero exit code after cleanup if any card was released. A successful handoff counts as success. An idle run can exit zero with no work. By default a normal run still accepts prose and exit zero means the worker loop finished, even if a card returned to `pending`.
- A malformed report produces `protocol_error` and releases the card without a model retry. Provider errors still follow `fallback_on`. Each invocation retains its reported usage and any unpriced reservation.
- Read `run_finished` in `data/<project>/runs/<run_id>.jsonl` for `completed`, `handed_off` and `released`. The latter includes `blocked`, `failed`, `protocol_errors` and `reports_pending`. `loop_ok` tracks the worker loop. A report waiting for manager review always yields `ok=false` and a nonzero exit.
- A failed runner notification produces a warning and a `comment_failed` event. Check the task and its attempt before retrying. The saved outcome still applies and a fallback can proceed.
- A reopened dependency prevents new reservations and fallback launches. If the model already returned `done` and a workflow rule prevents delivery, the runner tries to save an **unaccepted report** as a checkpoint on the same attempt. The command still fails. Look for `report_checkpointed` and inspect `agent team myproject --id 12` before starting another paid call. [Recover without another invocation](docs/agent-context.md#сохранённый-ответ-при-отказе-в-сдаче).
- `model check --probe` additionally checks each provider's `/models` endpoint through the system `curl` (any HTTP status means reachable).

The MCP process started by `agent run` exposes eleven project reads, `runner_inbox` and `task_comment_add`. Call `runner_inbox` with `{"project":"myproject"}` to check for new messages and questions without advancing the cursor. It uses the current assignment and accepts no session secret or agent name. Use the task ID, author and role from the brief. A stale assignment loses the inbox preview and cannot post, even on retry. Standalone `taskcraft-cli mcp` keeps all 35 tools. The profile only limits that MCP connection. Shell commands, filesystem access and other clients need separate controls. Custom `--qwen-bin` wrappers must support a temporary JSON file as the `--mcp-config` argument.

See the [runner contract, §29](docs/storage-and-tools-spec.md), [report and MCP measurements](docs/flash-research.md), [resume and fallback experiment](docs/ergo-research.md) and [original design](docs/superpowers/specs/2026-12-03-multi-model-role-runner-design.md).

### Recover an answer after the client disconnects

Add `--stream-recovery` to `agent run` to receive individual Qwen messages. If a complete structured `done` answer survives without the final result, TaskCraft pauses the card in `blocked` and skips fallback. The default JSON mode can also salvage a complete last message when the outer array loses its closing bracket.

The board lists pending reports under **Требует внимания**. The CLI and MCP queue expose the call ID and state through `report_recovery`. Use a separate local manager to inspect the answer. Substitute the actual project, task, attempt and event from the queue.

```sh
taskcraft-cli agent register myproject --agent-id lead --role manager --lease-ttl 900
taskcraft-cli agent recover-report myproject --manager lead --id 12 --attempt 1 --event-id runner-1
```

Review the full preview. Repeat the second command with `--confirm SHA256` to keep the answer in team history or `--discard SHA256` to remove its text. Replace `SHA256` with the preview's `sha256`. Neither decision calls a model, settles billing, accepts work or queues a retry. Review any unpriced call separately. The card stays blocked until explicitly reopened.

If only your relay received the answer, use the [adapter or manual file procedure](docs/agent-context.md#восстановление-ответа-после-обрыва-клиента). Drafts are stored in the local project file. Give access to that file only to trusted participants.

### If TaskCraft itself stops

With `--stream-recovery`, the runner also protects the current call across a parent process crash. Use a local filesystem with file locks and hard links. A new `agent run` checks for interrupted calls before pickup, even if the new launch omits the flag. To scan without starting a model, use the original worker's machine and local data directory.

```sh
taskcraft-cli agent recover-runs myproject --id 12
```

Omit `--id` to scan the project. A live process keeps its call. A complete answer goes to the manager as a pending draft. An incomplete or missing answer keeps the card protected even past lease expiry. Check `runner_call` in MCP `team_status` or `agent_sync` and follow the [recovery procedure](docs/agent-context.md#если-остановился-сам-taskcraft). Reconcile unreported usage separately against the provider receipt.

## Development

```sh
cargo test                       # storage, MCP, runner and UI tests
cargo build --release --locked   # build the binary used by the probes
python scripts/probe_dispatch.py # five simulated clients, real MCP, queue, cancellation and recovery checks
python scripts/probe_dispatch_limits.py # Python 3.11+, reconnects, write limits, diagnostics and MXC preflight
python scripts/probe_dispatch_clients.py --client codex # optional installed CLIs, loopback provider
python scripts/probe_plan_review.py # saved checks, blockers, acceptance and read-only clients
python scripts/probe_workspace.py # primary selection, restart, personal work and an MCP race
python scripts/probe_workspace_roots.py # consistent CLI/MCP/UI discovery inside one Git repository
python scripts/probe_intake.py    # observation, analysis, development, independent verification and acceptance
python scripts/probe_jira.py      # offline preview, retry, conflicts and limited disclosure
python scripts/measure_workspace.py # optional loopback measurements over 11 projects
python scripts/probe_team.py     # two MCP processes, exclusive claim, role handoff and cited context
python scripts/probe_balanced.py # compare ordinary and balanced claims across independent sessions
python scripts/probe_team_load.py # owner consent, concurrent pickup, mock runner, recovery and progress alerts
python scripts/probe_checkpoint.py # recovery across attempts, a manual reopen and idempotent retries
python scripts/probe_verified_lease.py # renewal of a verified attempt and legacy data
python scripts/probe_peers.py     # independent requests, concurrent answer and withdrawal
python scripts/probe_review_packet.py # exact Git evidence, stale reports and read-only access
python scripts/probe_observed.py  # activity, unknown time and explicit waits
python scripts/probe_plan_wait.py --real-expiry # plan visibility, release and registration replacement
python scripts/probe_chain.py --real-expiry # two bounded workers over a dependency graph
python scripts/probe_decisions.py  # cross-project inbox on eight temporary projects
python scripts/probe_shift.py    # offline crash, transfer, changed requirement and independent check
python scripts/probe_coordination.py # three MCP processes, inbox, overlap, help, retry and read comparison
python scripts/probe_request_counts.py # CLI, MCP, Qwen results, late receipts and replays, offline
python scripts/probe_risks.py        # 20 issues, CLI, HTTP and independent MCP readers
python scripts/probe_telegram.py     # local answer retry and race, simulated Telegram, no token
python scripts/probe_pr_links.py     # local gh fixture built with rustc, add --real-interval for a minute-long poll
python scripts/probe_continuity.py   # restart, verification of a Git revision and usage coverage
python scripts/probe_mcp.py      # MCP stdio end-to-end probe → PROBE OK
python scripts/probe_runner.py   # scoped MCP, stale writes, report handling and CLI exits, offline
python scripts/probe_report_recovery.py  # interrupted answers, manager races and adapter, offline
python scripts/probe_runner_crash.py --real-expiry  # kill a test runner and recover past the lease, offline
python scripts/probe_runner.py --real-expiry  # also race a resumed runner past its first 60-second deadline
python scripts/probe_parallel.py # concurrent writers: 2 processes × 5 creates × 10 rounds → PARALLEL OK
python scripts/probe_ui.py       # board HTTP contract + human write actions → UI PROBE OK
python scripts/probe_attachments.py # attachments: CLI + MCP task_get + preview route → PROBE ATTACHMENTS OK
python scripts/probe_recurring.py   # repeat + spawned instance + reopen safety → PROBE RECURRING OK
python scripts/probe_review.py      # review stage over CLI + MCP + API → PROBE REVIEW OK
python scripts/probe_bus_agent.py# bus agent POC: 2 agents × task_wait/claim/complete → BUS AGENT POC OK
```

Probes are Python 3.10+ stdlib-only, use temporary data dirs, and never touch your real data. All pipe IO is explicit UTF-8 bytes.

### Bus agent (POC)

```sh
# Start a temp data dir and create a project with pending tasks
taskcraft-cli --data-dir /tmp/probe project create myproject
taskcraft-cli --data-dir /tmp/probe task create myproject "Task for agent-a" --status pending --owner agent-a
taskcraft-cli --data-dir /tmp/probe task create myproject "Task for agent-b" --status pending --owner agent-b

# Run two independent agents (each in its own terminal)
python tasks/bus_agent.py --data-dir /tmp/probe --project myproject --agent agent-a --role agent --once
python tasks/bus_agent.py --data-dir /tmp/probe --project myproject --agent agent-b --role agent --once
```

Each agent connects via stdio MCP to the same data directory, picks up its owned task via `task_wait`, claims it, adds a comment with `role=agent`, sets `result`, and completes the task. All runs use temporary data directories; the live `data/` is never touched. Logs go to stderr; clean shutdown on stdin EOF.

Design docs: [storage & tools spec](docs/storage-and-tools-spec.md) · [UI spec](docs/ui-spec.md) · [bus spec](docs/bus-spec.md) · [multi-agent architecture](docs/multi-agent-architecture.md).
## Процессы на доске

В **Процессы → Решения** собраны открытые вопросы и материалы на приёмку из всех проектов. Если карточка требует и ответа, и проверки версии, она появится один раз с двумя действиями. Чтобы увидеть только свои вопросы, введите имя в поле «Адресат». Чтобы проверить результат, откройте исходную карточку.

В разделе **Процессы** также доступны шаблоны, дерево подзадач, правила запуска и недельный отчёт. Ответы на вопросы можно передавать из Slack или личного чата Telegram. [Сценарии, метрики и подключение адаптеров](docs/project-workflows.md)
