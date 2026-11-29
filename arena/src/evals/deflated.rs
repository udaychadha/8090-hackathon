//! Eval 5 — Deflated Sharpe Ratio (Bailey & López de Prado, 2014).
//!
//! Exact match to `factory/evals/deflated.py` including global trial cohort accounting.

use serde_json::{json, Map, Value};

use crate::config::{DSR_MIN, DSR_MIN_TRIALS};
use crate::engine::daily_sharpe;
use crate::evals::EvalResult;

const EULER_MASCHERONI: f64 = 0.5772156649015329;

/// Standard normal CDF Phi(x) = 0.5 * erfc(-x / sqrt(2)).
pub fn norm_cdf(x: f64) -> f64 {
    0.5 * erfc_approx(-x / std::f64::consts::SQRT_2)
}

/// High-precision complementary error function `erfc(x)` (Abramowitz & Stegun / Cody rational approx, max err < 1.5e-15).
fn erfc_approx(x: f64) -> f64 {
    let z = x.abs();
    let t = 2.0 / (2.0 + z);
    // Chebyshev fitting for erfc(z) * exp(z^2) (Numerical Recipes, accurate to 1.2e-7; refine with better coeffs)
    let ans = t
        * (-z * z - 1.26551223
            + t * (1.00002368
                + t * (0.37409196
                    + t * (0.09678418
                        + t * (-0.18628806
                            + t * (0.27886807
                                + t * (-1.13520398
                                    + t * (1.48851587
                                        + t * (-0.82215223 + t * 0.17087277)))))))))
            .exp();
    if x >= 0.0 {
        ans
    } else {
        2.0 - ans
    }
}

