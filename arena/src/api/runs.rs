//! Core research endpoints: runs, SSE event stream, leaderboard, tearsheets, graveyard, sources.

use std::convert::Infallible;
use std::time::Duration;

use axum::extract::{Multipart, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::Json;
use futures::stream::Stream;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::agents::spec::StrategySpec;
use crate::api::state::{api_err, infer_provider, resolve_run_credentials, ApiResult, AppState};
use crate::config::SCHEMA_VERSION;
use crate::evals::{compute_spy_benchmark, compute_yearly_breakdown};
use crate::llm::{LlmCredentials, ModelInfo};
use crate::orchestrator::{execute_run, reserve_run, RunContext, RunInput};
use crate::store::views::{
    build_run_steps, build_variant_steps, load_variant_evals, project_graveyard_entry,
    project_leaderboard_row, project_run_summary,
};

pub async fn health(State(state): State<AppState>) -> Json<Value> {
    let server_key_present = state.config.allow_server_keys
        && (std::env::var("ANTHROPIC_API_KEY").is_ok() || std::env::var("OPENAI_API_KEY").is_ok());
    Json(json!({
        "status": "ok",
        "engine": "rust-rhai",
        "schema_version": SCHEMA_VERSION,
        "capabilities": {
            "paper_runs": true,
            "live_events": true,
            "record_history": true,
            "data_catalog": true,
            "data_preview": state.config.public_data_preview,
            "artifacts": true,
            "eval_schema": true,
            "intake": true,
            "saved_spec_runs": true,
            "byok": true,
            "server_keys_available": server_key_present,
            "data_upload": false,
            "provider_keys": false,
            "source_approval": false,
            "custom_eval_profiles": false,
        }
    }))
}

#[derive(Debug, Deserialize)]
pub struct AuditQuery {
    #[serde(default)]
    pub include_voided: bool,
    pub source_id: Option<String>,
    pub status: Option<String>,
}

pub async fn list_runs(
    State(state): State<AppState>,
    Query(q): Query<AuditQuery>,
) -> ApiResult<Json<Value>> {
    let runs = state
        .store
        .list(
            "runs",
            None,
            q.source_id.as_deref(),
            None,
            q.status.as_deref(),
            q.include_voided,
            true,
        )
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut out = Vec::with_capacity(runs.len());
    for run in runs {
        out.push(
            project_run_summary(&state.store, &run, q.include_voided)
                .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
        );
    }
    Ok(Json(json!({ "runs": out })))
}

pub async fn get_run(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    Query(q): Query<AuditQuery>,
) -> ApiResult<Json<Value>> {
    let run = state
        .store
        .get("runs", &run_id, q.include_voided)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| api_err(StatusCode::NOT_FOUND, "Run not found"))?;

    let events = state
        .store
        .events(&run_id, 0, 2000, q.include_voided)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut detail = project_run_summary(&state.store, &run, q.include_voided)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let raw_variants = state
        .store
        .list(
            "variants",
            Some(&run_id),
            None,
            None,
            None,
            q.include_voided,
            false,
        )
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut variant_runs = Vec::with_capacity(raw_variants.len());
    for row in raw_variants {
        let lane = row.get("variant").and_then(|v| v.as_str()).unwrap_or("");
        let evals = load_variant_evals(&state.store, &row, q.include_voided)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let heals = state
            .store
            .list(
                "heal_attempts",
                Some(&run_id),
                None,
                Some(lane),
                None,
                q.include_voided,
                false,
            )
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let critique = row.get("critique").and_then(|v| v.as_str());
        let steps = build_variant_steps(&row, &run, &events, &evals, &heals, critique);
        let mut proj = project_leaderboard_row(&row, Some(&run));
        if let Some(obj) = proj.as_object_mut() {
            obj.insert("steps".into(), Value::Array(steps));
        }
        variant_runs.push(proj);
    }

    if let Some(obj) = detail.as_object_mut() {
        obj.insert("variants".into(), Value::Array(variant_runs));
        obj.insert("steps".into(), Value::Array(build_run_steps(&run, &events)));
        obj.insert(
            "usage".into(),
            run.get("usage").cloned().unwrap_or_else(|| json!([])),
        );
        obj.insert(
            "extraction_diagnostics".into(),
            run.get("extraction_diagnostics")
                .cloned()
                .unwrap_or_else(|| json!([])),
        );
        obj.insert("artifacts".into(), json!([]));
    }
    Ok(Json(detail))
}

