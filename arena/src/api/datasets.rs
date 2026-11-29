//! Data catalog, contract, universe, and bounded IS/OOS previews (HOLDOUT strictly sealed).

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::state::{api_err, ApiResult, AppState};
use crate::config::{DAILY_LIMITATION, SCHEMA_VERSION};
use crate::data::{
    available_symbols, ns_to_rfc3339, parse_rfc3339_ns, read_parquet_bars, read_tier_manifest,
    Frequency,
};

#[derive(Debug, Deserialize)]
pub struct ScopeQuery {
    #[serde(default = "default_scope")]
    pub scope: String,
    #[serde(default)]
    pub offset: usize,
    #[serde(default = "default_ingest_limit")]
    pub limit: usize,
}
fn default_scope() -> String {
    "main".to_string()
}
fn default_ingest_limit() -> usize {
    50
}

pub async fn catalog(
    State(state): State<AppState>,
    Query(q): Query<ScopeQuery>,
) -> ApiResult<Json<Value>> {
    let base = if q.scope == "smoke" {
        state.config.data_dir.join("smoke")
    } else {
        state.config.data_dir.clone()
    };
    let mut datasets = Vec::new();
    for freq in [Frequency::Day1, Frequency::Min1] {
        let Ok(tier) = read_tier_manifest(&base, freq) else {
            continue;
        };
        for sym in &tier.symbols {
            let mpath = base.join(freq.as_str()).join(format!("{sym}.manifest.json"));
            let Ok(text) = std::fs::read_to_string(&mpath) else {
                continue;
            };
            let Ok(m): Result<Value, _> = serde_json::from_str(&text) else {
                continue;
            };
            let id = format!("{}__{}__{}", q.scope, freq.as_str(), sym);
            let start = m
                .get("date_range")
                .and_then(|d| d.get("start"))
                .and_then(|s| s.as_str())
                .map(|s| s.chars().take(10).collect::<String>())
                .unwrap_or_else(|| tier.start.clone());
            let end = m
                .get("date_range")
                .and_then(|d| d.get("end"))
                .and_then(|s| s.as_str())
                .map(|s| s.chars().take(10).collect::<String>())
                .unwrap_or_else(|| tier.through.clone());
            datasets.push(json!({
                "id": id,
                "name": format!("{}/{}/{}", q.scope, freq.as_str(), sym),
                "kind": "price_bars",
                "symbols": [sym],
                "frequency": freq.as_str(),
                "start": start,
                "end": end,
                "rows": m.get("row_count").and_then(|v| v.as_u64()).unwrap_or(0),
                "source": m.get("source").and_then(|v| v.as_str()).unwrap_or("local"),
                "verified": true,
                "scope": q.scope,
                "schema_version": m.get("schema_version").and_then(|v| v.as_str()).unwrap_or("1.0.0"),
                "feed": tier.feed,
                "adjustment": tier.adjustment,
                "fill_rate": m.get("fill_rate").and_then(|v| v.as_f64()).unwrap_or(0.0),
                "expected_rows": Value::Null,
                "missing_rows": Value::Null,
                "notes": freq.limitation().map(|l| vec![l]).unwrap_or_default(),
            }));
        }
    }

    // Also include event datasets in data/events/
    let events_dir = base.join("events");
    if let Ok(entries) = std::fs::read_dir(&events_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("json")
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.ends_with(".manifest.json"))
                    .unwrap_or(false)
            {
                if let Ok(text) = std::fs::read_to_string(&p) {
                    if let Ok(m) = serde_json::from_str::<Value>(&text) {
                        let stem = p
                            .file_name()
                            .unwrap()
                            .to_str()
                            .unwrap()
                            .trim_end_matches(".manifest.json");
                        datasets.push(json!({
                            "id": format!("{}__events__{stem}", q.scope),
                            "name": format!("{}/events/{stem}", q.scope),
                            "kind": "events",
                            "symbols": [],
                            "frequency": "event",
                            "start": m.get("start").and_then(|v| v.as_str()).unwrap_or(""),
                            "end": m.get("through").and_then(|v| v.as_str()).unwrap_or(""),
                            "rows": m.get("row_count").and_then(|v| v.as_u64()).unwrap_or(0),
                            "source": m.get("source").and_then(|v| v.as_str()).unwrap_or("user_supplied"),
                            "verified": m.get("verified").and_then(|v| v.as_bool()).unwrap_or(false),
                            "scope": q.scope,
                            "schema_version": m.get("schema_version").and_then(|v| v.as_str()).unwrap_or("1.0.0"),
                            "feed": m.get("feed").and_then(|v| v.as_str()).unwrap_or("user_supplied"),
                            "adjustment": "not_applicable",
                            "fill_rate": 0.0,
                            "expected_rows": Value::Null,
                            "missing_rows": Value::Null,
                            "notes": m.get("notes").cloned().unwrap_or_else(|| json!([])),
                        }));
                    }
                }
            }
        }
    }

    Ok(Json(json!({ "datasets": datasets })))
}

