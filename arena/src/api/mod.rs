//! Axum HTTP router composing `/api/*` endpoints and static SPA fallback for single-binary prod.

pub mod datasets;
pub mod eval_schema;
pub mod intake;
pub mod playground;
pub mod runs;
pub mod state;

use axum::extract::{DefaultBodyLimit, Multipart, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;

use crate::api::state::{api_err, AppState};

/// Dispatch `POST /api/runs` by Content-Type (JSON for prompt/spec runs, multipart for PDFs).
async fn dispatch_start_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    request: Request,
) -> axum::response::Response {
    let ct = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase();

    if ct == "application/json" {
        match axum::extract::FromRequest::from_request(request, &state).await {
            Ok(Json(body)) => runs::start_run_json(State(state), headers, Json(body))
                .await
                .into_response(),
            Err(err) => api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("Invalid JSON: {err}"))
                .into_response(),
        }
    } else if ct == "multipart/form-data" {
        match axum::extract::FromRequest::from_request(request, &state).await {
            Ok(multipart) => {
                let mp: Multipart = multipart;
                runs::start_run_pdf(State(state), headers, mp)
                    .await
                    .into_response()
            }
            Err(err) => api_err(StatusCode::BAD_REQUEST, format!("Invalid multipart: {err}"))
                .into_response(),
        }
    } else {
        api_err(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Send application/json ({spec_id}) or multipart/form-data (pdf)",
        )
        .into_response()
    }
}

async fn empty_artifacts() -> Json<Value> {
    Json(json!({ "artifacts": [] }))
}

async fn unavailable_endpoint() -> (StatusCode, Json<Value>) {
    api_err(StatusCode::NOT_IMPLEMENTED, "Not available in this deployment")
}

pub fn build_router(state: AppState) -> Router {
    let api = Router::new()
        .route("/health", get(runs::health))
        .route("/runs", get(runs::list_runs).post(dispatch_start_run))
        .route("/runs/:run_id", get(runs::get_run))
        .route("/runs/:run_id/events", get(runs::event_stream))
        .route("/runs/:run_id/events/history", get(runs::event_history))
        .route("/runs/:run_id/artifacts", get(empty_artifacts))
        .route("/leaderboard", get(runs::leaderboard))
        .route("/variants/:variant_id", get(runs::get_variant))
        .route("/graveyard", get(runs::graveyard))
        .route("/sources", get(runs::list_sources))
        .route("/sources/:source_id", get(runs::get_source))
        .route("/intake", post(intake::post_intake))
        .route("/llm/models", get(runs::list_llm_models))
        .route("/providers", get(runs::list_providers))
        .route("/providers/:name/key", post(unavailable_endpoint))
        .route("/artifacts", get(empty_artifacts))
        .route("/data/catalog", get(datasets::catalog))
        .route("/data/datasets/:id", get(datasets::dataset_detail))
        .route("/data/datasets/:id/preview", get(datasets::dataset_preview))
        .route("/data/universe", get(datasets::universe))
        .route("/data/contract", get(datasets::contract))
        .route("/data/audits", get(datasets::audits))
        .route("/data/ingest-events", get(datasets::ingest_events))
        .route("/data/upload", post(unavailable_endpoint))
        .route("/data/candidates/:id/approve", post(unavailable_endpoint))
        .route("/evals/schema", get(eval_schema::get_schema))
        .route("/evals/profiles/:name", get(eval_schema::get_profile))
        .route("/playground/templates", get(playground::templates))
        .route("/playground/run", post(playground::run_playground))
        .layer(DefaultBodyLimit::max(32 * 1024 * 1024));

    let web_dist = state.config.web_dist_dir.clone();
    let mut app = Router::new().nest("/api", api).with_state(state);

    // Serve built React SPA if web/dist exists (single-binary prod deployment!).
    if web_dist.join("index.html").exists() {
        let serve = ServeDir::new(&web_dist)
            .not_found_service(ServeFile::new(web_dist.join("index.html")));
        app = app.fallback_service(serve);
    }

    app.layer(
        CorsLayer::new()
            .allow_origin(Any)
            .allow_methods(Any)
            .allow_headers(Any),
    )
    .layer(TraceLayer::new_for_http())
}
