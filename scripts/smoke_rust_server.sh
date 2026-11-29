#!/usr/bin/env bash
set -euo pipefail

# Smoke-tests the compiled Rust single-binary server (API + React SPA + BYOK guard).
PORT="${1:-18080}"
BIN="arena/target/release/arena"

if [ ! -x "$BIN" ]; then
  echo "Building release binary..."
  cargo build --release --manifest-path arena/Cargo.toml
fi

ARENA_HOST=127.0.0.1 \
PORT="$PORT" \
ARENA_ALLOW_SERVER_KEYS=false \
ARENA_PUBLIC_DATA_PREVIEW=false \
"$BIN" >/tmp/arena-smoke.log 2>&1 &
PID=$!
trap 'kill "$PID" 2>/dev/null || true' EXIT

for _ in $(seq 1 30); do
  if curl -sf "http://127.0.0.1:${PORT}/api/health" >/dev/null; then
    break
  fi
  sleep 0.2
done

echo "=== GET /api/health ==="
curl -sf "http://127.0.0.1:${PORT}/api/health" | head -c 400; echo ""

echo "=== GET / (React SPA HTML) ==="
curl -sf "http://127.0.0.1:${PORT}/" | head -n 5

echo "=== GET /api/leaderboard (showcase count) ==="
curl -sf "http://127.0.0.1:${PORT}/api/leaderboard" | grep -o '"variant_id"' | wc -l

echo "=== GET /api/evals/schema (status) ==="
curl -s -o /dev/null -w "%{http_code}\n" "http://127.0.0.1:${PORT}/api/evals/schema"

echo "=== GET /api/graveyard (status) ==="
curl -s -o /dev/null -w "%{http_code}\n" "http://127.0.0.1:${PORT}/api/graveyard"

echo "=== POST /api/intake without BYOK key (expect 401) ==="
CODE=$(curl -s -o /dev/null -w "%{http_code}" -X POST \
  -H "Content-Type: application/json" \
  -d '{"message":"daily SPY momentum"}' \
  "http://127.0.0.1:${PORT}/api/intake")
echo "HTTP $CODE"
test "$CODE" = "401"

echo "=== GET /api/playground/templates (zero-key) ==="
curl -sf "http://127.0.0.1:${PORT}/api/playground/templates" | grep -o '"id"' | wc -l

echo "=== POST /api/playground/run (zero-key, 5 deterministic evals) ==="
PG_RESP=$(curl -sf -X POST \
  -H "Content-Type: application/json" \
  -d '{"code":"fn metadata() { #{ frequency: \"1day\", universe: [\"SPY\", \"QQQ\", \"TLT\", \"GLD\"], params: #{ lb: 60, vw: 20 } } }\nfn generate_signals(bars, params) { let out = #{}; for sym in bars[\"_symbols\"] { let c = bars[sym][\"close\"]; out[sym] = c.pct_change(params[\"lb\"]).sign().fillna(0.0); } rebalance_every(normalize_gross(out, 1.0), 5) }"}' \
  "http://127.0.0.1:${PORT}/api/playground/run")
printf '%s\n' "${PG_RESP:0:240}"

echo "ALL SMOKE CHECKS PASSED!"