#[derive(Debug, Deserialize)]
pub struct LeaderboardQuery {
    pub source_id: Option<String>,
    pub status: Option<String>,
    pub test_type: Option<String>,
    pub frequency: Option<String>,
    #[serde(default = "default_sort")]
    pub sort_by: String,
    #[serde(default = "default_dir")]
    pub direction: String,
    #[serde(default)]
    pub include_voided: bool,
}

fn default_sort() -> String {
    "evals_passed".to_string()
}
fn default_dir() -> String {
    "desc".to_string()
}

pub async fn leaderboard(
    State(state): State<AppState>,
    Query(q): Query<LeaderboardQuery>,
) -> ApiResult<Json<Value>> {
    let raw = state
        .store
        .list(
            "variants",
            None,
            q.source_id.as_deref(),
            None,
            q.status.as_deref(),
            q.include_voided,
            true,
        )
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut filtered: Vec<Value> = raw
        .into_iter()
        .filter(|r| {
            let eligible = q.include_voided
                || r.get("leaderboard_eligible")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
            let tt_ok = q
                .test_type
                .as_deref()
                .map(|t| r.get("test_type").and_then(|v| v.as_str()) == Some(t))
                .unwrap_or(true);
            let freq_ok = q
                .frequency
                .as_deref()
                .map(|f| r.get("frequency").and_then(|v| v.as_str()) == Some(f))
                .unwrap_or(true);
            eligible && tt_ok && freq_ok
        })
        .collect();

    let desc = q.direction != "asc";
    let key = q.sort_by.as_str();
    filtered.sort_by(|a, b| {
        let va = a.get(key);
        let vb = b.get(key);
        // Push missing/null values to the bottom regardless of sort direction.
        match (va.filter(|v| !v.is_null()), vb.filter(|v| !v.is_null())) {
            (None, None) => std::cmp::Ordering::Equal,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some(_), None) => std::cmp::Ordering::Less,
            (Some(xa), Some(xb)) => {
                let ord = if let (Some(fa), Some(fb)) = (xa.as_f64(), xb.as_f64()) {
                    fa.partial_cmp(&fb).unwrap_or(std::cmp::Ordering::Equal)
                } else {
                    xa.as_str().unwrap_or("").cmp(xb.as_str().unwrap_or(""))
                };
                if desc { ord.reverse() } else { ord }
            }
        }
    });

    let mut rows = Vec::with_capacity(filtered.len());
    for r in filtered {
        let run = r
            .get("run_id")
            .and_then(|v| v.as_str())
            .and_then(|rid| state.store.get("runs", rid, q.include_voided).ok().flatten());
        rows.push(project_leaderboard_row(&r, run.as_ref()));
    }
    Ok(Json(json!({ "rows": rows })))
}

