//! Deterministic HTTP view projections matching `web/src/types.ts` and `factory/api/views.py`.

use serde_json::{json, Value};

use crate::store::{RecordStore, StoreError};

pub fn eval_name(n: u64) -> &'static str {
    match n {
        1 => "Lookahead",
        2 => "Friction",
        3 => "Sensitivity",
        4 => "Decay",
        5 => "Deflated Sharpe",
        _ => "Unknown",
    }
}

pub fn variant_summary(row: &Value, run: Option<&Value>) -> String {
    let status = row.get("status").and_then(|v| v.as_str()).unwrap_or("RUNNING");
    let count = row
        .get("evals_passed")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if status == "RUNNING" {
        if let Some(r) = run {
            if r.get("status").and_then(|v| v.as_str()) != Some("RUNNING") {
                return format!(
                    "Run ended before final evaluation results were published; {count}/5 evaluations recorded as passed."
                );
            }
        }
        return format!("Work is in progress; {count}/5 evaluations recorded as passed.");
    }
    if status == "VERIFIED" {
        return "All five deterministic evaluations passed.".to_string();
    }
    if let Some(num) = status.strip_prefix("FAILED_EVAL_") {
        return format!("Failed Eval {num}; {count}/5 evaluations passed.");
    }
    match status {
        "INSUFFICIENT_SAMPLE" => {
            "All five evaluations passed; short sample: not a verdict.".to_string()
        }
        "INACTIVE" => {
            "The strategy did not meet the IS activity requirement; performance was not verified."
                .to_string()
        }
        "BUG_UNRESOLVED" => {
            format!("Bug validation or execution did not complete; {count}/5 evaluations passed.")
        }
        "BLOCKED_DATA" => {
            "Required data was unavailable; the strategy could not be evaluated.".to_string()
        }
        "VOID" => {
            "This historical result was invalidated and is excluded from comparisons.".to_string()
        }
        _ => format!("{status}; {count}/5 evaluations passed."),
    }
}

pub fn project_leaderboard_row(row: &Value, run: Option<&Value>) -> Value {
    let status = row
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("RUNNING");
    let evals_passed = row
        .get("evals_passed")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let default_status = row
        .get("default_status")
        .and_then(|v| v.as_str())
        .unwrap_or(status);
    let default_evals_passed = row
        .get("default_evals_passed")
        .and_then(|v| v.as_u64())
        .unwrap_or(evals_passed);

    json!({
        "variant_id": row.get("variant_id").or_else(|| row.get("id")).cloned().unwrap_or(Value::Null),
        "run_id": row.get("run_id").cloned().unwrap_or(Value::Null),
        "source_id": row.get("source_id").cloned().unwrap_or(Value::Null),
        "source_title": row.get("source_title").cloned().unwrap_or_else(|| json!("Untitled")),
        "source_kind": row.get("source_kind").cloned().unwrap_or_else(|| json!("described")),
        "variant": row.get("variant").cloned().unwrap_or_else(|| json!("A")),
        "test_type": row.get("test_type").cloned().unwrap_or_else(|| json!("original")),
        "frequency": row.get("frequency").cloned().unwrap_or_else(|| json!("1day")),
        "claimed_sharpe": row.get("claimed_sharpe").cloned().unwrap_or(Value::Null),
        "verified_sharpe": row.get("verified_sharpe").cloned().unwrap_or(Value::Null),
        "break_even_bps": row.get("break_even_bps").cloned().unwrap_or(Value::Null),
        "evals_passed": evals_passed,
        "status": status,
        "profile": row.get("profile").cloned().unwrap_or_else(|| json!("default")),
        "default_status": default_status,
        "default_evals_passed": default_evals_passed,
        "summary": variant_summary(row, run),
        "days_traded": row.get("days_traded").cloned().unwrap_or(Value::Null),
        "notes": row.get("notes").cloned().unwrap_or_else(|| json!([])),
        "voided": row.get("voided").and_then(|v| v.as_bool()).unwrap_or(false),
        "void_reason": row.get("void_reason").cloned().unwrap_or(Value::Null),
        "created_at": row.get("created_at").cloned().unwrap_or(Value::Null),
        "gross_diagnostics": row.get("gross_diagnostics").cloned().unwrap_or(Value::Null),
    })
}

fn step_obj(
    id: &str,
    kind: &str,
    label: &str,
    state: &str,
    number: Option<u64>,
    attempts: u64,
    max_attempts: Option<u64>,
    details: Vec<String>,
    logs: Vec<Value>,
) -> Value {
    json!({
        "id": id,
        "kind": kind,
        "label": label,
        "state": state,
        "number": number,
        "attempts": attempts,
        "max_attempts": max_attempts,
        "details": details,
        "logs": logs,
    })
}

