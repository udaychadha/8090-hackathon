//! Financial Models In the Arena — Rust server & point-in-time feed ingestion CLI.
//!
//! Usage:
//!   arena                                 # Start HTTP + SPA server
//!   arena serve                           # Start HTTP + SPA server
//!   arena ingest fred                     # Download official FRED macro & T-bill series (no key needed)
//!   arena ingest edgar [SYM1 SYM2 ...]    # Download official SEC EDGAR Form 4 insider filings

use std::sync::Arc;

use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tracing_subscriber::EnvFilter;

use arena::agents::intake::IntakeSessionStore;
use arena::api::build_router;
use arena::api::state::AppState;
use arena::config::ServerConfig;
use arena::data::feeds::{ingest_fred_macro, ingest_sec_form4, DEFAULT_FRED_SERIES};
use arena::llm::LlmClient;
use arena::store::RecordStore;

#[tokio::main]
async fn main() {
    let _ = dotenvy::dotenv();
    let _ = dotenvy::from_filename("runs/secrets.env");

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("arena=info,info")),
        )
        .init();

    let args: Vec<String> = std::env::args().collect();
    let config = ServerConfig::from_env();

    if args.get(1).map(|s| s.as_str()) == Some("ingest") {
        let feed = args.get(2).map(|s| s.as_str()).unwrap_or("");
        match feed {
            "fred" => {
                let series: Vec<&str> = if args.len() > 3 {
                    args[3..].iter().map(|s| s.as_str()).collect()
                } else {
                    DEFAULT_FRED_SERIES.iter().map(|(id, _)| *id).collect()
                };
                match ingest_fred_macro(&config.data_dir, &series).await {
                    Ok(n) => {
                        tracing::info!(
                            "Ingested {n} FRED macro observations into {}/events/macro_fred.parquet",
                            config.data_dir.display()
                        );
                    }
                    Err(e) => {
                        tracing::error!("FRED ingestion failed: {e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "edgar" => {
                let symbols: Vec<String> = if args.len() > 3 {
                    args[3..].to_vec()
                } else {
                    ["AAPL", "MSFT", "NVDA", "AMZN", "GOOGL", "META", "TSLA", "JPM", "XOM", "UNH"]
                        .iter()
                        .map(|s| s.to_string())
                        .collect()
                };
                let ua = std::env::var("SEC_USER_AGENT")
                    .unwrap_or_else(|_| "FinancialModelsArena/0.1 (research@example.com)".to_string());
                match ingest_sec_form4(&config.data_dir, &symbols, &ua).await {
                    Ok(n) => {
                        tracing::info!(
                            "Ingested {n} SEC Form 4 filings into {}/events/sec_form4.parquet",
                            config.data_dir.display()
                        );
                    }
                    Err(e) => {
                        tracing::error!("SEC EDGAR ingestion failed: {e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            _ => {
                eprintln!("Usage: arena ingest <fred|edgar> [series_or_symbols...]");
                std::process::exit(2);
            }
        }
    }

    let store = RecordStore::open(&config.runs_dir).expect("Failed to open SQLite store");
    match store.recover_interrupted_runs() {
        Ok(0) => {}
        Ok(n) => tracing::warn!("Marked {n} interrupted RUNNING runs as FAILED on startup"),
        Err(e) => tracing::error!("Startup recovery check failed: {e}"),
    }

    let bind_addr = config.bind_addr.clone();
    let serving_spa = config.web_dist_dir.join("index.html").exists();
    let allow_server_keys = config.allow_server_keys;
    let state = AppState {
        run_slots: Arc::new(Semaphore::new(config.max_concurrent_runs.max(1))),
        config,
        store,
        llm: LlmClient::new(),
        intake_sessions: IntakeSessionStore::default(),
    };

    let app = build_router(state);
    let listener = TcpListener::bind(&bind_addr)
        .await
        .expect("Failed to bind TCP listener");

    tracing::info!(
        "Financial Models In the Arena (Rust) listening on http://{bind_addr} (SPA={}, allow_server_keys={allow_server_keys})",
        if serving_spa { "enabled" } else { "dev-proxy" }
    );

    axum::serve(listener, app).await.expect("Server error");
}
