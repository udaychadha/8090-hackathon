//! StrategySpec — shared contract between both front doors (PDF Extractor and English Intake)
//! and the downstream three-worker factory pipeline.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::data::Frequency;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StrategySpec {
    pub paper_id: String,
    pub title: String,
    #[serde(default = "default_category")]
    pub category: String,
    #[serde(default = "default_source_kind")]
    pub source_kind: String, // "paper" | "described"
    #[serde(default = "default_test_type")]
    pub test_type: String, // "replication" | "transfer" | "original"
    pub hypothesis: String,
    pub frequency: Frequency,
    pub universe: Vec<String>,
    #[serde(default)]
    pub signal_rules: Vec<String>,
    #[serde(default)]
    pub entry_rules: Vec<String>,
    #[serde(default)]
    pub exit_rules: Vec<String>,
    #[serde(default)]
    pub position_sizing: String,
    #[serde(default)]
    pub parameters: serde_json::Map<String, Value>,
    #[serde(default)]
    pub claimed_metrics: serde_json::Map<String, Value>,
    #[serde(default)]
    pub ambiguities: Vec<String>,
    #[serde(default)]
    pub extra: Vec<String>,
    #[serde(default)]
    pub data_notes: Vec<String>,
}

fn default_category() -> String {
    "quantitative".to_string()
}

fn default_source_kind() -> String {
    "described".to_string()
}

fn default_test_type() -> String {
    "original".to_string()
}

impl StrategySpec {
    pub fn claimed_sharpe(&self) -> Option<f64> {
        self.claimed_metrics
            .get("sharpe")
            .and_then(|v| v.as_f64())
    }
}