fn event_state(logs: &[Value], terminal: bool) -> &'static str {
    if let Some(last) = logs.last() {
        match last.get("status").and_then(|v| v.as_str()).unwrap_or("") {
            "started" => {
                if terminal {
                    "failed"
                } else {
                    "running"
                }
            }
            "passed" | "info" => "recorded",
            "failed" => "failed",
            _ => "recorded",
        }
    } else if terminal {
        "not_run"
    } else {
        "pending"
    }
}

pub fn build_run_steps(run: &Value, events: &[Value]) -> Vec<Value> {
    let terminal = run.get("status").and_then(|v| v.as_str()) != Some("RUNNING");
    let source_kind = run
        .get("source")
        .and_then(|s| s.get("source_kind"))
        .and_then(|v| v.as_str());

    let mut steps = Vec::new();
    if source_kind == Some("described") {
        let logs: Vec<Value> = events
            .iter()
            .filter(|e| {
                e.get("stage").and_then(|v| v.as_str()) == Some("intake")
                    && e.get("variant").map(|v| v.is_null()).unwrap_or(true)
            })
            .cloned()
            .collect();
        let details = logs
            .iter()
            .filter_map(|e| e.get("message").and_then(|m| m.as_str()).map(str::to_string))
            .collect();
        steps.push(step_obj(
            "intake",
            "extract",
            "Strategy specification from English prompt",
            "recorded",
            None,
            0,
            None,
            details,
            logs,
        ));
    } else {
        let logs: Vec<Value> = events
            .iter()
            .filter(|e| {
                e.get("stage").and_then(|v| v.as_str()) == Some("extract")
                    && e.get("variant").map(|v| v.is_null()).unwrap_or(true)
            })
            .cloned()
            .collect();
        let state = if run.get("source").map(|v| !v.is_null()).unwrap_or(false) {
            "recorded"
        } else {
            event_state(&logs, terminal)
        };
        let details = logs
            .iter()
            .filter_map(|e| e.get("message").and_then(|m| m.as_str()).map(str::to_string))
            .collect();
        steps.push(step_obj(
            "extract",
            "extract",
            "Extract strategy specification",
            state,
            None,
            0,
            None,
            details,
            logs,
        ));
    }

    let data_logs: Vec<Value> = events
        .iter()
        .filter(|e| {
            e.get("stage").and_then(|v| v.as_str()) == Some("data")
                && e.get("variant").map(|v| v.is_null()).unwrap_or(true)
        })
        .cloned()
        .collect();
    let data_details = data_logs
        .iter()
        .filter_map(|e| e.get("message").and_then(|m| m.as_str()).map(str::to_string))
        .collect();
    steps.push(step_obj(
        "data",
        "data",
        "Resolve data needs",
        event_state(&data_logs, terminal),
        None,
        0,
        None,
        data_details,
        data_logs,
    ));

    steps
}

