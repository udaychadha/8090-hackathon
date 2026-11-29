//! Deterministic close-to-close backtest accounting.
//!
//! Exact Rust equivalent of `factory/engine.py`:
//! - Strictly 1-bar execution lag (starts flat, no terminal liquidation charge)
//! - Missing close-to-close price with nonzero held exposure is an error (never forward-filled)
//! - Round-trip cost = `turnover * (round_trip_bps / 2) / 10_000`
//! - Daily compounding grouped by `America/New_York` trading date (no invented weekend zeros)

use std::collections::BTreeMap;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::STD_FLOOR;
use crate::data::{ns_to_ny_date, ns_to_rfc3339, BarsMap, DataError, Frequency};

pub const GROSS_EXPOSURE_TOL: f64 = 1e-6;

#[derive(Debug, Error)]
pub enum BacktestError {
    #[error("Backtest error: {0}")]
    Accounting(String),
    #[error("Contract violation: {0}")]
    Contract(String),
    #[error("Data error: {0}")]
    Data(#[from] DataError),
}

/// Row-major target weight matrix aligned to a union bar timestamp clock.
#[derive(Debug, Clone)]
pub struct WeightMatrix {
    pub timestamps: Vec<i64>,
    pub symbols: Vec<String>,
    /// Length = `timestamps.len() * symbols.len()`, indexed as `row * n_cols + col`.
    pub values: Vec<f64>,
}

impl WeightMatrix {
    pub fn new(timestamps: Vec<i64>, symbols: Vec<String>, values: Vec<f64>) -> Result<Self, BacktestError> {
        let expected = timestamps.len() * symbols.len();
        if values.len() != expected {
            return Err(BacktestError::Contract(format!(
                "Weight matrix shape mismatch: expected {expected} cells, got {}",
                values.len()
            )));
        }
        Ok(Self {
            timestamps,
            symbols,
            values,
        })
    }

    #[inline]
    pub fn n_rows(&self) -> usize {
        self.timestamps.len()
    }

    #[inline]
    pub fn n_cols(&self) -> usize {
        self.symbols.len()
    }

    #[inline]
    pub fn get(&self, row: usize, col: usize) -> f64 {
        self.values[row * self.symbols.len() + col]
    }

