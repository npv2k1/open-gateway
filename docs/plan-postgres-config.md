# Phương án: chuyển toàn bộ config và dữ liệu sang PostgreSQL, thiết kế gateway chuẩn doanh nghiệp

Ngày 22/12/2026. Trạng thái: đề xuất, chưa triển khai.

## 1. Hiện trạng (main = c180c03)

| Thành phần | Lưu ở đâu | Vấn đề khi lên doanh nghiệp |
|---|---|---|
| Config gateway (`GatewayConfig`) | Một file TOML, prod 1.778 dòng / 38 KB: 7 gateway group, 24 provider, 4 MCP server, routes, oauth_pools, alerts… | Mỗi lần lưu là ghi lại cả file (`persist_and_apply_config`: validate → backup → `atomic_write_file` → hot-swap). Chỉ một node đọc được. Không có lịch sử thay đổi theo người, chỉ có 55 file backup. |
| Secret trong config | Nằm thẳng trong TOML: khoảng 88 trường `api_key`/`key`/`token`/`client_secret` ở dạng plaintext | Ai đọc được file hoặc bản backup là thấy hết key upstream. |
| Dữ liệu vận hành | SQLite `open-gateway.db` (22 MB), một `Arc<Mutex<Connection>>`, có file lock `_reservation_lock` | Mọi truy vấn xếp hàng qua một mutex. File lock ngăn chạy hai instance, nên không HA được. |
| Bảng trong SQLite | virtual_keys, llm_budget_reservations, llm_upstream_key_counters, oauth_connections, oauth_audit, mcp_oauth_*, host_secrets (mã hoá bằng `OPEN_GATEWAY_SECRET_KEY`), usage_logs, request_traces, captures, mcp_tool_calls, response_cache_*, provider_models, gemini_thought_signatures, alert_events, arena_*… | Trộn chung ba loại dữ liệu khác hẳn nhau: cấu hình, trạng thái giao dịch và log khối lượng lớn. |
| Log Store | PostgreSQL/TimescaleDB qua `sqlx` (`src/log_store`) | Đã có sẵn, tái dùng được. |
| Ví credit (shop) | PostgreSQL qua `sqlx` (`src/llm/shop.rs`) | Cũng đã có sẵn, tái dùng được. |

Kết luận: dự án đã phụ thuộc vào `sqlx` + Postgres, nên chuyển sang Postgres không thêm hạ tầng mới. Phần việc lớn nằm ở `src/storage`, khoảng 11.500 dòng `rusqlite` đồng bộ.

## 2. Mục tiêu

1. **HA**: chạy N replica sau load balancer, không phụ thuộc vào file local.
2. **Config có phiên bản**: mỗi thay đổi tạo ra một revision, kèm người sửa, lý do, diff và nút rollback.
3. **Secret tách khỏi config** và được mã hoá envelope. API và UI chỉ trả về giá trị đã che.
4. **RBAC + audit**: phân quyền admin, operator, viewer, auditor; audit log chỉ được ghi thêm, không sửa xoá.
5. **Multi-tenant**: org → project → virtual key, với budget và rate limit theo từng cấp.
6. **Không làm chậm hot path**: request không bao giờ đọc DB để lấy config.
7. **Vẫn chạy khi Postgres sập**: dùng snapshot cuối cùng đã biết là tốt.
8. **Giữ GitOps**: TOML/YAML vẫn dùng được để import/export và cho môi trường dev.

## 3. Kiến trúc đích

```
              ┌──────────────── Control plane ─────────────────┐
  Admin UI ──►│ Admin API (RBAC, SSO/OIDC)                     │
  CLI/GitOps ►│  validate → ghi resource → tạo revision        │
              │  → audit → NOTIFY config_changed(rev)          │
              └──────────────────────┬─────────────────────────┘
                                     │ PostgreSQL
   ┌─────────────────────────────────┼─────────────────────────────────┐
   │ schema cfg   : resources, revisions, secrets, audit                │
   │ schema ops   : tenants, virtual_keys, budgets, oauth, mcp_oauth…   │
   │ schema logs  : usage, traces, captures (TimescaleDB hypertable)    │
   └─────────────────────────────────┬─────────────────────────────────┘
          LISTEN config_changed      │      (fallback: poll revision mỗi 10 s)
   ┌──────────────┬──────────────────┴───┬──────────────┐
   │ Gateway #1   │ Gateway #2           │ Gateway #N   │  Data plane
   │ ArcSwap<Snapshot> + last-known-good file          │
   └──────────────┴──────────────────────┴──────────────┘
```

