//! English Intake front door (WO-10): turns a plain-English trading idea (with optional
//! multi-turn clarification) into a validated `StrategySpec` with `test_type = "original"`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::agents::spec::StrategySpec;
use crate::data::{available_data_summary, available_symbols, validate_symbol, Frequency};
use crate::llm::{extract_json_block, LlmClient, LlmCredentials, LlmError};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone)]
pub struct IntakeSession {
    pub session_id: String,
    pub messages: Vec<ChatMessage>,
    pub spec: Option<StrategySpec>,
}

#[derive(Clone, Default)]
pub struct IntakeSessionStore {
    inner: Arc<Mutex<HashMap<String, IntakeSession>>>,
}

impl IntakeSessionStore {
    pub fn get_or_create(&self, session_id: Option<&str>) -> IntakeSession {
        let mut guard = self.inner.lock().unwrap();
        if let Some(id) = session_id {
            if let Some(existing) = guard.get(id) {
                return existing.clone();
            }
        }
        let id = format!("in_{}", &Uuid::new_v4().simple().to_string()[..12]);
        let session = IntakeSession {
            session_id: id.clone(),
            messages: Vec::new(),
            spec: None,
        };
        guard.insert(id, session.clone());
        session
    }

    pub fn save(&self, session: IntakeSession) {
        let mut guard = self.inner.lock().unwrap();
        // Bound in-memory session count to protect small prod servers.
        if guard.len() > 256 && !guard.contains_key(&session.session_id) {
            if let Some(oldest) = guard.keys().next().cloned() {
                guard.remove(&oldest);
            }
        }
        guard.insert(session.session_id.clone(), session);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntakeReply {
    pub session_id: String,
    pub reply: String,
    pub questions: Vec<String>,
    pub ready: bool,
    pub spec_id: Option<String>,
    pub spec: Option<StrategySpec>,
    pub data_needs: Vec<Value>,
}

#[derive(Debug, Deserialize)]
struct RawIntakeOutput {
    reply: String,
    #[serde(default)]
    questions: Vec<String>,
    #[serde(default)]
    ready: bool,
    #[serde(default)]
    spec: Option<RawSpecDraft>,
}

#[derive(Debug, Deserialize)]
struct RawSpecDraft {
    title: String,
    hypothesis: String,
    frequency: String,
    universe: Vec<String>,
    entry_rules: Vec<String>,
    #[serde(default)]
    exit_rules: Vec<String>,
    #[serde(default)]
    position_sizing: String,
    #[serde(default)]
    parameters: serde_json::Map<String, Value>,
    #[serde(default)]
    ambiguities: Vec<String>,
}

pub async fn process_intake_turn(
    llm: &LlmClient,
    creds: &LlmCredentials,
    data_root: &Path,
    mut session: IntakeSession,
    user_message: &str,
) -> Result<(IntakeSession, IntakeReply), LlmError> {
    let trimmed = user_message.trim();
    if trimmed.is_empty() {
        return Err(LlmError::Response(
            "Please describe a trading strategy idea.".to_string(),
        ));
    }
    session.messages.push(ChatMessage {
        role: "user".to_string(),
        content: trimmed.to_string(),
    });

    let avail_summary = available_data_summary(data_root);
    let avail_day = available_symbols(data_root, Frequency::Day1);
    let avail_min = available_symbols(data_root, Frequency::Min1);

    let system_prompt = format!(
        r#"You are the quantitative research Intake Architect for Financial Models In the Arena.
Your job is to turn a user's plain-English trading idea into a crisp, testable StrategySpec JSON so three automated workers can implement it and a deterministic five-eval backtest harness can judge it.

Available local market data (NO other data exists on disk; pick symbols strictly from these universes):
{}
- 1min intraday universe (50 liquid stocks & ETFs): {:?}
- 1day daily universe: {} S&P 500 stocks plus ETFs SPY, QQQ, TLT, GLD (e.g. AAPL, MSFT, NVDA, AMZN, GOOGL, META, TSLA, JPM, XOM, UNH, SPY, QQQ, TLT, GLD, etc.)

Rules:
1. If the user's idea is reasonably clear (even if some exact numbers are unspecified), fill sensible standard defaults, note any defaults in `ambiguities`, set `"ready": true`, and produce the complete `spec` immediately so the user can test it right away without tedious back-and-forth!
2. Only set `"ready": false` with 1-3 short clarifying `questions` if the request is genuinely too vague to backtest (e.g. "make me money" or asks for crypto/FX that we don't have, in which case propose a close equity/ETF proxy).
3. Keep `universe` focused (1 to 15 symbols on 1day, or 1 to 10 symbols on 1min) so execution is fast and clear.
4. Put ALL tunable numeric constants in `spec.parameters` (3 to 5 clean numeric params; ints for lookbacks, floats for thresholds).
5. Return ONLY a single valid JSON object with this exact schema:
{{
  "reply": "Short 1-3 sentence confirmation or explanation",
  "questions": ["optional clarifying question if ready=false"],
  "ready": true,
  "spec": {{
    "title": "Short descriptive strategy title",
    "hypothesis": "Economic rationale in 1-2 sentences",
    "frequency": "1day" | "1min",
    "universe": ["SPY", "QQQ", "TLT", "GLD"],
    "entry_rules": ["Concrete rule 1", "Concrete rule 2"],
    "exit_rules": ["Concrete exit/rebalance rule"],
    "position_sizing": "e.g. equal weight or volatility-targeted, gross exposure <= 1.0",
    "parameters": {{"lookback": 20, "vol_window": 20}},
    "ambiguities": ["Any assumptions/defaults chosen"]
  }}
}}"#,
        serde_json::to_string_pretty(&avail_summary).unwrap_or_default(),
        avail_min,
        avail_day.len()
    );

    let conversation = session
        .messages
        .iter()
        .map(|m| format!("{}: {}", m.role.to_uppercase(), m.content))
        .collect::<Vec<_>>()
        .join("\n\n");

    let completion = llm
        .complete("intake", creds, &system_prompt, &conversation, 4096)
        .await?;
    let json_text = extract_json_block(&completion.text);
    let parsed: RawIntakeOutput = serde_json::from_str(&json_text).map_err(|e| {
        LlmError::Response(format!(
            "Intake model did not return valid JSON ({e}): {}",
            &completion.text[..completion.text.len().min(300)]
        ))
    })?;

    session.messages.push(ChatMessage {
        role: "assistant".to_string(),
        content: parsed.reply.clone(),
    });

    let mut data_needs = Vec::new();
    let mut final_spec = None;
    let mut spec_id = None;
    let mut ready = parsed.ready;

    if let Some(draft) = parsed.spec {
        let freq = Frequency::from_str_checked(&draft.frequency).unwrap_or(Frequency::Day1);
        let avail = match freq {
            Frequency::Day1 => &avail_day,
            Frequency::Min1 => &avail_min,
        };
        let mut clean_universe = Vec::new();
        let mut missing_syms = Vec::new();
        for raw_sym in draft.universe {
            let sym = raw_sym.trim().to_uppercase();
            if validate_symbol(&sym).is_ok() {
                if avail.contains(&sym) {
                    if !clean_universe.contains(&sym) {
                        clean_universe.push(sym);
                    }
                } else if !missing_syms.contains(&sym) {
                    missing_syms.push(sym);
                }
            }
        }
        if !missing_syms.is_empty() {
            data_needs.push(json!({
                "id": format!("need_{}", &Uuid::new_v4().simple().to_string()[..8]),
                "kind": "price_bars",
                "name": format!("Missing {} price bars", freq.as_str()),
                "symbols": missing_syms,
                "frequency": freq.as_str(),
                "start": Value::Null,
                "end": Value::Null,
                "status": "unavailable",
                "provider": Value::Null,
                "candidates": [],
            }));
        }
        if clean_universe.is_empty() {
            ready = false;
        } else {
            let sid = format!("spec_{}", &Uuid::new_v4().simple().to_string()[..12]);
            let entry_rules = if draft.entry_rules.is_empty() {
                vec!["Generate continuous or discrete signal per bar".to_string()]
            } else {
                draft.entry_rules
            };
            let exit_rules = if draft.exit_rules.is_empty() {
                vec!["Rebalance on signal change".to_string()]
            } else {
                draft.exit_rules
            };
            let mut signal_rules = entry_rules.clone();
            signal_rules.extend(exit_rules.iter().cloned());
            let spec = StrategySpec {
                paper_id: sid.clone(),
                title: draft.title,
                category: "described".to_string(),
                source_kind: "described".to_string(),
                test_type: "original".to_string(),
                hypothesis: draft.hypothesis,
                frequency: freq,
                universe: clean_universe,
                signal_rules,
                entry_rules,
                exit_rules,
                position_sizing: if draft.position_sizing.is_empty() {
                    "Gross exposure <= 1.0, each symbol weight in [-1, 1]".to_string()
                } else {
                    draft.position_sizing
                },
                parameters: draft.parameters,
                claimed_metrics: serde_json::Map::new(),
                ambiguities: draft.ambiguities,
                extra: Vec::new(),
                data_notes: freq
                    .limitation()
                    .map(|l| vec![l.to_string()])
                    .unwrap_or_default(),
            };
            spec_id = Some(sid);
            final_spec = Some(spec.clone());
            session.spec = Some(spec);
        }
    }

    let reply = IntakeReply {
        session_id: session.session_id.clone(),
        reply: parsed.reply,
        questions: parsed.questions,
        ready: ready && final_spec.is_some(),
        spec_id,
        spec: final_spec,
        data_needs,
    };

    Ok((session, reply))
}
