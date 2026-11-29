//! Read-only eval schema & default profile endpoints, displaying the actual Rust eval source code.

use axum::extract::Path;
use axum::http::StatusCode;
use axum::Json;
use serde_json::{json, Value};

use crate::api::state::{api_err, ApiResult};
use crate::config::*;

fn knob(key: &str, label: &str, default: f64, meaning: &str) -> Value {
    json!({
        "key": key,
        "label": label,
        "default": default,
        "min": default,
        "max": default,
        "locked": true,
        "tooltip": {
            "what_it_is": meaning,
            "if_raised": "Would change the experiment and require a fresh run.",
            "if_lowered": "Would change the experiment and require a fresh run.",
        }
    })
}

fn check(
    key: &str,
    label: &str,
    default: f64,
    meaning: &str,
    metric: &str,
    op: &str,
    relative_to: Option<&str>,
) -> Value {
    let lower_bound = op == ">=" || op == ">";
    json!({
        "key": key,
        "label": label,
        "default": default,
        "min": default,
        "max": default,
        "locked": true,
        "metric": metric,
        "op": op,
        "relative_to": relative_to,
        "tooltip": {
            "what_it_is": meaning,
            "if_raised": if lower_bound { "Would make the check stricter." } else { "Would allow a larger value before failure." },
            "if_lowered": if lower_bound { "Would make the check easier." } else { "Would tighten the allowed value." },
        }
    })
}