Mỗi gateway giữ config trong bộ nhớ dưới dạng `Arc` và hoán đổi nguyên khối, đúng như `apply_config_locked` đang làm. Thứ thay đổi chỉ là **nguồn** của config: Postgres thay cho file.

### 3.1 Bootstrap config

Phần cần có trước khi kết nối được DB vẫn để trong env hoặc một file TOML nhỏ:

```toml
[bootstrap]
database_url_env = "OG_DATABASE_URL"   # chỉ ghi tên biến môi trường, không ghi giá trị
secret_key_env   = "OPEN_GATEWAY_SECRET_KEY"   # KEK, sau này có thể thay bằng KMS/Vault
listen           = "0.0.0.0:8080"
node_id          = "auto"
lkg_path         = "/app/data/config.lkg.json" # snapshot last-known-good
config_source    = "postgres"                  # hoặc "file" cho dev
```

### 3.2 Mô hình dữ liệu config: resource + revision

Không nên tạo một bảng cho mỗi struct Rust, vì như vậy mỗi lần thêm field là phải viết migration. Nên dùng mô hình **resource theo kind**, tương tự Kubernetes hoặc Kong:

```sql
CREATE SCHEMA cfg;

-- Mỗi thực thể cấu hình là một resource; spec được validate bằng chính serde type hiện có.
CREATE TABLE cfg.resources (
  tenant_id   uuid        NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000',
  kind        text        NOT NULL,   -- gateway_group | provider | combo | route | api_key_pool
                                      -- | mcp_server | oauth_pool | host | alert_rule | settings.<section>
  name        text        NOT NULL,   -- id hiện tại, ví dụ 'chat', 'chat/gemini-free'
  parent      text,                   -- provider thuộc gateway nào
  spec        jsonb       NOT NULL,   -- KHÔNG bao giờ chứa secret, chỉ có "secret://<uuid>"
  enabled     boolean     NOT NULL DEFAULT true,
  version     bigint      NOT NULL DEFAULT 1,   -- optimistic lock (If-Match)
  updated_at  timestamptz NOT NULL DEFAULT now(),
  updated_by  text        NOT NULL,
  deleted_at  timestamptz,
  PRIMARY KEY (tenant_id, kind, name)
);

-- Revision toàn cục: data plane chỉ cần so sánh một số.
CREATE TABLE cfg.revisions (
  rev         bigserial   PRIMARY KEY,
  created_at  timestamptz NOT NULL DEFAULT now(),
  actor       text        NOT NULL,
  reason      text,
  changes     jsonb       NOT NULL,   -- [{kind,name,op,before_version,after_version}]
  snapshot    jsonb       NOT NULL,   -- GatewayConfig canonical (đã thay secret bằng ref), dùng để rollback/diff
  checksum    text        NOT NULL
);

CREATE TABLE cfg.secrets (
  id          uuid PRIMARY KEY,
  tenant_id   uuid NOT NULL,
  label       text NOT NULL,                -- "chat/gemini-free key #3"
  ciphertext  bytea NOT NULL,               -- AES-256-GCM(DEK, value)
  dek_wrapped bytea NOT NULL,               -- DEK được KEK bọc lại
  kek_id      text  NOT NULL,               -- để xoay KEK
  fingerprint text  NOT NULL,               -- sha256 rút gọn, để UI hiện "…a91f"
  created_at  timestamptz NOT NULL DEFAULT now(),
  rotated_at  timestamptz,
  expires_at  timestamptz
);

CREATE TABLE cfg.audit_log (
  id bigserial PRIMARY KEY, at timestamptz NOT NULL DEFAULT now(),
  actor text NOT NULL, actor_ip inet, action text NOT NULL,
  target_kind text, target_name text, rev bigint, detail jsonb
);
REVOKE UPDATE, DELETE ON cfg.audit_log FROM og_app;   -- chỉ cho phép ghi thêm
```

**Luồng ghi**, trong một transaction:

1. `SELECT … FOR UPDATE` các resource cần sửa.
2. Kiểm tra `version` với giá trị `If-Match` gửi lên.
3. Dựng `GatewayConfig` mới từ toàn bộ resource rồi chạy `validate()` hiện có. Phần validate được giữ nguyên.
4. Ghi các resource, chèn một dòng vào `revisions` kèm snapshot, ghi `audit_log`.
5. `pg_notify('config_changed', rev)`.

**Luồng đọc trên data plane**:

1. Nhận NOTIFY.
2. Đọc `snapshot` của rev mới nhất.
3. Giải mã các secret được tham chiếu; có cache DEK trong bộ nhớ.
4. `apply_config_locked`.
5. Ghi file LKG.

