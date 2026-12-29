//! Deterministic-wording Critic: the LLM may ONLY select 1-3 fixed qualitative topic IDs.
//!
//! No model-authored prose, metrics, status, or verdict claims ever reach a result field.

use serde::Deserialize;
use serde_json::json;

use crate::agents::spec::StrategySpec;
use crate::llm::{extract_json_block, CompletionUsage, LlmClient, LlmCredentials, LlmError};

pub const TOPICS: &[(&str, &str)] = &[
    (
        "execution_convention",
        "Which observation and execution conventions need reconciliation with the source?",
    ),
    (
        "data_availability",
        "Are the required inputs available when each signal is formed?",
    ),
    (
        "universe_membership",
        "How does the available asset universe compare with the intended sample?",
    ),
    (
        "parameter_ambiguity",
        "Which parameter interpretations remain ambiguous in the specification?",
    ),
    (
        "transaction_costs",
        "Which transaction-cost assumptions need comparison with live execution?",
    ),
    (
        "corporate_actions",
        "How do corporate-action adjustments affect comparability with the source?",
    ),
];

const OMITTED: &str = "Qualitative review omitted: the model response did not match the allowed topic format. Use the recorded specification ambiguities and deterministic results.";

#[derive(Debug, Deserialize)]
struct TopicSelection {
    review_topics: Vec<String>,
}

pub async fn run_critic(
    llm: &LlmClient,
    creds: &LlmCredentials,
    spec: &StrategySpec,
    lane: &str,
) -> Result<(String, CompletionUsage), LlmError> {
    let mut topic_map = serde_json::Map::new();
    for &(id, q) in TOPICS {
        topic_map.insert(id.to_string(), json!(q));
    }
    let system = "Select 1 to 3 qualitative review topics relevant to the specification. \
        Return ONLY JSON {\"review_topics\": [topic_id, ...]} using the supplied topic IDs. \
        Do not write prose, numbers, status, metric, or verdict claims.";

    // Result telemetry is deliberately NOT sent to the model.
    let user = json!({
        "spec": {
            "title": spec.title,
            "hypothesis": spec.hypothesis,
            "frequency": spec.frequency,
            "universe": spec.universe,
            "entry_rules": spec.entry_rules,
            "exit_rules": spec.exit_rules,
            "ambiguities": spec.ambiguities,
        },
        "variant": lane,
        "allowed_topics": topic_map,
    })
    .to_string();

    let completion = llm.complete("critic", creds, system, &user, 512).await?;
    let parsed: Result<TopicSelection, _> =
        serde_json::from_str(&extract_json_block(&completion.text));

    let text = match parsed {
        Ok(sel)
            if (1..=3).contains(&sel.review_topics.len())
                && sel
                    .review_topics
                    .iter()
                    .all(|t| TOPICS.iter().any(|(id, _)| id == t)) =>
        {
            let mut seen = Vec::new();
            let mut lines = vec!["Qualitative review questions (model-selected; fixed wording):\n".to_string()];
            for t in sel.review_topics {
                if !seen.contains(&t) {
                    if let Some((_, q)) = TOPICS.iter().find(|(id, _)| *id == t) {
                        lines.push(format!("- {q}"));
                    }
                    seen.push(t);
                }
            }
            lines.join("\n")
        }
        _ => OMITTED.to_string(),
    };

    Ok((text, completion.usage))
}
