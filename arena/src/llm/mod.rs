//! Thin provider-agnostic LLM HTTP client (Anthropic + OpenAI).
//!
//! Zero hardcoded model IDs or price tables:
//! - Discovers available models directly from the active API key(s) (`GET /v1/models`).
//! - Resolves server defaults from `{ROLE}_MODEL=provider:model-id` env vars.
//! - Uses the OpenAI Responses API (`/v1/responses`) so modern reasoning and chat models work natively.
//! - Computes token cost strictly from `{ROLE}_INPUT_USD_PER_MTOK` / `{ROLE}_OUTPUT_USD_PER_MTOK` env vars.
//! - Supports Bring Your Own Key (BYOK) passed per request in memory ONLY:
//!   keys are NEVER persisted to SQLite, `events.jsonl`, logs, or API responses.

use std::collections::BTreeMap;
use std::time::Duration;

use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;

const ENV_ROLES: &[&str] = &["extractor", "intake", "worker", "critic"];

/// Substrings that identify non-text/non-chat OpenAI models excluded from strategy generation lists.
const OPENAI_NON_CHAT_PATTERNS: &[&str] = &[
    "whisper",
    "tts",
    "dall-e",
    "embedding",
    "moderation",
    "sora",
    "realtime",
    "audio",
    "transcribe",
    "image",
    "babbage",
    "davinci",
    "search",
    "computer-use",
];

#[derive(Debug, Error)]
pub enum LlmError {
    #[error("LLM configuration error: {0}")]
    Config(String),
    #[error("LLM HTTP error: {0}")]
    Http(String),
    #[error("LLM response error: {0}")]
    Response(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Anthropic,
    OpenAi,
}

impl Provider {
    pub fn as_str(&self) -> &'static str {
        match self {
            Provider::Anthropic => "anthropic",
            Provider::OpenAi => "openai",
        }
    }

    pub fn api_key_env(&self) -> &'static str {
        match self {
            Provider::Anthropic => "ANTHROPIC_API_KEY",
            Provider::OpenAi => "OPENAI_API_KEY",
        }
    }

    pub fn from_str_checked(s: &str) -> Result<Self, LlmError> {
        match s.trim().to_lowercase().as_str() {
            "anthropic" => Ok(Provider::Anthropic),
            "openai" => Ok(Provider::OpenAi),
            other => Err(LlmError::Config(format!(
                "Unsupported LLM provider {other:?}; use \"anthropic\" or \"openai\""
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub provider: String,
    pub id: String,
    pub label: String,
}

/// Ephemeral credentials for one request/role. Debug output redacts the API key.
#[derive(Clone)]
pub struct LlmCredentials {
    pub provider: Provider,
    pub model: String,
    api_key: String,
}

impl std::fmt::Debug for LlmCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlmCredentials")
            .field("provider", &self.provider)
            .field("model", &self.model)
            .field("api_key", &"[REDACTED]")
            .finish()
    }
}

impl LlmCredentials {
    pub fn new(provider: Provider, model: String, api_key: String) -> Result<Self, LlmError> {
        let key = api_key.trim().to_string();
        if key.is_empty() {
            return Err(LlmError::Config("API key cannot be empty".to_string()));
        }
        let m = model.trim().to_string();
        if m.is_empty() {
            return Err(LlmError::Config("Model ID cannot be empty".to_string()));
        }
        Ok(Self {
            provider,
            model: m,
            api_key: key,
        })
    }

    /// Parse a `provider:model-id` spec string.
    pub fn parse_model_spec(spec: &str, source_label: &str) -> Result<(Provider, String), LlmError> {
        let (prov_str, model) = spec.split_once(':').ok_or_else(|| {
            LlmError::Config(format!(
                "{source_label} must have format provider:model-id, got {spec:?}"
            ))
        })?;
        let provider = Provider::from_str_checked(prov_str)?;
        let model = model.trim();
        if model.is_empty() {
            return Err(LlmError::Config(format!(
                "{source_label} model ID cannot be empty"
            )));
        }
        Ok((provider, model.to_string()))
    }

    /// Read non-empty `{ROLE}_MODEL` settings from server environment (never secrets).
    pub fn configured_env_roles() -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for &role in ENV_ROLES {
            let env_var = format!("{}_MODEL", role.to_uppercase());
            if let Ok(val) = std::env::var(&env_var) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    out.insert(role.to_string(), trimmed.to_string());
                }
            }
        }
        out
    }

    /// Return configured server provider API keys in deterministic order.
    pub fn server_api_keys() -> Vec<(Provider, String)> {
        let mut keys = Vec::new();
        for provider in [Provider::Anthropic, Provider::OpenAi] {
            if let Ok(val) = std::env::var(provider.api_key_env()) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    keys.push((provider, trimmed.to_string()));
                }
            }
        }
        keys
    }

    /// Build credentials using the server's env key for `provider` and an explicit model ID.
    pub fn from_provider_env(provider: Provider, model: String) -> Result<Self, LlmError> {
        let key_env = provider.api_key_env();
        let api_key = std::env::var(key_env).map_err(|_| {
            LlmError::Config(format!(
                "{key_env} is not configured on the server; supply your own key in the UI"
            ))
        })?;
        Self::new(provider, model, api_key)
    }

    /// Resolve credentials from server environment variables (`{ROLE}_MODEL`, falling back to `WORKER_MODEL`).
    pub fn from_env(role: &str) -> Result<Self, LlmError> {
        let env_var = format!("{}_MODEL", role.to_uppercase());
        let (spec, label) = match std::env::var(&env_var) {
            Ok(v) if !v.trim().is_empty() => (v, env_var.clone()),
            _ => match std::env::var("WORKER_MODEL") {
                Ok(v) if !v.trim().is_empty() => (v, "WORKER_MODEL".to_string()),
                _ => {
                    return Err(LlmError::Config(format!(
                        "No BYOK key provided and {env_var} is not configured on the server"
                    )));
                }
            },
        };
        let (provider, model) = Self::parse_model_spec(spec.trim(), &label)?;
        Self::from_provider_env(provider, model)
    }
}

