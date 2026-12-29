//! End-to-end deterministic factory orchestrator.
//!
//! Flow:
//!   PDF bytes / StrategySpec -> Data check (IS + OOS) -> 3 parallel Workers (A/B/C)
//!   -> Bug-only self-heal (max 3; syntax/runtime/contract/inactive/lookahead ONLY)
//!   -> Deterministic Evals 1-5 + Global DSR Cohort + 0-bps Gross Diagnostics
//!   -> Fixed-wording Critic -> SQLite + SSE events.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Instant;

use serde_json::{json, Value};
use uuid::Uuid;

use crate::agents::critic::run_critic;
use crate::agents::extractor::extract_paper_spec;
use crate::agents::spec::StrategySpec;
use crate::agents::worker::{generate_variant_code, repair_variant_code, LANES, MAX_HEAL_ATTEMPTS};
use crate::data::events::{decision_times, load_event_dataset, load_macro_map, EventDataset};
use crate::data::{load_bars, BarsMap, Split};
use crate::dsl::{
    check_is_activity, params_to_json, parse_strategy, run_strategy_with_data, DslError,
};
use crate::evals::gross::{finalize_for_status, pending_diagnostics};
use crate::evals::lookahead::{lookahead_eval, LookaheadError};
use crate::evals::{
    compute_excess_oos_sharpe, compute_spy_benchmark, evaluate, EvalReport, RhaiStrategyRunner,
};
use crate::llm::{CompletionUsage, LlmClient, RunCredentials};
use crate::store::RecordStore;

pub enum RunInput {
    Spec(StrategySpec),
    Pdf { bytes: Vec<u8>, filename: String },
}

pub struct RunContext {
    pub root: PathBuf,
    pub data_dir: PathBuf,
    pub store: RecordStore,
    pub llm: LlmClient,
    pub creds: RunCredentials,
}

struct LaneOutcome {
    lane: String,
    variant_id: String,
    code: Option<String>,
    params_json: Option<Value>,
    status: String,
    evals_passed: usize,
    reached_eval_2: bool,
    report: Option<EvalReport>,
    usages: Vec<CompletionUsage>,
    notes: Vec<String>,
}

/// Reserve a run record immediately so `POST /api/runs` can return 202 with `run_id`.
pub fn reserve_run(
    store: &RecordStore,
    upload_name: Option<&str>,
    source_spec: Option<&StrategySpec>,
) -> Result<String, crate::store::StoreError> {
    let run_id = format!("r_{}", &Uuid::new_v4().simple().to_string()[..12]);
    let submission = upload_name.map(|name| {
        json!({
            "kind": if source_spec.is_some() { "described" } else { "pdf" },
            "upload_name": name,
        })
    });
    let summary = json!({
        "run_id": run_id,
        "status": "RUNNING",
        "submission": submission,
        "source": Value::Null,
        "variants": [],
        "data_needs": [],
    });
    store.put("runs", &run_id, &run_id, summary)?;
    Ok(run_id)
}

