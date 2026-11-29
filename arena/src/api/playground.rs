//! Zero-API-key Interactive Rhai Playground endpoints.
//!
//! Visitors can edit or write a sandboxed Rhai strategy and run all 5 deterministic evals,
//! 0-bps gross diagnostics, SPY benchmark overlay, and yearly breakdown in ~30 ms at $0 LLM cost.
//! Playground runs are ephemeral and never pollute the persistent Eval 5 trial cohort.

use std::time::Instant;

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::state::{api_err, ApiResult, AppState};
use crate::data::events::{decision_times, load_event_dataset, load_macro_map};
use crate::data::{load_bars, Split};
use crate::dsl::{check_is_activity, params_to_json, parse_strategy, run_strategy_with_data};
use crate::evals::gross::finalize_for_status;
use crate::evals::{
    compute_excess_oos_sharpe, compute_spy_benchmark, evaluate, RhaiStrategyRunner,
};

#[derive(Debug, Deserialize)]
pub struct PlaygroundRunRequest {
    pub code: String,
}

pub async fn templates() -> Json<Value> {
    Json(json!({
        "templates": [
            {
                "id": "vol_scaled_trend",
                "name": "Vol-Scaled Multi-Asset Trend (Rebalance Band)",
                "description": "60-day trend across SPY, QQQ, TLT, GLD with inverse-volatility sizing and a 12% no-trade rebalance band to curb friction.",
                "code": r#"fn metadata() {
    #{
        frequency: "1day",
        universe: ["SPY", "QQQ", "TLT", "GLD"],
        params: #{
            lookback: 60,
            vol_window: 20,
            rebalance_threshold: 0.12
        }
    }
}

fn generate_signals(bars, params) {
    let lb = params["lookback"];
    let vw = params["vol_window"];
    let band = params["rebalance_threshold"];
    let raw = #{};
    let vols = #{};
    for sym in bars["_symbols"] {
        let c = bars[sym]["close"];
        let mom = c.pct_change(lb).fillna(0.0);
        let vol = c.ewm_vol(vw).fillna(0.015);
        raw[sym] = mom.sign();
        vols[sym] = vol;
    }
    let w = inv_vol_weight(raw, vols);
    rebalance_band(w, band)
}"#
            },
            {
                "id": "monthly_tech_momentum",
                "name": "Monthly Rebalanced Mega-Cap Momentum",
                "description": "Cross-sectional long top-3 / short bottom-2 mega-cap tech & ETFs by 90-day risk-adjusted momentum, rebalanced every 21 trading days.",
                "code": r#"fn metadata() {
    #{
        frequency: "1day",
        universe: ["AAPL", "MSFT", "NVDA", "AMZN", "GOOGL", "META", "AVGO", "SPY", "TLT", "GLD"],
        params: #{
            mom_window: 90,
            vol_window: 20,
            rebal_days: 21,
            top_k: 3
        }
    }
}

fn generate_signals(bars, params) {
    let mw = params["mom_window"];
    let vw = params["vol_window"];
    let rd = params["rebal_days"];
    let tk = params["top_k"];
    let scores = #{};
    for sym in bars["_symbols"] {
        let c = bars[sym]["close"];
        scores[sym] = c.pct_change(mw) / c.ewm_vol(vw);
    }
    let ranked = long_short_rank(scores, tk, 2);
    rebalance_every(ranked, rd)
}"#
            },
            {
                "id": "macro_regime_rotation",
                "name": "Macro & Volatility Regime Rotation",
                "description": "Holds QQQ/SPY in low-volatility expansions and rotates into TLT/GLD when FRED VIXCLS (or realized vol fallback) spikes.",
                "code": r#"fn metadata() {
    #{
        frequency: "1day",
        universe: ["SPY", "QQQ", "TLT", "GLD"],
        params: #{
            trend_window: 120,
            vol_window: 20,
            vix_threshold: 25.0,
            rebal_days: 5
        }
    }
}

fn generate_signals(bars, params) {
    let tw = params["trend_window"];
    let vw = params["vol_window"];
    let vix_cut = params["vix_threshold"];
    let rd = params["rebal_days"];

    let spy_c = bars["SPY"]["close"];
    let risk_on = if bars["_macro"].contains("VIXCLS") {
        bars["_macro"]["VIXCLS"].fillna(20.0).lt_val(vix_cut)
    } else {
        let ann_vol = spy_c.ewm_vol(vw).fillna(0.01) * 15.8745 * 100.0;
        ann_vol.lt_val(vix_cut)
    };
    let uptrend = spy_c.gt(spy_c.sma(tw));
    let bull = risk_on * uptrend;
    let bear = ones(bars["_len"]) - bull;

    let out = #{
        "SPY": bull * 0.5,
        "QQQ": bull * 0.5,
        "TLT": bear * 0.5,
        "GLD": bear * 0.5
    };
    rebalance_every(normalize_gross(out, 1.0), rd)
}"#
            },
            {
                "id": "congress_event_flow",
                "name": "Congress Disclosure Flow (Event-Driven)",
                "description": "Strict available_at-gated event strategy: goes long liquid equities with recent congressional purchases and hedges with SPY.",
                "code": r#"fn metadata() {
    #{
        frequency: "1day",
        universe: ["SPY", "AAPL", "MSFT", "NVDA", "AMZN", "GOOGL", "META", "JPM", "XOM", "UNH"],
        extra: ["congress_trades"],
        params: #{
            event_window: 60,
            rebal_days: 5
        }
    }
}

