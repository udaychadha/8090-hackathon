# Cloud Architecture, Unified Financial Ontology & Time-Series Database Plan

This document outlines how to evolve **Financial Models In the Arena** from local Parquet + SQLite files into a unified, cloud-hosted, point-in-time quantitative database and production server architecture—starting lean (no Kubernetes required on day 1) and scaling cleanly to Kubernetes when needed.

---

## 1. Database Choice: PostgreSQL + TimescaleDB

Keeping price bars in individual Parquet files and run metadata in SQLite is ideal for a single laptop, but breaks down as soon as you host multiple feeds, scheduled ingestion jobs, and concurrent web users.

**Recommended unified engine: PostgreSQL 16+ with the TimescaleDB extension.**

Why TimescaleDB beats splitting your stack (e.g., ClickHouse + Postgres, or S3 Parquet + SQLite):

| Requirement | PostgreSQL + TimescaleDB | Parquet + SQLite | ClickHouse / QuestDB |
|---|---|---|---|
| **Single source of truth** | One ACID DB for instruments, bars, events, macro vintages, AND arena runs/evals/trials | Split across ~600 files + 1 SQLite DB | Still needs Postgres for transactional app state |
| **Time-series storage & speed** | Hypertables with native columnar compression (~85–92% disk reduction; 300 MB Parquet ≈ 120–180 MB compressed) | Fast reads, awkward incremental updates | Fastest at 10B+ tick rows, overkill for <500M bars |
| **Point-in-time joins & ontology** | Full foreign keys, `tstzrange` exclusions, bi-temporal `available_at` indexes, `LATERAL` ASOF joins | Manual per-file slicing | Weak relational constraints & updates |
| **Real-time SSE & job queue** | Built-in `LISTEN/NOTIFY` for instant SSE + `FOR UPDATE SKIP LOCKED` job queue (no Redis/Kafka needed) | Polling `events.jsonl` / SQLite | Needs external queue |
| **Security & HOLDOUT sealing** | Enforce `HOLDOUT` isolation via PostgreSQL Row-Level Security (RLS) / read-only views per DB role | App-layer only | Manual |

*(If you eventually grow past ~1 billion tick/quote rows, keep PostgreSQL+TimescaleDB as the system of record for daily/minute bars, events, ontology, and runs, and archive raw L2/tick data to S3 Parquet/Iceberg queried via DuckDB/DataFusion.)*

---

## 2. Unified Financial Data Ontology & Schema (SQL DDL)

A serious quant database separates **immutable security identity** from **mutable ticker symbols**, and separates **when an event happened (`occurred_at`)** from **when the market could legally know it (`available_at`)**.

