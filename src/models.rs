//! Model/provider registry and role → model → fallback contract (P0).
//!
//! The file is local configuration, not task state: it never contains API key
//! values, only names of environment variables. No network access here.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

pub const CONFIG_ENV: &str = "TASKCRAFT_MODELS";
pub const DEFAULT_CONFIG_DIR: &str = ".taskcraft";
pub const DEFAULT_CONFIG_FILE: &str = "models.json";
pub const DEFAULT_TIMEOUT_S: u64 = 300;

fn default_timeout_s() -> u64 {
    DEFAULT_TIMEOUT_S
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    #[serde(rename = "openai")]
    OpenAi,
}

impl ProviderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ProviderKind::OpenAi => "openai",
        }
    }
}

impl fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    Local,
    Free,
    Cheap,
    Strong,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Local => "local",
            Tier::Free => "free",
            Tier::Cheap => "cheap",
            Tier::Strong => "strong",
        }
    }
}

impl fmt::Display for Tier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
    Capacity,
    Timeout,
    Server,
    Transport,
    Context,
    Auth,
    BadRequest,
    Policy,
    Unknown,
}

impl ErrorClass {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorClass::Capacity => "capacity",
            ErrorClass::Timeout => "timeout",
            ErrorClass::Server => "server",
            ErrorClass::Transport => "transport",
            ErrorClass::Context => "context",
            ErrorClass::Auth => "auth",
            ErrorClass::BadRequest => "bad_request",
            ErrorClass::Policy => "policy",
            ErrorClass::Unknown => "unknown",
        }
    }
}

impl fmt::Display for ErrorClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedPlan {
    pub role: String,
    pub chain: Vec<ResolvedModel>,
    pub max_attempts: usize,
    pub fallback_on: Vec<ErrorClass>,
    pub max_wall_time: Option<String>,
    pub max_tool_calls: Option<u32>,
}

#[derive(Debug)]
pub enum ModelConfigError {
    NoHome,
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    Json {
        path: PathBuf,
        message: String,
    },
    UnsupportedVersion(u32),
    InvalidProvider {
        provider: String,
        reason: String,
    },
    InvalidModel {
        model: String,
        reason: String,
    },
    UnknownProvider {
        model: String,
        provider: String,
    },
    EmptyChain {
        role: String,
    },
    DuplicateModelInChain {
        role: String,
        alias: String,
    },
    UnknownModel {
        role: String,
        alias: String,
    },
    InvalidMaxAttempts {
        role: String,
        max_attempts: u32,
        chain_len: usize,
    },
    LocalNotLoopback {
        alias: String,
        base_url: String,
    },
}

impl fmt::Display for ModelConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ModelConfigError::NoHome => write!(
                f,
                "cannot determine home directory (set USERPROFILE or HOME, or pass --model-config)"
            ),
            ModelConfigError::Io { path, source } => {
                write!(f, "cannot read model config '{}': {source}", path.display())
            }
            ModelConfigError::Json { path, message } => {
                write!(f, "invalid model config '{}': {message}", path.display())
            }
            ModelConfigError::UnsupportedVersion(version) => {
                write!(
                    f,
                    "unsupported model config version: {version} (expected 1)"
                )
            }
            ModelConfigError::InvalidProvider { provider, reason } => {
                write!(f, "invalid provider '{provider}': {reason}")
            }
            ModelConfigError::InvalidModel { model, reason } => {
                write!(f, "invalid model '{model}': {reason}")
            }
            ModelConfigError::UnknownProvider { model, provider } => write!(
                f,
                "model '{model}' references unknown provider '{provider}'"
            ),
            ModelConfigError::EmptyChain { role } => {
                write!(f, "role '{role}': chain must not be empty")
            }
            ModelConfigError::DuplicateModelInChain { role, alias } => {
                write!(f, "role '{role}': duplicate model '{alias}' in chain")
            }
            ModelConfigError::UnknownModel { role, alias } => {
                write!(f, "role '{role}' references unknown model '{alias}'")
            }
            ModelConfigError::InvalidMaxAttempts {
                role,
                max_attempts,
                chain_len,
            } => write!(
                f,
                "role '{role}': max_attempts {max_attempts} is outside 1..={chain_len}"
            ),
            ModelConfigError::LocalNotLoopback { alias, base_url } => write!(
                f,
                "local model '{alias}' must use a loopback base_url, got '{base_url}'"
            ),
        }
    }
}

