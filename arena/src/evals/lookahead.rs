//! Eval 1 — Lookahead. Weights up to a chronological cut must not change when future bars are removed.

use serde_json::json;
use thiserror::Error;

use crate::config::{LOOKAHEAD_CUT_FRACTIONS, LOOKAHEAD_TOLERANCE};
use crate::data::{ns_to_rfc3339, BarsMap};
use crate::dsl::ParamsMap;
use crate::engine::WeightMatrix;
use crate::evals::{EvalResult, StrategyRunner};

#[derive(Debug, Error)]
pub enum LookaheadError {
    #[error("Lookahead bias: weight for {symbol} at {timestamp} is {full_value} with the full sample but {truncated_value} when data after the {cut_pct:.0}% cut is removed")]
    Bias {
        timestamp: String,
        symbol: String,
        cut_pct: f64,
        full_value: f64,
        truncated_value: f64,
    },
    #[error("Eval 1 error: {0}")]
    Eval(String),
}

fn first_difference(
    full: &WeightMatrix,
    truncated: &WeightMatrix,
    tolerance: f64,
) -> Option<(i64, String, f64, f64)> {
    let n_cols = truncated.n_cols();
    // Build fast index map into full timestamps (both are sorted; truncated is a prefix/subset).
    let mut full_row = 0usize;
    for r in 0..truncated.n_rows() {
        let ts = truncated.timestamps[r];
        while full_row < full.n_rows() && full.timestamps[full_row] < ts {
            full_row += 1;
        }
        if full_row >= full.n_rows() || full.timestamps[full_row] != ts {
            return Some((ts, truncated.symbols[0].clone(), f64::NAN, truncated.get(r, 0)));
        }
        for c in 0..n_cols {
            let a = full.get(full_row, c);
            let b = truncated.get(r, c);
            let both_nan = a.is_nan() && b.is_nan();
            let same = (a - b).abs() <= tolerance;
            if !(same || both_nan) {
                return Some((ts, truncated.symbols[c].clone(), a, b));
            }
        }
    }
    None
}

pub fn lookahead_eval(
    runner: &dyn StrategyRunner,
    bars: &BarsMap,
    params: Option<&ParamsMap>,
) -> Result<(EvalResult, WeightMatrix), LookaheadError> {
    let index = bars
        .union_index()
        .map_err(|e| LookaheadError::Eval(e.to_string()))?;
    let full = runner
        .run(bars, params)
        .map_err(|e| LookaheadError::Eval(e.to_string()))?;
    let mut cuts = Vec::with_capacity(LOOKAHEAD_CUT_FRACTIONS.len());

    for &fraction in &LOOKAHEAD_CUT_FRACTIONS {
        let count = ((index.len() as f64) * fraction) as usize;
        if count == 0 || count >= index.len() {
            return Err(LookaheadError::Eval(format!(
                "Sample too short for a {:.0}% lookahead cut",
                fraction * 100.0
            )));
        }
        let last = index[count - 1];
        let cut_bars = bars
            .truncate(last)
            .map_err(|e| LookaheadError::Eval(e.to_string()))?;
        let truncated = runner
            .run(&cut_bars, params)
            .map_err(|e| LookaheadError::Eval(e.to_string()))?;
        if let Some((ts, symbol, full_value, truncated_value)) =
            first_difference(&full, &truncated, LOOKAHEAD_TOLERANCE)
        {
            return Err(LookaheadError::Bias {
                timestamp: ns_to_rfc3339(ts),
                symbol,
                cut_pct: fraction * 100.0,
                full_value,
                truncated_value,
            });
        }
        cuts.push(json!({
            "fraction": fraction,
            "bars": count,
            "last_timestamp": ns_to_rfc3339(last),
        }));
    }

    let result = EvalResult {
        number: 1,
        name: "lookahead".to_string(),
        passed: true,
        metrics: json!({
            "tolerance": LOOKAHEAD_TOLERANCE,
            "cuts": cuts,
        }),
    };
    Ok((result, full))
}
