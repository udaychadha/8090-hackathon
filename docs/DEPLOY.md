# Deploying Financial Models In the Arena (Rust + React)

The Rust rewrite (`arena/`) compiles to a **single binary** that serves both the `/api/*` backend and the compiled React SPA (`web/dist`), executes LLM-generated strategies inside a **sandboxed Rhai VM** (zero filesystem, network, clock, or randomness access), and reads the existing `runs/factory.db` showcase records without migration.

## Local run (single binary)

```sh
# 1. Build frontend
cd web && npm ci && npm run build && cd ..

# 2. Build and run Rust server (serves UI + API on http://127.0.0.1:8000)
cargo run --release --manifest-path arena/Cargo.toml
```

Open <http://127.0.0.1:8000>.
- Browse existing runs, leaderboard, tearsheets, graveyard, and evals immediately.
- Go to **New run** → paste an Anthropic or OpenAI key in the **Model key (BYOK)** card (or configure `.env` locally with `ARENA_ALLOW_SERVER_KEYS=true`) → describe any trading strategy in plain English → **Draft specification** → **Run strategy in arena**.

## Production security & licensing defaults

When running via `Dockerfile` or `fly.toml`:
- `ARENA_ALLOW_SERVER_KEYS=false` — visitors browse all historical runs, leaderboard, equity curves, and graveyard for free, and supply their own Anthropic/OpenAI key (kept in browser `sessionStorage` only, sent via `X-LLM-API-Key` header, never persisted or logged) to launch live prompt → backtest runs.
- `ARENA_PUBLIC_DATA_PREVIEW=false` — prevents exporting raw price bars so Alpaca market data licensing is respected while all derived backtests, metrics, and equity curves remain public.
- `ARENA_MAX_CONCURRENT_RUNS=2` — bounds CPU/memory usage on a small VM.
- **Sandboxed execution:** strategies run in an embedded Rhai VM with hard operation caps (`10M` ops), call depth caps, and zero I/O or network capabilities.
- **HOLDOUT sealed:** only `IS` and `OOS` slices are ever loaded by the evaluator.

## Deploy to Fly.io (~$5/mo)

Total market data size is only **~296 MB** (`data/1day` = 43 MB, `data/1min` = 253 MB, `runs/factory.db` = 5.3 MB), so a 1 GB Fly volume + 1 GB shared VM easily hosts the entire arena.

```sh
# 1. Launch app (edit `app` name in fly.toml if taken)
fly apps create your-arena-app-name
# Update app = "your-arena-app-name" in fly.toml

# 2. Create 1 GB persistent volume
fly volumes create arena_data --size 1 --region sjc

# 3. Deploy the Rust + React container
fly deploy

# 4. Upload your local Parquet data & showcase SQLite DB to the volume (one-time)
#    Exclude data/source/ (94 MB raw Congress dump) to save space.
tar czf /tmp/arena-bundle.tar.gz data/1day data/1min data/events data/sp500.csv data/sp500.source.json runs/factory.db
fly ssh sftp put /tmp/arena-bundle.tar.gz /mnt/arena/arena-bundle.tar.gz
fly ssh console -C "tar xzf /mnt/arena/arena-bundle.tar.gz -C /mnt/arena && rm /mnt/arena/arena-bundle.tar.gz"
rm /tmp/arena-bundle.tar.gz
```

## Deploy via Docker Compose (any $5 VPS)

```sh
docker compose up -d --build
```

## Publishing cleanly to GitHub

`data/`, `runs/*`, `.env`, `papers/*.pdf`, and `arena/target/` are already in `.gitignore`. Never commit market data files or API keys to GitHub.
