# Model Routing P0 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Реализовать контракт «роль → модель → fallback»: загрузка/валидация `models.json`, резолв цепочки, классификация ошибок и CLI `model list|resolve|check`.

**Architecture:** Новый изолированный модуль `src/models.rs` без сети и без изменений store/MCP. `main.rs` только парсит команду, вызывает чистые функции модуля и печатает результат. Секреты читаются только как имена env; значения не сериализуются.

**Tech Stack:** Rust edition 2024, serde/serde_json, clap derive, anyhow в CLI. Новых зависимостей нет.

**Spec:** `docs/superpowers/specs/2026-12-03-multi-model-role-runner-design.md` (согласован).

## Global Constraints

- Конфиг по умолчанию: `%USERPROFILE%\.taskcraft\models.json` / `~/.taskcraft/models.json`; переопределение — глобальный `--model-config` или env `TASKCRAFT_MODELS`.
- `version` обязателен и равен `1`; `tier`: `local|free|cheap|strong`; `local` — только loopback URL.
- `api_key_env` — имя переменной; значение env никогда не попадает в stdout, JSON, ошибки и тесты.
- MCP tool count остаётся 24; store/claim/workflow не меняются.
- `model check --probe` и любые сетевые вызовы в P0 не входят (P3).
- Тесты: `cargo test`; probe-скрипты stdlib-only и работают на временных каталогах.
- Коммиты только по явной просьбе пользователя.

## Review Focus

- Битый `models.json` (пустая chain, неизвестный alias/provider, `max_attempts` вне диапазона) → точная ошибка, а не panic.
- `local`-модель с не-loopback URL → отказ валидации.
- Отсутствующий env ключа → `model check` сообщает provider/env, не раскрывая значение.
- Неизвестная роль → `defaults`, а не ошибка.
- `classify` не должен путать 503/429 с auth/400 и не должен fallback-ить `unknown`.

---

### Task 1: Конфиг, валидация и резолв

**Files:**
- Create: `src/models.rs`
- Modify: `src/main.rs:4-9` (добавить `mod models;`)
- Test: `src/models.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: ничего из других задач.
- Produces: `ModelConfig::load`, `ModelConfig::validate`, `ModelConfig::resolve`, `default_config_path`, `resolve_config_path`, `is_loopback_url`, `Tier`, `ErrorClass`, `ResolvedModel`, `ModelConfigError` — используются Task 2 и Task 3.

- [ ] **Step 1: Написать падающие тесты конфигурации**

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_cfg(dir: &std::path::Path, text: &str) -> std::path::PathBuf {
        let path = dir.join("models.json");
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(text.as_bytes()).unwrap();
        path
    }

    const VALID: &str = r#"{
      "version": 1,
      "providers": {
        "local": {"kind":"openai","base_url":"http://127.0.0.1:1234/v1","api_key_env":null,"timeout_s":300},
        "paid": {"kind":"openai","base_url":"https://example.com/v1","api_key_env":"PAID_KEY","timeout_s":60}
      },
      "models": {
        "local-coder": {"provider":"local","model":"qwen2.5-coder-7b","tier":"local","context":32768},
        "strong": {"provider":"paid","model":"big-model","tier":"strong","context":131072}
      },
      "roles": {
        "developer": {"chain":["local-coder","strong"],"max_attempts":2,"fallback_on":["capacity","timeout"]}
      },
      "defaults": {"chain":["strong"],"max_attempts":1,"fallback_on":[]}
    }"#;

    #[test]
    fn loads_valid_config_and_resolves_role_chain() { /* ... */ }
    #[test]
    fn unknown_role_uses_defaults() { /* ... */ }
    #[test]
    fn rejects_unknown_provider_and_model_refs() { /* ... */ }
    #[test]
    fn rejects_empty_duplicate_and_bad_attempt_chains() { /* ... */ }
    #[test]
    fn rejects_non_loopback_local_provider() { /* ... */ }
    #[test]
    fn missing_file_and_bad_json_are_errors() { /* ... */ }
    #[test]
    fn loopback_detection_accepts_localhost_127_and_ipv6_only() { /* ... */ }
}
```

