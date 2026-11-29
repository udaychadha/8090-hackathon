//! Five deterministic strategy evaluations and trusted harness runner.

pub mod decay;
pub mod deflated;
pub mod friction;
pub mod gross;
pub mod lookahead;
pub mod sensitivity;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;

use crate::config::{BASE_COST_BPS, FRICTION_BPS_GRID};
use crate::data::events::{load_macro_map, EventDataset};
use crate::data::{load_bars, ns_to_ny_date, BarsMap, Frequency, Split};
use crate::dsl::{run_strategy_with_data, DslError, ParamsMap};
use crate::engine::{
    annualised_sharpe, backtest, daily_sharpe, ActivitySummary, BacktestError, WeightMatrix,
};
use crate::evals::decay::decay_eval;
use crate::evals::deflated::deflated_eval;
use crate::evals::friction::{format_bps, friction_eval};
use crate::evals::gross::{compute_gross_diagnostics, GrossDiagnostics};
use crate::evals::lookahead::{lookahead_eval, LookaheadError};
use crate::evals::sensitivity::sensitivity_eval;

#[derive(Debug, Error)]
pub enum EvalError {
    #[error("{0}")]
    Lookahead(#[from] LookaheadError),
    #[error("{0}")]
    Backtest(#[from] BacktestError),
    #[error("{0}")]
    Dsl(#[from] DslError),
    #[error("Evaluation error: {0}")]
    Other(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalResult {
    pub number: u8,
    pub name: String,
    pub passed: bool,
    pub metrics: Value,
}

/// Strategy execution abstraction: bound to the Rhai sandbox in production.
pub trait StrategyRunner: Send + Sync {
    fn run(&self, bars: &BarsMap, params: Option<&ParamsMap>) -> Result<WeightMatrix, DslError>;
}

pub struct RhaiStrategyRunner {
    pub source: String,
    pub extra_events: Vec<EventDataset>,
    pub macro_map: BTreeMap<String, Vec<(i64, f64)>>,
}

impl RhaiStrategyRunner {
    pub fn new(source: String) -> Self {
        Self {
            source,
            extra_events: Vec::new(),
            macro_map: BTreeMap::new(),
        }
    }
}

impl StrategyRunner for RhaiStrategyRunner {
    fn run(&self, bars: &BarsMap, params: Option<&ParamsMap>) -> Result<WeightMatrix, DslError> {
        run_strategy_with_data(
            &self.source,
            bars,
            params,
            &self.extra_events,
            &self.macro_map,
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct YearlyStat {
    pub year: i32,
    pub trading_days: usize,
    pub total_return: f64,
    pub sharpe: Option<f64>,
    pub max_drawdown: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchmarkSummary {
    pub symbol: String,
    pub equity: Vec<f64>,
    pub is_sharpe: Option<f64>,
    pub oos_sharpe: Option<f64>,
    pub total_return: f64,
}

/// Group daily net returns by calendar year for regime-stability inspection.
pub fn compute_yearly_breakdown(dates: &[NaiveDate], daily_returns: &[f64]) -> Vec<YearlyStat> {
    let mut by_year: BTreeMap<i32, Vec<f64>> = BTreeMap::new();
    for (&d, &r) in dates.iter().zip(daily_returns.iter()) {
        by_year.entry(d.year()).or_default().push(r);
    }
    by_year
        .into_iter()
        .map(|(year, rets)| {
            let mut eq = 1.0_f64;
            let mut peak = 1.0_f64;
            let mut max_dd = 0.0_f64;
            for &r in &rets {
                eq *= 1.0 + r;
                if eq > peak {
                    peak = eq;
                }
                let dd = eq / peak - 1.0;
                if dd < max_dd {
                    max_dd = dd;
                }
            }
            YearlyStat {
                year,
                trading_days: rets.len(),
                total_return: eq - 1.0,
                sharpe: annualised_sharpe(&rets),
                max_drawdown: max_dd,
            }
        })
        .collect()
}

/// Compute Buy-and-Hold SPY benchmark aligned to `dates` (`YYYY-MM-DD`).
/// Strictly a display control: NEVER enters Eval 5's trial cohort.
pub fn compute_spy_benchmark(
    data_root: &Path,
    dates: &[String],
    is_end: &str,
) -> Option<BenchmarkSummary> {
    if dates.is_empty() {
        return None;
    }
    let syms = vec!["SPY".to_string()];
    let is_bars = load_bars(data_root, Frequency::Day1, &syms, Split::Is, false).ok()?;
    let oos_bars = load_bars(data_root, Frequency::Day1, &syms, Split::Oos, false).ok()?;
    let joined = is_bars.concat(&oos_bars).ok()?;
    let frame = joined.frames.get("SPY")?;

    let mut close_by_date: BTreeMap<String, f64> = BTreeMap::new();
    for i in 0..frame.len() {
        close_by_date.insert(ns_to_ny_date(frame.timestamps[i]).to_string(), frame.close[i]);
    }

    let mut equity = Vec::with_capacity(dates.len());
    let mut is_rets = Vec::new();
    let mut oos_rets = Vec::new();
    let mut first_close: Option<f64> = None;
    let mut prev_close: Option<f64> = None;

    for d in dates {
        if let Some(&c) = close_by_date.get(d) {
            if first_close.is_none() {
                first_close = Some(c);
            }
            if let Some(p) = prev_close {
                let r = c / p - 1.0;
                if d.as_str() <= is_end {
                    is_rets.push(r);
                } else {
                    oos_rets.push(r);
                }
            }
            prev_close = Some(c);
            equity.push(c / first_close.unwrap());
        } else {
            equity.push(*equity.last().unwrap_or(&1.0));
        }
    }

    let total_return = *equity.last().unwrap_or(&1.0) - 1.0;
    Some(BenchmarkSummary {
        symbol: "SPY".to_string(),
        equity,
        is_sharpe: annualised_sharpe(&is_rets),
        oos_sharpe: annualised_sharpe(&oos_rets),
        total_return,
    })
}

/// Optional diagnostic: excess-return OOS Sharpe over FRED 3M T-bill (`DTB3`) when available.
pub fn compute_excess_oos_sharpe(
    data_root: &Path,
    oos_dates: &[NaiveDate],
    oos_daily: &[f64],
) -> Option<f64> {
    let macro_map = load_macro_map(data_root, i64::MAX);
    let dtb3 = macro_map.get("DTB3")?;
    if dtb3.is_empty() || oos_dates.len() != oos_daily.len() {
        return None;
    }
    let mut idx = 0usize;
    let mut latest_pct = 0.0_f64;
    let mut excess = Vec::with_capacity(oos_daily.len());
    for (&d, &r) in oos_dates.iter().zip(oos_daily.iter()) {
        let end_ns = d
            .and_hms_opt(23, 59, 59)
            .and_then(|dt| dt.and_utc().timestamp_nanos_opt())
            .unwrap_or(i64::MAX);
        while idx < dtb3.len() && dtb3[idx].0 <= end_ns {
            latest_pct = dtb3[idx].1;
            idx += 1;
        }
        let daily_rf = (latest_pct / 100.0) / 252.0;
        excess.push(r - daily_rf);
    }
    annualised_sharpe(&excess)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EquityCurve {
    pub dates: Vec<String>,
    pub gross: Vec<f64>,
    pub net: Vec<f64>,
    pub is_end: String,
    pub oos_end: String,
}

#[derive(Debug, Clone)]
pub struct EvalReport {
    pub results: BTreeMap<u8, EvalResult>,
    pub seconds: BTreeMap<String, f64>,
    pub oos_daily_dates: Vec<NaiveDate>,
    pub oos_daily_returns: Vec<f64>,
    pub oos_daily_sharpe: Option<f64>,
    pub verified_sharpe: Option<f64>,
    pub break_even_bps: Option<f64>,
    pub equity: EquityCurve,
    pub yearly_breakdown: Vec<YearlyStat>,
    pub is_activity: ActivitySummary,
    pub oos_activity: ActivitySummary,
    pub cost_sharpes: Value,
    pub gross_diagnostics: GrossDiagnostics,
    pub limitations: Vec<String>,
}

impl EvalReport {
    pub fn status(&self) -> String {
        for (&num, res) in &self.results {
            if !res.passed {
                return format!("FAILED_EVAL_{num}");
            }
        }
        if self.results.len() == 5 {
            "VERIFIED".to_string()
        } else {
            "INCOMPLETE".to_string()
        }
    }

    pub fn evals_passed(&self) -> usize {
        self.results.values().filter(|r| r.passed).count()
    }

    pub fn with_deflated(
        mut self,
        trial_sharpes: &[Option<f64>],
        trial_variant_ids: Option<&[String]>,
    ) -> Self {
        let start = Instant::now();
        let res5 = deflated_eval(&self.oos_daily_returns, trial_sharpes, trial_variant_ids);
        self.seconds
            .insert("eval_5".to_string(), start.elapsed().as_secs_f64());
        self.results.insert(5, res5);
        let total: f64 = self
            .seconds
            .iter()
            .filter(|(k, _)| k.as_str() != "total")
            .map(|(_, &v)| v)
            .sum();
        self.seconds.insert("total".to_string(), total);
        self
    }
}

/// Run Evals 1–4 + initial Eval 5 + 0-bps gross diagnostics + tearsheet equity curve.
///
/// Only this trusted harness touches OOS bars. OOS weights come from running on IS+OOS
/// so indicators are warm at the first OOS bar; only the OOS slice is scored.
pub fn evaluate<F>(
    runner: &dyn StrategyRunner,
    params: &ParamsMap,
    frequency: Frequency,
    is_bars: &BarsMap,
    oos_bars: &BarsMap,
    mut on_eval_event: F,
) -> Result<EvalReport, EvalError>
where
    F: FnMut(u8, Option<&EvalResult>),
{
    let mut results = BTreeMap::new();
    let mut seconds = BTreeMap::new();

    // Eval 1 — Lookahead
    on_eval_event(1, None);
    let t1 = Instant::now();
    let (res1, is_weights) = lookahead_eval(runner, is_bars, None)?;
    seconds.insert("eval_1".to_string(), t1.elapsed().as_secs_f64());
    on_eval_event(1, Some(&res1));
    results.insert(1, res1);

    // Eval 2 — Friction
    on_eval_event(2, None);
    let t2 = Instant::now();
    let (res2, is_grid) = friction_eval(is_bars, &is_weights, frequency)?;
    seconds.insert("eval_2".to_string(), t2.elapsed().as_secs_f64());
    let break_even_bps = res2
        .metrics
        .get("break_even_bps")
        .and_then(|v| v.as_f64());
    on_eval_event(2, Some(&res2));
    results.insert(2, res2);

    let is_base = backtest(is_bars, &is_weights, frequency, BASE_COST_BPS)?;
    let is_gross = backtest(is_bars, &is_weights, frequency, 0.0)?;

    // Eval 3 — Sensitivity (captures both 5-bps and 0-bps jitters in one pass)
    on_eval_event(3, None);
    let t3 = Instant::now();
    let (res3, jitter_obs, not_jittered) =
        sensitivity_eval(runner, is_bars, params, frequency, is_base.metrics.sharpe);
    seconds.insert("eval_3".to_string(), t3.elapsed().as_secs_f64());
    on_eval_event(3, Some(&res3));
    results.insert(3, res3);

    // Eval 4 — Decay (warm indicators via IS+OOS, score strictly OOS)
    on_eval_event(4, None);
    let t4 = Instant::now();
    let joined = is_bars
        .concat(oos_bars)
        .map_err(|e| EvalError::Other(e.to_string()))?;
    let last_is_ts = *is_weights
        .timestamps
        .last()
        .ok_or_else(|| EvalError::Other("Empty IS weights".to_string()))?;
    let joined_weights = runner.run(&joined, None)?;
    let oos_weights = joined_weights.slice_after(last_is_ts);

    let oos_base = backtest(oos_bars, &oos_weights, frequency, BASE_COST_BPS)?;
    let oos_gross = backtest(oos_bars, &oos_weights, frequency, 0.0)?;
    let res4 = decay_eval(&is_base.daily_returns, &oos_base.daily_returns);
    seconds.insert("eval_4".to_string(), t4.elapsed().as_secs_f64());
    on_eval_event(4, Some(&res4));
    results.insert(4, res4);

    // OOS cost grid for tearsheet comparison
    let mut oos_cost_map = serde_json::Map::new();
    for &bps in &FRICTION_BPS_GRID {
        let sh = backtest(oos_bars, &oos_weights, frequency, bps)?.metrics.sharpe;
        oos_cost_map.insert(format_bps(bps), sh.map(Value::from).unwrap_or(Value::Null));
    }
    let mut is_cost_map = serde_json::Map::new();
    for &(bps, sh) in &is_grid {
        is_cost_map.insert(format_bps(bps), sh.map(Value::from).unwrap_or(Value::Null));
    }
    let cost_sharpes = json!({ "IS": is_cost_map, "OOS": oos_cost_map });

    // Stitched equity curve across IS -> OOS (re-scaled continuously at OOS start)
    let mut dates = Vec::with_capacity(is_base.daily_dates.len() + oos_base.daily_dates.len());
    let mut gross_eq = Vec::with_capacity(dates.capacity());
    let mut net_eq = Vec::with_capacity(dates.capacity());

    for i in 0..is_base.daily_dates.len() {
        dates.push(is_base.daily_dates[i].to_string());
        gross_eq.push(is_base.daily_gross_equity[i]);
        net_eq.push(is_base.equity[i]);
    }
    let is_end = is_base
        .daily_dates
        .last()
        .map(|d| d.to_string())
        .unwrap_or_default();
    let g_anchor = *gross_eq.last().unwrap_or(&1.0);
    let n_anchor = *net_eq.last().unwrap_or(&1.0);
    for i in 0..oos_base.daily_dates.len() {
        dates.push(oos_base.daily_dates[i].to_string());
        gross_eq.push(g_anchor * oos_base.daily_gross_equity[i]);
        net_eq.push(n_anchor * oos_base.equity[i]);
    }
    let oos_end = oos_base
        .daily_dates
        .last()
        .map(|d| d.to_string())
        .unwrap_or_default();

    let equity = EquityCurve {
        dates,
        gross: gross_eq,
        net: net_eq,
        is_end,
        oos_end,
    };

    let gross_diagnostics = compute_gross_diagnostics(
        is_gross.metrics.sharpe,
        &is_gross.daily_returns,
        &oos_gross.daily_returns,
        &jitter_obs,
        &not_jittered,
    );

    let mut all_dates_naive = Vec::with_capacity(is_base.daily_dates.len() + oos_base.daily_dates.len());
    let mut all_daily_net = Vec::with_capacity(all_dates_naive.capacity());
    all_dates_naive.extend_from_slice(&is_base.daily_dates);
    all_dates_naive.extend_from_slice(&oos_base.daily_dates);
    all_daily_net.extend_from_slice(&is_base.daily_returns);
    all_daily_net.extend_from_slice(&oos_base.daily_returns);
    let yearly_breakdown = compute_yearly_breakdown(&all_dates_naive, &all_daily_net);

    let oos_daily_sharpe = daily_sharpe(&oos_base.daily_returns);
    let verified_sharpe = oos_base.metrics.sharpe;

    // Initial Eval 5 with self only; orchestrator re-scores against global cohort via with_deflated().
    let report = EvalReport {
        results,
        seconds,
        oos_daily_dates: oos_base.daily_dates,
        oos_daily_returns: oos_base.daily_returns,
        oos_daily_sharpe,
        verified_sharpe,
        break_even_bps,
        equity,
        yearly_breakdown,
        is_activity: is_base.activity,
        oos_activity: oos_base.activity,
        cost_sharpes,
        gross_diagnostics,
        limitations: is_base.limitations,
    };

    Ok(report.with_deflated(&[oos_daily_sharpe], None))
}