    /// Slice strictly after `after_ns` (used to extract OOS weights from IS+OOS warmup run).
    pub fn slice_after(&self, after_ns: i64) -> Self {
        let start = self.timestamps.partition_point(|&ts| ts <= after_ns);
        let n_cols = self.symbols.len();
        Self {
            timestamps: self.timestamps[start..].to_vec(),
            symbols: self.symbols.clone(),
            values: self.values[start * n_cols..].to_vec(),
        }
    }
}

pub fn validate_weights(
    weights: &WeightMatrix,
    expected_ts: &[i64],
    expected_symbols: &[String],
) -> Result<(), BacktestError> {
    if weights.symbols != expected_symbols {
        return Err(BacktestError::Contract(format!(
            "Weight columns {:?} do not match universe {:?}",
            weights.symbols, expected_symbols
        )));
    }
    if weights.timestamps != expected_ts {
        return Err(BacktestError::Contract(format!(
            "Weight timestamps (len {}) do not match bar clock (len {})",
            weights.timestamps.len(),
            expected_ts.len()
        )));
    }
    let n_cols = weights.n_cols();
    for row in 0..weights.n_rows() {
        let mut gross = 0.0_f64;
        for col in 0..n_cols {
            let w = weights.get(row, col);
            if !w.is_finite() {
                return Err(BacktestError::Contract(format!(
                    "Non-finite weight for {} at {}",
                    weights.symbols[col],
                    ns_to_rfc3339(weights.timestamps[row])
                )));
            }
            if !(-1.0 - GROSS_EXPOSURE_TOL..=1.0 + GROSS_EXPOSURE_TOL).contains(&w) {
                return Err(BacktestError::Contract(format!(
                    "Weight {w:.4} outside [-1, 1] for {} at {}",
                    weights.symbols[col],
                    ns_to_rfc3339(weights.timestamps[row])
                )));
            }
            gross += w.abs();
        }
        if gross > 1.0 + GROSS_EXPOSURE_TOL {
            return Err(BacktestError::Contract(format!(
                "Gross exposure {gross:.6} exceeds 1.0 at {}",
                ns_to_rfc3339(weights.timestamps[row])
            )));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Metrics {
    pub sharpe: Option<f64>,
    pub annualized_return: Option<f64>,
    pub max_drawdown: f64,
    pub average_daily_turnover: f64,
    pub trading_days: usize,
    pub total_return: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivitySummary {
    pub days_traded: usize,
    pub total_days: usize,
    pub active_fraction: f64,
    pub average_gross_exposure: f64,
    pub max_gross_exposure: f64,
    pub nonzero_weight_bars: usize,
    pub total_bars: usize,
}

#[derive(Debug, Clone)]
pub struct BacktestResult {
    pub daily_dates: Vec<NaiveDate>,
    pub daily_gross_returns: Vec<f64>,
    pub daily_returns: Vec<f64>,
    pub daily_turnover: Vec<f64>,
    pub daily_gross_equity: Vec<f64>,
    pub equity: Vec<f64>,
    pub metrics: Metrics,
    pub activity: ActivitySummary,
    pub round_trip_bps: f64,
    pub limitations: Vec<String>,
}

/// Sample standard deviation with `ddof = 1` (matches pandas `.std(ddof=1)`).
pub fn sample_std(values: &[f64]) -> f64 {
    let n = values.len();
    if n < 2 {
        return 0.0;
    }
    let mean = values.iter().sum::<f64>() / (n as f64);
    let var = values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / ((n - 1) as f64);
    var.sqrt()
}

/// Per-day (non-annualised) Sharpe; `None` when undefined or std <= `STD_FLOOR`.
pub fn daily_sharpe(daily: &[f64]) -> Option<f64> {
    if daily.len() < 2 {
        return None;
    }
    let mean = daily.iter().sum::<f64>() / (daily.len() as f64);
    let std = sample_std(daily);
    if std > STD_FLOOR {
        Some(mean / std)
    } else {
        None
    }
}

/// Annualised Sharpe: `daily_sharpe * sqrt(252)`.
pub fn annualised_sharpe(daily: &[f64]) -> Option<f64> {
    daily_sharpe(daily).map(|s| s * 252.0_f64.sqrt())
}

pub fn performance_metrics(
    daily: &[f64],
    daily_turnover: &[f64],
    bar_equity: Option<&[f64]>,
) -> Result<Metrics, BacktestError> {
    if daily.is_empty() || daily.iter().any(|&r| !r.is_finite() || r < -1.0) {
        return Err(BacktestError::Accounting(
            "Need nonempty, finite daily returns bounded below by -100%".to_string(),
        ));
    }
    let count = daily.len();
    let sharpe = annualised_sharpe(daily);

    let mut equity = Vec::with_capacity(count);
    let mut eq = 1.0_f64;
    for &r in daily {
        eq *= 1.0 + r;
        equity.push(eq);
    }
    let total_return = *equity.last().unwrap() - 1.0;

    let annualized_return = if daily.iter().any(|&r| r == -1.0) {
        Some(-1.0)
    } else {
        let log_sum: f64 = daily.iter().map(|&r| r.ln_1p()).sum();
        let exponent = log_sum * 252.0 / (count as f64);
        if exponent < f64::MAX.ln() {
            Some(exponent.exp_m1())
        } else {
            None
        }
    };

    let dd_series = bar_equity.unwrap_or(&equity);
    if dd_series.iter().any(|v| !v.is_finite()) {
        return Err(BacktestError::Accounting(
            "Compounded equity overflowed".to_string(),
        ));
    }
    let mut high_water = 1.0_f64;
    let mut max_drawdown = 0.0_f64;
    for &v in dd_series {
        if v > high_water {
            high_water = v;
        }
        let dd = v / high_water - 1.0;
        if dd < max_drawdown {
            max_drawdown = dd;
        }
    }
    let avg_turnover = if daily_turnover.is_empty() {
        0.0
    } else {
        daily_turnover.iter().sum::<f64>() / (daily_turnover.len() as f64)
    };

    Ok(Metrics {
        sharpe,
        annualized_return,
        max_drawdown,
        average_daily_turnover: avg_turnover,
        trading_days: count,
        total_return,
    })
}

pub fn backtest(
    bars: &BarsMap,
    target: &WeightMatrix,
    frequency: Frequency,
    round_trip_bps: f64,
) -> Result<BacktestResult, BacktestError> {
    if !round_trip_bps.is_finite() || round_trip_bps < 0.0 {
        return Err(BacktestError::Accounting(
            "Round-trip cost must be finite and nonnegative".to_string(),
        ));
    }
    let index = bars.validate()?;
    validate_weights(target, &index, &bars.symbols)?;

    let n_rows = index.len();
    let n_cols = bars.symbols.len();

    // Build close[col][row] aligned to union index.
    let closes: Vec<Vec<f64>> = bars
        .symbols
        .iter()
        .map(|sym| bars.frames[sym].reindex_close(&index))
        .collect();

    let mut gross_bar = vec![0.0_f64; n_rows];
    let mut turnover_bar = vec![0.0_f64; n_rows];
    let mut net_bar = vec![0.0_f64; n_rows];
    let mut bar_equity = Vec::with_capacity(n_rows);
    let mut running_eq = 1.0_f64;

    let cost_factor = (round_trip_bps / 2.0) / 10_000.0;
    let mut prev_exec = vec![0.0_f64; n_cols];
    let mut nonzero_weight_bars = 0usize;
    let mut sum_gross_exp = 0.0_f64;
    let mut max_gross_exp = 0.0_f64;

    // Group by NY date while iterating.
    let mut daily_map: BTreeMap<NaiveDate, (f64, f64, f64, bool)> = BTreeMap::new();

    for t in 0..n_rows {
        let mut bar_gross_ret = 0.0_f64;
        let mut bar_to = 0.0_f64;
        let mut bar_exp = 0.0_f64;

        for c in 0..n_cols {
            let exec_w = if t == 0 { 0.0 } else { target.get(t - 1, c) };
            bar_exp += exec_w.abs();
            bar_to += (exec_w - prev_exec[c]).abs();
            prev_exec[c] = exec_w;

            let ret = if t == 0 {
                f64::NAN
            } else {
                let prev_c = closes[c][t - 1];
                let curr_c = closes[c][t];
                if prev_c.is_finite() && curr_c.is_finite() {
                    curr_c / prev_c - 1.0
                } else {
                    f64::NAN
                }
            };

            if ret.is_nan() {
                if exec_w != 0.0 {
                    return Err(BacktestError::Accounting(format!(
                        "Missing close-to-close price for held exposure at {}, {}; repair data before evaluating",
                        ns_to_rfc3339(index[t]),
                        bars.symbols[c]
                    )));
                }
            } else {
                bar_gross_ret += exec_w * ret;
            }
        }

        if bar_exp > 1e-12 {
            nonzero_weight_bars += 1;
        }
        sum_gross_exp += bar_exp;
        if bar_exp > max_gross_exp {
            max_gross_exp = bar_exp;
        }

        let cost = bar_to * cost_factor;
        let net = bar_gross_ret - cost;
        if !net.is_finite() || net < -1.0 {
            return Err(BacktestError::Accounting(
                "A bar lost more than all capital or produced non-finite PnL".to_string(),
            ));
        }
        gross_bar[t] = bar_gross_ret;
        turnover_bar[t] = bar_to;
        net_bar[t] = net;
        running_eq *= 1.0 + net;
        bar_equity.push(running_eq);

        let date = ns_to_ny_date(index[t]);
        let entry = daily_map.entry(date).or_insert((1.0, 1.0, 0.0, false));
        entry.0 *= 1.0 + bar_gross_ret;
        entry.1 *= 1.0 + net;
        entry.2 += bar_to;
        if bar_exp > 1e-12 {
            entry.3 = true;
        }
    }

    let n_days = daily_map.len();
    let mut daily_dates = Vec::with_capacity(n_days);
    let mut daily_gross_returns = Vec::with_capacity(n_days);
    let mut daily_returns = Vec::with_capacity(n_days);
    let mut daily_turnover = Vec::with_capacity(n_days);
    let mut daily_gross_equity = Vec::with_capacity(n_days);
    let mut equity = Vec::with_capacity(n_days);

    let mut g_eq = 1.0_f64;
    let mut n_eq = 1.0_f64;
    let mut days_traded = 0usize;

    for (date, (g_prod, n_prod, to, active)) in daily_map {
        let g_ret = g_prod - 1.0;
        let n_ret = n_prod - 1.0;
        g_eq *= 1.0 + g_ret;
        n_eq *= 1.0 + n_ret;
        if active {
            days_traded += 1;
        }
        daily_dates.push(date);
        daily_gross_returns.push(g_ret);
        daily_returns.push(n_ret);
        daily_turnover.push(to);
        daily_gross_equity.push(g_eq);
        equity.push(n_eq);
    }

    let metrics = performance_metrics(&daily_returns, &daily_turnover, Some(&bar_equity))?;
    let activity = ActivitySummary {
        days_traded,
        total_days: n_days,
        active_fraction: if n_days > 0 {
            days_traded as f64 / n_days as f64
        } else {
            0.0
        },
        average_gross_exposure: if n_rows > 0 {
            sum_gross_exp / n_rows as f64
        } else {
            0.0
        },
        max_gross_exposure: max_gross_exp,
        nonzero_weight_bars,
        total_bars: n_rows,
    };

    let limitations = frequency
        .limitation()
        .map(|s| vec![s.to_string()])
        .unwrap_or_default();

    Ok(BacktestResult {
        daily_dates,
        daily_gross_returns,
        daily_returns,
        daily_turnover,
        daily_gross_equity,
        equity,
        metrics,
        activity,
        round_trip_bps,
        limitations,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{BarFrame, Frequency};
    use std::collections::HashMap;

    fn sample_bars() -> BarsMap {
        // 6 daily sessions starting 2020-01-02 05:00 UTC
        let base: i64 = 1_577_941_200_000_000_000;
        let day: i64 = 86_400_000_000_000;
        let ts: Vec<i64> = (0..6).map(|i| base + i * day).collect();
        let close = vec![100.0, 102.0, 101.0, 105.0, 104.0, 108.0];
        let frame = BarFrame {
            timestamps: ts,
            open: close.clone(),
            high: close.iter().map(|v| v + 1.0).collect(),
            low: close.iter().map(|v| v - 1.0).collect(),
            close,
            volume: vec![1000.0; 6],
            is_filled: vec![false; 6],
        };
        let mut frames = HashMap::new();
        frames.insert("SPY".to_string(), frame);
        BarsMap::new(vec!["SPY".to_string()], frames, false)
    }

    #[test]
    fn buy_and_hold_lag_and_costs() {
        let bars = sample_bars();
        let idx = bars.union_index().unwrap();
        let weights = WeightMatrix::new(idx, vec!["SPY".to_string()], vec![1.0; 6]).unwrap();
        let res0 = backtest(&bars, &weights, Frequency::Day1, 0.0).unwrap();
        // Bar 0 has executed weight 0 (lag = 1), so bar 0 return is 0.
        // Bars 1..5 hold 1.0, compounding from 100 -> 108 => +8.0%.
        assert!((res0.metrics.total_return - 0.08).abs() < 1e-12);
        assert_eq!(res0.metrics.trading_days, 6);

        let res5 = backtest(&bars, &weights, Frequency::Day1, 5.0).unwrap();
        // One entry of size 1.0 costs 2.5 bps = 0.00025; net < gross.
        assert!(res5.metrics.total_return < res0.metrics.total_return);
    }

    #[test]
    fn rejects_excess_gross_exposure() {
        let bars = sample_bars();
        let idx = bars.union_index().unwrap();
        let weights = WeightMatrix::new(idx, vec!["SPY".to_string()], vec![1.5; 6]).unwrap();
        assert!(backtest(&bars, &weights, Frequency::Day1, 5.0).is_err());
    }
}
