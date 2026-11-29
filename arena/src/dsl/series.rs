//! Vectorized, strictly causal time-series primitives exposed to the Rhai sandbox.
//!
//! All heavy loops execute in compiled Rust rather than interpreted Rhai.

use rhai::{Dynamic, Engine, EvalAltResult, Map};

#[derive(Debug, Clone, PartialEq)]
pub struct Series(pub Vec<f64>);

impl Series {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn zeros(n: usize) -> Self {
        Self(vec![0.0; n])
    }

    pub fn ones(n: usize) -> Self {
        Self(vec![1.0; n])
    }

    pub fn fill(n: usize, v: f64) -> Self {
        Self(vec![v; n])
    }

    pub fn fillna(&self, val: f64) -> Self {
        Self(
            self.0
                .iter()
                .map(|&x| if x.is_finite() { x } else { val })
                .collect(),
        )
    }

    pub fn clamp(&self, lo: f64, hi: f64) -> Self {
        Self(
            self.0
                .iter()
                .map(|&x| if x.is_finite() { x.clamp(lo, hi) } else { f64::NAN })
                .collect(),
        )
    }

    pub fn abs(&self) -> Self {
        Self(self.0.iter().map(|&x| x.abs()).collect())
    }

    pub fn neg(&self) -> Self {
        Self(self.0.iter().map(|&x| -x).collect())
    }

    pub fn sign(&self) -> Self {
        Self(
            self.0
                .iter()
                .map(|&x| {
                    if !x.is_finite() {
                        f64::NAN
                    } else if x > 0.0 {
                        1.0
                    } else if x < 0.0 {
                        -1.0
                    } else {
                        0.0
                    }
                })
                .collect(),
        )
    }

    pub fn tanh(&self) -> Self {
        Self(self.0.iter().map(|&x| x.tanh()).collect())
    }

    pub fn sqrt(&self) -> Self {
        Self(
            self.0
                .iter()
                .map(|&x| if x >= 0.0 { x.sqrt() } else { f64::NAN })
                .collect(),
        )
    }

    pub fn ln(&self) -> Self {
        Self(
            self.0
                .iter()
                .map(|&x| if x > 0.0 { x.ln() } else { f64::NAN })
                .collect(),
        )
    }

    pub fn exp(&self) -> Self {
        Self(self.0.iter().map(|&x| x.exp()).collect())
    }

    /// Strictly causal lag (`k >= 0`). Negative shifts are forbidden (lookahead).
    pub fn lag(&self, k: i64) -> Result<Self, Box<EvalAltResult>> {
        if k < 0 {
            return Err("Negative lag/shift is forbidden (lookahead bias)".into());
        }
        let k = k as usize;
        let n = self.0.len();
        let mut out = vec![f64::NAN; n];
        if k < n {
            out[k..].copy_from_slice(&self.0[..n - k]);
        }
        Ok(Self(out))
    }

    pub fn diff(&self, k: i64) -> Result<Self, Box<EvalAltResult>> {
        if k <= 0 {
            return Err("diff period must be >= 1".into());
        }
        let k = k as usize;
        let n = self.0.len();
        let mut out = vec![f64::NAN; n];
        for i in k..n {
            out[i] = self.0[i] - self.0[i - k];
        }
        Ok(Self(out))
    }

    pub fn pct_change(&self, k: i64) -> Result<Self, Box<EvalAltResult>> {
        if k <= 0 {
            return Err("pct_change period must be >= 1".into());
        }
        let k = k as usize;
        let n = self.0.len();
        let mut out = vec![f64::NAN; n];
        for i in k..n {
            let prev = self.0[i - k];
            let curr = self.0[i];
            if prev.is_finite() && curr.is_finite() && prev != 0.0 {
                out[i] = curr / prev - 1.0;
            }
        }
        Ok(Self(out))
    }

    pub fn log_returns(&self, k: i64) -> Result<Self, Box<EvalAltResult>> {
        if k <= 0 {
            return Err("log_returns period must be >= 1".into());
        }
        let k = k as usize;
        let n = self.0.len();
        let mut out = vec![f64::NAN; n];
        for i in k..n {
            let prev = self.0[i - k];
            let curr = self.0[i];
            if prev.is_finite() && curr.is_finite() && prev > 0.0 && curr > 0.0 {
                out[i] = (curr / prev).ln();
            }
        }
        Ok(Self(out))
    }