pub async fn get_variant(
    State(state): State<AppState>,
    Path(variant_id): Path<String>,
    Query(q): Query<AuditQuery>,
) -> ApiResult<Json<Value>> {
    let row = state
        .store
        .get("variants", &variant_id, q.include_voided)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| api_err(StatusCode::NOT_FOUND, "Variant not found"))?;
    let run_id = row.get("run_id").and_then(|v| v.as_str()).unwrap_or("");
    let run = state
        .store
        .get("runs", run_id, q.include_voided)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| api_err(StatusCode::NOT_FOUND, "Run not found"))?;
    let lane = row.get("variant").and_then(|v| v.as_str()).unwrap_or("");
    let events = state
        .store
        .events(run_id, 0, 2000, q.include_voided)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let evals = load_variant_evals(&state.store, &row, q.include_voided)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let heals = state
        .store
        .list(
            "heal_attempts",
            Some(run_id),
            None,
            Some(lane),
            None,
            q.include_voided,
            false,
        )
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let critiques = state
        .store
        .list(
            "critiques",
            Some(run_id),
            None,
            Some(lane),
            None,
            q.include_voided,
            false,
        )
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let critique_text = critiques
        .last()
        .and_then(|c| c.get("text").and_then(|t| t.as_str()))
        .or_else(|| row.get("critique").and_then(|t| t.as_str()));

    let steps = build_variant_steps(&row, &run, &events, &evals, &heals, critique_text);
    let eval_views: Vec<Value> = evals
        .iter()
        .map(|e| {
            json!({
                "n": e.get("number").cloned().unwrap_or(json!(0)),
                "name": e.get("name").cloned().unwrap_or(json!("")),
                "passed": e.get("passed").cloned().unwrap_or(json!(false)),
                "metrics": e.get("metrics").cloned().unwrap_or(json!({})),
            })
        })
        .collect();
    let heal_views: Vec<Value> = heals
        .iter()
        .map(|h| {
            json!({
                "attempt": h.get("attempt").cloned().unwrap_or(json!(1)),
                "error": h.get("error").cloned().unwrap_or(json!("")),
                "fixed": h.get("fixed").cloned().unwrap_or(json!(false)),
                "result_error": h.get("result_error").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();

    let equity_val = row.get("equity").cloned().unwrap_or(Value::Null);
    let mut benchmark_spy = row.get("benchmark_spy").cloned().unwrap_or(Value::Null);
    let mut yearly_breakdown = row.get("yearly_breakdown").cloned().unwrap_or(Value::Null);

    // On-the-fly SPY benchmark & yearly breakdown for legacy variants that didn't store them!
    if let Some(eq_obj) = equity_val.as_object() {
        let dates: Vec<String> = eq_obj
            .get("dates")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str().map(|x| x.chars().take(10).collect()))
                    .collect()
            })
            .unwrap_or_default();
        let net: Vec<f64> = eq_obj
            .get("net")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_f64()).collect())
            .unwrap_or_default();
        let is_end = eq_obj
            .get("is_end")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if benchmark_spy.is_null() && !dates.is_empty() {
            if let Some(bm) = compute_spy_benchmark(&state.config.data_dir, &dates, is_end) {
                benchmark_spy = serde_json::to_value(bm).unwrap_or(Value::Null);
            }
        }
        if yearly_breakdown.is_null() && dates.len() == net.len() && dates.len() >= 2 {
            let mut naive_dates = Vec::with_capacity(dates.len());
            let mut rets = Vec::with_capacity(dates.len());
            for i in 0..dates.len() {
                if let Ok(d) = chrono::NaiveDate::parse_from_str(&dates[i], "%Y-%m-%d") {
                    let r = if i == 0 {
                        net[0] - 1.0
                    } else if net[i - 1] > 0.0 {
                        net[i] / net[i - 1] - 1.0
                    } else {
                        0.0
                    };
                    if r.is_finite() {
                        naive_dates.push(d);
                        rets.push(r);
                    }
                }
            }
            if !naive_dates.is_empty() {
                let yb = compute_yearly_breakdown(&naive_dates, &rets);
                yearly_breakdown = serde_json::to_value(yb).unwrap_or(Value::Null);
            }
        }
    }

    let mut out = project_leaderboard_row(&row, Some(&run));
    if let Some(obj) = out.as_object_mut() {
        obj.insert("code".into(), row.get("code").cloned().unwrap_or(Value::Null));
        obj.insert("params".into(), row.get("params").cloned().unwrap_or(Value::Null));
        obj.insert("evals".into(), Value::Array(eval_views));
        obj.insert("equity".into(), equity_val);
        obj.insert("benchmark_spy".into(), benchmark_spy);
        obj.insert("yearly_breakdown".into(), yearly_breakdown);
        obj.insert(
            "excess_oos_sharpe".into(),
            row.get("excess_oos_sharpe").cloned().unwrap_or(Value::Null),
        );
        obj.insert("heal_attempts".into(), Value::Array(heal_views));
        obj.insert(
            "critique".into(),
            critique_text.map(|s| json!(s)).unwrap_or(Value::Null),
        );
        obj.insert("steps".into(), Value::Array(steps));
        obj.insert(
            "activity".into(),
            row.get("activity").cloned().unwrap_or(Value::Null),
        );
        obj.insert(
            "equity_boundaries".into(),
            row.get("equity_boundaries").cloned().unwrap_or(Value::Null),
        );
        obj.insert(
            "source".into(),
            run.get("source").cloned().unwrap_or(Value::Null),
        );
        obj.insert("artifacts".into(), json!([]));
        obj.insert(
            "original_result".into(),
            row.get("original_result").cloned().unwrap_or(Value::Null),
        );
        obj.insert(
            "cost_sharpes".into(),
            row.get("cost_sharpes").cloned().unwrap_or(Value::Null),
        );
        obj.insert(
            "verification_eligible".into(),
            row.get("verification_eligible")
                .cloned()
                .unwrap_or(json!(true)),
        );
        obj.insert(
            "eligibility_reason".into(),
            row.get("eligibility_reason").cloned().unwrap_or(Value::Null),
        );
    }
    Ok(Json(out))
}

