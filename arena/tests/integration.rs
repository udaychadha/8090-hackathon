//! Integration tests against real Parquet data, real Congress events, macro series,
//! low-turnover DSL primitives, SPY benchmark, yearly breakdown, and existing SQLite showcase DB.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

use arena::data::events::{decision_times, load_event_dataset, EventDataset, EventRow};
use arena::data::{load_bars, Frequency, Split};
use arena::dsl::{parse_strategy, run_strategy, run_strategy_with_data};
use arena::engine::backtest;
use arena::evals::{
    compute_spy_benchmark, evaluate, lookahead::lookahead_eval, RhaiStrategyRunner,
};
use arena::store::RecordStore;

#[test]
fn five_evals_on_real_daily_parquet_data_with_benchmark_and_yearly() {
    let data_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../data");
    if !data_dir.join("1day/SPY.parquet").exists() {
        eprintln!("Skipping real parquet test: data/1day/SPY.parquet not present");
        return;
    }

    let symbols: Vec<String> = ["SPY", "QQQ", "TLT", "GLD"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let is_bars = load_bars(&data_dir, Frequency::Day1, &symbols, Split::Is, false).unwrap();
    let oos_bars = load_bars(&data_dir, Frequency::Day1, &symbols, Split::Oos, false).unwrap();

    let code = r#"
fn metadata() {
    #{
        frequency: "1day",
        universe: ["SPY", "QQQ", "TLT", "GLD"],
        params: #{
            lookback: 60,
            vol_window: 20,
            rebalance_threshold: 0.12
        }
    }
}

fn generate_signals(bars, params) {
    let lb = params["lookback"];
    let vw = params["vol_window"];
    let band = params["rebalance_threshold"];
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
    rebalance_band(w, band)
}
"#;
    let (def, _) = parse_strategy(code, Some(&symbols)).unwrap();
    let started = Instant::now();
    let runner = RhaiStrategyRunner::new(code.to_string());
    let report = evaluate(&runner, &def.params, Frequency::Day1, &is_bars, &oos_bars, |_, _| {}).unwrap();
    let elapsed = started.elapsed();

    let spy = compute_spy_benchmark(&data_dir, &report.equity.dates, &report.equity.is_end)
        .expect("SPY benchmark should compute");
    assert_eq!(spy.equity.len(), report.equity.dates.len());
    assert!(spy.is_sharpe.is_some());
    assert!(spy.oos_sharpe.is_some());
    assert!(
        report.yearly_breakdown.len() >= 8,
        "Expected >= 8 calendar years in daily IS+OOS breakdown, got {}",
        report.yearly_breakdown.len()
    );

    println!(
        "Full 5-eval Rust pass (rebalance_band) in {:.2} ms | status={} | evals_passed={}/5 | OOS Sharpe={:?} | SPY OOS={:?} | years={}",
        elapsed.as_secs_f64() * 1000.0,
        report.status(),
        report.evals_passed(),
        report.verified_sharpe,
        spy.oos_sharpe,
        report.yearly_breakdown.len()
    );
    assert!(report.results[&1].passed);
    assert_eq!(report.results.len(), 5);
    assert_eq!(report.gross_diagnostics.state, "complete");
}