/// Execute the complete factory pipeline for a reserved `run_id`.
pub async fn execute_run(ctx: RunContext, run_id: String, input: RunInput) {
    let started = Instant::now();
    let mut usages: Vec<CompletionUsage> = Vec::new();

    let mut run_record = ctx
        .store
        .get("runs", &run_id, true)
        .ok()
        .flatten()
        .unwrap_or_else(|| json!({"run_id": run_id, "status": "RUNNING", "variants": [], "data_needs": []}));

    // Step 1: Resolve StrategySpec (either from PDF extractor or described English spec)
    let spec: StrategySpec = match input {
        RunInput::Spec(s) => {
            let _ = ctx.store.emit_event(
                &run_id,
                "intake",
                "passed",
                &format!("Strategy specification validated: {}", s.title),
                None,
                json!({"source_kind": s.source_kind, "test_type": s.test_type}),
            );
            s
        }
        RunInput::Pdf { bytes, filename } => {
            let _ = ctx.store.emit_event(
                &run_id,
                "extract",
                "started",
                &format!("Extracting specification from {filename}"),
                None,
                json!({}),
            );
            let extractor_creds = match ctx.creds.for_role("extractor") {
                Ok(c) => c,
                Err(err) => {
                    fail_run(&ctx.store, &run_id, run_record, "ConfigError", &err.to_string(), usages, started);
                    return;
                }
            };
            match extract_paper_spec(&ctx.llm, &extractor_creds, &ctx.data_dir, &bytes, &filename).await {
                Ok((s, u)) => {
                    usages.push(u);
                    let _ = ctx.store.emit_event(
                        &run_id,
                        "extract",
                        "passed",
                        &format!("StrategySpec extracted: {}", s.title),
                        None,
                        json!({"title": s.title, "frequency": s.frequency}),
                    );
                    s
                }
                Err(err) => {
                    fail_run(&ctx.store, &run_id, run_record, "ExtractionError", &err.to_string(), usages, started);
                    return;
                }
            }
        }
    };

    // Persist Source record
    let source_record = json!({
        "source_id": spec.paper_id,
        "title": spec.title,
        "source_kind": spec.source_kind,
        "spec": spec,
        "provenance": {},
    });
    let _ = ctx
        .store
        .put("sources", &spec.paper_id, &run_id, source_record.clone());
    if let Some(obj) = run_record.as_object_mut() {
        obj.insert("source".into(), source_record);
        obj.insert("source_id".into(), json!(spec.paper_id));
    }
    let _ = ctx.store.put("runs", &run_id, &run_id, run_record.clone());

    // Step 2: Data check (IS and OOS loaded by trusted harness; workers NEVER see OOS!)
    let _ = ctx.store.emit_event(
        &run_id,
        "data",
        "started",
        &format!(
            "Loading {} bars for {} symbols ({})",
            spec.frequency.as_str(),
            spec.universe.len(),
            spec.universe.join(", ")
        ),
        None,
        json!({"frequency": spec.frequency, "universe": spec.universe}),
    );

    let is_bars = match load_bars(&ctx.data_dir, spec.frequency, &spec.universe, Split::Is, false) {
        Ok(b) => b,
        Err(err) => {
            let need = json!({
                "id": format!("{run_id}_bars"),
                "kind": "price_bars",
                "name": format!("Missing {} price bars", spec.frequency.as_str()),
                "symbols": spec.universe,
                "frequency": spec.frequency,
                "start": Value::Null,
                "end": Value::Null,
                "status": "unavailable",
                "provider": Value::Null,
                "candidates": [],
            });
            let _ = ctx.store.put("data_needs", &format!("{run_id}_bars"), &run_id, need.clone());
            let _ = ctx.store.emit_event(&run_id, "data", "failed", &err.to_string(), None, json!({}));
            if let Some(obj) = run_record.as_object_mut() {
                obj.insert("status".into(), json!("BLOCKED_DATA"));
                obj.insert("data_needs".into(), json!([need]));
                obj.insert("wall_seconds".into(), json!(started.elapsed().as_secs_f64()));
            }
            let _ = ctx.store.put("runs", &run_id, &run_id, run_record);
            let _ = ctx.store.emit_event(&run_id, "done", "failed", "Run blocked: required market data unavailable", None, json!({}));
            return;
        }
    };

    let oos_bars = match load_bars(&ctx.data_dir, spec.frequency, &spec.universe, Split::Oos, false) {
        Ok(b) => b,
        Err(err) => {
            fail_run(&ctx.store, &run_id, run_record, "DataError", &err.to_string(), usages, started);
            return;
        }
    };

    let _ = ctx.store.emit_event(
        &run_id,
        "data",
        "passed",
        &format!(
            "Loaded validated IS & OOS {} bars for {} symbols (HOLDOUT sealed)",
            spec.frequency.as_str(),
            spec.universe.len()
        ),
        None,
        json!({}),
    );

    // Pre-create RUNNING variant placeholders for live UI progress
    for &(lane, _) in &LANES {
        let vid = format!("{run_id}_{lane}");
        let placeholder = json!({
            "variant_id": vid,
            "run_id": run_id,
            "source_id": spec.paper_id,
            "source_title": spec.title,
            "source_kind": spec.source_kind,
            "variant": lane,
            "test_type": spec.test_type,
            "frequency": spec.frequency,
            "claimed_sharpe": spec.claimed_sharpe(),
            "verified_sharpe": Value::Null,
            "break_even_bps": Value::Null,
            "evals_passed": 0,
            "status": "RUNNING",
            "profile": "default",
            "default_status": "RUNNING",
            "default_evals_passed": 0,
            "days_traded": Value::Null,
            "notes": spec.data_notes,
            "reached_eval_2": false,
            "gross_diagnostics": pending_diagnostics(),
        });
        let _ = ctx.store.put("variants", &vid, &run_id, placeholder);
    }

    // Load strictly available_at-gated macro series + any declared extra event datasets.
    let oos_max_dec = oos_bars
        .union_index()
        .ok()
        .and_then(|idx| decision_times(&idx, spec.frequency).last().copied())
        .unwrap_or(i64::MAX);
    let macro_map = load_macro_map(&ctx.data_dir, oos_max_dec);
    let mut extra_events: Vec<EventDataset> = Vec::new();
    for ds_name in &spec.extra {
        if let Ok(ds) = load_event_dataset(&ctx.data_dir, ds_name, oos_max_dec) {
            extra_events.push(ds);
        }
    }

    // Step 3: Run 3 worker lanes (A, B, C) in parallel!
    let (out_a, out_b, out_c) = tokio::join!(
        run_lane(&ctx, &run_id, &spec, "A", LANES[0].1, &is_bars, &oos_bars, &extra_events, &macro_map),
        run_lane(&ctx, &run_id, &spec, "B", LANES[1].1, &is_bars, &oos_bars, &extra_events, &macro_map),
        run_lane(&ctx, &run_id, &spec, "C", LANES[2].1, &is_bars, &oos_bars, &extra_events, &macro_map),
    );
    let mut outcomes = vec![out_a, out_b, out_c];
    for o in &mut outcomes {
        usages.append(&mut o.usages);
    }

    // Step 4: Global Eval 5 Deflated Sharpe Ratio across ALL non-void, non-control variants
    // that reached Eval 2 across all retained runs + this run's variants.
    let mut cohort_map: BTreeMap<String, Option<f64>> = BTreeMap::new();
    if let Ok((existing_ids, existing_sharpes)) = ctx.store.trial_cohort() {
        for (id, sr) in existing_ids.into_iter().zip(existing_sharpes.into_iter()) {
            cohort_map.insert(id, sr);
        }
    }
    for o in &outcomes {
        if o.reached_eval_2 {
            let sr = o.report.as_ref().and_then(|r| r.oos_daily_sharpe);
            cohort_map.insert(o.variant_id.clone(), sr);
        }
    }
    let cohort_ids: Vec<String> = cohort_map.keys().cloned().collect();
    let cohort_sharpes: Vec<Option<f64>> = cohort_map.values().copied().collect();

    // Finalize each variant with global Eval 5, gross diagnostics, and fixed-wording Critic
    for o in &mut outcomes {
        if let Some(report) = o.report.take() {
            let scored = report.with_deflated(&cohort_sharpes, Some(&cohort_ids));
            let res5 = &scored.results[&5];
            let _ = ctx.store.emit_event(
                &run_id,
                "eval",
                if res5.passed { "passed" } else { "failed" },
                &format!(
                    "Eval 5 (Deflated Sharpe) {} against N={} global trials",
                    if res5.passed { "passed" } else { "failed" },
                    cohort_ids.len().max(crate::config::DSR_MIN_TRIALS)
                ),
                Some(&o.lane),
                json!({"eval": 5, "passed": res5.passed, "dsr": res5.metrics.get("dsr")}),
            );
            o.status = scored.status();
            o.evals_passed = scored.evals_passed();
            o.report = Some(scored);
        }

        // Fixed-wording Critic (qualitative review topics only)
        let _ = ctx.store.emit_event(
            &run_id,
            "critic",
            "started",
            "Selecting qualitative review topics",
            Some(&o.lane),
            json!({}),
        );
        let critique_text = match ctx.creds.for_role("critic") {
            Ok(critic_creds) => match run_critic(&ctx.llm, &critic_creds, &spec, &o.lane).await {
                Ok((text, u)) => {
                    usages.push(u);
                    let _ = ctx.store.emit_event(
                        &run_id,
                        "critic",
                        "passed",
                        "Qualitative review topics recorded",
                        Some(&o.lane),
                        json!({}),
                    );
                    Some(text)
                }
                Err(_) => {
                    let _ = ctx.store.emit_event(
                        &run_id,
                        "critic",
                        "info",
                        "Qualitative review skipped",
                        Some(&o.lane),
                        json!({}),
                    );
                    None
                }
            },
            Err(_) => {
                let _ = ctx.store.emit_event(
                    &run_id,
                    "critic",
                    "info",
                    "Qualitative review skipped (critic model not configured)",
                    Some(&o.lane),
                    json!({}),
                );
                None
            }
        };

        if let Some(ref ctext) = critique_text {
            let cid = format!("{}_critic", o.variant_id);
            let _ = ctx.store.put(
                "critiques",
                &cid,
                &run_id,
                json!({
                    "id": cid,
                    "run_id": run_id,
                    "source_id": spec.paper_id,
                    "variant": o.lane,
                    "text": ctext,
                }),
            );
        }

        // Persist individual eval results and complete Variant record
        let mut eval_values = Vec::new();
        let (verified_sharpe, break_even_bps, days_traded, equity, activity, cost_sharpes, oos_daily_sharpe, gross_diag) =
            if let Some(ref rep) = o.report {
                for (&num, ev) in &rep.results {
                    let eid = format!("{}_eval_{num}", o.variant_id);
                    let ev_json = json!({
                        "id": eid,
                        "run_id": run_id,
                        "source_id": spec.paper_id,
                        "variant": o.lane,
                        "number": ev.number,
                        "name": ev.name,
                        "passed": ev.passed,
                        "metrics": ev.metrics,
                    });
                    let _ = ctx.store.put("eval_results", &eid, &run_id, ev_json);
                    eval_values.push(json!({
                        "number": ev.number,
                        "name": ev.name,
                        "passed": ev.passed,
                        "metrics": ev.metrics,
                    }));
                }
                let diag = finalize_for_status(Some(rep.gross_diagnostics.clone()), &o.status);
                (
                    rep.verified_sharpe,
                    rep.break_even_bps,
                    Some(rep.is_activity.days_traded + rep.oos_activity.days_traded),
                    Some(serde_json::to_value(&rep.equity).unwrap_or(Value::Null)),
                    Some(json!({ "IS": rep.is_activity, "OOS": rep.oos_activity })),
                    Some(rep.cost_sharpes.clone()),
                    rep.oos_daily_sharpe,
                    diag,
                )
            } else {
                (
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    finalize_for_status(None, &o.status),
                )
            };

        let mut notes = o.notes.clone();
        if let Some(lim) = spec.frequency.limitation() {
            if !notes.iter().any(|n| n == lim) {
                notes.push(lim.to_string());
            }
        }
        notes.push("Engine: Rust sandboxed Rhai DSL".to_string());

        let benchmark_spy = o
            .report
            .as_ref()
            .and_then(|rep| compute_spy_benchmark(&ctx.data_dir, &rep.equity.dates, &rep.equity.is_end));
        let yearly_breakdown = o
            .report
            .as_ref()
            .map(|rep| serde_json::to_value(&rep.yearly_breakdown).unwrap_or(Value::Null));
        let excess_oos_sharpe = o
            .report
            .as_ref()
            .and_then(|rep| compute_excess_oos_sharpe(&ctx.data_dir, &rep.oos_daily_dates, &rep.oos_daily_returns));

        let variant_record = json!({
            "variant_id": o.variant_id,
            "run_id": run_id,
            "source_id": spec.paper_id,
            "source_title": spec.title,
            "source_kind": spec.source_kind,
            "variant": o.lane,
            "test_type": spec.test_type,
            "frequency": spec.frequency,
            "claimed_sharpe": spec.claimed_sharpe(),
            "verified_sharpe": verified_sharpe,
            "excess_oos_sharpe": excess_oos_sharpe,
            "oos_daily_sharpe": oos_daily_sharpe,
            "break_even_bps": break_even_bps,
            "evals_passed": o.evals_passed,
            "status": o.status,
            "profile": "default",
            "default_status": o.status,
            "default_evals_passed": o.evals_passed,
            "days_traded": days_traded,
            "notes": notes,
            "code": o.code,
            "params": o.params_json,
            "evals": eval_values,
            "equity": equity,
            "benchmark_spy": benchmark_spy,
            "yearly_breakdown": yearly_breakdown,
            "activity": activity,
            "cost_sharpes": cost_sharpes,
            "critique": critique_text,
            "reached_eval_2": o.reached_eval_2,
            "gross_diagnostics": gross_diag,
            "eval_eligible": true,
            "verification_eligible": true,
        });
        let _ = ctx
            .store
            .put("variants", &o.variant_id, &run_id, variant_record);
    }

    // Save generated strategy files on disk (best-effort)
    let strat_dir = ctx.root.join("strategies").join(&spec.paper_id);
    if std::fs::create_dir_all(&strat_dir).is_ok() {
        for o in &outcomes {
            if let Some(ref code) = o.code {
                let _ = std::fs::write(strat_dir.join(format!("{}.rhai", o.lane)), code);
            }
        }
    }

    // Finalize run record
    let cost_complete = !usages.is_empty() && usages.iter().all(|u| u.estimated_cost_usd.is_some());
    let total_cost: f64 = usages.iter().filter_map(|u| u.estimated_cost_usd).sum();
    let any_verified = outcomes.iter().any(|o| o.status == "VERIFIED");
    let final_run_status = "COMPLETED";

    if let Some(obj) = run_record.as_object_mut() {
        obj.insert("status".into(), json!(final_run_status));
        obj.insert("wall_seconds".into(), json!(started.elapsed().as_secs_f64()));
        obj.insert(
            "estimated_model_cost_usd".into(),
            if usages.is_empty() {
                Value::Null
            } else {
                json!(total_cost)
            },
        );
        obj.insert("cost_complete".into(), json!(cost_complete));
        obj.insert("usage".into(), json!(usages));
    }
    let _ = ctx.store.put("runs", &run_id, &run_id, run_record);

    let _ = ctx.store.emit_event(
        &run_id,
        "done",
        if any_verified { "passed" } else { "info" },
        &format!(
            "Arena run finished in {:.1}s ({} verified)",
            started.elapsed().as_secs_f64(),
            outcomes.iter().filter(|o| o.status == "VERIFIED").count()
        ),
        None,
        json!({"wall_seconds": started.elapsed().as_secs_f64()}),
    );
}