impl std::error::Error for ModelConfigError {}

pub fn default_config_path() -> Result<PathBuf, ModelConfigError> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .ok_or(ModelConfigError::NoHome)?;
    Ok(PathBuf::from(home)
        .join(DEFAULT_CONFIG_DIR)
        .join(DEFAULT_CONFIG_FILE))
}

pub fn resolve_config_path(explicit: Option<&Path>) -> Result<PathBuf, ModelConfigError> {
    if let Some(path) = explicit {
        return Ok(path.to_path_buf());
    }
    if let Some(path) = std::env::var_os(CONFIG_ENV)
        && !path.is_empty()
    {
        return Ok(PathBuf::from(path));
    }
    default_config_path()
}

/// Only literal loopback hosts are accepted for `tier=local`; DNS names that
/// happen to resolve to loopback are deliberately not trusted here.
pub fn is_loopback_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(bracketed) = host_port.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    host.eq_ignore_ascii_case("localhost")
        || host == "::1"
        || host
            .parse::<std::net::Ipv4Addr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
}

impl ModelConfig {
    pub fn load(path: &Path) -> Result<Self, ModelConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ModelConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let config: ModelConfig =
            serde_json::from_str(&text).map_err(|e| ModelConfigError::Json {
                path: path.to_path_buf(),
                message: e.to_string(),
            })?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), ModelConfigError> {
        if self.version != 1 {
            return Err(ModelConfigError::UnsupportedVersion(self.version));
        }
        for (provider_id, provider) in &self.providers {
            if !(provider.base_url.starts_with("http://")
                || provider.base_url.starts_with("https://"))
            {
                return Err(ModelConfigError::InvalidProvider {
                    provider: provider_id.clone(),
                    reason: "base_url must start with http:// or https://".into(),
                });
            }
            if provider.timeout_s == 0 {
                return Err(ModelConfigError::InvalidProvider {
                    provider: provider_id.clone(),
                    reason: "timeout_s must be positive".into(),
                });
            }
            if let Some(env) = &provider.api_key_env
                && env.trim().is_empty()
            {
                return Err(ModelConfigError::InvalidProvider {
                    provider: provider_id.clone(),
                    reason: "api_key_env must not be empty".into(),
                });
            }
        }
        for (alias, model) in &self.models {
            if model.model.trim().is_empty() {
                return Err(ModelConfigError::InvalidModel {
                    model: alias.clone(),
                    reason: "model id must not be empty".into(),
                });
            }
            let provider = self.providers.get(&model.provider).ok_or_else(|| {
                ModelConfigError::UnknownProvider {
                    model: alias.clone(),
                    provider: model.provider.clone(),
                }
            })?;
            if model.tier == Tier::Local && !is_loopback_url(&provider.base_url) {
                return Err(ModelConfigError::LocalNotLoopback {
                    alias: alias.clone(),
                    base_url: provider.base_url.clone(),
                });
            }
        }
        self.validate_policy("defaults", &self.defaults)?;
        for (role, policy) in &self.roles {
            self.validate_policy(role, policy)?;
        }
        Ok(())
    }

    fn validate_policy(&self, role: &str, policy: &RolePolicy) -> Result<(), ModelConfigError> {
        if policy.chain.is_empty() {
            return Err(ModelConfigError::EmptyChain {
                role: role.to_string(),
            });
        }
        let mut seen = BTreeSet::new();
        for alias in &policy.chain {
            if !seen.insert(alias) {
                return Err(ModelConfigError::DuplicateModelInChain {
                    role: role.to_string(),
                    alias: alias.clone(),
                });
            }
            if !self.models.contains_key(alias) {
                return Err(ModelConfigError::UnknownModel {
                    role: role.to_string(),
                    alias: alias.clone(),
                });
            }
        }
        if policy.max_attempts == 0 || policy.max_attempts as usize > policy.chain.len() {
            return Err(ModelConfigError::InvalidMaxAttempts {
                role: role.to_string(),
                max_attempts: policy.max_attempts,
                chain_len: policy.chain.len(),
            });
        }
        Ok(())
    }

    /// Resolve a role to its ordered model chain. Unknown roles use `defaults`.
    pub fn resolve(&self, role: &str) -> Result<Vec<ResolvedModel>, ModelConfigError> {
        let policy = self.roles.get(role).unwrap_or(&self.defaults);
        policy
            .chain
            .iter()
            .map(|alias| {
                let model =
                    self.models
                        .get(alias)
                        .ok_or_else(|| ModelConfigError::UnknownModel {
                            role: role.to_string(),
                            alias: alias.clone(),
                        })?;
                let provider = self.providers.get(&model.provider).ok_or_else(|| {
                    ModelConfigError::UnknownProvider {
                        model: alias.clone(),
                        provider: model.provider.clone(),
                    }
                })?;
                Ok(ResolvedModel {
                    alias: alias.clone(),
                    provider_id: model.provider.clone(),
                    kind: provider.kind,
                    base_url: provider.base_url.clone(),
                    api_key_env: provider.api_key_env.clone(),
                    model: model.model.clone(),
                    tier: model.tier,
                    context: model.context,
                    timeout_s: provider.timeout_s,
                })
            })
            .collect()
    }

    /// Resolve the role's full execution plan: chain plus attempt/fallback policy.
    pub fn plan(&self, role: &str) -> Result<ResolvedPlan, ModelConfigError> {
        let policy = self.roles.get(role).unwrap_or(&self.defaults);
        Ok(ResolvedPlan {
            role: role.to_string(),
            chain: self.resolve(role)?,
            max_attempts: policy.max_attempts as usize,
            fallback_on: policy.fallback_on.clone(),
            max_wall_time: policy.max_wall_time.clone(),
            max_tool_calls: policy.max_tool_calls,
        })
    }
}