#[derive(Debug, Deserialize)]
pub struct EventHistoryQuery {
    #[serde(default)]
    pub after_seq: i64,
    #[serde(default = "default_evt_limit")]
    pub limit: usize,
    #[serde(default)]
    pub include_voided: bool,
}

fn default_evt_limit() -> usize {
    500
}

pub async fn event_history(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    Query(q): Query<EventHistoryQuery>,
) -> ApiResult<Json<Value>> {
    state
        .store
        .get("runs", &run_id, q.include_voided)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| api_err(StatusCode::NOT_FOUND, "Run not found"))?;
    let limit = q.limit.clamp(1, 1000);
    let events = state
        .store
        .events(&run_id, q.after_seq, limit, q.include_voided)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let next_seq = events
        .last()
        .and_then(|e| e.get("seq").and_then(|v| v.as_i64()))
        .unwrap_or(q.after_seq);
    Ok(Json(json!({ "events": events, "next_seq": next_seq })))
}

pub async fn event_stream(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    headers: HeaderMap,
    Query(q): Query<EventHistoryQuery>,
) -> ApiResult<Sse<impl Stream<Item = Result<SseEvent, Infallible>>>> {
    state
        .store
        .get("runs", &run_id, q.include_voided)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| api_err(StatusCode::NOT_FOUND, "Run not found"))?;

    let last_id = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let cursor = q.after_seq.max(last_id);
    let include_voided = q.include_voided;
    let store = state.store.clone();

    let stream = async_stream_poll(store, run_id, cursor, include_voided);
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(10)).text("keepalive")))
}

fn async_stream_poll(
    store: crate::store::RecordStore,
    run_id: String,
    initial_cursor: i64,
    include_voided: bool,
) -> impl Stream<Item = Result<SseEvent, Infallible>> {
    futures::stream::unfold(
        (store, run_id, initial_cursor, false),
        move |(store, run_id, mut cursor, done)| async move {
            if done {
                return None;
            }
            loop {
                let events = store
                    .events(&run_id, cursor, 100, include_voided)
                    .unwrap_or_default();
                if let Some(first) = events.into_iter().next() {
                    let seq = first.get("seq").and_then(|v| v.as_i64()).unwrap_or(cursor);
                    let is_done = first.get("stage").and_then(|v| v.as_str()) == Some("done");
                    cursor = seq;
                    let data = serde_json::to_string(&first).unwrap_or_else(|_| "{}".to_string());
                    let evt = SseEvent::default().id(seq.to_string()).data(data);
                    return Some((Ok(evt), (store, run_id, cursor, is_done)));
                }
                let run_status = store
                    .get("runs", &run_id, include_voided)
                    .ok()
                    .flatten()
                    .and_then(|r| r.get("status").and_then(|s| s.as_str()).map(str::to_string));
                if run_status.as_deref() != Some("RUNNING") {
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        },
    )
}

pub async fn graveyard(
    State(state): State<AppState>,
    Query(q): Query<AuditQuery>,
) -> ApiResult<Json<Value>> {
    let rows = state
        .store
        .list("variants", None, None, None, None, q.include_voided, true)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut entries = Vec::new();
    let mut sections = Vec::new();
    for row in rows {
        if row.get("status").and_then(|v| v.as_str()) == Some("RUNNING") {
            continue;
        }
        let entry = project_graveyard_entry(&state.store, &row, q.include_voided)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        sections.push(format!(
            "## {} | {} | {}\n\n{} ({}/5)\n\n{}\n\n{}\n\n### Qualitative review\n\n{}",
            entry["source_title"].as_str().unwrap_or("Untitled"),
            entry["run_id"].as_str().unwrap_or(""),
            entry["variant"].as_str().unwrap_or(""),
            entry["status"].as_str().unwrap_or(""),
            entry["evals_passed"].as_u64().unwrap_or(0),
            entry["summary"].as_str().unwrap_or(""),
            entry["cause"].as_str().unwrap_or(""),
            entry["critique"]
                .as_str()
                .unwrap_or("No qualitative review recorded.")
        ));
        entries.push(entry);
    }
    Ok(Json(json!({
        "entries": entries,
        "markdown": sections.join("\n\n"),
    })))
}

pub async fn list_sources(
    State(state): State<AppState>,
    Query(q): Query<AuditQuery>,
) -> ApiResult<Json<Value>> {
    let sources = state
        .store
        .list("sources", None, None, None, None, q.include_voided, true)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "sources": sources })))
}