Assertions: `resolve("developer")` возвращает алиасы `["local-coder","strong"]` с `provider_id`/`base_url`/`api_key_env`; `resolve("tester")` → `["strong"]` из defaults; `resolve("developer")[0].tier == Tier::Local`; `is_loopback_url("http://localhost:1234/v1")`, `http://127.0.0.1:1234/v1`, `http://[::1]:1234/v1` → true; `https://example.com` и `http://0.0.0.0:1234` → false.

- [ ] **Step 2: Запустить тесты — убедиться, что не компилируются/падают**

Run: `cargo test models:: --no-fail-fast`
Expected: FAIL (модуль/типы не определены).

- [ ] **Step 3: Реализовать типы, загрузку, валидацию, резолв**

Сигнатуры:

```rust
pub const CONFIG_ENV: &str = "TASKCRAFT_MODELS";
pub const DEFAULT_CONFIG_DIR: &str = ".taskcraft";
pub const DEFAULT_CONFIG_FILE: &str = "models.json";

pub fn default_config_path() -> Result<PathBuf, ModelConfigError>;
pub fn resolve_config_path(explicit: Option<&Path>) -> Result<PathBuf, ModelConfigError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind { OpenAi }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier { Local, Free, Cheap, Strong }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass { Capacity, Timeout, Server, Transport, Context, Auth, BadRequest, Policy, Unknown }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provider {
    pub kind: ProviderKind,
    pub base_url: String,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default = "default_timeout_s")]
    pub timeout_s: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelDef {
    pub provider: String,
    pub model: String,
    pub tier: Tier,
    #[serde(default)]
    pub context: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RolePolicy {
    pub chain: Vec<String>,
    pub max_attempts: u32,
    #[serde(default)]
    pub fallback_on: Vec<ErrorClass>,
    #[serde(default)]
    pub max_wall_time: Option<String>,
    #[serde(default)]
    pub max_tool_calls: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelConfig {
    pub version: u32,
    pub providers: BTreeMap<String, Provider>,
    pub models: BTreeMap<String, ModelDef>,
    #[serde(default)]
    pub roles: BTreeMap<String, RolePolicy>,
    pub defaults: RolePolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedModel {
    pub alias: String,
    pub provider_id: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub api_key_env: Option<String>,
    pub model: String,
    pub tier: Tier,
    pub context: Option<u64>,
    pub timeout_s: u64,
}

pub fn is_loopback_url(url: &str) -> bool;
impl ModelConfig {
    pub fn load(path: &Path) -> Result<Self, ModelConfigError>;
    pub fn validate(&self) -> Result<(), ModelConfigError>;
    pub fn resolve(&self, role: &str) -> Result<Vec<ResolvedModel>, ModelConfigError>;
}
```

`default_timeout_s() -> 300`. `resolve_config_path`: explicit → env `TASKCRAFT_MODELS` → `default_config_path`. `default_config_path`: `USERPROFILE` (Windows) или `HOME`, иначе `ModelConfigError::NoHome`.

`ModelConfigError` — enum с `Display + Error`: `NoHome`, `Io{path, source}`, `Json{path, message}`, `UnsupportedVersion(u32)`, `InvalidProvider{provider, reason}`, `UnknownProvider{model, provider}`, `EmptyChain{role}`, `DuplicateModelInChain{role, alias}`, `UnknownModel{role, alias}`, `InvalidMaxAttempts{role, max_attempts, chain_len}`, `LocalNotLoopback{alias, base_url}`. `load` читает UTF-8, парсит и вызывает `validate`; `validate` проверяет version, непустые `base_url` с `http://`/`https://`, ссылки provider/model, chain/attempts и loopback для `Tier::Local`.

- [ ] **Step 4: Запустить тесты — PASS**

Run: `cargo test models::`
Expected: PASS.

---

### Task 2: Классификация ошибок и проверка env