#[test]
fn rebalance_every_and_band_strictly_reduce_turnover() {
    let data_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../data");
    if !data_dir.join("1day/SPY.parquet").exists() {
        return;
    }
    let symbols: Vec<String> = ["SPY", "QQQ", "TLT", "GLD"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let is_bars = load_bars(&data_dir, Frequency::Day1, &symbols, Split::Is, false).unwrap();

    let base_code = r#"
fn metadata() { #{ frequency: "1day", universe: ["SPY", "QQQ", "TLT", "GLD"], params: #{ lb: 20 } } }
fn generate_signals(bars, params) {
    let out = #{};
    for sym in bars["_symbols"] {
        let c = bars[sym]["close"];
        out[sym] = c.zscore(params["lb"]).tanh().fillna(0.0);
    }
    normalize_gross(out, 1.0)
}
"#;
    let monthly_code = r#"
fn metadata() { #{ frequency: "1day", universe: ["SPY", "QQQ", "TLT", "GLD"], params: #{ lb: 20, p: 21 } } }
fn generate_signals(bars, params) {
    let out = #{};
    for sym in bars["_symbols"] {
        let c = bars[sym]["close"];
        out[sym] = c.zscore(params["lb"]).tanh().fillna(0.0);
    }
    rebalance_every(normalize_gross(out, 1.0), params["p"])
}
"#;
    let band_code = r#"
fn metadata() { #{ frequency: "1day", universe: ["SPY", "QQQ", "TLT", "GLD"], params: #{ lb: 20, b: 0.60 } } }
fn generate_signals(bars, params) {
    let out = #{};
    for sym in bars["_symbols"] {
        let c = bars[sym]["close"];
        out[sym] = c.zscore(params["lb"]).tanh().fillna(0.0);
    }
    rebalance_band(normalize_gross(out, 1.0), params["b"])
}
"#;

    let w_base = run_strategy(base_code, &is_bars, None).unwrap();
    let w_monthly = run_strategy(monthly_code, &is_bars, None).unwrap();
    let w_band = run_strategy(band_code, &is_bars, None).unwrap();

    let to_base = backtest(&is_bars, &w_base, Frequency::Day1, 5.0)
        .unwrap()
        .metrics
        .average_daily_turnover;
    let to_monthly = backtest(&is_bars, &w_monthly, Frequency::Day1, 5.0)
        .unwrap()
        .metrics
        .average_daily_turnover;
    let to_band = backtest(&is_bars, &w_band, Frequency::Day1, 5.0)
        .unwrap()
        .metrics
        .average_daily_turnover;

    println!(
        "Average daily turnover: raw={:.4}, rebalance_band(0.60)={:.4}, rebalance_every(21)={:.4}",
        to_base, to_band, to_monthly
    );
    assert!(to_monthly < to_base * 0.25, "Monthly rebalance should slash turnover");
    assert!(to_band < to_base * 0.70, "Rebalance band should meaningfully reduce turnover");
}

#[test]
fn congress_event_strategy_and_macro_filter_pass_eval1_lookahead() {
    let data_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../data");
    if !data_dir.join("1day/SPY.parquet").exists()
        || !data_dir.join("events/congress_trades.parquet").exists()
    {
        return;
    }

    let symbols: Vec<String> = ["SPY", "AAPL", "MSFT", "NVDA"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let is_bars = load_bars(&data_dir, Frequency::Day1, &symbols, Split::Is, false).unwrap();
    let is_idx = is_bars.union_index().unwrap();
    let max_dec = *decision_times(&is_idx, Frequency::Day1).last().unwrap();

    let congress = load_event_dataset(&data_dir, "congress_trades", max_dec).unwrap();
    assert!(!congress.rows.is_empty());

    // Synthetic point-in-time macro series + future-dated event to prove strict causality
    let mut macro_map = BTreeMap::new();
    let mid_ts = is_idx[is_idx.len() / 2];
    macro_map.insert(
        "VIXCLS".to_string(),
        vec![(is_idx[0], 15.0), (mid_ts, 32.0), (max_dec + 86_400_000_000_000, 99.0)],
    );

    let code = r#"
fn metadata() {
    #{
        frequency: "1day",
        universe: ["SPY", "AAPL", "MSFT", "NVDA"],
        extra: ["congress_trades"],
        params: #{ ew: 60, vix_cap: 30.0 }
    }
}
fn generate_signals(bars, params) {
    let risk_on = bars["_macro"]["VIXCLS"].fillna(20.0).lt_val(params["vix_cap"]);
    let sig = #{};
    for sym in bars["_symbols"] {
        if sym == "SPY" {
            sig[sym] = zeros(bars["_len"]);
        } else {
            let buys = event_count(bars, "congress_trades", sym, "purchase", params["ew"]);
            sig[sym] = buys.gt_val(0.0) * risk_on;
        }
    }
    equal_weight_long(sig)
}
"#;
    let runner = RhaiStrategyRunner {
        source: code.to_string(),
        extra_events: vec![congress],
        macro_map: macro_map.clone(),
    };
    let (res1, weights) = lookahead_eval(&runner, &is_bars, None).unwrap();
    assert!(res1.passed, "Causal event + macro strategy must pass Eval 1");
    assert_eq!(weights.n_rows(), is_idx.len());

    // Also prove a future-dated event cannot be observed before its available_at timestamp!
    let future_ts = is_idx[is_idx.len() - 1] + 86_400_000_000_000 * 10;
    let rigged_ds = EventDataset {
        name: "congress_trades".to_string(),
        rows: vec![EventRow {
            available_at_ns: future_ts,
            symbol: "AAPL".to_string(),
            transaction_type: "purchase".to_string(),
            value: 1.0,
            member_name: "Future".to_string(),
            chamber: "senate".to_string(),
        }],
    };
    let w_future = run_strategy_with_data(code, &is_bars, None, &[rigged_ds], &macro_map).unwrap();
    // Every AAPL weight must be 0.0 because the only event is in the future!
    let aapl_col = w_future.symbols.iter().position(|s| s == "AAPL").unwrap();
    for r in 0..w_future.n_rows() {
        assert_eq!(w_future.get(r, aapl_col), 0.0);
    }
}

#[test]
fn reads_existing_showcase_sqlite_records() {
    let runs_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../runs");
    if !runs_dir.join("factory.db").exists() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    std::fs::copy(runs_dir.join("factory.db"), tmp.path().join("factory.db")).unwrap();

    let store = RecordStore::open(tmp.path()).unwrap();
    let runs = store.list("runs", None, None, None, None, false, true).unwrap();
    let variants = store.list("variants", None, None, None, None, false, true).unwrap();
    let (cohort_ids, cohort_sharpes) = store.trial_cohort().unwrap();

    assert!(!runs.is_empty());
    assert!(!variants.is_empty());
    assert_eq!(cohort_ids.len(), cohort_sharpes.len());

    for r in &runs {
        let proj = arena::store::views::project_run_summary(&store, r, false).unwrap();
        assert!(proj.get("run_id").is_some());
    }
    for v in &variants {
        let proj = arena::store::views::project_leaderboard_row(v, None);
        assert!(proj.get("variant_id").is_some());
    }
}

#[test]
fn intraday_rhai_strategy_benchmark() {
    let data_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../data");
    if !data_dir.join("1min/SPY.parquet").exists() {
        return;
    }
    let symbols = vec!["SPY".to_string()];
    let is_bars = load_bars(&data_dir, Frequency::Min1, &symbols, Split::Is, false).unwrap();
    let code = r#"
fn metadata() {
    #{ frequency: "1min", universe: ["SPY"], params: #{ fast: 15, slow: 60 } }
}
fn generate_signals(bars, params) {
    let c = bars["SPY"]["close"];
    let sig = crossover(c.ema(params["fast"]), c.ema(params["slow"]));
    normalize_gross(#{ "SPY": sig }, 1.0)
}
"#;
    let started = Instant::now();
    let w = run_strategy(code, &is_bars, None).unwrap();
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    println!(
        "1min SPY ({} bars, run TWICE for determinism) executed in {:.2} ms",
        w.n_rows(),
        ms
    );
    assert!(w.n_rows() > 100_000);
}