    pub fn sma(&self, window: i64) -> Result<Self, Box<EvalAltResult>> {
        if window <= 0 {
            return Err("sma window must be >= 1".into());
        }
        let w = window as usize;
        let n = self.0.len();
        let mut out = vec![f64::NAN; n];
        let mut sum = 0.0;
        let mut valid = 0usize;
        for i in 0..n {
            if self.0[i].is_finite() {
                sum += self.0[i];
                valid += 1;
            }
            if i >= w {
                let old = self.0[i - w];
                if old.is_finite() {
                    sum -= old;
                    valid -= 1;
                }
            }
            if i + 1 >= w && valid == w {
                out[i] = sum / (w as f64);
            }
        }
        Ok(Self(out))
    }

    pub fn rolling_sum(&self, window: i64) -> Result<Self, Box<EvalAltResult>> {
        if window <= 0 {
            return Err("rolling_sum window must be >= 1".into());
        }
        let w = window as usize;
        let n = self.0.len();
        let mut out = vec![f64::NAN; n];
        let mut sum = 0.0;
        let mut valid = 0usize;
        for i in 0..n {
            if self.0[i].is_finite() {
                sum += self.0[i];
                valid += 1;
            }
            if i >= w {
                let old = self.0[i - w];
                if old.is_finite() {
                    sum -= old;
                    valid -= 1;
                }
            }
            if i + 1 >= w && valid == w {
                out[i] = sum;
            }
        }
        Ok(Self(out))
    }

    pub fn rolling_std(&self, window: i64) -> Result<Self, Box<EvalAltResult>> {
        if window <= 1 {
            return Err("rolling_std window must be >= 2".into());
        }
        let w = window as usize;
        let n = self.0.len();
        let mut out = vec![f64::NAN; n];
        for i in (w - 1)..n {
            let slice = &self.0[(i + 1 - w)..=i];
            if slice.iter().all(|v| v.is_finite()) {
                let mean = slice.iter().sum::<f64>() / (w as f64);
                let var = slice.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / ((w - 1) as f64);
                out[i] = var.sqrt();
            }
        }
        Ok(Self(out))
    }

    pub fn rolling_min(&self, window: i64) -> Result<Self, Box<EvalAltResult>> {
        if window <= 0 {
            return Err("rolling_min window must be >= 1".into());
        }
        let w = window as usize;
        let n = self.0.len();
        let mut out = vec![f64::NAN; n];
        for i in (w - 1)..n {
            let slice = &self.0[(i + 1 - w)..=i];
            if slice.iter().all(|v| v.is_finite()) {
                out[i] = slice.iter().copied().fold(f64::INFINITY, f64::min);
            }
        }
        Ok(Self(out))
    }

    pub fn rolling_max(&self, window: i64) -> Result<Self, Box<EvalAltResult>> {
        if window <= 0 {
            return Err("rolling_max window must be >= 1".into());
        }
        let w = window as usize;
        let n = self.0.len();
        let mut out = vec![f64::NAN; n];
        for i in (w - 1)..n {
            let slice = &self.0[(i + 1 - w)..=i];
            if slice.iter().all(|v| v.is_finite()) {
                out[i] = slice.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            }
        }
        Ok(Self(out))
    }

    pub fn ema(&self, span: i64) -> Result<Self, Box<EvalAltResult>> {
        if span <= 0 {
            return Err("ema span must be >= 1".into());
        }
        let alpha = 2.0 / ((span as f64) + 1.0);
        let mut out = vec![f64::NAN; self.0.len()];
        let mut prev: Option<f64> = None;
        for (i, &x) in self.0.iter().enumerate() {
            if !x.is_finite() {
                continue;
            }
            let val = match prev {
                None => x,
                Some(p) => alpha * x + (1.0 - alpha) * p,
            };
            out[i] = val;
            prev = Some(val);
        }
        Ok(Self(out))
    }

    pub fn zscore(&self, window: i64) -> Result<Self, Box<EvalAltResult>> {
        let mean = self.sma(window)?;
        let std = self.rolling_std(window)?;
        let mut out = vec![f64::NAN; self.0.len()];
        for i in 0..self.0.len() {
            let m = mean.0[i];
            let s = std.0[i];
            let x = self.0[i];
            if x.is_finite() && m.is_finite() && s.is_finite() && s > 1e-12 {
                out[i] = (x - m) / s;
            }
        }
        Ok(Self(out))
    }