pub fn build_variant_steps(
    row: &Value,
    run: &Value,
    events: &[Value],
    evals: &[Value],
    heals: &[Value],
    critique: Option<&str>,
) -> Vec<Value> {
    let lane = row.get("variant").and_then(|v| v.as_str()).unwrap_or("A");
    let lane_events: Vec<Value> = events
        .iter()
        .filter(|e| e.get("variant").and_then(|v| v.as_str()) == Some(lane))
        .cloned()
        .collect();
    let terminal = run.get("status").and_then(|v| v.as_str()) != Some("RUNNING")
        || row.get("status").and_then(|v| v.as_str()) != Some("RUNNING");

    let code_logs: Vec<Value> = lane_events
        .iter()
        .filter(|e| e.get("stage").and_then(|v| v.as_str()) == Some("worker"))
        .cloned()
        .collect();
    let code_state = if row.get("code").map(|v| !v.is_null()).unwrap_or(false) {
        "recorded"
    } else {
        event_state(&code_logs, terminal)
    };
    let mut steps = vec![step_obj(
        &format!("{lane}-code"),
        "code",
        "Generate strategy code",
        code_state,
        None,
        0,
        None,
        code_logs
            .iter()
            .filter_map(|e| e.get("message").and_then(|m| m.as_str()).map(str::to_string))
            .collect(),
        code_logs,
    )];

    let heal_logs: Vec<Value> = lane_events
        .iter()
        .filter(|e| e.get("stage").and_then(|v| v.as_str()) == Some("heal"))
        .cloned()
        .collect();
    if !heals.is_empty() || !heal_logs.is_empty() {
        let attempts = heals
            .iter()
            .filter_map(|h| h.get("attempt").and_then(|a| a.as_u64()))
            .max()
            .unwrap_or(0);
        let latest_fixed = heals
            .iter()
            .max_by_key(|h| h.get("attempt").and_then(|a| a.as_u64()).unwrap_or(0))
            .and_then(|h| h.get("fixed").and_then(|f| f.as_bool()));
        let heal_state = match latest_fixed {
            Some(true) => "fixed",
            Some(false) => {
                if terminal {
                    "failed"
                } else {
                    "running"
                }
            }
            None => {
                if terminal {
                    "not_run"
                } else {
                    "pending"
                }
            }
        };
        let label = if heal_state == "fixed" {
            format!("Fixed {attempts}/3")
        } else {
            "Bug-only self-heal".to_string()
        };
        let details = heals
            .iter()
            .map(|h| {
                let a = h.get("attempt").and_then(|x| x.as_u64()).unwrap_or(0);
                let err = h.get("error").and_then(|x| x.as_str()).unwrap_or("");
                format!("Attempt {a}/3: {err}")
            })
            .collect();
        steps.push(step_obj(
            &format!("{lane}-heal"),
            "heal",
            &label,
            heal_state,
            None,
            attempts,
            Some(3),
            details,
            heal_logs,
        ));
    }

    for n in 1..=5_u64 {
        let eval_logs: Vec<Value> = lane_events
            .iter()
            .filter(|e| {
                e.get("stage").and_then(|v| v.as_str()) == Some("eval")
                    && e.get("data")
                        .and_then(|d| d.get("eval"))
                        .and_then(|x| x.as_u64())
                        == Some(n)
            })
            .cloned()
            .collect();
        let found = evals
            .iter()
            .find(|e| e.get("number").and_then(|x| x.as_u64()) == Some(n));
        let (state, details) = if let Some(ev) = found {
            let passed = ev.get("passed").and_then(|x| x.as_bool()).unwrap_or(false);
            let mut d = vec![format!(
                "Recorded verdict: {}.",
                if passed { "pass" } else { "fail" }
            )];
            if let Some(reason) = ev
                .get("metrics")
                .and_then(|m| m.get("reason"))
                .and_then(|r| r.as_str())
            {
                d.push(reason.to_string());
            }
            (if passed { "pass" } else { "failed" }, d)
        } else if terminal {
            ("not_run", vec![])
        } else {
            (event_state(&eval_logs, false), vec![])
        };
        steps.push(step_obj(
            &format!("{lane}-eval-{n}"),
            "eval",
            &format!("Eval {n} · {}", eval_name(n)),
            state,
            Some(n),
            0,
            None,
            details,
            eval_logs,
        ));
    }

    let critic_logs: Vec<Value> = lane_events
        .iter()
        .filter(|e| e.get("stage").and_then(|v| v.as_str()) == Some("critic"))
        .cloned()
        .collect();
    let critic_state = if critique.is_some() {
        "recorded"
    } else {
        event_state(&critic_logs, terminal)
    };
    steps.push(step_obj(
        &format!("{lane}-critic"),
        "critic",
        "Qualitative review topics",
        critic_state,
        None,
        0,
        None,
        vec![],
        critic_logs,
    ));

    steps
}

pub fn load_variant_evals(
    store: &RecordStore,
    row: &Value,
    include_voided: bool,
) -> Result<Vec<Value>, StoreError> {
    let run_id = row.get("run_id").and_then(|v| v.as_str()).unwrap_or("");
    let lane = row.get("variant").and_then(|v| v.as_str()).unwrap_or("");
    let mut by_num = std::collections::BTreeMap::<u64, Value>::new();
    if let Some(arr) = row.get("evals").and_then(|v| v.as_array()) {
        for e in arr {
            if let Some(n) = e.get("number").and_then(|v| v.as_u64()) {
                by_num.insert(n, e.clone());
            }
        }
    }
    for e in store.list(
        "eval_results",
        Some(run_id),
        None,
        Some(lane),
        None,
        include_voided,
        false,
    )? {
        if let Some(n) = e.get("number").and_then(|v| v.as_u64()) {
            by_num.insert(n, e);
        }
    }
    Ok(by_num.into_values().collect())
}