async fn run_lane(
    ctx: &RunContext,
    run_id: &str,
    spec: &StrategySpec,
    lane: &str,
    lane_instruction: &str,
    is_bars: &BarsMap,
    oos_bars: &BarsMap,
    extra_events: &[EventDataset],
    macro_map: &BTreeMap<String, Vec<(i64, f64)>>,
) -> LaneOutcome {
    let variant_id = format!("{run_id}_{lane}");
    let mut usages = Vec::new();

    let _ = ctx.store.emit_event(
        run_id,
        "worker",
        "started",
        &format!("Generating Variant {lane} strategy code"),
        Some(lane),
        json!({}),
    );

    let worker_creds = match ctx.creds.for_role("worker") {
        Ok(c) => c,
        Err(err) => {
            let _ = ctx.store.emit_event(
                run_id,
                "worker",
                "failed",
                &format!("Worker config failed: {err}"),
                Some(lane),
                json!({}),
            );
            return LaneOutcome {
                lane: lane.to_string(),
                variant_id,
                code: None,
                params_json: None,
                status: "BUG_UNRESOLVED".to_string(),
                evals_passed: 0,
                reached_eval_2: false,
                report: None,
                usages,
                notes: vec![format!("Worker config failed: {err}")],
            };
        }
    };

    let mut code = match generate_variant_code(&ctx.llm, &worker_creds, spec, lane, lane_instruction).await {
        Ok((c, u)) => {
            usages.push(u);
            let _ = ctx.store.emit_event(
                run_id,
                "worker",
                "passed",
                &format!("Variant {lane} code generated ({} bytes)", c.len()),
                Some(lane),
                json!({}),
            );
            c
        }
        Err(err) => {
            let _ = ctx.store.emit_event(
                run_id,
                "worker",
                "failed",
                &format!("Worker failed: {err}"),
                Some(lane),
                json!({}),
            );
            return LaneOutcome {
                lane: lane.to_string(),
                variant_id,
                code: None,
                params_json: None,
                status: "BUG_UNRESOLVED".to_string(),
                evals_passed: 0,
                reached_eval_2: false,
                report: None,
                usages,
                notes: vec![format!("Worker generation failed: {err}")],
            };
        }
    };

    // Bug-only validation & bounded self-heal loop (IS bars ONLY!)
    let mut validated_def = None;
    let mut last_bug_is_inactive = false;

    for attempt in 0..=MAX_HEAL_ATTEMPTS {
        let validation = validate_candidate_is(&code, is_bars, extra_events, macro_map);
        match validation {
            Ok(def) => {
                if attempt > 0 {
                    // Mark latest heal attempt fixed
                    let hid = format!("{variant_id}_heal_{attempt}");
                    if let Ok(Some(mut rec)) = ctx.store.get("heal_attempts", &hid, true) {
                        if let Some(obj) = rec.as_object_mut() {
                            obj.insert("fixed".into(), json!(true));
                        }
                        let _ = ctx.store.put("heal_attempts", &hid, run_id, rec);
                    }
                    let _ = ctx.store.emit_event(
                        run_id,
                        "heal",
                        "passed",
                        &format!("Bug repaired on attempt {attempt}/{MAX_HEAL_ATTEMPTS}"),
                        Some(lane),
                        json!({"attempt": attempt}),
                    );
                }
                validated_def = Some(def);
                break;
            }
            Err((err_msg, is_inactive)) => {
                last_bug_is_inactive = is_inactive;
                if attempt == MAX_HEAL_ATTEMPTS {
                    let _ = ctx.store.emit_event(
                        run_id,
                        "heal",
                        "failed",
                        &format!("Bug-only self-heal exhausted ({MAX_HEAL_ATTEMPTS}/{MAX_HEAL_ATTEMPTS}): {err_msg}"),
                        Some(lane),
                        json!({"attempt": attempt}),
                    );
                    break;
                }
                let next_attempt = attempt + 1;
                let hid = format!("{variant_id}_heal_{next_attempt}");
                let _ = ctx.store.put(
                    "heal_attempts",
                    &hid,
                    run_id,
                    json!({
                        "id": hid,
                        "run_id": run_id,
                        "source_id": spec.paper_id,
                        "variant": lane,
                        "attempt": next_attempt,
                        "error": err_msg,
                        "fixed": false,
                    }),
                );
                let _ = ctx.store.emit_event(
                    run_id,
                    "heal",
                    "started",
                    &format!("Repair attempt {next_attempt}/{MAX_HEAL_ATTEMPTS}: {err_msg}"),
                    Some(lane),
                    json!({"attempt": next_attempt}),
                );

                match repair_variant_code(&ctx.llm, &worker_creds, spec, lane, &code, &err_msg, next_attempt).await {
                    Ok((fixed_code, u)) => {
                        usages.push(u);
                        code = fixed_code;
                    }
                    Err(llm_err) => {
                        let _ = ctx.store.emit_event(
                            run_id,
                            "heal",
                            "failed",
                            &format!("Repair LLM call failed: {llm_err}"),
                            Some(lane),
                            json!({"attempt": next_attempt}),
                        );
                        break;
                    }
                }
            }
        }
    }

    let Some(def) = validated_def else {
        return LaneOutcome {
            lane: lane.to_string(),
            variant_id,
            code: Some(code),
            params_json: None,
            status: if last_bug_is_inactive {
                "INACTIVE".to_string()
            } else {
                "BUG_UNRESOLVED".to_string()
            },
            evals_passed: 0,
            reached_eval_2: false,
            report: None,
            usages,
            notes: vec![],
        };
    };

    let params_json = Value::Object(params_to_json(&def.params));

    // Persist `reached_eval_2 = true` BEFORE entering Eval 2 (per global DSR rules!)
    if let Ok(Some(mut rec)) = ctx.store.get("variants", &variant_id, true) {
        if let Some(obj) = rec.as_object_mut() {
            obj.insert("code".into(), json!(code));
            obj.insert("params".into(), params_json.clone());
            obj.insert("reached_eval_2".into(), json!(true));
        }
        let _ = ctx.store.put("variants", &variant_id, run_id, rec);
    }

    // Run deterministic Evals 1-4 + Gross Diagnostics in a blocking CPU thread
    let eval_code = code.clone();
    let eval_params = def.params.clone();
    let eval_freq = def.frequency;
    let is_clone = is_bars.clone();
    let oos_clone = oos_bars.clone();
    let extra_clone = extra_events.to_vec();
    let macro_clone = macro_map.clone();
    let store_clone = ctx.store.clone();
    let run_id_s = run_id.to_string();
    let lane_s = lane.to_string();

    let eval_res = tokio::task::spawn_blocking(move || {
        let runner = RhaiStrategyRunner {
            source: eval_code,
            extra_events: extra_clone,
            macro_map: macro_clone,
        };
        evaluate(
            &runner,
            &eval_params,
            eval_freq,
            &is_clone,
            &oos_clone,
            |num, maybe_res| match maybe_res {
                None => {
                    let _ = store_clone.emit_event(
                        &run_id_s,
                        "eval",
                        "started",
                        &format!("Running Eval {num}"),
                        Some(&lane_s),
                        json!({"eval": num}),
                    );
                }
                Some(res) => {
                    let _ = store_clone.emit_event(
                        &run_id_s,
                        "eval",
                        if res.passed { "passed" } else { "failed" },
                        &format!(
                            "Eval {num} ({}) {}",
                            res.name,
                            if res.passed { "passed" } else { "failed" }
                        ),
                        Some(&lane_s),
                        json!({"eval": num, "passed": res.passed}),
                    );
                }
            },
        )
    })
    .await;

    match eval_res {
        Ok(Ok(report)) => LaneOutcome {
            lane: lane.to_string(),
            variant_id,
            code: Some(code),
            params_json: Some(params_json),
            status: report.status(),
            evals_passed: report.evals_passed(),
            reached_eval_2: true,
            report: Some(report),
            usages,
            notes: vec![],
        },
        Ok(Err(err)) => {
            let _ = ctx.store.emit_event(
                run_id,
                "eval",
                "failed",
                &format!("Evaluation failed: {err}"),
                Some(lane),
                json!({}),
            );
            LaneOutcome {
                lane: lane.to_string(),
                variant_id,
                code: Some(code),
                params_json: Some(params_json),
                status: "BUG_UNRESOLVED".to_string(),
                evals_passed: 0,
                reached_eval_2: true,
                report: None,
                usages,
                notes: vec![format!("Evaluation error: {err}")],
            }
        }
        Err(join_err) => LaneOutcome {
            lane: lane.to_string(),
            variant_id,
            code: Some(code),
            params_json: Some(params_json),
            status: "BUG_UNRESOLVED".to_string(),
            evals_passed: 0,
            reached_eval_2: true,
            report: None,
            usages,
            notes: vec![format!("Worker task panic: {join_err}")],
        },
    }
}

