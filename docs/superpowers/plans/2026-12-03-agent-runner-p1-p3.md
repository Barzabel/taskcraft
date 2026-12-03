# Agent Runner P1–P3 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `taskcraft agent run` выполняет задачи через role-resolved модели: lifecycle в harness, Qwen Code headless как движок, fallback между провайдерами, trace и probe.

**Architecture:** Новый `src/runner.rs` использует `Store` напрямую для register/next/claim/heartbeat/complete/release и запускает `qwen --bare` в изолированном `QWEN_HOME`. Модель читает задачу через MCP taskcraft (read-mostly surface) и работает в `--workdir`. Секреты только через env. После P3 — саморевью, коммит и push в master по явной команде пользователя.

**Tech Stack:** Rust edition 2024, std::process, serde_json, chrono; без новых зависимостей. Fake Qwen для тестов — Python-скрипт + `.cmd`/`.sh` shim.

**Spec:** `docs/superpowers/specs/2026-12-03-multi-model-role-runner-design.md` (§6–§8).

## Global Constraints

- Lifecycle принадлежит harness; модель не меняет status/owner/work_type/claims. Enforcement — `--exclude-tools`.
- Ключи не попадают в argv, trace, комментарии, `tasks.json`; local/free получают очищенное окружение.
- Verified-workflow карточки (`workflow != null`) не обрабатываются: skip до claim, ошибка при `--task`.
- Fallback только по классам из `fallback_on`; `blocked/failed` → release без fallback; `unknown` → release.
- `--workdir` между попытками не откатывается.
- Коммит/push только в конце после саморевью; staging только файлов фичи.

## Review Focus

- Гонка claim: проигранный claim не должен ронять цикл.
- Истёкший registration/task lease во время долгого child-процесса.
- `is_error`/битый JSON/пустой `structured_result` от Qwen.
- Отсутствие env ключа у платной модели — понятная ошибка до запуска.
- Утечка env/ключа в trace/комментарии/фейковый capture.

---

### Task 1: `ResolvedPlan` + каркас `agent run --dry-run`

**Files:**
- Modify: `src/models.rs` (`ResolvedPlan`, `ModelConfig::plan`, тест)
- Create: `src/runner.rs` (опции, `run`, dry-run, `build_qwen_command`, `build_settings_json`, `build_mcp_config`, `build_prompt`, `role_contract`)
- Modify: `src/main.rs` (`mod runner;`, `AgentCmd::Run`, dispatch, `resolve_command_project`)
- Test: `src/models.rs`, `src/runner.rs`

**Interfaces:**
- Consumes: `ModelConfig::load`, `resolve_config_path`, `ResolvedModel`, `ErrorClass` из P0.
- Produces: `ResolvedPlan { role, chain, max_attempts, fallback_on, max_wall_time, max_tool_calls }`; `ModelConfig::plan(role)`; `RunOptions`; `runner::run(store, data_dir, opts)`; `runner::build_qwen_command(...)`; `runner::build_settings_json(...)`; `runner::build_mcp_config(...)`; `runner::build_prompt(...)`; `runner::role_contract(...)`.

- [ ] **Step 1: Падающий тест `plan`**

```rust
#[test]
fn plan_uses_role_policy_and_defaults() {
    let config = valid_config();
    let plan = config.plan("developer").unwrap();
    assert_eq!(plan.chain.len(), 2);
    assert_eq!(plan.max_attempts, 2);
    assert_eq!(plan.fallback_on, vec![ErrorClass::Capacity, ErrorClass::Timeout]);
    let fallback = config.plan("tester").unwrap();
    assert_eq!(fallback.chain.len(), 1);
    assert_eq!(fallback.max_attempts, 1);
}
```

- [ ] **Step 2: FAIL** — `cargo test models::plan_uses --no-fail-fast`

- [ ] **Step 3: Реализовать `ResolvedPlan` и `plan`** (см. сигнатуры выше), `pub` поля, `Serialize`.

- [ ] **Step 4: PASS** — `cargo test models::`

- [ ] **Step 5: Падающие тесты каркаса runner**