pub fn project_run_summary(
    store: &RecordStore,
    run: &Value,
    include_voided: bool,
) -> Result<Value, StoreError> {
    let run_id = run.get("run_id").and_then(|v| v.as_str()).unwrap_or("");
    let variants = store.list(
        "variants",
        Some(run_id),
        None,
        None,
        None,
        include_voided,
        false,
    )?;
    let variant_rows: Vec<Value> = variants
        .iter()
        .map(|v| project_leaderboard_row(v, Some(run)))
        .collect();
    let needs = store.list(
        "data_needs",
        Some(run_id),
        None,
        None,
        None,
        include_voided,
        false,
    )?;
    let data_needs = if !needs.is_empty() {
        Value::Array(needs)
    } else {
        run.get("data_needs").cloned().unwrap_or_else(|| json!([]))
    };

    Ok(json!({
        "submission": run.get("submission").cloned().unwrap_or(Value::Null),
        "run_id": run_id,
        "status": run.get("status").cloned().unwrap_or_else(|| json!("RUNNING")),
        "source": run.get("source").cloned().unwrap_or(Value::Null),
        "variants": variant_rows,
        "data_needs": data_needs,
        "created_at": run.get("created_at").cloned().unwrap_or(Value::Null),
        "started_at": run.get("started_at").or_else(|| run.get("created_at")).cloned().unwrap_or(Value::Null),
        "wall_seconds": run.get("wall_seconds").cloned().unwrap_or(Value::Null),
        "estimated_model_cost_usd": run.get("estimated_model_cost_usd").cloned().unwrap_or(Value::Null),
        "cost_complete": run.get("cost_complete").cloned().unwrap_or(Value::Null),
        "voided": run.get("voided").and_then(|v| v.as_bool()).unwrap_or(false),
        "void_reason": run.get("void_reason").cloned().unwrap_or(Value::Null),
        "error_type": run.get("error_type").cloned().unwrap_or(Value::Null),
        "error": run.get("error").cloned().unwrap_or(Value::Null),
    }))
}

pub fn project_graveyard_entry(
    store: &RecordStore,
    row: &Value,
    include_voided: bool,
) -> Result<Value, StoreError> {
    let run_id = row.get("run_id").and_then(|v| v.as_str()).unwrap_or("");
    let lane = row.get("variant").and_then(|v| v.as_str()).unwrap_or("");
    let status = row.get("status").and_then(|v| v.as_str()).unwrap_or("");
    let evals = load_variant_evals(store, row, include_voided)?;
    let critiques = store.list(
        "critiques",
        Some(run_id),
        None,
        Some(lane),
        None,
        include_voided,
        false,
    )?;
    let critique_text = critiques
        .last()
        .and_then(|c| c.get("text").and_then(|t| t.as_str()))
        .or_else(|| row.get("critique").and_then(|t| t.as_str()))
        .map(str::to_string);

    let cause = if let Some(first_fail) = evals
        .iter()
        .find(|e| !e.get("passed").and_then(|p| p.as_bool()).unwrap_or(true))
    {
        let n = first_fail.get("number").and_then(|x| x.as_u64()).unwrap_or(0);
        let reason = first_fail
            .get("metrics")
            .and_then(|m| m.get("reason"))
            .and_then(|r| r.as_str())
            .unwrap_or("");
        if reason.is_empty() {
            format!("First failing check: Eval {n} ({}).", eval_name(n))
        } else {
            format!("First failing check: Eval {n} ({}) — {reason}", eval_name(n))
        }
    } else if status == "VERIFIED" {
        "Passed all five deterministic evaluations.".to_string()
    } else {
        variant_summary(row, None)
    };

    Ok(json!({
        "variant_id": row.get("variant_id").or_else(|| row.get("id")).cloned().unwrap_or(Value::Null),
        "run_id": run_id,
        "source_title": row.get("source_title").cloned().unwrap_or_else(|| json!("Untitled")),
        "variant": lane,
        "status": status,
        "test_type": row.get("test_type").cloned().unwrap_or_else(|| json!("original")),
        "frequency": row.get("frequency").cloned().unwrap_or_else(|| json!("1day")),
        "evals_passed": row.get("evals_passed").and_then(|v| v.as_u64()).unwrap_or(0),
        "summary": variant_summary(row, None),
        "cause": cause,
        "critique": critique_text,
        "notes": row.get("notes").cloned().unwrap_or_else(|| json!([])),
        "voided": row.get("voided").and_then(|v| v.as_bool()).unwrap_or(false),
        "void_reason": row.get("void_reason").cloned().unwrap_or(Value::Null),
        "original_result": row.get("original_result").cloned().unwrap_or(Value::Null),
    }))
}