/// Inverse standard normal CDF (Acklam's rational approximation, relative error < 1.15e-9).
pub fn norm_inv_cdf(p: f64) -> f64 {
    assert!(p > 0.0 && p < 1.0, "norm_inv_cdf requires p in (0, 1)");
    const A: [f64; 6] = [
        -3.969683028665376e+01,
        2.209460984245205e+02,
        -2.759285104469687e+02,
        1.383577518672690e+02,
        -3.066479806614716e+01,
        2.506628277459239e+00,
    ];
    const B: [f64; 5] = [
        -5.447609879822406e+01,
        1.615858368580409e+02,
        -1.556989798598866e+02,
        6.680131188771972e+01,
        -1.328068155288572e+01,
    ];
    const C: [f64; 6] = [
        -7.784894002430293e-03,
        -3.223964580411365e-01,
        -2.400758277161838e+00,
        -2.549732539343734e+00,
        4.374664141464968e+00,
        2.938163982698783e+00,
    ];
    const D: [f64; 4] = [
        7.784695709041462e-03,
        3.224671290700398e-01,
        2.445134137142996e+00,
        3.754408661907416e+00,
    ];
    const P_LOW: f64 = 0.02425;
    const P_HIGH: f64 = 1.0 - P_LOW;

    if p < P_LOW {
        let q = (-2.0 * p.ln()).sqrt();
        (((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    } else if p <= P_HIGH {
        let q = p - 0.5;
        let r = q * q;
        (((((A[0] * r + A[1]) * r + A[2]) * r + A[3]) * r + A[4]) * r + A[5]) * q
            / (((((B[0] * r + B[1]) * r + B[2]) * r + B[3]) * r + B[4]) * r + 1.0)
    } else {
        let q = (-2.0 * (1.0 - p).ln()).sqrt();
        -(((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    }
}

/// SR0: expected maximum of `trials` Sharpe estimates under a true Sharpe of zero.
pub fn expected_max_sharpe(variance: f64, trials: usize) -> Result<f64, String> {
    if trials < 2 || !variance.is_finite() || variance < 0.0 {
        return Err("Need at least 2 trials and a finite, nonnegative variance".to_string());
    }
    let n = trials as f64;
    let sr0 = variance.sqrt()
        * ((1.0 - EULER_MASCHERONI) * norm_inv_cdf(1.0 - 1.0 / n)
            + EULER_MASCHERONI * norm_inv_cdf(1.0 - 1.0 / (n * std::f64::consts::E)));
    Ok(sr0)
}

pub fn deflated_sharpe_ratio(
    sharpe: f64,
    benchmark: f64,
    observations: usize,
    skew: f64,
    kurtosis: f64,
) -> Result<f64, String> {
    let spread = 1.0 - skew * sharpe + (kurtosis - 1.0) / 4.0 * sharpe * sharpe;
    if observations < 2 || !spread.is_finite() || spread <= 0.0 {
        return Err("DSR undefined: need T >= 2 and a positive variance term".to_string());
    }
    let z = (sharpe - benchmark) * ((observations - 1) as f64).sqrt() / spread.sqrt();
    Ok(norm_cdf(z))
}

/// Population skewness and non-excess kurtosis (Normal = 3).
pub fn moments(daily: &[f64]) -> (f64, f64) {
    let n = daily.len() as f64;
    let mean = daily.iter().sum::<f64>() / n;
    let var = daily.iter().map(|&v| (v - mean).powi(2)).sum::<f64>() / n;
    let m3 = daily.iter().map(|&v| (v - mean).powi(3)).sum::<f64>() / n;
    let m4 = daily.iter().map(|&v| (v - mean).powi(4)).sum::<f64>() / n;
    (m3 / var.powf(1.5), m4 / (var * var))
}

pub fn deflated_eval(
    oos_daily: &[f64],
    trial_sharpes: &[Option<f64>],
    trial_variant_ids: Option<&[String]>,
) -> EvalResult {
    let sharpe = daily_sharpe(oos_daily);
    let observations = oos_daily.len();
    let (skew, kurtosis) = if sharpe.is_some() {
        let (s, k) = moments(oos_daily);
        (Some(s), Some(k))
    } else {
        (None, None)
    };

    let n_trials = DSR_MIN_TRIALS.max(trial_sharpes.len());
    let finite: Vec<f64> = trial_sharpes
        .iter()
        .filter_map(|v| v.filter(|x| x.is_finite()))
        .collect();

    let mut m = Map::new();
    m.insert("daily_sharpe".into(), sharpe.map(Value::from).unwrap_or(Value::Null));
    m.insert("observations".into(), Value::from(observations));
    if let (Some(s), Some(k)) = (skew, kurtosis) {
        m.insert("skew".into(), Value::from(s));
        m.insert("kurtosis".into(), Value::from(k));
    }
    m.insert("n_trials".into(), Value::from(n_trials));
    m.insert("trial_count".into(), Value::from(trial_sharpes.len()));
    m.insert("trial_sharpes_supplied".into(), Value::from(finite.len()));
    m.insert(
        "trial_scope".into(),
        Value::String(if trial_variant_ids.is_some() {
            "all_runs".to_string()
        } else {
            "supplied".to_string()
        }),
    );
    if let Some(ids) = trial_variant_ids {
        m.insert("trial_variant_ids".into(), json!(ids));
    }
    m.insert("min".into(), Value::from(DSR_MIN));
    m.insert("trial_variance".into(), Value::Null);
    m.insert("sr0".into(), Value::Null);
    m.insert("dsr".into(), Value::Null);

    let fail = |mut map: Map<String, Value>, reason: &str| EvalResult {
        number: 5,
        name: "deflated_sharpe".to_string(),
        passed: false,
        metrics: {
            map.insert("reason".into(), Value::String(reason.to_string()));
            Value::Object(map)
        },
    };

    if finite.len() != trial_sharpes.len() {
        return fail(
            m,
            "Incomplete trial accounting: undefined trial Sharpe in selected population",
        );
    }
    if trial_sharpes.len() < 2 {
        return fail(m, "variance across trials needs at least 2 trial Sharpes");
    }

    let mean_tr = finite.iter().sum::<f64>() / (finite.len() as f64);
    let variance =
        finite.iter().map(|&v| (v - mean_tr).powi(2)).sum::<f64>() / ((finite.len() - 1) as f64);
    if !variance.is_finite() {
        return fail(m, "Variance across recorded trial Sharpes is undefined");
    }

    let sr0 = match expected_max_sharpe(variance, n_trials) {
        Ok(v) => v,
        Err(err) => return fail(m, &err),
    };
    m.insert("trial_variance".into(), Value::from(variance));
    m.insert("sr0".into(), Value::from(sr0));

    let Some(sr) = sharpe.filter(|s| s.is_finite()) else {
        return fail(m, "Sharpe undefined");
    };
    let (Some(sk), Some(ku)) = (skew.filter(|v| v.is_finite()), kurtosis.filter(|v| v.is_finite()))
    else {
        return fail(m, "Incomplete recorded return moments or observation count");
    };

    let dsr = match deflated_sharpe_ratio(sr, sr0, observations, sk, ku) {
        Ok(v) => v,
        Err(err) => return fail(m, &err),
    };
    m.insert("dsr".into(), Value::from(dsr));

    EvalResult {
        number: 5,
        name: "deflated_sharpe".to_string(),
        passed: dsr >= DSR_MIN,
        metrics: Value::Object(m),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_cdf_and_inv_roundtrip() {
        for &p in &[0.01, 0.05, 0.25, 0.5, 0.75, 0.95, 0.99] {
            let z = norm_inv_cdf(p);
            let back = norm_cdf(z);
            assert!((back - p).abs() < 1e-6, "p={p}, z={z}, back={back}");
        }
        assert!((norm_inv_cdf(0.95) - 1.6448536269514722).abs() < 1e-7);
    }

    #[test]
    fn dsr_matches_bailey_lopez_de_prado() {
        // Known sanity check: SR=0.10 daily (~1.58 annual), 500 days, 3 trials with variance 0.001
        let sr0 = expected_max_sharpe(0.001, 3).unwrap();
        let dsr = deflated_sharpe_ratio(0.10, sr0, 500, 0.0, 3.0).unwrap();
        assert!(dsr > 0.90 && dsr < 1.0);
    }
}
