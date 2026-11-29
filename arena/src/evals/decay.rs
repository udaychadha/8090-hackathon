//! Eval 4 — Decay. Out-of-sample Sharpe against in-sample, plus 5-day PnL concentration.
//!
//! Includes owner-sanctioned `2026-11-14-eval45-global-v2` positivity guards.

use serde_json::json;

use crate::config::{
    BASE_COST_BPS, CONCENTRATION_MAX_SHARE, CONCENTRATION_WINDOW_DAYS, DECAY_MIN_RATIO,
};
use crate::engine::annualised_sharpe;
use crate::evals::EvalResult;

/// Largest share of total PnL (sum of daily returns) held by `window` consecutive days.
/// Returns `None` when total PnL <= 0 (share undefined, fails concentration check).
pub fn max_window_share(daily: &[f64], window: usize) -> Option<f64> {
    let total: f64 = daily.iter().sum();
    if !total.is_finite() || total <= 0.0 {
        return None;
    }
    if daily.len() <= window {
        return Some(1.0);
    }
    let mut best = f64::NEG_INFINITY;
    let mut rolling = daily[..window].iter().sum::<f64>();
    if rolling > best {
        best = rolling;
    }
    for i in window..daily.len() {
        rolling += daily[i] - daily[i - window];
        if rolling > best {
            best = rolling;
        }
    }
    Some(best / total)
}

pub fn decay_eval_at_cost(is_daily: &[f64], oos_daily: &[f64], cost_bps: f64) -> EvalResult {
    let is_sharpe = annualised_sharpe(is_daily);
    let oos_sharpe = annualised_sharpe(oos_daily);
    let is_total_pnl: f64 = is_daily.iter().sum();
    let oos_total_pnl: f64 = oos_daily.iter().sum();
    let is_share = max_window_share(is_daily, CONCENTRATION_WINDOW_DAYS);
    let oos_share = max_window_share(oos_daily, CONCENTRATION_WINDOW_DAYS);

    let sharpe_ok = match (is_sharpe, oos_sharpe) {
        (Some(is_s), Some(oos_s)) => {
            is_s.is_finite()
                && oos_s.is_finite()
                && is_s > 0.0
                && oos_s > 0.0
                && oos_s >= DECAY_MIN_RATIO * is_s
        }
        _ => false,
    };

    let is_conc_ok = is_total_pnl > 0.0
        && is_share
            .map(|s| s.is_finite() && s <= CONCENTRATION_MAX_SHARE)
            .unwrap_or(false);
    let oos_conc_ok = oos_total_pnl > 0.0
        && oos_share
            .map(|s| s.is_finite() && s <= CONCENTRATION_MAX_SHARE)
            .unwrap_or(false);
    let concentration_ok = is_conc_ok && oos_conc_ok;

    let ratio = match (is_sharpe, oos_sharpe) {
        (Some(is_s), Some(oos_s)) if is_s.is_finite() && is_s > 0.0 && oos_s.is_finite() => {
            Some(oos_s / is_s)
        }
        _ => None,
    };

    EvalResult {
        number: 4,
        name: "decay".to_string(),
        passed: sharpe_ok && concentration_ok,
        metrics: json!({
            "is_sharpe": is_sharpe,
            "oos_sharpe": oos_sharpe,
            "is_total_pnl": is_total_pnl,
            "oos_total_pnl": oos_total_pnl,
            "is_max_window_share": is_share,
            "oos_max_window_share": oos_share,
            "is_days": is_daily.len(),
            "oos_days": oos_daily.len(),
            "cost_bps": cost_bps,
            "oos_to_is_ratio": ratio,
            "min_ratio": DECAY_MIN_RATIO,
            "sharpe_ok": sharpe_ok,
            "window_days": CONCENTRATION_WINDOW_DAYS,
            "max_share": CONCENTRATION_MAX_SHARE,
            "concentration_ok": concentration_ok,
        }),
    }
}

pub fn decay_eval(is_daily: &[f64], oos_daily: &[f64]) -> EvalResult {
    decay_eval_at_cost(is_daily, oos_daily, BASE_COST_BPS)
}
