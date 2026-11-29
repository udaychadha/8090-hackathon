//! Eval 3 — Sensitivity. One-at-a-time +/-10% and +/-20% parameter jitter, in sample.

use serde_json::{json, Value};

use crate::config::{
    BASE_COST_BPS, SENSITIVITY_JITTERS, SENSITIVITY_MAX_PARAMS, SENSITIVITY_MIN_RATIO,
};
use crate::data::{BarsMap, Frequency};
use crate::dsl::{ParamValue, ParamsMap};
use crate::engine::backtest;
use crate::evals::{EvalResult, StrategyRunner};

#[derive(Debug, Clone)]
pub struct JitterSpec {
    pub param: String,
    pub fraction: f64,
    pub value: ParamValue,
    pub params: ParamsMap,
}

#[derive(Debug, Clone)]
pub struct JitterObservation {
    pub param: String,
    pub fraction: f64,
    pub value: ParamValue,
    pub sharpe_base: Option<f64>,
    pub sharpe_gross: Option<f64>,
    pub error: Option<String>,
}

/// Ints round half away from zero and always move by at least 1 (matches `factory/evals/sensitivity.py`).
pub fn jitter_value(value: &ParamValue, fraction: f64) -> ParamValue {
    match value {
        ParamValue::Int(i) => {
            let step = (((*i).abs() as f64) * fraction.abs() + 0.5).floor() as i64;
            let step = step.max(1);
            ParamValue::Int(if fraction > 0.0 { i + step } else { i - step })
        }
        ParamValue::Float(f) => ParamValue::Float(f * (1.0 + fraction)),
        other => other.clone(),
    }
}

pub fn jittered_params(params: &ParamsMap) -> (Vec<JitterSpec>, Vec<String>) {
    let numeric_keys: Vec<String> = params
        .iter()
        .filter(|(_, v)| v.is_numeric())
        .map(|(k, _)| k.clone())
        .collect();

    let not_jittered = if numeric_keys.len() > SENSITIVITY_MAX_PARAMS {
        numeric_keys[SENSITIVITY_MAX_PARAMS..].to_vec()
    } else {
        Vec::new()
    };

    let mut specs = Vec::new();
    for key in numeric_keys.iter().take(SENSITIVITY_MAX_PARAMS) {
        let orig = &params.iter().find(|(k, _)| k == key).unwrap().1;
        let mut seen = vec![orig.clone()];
        for &fraction in &SENSITIVITY_JITTERS {
            let candidate = jitter_value(orig, fraction);
            if seen.contains(&candidate) {
                continue;
            }
            seen.push(candidate.clone());
            let mut next_params = params.clone();
            if let Some(slot) = next_params.iter_mut().find(|(k, _)| k == key) {
                slot.1 = candidate.clone();
            }
            specs.push(JitterSpec {
                param: key.clone(),
                fraction,
                value: candidate,
                params: next_params,
            });
        }
    }
    (specs, not_jittered)
}

pub fn sensitivity_verdict(
    base_sharpe: Option<f64>,
    jittered: &[Option<f64>],
) -> (bool, Option<f64>, Option<f64>) {
    let worst = if !jittered.is_empty() && jittered.iter().all(|v| v.is_some()) {
        jittered
            .iter()
            .filter_map(|&v| v)
            .fold(f64::INFINITY, f64::min)
            .into()
    } else {
        None
    };
    let base_ok = base_sharpe.map(|b| b.is_finite() && b > 0.0).unwrap_or(false);
    if jittered.is_empty() {
        (base_ok, worst, None)
    } else {
        let ratio = match (base_ok, base_sharpe, worst) {
            (true, Some(b), Some(w)) => Some(w / b),
            _ => None,
        };
        let passed = ratio.map(|r| r >= SENSITIVITY_MIN_RATIO).unwrap_or(false);
        (passed, worst, ratio)
    }
}

fn param_to_json(v: &ParamValue) -> Value {
    match v {
        ParamValue::Bool(b) => Value::Bool(*b),
        ParamValue::Int(i) => Value::Number((*i).into()),
        ParamValue::Float(f) => serde_json::Number::from_f64(*f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        ParamValue::String(s) => Value::String(s.clone()),
    }
}

pub fn build_sensitivity_result(
    base_sharpe: Option<f64>,
    observations: &[JitterObservation],
    not_jittered: &[String],
    cost_bps: f64,
) -> EvalResult {
    let use_gross = cost_bps == 0.0;
    let sharpes: Vec<Option<f64>> = observations
        .iter()
        .map(|o| if use_gross { o.sharpe_gross } else { o.sharpe_base })
        .collect();
    let (passed, worst, ratio) = sensitivity_verdict(base_sharpe, &sharpes);
    let rows: Vec<Value> = observations
        .iter()
        .map(|o| {
            let mut obj = serde_json::Map::new();
            obj.insert("param".into(), Value::String(o.param.clone()));
            obj.insert("fraction".into(), Value::from(o.fraction));
            obj.insert("value".into(), param_to_json(&o.value));
            let sh = if use_gross { o.sharpe_gross } else { o.sharpe_base };
            obj.insert("sharpe".into(), sh.map(Value::from).unwrap_or(Value::Null));
            if let Some(ref err) = o.error {
                obj.insert("error".into(), Value::String(err.clone()));
            }
            Value::Object(obj)
        })
        .collect();

    EvalResult {
        number: 3,
        name: "sensitivity".to_string(),
        passed,
        metrics: json!({
            "base_sharpe": base_sharpe,
            "worst_sharpe": worst,
            "worst_ratio": ratio,
            "min_ratio": SENSITIVITY_MIN_RATIO,
            "cost_bps": cost_bps,
            "jitters": rows,
            "numeric_params_not_jittered": not_jittered,
        }),
    }
}

/// Executes each jitter once and computes both base-cost (5 bps) and gross (0 bps) Sharpes,
/// reusing the executed target weights for gross diagnostics without redundant strategy runs.
pub fn sensitivity_eval(
    runner: &dyn StrategyRunner,
    bars: &BarsMap,
    params: &ParamsMap,
    frequency: Frequency,
    base_sharpe: Option<f64>,
) -> (EvalResult, Vec<JitterObservation>, Vec<String>) {
    let (specs, not_jittered) = jittered_params(params);
    let mut observations = Vec::with_capacity(specs.len());

    for spec in specs {
        match runner.run(bars, Some(&spec.params)) {
            Ok(weights) => {
                let base_res = backtest(bars, &weights, frequency, BASE_COST_BPS);
                let gross_res = backtest(bars, &weights, frequency, 0.0);
                match (base_res, gross_res) {
                    (Ok(b), Ok(g)) => observations.push(JitterObservation {
                        param: spec.param,
                        fraction: spec.fraction,
                        value: spec.value,
                        sharpe_base: b.metrics.sharpe,
                        sharpe_gross: g.metrics.sharpe,
                        error: None,
                    }),
                    (Err(e), _) | (_, Err(e)) => observations.push(JitterObservation {
                        param: spec.param,
                        fraction: spec.fraction,
                        value: spec.value,
                        sharpe_base: None,
                        sharpe_gross: None,
                        error: Some(format!("BacktestError: {e}")),
                    }),
                }
            }
            Err(e) => observations.push(JitterObservation {
                param: spec.param,
                fraction: spec.fraction,
                value: spec.value,
                sharpe_base: None,
                sharpe_gross: None,
                error: Some(format!("StrategyError: {e}")),
            }),
        }
    }

    let result = build_sensitivity_result(base_sharpe, &observations, &not_jittered, BASE_COST_BPS);
    (result, observations, not_jittered)
}