/// Run-level credential strategy so server `.env` runs preserve per-role models
/// (`EXTRACTOR_MODEL`, `WORKER_MODEL`, `CRITIC_MODEL`, `INTAKE_MODEL`), while BYOK
/// or explicit model overrides apply consistently across the run.
#[derive(Debug, Clone)]
pub enum RunCredentials {
    Byok(LlmCredentials),
    ServerEnv {
        override_model: Option<(Provider, String)>,
    },
}

impl RunCredentials {
    pub fn for_role(&self, role: &str) -> Result<LlmCredentials, LlmError> {
        match self {
            RunCredentials::Byok(creds) => Ok(creds.clone()),
            RunCredentials::ServerEnv {
                override_model: Some((provider, model)),
            } => LlmCredentials::from_provider_env(*provider, model.clone()),
            RunCredentials::ServerEnv {
                override_model: None,
            } => LlmCredentials::from_env(role),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionUsage {
    pub role: String,
    pub provider: String,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub estimated_cost_usd: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct CompletionResult {
    pub text: String,
    pub usage: CompletionUsage,
}

#[derive(Clone)]
pub struct LlmClient {
    http: Client,
}

impl Default for LlmClient {
    fn default() -> Self {
        Self::new()
    }
}

impl LlmClient {
    pub fn new() -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .expect("HTTP client init");
        Self { http }
    }

    /// Fetch the live list of models accessible to `api_key` from the provider's `/v1/models` endpoint.
    pub async fn list_models(
        &self,
        provider: Provider,
        api_key: &str,
    ) -> Result<Vec<ModelInfo>, LlmError> {
        let key = api_key.trim();
        if key.is_empty() {
            return Err(LlmError::Config("API key cannot be empty".to_string()));
        }

        let (url, resp_res) = match provider {
            Provider::OpenAi => {
                let url = "https://api.openai.com/v1/models";
                let req = self.http.get(url).bearer_auth(key).send().await;
                (url, req)
            }
            Provider::Anthropic => {
                let url = "https://api.anthropic.com/v1/models";
                let req = self
                    .http
                    .get(url)
                    .header("x-api-key", key)
                    .header("anthropic-version", "2023-06-01")
                    .send()
                    .await;
                (url, req)
            }
        };

        let resp = resp_res
            .map_err(|e| LlmError::Http(redact_secrets(&format!("{url}: {e}"), key)))?;
        let status = resp.status();
        let val: Value = resp
            .json()
            .await
            .map_err(|e| LlmError::Response(redact_secrets(&e.to_string(), key)))?;

        if !status.is_success() {
            let msg = val
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
                .unwrap_or("Provider models request failed");
            return Err(LlmError::Http(format!(
                "{} HTTP {}: {}",
                provider.as_str(),
                status.as_u16(),
                redact_secrets(msg, key)
            )));
        }

        match provider {
            Provider::OpenAi => Ok(parse_openai_models(&val)),
            Provider::Anthropic => Ok(parse_anthropic_models(&val)),
        }
    }

    pub async fn complete(
        &self,
        role: &str,
        creds: &LlmCredentials,
        system: &str,
        user: &str,
        max_tokens: u32,
    ) -> Result<CompletionResult, LlmError> {
        match creds.provider {
            Provider::Anthropic => {
                self.complete_anthropic(role, creds, system, user, max_tokens)
                    .await
            }
            Provider::OpenAi => {
                self.complete_openai(role, creds, system, user, max_tokens)
                    .await
            }
        }
    }

    async fn complete_anthropic(
        &self,
        role: &str,
        creds: &LlmCredentials,
        system: &str,
        user: &str,
        max_tokens: u32,
    ) -> Result<CompletionResult, LlmError> {
        let body = json!({
            "model": creds.model,
            "max_tokens": max_tokens,
            "system": system,
            "messages": [{"role": "user", "content": user}],
        });

        let resp = self
            .http
            .post("https://api.anthropic.com/v1/messages")
            .header("x-api-key", &creds.api_key)
            .header("anthropic-version", "2023-06-01")
            .header("content-type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| LlmError::Http(redact_secrets(&e.to_string(), &creds.api_key)))?;

        let status = resp.status();
        let val: Value = resp
            .json()
            .await
            .map_err(|e| LlmError::Response(redact_secrets(&e.to_string(), &creds.api_key)))?;

        if !status.is_success() {
            let msg = val
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
                .unwrap_or("Anthropic API request failed");
            return Err(LlmError::Http(format!(
                "Anthropic HTTP {}: {}",
                status.as_u16(),
                redact_secrets(msg, &creds.api_key)
            )));
        }

        let text = val
            .get("content")
            .and_then(|c| c.as_array())
            .map(|blocks| {
                blocks
                    .iter()
                    .filter_map(|b| {
                        (b.get("type").and_then(|t| t.as_str()) == Some("text"))
                            .then(|| b.get("text").and_then(|t| t.as_str()))
                            .flatten()
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();

        let input_tokens = val
            .get("usage")
            .and_then(|u| u.get("input_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let output_tokens = val
            .get("usage")
            .and_then(|u| u.get("output_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);

        Ok(CompletionResult {
            text,
            usage: CompletionUsage {
                role: role.to_string(),
                provider: creds.provider.as_str().to_string(),
                model: creds.model.clone(),
                input_tokens,
                output_tokens,
                estimated_cost_usd: estimate_role_cost_usd(role, input_tokens, output_tokens),
            },
        })
    }

    async fn complete_openai(
        &self,
        role: &str,
        creds: &LlmCredentials,
        system: &str,
        user: &str,
        max_tokens: u32,
    ) -> Result<CompletionResult, LlmError> {
        // OpenAI Responses API enforces max_output_tokens >= 16 and supports modern reasoning & chat models uniformly.
        let body = json!({
            "model": creds.model,
            "instructions": system,
            "input": user,
            "max_output_tokens": max_tokens.max(16),
        });

        let resp = self
            .http
            .post("https://api.openai.com/v1/responses")
            .bearer_auth(&creds.api_key)
            .header("content-type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| LlmError::Http(redact_secrets(&e.to_string(), &creds.api_key)))?;

        let status = resp.status();
        let val: Value = resp
            .json()
            .await
            .map_err(|e| LlmError::Response(redact_secrets(&e.to_string(), &creds.api_key)))?;

        if !status.is_success() {
            let msg = val
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
                .unwrap_or("OpenAI API request failed");
            return Err(LlmError::Http(format!(
                "OpenAI HTTP {}: {}",
                status.as_u16(),
                redact_secrets(msg, &creds.api_key)
            )));
        }

        let text = extract_openai_responses_text(&val);
        let input_tokens = val
            .get("usage")
            .and_then(|u| u.get("input_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let output_tokens = val
            .get("usage")
            .and_then(|u| u.get("output_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);

        Ok(CompletionResult {
            text,
            usage: CompletionUsage {
                role: role.to_string(),
                provider: creds.provider.as_str().to_string(),
                model: creds.model.clone(),
                input_tokens,
                output_tokens,
                estimated_cost_usd: estimate_role_cost_usd(role, input_tokens, output_tokens),
            },
        })
    }
}

/// Extract text output from an OpenAI `/v1/responses` JSON payload.
pub fn extract_openai_responses_text(val: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(items) = val.get("output").and_then(|o| o.as_array()) {
        for item in items {
            if item.get("type").and_then(|t| t.as_str()) != Some("message") {
                continue;
            }
            if let Some(contents) = item.get("content").and_then(|c| c.as_array()) {
                for block in contents {
                    if block.get("type").and_then(|t| t.as_str()) == Some("output_text") {
                        if let Some(t) = block.get("text").and_then(|t| t.as_str()) {
                            parts.push(t);
                        }
                    }
                }
            }
        }
    }
    if !parts.is_empty() {
        parts.join("\n")
    } else {
        val.get("output_text")
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .to_string()
    }
}

/// Parse OpenAI `/v1/models`, filtering out non-text models and sorting newest first.
pub fn parse_openai_models(val: &Value) -> Vec<ModelInfo> {
    let mut entries: Vec<(i64, String)> = val
        .get("data")
        .and_then(|d| d.as_array())
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let id = item.get("id")?.as_str()?.trim();
            if id.is_empty() {
                return None;
            }
            let lc = id.to_lowercase();
            if OPENAI_NON_CHAT_PATTERNS.iter().any(|pat| lc.contains(pat)) {
                return None;
            }
            let created = item.get("created").and_then(|c| c.as_i64()).unwrap_or(0);
            Some((created, id.to_string()))
        })
        .collect();

    entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut seen = std::collections::HashSet::new();
    entries
        .into_iter()
        .filter(|(_, id)| seen.insert(id.clone()))
        .map(|(_, id)| ModelInfo {
            provider: Provider::OpenAi.as_str().to_string(),
            label: id.clone(),
            id,
        })
        .collect()
}

/// Parse Anthropic `/v1/models`.
pub fn parse_anthropic_models(val: &Value) -> Vec<ModelInfo> {
    let mut seen = std::collections::HashSet::new();
    val.get("data")
        .and_then(|d| d.as_array())
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let id = item.get("id")?.as_str()?.trim();
            if id.is_empty() || !seen.insert(id.to_string()) {
                return None;
            }
            let label = item
                .get("display_name")
                .and_then(|d| d.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(id);
            Some(ModelInfo {
                provider: Provider::Anthropic.as_str().to_string(),
                id: id.to_string(),
                label: label.to_string(),
            })
        })
        .collect()
}

pub fn redact_secrets(text: &str, key: &str) -> String {
    if key.is_empty() {
        return text.to_string();
    }
    text.replace(key, "[REDACTED]")
}

fn role_env_prefix(role: &str) -> &'static str {
    let lc = role.to_lowercase();
    if lc == "extractor" {
        "EXTRACTOR"
    } else if lc == "critic" {
        "CRITIC"
    } else if lc == "intake" {
        "INTAKE"
    } else {
        "WORKER"
    }
}

/// Estimate token cost purely from `{ROLE}_INPUT_USD_PER_MTOK` / `{ROLE}_OUTPUT_USD_PER_MTOK`.
/// Missing or invalid rates yield `None`, never a misleading zero or hardcoded guess.
pub fn estimate_role_cost_usd(role: &str, input_tokens: u64, output_tokens: u64) -> Option<f64> {
    let primary = role_env_prefix(role);
    let read_pair = |prefix: &str| -> Option<(f64, f64)> {
        let in_rate = std::env::var(format!("{prefix}_INPUT_USD_PER_MTOK"))
            .ok()?
            .trim()
            .parse::<f64>()
            .ok()?;
        let out_rate = std::env::var(format!("{prefix}_OUTPUT_USD_PER_MTOK"))
            .ok()?
            .trim()
            .parse::<f64>()
            .ok()?;
        if in_rate.is_finite() && out_rate.is_finite() && in_rate >= 0.0 && out_rate >= 0.0 {
            Some((in_rate, out_rate))
        } else {
            None
        }
    };
    let (in_per_m, out_per_m) = read_pair(primary).or_else(|| {
        if primary == "INTAKE" {
            read_pair("WORKER")
        } else {
            None
        }
    })?;
    Some((input_tokens as f64 * in_per_m + output_tokens as f64 * out_per_m) / 1_000_000.0)
}

/// Extract a JSON object or fenced code block cleanly from an LLM reply.
pub fn extract_json_block(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(start) = trimmed.find("```json") {
        let rest = &trimmed[start + 7..];
        if let Some(end) = rest.find("```") {
            return rest[..end].trim().to_string();
        }
    }
    if let Some(start) = trimmed.find("```") {
        let rest = &trimmed[start + 3..];
        let rest = rest.split_once('\n').map(|(_, r)| r).unwrap_or(rest);
        if let Some(end) = rest.find("```") {
            return rest[..end].trim().to_string();
        }
    }
    if let (Some(l), Some(r)) = (trimmed.find('{'), trimmed.rfind('}')) {
        if r > l {
            return trimmed[l..=r].to_string();
        }
    }
    trimmed.to_string()
}

pub fn extract_code_block(raw: &str) -> String {
    let trimmed = raw.trim();
    for fence in ["```rhai", "```rust", "```js", "```"] {
        if let Some(start) = trimmed.find(fence) {
            let after = &trimmed[start + fence.len()..];
            let body = after.split_once('\n').map(|(_, r)| r).unwrap_or(after);
            if let Some(end) = body.find("```") {
                return body[..end].trim().to_string();
            }
        }
    }
    trimmed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_openai_responses_text_from_output_items_and_fallback() {
        let structured = json!({
            "output": [
                { "type": "reasoning", "summary": [] },
                {
                    "type": "message",
                    "content": [
                        { "type": "output_text", "text": "line one" },
                        { "type": "output_text", "text": "line two" }
                    ]
                }
            ]
        });
        assert_eq!(extract_openai_responses_text(&structured), "line one\nline two");

        let fallback = json!({ "output_text": "hello world" });
        assert_eq!(extract_openai_responses_text(&fallback), "hello world");
    }

    #[test]
    fn parses_and_filters_openai_models_newest_first() {
        let payload = json!({
            "data": [
                { "id": "whisper-1", "created": 999 },
                { "id": "text-embedding-3-large", "created": 998 },
                { "id": "gpt-6-astra", "created": 500 },
                { "id": "gpt-6.1-sol", "created": 700 },
                { "id": "dall-e-3", "created": 950 },
                { "id": "gpt-6.1-sol", "created": 600 },
                { "id": "gpt-audio-preview", "created": 900 }
            ]
        });
        let models = parse_openai_models(&payload);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["gpt-6.1-sol", "gpt-6-astra"]);
    }

    #[test]
    fn parses_anthropic_models_with_display_names() {
        let payload = json!({
            "data": [
                { "id": "claude-sonnet-test", "display_name": "Claude Sonnet Test" },
                { "id": "claude-opus-test" }
            ]
        });
        let models = parse_anthropic_models(&payload);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].label, "Claude Sonnet Test");
        assert_eq!(models[1].label, "claude-opus-test");
        assert_eq!(models[0].provider, "anthropic");
    }

    #[test]
    fn estimates_role_cost_from_env_rates_only() {
        std::env::set_var("WORKER_INPUT_USD_PER_MTOK", "2");
        std::env::set_var("WORKER_OUTPUT_USD_PER_MTOK", "10");
        let cost = estimate_role_cost_usd("worker_A", 1_000_000, 500_000).unwrap();
        assert!((cost - 7.0).abs() < 1e-9);
        // Intake falls back to WORKER rates when INTAKE rates are absent.
        let intake_cost = estimate_role_cost_usd("intake", 500_000, 100_000).unwrap();
        assert!((intake_cost - 2.0).abs() < 1e-9);
        // Critic has no env rates set in this test -> None (never hardcoded).
        std::env::remove_var("CRITIC_INPUT_USD_PER_MTOK");
        std::env::remove_var("CRITIC_OUTPUT_USD_PER_MTOK");
        assert!(estimate_role_cost_usd("critic", 1000, 1000).is_none());
    }

    #[test]
    fn run_credentials_resolves_byok_and_env_override() {
        let byok = RunCredentials::Byok(
            LlmCredentials::new(Provider::OpenAi, "gpt-6.1-sol".to_string(), "sk-test".to_string())
                .unwrap(),
        );
        let c = byok.for_role("extractor").unwrap();
        assert_eq!(c.provider, Provider::OpenAi);
        assert_eq!(c.model, "gpt-6.1-sol");

        std::env::set_var("OPENAI_API_KEY", "sk-env-test");
        std::env::set_var("EXTRACTOR_MODEL", "openai:gpt-6-astra");
        std::env::set_var("WORKER_MODEL", "openai:gpt-6.1-sol");

        let env_default = RunCredentials::ServerEnv {
            override_model: None,
        };
        assert_eq!(env_default.for_role("extractor").unwrap().model, "gpt-6-astra");
        assert_eq!(env_default.for_role("worker").unwrap().model, "gpt-6.1-sol");

        let env_override = RunCredentials::ServerEnv {
            override_model: Some((Provider::OpenAi, "gpt-6.1-sol".to_string())),
        };
        assert_eq!(env_override.for_role("extractor").unwrap().model, "gpt-6.1-sol");
    }
}
