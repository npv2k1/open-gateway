# Task: Night-2 integration bundle (merge the reviewed feature branches)

Worktree: `/work/workspace/apps/og-night2-bundle` (branch `feat/night-2-bundle`, base latest main).

All of these are committed and pushed (each reviewed + green on its own):
1. `origin/feat/gemini-live-transcribe`
2. `origin/feat/native-tools-grounding`
3. `origin/feat/tts-edge-google`
4. `origin/feat/split-job-mode`
5. later: `origin/feat/antigravity-agent` (PM will tell you)

## Do
- `git fetch`, then `git merge --no-ff <branch>` in the order above (merge commits are fine HERE — you may commit
  merge commits on THIS branch only). Resolve conflicts keeping BOTH features (enums like `TaskAdapter` /
  `GatewayProviderFormat` / `LlmRoutingStrategy`, catalog entries, usage-log columns and SELECT column indexes in
  `src/storage/mod.rs` (e.g. `grounded` vs split columns — check every `row.get(N)`), `ChatUsageEntry` fields,
  test harnesses, `web/src/types.ts`, `api.ts`, Playground / GatewayGroupPage UI, migration lists).
- Interactions to verify: Split stage calls + native tools (stage requests inherit native tool defaults? document);
  response cache bypass rules from both native-tools and split; usage `grounded` on split children.
- After each merge run `cargo build` quickly; at the end the full suite: `cargo fmt`, `cargo clippy -- -D warnings`,
  `cargo test`, `cd web && bun test`, tsc, vite build.
- Do NOT push. Write `docs/notes/review-night2-bundle.md` (conflicts + resolutions, interactions, verification), then
  print `DONE night2-bundle` on its own line.
- Rules: never touch prod or port 18089; build with `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0`.
