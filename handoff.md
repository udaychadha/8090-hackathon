# Handoff — Financial Models In the Arena (`rust-rewrite`)

_Last updated: 2026-12-28 (PT)_

This document captures everything built, changed, verified, discussed, and still uncommitted across the Rust rewrite session on branch `rust-rewrite`.

---

## 1. TL;DR / Current State

- **Active branch:** `main` (fast-forwarded from `rust-rewrite` and pushed to `origin/main` and `origin/rust-rewrite`).
- **Previous base commit:** `40d23a4` (`docs: license original project under MIT`).
- **Rust rewrite commit:** `0f4377d` (`feat(rust): rewrite arena backend in Rust with sandboxed Rhai DSL, prompt intake, BYOK, feeds & Playground`).
- **Follow-up commit (committed & pushed with this handoff):** fixes `.gitignore` (`data/` → `/data/`) so `arena/src/data/{mod,events,feeds}.rs` are tracked, adds dynamic `/v1/models` discovery + OpenAI `/v1/responses` + env-only pricing, adds distinct tearsheet chart colors + `Return %` / `$10k` axis toggle, and adds this `handoff.md`.
- **Background server:** Stopped due to server restart (previously ran on `http://127.0.0.1:8080`). Release binary is built and ready at `arena/target/release/arena` (23 MB).
- **Built frontend bundle:** `web/dist/` is freshly built (`index-BKMWDZ35.js`, `index-CMqgcquB.css`).

> **Fixed `.gitignore` catch:** Line 13 of [`.gitignore`](.gitignore) previously had unanchored `data/`, which had silently excluded **`arena/src/data/mod.rs`**, **`arena/src/data/events.rs`**, and **`arena/src/data/feeds.rs`** from `0f4377d`. It is now anchored to `/data/` and all three Rust source files are committed and tracked while `/data/` stays strictly ignored.

---

## 2. What Was Built & Committed (`0f4377d` on `rust-rewrite`)

### Decisions made
- **Architecture:** Full Rust backend + sandboxed Rhai quant DSL/scripting (single binary, genuinely sandboxed for public prod, fast), reusing the existing React/TS frontend (`web/`).
- **Public deployment / cost control:** Public read-only showcase (browse runs/leaderboard/graveyard/evals free) + **BYOK (Bring Your Own API Key)** for live Prompt → Backtest / PDF runs.
- **License bonus:** Replaces Python/PyMuPDF (AGPL) with pure-Rust `lopdf` (MIT).
- **Toolchain upgrade:** Updated local Rust stable toolchain from `1.79.0` to `1.100.1` so `edition2024` transitive crates resolved cleanly.

### Rust backend (`arena/`, ~10.4k LOC)
- **Config ([`arena/src/config.rs`](arena/src/config.rs)):** Exact mirror of immutable eval thresholds from `factory/evals/config.py`, plus `ServerConfig` env flags (`ARENA_ROOT`, `ARENA_DATA_DIR`, `ARENA_RUNS_DIR`, `ARENA_WEB_DIST`, `ARENA_HOST`, `PORT`/`ARENA_PORT`, `ARENA_ALLOW_SERVER_KEYS`, `ARENA_MAX_CONCURRENT_RUNS`, `ARENA_PUBLIC_DATA_PREVIEW`).
- **Parquet / Arrow Data Loader ([`arena/src/data/mod.rs`](arena/src/data/mod.rs), [`events.rs`](arena/src/data/events.rs)):** Reads existing `data/1day/`, `data/1min/`, and `data/events/*.parquet` with strict chronological `IS` / `OOS` slicing (`HOLDOUT` remains sealed). *NOTE: currently gitignored by `data/` — see Section 1!*
- **Point-in-Time Feed Ingestion ([`arena/src/data/feeds.rs`](arena/src/data/feeds.rs), [`main.rs`](arena/src/main.rs)):**
  - `arena ingest fred` — zero-key public FRED CSVs (`DTB3`, `T10Y2Y`, `BAMLH0A0HYM2`, `VIXCLS`) with conservative next-day `14:30 UTC` `available_at`.
  - `arena ingest edgar [SYMS...]` — official SEC EDGAR Form 4 filings using exact `acceptanceDateTime` as `available_at`.
  - Writes SHA-256 manifests and normalized Parquet files under `data/events/`. *NOTE: currently gitignored by `data/` — see Section 1!*
