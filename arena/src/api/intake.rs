//! `POST /api/intake` — plain-English trading idea chat -> validated `StrategySpec`.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::Deserialize;
use serde_json::Value;

use crate::agents::intake::process_intake_turn;
use crate::api::state::{api_err, resolve_credentials, ApiResult, AppState};

#[derive(Debug, Deserialize)]
pub struct IntakeRequest {
    pub session_id: Option<String>,
    pub message: String,
}

pub async fn post_intake(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<IntakeRequest>,
) -> ApiResult<Json<Value>> {
    let creds = resolve_credentials(&state, &headers, "intake")?;
    let session = state
        .intake_sessions
        .get_or_create(req.session_id.as_deref());

    let (updated_session, reply) =
        process_intake_turn(&state.llm, &creds, &state.config.data_dir, session, &req.message)
            .await
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, e.to_string()))?;

    if let (Some(ref sid), Some(ref spec)) = (&reply.spec_id, &reply.spec) {
        let val = serde_json::to_value(spec)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        state
            .store
            .put_draft_spec(sid, &val)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }

    state.intake_sessions.save(updated_session);
    let out = serde_json::to_value(&reply)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(out))
}