fn generate_signals(bars, params) {
    let ew = params["event_window"];
    let rd = params["rebal_days"];
    let signals = #{};
    for sym in bars["_symbols"] {
        if sym == "SPY" {
            signals[sym] = zeros(bars["_len"]);
        } else {
            let buys = event_count(bars, "congress_trades", sym, "purchase", ew);
            signals[sym] = buys.gt_val(0.0);
        }
    }
    let long_book = equal_weight_long(signals);
    let out = #{};
    let total_long = zeros(bars["_len"]);
    for sym in bars["_symbols"] {
        if sym != "SPY" {
            let w = long_book[sym] * 0.5;
            out[sym] = w;
            total_long = total_long + w;
        }
    }
    out["SPY"] = total_long.neg();
    rebalance_every(normalize_gross(out, 1.0), rd)
}"#
            }
        ]
    }))
}

pub async fn run_playground(
    State(state): State<AppState>,
    Json(req): Json<PlaygroundRunRequest>,
) -> ApiResult<Json<Value>> {
    let code = req.code.trim().to_string();
    if code.is_empty() {
        return Err(api_err(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Strategy code cannot be empty",
        ));
    }

    let _permit = state.run_slots.clone().try_acquire_owned().map_err(|_| {
        api_err(
            StatusCode::TOO_MANY_REQUESTS,
            "Arena is busy with other runs. Please retry in a second.",
        )
    })?;

    let data_dir = state.config.data_dir.clone();
    let store = state.store.clone();

    let result = tokio::task::spawn_blocking(move || -> Result<Value, (StatusCode, String)> {
        let started = Instant::now();
        let (def, _) = parse_strategy(&code, None)
            .map_err(|e| (StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))?;

        let is_bars = load_bars(&data_dir, def.frequency, &def.universe, Split::Is, false)
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
        let oos_bars = load_bars(&data_dir, def.frequency, &def.universe, Split::Oos, false)
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;

        let oos_max_dec = oos_bars
            .union_index()
            .ok()
            .and_then(|idx| decision_times(&idx, def.frequency).last().copied())
            .unwrap_or(i64::MAX);

        let macro_map = load_macro_map(&data_dir, oos_max_dec);
        let mut extra_events = Vec::new();
        for name in &def.extra {
            let ds = load_event_dataset(&data_dir, name, oos_max_dec).map_err(|e| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("Event dataset {name:?} unavailable: {e}"),
                )
            })?;
            extra_events.push(ds);
        }

        // Pre-validate determinism & IS activity
        let is_weights = run_strategy_with_data(&code, &is_bars, None, &extra_events, &macro_map)
            .map_err(|e| (StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))?;
        check_is_activity(&is_weights)
            .map_err(|e| (StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))?;

        let runner = RhaiStrategyRunner {
            source: code.clone(),
            extra_events,
            macro_map,
        };
        let mut report = evaluate(
            &runner,
            &def.params,
            def.frequency,
            &is_bars,
            &oos_bars,
            |_, _| {},
        )
        .map_err(|e| (StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))?;

        // Score Eval 5 against live global trial cohort (plus this candidate ephemerally)
        let (mut ids, mut sharpes) = store.trial_cohort().unwrap_or_default();
        ids.push("playground_ephemeral".to_string());
        sharpes.push(report.oos_daily_sharpe);
        report = report.with_deflated(&sharpes, Some(&ids));

        let status = report.status();
        let evals_passed = report.evals_passed();
        let gross_diag = finalize_for_status(Some(report.gross_diagnostics.clone()), &status);
        let benchmark_spy =
            compute_spy_benchmark(&data_dir, &report.equity.dates, &report.equity.is_end);
        let excess_oos_sharpe =
            compute_excess_oos_sharpe(&data_dir, &report.oos_daily_dates, &report.oos_daily_returns);

        let evals_json: Vec<Value> = report
            .results
            .values()
            .map(|ev| {
                json!({
                    "n": ev.number,
                    "name": ev.name,
                    "passed": ev.passed,
                    "metrics": ev.metrics,
                })
            })
            .collect();

        Ok(json!({
            "elapsed_ms": started.elapsed().as_secs_f64() * 1000.0,
            "frequency": def.frequency,
            "universe": def.universe,
            "extra": def.extra,
            "params": Value::Object(params_to_json(&def.params)),
            "status": status,
            "evals_passed": evals_passed,
            "verified_sharpe": report.verified_sharpe,
            "excess_oos_sharpe": excess_oos_sharpe,
            "break_even_bps": report.break_even_bps,
            "evals": evals_json,
            "equity": report.equity,
            "benchmark_spy": benchmark_spy,
            "yearly_breakdown": report.yearly_breakdown,
            "cost_sharpes": report.cost_sharpes,
            "gross_diagnostics": gross_diag,
            "activity": {
                "IS": report.is_activity,
                "OOS": report.oos_activity,
            },
            "limitations": report.limitations,
        }))
    })
    .await
    .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, format!("Task panic: {e}")))?
    .map_err(|(code, msg)| api_err(code, msg))?;

    Ok(Json(result))
}