- **Deterministic Backtest Engine ([`arena/src/engine/mod.rs`](arena/src/engine/mod.rs)):** Mirrors `factory/engine.py` (1-bar execution lag, NY session daily compounding, turnover & round-trip bps costs, drawdown, Sharpe, missing-price erroring, gross exposure validation).
- **Sandboxed Rhai Quant DSL ([`arena/src/dsl/mod.rs`](arena/src/dsl/mod.rs), [`series.rs`](arena/src/dsl/series.rs)):**
  - Zero filesystem/network/clock/randomness access; hard caps (`10M` ops, 32 call levels, 64 expr depth, 500k array size, 64 KB strings).
  - Runs every strategy **twice** to prove determinism.
  - Vectorized Rust `Series` indicators (`sma`, `ema`, `rolling_std`, `rolling_min`, `rolling_max`, `rolling_sum`, `zscore`, `rsi`, `ewm_vol`, `pct_change`, `log_returns`, `lag`, `diff`, `crossover`, `cum_max`, `drawdown`, `damp`, etc.). Blocks negative `lag(...)`.
  - Portfolio & low-turnover helpers: `normalize_gross`, `equal_weight_long`, `long_short_rank`, `inv_vol_weight`, `damp_turnover`, **`rebalance_every(weights, period)`**, **`rebalance_band(weights, threshold)`**, **`vol_target(weights, vols, target_ann_vol)`**.
  - Point-in-time macro & event helpers (strictly `available_at`-gated): `bars["_macro"]`, `event_count(...)`, `event_imbalance(...)`.
- **All 5 Deterministic Evals + Gross Diagnostics ([`arena/src/evals/`](arena/src/evals/mod.rs)):** Lookahead (1), Friction (2), Sensitivity (3), Decay with `2026-11-14-eval45-global-v2` positivity guards (4), Deflated Sharpe with global trial cohort across all non-void, non-control variants that reached Eval 2 (5), plus separate 0-bps `gross_diagnostics`, Buy-and-Hold SPY control overlay (`compute_spy_benchmark`), yearly net performance breakdown (`compute_yearly_breakdown`), and diagnostic excess OOS Sharpe over FRED `DTB3` (`compute_excess_oos_sharpe`).
- **SQLite Record Store ([`arena/src/store/mod.rs`](arena/src/store/mod.rs), [`views.rs`](arena/src/store/views.rs)):** 100% compatible with existing `runs/factory.db` + `runs/events.jsonl` (adds `draft_specs` table and recovers interrupted `RUNNING` runs on startup).
- **Agents & Orchestrator ([`arena/src/agents/`](arena/src/agents/mod.rs), [`orchestrator.rs`](arena/src/orchestrator.rs)):**
  - `intake.rs` — plain-English prompt → `StrategySpec` (`source_kind: "described"`, `test_type: "original"`) with optional multi-turn clarification.
  - `extractor.rs` — pure-Rust `lopdf` PDF text extraction → `StrategySpec`.
  - `worker.rs` — parallel A (literal), B (conservative/inv-vol/damped), C (regime-filtered) Rhai workers + bounded bug-only self-heal (max 3 attempts; never heals Eval 2–5 failures).
  - `critic.rs` — model selects 1–3 fixed qualitative topic IDs; deterministic wording only.
