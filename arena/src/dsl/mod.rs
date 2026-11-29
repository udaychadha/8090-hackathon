//! Sandboxed Rhai strategy runtime, contract validation, and determinism check.
//!
//! Security properties for public production deployment:
//! - Zero filesystem access, zero network access, zero wall-clock, zero randomness
//! - Hard operation cap, expression/call depth cap, and array/string size caps
//! - Runs every strategy twice on identical inputs to verify determinism

pub mod series;

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{Datelike, TimeZone, Timelike, Utc};
use chrono_tz::America::New_York;
use rhai::{Dynamic, Engine, EvalAltResult, Map, Scope, AST};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::data::events::{
    align_macro_to_clock, decision_times, rolling_event_count, rolling_event_imbalance,
    EventDataset,
};
use crate::data::{validate_symbol, BarsMap, Frequency};
use crate::dsl::series::{register_series_api, Series};
use crate::engine::{validate_weights, BacktestError, WeightMatrix};

/// Opaque read-only event store passed into Rhai (`bars["_events"]`), strictly truncated to `decision_ts`.
#[derive(Debug, Clone)]
pub struct EventContext {
    pub datasets: Arc<Vec<EventDataset>>,
    pub decision_ts: Arc<Vec<i64>>,
}

/// Maximum Rhai VM operations per strategy execution (generous for 500 symbols, blocks infinite loops).
pub const MAX_OPERATIONS: u64 = 10_000_000;
pub const MAX_CALL_LEVELS: usize = 32;
pub const MAX_EXPR_DEPTH: usize = 64;
pub const MAX_ARRAY_SIZE: usize = 500_000;
pub const MAX_STRING_SIZE: usize = 65_536;

#[derive(Debug, Error)]
pub enum DslError {
    #[error("Contract violation: {0}")]
    Contract(String),
    #[error("Strategy execution error: {0}")]
    Execution(String),
    #[error("Inactive strategy: {0}")]
    Inactive(String),
}

impl From<BacktestError> for DslError {
    fn from(e: BacktestError) -> Self {
        match e {
            BacktestError::Contract(msg) => DslError::Contract(msg),
            other => DslError::Execution(other.to_string()),
        }
    }
}

/// Typed parameter value preserving `Int` vs `Float` distinction for Eval 3 jittering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ParamValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
}

impl ParamValue {
    pub fn is_numeric(&self) -> bool {
        matches!(self, ParamValue::Int(_) | ParamValue::Float(_))
    }

    pub fn to_dynamic(&self) -> Dynamic {
        match self {
            ParamValue::Bool(b) => Dynamic::from(*b),
            ParamValue::Int(i) => Dynamic::from(*i),
            ParamValue::Float(f) => Dynamic::from(*f),
            ParamValue::String(s) => Dynamic::from(s.clone()),
        }
    }

    pub fn from_dynamic(d: &Dynamic) -> Result<Self, DslError> {
        if let Ok(b) = d.as_bool() {
            Ok(ParamValue::Bool(b))
        } else if let Ok(i) = d.as_int() {
            Ok(ParamValue::Int(i))
        } else if let Ok(f) = d.as_float() {
            if !f.is_finite() {
                return Err(DslError::Contract("Non-finite float in PARAMS".to_string()));
            }
            Ok(ParamValue::Float(f))
        } else if let Ok(s) = d.clone().into_string() {
            Ok(ParamValue::String(s))
        } else {
            Err(DslError::Contract(format!(
                "Unsupported parameter type in PARAMS: {}",
                d.type_name()
            )))
        }
    }
}

/// Ordered parameter map (preserves declaration/sorted order deterministically).
pub type ParamsMap = Vec<(String, ParamValue)>;

pub fn params_to_json(params: &ParamsMap) -> serde_json::Map<String, serde_json::Value> {
    let mut map = serde_json::Map::new();
    for (k, v) in params {
        let jv = match v {
            ParamValue::Bool(b) => serde_json::Value::Bool(*b),
            ParamValue::Int(i) => serde_json::Value::Number((*i).into()),
            ParamValue::Float(f) => serde_json::Number::from_f64(*f)
                .map(serde_json::Value::Number)
                .unwrap_or(serde_json::Value::Null),
            ParamValue::String(s) => serde_json::Value::String(s.clone()),
        };
        map.insert(k.clone(), jv);
    }
    map
}

#[derive(Debug, Clone)]
pub struct StrategyDefinition {
    pub source: String,
    pub frequency: Frequency,
    pub universe: Vec<String>,
    pub params: ParamsMap,
    pub extra: Vec<String>,
}

