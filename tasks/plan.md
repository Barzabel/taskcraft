# Implementation Plan: parallel tails and multi-agent design

## Overview

Work on #4 and #2 in parallel with design work for #70 and #5/#71. Product code is limited to the CLI and UI slices; role-based multi-agent behavior is designed before implementation. Tasks are tracked in taskcraft, not `tasks/todo.md`.

## Architecture Decisions

- Preserve local-first storage and the existing store lock/atomic-write path.
- Keep concurrent agents on disjoint files. Main integrates and reviews all changes.
- #4 infers a project only when the nearest repository/data root gives one unambiguous existing project; otherwise existing CLI behavior and errors remain.
- #2 edits core task fields through a strict localhost write route. Deletion remains out of scope; accepted status/drag/comment behavior must not regress.
- #70 and #5/#71 produce reviewed design documents before any schema/API changes.

## Task List

1. #4 — cwd-based project detection. Files: `src/main.rs`, focused tests/docs if needed. Acceptance: omitted project works in an unambiguous project root, explicit project remains authoritative, ambiguous/missing detection fails clearly, tests pass.
2. #2 — UI editing of subject, description, priority, owner and dependencies. Files: `src/ui/index.html`, `src/ui.rs`, `scripts/probe_ui.py`, `docs/ui-spec.md`. Acceptance: strict validated writes persist, keyboard/focus behavior remains, UI/API probes and browser checks pass.
3. #70 — architecture for heterogeneous role-bearing agents. File: `docs/multi-agent-architecture.md`. Acceptance: identity, roles, routing, transport, lifecycle, security, migration and phased implementation are covered.
4. #5/#71 — workflow stages and role/task pickup matrix. File: `docs/workflow-roles.md`. Acceptance: status/type × role matrix, transitions, ownership/claim rules, contention/recovery and examples are covered.

## Checkpoints

- Each agent reports changed files, evidence and unresolved decisions; no agent commits or pushes.
- Main reviews all diffs and resolves contract conflicts before integration.
- Run full Rust tests, release build and all probes on the integrated result.
- Human acceptance precedes any `human_accepted=true` update.

## Risks and Mitigations

| Risk | Mitigation |
|---|---|
| #4 changes CLI positional parsing | Explicit project wins; ambiguity is an error; cover existing command behavior |
| #2 expands write surface | Strict payloads, existing security checks, no deletion, browser regression |
| #70 and #71 diverge | Keep them documentation-only; main reconciles into one implementation sequence |
| Concurrent edits corrupt data | Agents never touch `data/` or live board; main alone updates taskcraft |