/// Validates syntax, metadata contract, determinism, IS activity, and Eval 1 lookahead on IS bars ONLY.
fn validate_candidate_is(
    code: &str,
    is_bars: &BarsMap,
    extra_events: &[EventDataset],
    macro_map: &BTreeMap<String, Vec<(i64, f64)>>,
) -> Result<crate::dsl::StrategyDefinition, (String, bool)> {
    let (def, _) = parse_strategy(code, Some(&is_bars.symbols))
        .map_err(|e| (e.to_string(), false))?;
    let weights = run_strategy_with_data(code, is_bars, None, extra_events, macro_map)
        .map_err(|e| (e.to_string(), false))?;
    check_is_activity(&weights).map_err(|e| {
        let is_inactive = matches!(e, DslError::Inactive(_));
        (e.to_string(), is_inactive)
    })?;
    let runner = RhaiStrategyRunner {
        source: code.to_string(),
        extra_events: extra_events.to_vec(),
        macro_map: macro_map.clone(),
    };
    lookahead_eval(&runner, is_bars, None).map_err(|e| match e {
        LookaheadError::Bias { .. } => (e.to_string(), false),
        LookaheadError::Eval(msg) => (msg, false),
    })?;
    Ok(def)
}

fn fail_run(
    store: &RecordStore,
    run_id: &str,
    mut run_record: Value,
    err_type: &str,
    err_msg: &str,
    usages: Vec<CompletionUsage>,
    started: Instant,
) {
    if let Some(obj) = run_record.as_object_mut() {
        obj.insert("status".into(), json!("FAILED"));
        obj.insert("error_type".into(), json!(err_type));
        obj.insert("error".into(), json!(err_msg));
        obj.insert("wall_seconds".into(), json!(started.elapsed().as_secs_f64()));
        obj.insert("usage".into(), json!(usages));
    }
    let _ = store.put("runs", run_id, run_id, run_record);
    let _ = store.emit_event(run_id, "done", "failed", err_msg, None, json!({}));
}
