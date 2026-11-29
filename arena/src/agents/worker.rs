//! Three parallel worker variants (A literal, B conservative, C regime-filtered)
//! and bounded bug-only self-heal (max 3 attempts; never heals performance failures).

use serde_json::json;

use crate::agents::spec::StrategySpec;
use crate::dsl::DSL_PROMPT_GUIDE;
use crate::llm::{extract_code_block, CompletionUsage, LlmClient, LlmCredentials, LlmError};

pub const LANES: [(&str, &str); 3] = [
    (
        "A",
        "Literal implementation: follow the specification's rules, universe, and parameters as directly and faithfully as possible.",
    ),
    (
        "B",
        "Conservative implementation: same core trading signal, but add inverse-volatility sizing (`inv_vol_weight`) and exponential turnover damping (`damp_turnover`) with tunable params in `metadata().params`.",
    ),
    (
        "C",
        "Regime-filtered implementation: same core trading signal, plus ONE causal volatility or trend regime filter (e.g. only trade when rolling vol is below a threshold or price is above/below a moving average), parameterized in `metadata().params`.",
    ),
];

pub const MAX_HEAL_ATTEMPTS: usize = 3;

pub async fn generate_variant_code(
    llm: &LlmClient,
    creds: &LlmCredentials,
    spec: &StrategySpec,
    lane: &str,
    lane_instruction: &str,
) -> Result<(String, CompletionUsage), LlmError> {
    let system = format!(
        "You are a quantitative strategy engineer writing sandboxed Rhai strategies.\n\
         Output ONLY the Rhai code inside a single ```rhai ... ``` block. No prose outside the block.\n\
         You only ever see the specification and in-sample schema — never OOS or holdout data.\n\n\
         {DSL_PROMPT_GUIDE}"
    );
    let user = format!(
        "Implement Variant {lane}.\n\
         Variant role: {lane_instruction}\n\n\
         StrategySpec JSON:\n{}\n\n\
         Requirements:\n\
         - Use exact frequency {:?} and symbols from {:?}.\n\
         - Put all tunable numeric constants in `metadata().params` (at most 5 numeric params).\n\
         - Make sure the strategy is active (nonzero weights on at least 5 IS bars) and strictly causal.\n\
         - End `generate_signals` by normalizing gross exposure <= 1.0.",
        serde_json::to_string_pretty(spec).unwrap_or_default(),
        spec.frequency.as_str(),
        spec.universe
    );
    let completion = llm
        .complete(&format!("worker_{lane}"), creds, &system, &user, 2200)
        .await?;
    Ok((extract_code_block(&completion.text), completion.usage))
}

pub async fn repair_variant_code(
    llm: &LlmClient,
    creds: &LlmCredentials,
    spec: &StrategySpec,
    lane: &str,
    previous_code: &str,
    bug_error: &str,
    attempt: usize,
) -> Result<(String, CompletionUsage), LlmError> {
    let system = format!(
        "You are fixing a BUG (syntax error, runtime error, contract violation, inactivity, or lookahead bias) in a Rhai strategy.\n\
         This is bug-only repair attempt {attempt}/{MAX_HEAL_ATTEMPTS}. Fix the bug without changing the core strategy idea.\n\
         Output ONLY the corrected Rhai code inside a single ```rhai ... ``` block.\n\n\
         {DSL_PROMPT_GUIDE}"
    );
    let user = format!(
        "Variant {lane} failed validation with this exact error:\n\n{bug_error}\n\n\
         StrategySpec:\n{}\n\n\
         Previous code:\n```rhai\n{previous_code}\n```",
        json!({
            "title": spec.title,
            "frequency": spec.frequency,
            "universe": spec.universe,
            "entry_rules": spec.entry_rules,
            "exit_rules": spec.exit_rules,
        })
    );
    let completion = llm
        .complete(&format!("heal_{lane}_{attempt}"), creds, &system, &user, 2200)
        .await?;
    Ok((extract_code_block(&completion.text), completion.usage))
}