pub fn build_sandbox_engine() -> Engine {
    let mut engine = Engine::new();
    engine.set_max_operations(MAX_OPERATIONS);
    engine.set_max_call_levels(MAX_CALL_LEVELS);
    engine.set_max_expr_depths(MAX_EXPR_DEPTH, MAX_EXPR_DEPTH);
    engine.set_max_array_size(MAX_ARRAY_SIZE);
    engine.set_max_string_size(MAX_STRING_SIZE);
    // Disable print/debug side effects in production sandbox.
    engine.on_print(|_| {});
    engine.on_debug(|_, _, _| {});
    register_series_api(&mut engine);
    engine.register_type_with_name::<EventContext>("EventContext");
    engine.register_fn(
        "event_count",
        |bars: Map, dataset: &str, sym: &str, tx_filter: &str, lookback: Dynamic| -> Result<Series, Box<EvalAltResult>> {
            let lb = if let Ok(i) = lookback.as_int() {
                i
            } else if let Ok(f) = lookback.as_float() {
                f.round() as i64
            } else {
                return Err("event_count lookback must be numeric".into());
            };
            if lb <= 0 {
                return Err("event_count lookback must be >= 1".into());
            }
            let ctx = bars
                .get("_events")
                .and_then(|v| v.clone().try_cast::<EventContext>())
                .ok_or_else(|| "No event context available in bars".to_string())?;
            let ds = ctx
                .datasets
                .iter()
                .find(|d| d.name == dataset)
                .ok_or_else(|| format!("Event dataset {dataset:?} not loaded (declare it in metadata().extra)"))?;
            Ok(Series(rolling_event_count(
                ds,
                sym,
                tx_filter,
                lb as usize,
                &ctx.decision_ts,
            )))
        },
    );
    engine.register_fn(
        "event_imbalance",
        |bars: Map, dataset: &str, sym: &str, lookback: Dynamic| -> Result<Series, Box<EvalAltResult>> {
            let lb = if let Ok(i) = lookback.as_int() {
                i
            } else if let Ok(f) = lookback.as_float() {
                f.round() as i64
            } else {
                return Err("event_imbalance lookback must be numeric".into());
            };
            if lb <= 0 {
                return Err("event_imbalance lookback must be >= 1".into());
            }
            let ctx = bars
                .get("_events")
                .and_then(|v| v.clone().try_cast::<EventContext>())
                .ok_or_else(|| "No event context available in bars".to_string())?;
            let ds = ctx
                .datasets
                .iter()
                .find(|d| d.name == dataset)
                .ok_or_else(|| format!("Event dataset {dataset:?} not loaded (declare it in metadata().extra)"))?;
            Ok(Series(rolling_event_imbalance(
                ds,
                sym,
                lb as usize,
                &ctx.decision_ts,
            )))
        },
    );
    engine
}

