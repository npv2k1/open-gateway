# Task: End-to-end QA of the night-shift bundle (read-only on source)

Worktree: `/work/workspace/apps/open-gateway-bundle` (codex has finished; you own it now for QA only).
Do NOT edit `src/` or `web/src/`. Put everything you create under `qa/` (scripts, demo config, notes).

## Goal
Prove the five features work together in a real running gateway (not just unit tests) and leave Nguyên a
one-command demo for the morning.

## Steps
1. Build the release-less debug binary with `CARGO_PROFILE_DEV_DEBUG=0 cargo build` (shared `target/` symlink —
   keep it) and build the web UI (`cd web && node ./node_modules/vite/bin/vite.js build`).
2. Write `qa/mock_upstream.py` (stdlib only): an OpenAI-compatible server on 127.0.0.1:18711 with
   `/v1/chat/completions` (deterministic answers, streaming support, usage numbers), `/v1/embeddings`
   (deterministic vectors so similar sentences are close), `/v1/models`, plus switches to return 401 / 404 / 429 /
   503 for specific model names (e.g. `mock-401`, `mock-404`, `mock-429`, `mock-flaky`). Also a fake Telegram
   `/bot<token>/sendMessage` and a webhook sink that print what they receive to `qa/received.log`.
3. Write `qa/demo-config.toml`: gateway on **127.0.0.1:18700** (never 18089), its own SQLite file under `qa/`,
   master token `demo-token`, LLM gateway with combos: `cached-chat` (cache exact+semantic via an embedding
   gateway), `smart` (mock-flaky → fallback), `broken` (mock-401 / mock-404), pricing for mock models, alerts with
   telegram (`telegram_api_base` = the mock) + webhook rules, a `[budget]` with a small monthly budget, an
   Arena-capable judge combo. No real keys — dummy values only.
4. Write `qa/run-demo.sh`: starts the mock + gateway, seeds some traffic (identical and paraphrased requests,
   a few failures, a few days of usage logs if there is an API/SQL way that matches how Forecast reads data), and
   prints the UI URL. `qa/stop-demo.sh` stops both.
5. Exercise every feature through HTTP and record results in `qa/QA-REPORT.md` with the exact commands:
   - Response Cache: miss → hit → semantic-hit headers, bypass/refresh, `/api/cache/stats` shows savings.
   - Alerts: `/api/alerts/test` delivers to the mock Telegram + webhook; trigger keys-exhausted / error-rate and
     see firing then resolved in `/api/alerts/events`; bot token never appears in logs or events.
   - Doctor: `/api/doctor/run` reports the 401 key, the 404 model with suggestions, the failover; masked keys.
   - Arena: start a run cached-chat vs smart with the judge, poll to completion, check summary; arena traffic
     absent from SLO / error-rate.
   - Forecast: `/api/forecast` returns MTD, projection, budget state, movers; cache savings present.
   - UI: load each page (Response Cache, Alerts, Doctor, Arena tab, Cost Forecast, Overview tiles) — at least
     fetch the HTML/API each page calls; screenshots via headless chrome if available.
6. Any bug found: describe it precisely in `qa/QA-REPORT.md` (repro, expected, actual, suspected file). Do NOT fix
   source — PM will route fixes.

## Rules
- No commit/push/deploy, no prod, never port 18089. Only 127.0.0.1 ports 18700–18720.
- Stop every process you start before finishing (`qa/stop-demo.sh`), so nothing is left running overnight.
- When done say "DONE qa".