```sql
-- Enable TimescaleDB + range exclusion indexes
CREATE EXTENSION IF NOT EXISTS timescaledb;
CREATE EXTENSION IF NOT EXISTS btree_gist;

-- ============================================================================
-- A. SECURITY MASTER & POINT-IN-TIME ONTOLOGY (Eliminates Survivorship Bias)
-- ============================================================================

CREATE TABLE instruments (
    instrument_id   UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    asset_class     TEXT NOT NULL CHECK (asset_class IN ('equity', 'etf', 'future', 'crypto', 'index', 'macro')),
    primary_exchange TEXT,                  -- e.g. 'XNYS', 'XNAS'
    currency        TEXT NOT NULL DEFAULT 'USD',
    figi            TEXT UNIQUE,            -- OpenFIGI permanent identifier
    cik             TEXT,                   -- SEC EDGAR Central Index Key (10 digits)
    sector          TEXT,                   -- GICS Sector
    sub_industry    TEXT,                   -- GICS Sub-Industry
    listed_at       DATE,
    delisted_at     DATE,                   -- NULL if active; preserved forever when delisted!
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- SCD Type-2 ticker history: prevents collisions when tickers are renamed (FB -> META) or recycled.
CREATE TABLE instrument_symbols (
    instrument_id   UUID NOT NULL REFERENCES instruments(instrument_id),
    symbol          TEXT NOT NULL,
    valid_range     DATERANGE NOT NULL,
    PRIMARY KEY (instrument_id, symbol, valid_range),
    EXCLUDE USING gist (symbol WITH =, valid_range WITH &&)
);

-- Point-in-time index/universe membership (solves S&P 500 survivorship bias).
CREATE TABLE universe_memberships (
    universe_name   TEXT NOT NULL,          -- e.g. 'SP500', 'INTRADAY_50', 'DAILY_ETFS'
    instrument_id   UUID NOT NULL REFERENCES instruments(instrument_id),
    valid_range     DATERANGE NOT NULL,
    source          TEXT NOT NULL,
    PRIMARY KEY (universe_name, instrument_id, valid_range)
);

CREATE TABLE corporate_actions (
    action_id       BIGSERIAL PRIMARY KEY,
    instrument_id   UUID NOT NULL REFERENCES instruments(instrument_id),
    action_type     TEXT NOT NULL CHECK (action_type IN ('split', 'dividend', 'merger', 'spinoff', 'delisting')),
    ex_date         DATE NOT NULL,
    available_at    TIMESTAMPTZ NOT NULL,
    factor          DOUBLE PRECISION,       -- split ratio or cash dividend per share
    payload         JSONB NOT NULL DEFAULT '{}'
);

-- ============================================================================
-- B. MARKET DATA HYPERTABLE (Price Bars)
-- ============================================================================

CREATE TABLE price_bars (
    ts              TIMESTAMPTZ NOT NULL,   -- UTC bar start (1min) or NY midnight UTC label (1day)
    instrument_id   UUID NOT NULL REFERENCES instruments(instrument_id),
    frequency       TEXT NOT NULL CHECK (frequency IN ('1min', '1day')),
    open            DOUBLE PRECISION NOT NULL CHECK (open > 0),
    high            DOUBLE PRECISION NOT NULL CHECK (high >= GREATEST(open, close, low)),
    low             DOUBLE PRECISION NOT NULL CHECK (low > 0 AND low <= LEAST(open, close, high)),
    close           DOUBLE PRECISION NOT NULL CHECK (close > 0),
    volume          DOUBLE PRECISION NOT NULL CHECK (volume >= 0),
    is_filled       BOOLEAN NOT NULL DEFAULT false,
    feed            TEXT NOT NULL,          -- 'alpaca_sip', 'databento', 'norgate'
    adjustment      TEXT NOT NULL DEFAULT 'all',
    PRIMARY KEY (frequency, instrument_id, ts)
);

SELECT create_hypertable('price_bars', by_range('ts', INTERVAL '3 months'));
ALTER TABLE price_bars SET (
    timescaledb.compress,
    timescaledb.compress_segmentby = 'frequency, instrument_id',
    timescaledb.compress_orderby = 'ts ASC'
);
SELECT add_compression_policy('price_bars', INTERVAL '30 days');

-- Immutable chronological IS / OOS / HOLDOUT split boundaries per tier.
CREATE TABLE dataset_splits (
    frequency       TEXT PRIMARY KEY CHECK (frequency IN ('1min', '1day')),
    is_start        TIMESTAMPTZ NOT NULL,
    is_end          TIMESTAMPTZ NOT NULL,
    oos_start       TIMESTAMPTZ NOT NULL,
    oos_end         TIMESTAMPTZ NOT NULL,
    holdout_start   TIMESTAMPTZ NOT NULL,
    holdout_end     TIMESTAMPTZ NOT NULL,
    frozen_at       TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Database-level HOLDOUT seal: application role only queries this view!
CREATE VIEW visible_price_bars AS
SELECT b.*
FROM price_bars b
JOIN dataset_splits s ON s.frequency = b.frequency
WHERE b.ts <= s.oos_end;

-- ============================================================================
-- C. BI-TEMPORAL MACRO & EVENT HYPERTABLES (Zero Lookahead By Construction)
-- ============================================================================

-- Point-in-time macro series (FRED / ALFRED): preserves revision vintages.
CREATE TABLE macro_observations (
    available_at    TIMESTAMPTZ NOT NULL,   -- When the public could first observe this print
    series_id       TEXT NOT NULL,          -- e.g. 'DTB3', 'T10Y2Y', 'BAMLH0A0HYM2', 'VIXCLS'
    observation_date DATE NOT NULL,
    value           DOUBLE PRECISION NOT NULL,
    source          TEXT NOT NULL,
    PRIMARY KEY (series_id, observation_date, available_at)
);
SELECT create_hypertable('macro_observations', by_range('available_at', INTERVAL '1 year'));

-- Unified point-in-time event store: SEC Form 4, 8-K, 13F, earnings, Congress disclosures.
CREATE TABLE event_facts (
    available_at    TIMESTAMPTZ NOT NULL,   -- Strict availability gate (e.g. SEC acceptanceDateTime)
    event_id        BIGSERIAL,
    dataset         TEXT NOT NULL,          -- 'sec_form4', 'congress_trades', 'sec_8k', 'earnings'
    instrument_id   UUID REFERENCES instruments(instrument_id),
    symbol          TEXT NOT NULL,
    occurred_at     TIMESTAMPTZ,            -- Underlying transaction/event date (NEVER used for gating!)
    event_type      TEXT NOT NULL,          -- 'purchase', 'sale', 'form_4', 'earnings_surprise'
    numeric_value   DOUBLE PRECISION,
    verified_source BOOLEAN NOT NULL DEFAULT false,
    provenance_url  TEXT,
    payload         JSONB NOT NULL DEFAULT '{}',
    PRIMARY KEY (dataset, available_at, event_id)
);
SELECT create_hypertable('event_facts', by_range('available_at', INTERVAL '1 year'));
CREATE INDEX idx_event_facts_lookup ON event_facts (dataset, symbol, available_at DESC);

-- ============================================================================
-- D. ARENA GOVERNANCE, RUNS & GLOBAL TRIAL COHORT (Replaces runs/factory.db)
-- ============================================================================

CREATE TABLE arena_sources (
    source_id       TEXT PRIMARY KEY,
    title           TEXT NOT NULL,
    source_kind     TEXT NOT NULL CHECK (source_kind IN ('paper', 'described')),
    spec            JSONB NOT NULL,
    provenance      JSONB NOT NULL DEFAULT '{}',
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    voided          BOOLEAN NOT NULL DEFAULT false
);

CREATE TABLE arena_runs (
    run_id          TEXT PRIMARY KEY,
    source_id       TEXT REFERENCES arena_sources(source_id),
    status          TEXT NOT NULL,
    wall_seconds    DOUBLE PRECISION,
    estimated_cost  DOUBLE PRECISION,
    payload         JSONB NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    voided          BOOLEAN NOT NULL DEFAULT false
);

CREATE TABLE arena_variants (
    variant_id      TEXT PRIMARY KEY,
    run_id          TEXT NOT NULL REFERENCES arena_runs(run_id),
    source_id       TEXT NOT NULL REFERENCES arena_sources(source_id),
    variant         TEXT NOT NULL CHECK (variant IN ('A', 'B', 'C')),
    status          TEXT NOT NULL,
    evals_passed    SMALLINT NOT NULL DEFAULT 0,
    reached_eval_2  BOOLEAN NOT NULL DEFAULT false,
    is_control      BOOLEAN NOT NULL DEFAULT false,
    oos_daily_sharpe DOUBLE PRECISION,
    verified_sharpe DOUBLE PRECISION,
    break_even_bps  DOUBLE PRECISION,
    code            TEXT,
    payload         JSONB NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    voided          BOOLEAN NOT NULL DEFAULT false
);

-- Fast index for Eval 5 global Deflated Sharpe trial cohort across all non-void, non-control runs:
CREATE INDEX idx_eval5_cohort ON arena_variants (variant_id)
    WHERE voided = false AND is_control = false AND reached_eval_2 = true;

CREATE TABLE arena_events (
    seq             BIGSERIAL PRIMARY KEY,
    run_id          TEXT NOT NULL REFERENCES arena_runs(run_id),
    stage           TEXT NOT NULL,
    variant         TEXT,
    status          TEXT NOT NULL,
    message         TEXT NOT NULL,
    data            JSONB NOT NULL DEFAULT '{}',
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    voided          BOOLEAN NOT NULL DEFAULT false
);
CREATE INDEX idx_arena_events_run_seq ON arena_events (run_id, seq ASC);
```

