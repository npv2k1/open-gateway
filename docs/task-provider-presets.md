# Task: Built-in common provider configs (one-click setup)

Worktree: `/work/workspace/apps/og-provider-presets` (branch `feat/provider-presets`, base latest main).
Requested by Nguyên (2026-12-07): "Tích hợp sẵn các config provider common".

## Today
`src/llm/catalog.rs` has ~30 presets (openai, anthropic, gemini, xai, deepseek, qwen, zhipu, moonshot, mistral,
openrouter, groq, together, fireworks, cerebras, ollama, lmstudio, vllm, jina, voyage, cohere, …). The UI
(`GatewayGroupPage.tsx` `applyPresetToForm`, `web/src/lib/gatewayMeta.ts`) fills ONE provider form from a preset.
Users still have to add providers one by one, type model lists and build combos by hand.

## Do
1. **More presets** (OpenAI-compatible unless noted; correct base URLs, env var, key hint, docs URL, current
   flagship + cheap models with context window and prices — verify from official docs, note date in a comment):
   Azure OpenAI (needs resource/deployment + `api-version`; add `api-key` header style), Google Vertex AI
   (OpenAI-compatible endpoint, OAuth/ADC note), AWS Bedrock (OpenAI-compatible endpoint
   `bedrock-runtime.<region>.amazonaws.com/openai/v1`), GitHub Models, Hugging Face Inference Providers router,
   NVIDIA NIM, SambaNova, Perplexity (sonar), Cloudflare Workers AI (account id in URL), DeepInfra, Novita,
   Hyperbolic, Nebius, MiniMax, Z.ai (international), Baseten, Featherless, Chutes, Kilo/OpenCode Zen if
   OpenAI-compatible. Refresh stale model ids of existing presets.
   Templated URL parts (`{account_id}`, `{resource}`, `{region}`) must be prompted in the UI form.
2. **Setup wizard "Add common providers"** (Overview "Get started" card + gateway group page):
   multi-select list of presets grouped by category, one API key field per selected provider (or "use env var
   NAME" — the server reads it via the existing `$ENV` config mechanism; never store a key the user did not enter),
   per-provider "Test" button (list models / tiny chat via existing doctor/test helpers), then creates providers +
   api_key_pools and sensible default combos for the group kind (e.g. `smart` = best frontier models across selected
   providers by priority, `fast` = cheapest/fastest, `free` = free-tier models), all as a draft that goes through the
   normal config review/apply flow.
3. **Auto-detect**: endpoint listing which known env vars are present in the gateway process (names only, never
   values) so the wizard can pre-tick providers whose key is already configured.
4. `open-gateway init` (`src/cli.rs`): optional `--providers openai,anthropic,...` to pre-create them from env vars.

## Tests
Catalog unit tests (unique ids, valid URLs, templated fields declared), wizard draft builder tests in web
(`bun test`), env-detect endpoint test (returns names only), init flag test.

Done token: `DONE provider-presets`

## Rules (all night-3 tasks)
- Work ONLY in your worktree. Do NOT commit, push, deploy, touch `/work/workspace/prod`, or use port 18089. The PM
  (Claude, pane 0.0) reviews, commits and pushes. Local runs: 127.0.0.1 ports 18800–18899 only.
- Build with `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0` (disk). Your worktree has its own `target/`.
- No real keys or secrets in code/tests/logs; tests use mock upstreams (see existing `tests/*_integration.rs`).
- Coding: minimal change, reuse existing helpers (translate.rs, tasks adapters, catalog, key balancer, usage logs),
  no over-engineering, state edge cases explicitly in the review doc.
- Before finishing run: `cargo fmt`, `cargo clippy -- -D warnings` (`--all-targets` has pre-existing lint errors in old tests; do not fix those), `cargo test`, `cd web && bun test`,
  `bun ./node_modules/typescript/bin/tsc --noEmit`, `node ./node_modules/vite/bin/vite.js build`.
  (Run `bun install` in `web/` first if `node_modules` is missing.)
- Write `docs/review-<task>.md` (what changed, config examples, API examples with curl, tests, known limits), then
  print the done token on its own line.