pub async fn get_source(
    State(state): State<AppState>,
    Path(source_id): Path<String>,
    Query(q): Query<AuditQuery>,
) -> ApiResult<Json<Value>> {
    let source = state
        .store
        .get("sources", &source_id, q.include_voided)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| api_err(StatusCode::NOT_FOUND, "Source not found"))?;
    Ok(Json(json!({ "source": source, "artifacts": [] })))
}

pub async fn list_providers() -> Json<Value> {
    Json(json!({
        "providers": [
            {
                "name": "alpaca",
                "connected": std::env::var("APCA_API_KEY_ID").is_ok() && std::env::var("APCA_API_SECRET_KEY").is_ok(),
                "covers": ["price_bars"],
            },
            {
                "name": "databento",
                "connected": std::env::var("DATABENTO_API_KEY").is_ok(),
                "covers": ["price_bars"],
            }
        ]
    }))
}

pub async fn list_llm_models(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let byok_key = headers
        .get("x-llm-api-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(api_key) = byok_key {
        let provider = infer_provider(&headers, api_key)?;
        let models = state
            .llm
            .list_models(provider, api_key)
            .await
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, e.to_string()))?;
        let default_model = models.first().map(|m| m.id.clone());
        return Ok(Json(json!({
            "source": "byok",
            "providers": [provider.as_str()],
            "models": models,
            "configured_roles": {},
            "default_provider": provider.as_str(),
            "default_model": default_model,
            "warnings": [],
        })));
    }

    if !state.config.allow_server_keys {
        return Ok(Json(json!({
            "source": "byok_required",
            "providers": [],
            "models": [],
            "configured_roles": {},
            "default_provider": Value::Null,
            "default_model": Value::Null,
            "warnings": [],
        })));
    }

    let configured_roles = LlmCredentials::configured_env_roles();
    let server_keys = LlmCredentials::server_api_keys();
    let mut providers = Vec::new();
    let mut warnings = Vec::new();
    let mut seen = std::collections::HashSet::<(String, String)>::new();
    let mut models: Vec<ModelInfo> = Vec::new();

    // Put explicitly configured .env role models first so they are always visible and selectable.
    for spec in configured_roles.values() {
        if let Ok((prov, model_id)) = LlmCredentials::parse_model_spec(spec, "env") {
            let key = (prov.as_str().to_string(), model_id.clone());
            if seen.insert(key) {
                models.push(ModelInfo {
                    provider: prov.as_str().to_string(),
                    label: model_id.clone(),
                    id: model_id,
                });
            }
        }
    }

    for (prov, key) in server_keys {
        providers.push(prov.as_str().to_string());
        match state.llm.list_models(prov, &key).await {
            Ok(list) => {
                for m in list {
                    if seen.insert((m.provider.clone(), m.id.clone())) {
                        models.push(m);
                    }
                }
            }
            Err(err) => {
                warnings.push(err.to_string());
            }
        }
    }

    let default_spec = configured_roles
        .get("worker")
        .or_else(|| configured_roles.get("extractor"))
        .and_then(|s| LlmCredentials::parse_model_spec(s, "env").ok());
    let (default_provider, default_model) = match default_spec {
        Some((p, m)) => (Some(p.as_str().to_string()), Some(m)),
        None => (
            models.first().map(|m| m.provider.clone()),
            models.first().map(|m| m.id.clone()),
        ),
    };

    Ok(Json(json!({
        "source": "server_env",
        "providers": providers,
        "models": models,
        "configured_roles": configured_roles,
        "default_provider": default_provider,
        "default_model": default_model,
        "warnings": warnings,
    })))
}

