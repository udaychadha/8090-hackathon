//! Thin provider-agnostic LLM HTTP client (Anthropic + OpenAI).
//!
//! Supports Bring Your Own Key (BYOK) passed per request in memory ONLY:
//! keys are NEVER persisted to SQLite, `events.jsonl`, logs, or API responses.

use std::time::Duration;

use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;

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

/// Ephemeral credentials for one request/run. Debug output redacts the API key.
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

    /// Resolve credentials from server environment variables (`{ROLE}_MODEL` + provider key).
    pub fn from_env(role: &str) -> Result<Self, LlmError> {
        let env_var = format!("{}_MODEL", role.to_uppercase());
        let spec = std::env::var(&env_var)
            .or_else(|_| std::env::var("WORKER_MODEL"))
            .map_err(|_| {
                LlmError::Config(format!(
                    "No BYOK key provided and {env_var} is not configured on the server"
                ))
            })?;
        let (prov_str, model) = spec.split_once(':').ok_or_else(|| {
            LlmError::Config(format!(
                "{env_var} must have format provider:model-id, got {spec:?}"
            ))
        })?;
        let provider = Provider::from_str_checked(prov_str)?;
        let key_env = match provider {
            Provider::Anthropic => "ANTHROPIC_API_KEY",
            Provider::OpenAi => "OPENAI_API_KEY",
        };
        let api_key = std::env::var(key_env).map_err(|_| {
            LlmError::Config(format!(
                "{key_env} is not configured on the server; supply your own key in the UI"
            ))
        })?;
        Self::new(provider, model.to_string(), api_key)
    }

    pub fn default_model(provider: Provider) -> &'static str {
        match provider {
            Provider::Anthropic => "claude-sonnet-4-20250514",
            Provider::OpenAi => "gpt-4o",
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
            "temperature": 0.0,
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
                estimated_cost_usd: estimate_cost_usd(&creds.model, input_tokens, output_tokens),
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
        let is_reasoning = creds.model.starts_with("o1")
            || creds.model.starts_with("o3")
            || creds.model.starts_with("o4")
            || creds.model.starts_with("gpt-5");
        let mut body = json!({
            "model": creds.model,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": user}
            ]
        });
        if is_reasoning {
            body["max_completion_tokens"] = json!(max_tokens);
        } else {
            body["max_tokens"] = json!(max_tokens);
            body["temperature"] = json!(0.0);
        }

        let resp = self
            .http
            .post("https://api.openai.com/v1/chat/completions")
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

        let text = val
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|a| a.first())
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .to_string();

        let input_tokens = val
            .get("usage")
            .and_then(|u| u.get("prompt_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let output_tokens = val
            .get("usage")
            .and_then(|u| u.get("completion_tokens"))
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
                estimated_cost_usd: estimate_cost_usd(&creds.model, input_tokens, output_tokens),
            },
        })
    }
}

pub fn redact_secrets(text: &str, key: &str) -> String {
    if key.is_empty() {
        return text.to_string();
    }
    text.replace(key, "[REDACTED]")
}

fn estimate_cost_usd(model: &str, input_tokens: u64, output_tokens: u64) -> Option<f64> {
    let m = model.to_lowercase();
    let (in_per_m, out_per_m) = if m.contains("claude-sonnet") || m.contains("claude-3-5-sonnet") {
        (3.0, 15.0)
    } else if m.contains("claude-haiku") {
        (0.8, 4.0)
    } else if m.contains("claude-opus") {
        (15.0, 75.0)
    } else if m.contains("gpt-4o-mini") {
        (0.15, 0.60)
    } else if m.contains("gpt-4o") {
        (2.50, 10.0)
    } else if m.contains("o3-mini") || m.contains("o4-mini") {
        (1.10, 4.40)
    } else {
        return None;
    };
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