**Files:**
- Modify: `src/models.rs`
- Test: `src/models.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `ModelConfig`, `ErrorClass`, `Tier` из Task 1.
- Produces: `classify`, `missing_api_key_envs`, `EnvFinding`, `sanitized_json` — используются Task 3.

- [ ] **Step 1: Написать падающие тесты**

```rust
#[test]
fn classifies_http_and_process_failures() {
    assert_eq!(classify(None, Some(429), ""), ErrorClass::Capacity);
    assert_eq!(classify(None, Some(503), ""), ErrorClass::Capacity);
    assert_eq!(classify(None, Some(529), ""), ErrorClass::Capacity);
    assert_eq!(classify(None, Some(500), ""), ErrorClass::Server);
    assert_eq!(classify(None, Some(401), ""), ErrorClass::Auth);
    assert_eq!(classify(None, Some(403), ""), ErrorClass::Auth);
    assert_eq!(classify(None, Some(400), ""), ErrorClass::BadRequest);
    assert_eq!(classify(Some(55), None, ""), ErrorClass::Timeout);
    assert_eq!(classify(Some(1), None, "connection refused"), ErrorClass::Transport);
    assert_eq!(classify(Some(1), None, "maximum context length exceeded"), ErrorClass::Context);
    assert_eq!(classify(Some(1), None, "something weird"), ErrorClass::Unknown);
}

#[test]
fn missing_env_reports_names_only() { /* closure lookup: PAID_KEY -> None, OTHER -> Some("secret") */ }

#[test]
fn sanitized_json_never_contains_secret_values() {
    // lookup возвращает Some("SECRET-VALUE"); строка JSON не содержит "SECRET-VALUE",
    // но содержит "api_key_env":"PAID_KEY" и "api_key_present":true
}
```

- [ ] **Step 2: Запустить — FAIL**

Run: `cargo test models::classif models::missing_env models::sanitized --no-fail-fast`
Expected: FAIL (функции не определены).

- [ ] **Step 3: Реализовать**

```rust
pub fn classify(exit_code: Option<i32>, http_status: Option<u16>, stderr: &str) -> ErrorClass;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EnvFinding { pub provider: String, pub env: String }

pub fn missing_api_key_envs(
    config: &ModelConfig,
    lookup: impl Fn(&str) -> Option<String>,
) -> Vec<EnvFinding>;

pub fn sanitized_json(
    config: &ModelConfig,
    config_path: &Path,
    lookup: impl Fn(&str) -> Option<String>,
) -> serde_json::Value;
```

`classify`: сначала `http_status` (429/503/529→Capacity, 500..=599→Server, 401/403→Auth, 400→BadRequest), затем `exit_code == Some(55)`→Timeout, затем lowercase stderr: `context length|context window|maximum context|too many tokens`→Context; `429|rate limit|too many requests|503|529|overloaded|capacity`→Capacity; `500 internal|internal server error|502|504|bad gateway|gateway timeout`→Server; `connection refused|dns|tls|certificate|connect error|network`→Transport; `401|unauthorized|403|forbidden`→Auth; `400|bad request`→BadRequest; `timeout|timed out|max-wall-time|max-tool-calls`→Timeout; иначе Unknown. `missing_api_key_envs` возвращает только записи, где `api_key_env=Some` и lookup пуст. `sanitized_json` строит `{path, providers:{id:{kind,base_url,api_key_env,api_key_present,timeout_s}}, models, roles, defaults}`; значения env не включаются.

- [ ] **Step 4: Запустить — PASS**

Run: `cargo test models::`
Expected: PASS.

---

### Task 3: CLI `model list|resolve|check` + README + probe

**Files:**
- Modify: `src/main.rs` (Cli, Command, ModelCmd, `run_with_cwd`, `normalize_omitted_project_args`, `resolve_command_project`, тестовые match-и)
- Modify: `README.md` (новый раздел)
- Create: `scripts/probe_models.py`
- Test: `src/main.rs` tests

**Interfaces:**
- Consumes: `resolve_config_path`, `ModelConfig::load`, `missing_api_key_envs`, `sanitized_json` из Task 1–2.
- Produces: CLI-поверхность; внешних потребителей нет.

- [ ] **Step 1: Падающий CLI-тест**

```rust
#[test]
fn cli_parses_model_subcommands() {
    let cli = Cli::try_parse_from([
        "taskcraft-cli", "--model-config", "cfg.json", "model", "resolve", "developer", "--json",
    ]).unwrap();
    assert_eq!(cli.model_config.as_deref(), Some(std::path::Path::new("cfg.json")));
    match cli.command {
        Command::Model { cmd: ModelCmd::Resolve { role, json } } => {
            assert_eq!(role, "developer");
            assert!(json);
        }
        _ => panic!("expected model resolve"),
    }
}
```

- [ ] **Step 2: Запустить — FAIL**

Run: `cargo test cli_parses_model_subcommands`
Expected: FAIL.

- [ ] **Step 3: Реализовать CLI**

- В `Cli` добавить `#[arg(long, global = true, env = "TASKCRAFT_MODELS")] model_config: Option<PathBuf>`.
- `Command::Model { #[command(subcommand)] cmd: ModelCmd }`; `ModelCmd::{List{json}, Resolve{role,json}, Check}`.
- В `run_with_cwd` перед `match cli.command` сохранить `let model_config = cli.model_config.clone();`; ветка `Command::Model { cmd }` вызывает:
  - `model list`: `resolve_config_path(model_config.as_deref())` → `ModelConfig::load` → печать human или `sanitized_json` (`serde_json::to_string_pretty`). Human-формат: секции `providers`, `models`, `roles`, `defaults`; для provider печатать `api_key_env` и `key=present|missing`, но не значение.
  - `model resolve <role>`: `config.resolve(&role)`; human — строки `<n>. <alias> [<tier>] <provider>/<model> <base_url>`; `--json` — массив `ResolvedModel`.
  - `model check`: `load` + `missing_api_key_envs(|k| std::env::var(k).ok())`; при findings вернуть `anyhow::bail!` со списком `provider 'x': env 'Y' is not set`; успех печатает `ok: <path>`.