    pub fn rsi(&self, window: i64) -> Result<Self, Box<EvalAltResult>> {
        if window <= 1 {
            return Err("rsi window must be >= 2".into());
        }
        let w = window as usize;
        let n = self.0.len();
        let mut out = vec![f64::NAN; n];
        if n <= w {
            return Ok(Self(out));
        }
        let mut avg_gain = 0.0;
        let mut avg_loss = 0.0;
        let mut initialized = false;
        let mut seed_count = 0usize;
        for i in 1..n {
            let prev = self.0[i - 1];
            let curr = self.0[i];
            if !prev.is_finite() || !curr.is_finite() {
                continue;
            }
            let change = curr - prev;
            let gain = change.max(0.0);
            let loss = (-change).max(0.0);
            if !initialized {
                avg_gain += gain;
                avg_loss += loss;
                seed_count += 1;
                if seed_count == w {
                    avg_gain /= w as f64;
                    avg_loss /= w as f64;
                    initialized = true;
                    out[i] = if avg_loss <= 1e-12 {
                        100.0
                    } else {
                        100.0 - 100.0 / (1.0 + avg_gain / avg_loss)
                    };
                }
            } else {
                avg_gain = (avg_gain * ((w - 1) as f64) + gain) / (w as f64);
                avg_loss = (avg_loss * ((w - 1) as f64) + loss) / (w as f64);
                out[i] = if avg_loss <= 1e-12 {
                    100.0
                } else {
                    100.0 - 100.0 / (1.0 + avg_gain / avg_loss)
                };
            }
        }
        Ok(Self(out))
    }

    pub fn ewm_vol(&self, span: i64) -> Result<Self, Box<EvalAltResult>> {
        let rets = self.pct_change(1)?;
        let sq = Series(
            rets.0
                .iter()
                .map(|&r| if r.is_finite() { r * r } else { f64::NAN })
                .collect(),
        );
        let var = sq.ema(span)?;
        Ok(var.sqrt())
    }

    pub fn cum_max(&self) -> Self {
        let mut out = vec![f64::NAN; self.0.len()];
        let mut peak = f64::NEG_INFINITY;
        for (i, &x) in self.0.iter().enumerate() {
            if x.is_finite() {
                if x > peak {
                    peak = x;
                }
                out[i] = peak;
            }
        }
        Self(out)
    }

    pub fn drawdown(&self) -> Self {
        let peak = self.cum_max();
        Self(
            self.0
                .iter()
                .zip(peak.0.iter())
                .map(|(&x, &p)| {
                    if x.is_finite() && p.is_finite() && p > 0.0 {
                        x / p - 1.0
                    } else {
                        f64::NAN
                    }
                })
                .collect(),
        )
    }

    /// Causal exponential weight damping: `w_t = alpha * target_t + (1 - alpha) * w_{t-1}`.
    pub fn damp(&self, alpha: f64) -> Result<Self, Box<EvalAltResult>> {
        if !(0.0..=1.0).contains(&alpha) || !alpha.is_finite() {
            return Err("damp alpha must be in [0, 1]".into());
        }
        let mut out = vec![0.0; self.0.len()];
        let mut prev = 0.0;
        for (i, &x) in self.0.iter().enumerate() {
            let target = if x.is_finite() { x } else { 0.0 };
            let next = alpha * target + (1.0 - alpha) * prev;
            out[i] = next;
            prev = next;
        }
        Ok(Self(out))
    }

    fn binop<F: Fn(f64, f64) -> f64>(a: &Series, b: &Series, f: F) -> Result<Self, Box<EvalAltResult>> {
        if a.0.len() != b.0.len() {
            return Err(format!(
                "Series length mismatch: {} vs {}",
                a.0.len(),
                b.0.len()
            )
            .into());
        }
        Ok(Self(
            a.0.iter().zip(b.0.iter()).map(|(&x, &y)| f(x, y)).collect(),
        ))
    }

    fn scalar_op<F: Fn(f64) -> f64>(a: &Series, f: F) -> Self {
        Self(a.0.iter().map(|&x| f(x)).collect())
    }
}

fn to_f64(d: &Dynamic) -> Result<f64, Box<EvalAltResult>> {
    if let Ok(v) = d.as_float() {
        Ok(v)
    } else if let Ok(v) = d.as_int() {
        Ok(v as f64)
    } else {
        Err(format!("Expected numeric value, got {}", d.type_name()).into())
    }
}

fn to_i64_round(d: &Dynamic) -> Result<i64, Box<EvalAltResult>> {
    if let Ok(v) = d.as_int() {
        Ok(v)
    } else if let Ok(v) = d.as_float() {
        if !v.is_finite() {
            return Err("Window/period must be finite".into());
        }
        Ok(v.round() as i64)
    } else {
        Err(format!("Expected integer window/period, got {}", d.type_name()).into())
    }
}