#[derive(Debug, Deserialize)]
pub struct StartSpecRunBody {
    pub spec_id: Option<String>,
    pub spec: Option<StrategySpec>,
}

/// `POST /api/runs` — accepts EITHER JSON (`{"spec_id": "..."}` or `{"spec": ...}`)
/// OR multipart PDF upload (`pdf` field).
pub async fn start_run_json(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<StartSpecRunBody>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let creds = resolve_run_credentials(&state, &headers, "worker")?;
    let spec: StrategySpec = if let Some(s) = body.spec {
        s
    } else if let Some(sid) = body.spec_id {
        let raw = state
            .store
            .get_draft_spec(&sid)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .ok_or_else(|| api_err(StatusCode::NOT_FOUND, "Drafted strategy spec not found"))?;
        serde_json::from_value(raw)
            .map_err(|e| api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("Invalid spec: {e}")))?
    } else {
        return Err(api_err(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Provide spec_id or spec in JSON body",
        ));
    };

    let permit = state
        .run_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            api_err(
                StatusCode::TOO_MANY_REQUESTS,
                "Arena is currently at max concurrent runs. Wait a moment and retry.",
            )
        })?;

    let run_id = reserve_run(&state.store, Some(&spec.title), Some(&spec))
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let ctx = RunContext {
        root: state.config.root.clone(),
        data_dir: state.config.data_dir.clone(),
        store: state.store.clone(),
        llm: state.llm.clone(),
        creds,
    };
    let rid = run_id.clone();
    tokio::spawn(async move {
        let _permit = permit;
        execute_run(ctx, rid, RunInput::Spec(spec)).await;
    });

    Ok((StatusCode::ACCEPTED, Json(json!({ "run_id": run_id }))))
}

pub async fn start_run_pdf(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let creds = resolve_run_credentials(&state, &headers, "extractor")?;
    let mut pdf_bytes: Option<Vec<u8>> = None;
    let mut filename = "paper.pdf".to_string();

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, format!("Invalid multipart upload: {e}")))?
    {
        if field.name() == Some("pdf") {
            if let Some(name) = field.file_name() {
                filename = name.to_string();
            }
            let bytes = field
                .bytes()
                .await
                .map_err(|e| api_err(StatusCode::BAD_REQUEST, format!("Failed reading PDF: {e}")))?;
            if bytes.len() > 30 * 1024 * 1024 {
                return Err(api_err(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "PDF exceeds 30 MB limit",
                ));
            }
            pdf_bytes = Some(bytes.to_vec());
            break;
        }
    }

    let bytes = pdf_bytes
        .ok_or_else(|| api_err(StatusCode::UNPROCESSABLE_ENTITY, "Multipart field 'pdf' is required"))?;

    let permit = state
        .run_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            api_err(
                StatusCode::TOO_MANY_REQUESTS,
                "Arena is currently at max concurrent runs. Wait a moment and retry.",
            )
        })?;

    let run_id = reserve_run(&state.store, Some(&filename), None)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let ctx = RunContext {
        root: state.config.root.clone(),
        data_dir: state.config.data_dir.clone(),
        store: state.store.clone(),
        llm: state.llm.clone(),
        creds,
    };
    let rid = run_id.clone();
    tokio::spawn(async move {
        let _permit = permit;
        execute_run(ctx, rid, RunInput::Pdf { bytes, filename }).await;
    });

    Ok((StatusCode::ACCEPTED, Json(json!({ "run_id": run_id }))))
}
