//! Shared Axum application state and BYOK credential extraction.

use std::sync::Arc;

use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde_json::{json, Value};
use tokio::sync::Semaphore;

use crate::agents::intake::IntakeSessionStore;
use crate::config::ServerConfig;
use crate::llm::{LlmClient, LlmCredentials, Provider, RunCredentials};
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

fn header_trimmed(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn infer_provider(headers: &HeaderMap, api_key: &str) -> Result<Provider, (StatusCode, Json<Value>)> {
    if let Some(p) = header_trimmed(headers, "x-llm-provider") {
        Provider::from_str_checked(&p)
            .map_err(|e| api_err(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))
    } else if api_key.starts_with("sk-ant-") {
        Ok(Provider::Anthropic)
    } else {
        Ok(Provider::OpenAi)
    }
}

/// Resolve run-level credentials from BYOK headers or server env vars.
/// Never falls back to hardcoded model IDs. Keys are never logged or persisted.
pub fn resolve_run_credentials(
    state: &AppState,
    headers: &HeaderMap,
    role: &str,
) -> Result<RunCredentials, (StatusCode, Json<Value>)> {
    if let Some(api_key) = header_trimmed(headers, "x-llm-api-key") {
        let provider = infer_provider(headers, &api_key)?;
        let model = header_trimmed(headers, "x-llm-model").ok_or_else(|| {
            api_err(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Select or enter a model ID available to your API key",
            )
        })?;
        let creds = LlmCredentials::new(provider, model, api_key)
            .map_err(|e| api_err(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))?;
        return Ok(RunCredentials::Byok(creds));
    }

    if !state.config.allow_server_keys {
        return Err(api_err(
            StatusCode::UNAUTHORIZED,
            "Provide your own Anthropic or OpenAI API key in the BYOK panel to start a live run.",
        ));
    }

    if let Some(raw_model) = header_trimmed(headers, "x-llm-model") {
        let (provider, model) = if raw_model.contains(':') {
            LlmCredentials::parse_model_spec(&raw_model, "X-LLM-Model")
                .map_err(|e| api_err(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))?
        } else {
            let prov = if let Some(p) = header_trimmed(headers, "x-llm-provider") {
                Provider::from_str_checked(&p)
                    .map_err(|e| api_err(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))?
            } else if let Ok(env_creds) = LlmCredentials::from_env(role) {
                env_creds.provider
            } else if let Some((first_prov, _)) = LlmCredentials::server_api_keys().into_iter().next()
            {
                first_prov
            } else {
                return Err(api_err(
                    StatusCode::BAD_REQUEST,
                    "No server API key is configured; supply your own key in the UI.",
                ));
            };
            (prov, raw_model)
        };
        // Validate the server actually has a key for the chosen provider before starting the run.
        LlmCredentials::from_provider_env(provider, model.clone())
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, e.to_string()))?;
        return Ok(RunCredentials::ServerEnv {
            override_model: Some((provider, model)),
        });
    }

    // Validate the default env role is configured before reserving a run.
    LlmCredentials::from_env(role).map_err(|e| api_err(StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(RunCredentials::ServerEnv {
        override_model: None,
    })
}

/// Resolve credentials for a single-turn role (e.g. `POST /api/intake`).
pub fn resolve_credentials(
    state: &AppState,
    headers: &HeaderMap,
    role: &str,
) -> Result<LlmCredentials, (StatusCode, Json<Value>)> {
    let run_creds = resolve_run_credentials(state, headers, role)?;
    run_creds
        .for_role(role)
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e.to_string()))
}