- **Axum HTTP/SSE API + SPA Server ([`arena/src/api/`](arena/src/api/mod.rs)):** Serves `/api/*` (runs, SSE replay/live stream, leaderboard, tearsheets with on-the-fly SPY benchmark & yearly breakdown for legacy variants, graveyard, sources, catalog, contract, universe, read-only Rust eval source on `/api/evals/schema`, `POST /api/intake`, JSON & PDF `POST /api/runs`, `GET /api/playground/templates`, `POST /api/playground/run`) and `web/dist/` SPA fallback from a single binary.

### Frontend (`web/`)
- **Prompt → Backtest & BYOK ([`web/src/pages/Runs.tsx`](web/src/pages/Runs.tsx), [`web/src/byok.ts`](web/src/byok.ts), [`web/src/api.ts`](web/src/api.ts), [`web/src/types.ts`](web/src/types.ts)):** Enabled English intake chat with starter prompts, live spec review, `sessionStorage`-only BYOK key entry sent via `X-LLM-*` headers.
- **Zero-Key Interactive Rhai Playground ([`web/src/pages/Playground.tsx`](web/src/pages/Playground.tsx), [`web/src/App.tsx`](web/src/App.tsx)):** New `/playground` tab with 4 starter templates (Vol-Scaled Trend w/ Rebalance Band, Monthly Mega-Cap Momentum, Macro & VIX Regime Rotation, Congress Disclosure Flow) running all 5 evals + 0-bps gross diagnostics in ~30 ms with zero API key and without polluting the persistent Eval 5 trial cohort. Also added "Open in Playground →" link on Rhai tearsheets.
- **Tearsheet Overlays ([`web/src/components/Charts.tsx`](web/src/components/Charts.tsx), [`web/src/pages/Results.tsx`](web/src/pages/Results.tsx)):** Added SPY control overlay, `DTB3` excess OOS Sharpe diagnostic line, and Yearly Net Performance Breakdown table.

### Deployment, Docs & Tooling
- [`Dockerfile`](Dockerfile) — multi-stage Node 22 + Rust 1-slim + Debian bookworm runtime (`ARENA_ALLOW_SERVER_KEYS=false`, `ARENA_PUBLIC_DATA_PREVIEW=false`, `ARENA_MAX_CONCURRENT_RUNS=2`).
- [`docker-compose.yml`](docker-compose.yml) — mounts `./data:ro`, `./runs`, `./strategies`.
- [`fly.toml`](fly.toml) — 1 GB shared VM + 1 GB persistent volume (`/mnt/arena`), auto-stop when idle, `/api/health` check.
- [`docs/DEPLOY.md`](docs/DEPLOY.md) — local run, Fly.io (~$5/mo), Docker Compose, security/licensing defaults.
- [`docs/CLOUD_ARCHITECTURE.md`](docs/CLOUD_ARCHITECTURE.md) — full PostgreSQL 16 + TimescaleDB ontology & SQL DDL (`instruments`, SCD-2 `instrument_symbols`, `universe_memberships`, `corporate_actions`, `price_bars` hypertable, `visible_price_bars` HOLDOUT-sealing view, bi-temporal `macro_observations` & `event_facts`, `arena_*` tables), Stage 1 lean cloud vs Stage 2 Kubernetes (CloudNativePG, read replica, `LISTEN/NOTIFY` SSE, zero-egress worker `NetworkPolicy`, CronJobs), and incremental Rust migration plan (`sqlx`).
- [`scripts/smoke_rust_server.sh`](scripts/smoke_rust_server.sh) — automated live smoke test (health, SPA, leaderboard, eval schema, graveyard, 401 without BYOK, Playground templates & live run).

---

## 3. Uncommitted Changes in Working Tree

### A. Dynamic model discovery from active key(s) + OpenAI `/v1/responses` + env-only pricing
Eliminated all hardcoded model IDs (`gpt-4o`, older Claude IDs) and hardcoded price tables.

