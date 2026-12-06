#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
QA_DIR="$ROOT_DIR/qa"
BIN="$ROOT_DIR/target/debug/open-gateway"

cd "$ROOT_DIR"

# Stop any prior demo processes cleanly
"$QA_DIR/stop-demo.sh" >/dev/null 2>&1 || true

# Build binary cleanly if missing
if [[ ! -x "$BIN" ]]; then
  echo "Building open-gateway binary (CARGO_PROFILE_DEV_DEBUG=0)..."
  CARGO_PROFILE_DEV_DEBUG=0 cargo build
fi

# Validate config first
export QA_DEMO_TG_BOT_TOKEN="${QA_DEMO_TG_BOT_TOKEN:-999888:DEMO-SECRET-BOT-TOKEN-XYZ}"
"$BIN" validate --config "$QA_DIR/demo-config.toml"

rm -f "$QA_DIR/received.log" "$QA_DIR/mock.log" "$QA_DIR/gateway.log" \
      "$QA_DIR/demo.db" "$QA_DIR/demo.db-shm" "$QA_DIR/demo.db-wal"

# 1. Start mock upstream on 127.0.0.1:18711
python3 "$QA_DIR/mock_upstream.py" </dev/null >"$QA_DIR/mock.log" 2>&1 &
echo $! >"$QA_DIR/mock.pid"

for _ in $(seq 1 30); do
  if curl -sf http://127.0.0.1:18711/health >/dev/null 2>&1; then
    break
  fi
  sleep 0.2
done
if ! curl -sf http://127.0.0.1:18711/health >/dev/null 2>&1; then
  echo "ERROR: mock_upstream failed to start. Check qa/mock.log" >&2
  exit 1
fi

# 2. Start open-gateway on 127.0.0.1:18700
"$BIN" start --config "$QA_DIR/demo-config.toml" </dev/null >"$QA_DIR/gateway.log" 2>&1 &
echo $! >"$QA_DIR/gateway.pid"

for _ in $(seq 1 50); do
  if curl -sf -H "Authorization: Bearer demo-token" http://127.0.0.1:18700/health >/dev/null 2>&1; then
    break
  fi
  sleep 0.2
done
if ! curl -sf -H "Authorization: Bearer demo-token" http://127.0.0.1:18700/health >/dev/null 2>&1; then
  echo "ERROR: open-gateway failed to start. Check qa/gateway.log" >&2
  exit 1
fi

# 3. Seed historical completed UTC days into qa/demo.db so Forecast shows multi-day trends + movers
python3 - "$QA_DIR/demo.db" <<'PY'
import sqlite3, sys
from datetime import datetime, timedelta, timezone

db_path = sys.argv[1]
conn = sqlite3.connect(db_path)
today = datetime.now(timezone.utc).date()

# Seed 6 completed days before today across smart and cached-chat so Forecast shows multi-day trend
seed_rows = [
    (6, "req_seed_d6", "smart", "mock_clean", "mock-smart", 200, 0.08),
    (5, "req_seed_d5", "smart", "mock_clean", "mock-smart", 200, 0.09),
    (4, "req_seed_d4", "cached-chat", "mock_clean", "mock-chat", 200, 0.05),
    (3, "req_seed_d3", "smart", "mock_clean", "mock-smart", 200, 0.11),
    (2, "req_seed_d2", "smart", "mock_clean", "mock-smart", 200, 0.14),
    (1, "req_seed_d1", "cached-chat", "mock_clean", "mock-chat", 200, 0.10),
]
for offset, req_id, req_model, prov, res_model, status, cost in seed_rows:
    day = (today - timedelta(days=offset)).strftime("%Y-%m-%d")
    ts = f"{day}T12:00:00+00:00"
    conn.execute(
        """INSERT INTO llm_usage_logs (
            request_id, gateway, timestamp, virtual_key_id, virtual_key_name,
            ingress_format, requested_model, resolved_provider, resolved_model,
            upstream_key_label, fallback_count, stream, status_code,
            prompt_tokens, completion_tokens, total_tokens, cost_usd, latency_ms
        ) VALUES (?, 'llm', ?, 'vk_demo', 'demo-team', 'openai', ?, ?, ?, 'good-k2', 0, 0, ?, 120, 80, 200, ?, 42.0)""",
        (req_id, ts, req_model, prov, res_model, status, cost),
    )
conn.commit()
conn.close()
PY

# 4. Seed live demo requests (cache miss -> exact hit -> semantic hit, failover smart, and broken 404)
curl -sf -X POST http://127.0.0.1:18700/llm/v1/chat/completions \
  -H "Authorization: Bearer demo-token" -H "Content-Type: application/json" \
  -d '{"model":"cached-chat","messages":[{"role":"user","content":"What is the capital of France?"}]}' >/dev/null

curl -sf -X POST http://127.0.0.1:18700/llm/v1/chat/completions \
  -H "Authorization: Bearer demo-token" -H "Content-Type: application/json" \
  -d '{"model":"cached-chat","messages":[{"role":"user","content":"What is the capital of France?"}]}' >/dev/null

curl -sf -X POST http://127.0.0.1:18700/llm/v1/chat/completions \
  -H "Authorization: Bearer demo-token" -H "Content-Type: application/json" \
  -d '{"model":"cached-chat","messages":[{"role":"user","content":"Tell me the capital city of France please"}]}' >/dev/null

curl -sf -X POST http://127.0.0.1:18700/llm/v1/chat/completions \
  -H "Authorization: Bearer demo-token" -H "Content-Type: application/json" \
  -d '{"model":"smart","messages":[{"role":"user","content":"Say hello cleanly"}]}' >/dev/null

curl -s -X POST http://127.0.0.1:18700/llm/v1/chat/completions \
  -H "Authorization: Bearer demo-token" -H "Content-Type: application/json" \
  -d '{"model":"broken","messages":[{"role":"user","content":"Trigger 404"}]}' >/dev/null || true

echo ""
echo "Demo stack is running:"
echo "  Gateway : http://127.0.0.1:18700"
echo "  Mock    : http://127.0.0.1:18711"
echo "  Web UI  : http://127.0.0.1:18700/_gateway/"
echo "  Token   : demo-token (use 'Bearer demo-token' in Authorization header)"
echo "  Stop    : $QA_DIR/stop-demo.sh"