pub async fn get_schema() -> Json<Value> {
    let cost = knob(
        "BASE_COST_BPS",
        "Trading cost, round trip",
        BASE_COST_BPS,
        "Basis points charged per round trip.",
    );

    Json(json!({
        "readonly": true,
        "constants": {
            "BASE_COST_BPS": BASE_COST_BPS,
            "LOOKAHEAD_CUT_FRACTIONS": LOOKAHEAD_CUT_FRACTIONS,
            "LOOKAHEAD_TOLERANCE": LOOKAHEAD_TOLERANCE,
            "FRICTION_BPS_GRID": FRICTION_BPS_GRID,
            "FRICTION_MIN_SHARPE": FRICTION_MIN_SHARPE,
            "SENSITIVITY_JITTERS": SENSITIVITY_JITTERS,
            "SENSITIVITY_MAX_PARAMS": SENSITIVITY_MAX_PARAMS,
            "SENSITIVITY_MIN_RATIO": SENSITIVITY_MIN_RATIO,
            "DECAY_MIN_RATIO": DECAY_MIN_RATIO,
            "CONCENTRATION_WINDOW_DAYS": CONCENTRATION_WINDOW_DAYS,
            "CONCENTRATION_MAX_SHARE": CONCENTRATION_MAX_SHARE,
            "DSR_MIN": DSR_MIN,
            "DSR_MIN_TRIALS": DSR_MIN_TRIALS,
        },
        "notes": [
            "Read-only view of the deterministic Rust harness. No LLM or user input can weaken or alter verdicts.",
            "Every strategy executes in a sandboxed Rhai runtime with zero network or filesystem access.",
        ],
        "evals": [
            {
                "n": 1,
                "name": "Lookahead",
                "data_scope": "IS",
                "question": "Does the strategy use only information available at the time?",
                "settings": [],
                "checks": [check("LOOKAHEAD_TOLERANCE", "Maximum weight difference", LOOKAHEAD_TOLERANCE, "Allowed difference when future bars are removed.", "max_abs_weight_difference", "<=", None)],
                "notes": ["Cut points: 30%, 45%, 60%, 75%, 90% of in-sample timestamps."],
                "source_file": "arena/src/evals/lookahead.rs",
                "source_code": include_str!("../evals/lookahead.rs"),
            },
            {
                "n": 2,
                "name": "Friction",
                "data_scope": "IS",
                "question": "Does it still perform after trading costs?",
                "settings": [cost.clone()],
                "checks": [check("FRICTION_MIN_SHARPE", "Minimum net Sharpe", FRICTION_MIN_SHARPE, "Annualized net Sharpe required at the base trading cost.", "net_sharpe_at_base_cost", ">=", None)],
                "notes": ["Cost grid: 0, 2, 5, 10 bps round trip.", "Break-even bps is where Sharpe crosses 0.5, not zero PnL."],
                "source_file": "arena/src/evals/friction.rs",
                "source_code": include_str!("../evals/friction.rs"),
            },
            {
                "n": 3,
                "name": "Sensitivity",
                "data_scope": "IS",
                "question": "Does the result survive small parameter changes?",
                "settings": [cost.clone(), knob("SENSITIVITY_MAX_PARAMS", "Maximum parameters tested", SENSITIVITY_MAX_PARAMS as f64, "First numeric parameters in recorded order.")],
                "checks": [
                    check("SENSITIVITY_MIN_RATIO", "Minimum robustness ratio", SENSITIVITY_MIN_RATIO, "Worst perturbed Sharpe divided by base Sharpe.", "worst_ratio", ">=", None),
                    check("BASE_SHARPE_POSITIVE", "Positive base Sharpe", 0.0, "An undefined or nonpositive baseline cannot pass.", "base_sharpe", ">", None),
                ],
                "notes": ["Parameter changes: -20%, -10%, +10%, +20%."],
                "source_file": "arena/src/evals/sensitivity.rs",
                "source_code": include_str!("../evals/sensitivity.rs"),
            },
            {
                "n": 4,
                "name": "Decay",
                "data_scope": "IS and OOS",
                "question": "Does it survive later data without depending on one brief profit spike?",
                "settings": [cost.clone(), knob("CONCENTRATION_WINDOW_DAYS", "Profit concentration window", CONCENTRATION_WINDOW_DAYS as f64, "Number of trading days in each rolling concentration window.")],
                "checks": [
                    check("IS_SHARPE_POSITIVE", "Positive IS Sharpe", 0.0, "In-sample Sharpe must be strictly above zero.", "is_sharpe", ">", None),
                    check("DECAY_MIN_RATIO", "OOS Sharpe relative to IS", DECAY_MIN_RATIO, "OOS Sharpe must be at least 0.5x IS Sharpe.", "oos_sharpe", ">=", Some("is_sharpe")),
                    check("OOS_SHARPE_POSITIVE", "Positive OOS Sharpe", 0.0, "OOS Sharpe must be strictly above zero.", "oos_sharpe", ">", None),
                    check("CONCENTRATION_MAX_SHARE", "Maximum IS window share", CONCENTRATION_MAX_SHARE, "Largest 5-day share of total IS PnL.", "is_max_window_share", "<=", None),
                    check("CONCENTRATION_MAX_SHARE", "Maximum OOS window share", CONCENTRATION_MAX_SHARE, "Largest 5-day share of total OOS PnL.", "oos_max_window_share", "<=", None),
                ],
                "notes": ["Both periods must have positive total PnL and positive Sharpe."],
                "source_file": "arena/src/evals/decay.rs",
                "source_code": include_str!("../evals/decay.rs"),
            },
            {
                "n": 5,
                "name": "Deflated Sharpe",
                "data_scope": "OOS",
                "question": "Is the result still credible after accounting for multiple attempts?",
                "settings": [cost, knob("DSR_MIN_TRIALS", "Minimum trial count", DSR_MIN_TRIALS as f64, "Floor on the global trial count used in DSR.")],
                "checks": [check("DSR_MIN", "Minimum deflated Sharpe probability", DSR_MIN, "Bailey & López de Prado probability after trials and non-normality.", "dsr", ">=", None)],
                "notes": ["Counts all non-void, non-control variants that reached Eval 2 across all retained runs."],
                "source_file": "arena/src/evals/deflated.rs",
                "source_code": include_str!("../evals/deflated.rs"),
            },
        ]
    }))
}

pub async fn get_profile(Path(name): Path<String>) -> ApiResult<Json<Value>> {
    if name != "default" {
        return Err(api_err(StatusCode::NOT_FOUND, "Profile not found"));
    }
    Ok(Json(json!({
        "name": "default",
        "editable": false,
        "stale": false,
        "values": {
            "BASE_COST_BPS": BASE_COST_BPS,
            "LOOKAHEAD_TOLERANCE": LOOKAHEAD_TOLERANCE,
            "FRICTION_MIN_SHARPE": FRICTION_MIN_SHARPE,
            "SENSITIVITY_MAX_PARAMS": SENSITIVITY_MAX_PARAMS,
            "SENSITIVITY_MIN_RATIO": SENSITIVITY_MIN_RATIO,
            "DECAY_MIN_RATIO": DECAY_MIN_RATIO,
            "CONCENTRATION_WINDOW_DAYS": CONCENTRATION_WINDOW_DAYS,
            "CONCENTRATION_MAX_SHARE": CONCENTRATION_MAX_SHARE,
            "DSR_MIN": DSR_MIN,
            "DSR_MIN_TRIALS": DSR_MIN_TRIALS,
        }
    })))
}