/// Parse and validate a Rhai strategy's `metadata()` contract without touching market data.
pub fn parse_strategy(
    source: &str,
    available_universe: Option<&[String]>,
) -> Result<(StrategyDefinition, AST), DslError> {
    if source.len() > 200_000 {
        return Err(DslError::Contract("Strategy source exceeds 200 KB limit".to_string()));
    }
    let engine = build_sandbox_engine();
    let ast = engine
        .compile(source)
        .map_err(|e| DslError::Execution(format!("Syntax error: {e}")))?;

    let mut scope = Scope::new();
    let meta_dyn: Dynamic = engine
        .call_fn(&mut scope, &ast, "metadata", ())
        .map_err(|e| DslError::Contract(format!("Strategy must define fn metadata(): {e}")))?;

    let meta = meta_dyn
        .try_cast::<Map>()
        .ok_or_else(|| DslError::Contract("metadata() must return an object map #{...}".to_string()))?;

    let freq_str = meta
        .get("frequency")
        .and_then(|v| v.clone().into_string().ok())
        .ok_or_else(|| DslError::Contract("metadata.frequency must be \"1day\" or \"1min\"".to_string()))?;
    let frequency = Frequency::from_str_checked(&freq_str)
        .map_err(|e| DslError::Contract(e.to_string()))?;

    let uni_arr = meta
        .get("universe")
        .and_then(|v| v.clone().into_array().ok())
        .ok_or_else(|| DslError::Contract("metadata.universe must be a nonempty array of symbols".to_string()))?;
    if uni_arr.is_empty() {
        return Err(DslError::Contract("metadata.universe cannot be empty".to_string()));
    }
    let mut universe = Vec::with_capacity(uni_arr.len());
    for item in uni_arr {
        let sym = item
            .into_string()
            .map_err(|_| DslError::Contract("metadata.universe entries must be strings".to_string()))?;
        let sym = validate_symbol(&sym).map_err(|e| DslError::Contract(e.to_string()))?;
        if !universe.contains(&sym) {
            universe.push(sym);
        }
    }
    if let Some(avail) = available_universe {
        let missing: Vec<_> = universe.iter().filter(|s| !avail.contains(s)).cloned().collect();
        if !missing.is_empty() {
            return Err(DslError::Contract(format!(
                "Symbols not in available universe: {missing:?}"
            )));
        }
    }

    let params_map = meta
        .get("params")
        .and_then(|v| v.clone().try_cast::<Map>())
        .ok_or_else(|| DslError::Contract("metadata.params must be an object map #{...}".to_string()))?;
    let mut params_btree = BTreeMap::new();
    for (k, v) in params_map {
        params_btree.insert(k.to_string(), ParamValue::from_dynamic(&v)?);
    }
    let params: ParamsMap = params_btree.into_iter().collect();

    let extra = if let Some(ex_val) = meta.get("extra") {
        let arr = ex_val
            .clone()
            .into_array()
            .map_err(|_| DslError::Contract("metadata.extra must be an array of dataset names".to_string()))?;
        let mut names = Vec::with_capacity(arr.len());
        for item in arr {
            let name = item
                .into_string()
                .map_err(|_| DslError::Contract("metadata.extra entries must be strings".to_string()))?;
            names.push(name);
        }
        names
    } else {
        Vec::new()
    };

    Ok((
        StrategyDefinition {
            source: source.to_string(),
            frequency,
            universe,
            params,
            extra,
        },
        ast,
    ))
}

fn build_bars_dynamic(
    bars: &BarsMap,
    union_ts: &[i64],
    frequency: Frequency,
    extra_events: &[EventDataset],
    macro_map: &BTreeMap<String, Vec<(i64, f64)>>,
) -> Map {
    let mut root = Map::new();
    let n = union_ts.len();
    let dec_ts = decision_times(union_ts, frequency);
    let max_dec = dec_ts.last().copied().unwrap_or(i64::MIN);

    let mut ny_minute = Vec::with_capacity(n);
    let mut is_new_day = Vec::with_capacity(n);
    let mut dow = Vec::with_capacity(n);
    let mut prev_day = None;

    for &ns in union_ts {
        let secs = ns.div_euclid(1_000_000_000);
        let nsecs = ns.rem_euclid(1_000_000_000) as u32;
        let dt = Utc
            .timestamp_opt(secs, nsecs)
            .single()
            .unwrap_or_else(|| Utc.timestamp_opt(0, 0).unwrap())
            .with_timezone(&New_York);
        let day = dt.date_naive();
        let mins_from_open = (dt.hour() as i32 * 60 + dt.minute() as i32) - (9 * 60 + 30);
        ny_minute.push(mins_from_open as f64);
        is_new_day.push(if prev_day != Some(day) { 1.0 } else { 0.0 });
        prev_day = Some(day);
        dow.push(dt.weekday().num_days_from_monday() as f64);
    }

    let mut sym_list = Vec::with_capacity(bars.symbols.len());
    for sym in &bars.symbols {
        sym_list.push(Dynamic::from(sym.clone()));
        let aligned = bars.frames[sym].reindex_ohlcv(union_ts);
        let mut s_map = Map::new();
        s_map.insert("open".into(), Dynamic::from(Series(aligned.open)));
        s_map.insert("high".into(), Dynamic::from(Series(aligned.high)));
        s_map.insert("low".into(), Dynamic::from(Series(aligned.low)));
        s_map.insert("close".into(), Dynamic::from(Series(aligned.close)));
        s_map.insert("volume".into(), Dynamic::from(Series(aligned.volume)));
        root.insert(sym.clone().into(), Dynamic::from(s_map));
    }

    // Point-in-time macro series (strictly causal: available_at <= decision_time(bar)).
    let mut macro_dyn = Map::new();
    for (sid, obs) in macro_map {
        let aligned = align_macro_to_clock(obs, &dec_ts);
        macro_dyn.insert(sid.clone().into(), Dynamic::from(Series(aligned)));
    }
    root.insert("_macro".into(), Dynamic::from(macro_dyn));

    // Strictly truncated event datasets for causal event_count / event_imbalance queries.
    let truncated_events: Vec<EventDataset> = extra_events
        .iter()
        .map(|ds| ds.truncate_as_of(max_dec))
        .collect();
    root.insert(
        "_events".into(),
        Dynamic::from(EventContext {
            datasets: Arc::new(truncated_events),
            decision_ts: Arc::new(dec_ts),
        }),
    );

    root.insert("_len".into(), Dynamic::from(n as i64));
    root.insert("_symbols".into(), Dynamic::from(sym_list));
    root.insert("_ny_minute".into(), Dynamic::from(Series(ny_minute)));
    root.insert("_is_new_day".into(), Dynamic::from(Series(is_new_day)));
    root.insert("_dow".into(), Dynamic::from(Series(dow)));
    root
}