- Во все exhaustive match-и добавить `Command::Model { .. }`: `normalize_omitted_project_args` (ничего не делает), `resolve_command_project` (возврат `Ok(())`), тестовый `normalized_project_operand` (`unreachable!()`), `cli_texts_have_no_read_only_wording` (добавить `"model"` в список subcommands).

- [ ] **Step 4: Запустить — PASS**

Run: `cargo test cli_parses_model_subcommands && cargo test`
Expected: PASS, включая существующие тесты.

- [ ] **Step 5: README**

Добавить раздел `## Model routing (P0)` после `## MCP server` или перед `## Development`: путь конфига, env `TASKCRAFT_MODELS`, пример минимального `models.json` (local + paid, роль developer с fallback), команды `model list|resolve|check`, явное «`--probe` появится в P3», «значения ключей не хранятся и не печатаются», ссылка на design doc.

- [ ] **Step 6: Probe**

Создать `scripts/probe_models.py` (Python 3.10+, stdlib): временный каталог, записать `models.json` с local+paid и ролью developer, запустить `taskcraft-cli --model-config <tmp> model check`, затем `model resolve developer --json`, проверить порядок `["local-coder","strong"]` и отсутствие значения env-ключа в stdout. Печатать `PROBE MODELS OK`. Использовать `target/release/taskcraft-cli.exe` (Windows) или `target/release/taskcraft-cli`.

- [ ] **Step 7: Полная проверка**

Run: `cargo test && cargo build --release && python scripts/probe_models.py`
Expected: все тесты PASS, сборка успешна, `PROBE MODELS OK`.

---

## Self-Review

- Spec coverage: §5.1 конфиг → Task 1; §5.2 резолвер/classify → Task 1–2; §5.3 секреты/loopback → Task 1–3; §7 CLI (без `--probe`) → Task 3. Раннер §6 — отдельный план P1.
- Типы согласованы: `ModelConfig`, `ResolvedModel`, `ErrorClass`, `classify`, `missing_api_key_envs`, `sanitized_json` используются с одинаковыми сигнатурами.
- Review Focus закрыт тестами Task 1–2; CLI-тест Task 3 проверяет парсинг.
- Объём: план короче спеки, тела функций не транскрибируются.