- [`arena/src/llm/mod.rs`](arena/src/llm/mod.rs):
  - Removed `LlmCredentials::default_model` and hardcoded price table.
  - Added `ModelInfo`, `LlmCredentials::parse_model_spec`, `configured_env_roles()`, `server_api_keys()`, `from_provider_env()`.
  - Added `RunCredentials` (`Byok(LlmCredentials)` vs `ServerEnv { override_model }`) with `for_role(role)` so server `.env` runs keep per-role models (`EXTRACTOR_MODEL`, `WORKER_MODEL`, `CRITIC_MODEL`, `INTAKE_MODEL`).
  - Added `LlmClient::list_models()` calling live `GET https://api.openai.com/v1/models` (filters out non-text models like whisper/tts/dall-e/embeddings/moderation/sora/realtime/audio/transcribe/image/babbage/davinci/search/computer-use; sorts newest-first) and `GET https://api.anthropic.com/v1/models`, redacting keys on errors.
  - Switched `complete_openai()` to **`POST https://api.openai.com/v1/responses`** (matching `factory/llm.py`) with `extract_openai_responses_text()`.
  - Replaced hardcoded cost estimation with `estimate_role_cost_usd()` reading `{ROLE}_INPUT_USD_PER_MTOK` / `{ROLE}_OUTPUT_USD_PER_MTOK` from env (returns `None` when unset).
  - Added 5 new unit tests.
- [`arena/src/api/state.rs`](arena/src/api/state.rs): added `infer_provider()` and `resolve_run_credentials()`; BYOK requests now require an explicit `X-LLM-Model` header (`422` if omitted — no silent fallback).
- [`arena/src/api/runs.rs`](arena/src/api/runs.rs) & [`arena/src/api/mod.rs`](arena/src/api/mod.rs): added **`GET /api/llm/models`** and wired `RunCredentials` into `start_run_json` / `start_run_pdf`.
- [`arena/src/orchestrator.rs`](arena/src/orchestrator.rs): updated `RunContext.creds` to `RunCredentials` and resolved per-role creds for extractor, worker/heal, and critic.
- [`arena/src/agents/critic.rs`](arena/src/agents/critic.rs), [`extractor.rs`](arena/src/agents/extractor.rs), [`intake.rs`](arena/src/agents/intake.rs), [`worker.rs`](arena/src/agents/worker.rs): bumped `max_tokens` (`critic`: `256`→`512`; `extractor`, `intake`, `worker`, `heal`: `4096`) so reasoning models don't truncate mid-output.
- [`web/src/types.ts`](web/src/types.ts), [`web/src/byok.ts`](web/src/byok.ts), [`web/src/api.ts`](web/src/api.ts), [`web/src/pages/Runs.tsx`](web/src/pages/Runs.tsx):
  - Removed `DEFAULT_MODELS`; added `inferProviderFromKey()` (`sk-ant-` → Anthropic, `sk-` → OpenAI) and `api.llmModels()`.
  - Replaced hardcoded `<select>` with live model discovery on mount and via **Load models** button; defaults to server `.env` role models when no BYOK key is set, auto-selects first returned model for BYOK keys, and falls back to a text input before a key is loaded in BYOK-only mode.
- [`web/tests/submission.test.tsx`](web/tests/submission.test.tsx): updated mocks for `/api/llm/models` and added test verifying `gpt-4o` never appears and selected key model (`gpt-6.1-sol`) is forwarded.