fn build_params_dynamic(params: &ParamsMap) -> Map {
    let mut map = Map::new();
    for (k, v) in params {
        map.insert(k.clone().into(), v.to_dynamic());
    }
    map
}

fn execute_once(
    engine: &Engine,
    ast: &AST,
    bars_map: &Map,
    params_map: &Map,
    union_ts: &[i64],
    universe: &[String],
) -> Result<WeightMatrix, DslError> {
    let mut scope = Scope::new();
    let result_dyn: Dynamic = engine
        .call_fn(
            &mut scope,
            ast,
            "generate_signals",
            (bars_map.clone(), params_map.clone()),
        )
        .map_err(|e| DslError::Execution(format!("Runtime error in generate_signals: {e}")))?;

    let out_map = result_dyn
        .try_cast::<Map>()
        .ok_or_else(|| DslError::Contract("generate_signals must return a map #{ sym: Series }".to_string()))?;

    let n_rows = union_ts.len();
    let n_cols = universe.len();
    let mut col_series: Vec<Series> = Vec::with_capacity(n_cols);

    for sym in universe {
        if let Some(val) = out_map.get(sym.as_str()) {
            let s = val.clone().try_cast::<Series>().ok_or_else(|| {
                DslError::Contract(format!("Output for symbol {sym} must be a Series"))
            })?;
            if s.len() != n_rows {
                return Err(DslError::Contract(format!(
                    "Output Series for {sym} has length {}, expected {n_rows}",
                    s.len()
                )));
            }
            col_series.push(s);
        } else {
            col_series.push(Series::zeros(n_rows));
        }
    }

    // Reject unknown symbols in output.
    for key in out_map.keys() {
        let k = key.as_str();
        if !universe.iter().any(|s| s == k) {
            return Err(DslError::Contract(format!(
                "Returned weight for undeclared symbol {k:?}"
            )));
        }
    }

    // Transpose columns to row-major WeightMatrix.
    let mut values = vec![0.0_f64; n_rows * n_cols];
    for c in 0..n_cols {
        for r in 0..n_rows {
            values[r * n_cols + c] = col_series[c].0[r];
        }
    }

    let matrix = WeightMatrix::new(union_ts.to_vec(), universe.to_vec(), values)?;
    validate_weights(&matrix, union_ts, universe)?;
    Ok(matrix)
}

/// Run a Rhai strategy inside the sandbox, verify determinism (runs twice), and return validated weights.
pub fn run_strategy(
    source: &str,
    bars: &BarsMap,
    override_params: Option<&ParamsMap>,
) -> Result<WeightMatrix, DslError> {
    run_strategy_with_data(source, bars, override_params, &[], &BTreeMap::new())
}

/// Run a Rhai strategy with strictly `available_at`-gated event datasets and macro series.
pub fn run_strategy_with_data(
    source: &str,
    bars: &BarsMap,
    override_params: Option<&ParamsMap>,
    extra_events: &[EventDataset],
    macro_map: &BTreeMap<String, Vec<(i64, f64)>>,
) -> Result<WeightMatrix, DslError> {
    let (def, ast) = parse_strategy(source, Some(&bars.symbols))?;
    let params = override_params.unwrap_or(&def.params);
    let selected = {
        let mut frames = std::collections::HashMap::with_capacity(def.universe.len());
        for sym in &def.universe {
            let frame = bars.frames.get(sym).ok_or_else(|| {
                DslError::Contract(format!("Bars missing declared universe symbol {sym}"))
            })?;
            frames.insert(sym.clone(), frame.clone());
        }
        BarsMap::new(def.universe.clone(), frames, bars.allow_empty_symbols)
    };
    let union_ts = selected
        .validate()
        .map_err(|e| DslError::Contract(e.to_string()))?;

    let engine = build_sandbox_engine();
    let bars_dyn = build_bars_dynamic(&selected, &union_ts, def.frequency, extra_events, macro_map);
    let params_dyn = build_params_dynamic(params);

    let first = execute_once(&engine, &ast, &bars_dyn, &params_dyn, &union_ts, &def.universe)?;
    let second = execute_once(&engine, &ast, &bars_dyn, &params_dyn, &union_ts, &def.universe)?;

    if first.values != second.values {
        return Err(DslError::Contract(
            "Strategy is nondeterministic: two identical runs produced different weights".to_string(),
        ));
    }
    Ok(first)
}