fn extract_series_map(map: &Map) -> Result<Vec<(String, Series)>, Box<EvalAltResult>> {
    let mut pairs = Vec::with_capacity(map.len());
    for (k, v) in map {
        let s = v
            .clone()
            .try_cast::<Series>()
            .ok_or_else(|| format!("Map entry for {k} must be a Series"))?;
        pairs.push((k.to_string(), s));
    }
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(pairs)
}

/// Normalize a `Map<symbol, Series>` so each bar's gross exposure `sum(|w|) <= max_gross`
/// and each weight is finite and clamped to `[-1, 1]`.
pub fn normalize_gross(map: Map, max_gross: f64) -> Result<Map, Box<EvalAltResult>> {
    if !max_gross.is_finite() || max_gross <= 0.0 || max_gross > 1.0 {
        return Err("max_gross must be in (0, 1]".into());
    }
    let mut pairs = extract_series_map(&map)?;
    if pairs.is_empty() {
        return Ok(Map::new());
    }
    let n = pairs[0].1.len();
    for (sym, s) in &pairs {
        if s.len() != n {
            return Err(format!("Series length mismatch for {sym}").into());
        }
    }
    for i in 0..n {
        let mut gross = 0.0;
        for (_, s) in &mut pairs {
            let v = s.0[i];
            let clean = if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 };
            s.0[i] = clean;
            gross += clean.abs();
        }
        if gross > max_gross && gross > 0.0 {
            let scale = max_gross / gross;
            for (_, s) in &mut pairs {
                s.0[i] *= scale;
            }
        }
    }
    let mut out = Map::new();
    for (sym, s) in pairs {
        out.insert(sym.into(), Dynamic::from(s));
    }
    Ok(out)
}

/// Equal-weight long all symbols where signal > 0 (gross = 1.0 when active, 0.0 when none).
pub fn equal_weight_long(map: Map) -> Result<Map, Box<EvalAltResult>> {
    let pairs = extract_series_map(&map)?;
    if pairs.is_empty() {
        return Ok(Map::new());
    }
    let n = pairs[0].1.len();
    let mut out_vecs: Vec<(String, Vec<f64>)> = pairs
        .iter()
        .map(|(sym, _)| (sym.clone(), vec![0.0; n]))
        .collect();
    for i in 0..n {
        let active: Vec<usize> = pairs
            .iter()
            .enumerate()
            .filter_map(|(idx, (_, s))| {
                let v = s.0[i];
                (v.is_finite() && v > 0.0).then_some(idx)
            })
            .collect();
        if !active.is_empty() {
            let w = 1.0 / (active.len() as f64);
            for idx in active {
                out_vecs[idx].1[i] = w;
            }
        }
    }
    let mut out = Map::new();
    for (sym, vec) in out_vecs {
        out.insert(sym.into(), Dynamic::from(Series(vec)));
    }
    Ok(out)
}

/// Cross-sectional long top_k / short bottom_k by score at each bar (total gross <= 1.0).
pub fn long_short_rank(scores: Map, top_k: i64, bottom_k: i64) -> Result<Map, Box<EvalAltResult>> {
    if top_k < 0 || bottom_k < 0 {
        return Err("top_k and bottom_k must be >= 0".into());
    }
    let top_k = top_k as usize;
    let bottom_k = bottom_k as usize;
    let pairs = extract_series_map(&scores)?;
    if pairs.is_empty() {
        return Ok(Map::new());
    }
    let n = pairs[0].1.len();
    let mut out_vecs: Vec<(String, Vec<f64>)> = pairs
        .iter()
        .map(|(sym, _)| (sym.clone(), vec![0.0; n]))
        .collect();

    for i in 0..n {
        let mut ranked: Vec<(usize, f64)> = pairs
            .iter()
            .enumerate()
            .filter_map(|(idx, (_, s))| s.0[i].is_finite().then_some((idx, s.0[i])))
            .collect();
        if ranked.len() < top_k + bottom_k || (top_k == 0 && bottom_k == 0) {
            continue;
        }
        // Deterministic sort: descending score, tie-break by symbol index.
        ranked.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        let long_budget = if bottom_k > 0 { 0.5 } else { 1.0 };
        let short_budget = if top_k > 0 { 0.5 } else { 1.0 };
        if top_k > 0 {
            let w = long_budget / (top_k as f64);
            for &(idx, _) in ranked.iter().take(top_k) {
                out_vecs[idx].1[i] = w;
            }
        }
        if bottom_k > 0 {
            let w = -short_budget / (bottom_k as f64);
            for &(idx, _) in ranked.iter().rev().take(bottom_k) {
                out_vecs[idx].1[i] = w;
            }
        }
    }

    let mut out = Map::new();
    for (sym, vec) in out_vecs {
        out.insert(sym.into(), Dynamic::from(Series(vec)));
    }
    Ok(out)
}