Nếu revision mới không validate được thì giữ nguyên snapshot cũ và bắn cảnh báo.

Lợi ích:
- Nhiều admin sửa cùng lúc mà không ghi đè nhau, vì khoá theo từng resource.
- Rollback chỉ là `apply(snapshot của rev X)`, tức là tạo ra một revision mới.
- Diff giữa hai revision có sẵn để hiện trên UI.

### 3.3 Secret: mã hoá envelope

- KEK lấy từ `OPEN_GATEWAY_SECRET_KEY`, khoá mà `host_secrets` đang dùng. Sau này có thể cắm thêm backend Vault, AWS KMS hoặc GCP KMS qua trait `KeyProvider`.
- Mỗi secret có một DEK riêng. Xoay KEK chỉ cần bọc lại DEK, không phải mã hoá lại dữ liệu.
- Trong spec, key được ghi dưới dạng `"api_key": "secret://9f…"`. Tầng `resolve_secrets()` chỉ chạy lúc dựng snapshot runtime.
- API `GET` trả về `{ "secret_ref": "...", "fingerprint": "…a91f" }`, không bao giờ trả plaintext. Muốn đổi key thì `PUT /secrets/:id`.
- Master token, `tokens` của `master_access_token` và client secret OAuth đều được đưa vào bảng này.

### 3.4 Dữ liệu vận hành: SQLite → Postgres (schema `ops`)

| Nhóm | Bảng | Đích | Ghi chú |
|---|---|---|---|
| Danh tính và quyền | tenants, projects, users, role_bindings, **virtual_keys** | Postgres `ops` | virtual key chỉ lưu hash, như hiện nay |
| Giao dịch | llm_budget_reservations, ví credit | Postgres `ops`, dùng `SELECT … FOR UPDATE` | dùng chung cách làm với `shop.rs` |
| OAuth | oauth_connections, oauth_audit, mcp_oauth_clients/codes/tokens, host_secrets | Postgres `ops`; token và refresh token đi qua `cfg.secrets` | nhờ vậy Gemini/MCP OAuth chạy được trên mọi replica |
| Bộ đếm rate limit | llm_upstream_key_counters, RPM/TPM | Giai đoạn đầu: bộ đếm in-memory, flush mỗi 1–5 s vào Postgres (`INSERT … ON CONFLICT DO UPDATE SET n = n + $1`). Khi cần chính xác giữa các replica: Redis/Valkey | không đặt UPDATE Postgres trên mỗi request |
| Log khối lượng lớn | usage_logs, request_traces, request_trace_steps, llm_provider_attempts, captures, capture_parts, mcp_tool_calls, alert_events, host_metrics | TimescaleDB, gộp vào Log Store có sẵn; hypertable, nén sau 7 ngày, retention theo `tracing.retention_days` | ghi theo batch qua spool sẵn có |
| Cache | response_cache_*, provider_models, gemini_thought_signatures | Giữ local (moka/SQLite) hoặc chuyển sang Redis khi có nhiều replica | mất cache không ảnh hưởng tính đúng |
| Arena, forecast, combo_slo | arena_*, combo_slo_thresholds | Postgres `ops` | ít ghi |

### 3.5 HA và việc chạy nền

- Bỏ `_reservation_lock` dạng file. Mọi job nền (retention, làm mới model list, monitor host, flush counter, alert) chỉ chạy trên **leader**, chọn bằng `pg_try_advisory_lock(hash('og-leader'))`. Leader chết thì session đóng, lock tự nhả, node khác tự lên thay.
- Pool kết nối `sqlx` khoảng 10–20 kết nối mỗi node. Đặt `statement_timeout` và `idle_in_transaction_session_timeout`.
- Health check có `/readyz` (đã nạp snapshot và DB phản hồi) và `/livez`. Khi DB sập, `/readyz` vẫn trả OK nếu có LKG, chỉ đánh dấu degraded.

### 3.6 Các tính năng doanh nghiệp đi kèm

| Hạng mục | Đề xuất |
|---|---|
| Đăng nhập UI | SSO OIDC (Google Workspace, Azure AD, Keycloak). Master token và PIN chỉ giữ làm break-glass. |
| RBAC | Các role `owner`, `admin`, `operator` (sửa provider, key, combo), `viewer`, `auditor` (chỉ đọc audit), phạm vi theo tenant hoặc project |
| Multi-tenant | org → project → virtual key. Budget, RPM và danh sách model được phép đặt theo từng cấp. Usage gắn `tenant_id`. |
| Quy trình thay đổi | Tuỳ chọn "change request": operator tạo bản nháp, admin duyệt rồi mới áp. Dùng lại `config/preview.rs` để hiện diff. |
| GitOps | `og config export --format toml` và `og config apply -f dir/ --dry-run`. CI có thể đẩy config bằng service account. |
| Quan sát | OpenTelemetry traces và metrics (đã có Prometheus), cộng thêm metric `config_revision` và `config_reload_failures` |
| Sao lưu | Postgres PITR (WAL archive) thay cho file backup. Revision là lớp undo ở mức ứng dụng. |
| Bảo mật | TLS tới DB, role DB tách riêng (`og_app` không có DDL, `og_migrator` chạy migration), che secret trong log và trace |