/// Check that a strategy actually takes positions in-sample (mirrors `INACTIVE` bug-class check).
pub fn check_is_activity(weights: &WeightMatrix) -> Result<(), DslError> {
    let nonzero_bars = (0..weights.n_rows())
        .filter(|&r| {
            (0..weights.n_cols()).any(|c| weights.get(r, c).abs() > 1e-9)
        })
        .count();
    if nonzero_bars < 5 {
        return Err(DslError::Inactive(format!(
            "Strategy produced nonzero weights on only {nonzero_bars} IS bars (need at least 5)"
        )));
    }
    Ok(())
}

/// Documentation injected into worker LLM prompts explaining the exact Rhai Quant DSL.
pub const DSL_PROMPT_GUIDE: &str = r#"## Rhai Quant Strategy Contract

Write a single self-contained Rhai script defining TWO functions:

1. `fn metadata()` returning a map `#{ frequency, universe, params }`:
   - `frequency`: `"1day"` or `"1min"`
   - `universe`: nonempty array of uppercase ticker strings (only from the available universe)
   - `params`: map of ALL tunable numeric constants (no magic numbers in `generate_signals`).
     Keep at most 4–6 clean numeric parameters; integers for window lengths, floats for thresholds.

2. `fn generate_signals(bars, params)` returning a map `#{ "SYM": Series, ... }` of target weights:
   - `bars[sym]["open"]`, `bars[sym]["high"]`, `bars[sym]["low"]`, `bars[sym]["close"]`, `bars[sym]["volume"]` are `Series` aligned to the shared bar clock.
   - `bars["_len"]` is integer bar count; `bars["_symbols"]` is array of symbols; `bars["_ny_minute"]` is minutes since 09:30 NY open; `bars["_is_new_day"]` is 1.0 on session open bar else 0.0; `bars["_dow"]` is 0..4 Mon..Fri.
   - Weights at bar t may ONLY use data up to and including bar t. The engine applies the 1-bar execution lag automatically — do NOT shift weights forward.
   - Every weight must be finite in `[-1.0, 1.0]` and each bar's gross exposure `sum(|w|) <= 1.0`. Always finish with `normalize_gross(out, 1.0)` (or `equal_weight_long` / `long_short_rank` / `inv_vol_weight` / `damp_turnover`).
   - All Series ops are vectorized in Rust and strictly causal:
     - Arithmetic: `+`, `-`, `*`, `/`, `add`, `sub`, `mul`, `div`, `neg()`, `abs()`, `sign()`, `tanh()`, `sqrt()`, `ln()`, `exp()`, `clamp(lo, hi)`, `fillna(0.0)`
     - Comparisons (return 1.0/0.0 mask Series): `a.gt(b)`, `a.lt(b)`, `a.gt_val(x)`, `a.lt_val(x)`, `a.gte_val(x)`, `a.lte_val(x)`, `where_cond(mask, a, b)`, `crossover(fast, slow)`
     - Causal rolling indicators: `lag(k)`, `diff(k)`, `pct_change(k)`, `log_returns(k)`, `sma(w)`, `ema(span)`, `rolling_std(w)`, `rolling_min(w)`, `rolling_max(w)`, `rolling_sum(w)`, `zscore(w)`, `rsi(w)`, `ewm_vol(span)`, `cum_max()`, `drawdown()`, `damp(alpha)`
     - Constructors: `zeros(n)`, `ones(n)`, `fill(n, val)`
     - Portfolio helpers: `normalize_gross(map, 1.0)`, `equal_weight_long(map)`, `long_short_rank(scores_map, top_k, bottom_k)`, `inv_vol_weight(signals_map, vols_map)`, `damp_turnover(weights_map, alpha)`, `rebalance_every(weights_map, period)`, `rebalance_band(weights_map, threshold)`, `vol_target(weights_map, vols_map, target_ann_vol)`
     - Point-in-time macro & event helpers (strictly `available_at`-gated):
       - `bars["_macro"]` (when FRED macro data is ingested, keys e.g. `"DTB3"`, `"T10Y2Y"`, `"VIXCLS"`, `"BAMLH0A0HYM2"`; check `bars["_macro"].contains("VIXCLS")`)
       - `event_count(bars, dataset_name, sym, tx_filter, lookback_bars)` and `event_imbalance(bars, dataset_name, sym, lookback_bars)` (declare `extra: ["congress_trades"]` or `["sec_form4"]` in `metadata()`)
   - Tip to survive trading costs: use `rebalance_every(w, 5)` (weekly) or `rebalance_band(w, 0.10)` to avoid excessive daily churn.
   - Do NOT use `import`, filesystem, network, randomness, or negative `lag(...)`.