/// Inverse-volatility scaling of raw signal map, normalized to gross <= 1.0.
pub fn inv_vol_weight(signals: Map, vols: Map) -> Result<Map, Box<EvalAltResult>> {
    let sig_pairs = extract_series_map(&signals)?;
    let vol_pairs = extract_series_map(&vols)?;
    if sig_pairs.len() != vol_pairs.len() {
        return Err("inv_vol_weight: signals and vols must have the same symbols".into());
    }
    let mut scaled = Map::new();
    for ((sym, sig), (vsym, vol)) in sig_pairs.into_iter().zip(vol_pairs.into_iter()) {
        if sym != vsym || sig.len() != vol.len() {
            return Err("inv_vol_weight: symbol/length mismatch".into());
        }
        let values: Vec<f64> = sig
            .0
            .iter()
            .zip(vol.0.iter())
            .map(|(&s, &v)| {
                if s.is_finite() && v.is_finite() && v > 1e-8 {
                    s / v
                } else {
                    0.0
                }
            })
            .collect();
        scaled.insert(sym.into(), Dynamic::from(Series(values)));
    }
    normalize_gross(scaled, 1.0)
}

/// Exponential turnover damping applied across all symbols in a weight map.
pub fn damp_turnover(weights: Map, alpha: f64) -> Result<Map, Box<EvalAltResult>> {
    let pairs = extract_series_map(&weights)?;
    let mut out = Map::new();
    for (sym, s) in pairs {
        out.insert(sym.into(), Dynamic::from(s.damp(alpha)?));
    }
    normalize_gross(out, 1.0)
}

/// Periodic rebalancing: updates weights only every `period` bars (e.g. 5=weekly, 21=monthly on 1day),
/// holding the prior weights constant on intermediate bars to dramatically reduce turnover/friction.
pub fn rebalance_every(weights: Map, period: i64) -> Result<Map, Box<EvalAltResult>> {
    if period <= 0 {
        return Err("rebalance_every period must be >= 1".into());
    }
    let step = period as usize;
    let pairs = extract_series_map(&weights)?;
    if pairs.is_empty() {
        return Ok(Map::new());
    }
    let n = pairs[0].1.len();
    let mut out = Map::new();
    for (sym, s) in pairs {
        if s.len() != n {
            return Err(format!("Series length mismatch for {sym}").into());
        }
        let mut held = vec![0.0; n];
        let mut current = 0.0;
        for i in 0..n {
            if i % step == 0 {
                current = if s.0[i].is_finite() { s.0[i] } else { 0.0 };
            }
            held[i] = current;
        }
        out.insert(sym.into(), Dynamic::from(Series(held)));
    }
    normalize_gross(out, 1.0)
}

/// No-trade rebalance buffer band: holds current portfolio weights until total L1 drift
/// `sum(|target - held|) > threshold`, eliminating small noisy trades that bleed friction costs.
pub fn rebalance_band(weights: Map, threshold: f64) -> Result<Map, Box<EvalAltResult>> {
    if !threshold.is_finite() || threshold < 0.0 {
        return Err("rebalance_band threshold must be finite and >= 0".into());
    }
    let pairs = extract_series_map(&weights)?;
    if pairs.is_empty() {
        return Ok(Map::new());
    }
    let n = pairs[0].1.len();
    let k = pairs.len();
    for (sym, s) in &pairs {
        if s.len() != n {
            return Err(format!("Series length mismatch for {sym}").into());
        }
    }
    let mut held_cols: Vec<Vec<f64>> = vec![vec![0.0; n]; k];
    let mut current = vec![0.0_f64; k];
    for i in 0..n {
        let mut drift = 0.0_f64;
        for c in 0..k {
            let target = if pairs[c].1.0[i].is_finite() {
                pairs[c].1.0[i]
            } else {
                0.0
            };
            drift += (target - current[c]).abs();
        }
        if drift > threshold {
            for c in 0..k {
                let target = if pairs[c].1.0[i].is_finite() {
                    pairs[c].1.0[i]
                } else {
                    0.0
                };
                current[c] = target;
            }
        }
        for c in 0..k {
            held_cols[c][i] = current[c];
        }
    }
    let mut out = Map::new();
    for (c, (sym, _)) in pairs.into_iter().enumerate() {
        out.insert(sym.into(), Dynamic::from(Series(held_cols[c].clone())));
    }
    normalize_gross(out, 1.0)
}

