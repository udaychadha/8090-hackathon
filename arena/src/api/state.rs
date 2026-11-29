//! Shared Axum application state and BYOK credential extraction.

use std::sync::Arc;

use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde_json::{json, Value};
use tokio::sync::Semaphore;

use crate::agents::intake::IntakeSessionStore;
use crate::config::ServerConfig;
use crate::llm::{LlmClient, LlmCredentials, Provider};
use crate::store::RecordStore;

#[derive(Clone)]
pub struct AppState {
    pub config: ServerConfig,
    pub store: RecordStore,
    pub llm: LlmClient,
    pub intake_sessions: IntakeSessionStore,
    pub run_slots: Arc<Semaphore>,
}

pub type ApiResult<T> = Result<T, (StatusCode, Json<Value>)>;

pub fn api_err(status: StatusCode, msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "detail": msg.into() })))
}

/// Resolve per-request BYOK credentials from HTTP headers, falling back to server env vars
/// only when `ARENA_ALLOW_SERVER_KEYS=true`. Keys are never logged or persisted.
pub fn resolve_credentials(
    state: &AppState,
    headers: &HeaderMap,
    role: &str,
) -> Result<LlmCredentials, (StatusCode, Json<Value>)> {
    let hdr_key = headers
        .get("x-llm-api-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(api_key) = hdr_key {
        let provider_str = headers
            .get("x-llm-provider")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_else(|| {
                if api_key.starts_with("sk-ant-") {
                    "anthropic"
                } else {
                    "openai"
                }
            });
        let provider = Provider::from_str_checked(provider_str)
            .map_err(|e| api_err(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))?;
        let model = headers
            .get("x-llm-model")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| LlmCredentials::default_model(provider).to_string());
        return LlmCredentials::new(provider, model, api_key.to_string())
            .map_err(|e| api_err(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()));
    }

    if !state.config.allow_server_keys {
        return Err(api_err(
            StatusCode::UNAUTHORIZED,
            "Provide your own Anthropic or OpenAI API key in the BYOK panel to start a live run.",
        ));
    }

    LlmCredentials::from_env(role)
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e.to_string()))
}