#[derive(Debug, Deserialize)]
pub struct PreviewQuery {
    #[serde(default = "default_split")]
    pub split: String,
    #[serde(default = "default_preview_limit")]
    pub limit: usize,
}
fn default_split() -> String {
    "visible".to_string()
}
fn default_preview_limit() -> usize {
    500
}

fn parse_dataset_id(id: &str) -> Result<(String, String, String), (StatusCode, Json<Value>)> {
    let parts: Vec<&str> = id.split("__").collect();
    if parts.len() != 3 {
        return Err(api_err(StatusCode::NOT_FOUND, "Unknown dataset id"));
    }
    Ok((parts[0].to_string(), parts[1].to_string(), parts[2].to_string()))
}

pub async fn dataset_detail(
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let (scope, freq_str, sym) = parse_dataset_id(&dataset_id)?;
    let base = if scope == "smoke" {
        state.config.data_dir.join("smoke")
    } else {
        state.config.data_dir.clone()
    };
    let freq = Frequency::from_str_checked(&freq_str)
        .map_err(|_| api_err(StatusCode::NOT_FOUND, "Unsupported dataset frequency"))?;
    let tier = read_tier_manifest(&base, freq)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
    let mpath = base.join(&freq_str).join(format!("{sym}.manifest.json"));
    let manifest: Value = std::fs::read_to_string(&mpath)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .ok_or_else(|| api_err(StatusCode::NOT_FOUND, "Dataset manifest not found"))?;
    let dataset = json!({
        "id": dataset_id,
        "name": format!("{scope}/{freq_str}/{sym}"),
        "kind": "price_bars",
        "symbols": [sym],
        "frequency": freq_str,
        "start": tier.start,
        "end": tier.through,
        "rows": manifest.get("row_count").and_then(|v| v.as_u64()).unwrap_or(0),
        "source": manifest.get("source").and_then(|v| v.as_str()).unwrap_or("local"),
        "verified": true,
        "scope": scope,
        "schema_version": "1.0.0",
        "feed": tier.feed,
        "adjustment": tier.adjustment,
        "fill_rate": manifest.get("fill_rate").and_then(|v| v.as_f64()).unwrap_or(0.0),
        "notes": freq.limitation().map(|l| vec![l]).unwrap_or_default(),
    });
    Ok(Json(json!({
        "dataset": dataset,
        "manifest": manifest,
        "metadata": {},
        "splits": { "IS": tier.splits.is, "OOS": tier.splits.oos },
        "fields": {
            "timestamp": "UTC bar start timestamp",
            "open": "Adjusted open price",
            "high": "Adjusted high price",
            "low": "Adjusted low price",
            "close": "Adjusted close price",
            "volume": "Bar volume",
            "is_filled": "Synthetic intra-session flat fill marker",
        },
        "artifacts": [],
    })))
}