Example:
```rhai
fn metadata() {
    #{
        frequency: "1day",
        universe: ["SPY", "QQQ", "TLT", "GLD"],
        params: #{
            lookback: 60,
            vol_window: 20,
            damp_alpha: 0.35
        }
    }
}

fn generate_signals(bars, params) {
    let lb = params["lookback"];
    let vw = params["vol_window"];
    let alpha = params["damp_alpha"];
    let raw = #{};
    let vols = #{};
    for sym in bars["_symbols"] {
        let c = bars[sym]["close"];
        let mom = c.pct_change(lb).fillna(0.0);
        let vol = c.ewm_vol(vw).fillna(0.02);
        raw[sym] = mom.sign();
        vols[sym] = vol;
    }
    let w = inv_vol_weight(raw, vols);
    damp_turnover(w, alpha)
}
```
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::BarFrame;
    use std::collections::HashMap;

    fn test_bars() -> BarsMap {
        let base: i64 = 1_577_941_200_000_000_000;
        let day: i64 = 86_400_000_000_000;
        let n = 60usize;
        let ts: Vec<i64> = (0..n).map(|i| base + (i as i64) * day).collect();
        let spy_c: Vec<f64> = (0..n).map(|i| 100.0 + (i as f64) * 0.5 + ((i % 5) as f64)).collect();
        let tlt_c: Vec<f64> = (0..n).map(|i| 120.0 - (i as f64) * 0.1 + ((i % 3) as f64)).collect();
        let make = |close: Vec<f64>| BarFrame {
            timestamps: ts.clone(),
            open: close.clone(),
            high: close.iter().map(|v| v + 1.0).collect(),
            low: close.iter().map(|v| v - 1.0).collect(),
            close,
            volume: vec![1_000_000.0; n],
            is_filled: vec![false; n],
        };
        let mut frames = HashMap::new();
        frames.insert("SPY".to_string(), make(spy_c));
        frames.insert("TLT".to_string(), make(tlt_c));
        BarsMap::new(vec!["SPY".to_string(), "TLT".to_string()], frames, false)
    }

    #[test]
    fn executes_momentum_rhai_strategy() {
        let code = r#"
fn metadata() {
    #{
        frequency: "1day",
        universe: ["SPY", "TLT"],
        params: #{ lookback: 10, vol_window: 10 }
    }
}
fn generate_signals(bars, params) {
    let lb = params["lookback"];
    let vw = params["vol_window"];
    let out = #{};
    for sym in bars["_symbols"] {
        let c = bars[sym]["close"];
        let mom = c.pct_change(lb).fillna(0.0);
        let vol = c.ewm_vol(vw).fillna(0.01);
        out[sym] = (mom / vol).tanh().fillna(0.0);
    }
    normalize_gross(out, 1.0)
}
"#;
        let bars = test_bars();
        let w = run_strategy(code, &bars, None).unwrap();
        assert_eq!(w.n_rows(), 60);
        assert_eq!(w.n_cols(), 2);
        check_is_activity(&w).unwrap();
    }

    #[test]
    fn blocks_negative_lag_lookahead() {
        let code = r#"
fn metadata() {
    #{ frequency: "1day", universe: ["SPY"], params: #{ k: 1 } }
}
fn generate_signals(bars, params) {
    let c = bars["SPY"]["close"];
    let future = c.lag(-1);
    normalize_gross(#{ "SPY": future.fillna(0.0) }, 1.0)
}
"#;
        let bars = test_bars();
        assert!(run_strategy(code, &bars, None).is_err());
    }
}