## 4. Kế hoạch triển khai theo giai đoạn

| GĐ | Nội dung | Rollback | Ước lượng |
|---|---|---|---|
| **0. Chuẩn bị** | Tạo trait `ConfigStore { load, apply(changes, actor, if_match), watch() }`, hiện thực bằng `FileConfigStore` (hành vi như hiện nay). Admin handlers gọi qua trait. Thêm `sqlx migrate` với thư mục `migrations/`. | Không đổi hành vi | 2–3 ngày |
| **1. Config lên Postgres** | Viết `PgConfigStore` (schema `cfg`), LISTEN/NOTIFY, file LKG, `og config import config.toml` (tách 88 secret vào `cfg.secrets`), `og config export`. UI thêm trang Revisions/Diff/Rollback. Chạy song song: `config_source = "postgres"` và vẫn export TOML sau mỗi revision trong 2 tuần. | Đổi `config_source = "file"` và dùng TOML vừa export | 1–1,5 tuần |
| **2. Dữ liệu vận hành** | Viết repository trait cho từng nhóm (virtual_keys, budgets, oauth, mcp_oauth, host_secrets) và hiện thực bằng `sqlx`. Script copy SQLite → PG (chạy khi dừng ghi, kiểm tra số dòng và checksum). Thay file lock bằng advisory lock. | Giữ file SQLite gốc ở chế độ read-only, quay về được | 1,5–2 tuần |
| **3. Log về TimescaleDB** | Chuyển usage, traces, captures, mcp_tool_calls sang Log Store. UI Live/Flow Logs đọc từ Timescale. | Không ảnh hưởng đến tính đúng | 1 tuần |
| **4. Multi-replica** | Bộ đếm rate limit dùng chung (flush PG hoặc Redis), cache dùng chung, chạy 2 replica sau LB, test failover (kill leader, kill DB). | Hạ về 1 replica | 1 tuần |
| **5. Doanh nghiệp** | SSO OIDC, RBAC, tenant/project, change request, KMS. | Tắt bằng feature flag | 2–3 tuần |

Giai đoạn 0–1 đã mang lại phần lớn giá trị: config có phiên bản, secret được mã hoá và có audit. Các giai đoạn sau có thể làm dần.

## 5. Rủi ro và cách giảm

| Rủi ro | Giảm thiểu |
|---|---|
| Postgres sập thì gateway chết | Data plane không đọc DB trên hot path. Có LKG khi khởi động lại. Ghi usage qua spool sẵn có. |
| Lộ secret qua JSONB, log hoặc backup | Spec chỉ chứa `secret://`. Thêm test bắt buộc: serialize snapshot không được chứa chuỗi giống key. |
| Refactor `rusqlite` đồng bộ sang `sqlx` async (khoảng 11.500 dòng) | Làm theo từng repository trait. Hai backend chạy chung một bộ test (test hiện có chạy với cả SQLite và PG qua testcontainers). |
| Hai admin sửa cùng lúc | `version` cho từng resource, cộng `If-Match` (UI đã gửi If-Match). |
| NOTIFY bị mất khi mất kết nối | Poll `max(rev)` mỗi 10 s làm fallback, so sánh checksum. |
| Prod dùng chung một Postgres với ai-shop/Timescale | Tách database `open_gateway` và role riêng. Cân nhắc đặt instance riêng nếu cần SLA. |

## 6. Cần Nguyên quyết định

1. Dùng chung instance Postgres/Timescale đang chạy cho shop và log, hay dựng instance riêng cho gateway?
2. Có chấp nhận thêm Redis/Valkey cho rate limit và cache khi chạy nhiều replica không? Nếu không, sẽ dùng phương án flush counter vào PG, chấp nhận sai số vài giây.
3. Multi-tenant (org/project) có cần ngay không, hay chỉ cần RBAC cho một tổ chức?
4. Trong giai đoạn 1 có giữ đồng bộ hai chiều với TOML (sửa file thì cập nhật DB) không? Khuyến nghị: không. Chỉ export một chiều, còn import thì làm bằng lệnh rõ ràng.