```rust
#[test]
fn settings_use_env_name_and_never_a_secret_value() {
    let model = ResolvedModel { alias:"m".into(), provider_id:"p".into(), kind: ProviderKind::OpenAi,
        base_url:"https://example.com/v1".into(), api_key_env:Some("MY_KEY".into()),
        model:"big".into(), tier: Tier::Strong, context: Some(1000), timeout_s: 60 };
    let settings = build_settings_json(&model).to_string();
    assert!(settings.contains("MY_KEY"));
    assert!(!settings.contains("secret-value"));
}

#[test]
fn mcp_config_points_to_current_binary_and_data_dir() {
    let value = build_mcp_config(Path::new("/tmp/taskcraft-cli"), Path::new("/tmp/data"));
    let text = value.to_string();
    assert!(text.contains("taskcraft-cli"));
    assert!(text.contains("TASKCRAFT_DATA_DIR"));
}

#[test]
fn prompt_contains_task_identity_and_no_lifecycle_rights() {
    let prompt = build_prompt("p", 7, "Fix it", WorkType::Development, "developer", Path::new("/work"));
    assert!(prompt.contains("task_get"));
    assert!(prompt.contains("#7"));
    assert!(prompt.contains("Do not change"));
}
```

- [ ] **Step 6: FAIL** — `cargo test runner:: --no-fail-fast`

- [ ] **Step 7: Реализовать каркас** и CLI `AgentCmd::Run` с `--dry-run`. `run()` при dry-run печатает role/chain/attempts/fallback и команду первого модельного запуска, не создавая `agents.json` и не меняя задачу. `RunOptions` содержит `idle_timeout`, `poll_interval`, `heartbeat_interval: Option<Duration>`, `trace_dir: Option<PathBuf>` для тестов.

- [ ] **Step 8: PASS + полный прогон** — `cargo test`

---

### Task 2: Lifecycle + fake Qwen (успех, blocked, release)

**Files:**
- Modify: `src/runner.rs`
- Test: `src/runner.rs` (`#[cfg(test)]`, fake Qwen через Python shim)

**Interfaces:**
- Consumes: Task 1.
- Produces: `run_attempt`, `AttemptOutcome`, `RunReport`, `AttemptRecord`, `Trace`, `Heartbeat`, `format_result`, `parse_qwen_output`.

- [ ] **Step 1: Fake Qwen helper в тестах**

`fake_qwen(dir)` пишет `fake_qwen.py` и shim (`fake-qwen.cmd` на Windows / `fake-qwen.sh` на Unix, chmod +x). Python читает `FAKE_QWEN_MODE`, `TASKCRAFT_ATTEMPT`, `FAKE_QWEN_CAPTURE_DIR`; пишет argv и env в capture; режимы: `success`, `blocked`, `fail-first-capacity`, `fail-400`, `bad-json`, `slow`. Вывод — JSON-массив с финальным `type=result` и `structured_result`.

- [ ] **Step 2: Падающие тесты**

```rust
#[test]
fn run_completes_task_with_fake_qwen_and_records_model() { /* ... */ }
#[test]
fn fallback_uses_next_model_on_capacity() { /* ... */ }
#[test]
fn bad_request_releases_without_fallback() { /* ... */ }
#[test]
fn blocked_outcome_releases_without_fallback() { /* ... */ }
#[test]
fn dry_run_does_not_touch_task_or_registry() { /* ... */ }
#[test]
fn local_model_gets_scrubbed_env_without_parent_secret() { /* ... */ }
```

Assertions: статус `completed`, `result` содержит `final_model`/summary; комментарий содержит alias; trace содержит `attempt_started/attempt_finished/task_completed`; fallback: 2 попытки, финальная модель `m2`, комментарий `falling back`; bad request/blocked: статус `pending`, одна попытка; dry-run: `agents.json` отсутствует, задача `pending`; capture env не содержит `PARENT_SECRET`.

- [ ] **Step 3: FAIL** — `cargo test runner:: --no-fail-fast`

- [ ] **Step 4: Реализовать lifecycle**

- `run`: register → loop `task_next_with_session` (пропуск `workflow`, `skipped` set) → `task_claim_with_session` → `process_task` → cleanup drain/deregister. При `--task`: `task_get`, ошибка для workflow, claim, обработка, выход.
- `process_task`: цикл `0..max_attempts`, `run_attempt`, fallback по `plan.fallback_on`, запись `AttemptRecord`, completion/release, комментарии.
- `run_attempt`: temp `QWEN_HOME` + settings.json, `build_qwen_command`, `Heartbeat`, `output()`, остановка heartbeat, удаление temp, классификация/парсинг.
- `Heartbeat`: отдельный поток, `agent_heartbeat` + `task_heartbeat`, интервал `heartbeat_interval` или `min(registration_ttl, lease_ttl)/3` (минимум 1s), stop+join.
- `Trace`: `data/<project>/runs/<run_id>.jsonl` или `trace_dir`; события без секретов.

- [ ] **Step 5: PASS** — `cargo test runner::`

