//! Eval 2 — Friction. Net Sharpe across a cost grid, in sample.

use serde_json::{json, Map, Value};

use crate::config::{BASE_COST_BPS, FRICTION_BPS_GRID, FRICTION_MIN_SHARPE};
use crate::data::{BarsMap, Frequency};
use crate::engine::{backtest, BacktestError, WeightMatrix};
use crate::evals::EvalResult;

pub fn format_bps(bps: f64) -> String {
    if (bps - bps.round()).abs() < 1e-12 {
        format!("{}", bps.round() as i64)
    } else {
        format!("{bps}")
    }
}

/// Linear interpolation of the cost where Sharpe crosses `threshold`.
pub fn break_even_bps(grid: &[(f64, Option<f64>)], threshold: f64) -> (Option<f64>, String) {
    if grid.iter().any(|(_, v)| v.is_none()) {
        return (None, "sharpe undefined".to_string());
    }
    let vals: Vec<(f64, f64)> = grid.iter().map(|&(b, v)| (b, v.unwrap())).collect();
    if vals[0].1 < threshold {
        return (
            None,
            format!("below {threshold} at {} bps", format_bps(vals[0].0)),
        );
    }
    for pair in vals.windows(2) {
        let (left, high) = pair[0];
        let (right, low) = pair[1];
        if high >= threshold && threshold > low {
            let bps = left + (high - threshold) / (high - low) * (right - left);
            return (Some(bps), "interpolated".to_string());
        }
    }
    (
        None,
        format!(
            "above {threshold} through {} bps",
            format_bps(vals.last().unwrap().0)
        ),
    )
}

pub fn friction_eval(
    bars: &BarsMap,
    weights: &WeightMatrix,
    frequency: Frequency,
) -> Result<(EvalResult, Vec<(f64, Option<f64>)>), BacktestError> {
    let mut grid = Vec::with_capacity(FRICTION_BPS_GRID.len());
    let mut base_metrics = None;

    for &bps in &FRICTION_BPS_GRID {
        let res = backtest(bars, weights, frequency, bps)?;
        if (bps - BASE_COST_BPS).abs() < 1e-12 {
            base_metrics = Some(res.metrics.clone());
        }
        grid.push((bps, res.metrics.sharpe));
    }

    let base = base_metrics.expect("BASE_COST_BPS must be in FRICTION_BPS_GRID");
    let at_base = base.sharpe;
    let passed = at_base.map(|s| s >= FRICTION_MIN_SHARPE).unwrap_or(false);
    let (be_bps, be_note) = break_even_bps(&grid, FRICTION_MIN_SHARPE);

    let mut sharpe_by_bps = Map::new();
    for &(bps, sh) in &grid {
        sharpe_by_bps.insert(
            format_bps(bps),
            sh.map(Value::from).unwrap_or(Value::Null),
        );
    }

    let result = EvalResult {
        number: 2,
        name: "friction".to_string(),
        passed,
        metrics: json!({
            "sharpe_by_bps": sharpe_by_bps,
            "min_sharpe": FRICTION_MIN_SHARPE,
            "pass_bps": BASE_COST_BPS,
            "break_even_bps": be_bps,
            "break_even_note": be_note,
            "annualized_return": base.annualized_return,
            "max_drawdown": base.max_drawdown,
            "average_daily_turnover": base.average_daily_turnover,
            "trading_days": base.trading_days,
        }),
    };
    Ok((result, grid))
}
