//! Separate 0-bps gross sensitivity & decay diagnostics.
//!
//! Never enters authoritative status, evals_passed, trial selection, or VERIFIED eligibility.

use serde::{Deserialize, Serialize};

use crate::evals::decay::decay_eval_at_cost;
use crate::evals::sensitivity::{build_sensitivity_result, JitterObservation};
use crate::evals::EvalResult;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GrossDiagnostics {
    pub schema_version: String,
    pub state: String,
    pub cost_bps: i64,
    pub eval_3: Option<EvalResult>,
    pub eval_4: Option<EvalResult>,
    pub label: Option<String>,
    pub reason: Option<String>,
}

pub fn pending_diagnostics() -> GrossDiagnostics {
    GrossDiagnostics {
        schema_version: "1.0.0".to_string(),
        state: "pending".to_string(),
        cost_bps: 0,
        eval_3: None,
        eval_4: None,
        label: None,
        reason: None,
    }
}

pub fn unavailable_diagnostics(reason: &str) -> GrossDiagnostics {
    GrossDiagnostics {
        state: "unavailable".to_string(),
        reason: Some(reason.to_string()),
        ..pending_diagnostics()
    }
}

pub fn compute_gross_diagnostics(
    is_gross_sharpe: Option<f64>,
    is_gross_daily: &[f64],
    oos_gross_daily: &[f64],
    observations: &[JitterObservation],
    not_jittered: &[String],
) -> GrossDiagnostics {
    let eval_3 = build_sensitivity_result(is_gross_sharpe, observations, not_jittered, 0.0);
    let eval_4 = decay_eval_at_cost(is_gross_daily, oos_gross_daily, 0.0);
    GrossDiagnostics {
        schema_version: "1.0.0".to_string(),
        state: "complete".to_string(),
        cost_bps: 0,
        eval_3: Some(eval_3),
        eval_4: Some(eval_4),
        label: None,
        reason: None,
    }
}

pub fn finalize_for_status(diag: Option<GrossDiagnostics>, status: &str) -> GrossDiagnostics {
    if status == "RUNNING" {
        return pending_diagnostics();
    }
    let mut result = diag.unwrap_or_else(|| {
        unavailable_diagnostics(
            "Valid strategy targets and required data were not retained for diagnostics.",
        )
    });
    if result.state == "pending" {
        result = unavailable_diagnostics(
            "Valid strategy targets and required data were not available for diagnostics.",
        );
    }
    let failed = status.starts_with("FAILED_EVAL_")
        || matches!(
            status,
            "BUG_UNRESOLVED" | "INACTIVE" | "BLOCKED_DATA" | "INSUFFICIENT_SAMPLE"
        );
    let signal = result.state == "complete"
        && result.eval_3.as_ref().map(|e| e.passed).unwrap_or(false)
        && result.eval_4.as_ref().map(|e| e.passed).unwrap_or(false);
    result.label = if failed {
        Some(if signal {
            "signal before costs".to_string()
        } else {
            "no signal before costs".to_string()
        })
    } else {
        None
    };
    result
}