/// Map a failed attempt to a fallback class. Pure and deterministic: the
/// runner uses it to decide whether the next model in the chain may be tried.
#[allow(dead_code)] // used by the runner in P1
pub fn classify(exit_code: Option<i32>, http_status: Option<u16>, stderr: &str) -> ErrorClass {
    if let Some(status) = http_status {
        return match status {
            429 | 503 | 529 => ErrorClass::Capacity,
            500..=599 => ErrorClass::Server,
            401 | 403 => ErrorClass::Auth,
            400 => ErrorClass::BadRequest,
            _ => ErrorClass::Unknown,
        };
    }
    if exit_code == Some(55) {
        return ErrorClass::Timeout;
    }
    let text = stderr.to_ascii_lowercase();
    let has = |needle: &str| text.contains(needle);
    if has("context length")
        || has("context window")
        || has("maximum context")
        || has("too many tokens")
    {
        return ErrorClass::Context;
    }
    if has("429")
        || has("rate limit")
        || has("too many requests")
        || has("503")
        || has("529")
        || has("overloaded")
        || has("capacity")
    {
        return ErrorClass::Capacity;
    }
    if has("500 internal")
        || has("internal server error")
        || has("502")
        || has("504")
        || has("bad gateway")
        || has("gateway timeout")
    {
        return ErrorClass::Server;
    }
    if has("connection refused")
        || has("dns")
        || has("tls")
        || has("certificate")
        || has("connect error")
        || has("network")
    {
        return ErrorClass::Transport;
    }
    if has("401") || has("unauthorized") || has("403") || has("forbidden") {
        return ErrorClass::Auth;
    }
    if has("400") || has("bad request") {
        return ErrorClass::BadRequest;
    }
    if has("timeout") || has("timed out") || has("max-wall-time") || has("max-tool-calls") {
        return ErrorClass::Timeout;
    }
    ErrorClass::Unknown
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EnvFinding {
    pub provider: String,
    pub env: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProbeResult {
    pub url: String,
    pub reachable: bool,
    pub detail: String,
}

/// Reachability check for a provider's OpenAI-compatible `/models` endpoint.
/// Uses the system `curl`; any HTTP status proves reachability (401/404 included).
pub fn probe_url(base_url: &str, timeout_s: u64) -> ProbeResult {
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let null_device = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let output = std::process::Command::new("curl")
        .arg("-sS")
        .arg("-o")
        .arg(null_device)
        .arg("-w")
        .arg("%{http_code}")
        .arg("--max-time")
        .arg(timeout_s.max(1).to_string())
        .arg(&url)
        .output();
    match output {
        Ok(output) => {
            let code = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let http_ok = output.status.success()
                && !code.is_empty()
                && code.chars().all(|ch| ch.is_ascii_digit())
                && code != "000";
            if http_ok {
                ProbeResult {
                    url,
                    reachable: true,
                    detail: format!("HTTP {code}"),
                }
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                ProbeResult {
                    url,
                    reachable: false,
                    detail: if stderr.is_empty() {
                        format!("curl exit {:?}, HTTP {code}", output.status.code())
                    } else {
                        stderr
                    },
                }
            }
        }
        Err(error) => ProbeResult {
            url,
            reachable: false,
            detail: format!("curl unavailable: {error}"),
        },
    }
}

pub fn missing_api_key_envs(
    config: &ModelConfig,
    lookup: impl Fn(&str) -> Option<String>,
) -> Vec<EnvFinding> {
    let mut findings = Vec::new();
    for (provider_id, provider) in &config.providers {
        if let Some(env) = &provider.api_key_env {
            let present = lookup(env).map(|value| !value.is_empty()).unwrap_or(false);
            if !present {
                findings.push(EnvFinding {
                    provider: provider_id.clone(),
                    env: env.clone(),
                });
            }
        }
    }
    findings
}

/// JSON view of the config for `model list --json`: env names and presence
/// flags only, never values.
pub fn sanitized_json(
    config: &ModelConfig,
    config_path: &Path,
    lookup: impl Fn(&str) -> Option<String>,
) -> serde_json::Value {
    let providers: serde_json::Map<String, serde_json::Value> = config
        .providers
        .iter()
        .map(|(provider_id, provider)| {
            let api_key_present = provider
                .api_key_env
                .as_deref()
                .and_then(&lookup)
                .map(|value| !value.is_empty())
                .unwrap_or(false);
            (
                provider_id.clone(),
                serde_json::json!({
                    "kind": provider.kind,
                    "base_url": provider.base_url,
                    "api_key_env": provider.api_key_env,
                    "api_key_present": api_key_present,
                    "timeout_s": provider.timeout_s,
                }),
            )
        })
        .collect();
    serde_json::json!({
        "path": config_path.display().to_string(),
        "version": config.version,
        "providers": providers,
        "models": config.models,
        "roles": config.roles,
        "defaults": config.defaults,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_cfg(dir: &Path, text: &str) -> PathBuf {
        let path = dir.join("models.json");
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(text.as_bytes()).unwrap();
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

    fn valid_config() -> ModelConfig {
        serde_json::from_str(VALID).unwrap()
    }

    #[test]
    fn loads_valid_config_and_resolves_role_chain() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_cfg(dir.path(), VALID);
        let config = ModelConfig::load(&path).unwrap();
        let chain = config.resolve("developer").unwrap();
        assert_eq!(chain.len(), 2);
        assert_eq!(chain[0].alias, "local-coder");
        assert_eq!(chain[0].provider_id, "local");
        assert_eq!(chain[0].base_url, "http://127.0.0.1:1234/v1");
        assert_eq!(chain[0].tier, Tier::Local);
        assert_eq!(chain[0].context, Some(32768));
        assert_eq!(chain[1].alias, "strong");
        assert_eq!(chain[1].api_key_env.as_deref(), Some("PAID_KEY"));
    }

    #[test]
    fn unknown_role_uses_defaults() {
        let config = valid_config();
        let chain = config.resolve("tester").unwrap();
        assert_eq!(chain.len(), 1);
        assert_eq!(chain[0].alias, "strong");
    }

    #[test]
    fn rejects_unknown_provider_and_model_refs() {
        let mut config = valid_config();
        config.models.get_mut("strong").unwrap().provider = "missing".into();
        assert!(matches!(
            config.validate(),
            Err(ModelConfigError::UnknownProvider { .. })
        ));

        let mut config = valid_config();
        config.roles.get_mut("developer").unwrap().chain = vec!["ghost".into()];
        assert!(matches!(
            config.validate(),
            Err(ModelConfigError::UnknownModel { .. })
        ));
    }

    #[test]
    fn rejects_empty_duplicate_and_bad_attempt_chains() {
        let mut config = valid_config();
        config.roles.get_mut("developer").unwrap().chain.clear();
        assert!(matches!(
            config.validate(),
            Err(ModelConfigError::EmptyChain { .. })
        ));

        let mut config = valid_config();
        config.roles.get_mut("developer").unwrap().chain = vec!["strong".into(), "strong".into()];
        assert!(matches!(
            config.validate(),
            Err(ModelConfigError::DuplicateModelInChain { .. })
        ));

        let mut config = valid_config();
        config.roles.get_mut("developer").unwrap().max_attempts = 3;
        assert!(matches!(
            config.validate(),
            Err(ModelConfigError::InvalidMaxAttempts { .. })
        ));
    }

    #[test]
    fn rejects_non_loopback_local_provider() {
        let mut config = valid_config();
        config.providers.get_mut("local").unwrap().base_url =
            "https://models.example.com/v1".into();
        assert!(matches!(
            config.validate(),
            Err(ModelConfigError::LocalNotLoopback { .. })
        ));
    }

    #[test]
    fn missing_file_and_bad_json_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.json");
        assert!(matches!(
            ModelConfig::load(&missing),
            Err(ModelConfigError::Io { .. })
        ));
        let path = write_cfg(dir.path(), "{not json");
        assert!(matches!(
            ModelConfig::load(&path),
            Err(ModelConfigError::Json { .. })
        ));
    }

    #[test]
    fn loopback_detection_accepts_localhost_127_and_ipv6_only() {
        assert!(is_loopback_url("http://localhost:1234/v1"));
        assert!(is_loopback_url("http://127.0.0.1:8080/v1"));
        assert!(is_loopback_url("http://127.5.6.7:8080/v1"));
        assert!(is_loopback_url("http://[::1]:8080/v1"));
        assert!(!is_loopback_url("https://example.com/v1"));
        assert!(!is_loopback_url("http://0.0.0.0:8080/v1"));
        assert!(!is_loopback_url("ftp://127.0.0.1/v1"));
    }

    #[test]
    fn probe_detects_a_local_http_listener() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                use std::io::{Read, Write};
                let mut request = [0u8; 1024];
                let _ = stream.read(&mut request);
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
            }
        });
        let result = probe_url(&format!("http://127.0.0.1:{port}/v1"), 5);
        assert!(result.reachable, "{result:?}");
        assert_eq!(result.detail, "HTTP 200");
    }

    #[test]
    fn plan_uses_role_policy_and_defaults() {
        let config = valid_config();
        let plan = config.plan("developer").unwrap();
        assert_eq!(plan.role, "developer");
        assert_eq!(plan.chain.len(), 2);
        assert_eq!(plan.max_attempts, 2);
        assert_eq!(
            plan.fallback_on,
            vec![ErrorClass::Capacity, ErrorClass::Timeout]
        );
        let fallback = config.plan("tester").unwrap();
        assert_eq!(fallback.role, "tester");
        assert_eq!(fallback.chain.len(), 1);
        assert_eq!(fallback.max_attempts, 1);
        assert!(fallback.fallback_on.is_empty());
    }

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
        assert_eq!(
            classify(Some(1), None, "connection refused"),
            ErrorClass::Transport
        );
        assert_eq!(
            classify(Some(1), None, "maximum context length exceeded"),
            ErrorClass::Context
        );
        assert_eq!(
            classify(Some(1), None, "HTTP 429 rate limit"),
            ErrorClass::Capacity
        );
        assert_eq!(
            classify(Some(1), None, "500 Internal Server Error"),
            ErrorClass::Server
        );
        assert_eq!(
            classify(Some(1), None, "max-wall-time exceeded"),
            ErrorClass::Timeout
        );
        assert_eq!(
            classify(Some(1), None, "something weird"),
            ErrorClass::Unknown
        );
    }

    #[test]
    fn missing_env_reports_names_only() {
        let config = valid_config();
        let findings = missing_api_key_envs(&config, |name| {
            if name == "PAID_KEY" {
                None
            } else {
                Some("value".into())
            }
        });
        assert_eq!(
            findings,
            vec![EnvFinding {
                provider: "paid".into(),
                env: "PAID_KEY".into()
            }]
        );
        assert!(missing_api_key_envs(&config, |_| Some("value".into())).is_empty());
        assert_eq!(
            missing_api_key_envs(&config, |_| Some(String::new())),
            vec![EnvFinding {
                provider: "paid".into(),
                env: "PAID_KEY".into()
            }]
        );
    }

    #[test]
    fn sanitized_json_never_contains_secret_values() {
        let config = valid_config();
        let value = sanitized_json(&config, Path::new("cfg.json"), |_| {
            Some("SECRET-VALUE".into())
        });
        let text = value.to_string();
        assert!(!text.contains("SECRET-VALUE"), "{text}");
        assert!(text.contains("PAID_KEY"), "{text}");
        assert!(text.contains("\"api_key_present\":true"), "{text}");
        assert!(text.contains("cfg.json"), "{text}");
    }
}