---

### Task 3: P2 — реальный Qwen smoke (ручной, не CI)

**Files:**
- Create: `scripts/smoke_agent_run.py` (временный data-dir, конфиг из env, одна задача, запуск `taskcraft-cli agent run`, проверки)
- Modify: `README.md` (пример `agent run`, переменные, границы)

**Interfaces:**
- Consumes: Task 2.
- Produces: подтверждённый запуск реальной модели; корректировки парсера/настроек по факту.

- [ ] **Step 1: Написать smoke-скрипт**

Создаёт temp data-dir/project/task (`general`, pending), temp workdir, `models.json` с провайдером из `QWEN_SMOKE_BASE_URL`/`QWEN_SMOKE_API_KEY_ENV`/`QWEN_SMOKE_MODEL` (дефолт — QwenCloud `deepseek-v4.1-flash`). Задача: создать `hello.txt` с `hi`. Запускает `taskcraft-cli --data-dir <tmp> agent run <project> --role developer --task 1 --once --workdir <tmp>`. Проверяет: exit 0, `hello.txt` существует, задача `completed`, result содержит модель. Ключ читается из env, не печатается.

- [ ] **Step 2: Запустить smoke** (если env ключ доступен) и поправить `build_settings_json`/парсер по фактическому выводу Qwen. Если ключа нет — зафиксировать блокер, не имитировать успех.

- [ ] **Step 3: README** — раздел `agent run` с примером и `--dry-run`.

---

### Task 4: P3 — fallback/trace hardening + `model check --probe`

**Files:**
- Modify: `src/runner.rs` (trace heartbeat/fallback детали, usage)
- Modify: `src/models.rs` (`probe_url`, `ProbeResult`)
- Modify: `src/main.rs` (`model check --probe`)
- Modify: `README.md`
- Test: `src/models.rs`, `src/runner.rs`

**Interfaces:**
- Consumes: Tasks 1–3.
- Produces: `probe_url(url, timeout_s) -> ProbeResult`, `ModelCmd::Check { probe: bool }`.

- [ ] **Step 1: Падающий тест probe**

```rust
#[test]
fn probe_detects_a_local_http_listener() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            use std::io::Write;
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
        }
    });
    let result = probe_url(&format!("http://127.0.0.1:{port}/v1"), 5);
    assert!(result.reachable, "{result:?}");
}
```

- [ ] **Step 2: FAIL** — `cargo test models::probe --no-fail-fast`

- [ ] **Step 3: Реализовать `probe_url` через `curl`** (`--max-time`, `-o NUL`/`/dev/null`, `-w %{http_code}`); любой HTTP-код = reachable, отсутствие curl/сеть = `reachable=false` с detail. `model check --probe` печатает статус по провайдерам и завершается ошибкой при unreachable.

- [ ] **Step 4: PASS** — `cargo test models::`

- [ ] **Step 5: Trace/fallback hardening**

Добавить в trace `heartbeat`, `fallback` (from/to/class), `usage` из result message. Тест `fallback_uses_next_model_on_capacity` дополнительно проверяет события `fallback` и `attempt_finished` с `error_class=capacity`; `run_completes...` проверяет `usage`.

- [ ] **Step 6: Полная проверка** — `cargo test && cargo build --release && python scripts/probe_models.py && python scripts/probe_mcp.py`

---

### Task 5: Саморевью

- [ ] Прочитать `git diff` только своих файлов; проверить утечки секретов, лишние изменения, соответствие спеке.
- [ ] Прогнать все тесты/пробы ещё раз; зафиксировать результат.
- [ ] Исправить найденное, повторить проверку.
- [ ] Подготовить коммит только файлов фичи (`src/models.rs`, `src/runner.rs`, `src/main.rs`, `README.md`, `scripts/probe_models.py`, `scripts/smoke_agent_run.py`, новые docs). Не включать чужие изменения `data/*`, `src/store.rs`, `src/ui*`, `integrations/` и т.п.
- [ ] Коммит и push в `master` по явной команде пользователя.

## Self-Review

- Spec coverage: §6 CLI/lifecycle → Tasks 1–2; §6.2 fallback/outcome → Task 2; §7 `model check --probe` → Task 4; P2 smoke → Task 3; §8 P1–P3 закрыты, P4 (локальный пресет) остаётся отдельным планом.
- Типы согласованы: `ResolvedPlan`, `RunOptions`, `RunReport`, `AttemptRecord`, `ProbeResult` используются одинаково.
- Review Focus закрыт тестами Task 2/4; реальный Qwen smoke — Task 3.