---

## 3. Cloud Deployment Architecture: Start Lean, Scale to Kubernetes

You do **not** need Kubernetes on day 1 just to run PostgreSQL/TimescaleDB + a single 22 MB Rust binary. Pick the stage that matches your traffic and ops budget:

### Stage 1 — Lean Managed Cloud (Recommended Now · ~\$20–\$45/mo)

```
                     ┌──────────────────────────────┐
   Browser / Blog ──►│  Fly.io / Cloud Run / VPS    │
                     │  arena (single Rust binary)  │
                     │  - Serves React SPA + /api/* │
                     │  - Sandboxed Rhai Playground │
                     │  - BYOK LLM calls            │
                     └──────────────┬───────────────┘
                                    │ Private TLS / WireGuard
                     ┌──────────────▼───────────────┐
                     │  Managed Timescale Cloud     │
                     │  (or Hetzner VPS + Postgres  │
                     │   + TimescaleDB + pgBackRest)│
                     └──────────────▲───────────────┘
                                    │ Daily 16:30 ET CronJob
                     ┌──────────────┴───────────────┐
                     │  arena ingest fred / edgar / │
                     │  alpaca (GitHub Action or    │
                     │  scheduled Fly Machine)      │
                     └──────────────────────────────┘
```

- **Cost:**
  - Fly.io 1 GB shared Rust VM (auto-stop when idle): **~\$5/mo**
  - Managed Timescale Cloud (or a 4 GB Hetzner Cloud VPS running Postgres + TimescaleDB with automated S3/R2 WAL backups): **\$10–\$30/mo**
  - Zero Kubernetes control-plane tax, zero cluster upgrades, deploys in 60 seconds.

