# Hợp đồng chung cho 6 agent: chuyển config và dữ liệu sang PostgreSQL

Kế hoạch tổng: `docs/plan-postgres-config.md`. Nhánh tích hợp: `feat/postgres-config` (manager merge).

## Luật bắt buộc cho mọi agent

1. **Chỉ viết code.** KHÔNG chạy `cargo build/check/test/clippy`, `bun`, `npm`, `docker`, hay bất kỳ lệnh build/test nào trong worktree. Manager build và test ở repo chính.
   - Vì không compile được, hãy đọc kỹ code xung quanh và kiểm tra bằng mắt: import, kiểu dữ liệu, lifetime, `async`/`.await`, trait bound `Send`.
2. **Không push, không merge, không đụng prod** (`/work/workspace/prod`), không đọc file `.env` hay config prod.
3. Commit vào nhánh worktree của mình với message rõ ràng, có thể chia thành nhiều commit. Kết thúc bằng một commit cuối và báo cáo gồm:
   - danh sách file đã sửa;
   - những chỗ chưa chắc là compile được;
   - các TODO.
4. Chỉ sửa file thuộc phạm vi của mình (xem bảng dưới). Nếu buộc phải sửa file dùng chung (`src/lib.rs`, `src/server.rs`, `src/main.rs`, `src/cli.rs`, `src/handlers.rs`, `src/storage/mod.rs`, `web/src/lib/api.ts`) thì sửa **ít nhất có thể**: thêm vào, không định dạng lại, không đổi thứ tự.
5. File dùng CRLF. Giữ nguyên kiểu xuống dòng của file đang sửa.
6. Không in, không log và không commit secret.

## Quy ước Postgres

- Dùng `sqlx` 0.8 chỉ với feature `postgres` (KHÔNG có feature `uuid`, `chrono`, `json`, vì chúng xung đột với `rusqlite`). Vì vậy:
  - Bind uuid, json và thời gian dưới dạng `String`, rồi ép kiểu trong SQL: `$1::text::uuid`, `$2::text::jsonb`, `$3::text::timestamptz`.
  - Đọc ra dưới dạng text: `id::text`, `spec::text`, `created_at::text`, rồi parse bằng `serde_json` hoặc `chrono` ở phía Rust.
  - Dùng `sqlx::query` / `query_scalar` / `query_as` runtime. KHÔNG dùng macro `query!` vì chúng cần DB lúc compile.
- Pool và migration nằm trong `crate::pg::PgDb` (`src/pg/mod.rs`). Mỗi agent sở hữu **đúng một** file migration trong `src/pg/migrations/` (đã tạo sẵn placeholder `SELECT 1;`). Hãy thay nội dung file đó, không đổi số thứ tự.
- Mỗi nhóm dùng một schema riêng: `cfg` (agent 1 và 2), `ops` (agent 3 và 4), `logs` (agent 6). Migration phải bắt đầu bằng `CREATE SCHEMA IF NOT EXISTS <schema>;`.
  - Agent 2 thêm bảng vào schema `cfg`; schema này do 0001 tạo, nhưng 0002 vẫn ghi `IF NOT EXISTS`.
- Mọi bảng tenant-aware có cột `tenant_id uuid NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'`. Hiện chỉ có một tenant.
- Test cần Postgres:

  ```rust
  #[tokio::test]
  async fn x() {
      let Some(db) = crate::pg::test_db().await else { return };
      // ...
  }
  ```

  Hàm này đọc `OG_TEST_PG_URL` và tự migrate. Test phải dùng dữ liệu riêng (tên hoặc id ngẫu nhiên) để chạy song song được.
- Bootstrap bằng biến môi trường:

  | Biến | Ý nghĩa |
  |---|---|
  | `OG_DATABASE_URL` | URL Postgres |
  | `OG_CONFIG_SOURCE` | `file` (mặc định) hoặc `postgres` |
  | `OG_CONFIG_LKG` | đường dẫn file last-known-good; mặc định `config.lkg.json` cạnh file config |
  | `OPEN_GATEWAY_SECRET_KEY` | KEK; đã có, đang dùng cho host_secrets |
  | `OG_STORAGE_BACKEND` | `sqlite` (mặc định) hoặc `postgres`, cho dữ liệu vận hành |
  | `OG_LOGS_BACKEND` | `sqlite` (mặc định) hoặc `timescale` |

- **Mặc định luôn giữ hành vi cũ.** Khi không đặt biến nào, gateway chạy y như hiện nay: TOML + SQLite. Toàn bộ test hiện có phải vẫn đúng.

## Kiểu dùng chung (đã có sẵn, không đổi chữ ký nếu không báo manager)

- `src/config/store.rs`: trait `ConfigStore`, `ConfigSourceStatus`, `RevisionSummary`, `RevisionDetail`, `ConfigStoreError`, `LoadedConfig`.
- `src/config/secret_ref.rs`: `SECRET_REF_PREFIX = "secret://"`, `parse_secret_ref`, `make_secret_ref`, `MaskedSecret`, trait `SecretResolver { resolve(id), put(label, plaintext, actor) }`.
- `src/pg/secrets.rs`: `extract_secrets(&mut GatewayConfig, &dyn SecretResolver, actor) -> usize` và `resolve_secrets(&mut GatewayConfig, &dyn SecretResolver)`. Agent 2 viết phần thân; agent 1 gọi tới.
- `src/ui/config_api.rs` (agent 1) và `src/ui/secrets_api.rs` (agent 2) đã được đăng ký trong `src/ui/mod.rs` bằng `routes(app, &base)`.