### B. Readable tearsheet equity chart (colors + `Return %` / `$10k` axis)
- [`web/src/tokens.css`](web/src/tokens.css): added `--chart-net` (`#5b97d8` dark / `#1f6feb` paper), `--chart-gross` (`#b69ef5` dark / `#7c4dff` paper), and `--chart-benchmark` (`#e0a94f` dark / `#b4690e` paper). Kept green reserved strictly for `VERIFIED` status.
- [`web/src/styles.css`](web/src/styles.css): styled `.line-net` (solid 2.5 px), `.line-gross` (dashed 2 px), `.line-benchmark` (solid 2 px), legend swatches, `.point-{net,gross,benchmark}` hover dots, `.baseline-zero`, `.chart-toolbar-actions`, and `.chart-mode-toggle`.
- [`web/src/components/InteractiveChart.tsx`](web/src/components/InteractiveChart.tsx): added `seriesKind()`, optional `formatY` / `baseline` / `controls` on `ChartModel` (in both inline and expanded dialog views), widened left margin (`58`→`68`), and painted `model.primary` (`net of 5 bps`) last so it always sits on top.
- [`web/src/components/Charts.tsx`](web/src/components/Charts.tsx):
  - Default y-axis changed from bare equity index (`0.72`–`3.41`) to **Cumulative Return %** with a dashed `0%` breakeven baseline.
  - Added **`Return %` / `$10k`** toggle (underlying point values remain exact equity index floats).
  - Legend shows final total returns (e.g., `net of 5 bps (+148.1%)`, `SPY buy & hold (+212.4%)`).
  - Hover tooltip now includes `Net cumulative`, `SPY cumulative`, and **`Net vs SPY`** percentage-point spread (plus `$10k start` values in `$10k` mode).
- [`web/tests/charts.test.tsx`](web/tests/charts.test.tsx): added tests for distinct series/legend classes, `%` y-axis ticks, `Net vs SPY` tooltip spread, and `$10k` toggle.

### C. Pre-existing uncommitted files (do NOT accidentally discard or overwrite)
- `report/wo12-runs.json` — modified before this session started (94 insertions, 2 deletions).
- `wiki/graveyard.md` — modified before this session started (30 insertions).

---

## 4. Benchmarks & Verified Test Results

- **Rust (`cargo test --offline --release --manifest-path arena/Cargo.toml`):** **21/21 passed** (16 unit + 5 integration).
  - Full 5-eval pass on 10 years of real `data/1day/` (`SPY`, `QQQ`, `TLT`, `GLD` with `rebalance_band`): **~29.6 ms** (down from ~12.3 s in Python/pandas).
  - 175,446 1-minute `SPY` bars executed **twice** for determinism in sandboxed Rhai: **~19.4 ms**.
  - Turnover test: `raw=0.3465`, `rebalance_band(0.60)=0.2089`, `rebalance_every(21)=0.0586`.
  - Causal Congress event + macro filter passes Eval 1 lookahead and blocks future-dated disclosures.
- **Frontend (`cd web && npm test && npm run build`):** **13/13 test files, 51/51 tests passed**, built `index-BKMWDZ35.js` + `index-CMqgcquB.css` cleanly.
- **Live HTTP/SPA verification:**
  - `scripts/smoke_rust_server.sh 18080`: passed health, SPA, 25 showcase leaderboard rows (at time of test), eval schema, graveyard, `401` on `POST /api/intake` without BYOK, 4 Playground templates, and live `POST /api/playground/run`.
  - `GET http://127.0.0.1:8080/api/llm/models`: returned live OpenAI models (`gpt-6.1-sol`, `gpt-6-astra`, `gpt-6.3-astra`, etc.) and `configured_roles` from `.env` with zero keys leaked.
  - `grep -rn "gpt-4o\|DEFAULT_MODELS\|default_model(" arena/src/ web/src/`: **0 matches**.

---

## 5. Local Data & Runtime State

- **Market & event data (`data/`, gitignored, ~296 MB core + 94 MB raw `data/source/`):**
  - `data/1day/` — 43 MB (S&P 500 + `SPY`, `QQQ`, `TLT`, `GLD`, 2016–2026-11-12; **survivorship bias applies**).
  - `data/1min/` — 253 MB (50 liquid stocks & ETFs, 2023-11-12–2026-11-12).
  - `data/events/congress_trades.parquet` — 450 KB (30,366 rows, `unverified source`).
  - `data/events/macro_fred.parquet` — 655 KB (**40,947 live FRED observations** ingested via `arena ingest fred`: `DTB3` 18,216, `T10Y2Y` 12,619, `BAMLH0A0HYM2` 786, `VIXCLS` 9,326).
