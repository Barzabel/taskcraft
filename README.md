# taskcraft

Local-first task tracker for AI agent teams and humans. One Rust binary, three faces:

- **CLI** for people — create, update, list tasks and journals.
- **MCP stdio server** for agents — 8 tools over JSON-RPC, works with any MCP client (Qwen Code, Claude, etc.).
- **Kanban board** (`ui`) — local web board on `127.0.0.1`, embedded in the binary, zero external requests. The human side of the tracker: create a backlog task, transfer it to development, confirm acceptance.

No databases, no services, no network. Everything lives in plain human-readable files you can open in Notepad, diff, and commit.

## Quick start

```sh
cargo build --release

# create a project and a task
./target/release/taskcraft-cli project create myproject
./target/release/taskcraft-cli task create myproject "First task" --status backlog

# watch the board
./target/release/taskcraft-cli ui
# → http://127.0.0.1:7878/
```

Windows: use `target\release\taskcraft-cli.exe`.

## Storage

Data root: `--data-dir <path>` or env `TASKCRAFT_DATA_DIR` (default: `data` relative to cwd, or the matching ancestor's `data` when the project is inferred). A missing project is reported together with the data dir that was searched, plus the hint how to set it (`project 'x' not found in data dir '<abs path>' (set --data-dir <path> or TASKCRAFT_DATA_DIR; list projects: taskcraft-cli project list)`).

Each project is a directory of plain files:

```
data/<project>/
  project.json   { name, created_at }
  tasks.json     { project, next_id, tasks: [Task] }
  JOURNAL.md     append-only markdown log
```

**Task fields (key order is part of the file format):** `id`, `project`, `subject`, `description`, `result`, `status`, `priority` (`low|medium|high|critical`, default `medium`), `human_accepted` (bool, default `false`), `owner` (nullable), `blocked_by` (stored), `created_at`, `updated_at`. Responses add computed `blocks`. Fields introduced in later versions carry `#[serde(default)]`, so older files keep reading cleanly.

**Statuses:** `backlog → refinement → pending → in_progress → testing → blocked → completed`, plus hidden `deleted` (visible via `task_get` or explicit filter). Ids are sequential per project and never reused.

**Durability & concurrency:** writes go through a per-project lock file (retry 20 ms up to 5 s, stale locks > 10 s removed); `tasks.json` is replaced atomically (tmp + rename), readers never block. Files are UTF-8 without BOM, LF, 2-space indent. Safe for several agent processes writing at once.

## CLI

```sh
taskcraft-cli project list
taskcraft-cli project create <name>
taskcraft-cli task create [<project>] <subject> [--status <st>] [--priority <p>] [--description <text>] [--owner <name>] [--blocked-by <id,id>]
taskcraft-cli task update [<project>] <id> [--subject ...] [--description ...] [--status ...] [--priority ...] [--owner ...] [--blocked-by ...]
taskcraft-cli task list [<project>] [--status <st>] [--priority <p>] [--owner <name>] [--markdown]
taskcraft-cli task get [<project>] <id>
taskcraft-cli task export [<project>] --markdown [--status <st> ...]
taskcraft-cli task import [<project>] <file|-> [--status <st>] [--owner <name>] [--author <name>] [--dry-run] [--no-skip-duplicates]
taskcraft-cli task claim [<project>] <id> --agent <a> [--require-owner] [--lease-ttl <sec>]
taskcraft-cli task release [<project>] <id> --agent <a> [--force]
taskcraft-cli task heartbeat [<project>] <id> --agent <a>
taskcraft-cli task next [<project>] --agent <a> [--role <r>] [--require-owner]
taskcraft-cli task wait [<project>] --agent <a> [--timeout-ms <ms>] [--poll-ms <ms>]
taskcraft-cli task comment add [<project>] <id> --author <a> --role <r> --text <text>
taskcraft-cli task comment list [<project>] <id> [--limit <n>]
taskcraft-cli journal append [<project>] <text> [--author <name>]
taskcraft-cli journal read [<project>] [--limit <N>]
```

An explicit `<project>` always wins. When it is omitted and neither `--data-dir` nor `TASKCRAFT_DATA_DIR` is set, the CLI walks from cwd through its ancestors and uses the nearest `<ancestor>/data/<ancestor-directory-name>/project.json`; both that project name and data root are used. Thus the same command works in the project root and any nested directory. With an explicit data dir, only `<data-dir>/<cwd-basename>/project.json` is accepted. A differently named sole project is never guessed, and multiple projects without a basename match produce an ambiguity error. Missing or ambiguous detection asks for an explicit project instead of selecting one silently.

For a one-operand command the single positional value is always the operand, not the project: for example, `task create "Fix docs"` infers the project, while `task create myproject "Fix docs"` remains explicit. Likewise, `task get 12` means task 12 in the inferred project.

`--owner ""` unassigns. Output: `#<id> [<status>] <subject>`; errors go to stderr with a non-zero exit code.

### Markdown checklist: export → import (§8)

```sh
taskcraft-cli task export <project> --markdown [--status pending --status testing] > tasks.md
taskcraft-cli task import <project> tasks.md --author me
```

`task export --markdown` (and `task list --markdown`) prints the same format `task import` reads, so a round-trip keeps `subject`, `status`, `priority`, `owner` and `description` (ids are reassigned — import never reuses them). The checklist is `- [ ] subject` lines with the description as an indented block; per-task status/priority/owner travel in a single-line HTML comment above the task:

```markdown
<!-- taskcraft: {"id":12,"status":"pending","priority":"high","owner":"dev"} -->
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

Discussion lives in append-only comments — one file per task
(`data/<project>/comments/<task_id>.json`), never inside `tasks.json`, and they do not
change the task's `updated_at`:

```sh
taskcraft-cli task comment add myproject 12 --author developer2 --role developer --text "сделано, жду приёмку"
taskcraft-cli task comment list myproject 12 --limit 5
```

`role` comes from the fixed set: `человек`, `leader`, `manager`, `analyst`, `designer`,
`developer`, `tester`, `agent`, `system`. There is no edit or delete — a correction is a
new comment.

## MCP server

```sh
taskcraft-cli mcp
```

Newline-delimited JSON-RPC over stdio; stdout carries protocol only, logs go to stderr; clean exit on stdin EOF. Built on [rmcp](https://crates.io/crates/rmcp).

**Tools (15):** `project_list`, `project_create`, `task_create`, `task_update`, `task_list`, `task_get`, `journal_append`, `journal_read`, `task_claim`, `task_release`, `task_next`, `task_wait`, `task_heartbeat`, `task_comment_add`, `task_comments_read`.

Success: `isError: false`, `structuredContent` + same JSON in `content[0].text`. Domain errors: `isError: true` with actionable messages. Invalid arguments: JSON-RPC `-32602`.

> SDK note (SEP-2106): for clients on protocol < 2026-07-28, rmcp delivers array results (`task_list`, `project_list`, `journal_read`) via `content[0].text` only; `structuredContent` for arrays appears on 2026-07-28+.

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

Use absolute paths — the data root must not depend on the client's working directory. On Windows, escape backslashes (`C:\\path\\taskcraft-cli.exe`).

## Kanban board

```sh
taskcraft-cli ui [--port 7878] [--data-dir <path>]
```

- Seven columns by stored status, priority chip on every card (raw enum, `critical` emphasized), cards sorted by priority then id, task detail drawer, project selector (remembered in `localStorage`), 5-second polling with diff updates.
- Binds **only** to `127.0.0.1`; HTML/JS/CSS embedded, no external resources.
- Stop with `Ctrl+C` (exit code 0, port released).

### Human actions on the board

The board is the human side of the tracker — agents keep using CLI/MCP. Exactly three write actions exist, nothing else is editable from a browser:

| Action | Where | Effect |
| --- | --- | --- |
| **New task** | header button → form panel | creates a task in `backlog` with `owner: null` and `human_accepted: false`; project comes from the selector, priority defaults to `medium` |
| **Transfer to development** | backlog card → drawer | `backlog → in_progress` plus a mandatory `owner` |
| **Confirmed by human** | drawer of a `completed` task | sets or clears `human_accepted`; while true, the card carries a «подтверждено человеком» badge |

`human_accepted` is human-only by design: MCP `task_update` rejects it with `human_accepted can only be set by human via UI`, and the CLI has no flag for it. Moving a task out of `completed` resets it to `false`. Agent answers (`result`) and human confirmation are separate fields and are never mixed.

Keyboard: a card opens on click anywhere on it, or on `Enter`/`Space` when its subject button has focus; `Esc` closes the drawer and returns focus to that card. Status changes are done by dragging a card between columns or via the select in the drawer (or CLI/MCP). Dropping into `in_progress` without an owner opens the existing owner form and does not change the task.

### Write API

```
POST /api/tasks                                 { project, subject, description?, priority? }
POST /api/tasks/{id}/transfer?project=<name>    { owner }
POST /api/tasks/{id}/accept?project=<name>      { accepted }
POST /api/tasks/{id}/status?project=<name>      { status, owner? }
```

- Payloads are strict — unknown keys give `400`. Create always lands in `backlog`; transfer works only from `backlog`, accept only on `completed` (otherwise `409`). Status change: `status` must be one of `backlog, refinement, pending, in_progress, testing, blocked, completed` (not `deleted`); `in_progress` requires `owner` (existing or provided); `deleted` is not allowed via UI.
- Anti-CSRF / DNS-rebind: `Content-Type: application/json` is required (else `415`); `Origin` (when present) and `Host` must be `127.0.0.1:7878` or `localhost:7878` (else `403`). A refused request never touches the files.
- Writes go through the same store as CLI/MCP (per-project lock file + atomic replace), so a board write and an agent write cannot corrupt `tasks.json`.
- Read API: `GET /api/projects`, `GET /api/tasks?project=<name>`. Any other method or path → `405` / `404`. Errors are `{ "error": "..." }`.

## Development

```sh
cargo test                       # unit tests: storage + all 15 MCP handlers + ui
python scripts/probe_mcp.py      # MCP stdio end-to-end probe → PROBE OK
python scripts/probe_parallel.py # concurrent writers: 2 processes × 5 creates × 10 rounds → PARALLEL OK
python scripts/probe_ui.py       # board HTTP contract + human write actions → UI PROBE OK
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

Design docs: [storage & tools spec](docs/storage-and-tools-spec.md) · [UI spec](docs/ui-spec.md) · [bus spec](docs/bus-spec.md).