### Stage 2 — Kubernetes Production (When Scaling Workers, Multi-User Runs & Feeds)

Move to Kubernetes (**GKE Autopilot**, **AWS EKS**, or self-managed **k3s on Hetzner** for ~\$40/mo) when you want isolated CPU worker pools, high-availability Postgres failover, and strict pod-level network policies:

```
  Ingress (TLS / Cloudflare)
     │
     ▼
  ┌─────────────────────────────────────────────────────────────────────┐
  │ Namespace: arena-prod                                               │
  │                                                                     │
  │  ┌─────────────────────┐      ┌──────────────────────────────────┐  │
  │  │ Deployment:         │      │ Deployment:                      │  │
  │  │ arena-api (2+ pods) │      │ arena-eval-worker (HPA 1..8)     │  │
  │  │ - SPA + REST + SSE  │      │ - Pulls jobs via SKIP LOCKED     │  │
  │  │ - LISTEN/NOTIFY SSE │      │ - Sandboxed Rhai + 5 Evals       │  │
  │  │ - Enqueues runs     │      │ - NetworkPolicy: DB egress ONLY  │  │
  │  └──────────┬──────────┘      └────────────────┬─────────────────┘  │
  │             │                                  │                    │
  │             └──────────────┬───────────────────┘                    │
  │                            ▼                                        │
  │  ┌───────────────────────────────────────────────────────────────┐  │
  │  │ CloudNativePG Cluster (Postgres 16 + TimescaleDB)             │  │
  │  │ - Primary + 1 Read Replica (backtests read from replica!)     │  │
  │  │ - Automated WAL archiving & PITR to Cloudflare R2 / S3        │  │
  │  │ - Separate DB roles: arena_app (visible_price_bars ONLY),     │  │
  │  │   arena_ingest (write bars/events), arena_holdout_admin       │  │
  │  └───────────────────────────────▲───────────────────────────────┘  │
  │                                  │                                  │
  │  ┌───────────────────────────────┴───────────────────────────────┐  │
  │  │ CronJobs (Post-Market UTC Schedule)                           │  │
  │  │ - 21:30 UTC M-F: arena ingest fred                            │  │
  │  │ - 22:00 UTC M-F: arena ingest edgar                           │  │
  │  │ - 22:15 UTC M-F: arena ingest alpaca && arena audit-data      │  │
  │  └───────────────────────────────────────────────────────────────┘  │
  └─────────────────────────────────────────────────────────────────────┘
```

#### Key K8s Operational Details
1. **Backtests never block writes:** Point `arena-eval-worker` and Playground reads at the CloudNativePG **read replica** service (`arena-db-ro`), while `arena-api` and `CronJob` ingestion write to `arena-db-rw`.
2. **Real-time SSE across multiple API pods:** On `INSERT INTO arena_events`, a 3-line Postgres trigger runs `PERFORM pg_notify('arena_events_' || NEW.run_id, row_to_json(NEW)::text);`. Every `arena-api` pod listens on that channel and streams events straight to connected browsers with zero polling.
3. **Database-enforced HOLDOUT seal:** Grant `arena_app` `SELECT` only on `visible_price_bars`, and `REVOKE ALL ON price_bars` from `arena_app`. Even a bug in application code cannot leak `HOLDOUT` data.
4. **Zero-egress worker pods:** A Kubernetes `NetworkPolicy` restricts `arena-eval-worker` pods to talk **only** to `arena-db-ro`/`arena-db-rw` (no public internet egress), adding defense-in-depth around the Rhai sandbox.

---

## 4. Incremental Rust Migration Path (`arena/`)

You do not need a flag-day rewrite to adopt PostgreSQL/TimescaleDB:

1. **Introduce storage traits in `arena/src/store/` and `arena/src/data/`:**
   - `trait MarketDataBackend` (`load_bars`, `load_events`, `load_macro_map`, `list_datasets`)
   - `trait RecordBackend` (`put`, `get`, `list`, `emit_event`, `trial_cohort`)
2. **Keep `LocalParquetSqliteBackend`** as the default for zero-setup laptop development and offline unit tests.
3. **Add `TimescalePgBackend` behind `--features postgres` using `sqlx`** (selected automatically when `DATABASE_URL=postgres://...` is set).
4. **One-time migration CLI (`arena migrate-to-pg`):** Streams your existing `data/1day/*.parquet`, `data/1min/*.parquet`, `data/events/*.parquet`, and `runs/factory.db` into TimescaleDB via PostgreSQL `COPY BINARY` (ingesting all ~296 MB takes under 30 seconds).