- **SQLite records (`runs/factory.db`, gitignored):** currently has **17 runs**, **40 variants**, **661 events** (up from 11/25/533 after the user tested live runs, including `r_6828fe4d7294` which used `gpt-4o` before the dynamic model fix).
- **Server `.env` non-secret model config:** `EXTRACTOR_MODEL=openai:gpt-6-astra`, `WORKER_MODEL=openai:gpt-6.1-sol`, `CRITIC_MODEL=openai:gpt-6.1-sol` (plus matching `*_INPUT_USD_PER_MTOK`, `*_OUTPUT_USD_PER_MTOK`, and cache rates). Never commit `.env` or keys.
- **Note on old Python server:** Earlier in the session an old Python FastAPI process (PID `83276`) was holding port `8000`, which is why we ran the Rust server on port `8080`.

---

## 6. Key Commands

```sh
# Run the Rust single-binary server (SPA + API)
PORT=8080 ARENA_HOST=127.0.0.1 ./arena/target/release/arena

# Refresh point-in-time free feeds (requires network)
./arena/target/release/arena ingest fred
./arena/target/release/arena ingest edgar AAPL MSFT NVDA AMZN GOOGL META TSLA JPM XOM UNH

# Run tests & rebuild
cargo test --offline --release --manifest-path arena/Cargo.toml
cargo build --offline --release --manifest-path arena/Cargo.toml
cd web && npm test && npm run build

# Live smoke test (uses ephemeral port 18080, BYOK-only defaults)
bash scripts/smoke_rust_server.sh 18080

# Deploy via Docker Compose
docker compose up -d --build
```

---

## 7. Notes from Strategy & Market Discussion

- **What's still lacking to make real money:**
  1. Point-in-time, survivorship-free equities universe (delisted stocks — e.g. Norgate / Sharadar) & differentiated non-price data (Form 4, 8-K, 13F, earnings, options skew, futures/crypto basis).
  2. Execution realism (variable spreads/impact, short borrow costs, risk-free rate deducted inside Sharpe instead of diagnostic-only).
  3. Portfolio construction (combining uncorrelated strategies, correlation matrix, drawdown kill-switches).
  4. Walk-forward / CPCV & strict one-time HOLDOUT unlock before paper trading.
  5. Live paper-trading bridge & implementation-shortfall logging (e.g., Alpaca Paper / IBKR / QuantConnect).
- **Market positioning:** Unlike "yes-man" retail AI backtesters (NexusTrade, Composer, TrendSpider, TradingView+AI) or heavy R&D loops (Microsoft RD-Agent/Qlib), this Arena's wedge is **adversarial CI/CD for trading ideas**: LLMs propose, deterministic Rust judges, bug-only self-heal, global DSR trial accounting, and a public graveyard.

---

## 8. Suggested Immediate Next Steps

1. **Fix `.gitignore` line 13 (`data/` → `/data/`)** so `arena/src/data/{mod,events,feeds}.rs` are tracked by Git! Verify with `git status` and confirm a clean Docker/CI build works.
2. **Commit & push** the `.gitignore` fix + uncommitted dynamic model discovery + tearsheet chart improvements to `origin/rust-rewrite` (keep `report/wo12-runs.json` and `wiki/graveyard.md` separate unless you want them committed).
3. **Optionally ingest SEC Form 4:** `./arena/target/release/arena ingest edgar` (remember to set `SEC_USER_AGENT` with a real contact email).
4. **Deploy:** Follow [`docs/DEPLOY.md`](docs/DEPLOY.md) for Fly.io (~$5/mo with 1 GB volume) or VPS Docker Compose.
5. **Next major architectural milestone:** Implement `TimescalePgBackend` behind `--features postgres` using the DDL & ontology in [`docs/CLOUD_ARCHITECTURE.md`](docs/CLOUD_ARCHITECTURE.md) (`sqlx` + `arena migrate-to-pg`).
6. **Check old port `8000`:** Confirm whether PID `83276` (legacy Python FastAPI) is still running and stop it if unused.
