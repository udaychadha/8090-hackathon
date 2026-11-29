//! Immutable eval thresholds — exact mirror of `factory/evals/config.py`.
//!
//! Agents may not tune these defaults to make a strategy or fixture pass.

use std::path::PathBuf;

/// Shared round-trip cost (bps) used by Evals 2 (pass rule), 3, 4, 5.
pub const BASE_COST_BPS: f64 = 5.0;

// Eval 1 — lookahead
pub const LOOKAHEAD_CUT_FRACTIONS: [f64; 5] = [0.30, 0.45, 0.60, 0.75, 0.90];
pub const LOOKAHEAD_TOLERANCE: f64 = 1e-9;

// Eval 2 — friction
pub const FRICTION_BPS_GRID: [f64; 4] = [0.0, 2.0, 5.0, 10.0];
pub const FRICTION_MIN_SHARPE: f64 = 0.5;

// Eval 3 — sensitivity
pub const SENSITIVITY_JITTERS: [f64; 4] = [-0.20, -0.10, 0.10, 0.20];
pub const SENSITIVITY_MAX_PARAMS: usize = 4;
pub const SENSITIVITY_MIN_RATIO: f64 = 0.5;

// Eval 4 — decay
pub const DECAY_MIN_RATIO: f64 = 0.5;
pub const CONCENTRATION_WINDOW_DAYS: usize = 5;
pub const CONCENTRATION_MAX_SHARE: f64 = 0.60;

// Eval 5 — deflated Sharpe
pub const DSR_MIN: f64 = 0.95;
pub const DSR_MIN_TRIALS: usize = 3;

/// Numerical guard for constant return series (not a pass threshold).
pub const STD_FLOOR: f64 = 1e-12;

/// Split ratios (chronological, per tier). HOLDOUT stays sealed.
pub const SPLIT_IS_FRACTION: f64 = 0.60;
pub const SPLIT_OOS_FRACTION: f64 = 0.20;

/// Schema version matching persisted records in `runs/factory.db`.
pub const SCHEMA_VERSION: &str = "1.1.0";

/// Known survivorship limitation for the daily S&P 500 universe.
pub const DAILY_LIMITATION: &str =
    "The daily universe is today's S&P 500 membership; results carry survivorship bias.";

pub const INTRADAY_UNIVERSE: &[&str] = &[
    "SPY", "QQQ", "IWM", "DIA", "TLT", "GLD", "XLF", "XLE", "XLK", "XLV", "XLY", "XLP", "XLI",
    "XLU", "KO", "PEP", "XOM", "CVX", "NVDA", "AMD", "JPM", "BAC", "V", "MA", "HD", "LOW", "GS",
    "MS", "UPS", "FDX", "WMT", "TGT", "MRK", "PFE", "AAPL", "MSFT", "AMZN", "GOOGL", "META",
    "TSLA", "NFLX", "AVGO", "COST", "UNH", "JNJ", "PG", "DIS", "CSCO", "INTC", "BA",
];

pub const DAILY_ETFS: &[&str] = &["SPY", "QQQ", "TLT", "GLD"];

/// Runtime server configuration loaded from environment variables.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub root: PathBuf,
    pub data_dir: PathBuf,
    pub runs_dir: PathBuf,
    pub web_dist_dir: PathBuf,
    pub bind_addr: String,
    /// When false (recommended for public prod), live runs require BYOK headers.
    pub allow_server_keys: bool,
    /// Maximum concurrent live runs (protects small prod servers).
    pub max_concurrent_runs: usize,
    /// Expose raw dataset previews? Always seals HOLDOUT; can also be restricted in public prod.
    pub public_data_preview: bool,
}

impl ServerConfig {
    pub fn from_env() -> Self {
        let root = std::env::var("ARENA_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let data_dir = std::env::var("ARENA_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| root.join("data"));
        let runs_dir = std::env::var("ARENA_RUNS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| root.join("runs"));
        let web_dist_dir = std::env::var("ARENA_WEB_DIST")
            .map(PathBuf::from)
            .unwrap_or_else(|_| root.join("web").join("dist"));
        let host = std::env::var("ARENA_HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
        let port = std::env::var("PORT")
            .or_else(|_| std::env::var("ARENA_PORT"))
            .unwrap_or_else(|_| "8000".to_string());
        let allow_server_keys = std::env::var("ARENA_ALLOW_SERVER_KEYS")
            .map(|v| matches!(v.to_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(true);
        let max_concurrent_runs = std::env::var("ARENA_MAX_CONCURRENT_RUNS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(2);
        let public_data_preview = std::env::var("ARENA_PUBLIC_DATA_PREVIEW")
            .map(|v| matches!(v.to_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(true);

        Self {
            root,
            data_dir,
            runs_dir,
            web_dist_dir,
            bind_addr: format!("{host}:{port}"),
            allow_server_keys,
            max_concurrent_runs,
            public_data_preview,
        }
    }
}
