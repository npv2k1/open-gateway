# Task: Integration bundle of the night-shift features (no commits)

Worktree: `/work/workspace/apps/open-gateway-bundle` (branch `feat/night-shift-bundle`, base 536cbc5 — same base
as every feature worktree). Work ONLY here. `target/` is a symlink to the response-cache target; keep it and build
with `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0`.

## Goal
Nguyên wakes up to ONE tree containing every approved feature, conflicts already resolved, full suite green.

## Sources (uncommitted changes in each worktree, all based on 536cbc5)
1. `/work/workspace/apps/open-gateway-alerts` (Alerts)
2. `/work/workspace/apps/open-gateway-response-cache` (Response Cache)
3. `/work/workspace/apps/open-gateway-doctor` (Gateway Doctor)
4. `/work/workspace/apps/open-gateway-arena` (Prompt Arena)
5. Later: `/work/workspace/apps/open-gateway-cost-forecast` (Cost Forecast — still in progress; PM will tell you)

## Steps
- Export each source as a patch WITHOUT modifying the source worktree's git state: e.g.
  `git -C <src> diff 536cbc5 -- . ':!target' > /tmp/x.patch` plus copy its untracked files
  (`git -C <src> ls-files --others --exclude-standard`, skip `target`, `web/dist`, `node_modules`).
  Do not run `git add`/`stash`/`commit` in the source worktrees.
- Apply in order 1→4 (`git apply --3way` or manual merge). Resolve conflicts by keeping BOTH features (AppState
  fields, router registrations, sidebar entries in `Layout.tsx`, `router.ts` routes, `types.ts`, `api.ts`, test
  harnesses that construct `AppState`, storage migrations in `storage/mod.rs`).
- Integration fixes required:
  - Gateway Doctor's live chat probe must send `x-og-cache: bypass` (Response Cache would otherwise answer it).
  - Arena already sends `x-og-cache: bypass` — keep it.
  - Alerts `gateway_error_rate` / Doctor / Forecast should not count Arena traffic if they read usage logs —
    check `crate::arena::is_arena_request` / the `req_arena_` prefix and exclude where it matters; at least
    document what you chose.
  - Cache hits (provider `cache`) should not count as upstream errors or SLO samples incorrectly — verify.
- Keep the `docs/task-*.md` and `docs/review-*.md` files of every feature.
- Run: `cargo fmt`, `cargo clippy -- -D warnings`, `cargo test`, `cd web && bun test`, tsc, vite build.

## Rules
- No commit/push/deploy, no prod, no port 18089. No secrets.
- When done write `docs/notes/review-bundle.md` (what was merged, every conflict and how it was resolved, integration
  fixes, verification) and say "DONE bundle".