/// Volatility-targeted portfolio scaling: scales gross exposure by `min(1.0, target_ann_vol / est_ann_vol)`.
pub fn vol_target(weights: Map, vols: Map, target_ann_vol: f64) -> Result<Map, Box<EvalAltResult>> {
    if !target_ann_vol.is_finite() || target_ann_vol <= 0.0 {
        return Err("vol_target must be > 0".into());
    }
    let w_pairs = extract_series_map(&weights)?;
    let v_pairs = extract_series_map(&vols)?;
    if w_pairs.len() != v_pairs.len() || w_pairs.is_empty() {
        return Err("vol_target: weights and vols must match and be nonempty".into());
    }
    let n = w_pairs[0].1.len();
    let k = w_pairs.len();
    let target_daily = target_ann_vol / 252.0_f64.sqrt();
    let mut scaled: Vec<Vec<f64>> = vec![vec![0.0; n]; k];
    for i in 0..n {
        // Conservative upper-bound portfolio daily vol proxy: sum(|w_j| * vol_j)
        let mut est_vol = 0.0;
        for c in 0..k {
            let w = w_pairs[c].1.0[i];
            let v = v_pairs[c].1.0[i];
            if w.is_finite() && v.is_finite() && v > 0.0 {
                est_vol += w.abs() * v;
            }
        }
        let mult = if est_vol > 1e-8 {
            (target_daily / est_vol).min(1.0)
        } else {
            0.0
        };
        for c in 0..k {
            let w = w_pairs[c].1.0[i];
            scaled[c][i] = if w.is_finite() { w * mult } else { 0.0 };
        }
    }
    let mut out = Map::new();
    for (c, (sym, _)) in w_pairs.into_iter().enumerate() {
        out.insert(sym.into(), Dynamic::from(Series(scaled[c].clone())));
    }
    normalize_gross(out, 1.0)
}