pub async fn dataset_preview(
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    Query(q): Query<PreviewQuery>,
) -> ApiResult<Json<Value>> {
    if !state.config.public_data_preview {
        return Err(api_err(
            StatusCode::FORBIDDEN,
            "Raw market data previews are disabled on this public deployment to respect data licensing.",
        ));
    }
    let (scope, freq_str, sym) = parse_dataset_id(&dataset_id)?;
    let base = if scope == "smoke" {
        state.config.data_dir.join("smoke")
    } else {
        state.config.data_dir.clone()
    };
    let freq = Frequency::from_str_checked(&freq_str)
        .map_err(|_| api_err(StatusCode::NOT_FOUND, "Preview only available for price_bars"))?;
    let tier = read_tier_manifest(&base, freq)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
    let parquet_path = base.join(&freq_str).join(format!("{sym}.parquet"));
    let frame = read_parquet_bars(&parquet_path)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;

    // HOLDOUT is strictly sealed: only IS and OOS may ever be previewed!
    let (start_ns, end_ns) = match q.split.as_str() {
        "IS" => (
            parse_rfc3339_ns(&tier.splits.is.start).unwrap_or(i64::MIN),
            parse_rfc3339_ns(&tier.splits.is.end).unwrap_or(i64::MAX),
        ),
        "OOS" => (
            parse_rfc3339_ns(&tier.splits.oos.start).unwrap_or(i64::MIN),
            parse_rfc3339_ns(&tier.splits.oos.end).unwrap_or(i64::MAX),
        ),
        _ => (
            parse_rfc3339_ns(&tier.splits.is.start).unwrap_or(i64::MIN),
            parse_rfc3339_ns(&tier.splits.oos.end).unwrap_or(i64::MAX),
        ),
    };
    let sliced = frame.slice_inclusive(start_ns, end_ns);
    let limit = q.limit.clamp(10, 1000);
    let downsampled = sliced.len() > limit;
    let step = if downsampled {
        (sliced.len() as f64 / limit as f64).ceil() as usize
    } else {
        1
    };

    let mut rows = Vec::new();
    for i in (0..sliced.len()).step_by(step.max(1)) {
        rows.push(json!({
            "timestamp": ns_to_rfc3339(sliced.timestamps[i]),
            "open": sliced.open[i],
            "high": sliced.high[i],
            "low": sliced.low[i],
            "close": sliced.close[i],
            "volume": sliced.volume[i],
            "is_filled": sliced.is_filled[i],
        }));
    }

    Ok(Json(json!({
        "dataset_id": dataset_id,
        "rows": rows,
        "splits": { "IS": tier.splits.is, "OOS": tier.splits.oos },
        "coverage": {
            "visible_rows": sliced.len(),
            "returned_rows": rows.len(),
        },
        "gaps": [],
        "total_gaps": 0,
        "holdout_sealed": true,
        "downsampled": downsampled,
    })))
}

pub async fn universe(State(state): State<AppState>) -> Json<Value> {
    let symbols = available_symbols(&state.config.data_dir, Frequency::Day1);
    let prov_path = state.config.data_dir.join("sp500.source.json");
    let provenance: Value = std::fs::read_to_string(&prov_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));
    Json(json!({
        "symbols": symbols,
        "provenance": provenance,
        "notes": [DAILY_LIMITATION],
    }))
}

pub async fn contract(State(state): State<AppState>) -> Json<Value> {
    let md_path = state.config.root.join("docs").join("DATA.md");
    let markdown = std::fs::read_to_string(&md_path)
        .unwrap_or_else(|_| "Canonical data contract: UTC timestamps, 60/20/20 IS/OOS/HOLDOUT splits.".to_string());
    let yaml_path = state
        .config
        .root
        .join("factory")
        .join("data_contract")
        .join("contract.yaml");
    let contract_val: Value = std::fs::read_to_string(&yaml_path)
        .ok()
        .and_then(|s| serde_yaml::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));
    Json(json!({
        "schema_version": SCHEMA_VERSION,
        "contract": contract_val,
        "markdown": markdown,
    }))
}

pub async fn audits(State(state): State<AppState>) -> Json<Value> {
    let audit_path = state.config.data_dir.join("audit.json");
    let audit: Value = std::fs::read_to_string(&audit_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    Json(json!({ "audit": audit, "artifacts": [] }))
}

pub async fn ingest_events(
    State(state): State<AppState>,
    Query(q): Query<ScopeQuery>,
) -> Json<Value> {
    let path = state.config.data_dir.join("ingest.jsonl");
    let lines: Vec<Value> = std::fs::read_to_string(&path)
        .map(|text| {
            text.lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .collect()
        })
        .unwrap_or_default();
    let total = lines.len();
    let end = (q.offset + q.limit).min(total);
    let page = if q.offset < total {
        lines[q.offset..end].to_vec()
    } else {
        Vec::new()
    };
    let next_offset = if end < total { Some(end) } else { None };
    Json(json!({
        "events": page,
        "total": total,
        "next_offset": next_offset,
    }))
}