## HTTP API (UI gọi; đều nằm sau master token guard như các API UI khác)

`{base}` là `config.ui.base_path()`, mặc định `/_gateway`.

| Method | Path | Owner | Response |
|---|---|---|---|
| GET | `{base}/api/config/source` | agent 1 | `ConfigSourceStatus` |
| GET | `{base}/api/config/revisions?limit=50` | agent 1 | `RevisionSummary[]`, mới nhất trước. File mode trả `[]`. |
| GET | `{base}/api/config/revisions/:rev` | agent 1 | `RevisionDetail` (snapshot dùng `secret://`, không có plaintext) |
| POST | `{base}/api/config/revisions/:rev/rollback` | agent 1 | `{ "ok": true, "revision": <new rev> }`. File mode: 409 `{error}` |
| GET | `{base}/api/secrets` | agent 2 | `[{ id, secret_ref, label, fingerprint, created_at, rotated_at, used_by: ["gateways.chat.providers.x.api_key", ...] }]` |
| PUT | `{base}/api/secrets/:id` body `{ "value": "..." }` | agent 2 | `{ ok, fingerprint }`. Xoay giá trị rồi kích hoạt reload config. |

Ở Postgres mode, `GET {admin.path}` (mặc định `/admin/config`) trả config với secret ở dạng `secret://…`. Khi UI gửi lại các ref đó thì store giữ nguyên chúng, còn plaintext mới gửi lên sẽ được tách ra thành secret mới. Header `If-Match` / revision vẫn hoạt động như cũ.

## Phân công

| Agent | Phạm vi | File sở hữu |
|---|---|---|
| 1 Config store | Schema `cfg` (resources, revisions, audit_log), `PgConfigStore` hiện thực `ConfigStore`, `FileConfigStore` bọc hành vi file hiện tại, LISTEN/NOTIFY `og_config_changed` cùng poll fallback 10 s, file LKG, nối vào `main.rs`/`server.rs`/`handlers.rs` theo `OG_CONFIG_SOURCE`, các API revisions/source/rollback | `src/pg/config_store.rs`, `src/pg/migrations/0001_cfg.sql`, `src/config/store.rs` (thêm `FileConfigStore`), `src/ui/config_api.rs` |
| 2 Secrets | `cfg.secrets` mã hoá envelope (AES-256-GCM bằng `ring`, DEK riêng cho từng secret, KEK từ `OPEN_GATEWAY_SECRET_KEY`, có `kek_id`), `PgSecrets: SecretResolver`, `extract_secrets`/`resolve_secrets` đi qua mọi trường credential của `GatewayConfig`, CLI `config import <toml>` / `config export [--reveal-secrets]`, API secrets | `src/pg/secrets.rs`, `src/pg/migrations/0002_secrets.sql`, `src/ui/secrets_api.rs`, phần subcommand mới trong `src/cli.rs`/`src/main.rs` |
| 3 Ops A | Schema `ops`: virtual_keys, llm_budget_reservations, llm_upstream_key_counters (gom in-memory rồi flush định kỳ), oauth_connections, oauth_audit. Repository async và nối vào theo `OG_STORAGE_BACKEND` | `src/pg/ops_a.rs`, `src/pg/migrations/0003_ops_a.sql`, phần nối tại các call site của các bảng trên |
| 4 Ops B | mcp_oauth_clients/codes/tokens, host_secrets, host_metrics, arena_*, llm_combo_slo_thresholds, alert_events, agent_interactions. CLI `pg copy-sqlite <db>` copy toàn bộ bảng của 3, 4 và 6 có kiểm tra số dòng. Leader election `pg_try_advisory_lock` cho job nền, thay file lock khi ở postgres mode. | `src/pg/ops_b.rs`, `src/pg/migrations/0004_ops_b.sql`, các call site tương ứng |
| 5 UI | Trang "Config History": danh sách revision, xem snapshot, diff giữa hai revision (tính ở client, dạng JSON diff), nút Rollback có xác nhận. Badge nguồn config (file/postgres, healthy/LKG) trên Settings. Trang "Secrets": bảng secret đã che, nút xoay giá trị (giá trị nhập vào không bao giờ hiện lại). Thêm hàm API vào `web/src/lib/api.ts`, thêm test vào `web/tests/`. | `web/src/pages/ConfigHistoryPage.tsx`, `web/src/pages/SecretsPage.tsx`, `web/src/features/config-history/*`, phần thêm vào router và nav, `web/src/lib/api.ts` (chỉ thêm vào) |
| 6 Logs | Schema `logs` trên TimescaleDB: usage_logs, request_traces, request_trace_steps, llm_provider_attempts, captures, capture_parts, mcp_tool_calls dưới dạng hypertable, có nén và retention theo `tracing.retention_days`; ghi theo batch; đọc phục vụ các API UI hiện có khi `OG_LOGS_BACKEND=timescale` | `src/pg/logs.rs`, `src/pg/migrations/0005_logs.sql`, các call site đọc/ghi log tương ứng |