pub fn register_series_api(engine: &mut Engine) {
    engine.register_type_with_name::<Series>("Series");

    // Constructors
    engine.register_fn("zeros", |n: i64| -> Result<Series, Box<EvalAltResult>> {
        if n < 0 || n > 2_000_000 {
            return Err("Invalid series length".into());
        }
        Ok(Series::zeros(n as usize))
    });
    engine.register_fn("ones", |n: i64| -> Result<Series, Box<EvalAltResult>> {
        if n < 0 || n > 2_000_000 {
            return Err("Invalid series length".into());
        }
        Ok(Series::ones(n as usize))
    });
    engine.register_fn("fill", |n: i64, v: Dynamic| -> Result<Series, Box<EvalAltResult>> {
        if n < 0 || n > 2_000_000 {
            return Err("Invalid series length".into());
        }
        Ok(Series::fill(n as usize, to_f64(&v)?))
    });

    // Inspection
    engine.register_fn("len", |s: &mut Series| s.len() as i64);
    engine.register_fn("get", |s: &mut Series, idx: i64| -> Result<f64, Box<EvalAltResult>> {
        if idx < 0 || (idx as usize) >= s.len() {
            return Err("Series index out of bounds".into());
        }
        Ok(s.0[idx as usize])
    });

    // Elementwise transforms
    engine.register_fn("fillna", |s: &mut Series, v: Dynamic| -> Result<Series, Box<EvalAltResult>> {
        Ok(s.fillna(to_f64(&v)?))
    });
    engine.register_fn(
        "clamp",
        |s: &mut Series, lo: Dynamic, hi: Dynamic| -> Result<Series, Box<EvalAltResult>> {
            Ok(s.clamp(to_f64(&lo)?, to_f64(&hi)?))
        },
    );
    engine.register_fn("abs", |s: &mut Series| s.abs());
    engine.register_fn("neg", |s: &mut Series| s.neg());
    engine.register_fn("-", |s: Series| s.neg());
    engine.register_fn("sign", |s: &mut Series| s.sign());
    engine.register_fn("tanh", |s: &mut Series| s.tanh());
    engine.register_fn("sqrt", |s: &mut Series| s.sqrt());
    engine.register_fn("ln", |s: &mut Series| s.ln());
    engine.register_fn("exp", |s: &mut Series| s.exp());

    // Operators Series <-> Series
    engine.register_fn("+", |a: Series, b: Series| Series::binop(&a, &b, |x, y| x + y));
    engine.register_fn("-", |a: Series, b: Series| Series::binop(&a, &b, |x, y| x - y));
    engine.register_fn("*", |a: Series, b: Series| Series::binop(&a, &b, |x, y| x * y));
    engine.register_fn("/", |a: Series, b: Series| {
        Series::binop(&a, &b, |x, y| if y.abs() > 1e-12 { x / y } else { f64::NAN })
    });
    engine.register_fn("add", |a: &mut Series, b: Series| Series::binop(a, &b, |x, y| x + y));
    engine.register_fn("sub", |a: &mut Series, b: Series| Series::binop(a, &b, |x, y| x - y));
    engine.register_fn("mul", |a: &mut Series, b: Series| Series::binop(a, &b, |x, y| x * y));
    engine.register_fn("div", |a: &mut Series, b: Series| {
        Series::binop(a, &b, |x, y| if y.abs() > 1e-12 { x / y } else { f64::NAN })
    });

    // Operators Series <-> Scalar (float & int)
    engine.register_fn("+", |a: Series, b: f64| Series::scalar_op(&a, |x| x + b));
    engine.register_fn("+", |a: f64, b: Series| Series::scalar_op(&b, |x| a + x));
    engine.register_fn("+", |a: Series, b: i64| Series::scalar_op(&a, |x| x + b as f64));
    engine.register_fn("+", |a: i64, b: Series| Series::scalar_op(&b, |x| a as f64 + x));
    engine.register_fn("-", |a: Series, b: f64| Series::scalar_op(&a, |x| x - b));
    engine.register_fn("-", |a: f64, b: Series| Series::scalar_op(&b, |x| a - x));
    engine.register_fn("-", |a: Series, b: i64| Series::scalar_op(&a, |x| x - b as f64));
    engine.register_fn("-", |a: i64, b: Series| Series::scalar_op(&b, |x| a as f64 - x));
    engine.register_fn("*", |a: Series, b: f64| Series::scalar_op(&a, |x| x * b));
    engine.register_fn("*", |a: f64, b: Series| Series::scalar_op(&b, |x| a * x));
    engine.register_fn("*", |a: Series, b: i64| Series::scalar_op(&a, |x| x * b as f64));
    engine.register_fn("*", |a: i64, b: Series| Series::scalar_op(&b, |x| a as f64 * x));
    engine.register_fn("/", |a: Series, b: f64| {
        Series::scalar_op(&a, |x| if b.abs() > 1e-12 { x / b } else { f64::NAN })
    });
    engine.register_fn("/", |a: Series, b: i64| {
        let bf = b as f64;
        Series::scalar_op(&a, |x| if bf.abs() > 1e-12 { x / bf } else { f64::NAN })
    });
    engine.register_fn("/", |a: f64, b: Series| {
        Series::scalar_op(&b, |x| if x.abs() > 1e-12 { a / x } else { f64::NAN })
    });

    // Comparisons returning 1.0 / 0.0 mask Series (NaN propagates as 0.0 so filters stay safe)
    engine.register_fn("gt", |a: &mut Series, b: Series| {
        Series::binop(a, &b, |x, y| if x.is_finite() && y.is_finite() && x > y { 1.0 } else { 0.0 })
    });
    engine.register_fn("lt", |a: &mut Series, b: Series| {
        Series::binop(a, &b, |x, y| if x.is_finite() && y.is_finite() && x < y { 1.0 } else { 0.0 })
    });
    engine.register_fn("gt_val", |a: &mut Series, v: Dynamic| -> Result<Series, Box<EvalAltResult>> {
        let t = to_f64(&v)?;
        Ok(Series::scalar_op(a, |x| if x.is_finite() && x > t { 1.0 } else { 0.0 }))
    });
    engine.register_fn("lt_val", |a: &mut Series, v: Dynamic| -> Result<Series, Box<EvalAltResult>> {
        let t = to_f64(&v)?;
        Ok(Series::scalar_op(a, |x| if x.is_finite() && x < t { 1.0 } else { 0.0 }))
    });
    engine.register_fn("gte_val", |a: &mut Series, v: Dynamic| -> Result<Series, Box<EvalAltResult>> {
        let t = to_f64(&v)?;
        Ok(Series::scalar_op(a, |x| if x.is_finite() && x >= t { 1.0 } else { 0.0 }))
    });
    engine.register_fn("lte_val", |a: &mut Series, v: Dynamic| -> Result<Series, Box<EvalAltResult>> {
        let t = to_f64(&v)?;
        Ok(Series::scalar_op(a, |x| if x.is_finite() && x <= t { 1.0 } else { 0.0 }))
    });
    engine.register_fn("where_cond", |cond: Series, a: Series, b: Series| -> Result<Series, Box<EvalAltResult>> {
        if cond.len() != a.len() || a.len() != b.len() {
            return Err("where_cond: series lengths must match".into());
        }
        Ok(Series(
            (0..cond.len())
                .map(|i| if cond.0[i].is_finite() && cond.0[i] > 0.0 { a.0[i] } else { b.0[i] })
                .collect(),
        ))
    });
    engine.register_fn("crossover", |fast: Series, slow: Series| -> Result<Series, Box<EvalAltResult>> {
        Series::binop(&fast, &slow, |f, s| {
            if !f.is_finite() || !s.is_finite() {
                0.0
            } else if f > s {
                1.0
            } else if f < s {
                -1.0
            } else {
                0.0
            }
        })
    });

    // Causal rolling indicators (accepting int or float windows cleanly for jittered params!)
    engine.register_fn("lag", |s: &mut Series, k: Dynamic| s.lag(to_i64_round(&k)?));
    engine.register_fn("shift", |s: &mut Series, k: Dynamic| s.lag(to_i64_round(&k)?));
    engine.register_fn("diff", |s: &mut Series, k: Dynamic| s.diff(to_i64_round(&k)?));
    engine.register_fn("pct_change", |s: &mut Series, k: Dynamic| s.pct_change(to_i64_round(&k)?));
    engine.register_fn("returns", |s: &mut Series, k: Dynamic| s.pct_change(to_i64_round(&k)?));
    engine.register_fn("log_returns", |s: &mut Series, k: Dynamic| s.log_returns(to_i64_round(&k)?));
    engine.register_fn("sma", |s: &mut Series, w: Dynamic| s.sma(to_i64_round(&w)?));
    engine.register_fn("rolling_mean", |s: &mut Series, w: Dynamic| s.sma(to_i64_round(&w)?));
    engine.register_fn("rolling_sum", |s: &mut Series, w: Dynamic| s.rolling_sum(to_i64_round(&w)?));
    engine.register_fn("rolling_std", |s: &mut Series, w: Dynamic| s.rolling_std(to_i64_round(&w)?));
    engine.register_fn("rolling_min", |s: &mut Series, w: Dynamic| s.rolling_min(to_i64_round(&w)?));
    engine.register_fn("rolling_max", |s: &mut Series, w: Dynamic| s.rolling_max(to_i64_round(&w)?));
    engine.register_fn("ema", |s: &mut Series, w: Dynamic| s.ema(to_i64_round(&w)?));
    engine.register_fn("zscore", |s: &mut Series, w: Dynamic| s.zscore(to_i64_round(&w)?));
    engine.register_fn("rsi", |s: &mut Series, w: Dynamic| s.rsi(to_i64_round(&w)?));
    engine.register_fn("ewm_vol", |s: &mut Series, w: Dynamic| s.ewm_vol(to_i64_round(&w)?));
    engine.register_fn("cum_max", |s: &mut Series| s.cum_max());
    engine.register_fn("drawdown", |s: &mut Series| s.drawdown());
    engine.register_fn("damp", |s: &mut Series, a: Dynamic| s.damp(to_f64(&a)?));

    // Portfolio / cross-sectional helpers
    engine.register_fn("normalize_gross", |m: Map, g: Dynamic| -> Result<Map, Box<EvalAltResult>> {
        normalize_gross(m, to_f64(&g)?)
    });
    engine.register_fn("normalize_gross", |m: Map| normalize_gross(m, 1.0));
    engine.register_fn("equal_weight_long", equal_weight_long);
    engine.register_fn(
        "long_short_rank",
        |m: Map, top: Dynamic, bot: Dynamic| long_short_rank(m, to_i64_round(&top)?, to_i64_round(&bot)?),
    );
    engine.register_fn("inv_vol_weight", inv_vol_weight);
    engine.register_fn("damp_turnover", |m: Map, a: Dynamic| -> Result<Map, Box<EvalAltResult>> {
        damp_turnover(m, to_f64(&a)?)
    });
    engine.register_fn("rebalance_every", |m: Map, p: Dynamic| -> Result<Map, Box<EvalAltResult>> {
        rebalance_every(m, to_i64_round(&p)?)
    });
    engine.register_fn("rebalance_band", |m: Map, th: Dynamic| -> Result<Map, Box<EvalAltResult>> {
        rebalance_band(m, to_f64(&th)?)
    });
    engine.register_fn("vol_target", |m: Map, v: Map, tv: Dynamic| -> Result<Map, Box<EvalAltResult>> {
        vol_target(m, v, to_f64(&tv)?)
    });
}
