# Plan: Provider Cloudflare Clef cho gateway Decision

Ngày: 2026-12-06. Người yêu cầu: Nguyên.
Repo: /work/workspace/apps/open-gateway.
**Điều kiện:** làm sau khi xong `docs/notes/bug-decision-playground-criteria.md` (mục review), vì plan này dùng schema câu hỏi đã được sửa ở đó.

## Quy ước
- Không tạo branch, không commit, không deploy. Nguyên sẽ review.
- Verify: `cargo test`, `cd web && bun test`, `tsc --noEmit`, `vite build`. Integration test dùng mock upstream.
- Không lưu secret vào code/test.

## Bối cảnh
Clef là bộ decision model open-weight của Cloudflare, có trên Workers AI từ 2026-10-01. Model trả xác suất cho từng option trong một lần forward pass, không sinh text. Blog của Cloudflare nói Clef "fully Jev-API compatible".

| model | ID trong URL | `model` trong body | context | giá input | ghi chú |
|---|---|---|---|---|---|
| Clef | `@cf/cloudflare/clef` | `clef` | 65,536 | $0.24/1M | 27B, p50 khoảng 209 ms |
| Clef-flash | `@cf/cloudflare/clef-flash` | `clef-flash` | 24,576 | $0.038/1M | 9B, p50 khoảng 39 ms |

Output token không bị tính tiền.

**Endpoint:** `POST https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/run/@cf/cloudflare/{clef|clef-flash}`, header `Authorization: Bearer <CF API token>` (token cần quyền Workers AI Read và Edit).

**Request:**
- Bắt buộc có `{ "model": "clef", "state": <string|object|array>, "questions": {...} }`.
- Tuỳ chọn `images`: tối đa 4 ảnh, mỗi ảnh là data URL `data:image/png|jpeg|webp;base64,...` hoặc `{content_type, base64}`. Không nhận URL từ xa. Mỗi ảnh tối đa 4 MiB và 16 MP; tổng ảnh tối đa 8 MiB; toàn bộ body tối đa 13 MiB.
- `questions`: 1..64 câu hỏi. Key gồm chữ, số và `_ . -`, tối đa 100 ký tự.
  - `noul`: `{type, instructions}`, `criteria` tuỳ chọn có dạng `{true: "...", false: "..."}`.
  - `choice`: `{type, instructions, criteria: {option_id: mô tả}}`, 2..255 option.
  - `score`: `{type, instructions, criteria: [mức thấp nhất, ..., mức cao nhất]}`, **2..10 mức**.

**Response REST:** có envelope `{ "result": { "model", "answers": {...}, "usage": { "input_tokens", "output_tokens" } }, "success", "errors", "messages" }`. Bên trong `answers` có cùng shape với Jev hiện tại (`choice`/`probabilities`/`confidence`, `score`/`legend`/`probabilities`, `noul`).

Nguồn: https://blog.cloudflare.com/clef-decision-models, https://developers.cloudflare.com/workers-ai/models/clef/ (có `schema-input.json` và `schema-output.json`), https://developers.cloudflare.com/workers-ai/models/clef-flash/

## Thiết kế
1. **Thêm provider format mới `cloudflare_clef`**, chỉ dùng được trong kind `decision`. **Hỗ trợ nhiều account Cloudflare** (yêu cầu của Nguyên ngày 2026-12-06): mỗi key mang `account_id` riêng, nên một provider có thể gộp nhiều account.
   - Config:
     ```toml
     [gateways.decision.providers.cloudflare]
     format = "cloudflare_clef"
     base_url = "https://api.cloudflare.com/client/v4"   # mặc định; URL thật = {base_url}/accounts/{account_id}/ai/run/@cf/cloudflare/<model>
     account_id = "$CLOUDFLARE_ACCOUNT_ID"              # tuỳ chọn: account mặc định cho key không khai account_id
     key_strategy = "round_robin"

     [[gateways.decision.providers.cloudflare.api_keys]]
     label = "cf-personal"
     key = "$CF_TOKEN_PERSONAL"
     account_id = "$CF_ACCOUNT_PERSONAL"

     [[gateways.decision.providers.cloudflare.api_keys]]
     label = "cf-work"
     key = "$CF_TOKEN_WORK"
     account_id = "$CF_ACCOUNT_WORK"
     ```
   - Thêm field `account_id: Option<String>` vào **`ProviderApiKeyConfig`** và **`ApiKeyConfig`** (key trong API Key Pool), mặc định `None`, có `skip_serializing_if = "Option::is_none"` để config cũ không đổi khi lưu. Field này hỗ trợ `$ENV` giống `key`. Đây là field chung (`account_id`), không đặt tên riêng cho Cloudflare, để provider khác có thể tái dùng.
   - Thứ tự chọn account cho một lần gọi: `key.account_id`, rồi `provider.account_id`. Không có cả hai thì key đó **không hợp lệ**: validate config báo lỗi, ghi rõ provider và label của key. Lúc chạy thì bỏ qua key đó và log warning.
   - Đánh dấu cooldown, rate limit và lỗi theo **từng key**, tức theo từng account. Account nào bị 429 hoặc hết quota free (10k neurons/ngày) thì chỉ account đó bị cooldown, các account khác vẫn được dùng tiếp. Logic chọn key, `key_strategy` (round_robin, weight, ...) và chuyển key khi lỗi đã có sẵn, dùng lại nguyên vẹn.
   - Usage log, live log và capture ghi `key_label`, giống các provider khác. Không ghi token. `account_id` không phải secret nhưng vẫn che bớt, chỉ hiện 4 ký tự cuối.
   - Gộp nhiều account qua `api_key_pool`: pool dùng chung (`[api_key_pools.cloudflare]`) với các key có `account_id`, provider chỉ trỏ `api_key_pool = "cloudflare"`.
   - Muốn tách account theo combo (ví dụ account công ty chỉ dùng cho một combo) thì khai **nhiều provider** `cloudflare_clef`, mỗi provider một account hoặc một nhóm account. Cách này đã chạy được sẵn với thiết kế provider hiện tại, không cần thêm code.
   - Target `model` nhận `clef`, `clef-flash`, hoặc ID đầy đủ `@cf/cloudflare/clef`. Gateway chuẩn hoá: URL dùng `@cf/cloudflare/<name>`, body dùng `<name>`.
   - Không dùng chung ProviderFormat `Jev`: endpoint, envelope và cách nhúng model vào URL đều khác.
2. **Dispatch** (`src/llm/mod.rs`, khối `is_gem_decision` / `ProviderFormat::Jev`, khoảng dòng 2664): thêm một nhánh `CloudflareClef`.
   - Payload là `{model: <short>, state: canonical.input, questions: canonical.questions, images?: canonical.images}`.
   - Endpoint được dựng **theo key đã chọn**: `{base_url}/accounts/{account_id}/ai/run/@cf/cloudflare/<short>`. Vì vậy phải dựng URL bên trong vòng lặp candidate key, không dựng một lần cho mỗi target.
   - Bỏ `metadata`, vì schema Clef không có field này. Cần kiểm tra lại: nếu schema của Cloudflare dùng `additionalProperties:false` thì gửi `metadata` sẽ bị 400.
3. **Chuẩn hoá theo giới hạn của Clef trước khi gửi**, để báo lỗi rõ ràng và có thể failover:
   - `score` có hơn 10 mức: báo lỗi target cụ thể ("Clef supports 2..10 score levels"). Combo sẽ thử target kế tiếp; nếu không còn target nào thì trả 400 rõ ràng.
   - Hơn 64 câu hỏi: xử lý tương tự.
   - `noul` có `criteria`: giữ nguyên nếu chỉ có key `true`/`false`, có key khác thì bỏ.
   - Field `images` của canonical: chỉ nhận data URL hoặc `{content_type, base64}`. Thêm `images` (tuỳ chọn) vào `validate_decision_request` để dùng chung cho mọi provider. Với provider không hỗ trợ ảnh thì bỏ field kèm warning, hoặc báo lỗi target.
4. **Response:**
   - Bóc `result` ra. Nếu `success=false` hoặc `errors` khác rỗng thì coi là lỗi upstream, lấy `errors[0].message` và status HTTP.
   - Tái dùng `normalize_jev_response` cho phần `answers`.
   - Usage lấy `input_tokens` và `output_tokens`.
   - Lỗi 429 hoặc 5xx thì cooldown key và failover như các provider khác.
5. **Cost:** cost của target tính theo `input_cost_per_million`. Catalog điền sẵn 0.24 cho Clef và 0.038 cho Clef-flash, output bằng 0.
6. **Catalog** (`src/llm/catalog.rs`):
   - Thêm 2 model kèm context window, giá, mô tả và nhãn "decision".
   - Provider preset "Cloudflare Workers AI (Clef)": `api_key_hint` là "Cloudflare API token", cần thêm `account_id`.
   - Endpoint list models của provider này trả danh sách tĩnh `clef` và `clef-flash`. Không gọi API list models của Cloudflare (cần thêm scope).
7. **Config mặc định và migration:** không tự thêm provider (người dùng phải có token Cloudflare). UI có preset để thêm nhanh. `config.example.toml` thêm ví dụ được comment lại.
8. **UI:**
   - Trong group decision, form provider có format `cloudflare_clef`, ô Account ID mặc định, và preset 1-click.
   - Khi format là `cloudflare_clef`, mỗi dòng API key có thêm cột **Account ID**; trang API Key Pool cũng có thêm cột này. Bỏ trống thì dùng Account ID của provider. Nút "+ Add account" thêm một dòng key mới.
   - Danh sách provider hiện dạng "3 accounts, 3/3 keys enabled".
   - Ô model gợi ý `clef` và `clef-flash`.
   - Playground decision cho upload tối đa 4 ảnh (chuyển sang data URL) khi target là Clef.
   - Curl mẫu không đổi, vì endpoint của gateway vẫn là `/decision/v1/decisions`.
9. **Combo gợi ý** (chỉ là ví dụ trong docs, không tự tạo): `clef-fast` gồm target 1 là `cloudflare/clef-flash`, target 2 là `gemini-free/gemini-decision-1`. Lý do: Clef-flash có độ trễ rất thấp, phù hợp làm decision cho auto routing.

## Test
- Unit test:
  - Dựng URL và body từ cả 3 dạng tên model.
  - Bóc envelope `result`.
  - Map lỗi khi `success=false`.
  - Chặn score >10 mức và >64 câu hỏi.
  - Lọc `criteria` của noul.
  - Validate `images`.
- Integration test với mock Cloudflare server:
  - Request thành công trả về đúng answers và usage.
  - Upstream 429 thì failover sang target gemini decision.
  - Có `images` thì gửi đúng định dạng.
  - **Nhiều account:** 2 key có 2 `account_id` khác nhau. Kiểm tra URL mock nhận được đúng account theo round-robin. Account A trả 429 thì request chuyển sang account B trong cùng provider, và account A bị cooldown.
  - Key không có `account_id` thì dùng `account_id` của provider. Cả hai đều thiếu thì validate báo lỗi.
  - Lưu config (round-trip) có key không mang `account_id` thì TOML không sinh thêm field.
- Smoke test thật **chỉ chạy khi Nguyên cung cấp `CLOUDFLARE_ACCOUNT_ID` và `CLOUDFLARE_API_TOKEN`**. Chưa có thì bỏ qua và ghi lại trong kết quả.

## Kết quả
Đã hoàn thành triển khai provider `cloudflare_clef` hỗ trợ nhiều account Cloudflare (không commit, không deploy, không đụng prod/18089):

1. **Config & Key Balancing nhiều account (`src/config/mod.rs`, `src/config/gateways.rs`, `src/config/migration.rs`, `src/llm/key_balancer.rs`):**
   - Thêm `ProviderFormat::CloudflareClef` / `GatewayProviderFormat::CloudflareClef` (`cloudflare_clef`), chỉ hợp lệ trong kind `decision`.
   - Thêm `account_id: Option<String>` (`#[serde(default, skip_serializing_if = "Option::is_none")]`) cho `ApiKeyConfig`, `ProviderApiKeyConfig`, `LlmProviderConfig`, `GatewayProviderConfig` và `ResolvedProviderKey`; hỗ trợ `$ENV_VAR`/`${ENV_VAR}`.
   - Thứ tự chọn account: `key.account_id` → `provider.account_id`. `validate_gateways` kiểm tra các key/pool/provider của `cloudflare_clef` phải có `account_id` (trừ khi `base_url` đã chứa `/accounts/`); lúc chạy bỏ qua key thiếu `account_id` kèm warning log.
   - Dedup trong `api_key_pool` theo cặp `(secret, account_id)`, cooldown và rate limit độc lập theo từng key (từng account).
2. **Adapter Clef & Validate ảnh (`src/llm/clef.rs`, `src/llm/jev.rs`, `src/llm/mod.rs`):**
   - `src/llm/clef.rs`: chuẩn hoá model (`clef`, `clef-flash`, `@cf/cloudflare/...`), dựng URL theo từng key `{base_url}/accounts/{account_id}/ai/run/@cf/cloudflare/{short}` (mặc định `https://api.cloudflare.com/client/v4`), kiểm tra giới hạn Clef (`1..=64` câu hỏi, `score` `2..=10` mức, lọc `noul` `criteria` chỉ giữ `{true, false}`, bỏ `metadata`, giữ `images`), unwrap envelope `{ result, success, errors }` qua `normalize_jev_response`, và che `account_id` trong URL capture (`mask_cloudflare_url_account_id`, chỉ giữ 4 ký tự cuối).
   - `src/llm/jev.rs`: validate `images` dùng chung trên `/decisions` (tối đa 4 ảnh, chỉ nhận `data:image/(png|jpeg|webp);base64,...` hoặc `{content_type, base64}`, chặn URL từ xa).
   - `src/llm/mod.rs`: nhánh dispatch `CloudflareClef` dựng URL theo từng key trong vòng lặp candidate keys; bỏ qua `images` kèm warning với provider không hỗ trợ; trả danh sách model tĩnh `["clef", "clef-flash"]` khi discover và probe credential/account_id khi test key.
3. **Catalog, config mẫu & UI (`src/llm/catalog.rs`, `config.example.toml`, `web/`):**
   - Thêm preset `cloudflare-clef` ("Cloudflare Workers AI (Clef)") với `clef` ($0.24/1M, 65k ctx) và `clef-flash` ($0.038/1M, 24k ctx), `supports_vision = true`, `model_type = "decision"`.
   - Thêm ví dụ được comment trong `config.example.toml`.
   - UI (`types.ts`, `Badges.tsx`, `gatewayMeta.ts`, `GatewayGroupPage.tsx`, `KeyPoolsPage.tsx`, `PlaygroundPage.tsx`): hỗ trợ format `cloudflare_clef`, ô `Default Account ID`, cột `Account ID` cho từng key và API Key Pool, nút `+ Add account`, tóm tắt số account trên thẻ provider, gợi ý model `clef`/`clef-flash`, và upload tối đa 4 ảnh dạng data URL trên Decision Playground.
4. **Tests (`src/llm/clef.rs`, `tests/cloudflare_clef_integration.rs`, `web/tests/gatewayUsability.test.ts`):**
   - Unit tests cho chuẩn hoá model/URL, unwrap envelope, map lỗi `success=false`, giới hạn score >10 mức & >64 câu hỏi, lọc criteria `noul`, validate `images`, và che `account_id` trong URL.
   - Integration tests (`tests/cloudflare_clef_integration.rs`): gọi thành công kèm `images`, round-robin qua 3 account, failover sang account B khi account A trả 429 kèm cooldown account A, fallback sang `gemini_decision` khi tất cả account 429 hoặc score >10 mức, validate thiếu `account_id`, và round-trip TOML không sinh `account_id` thừa.

### Kết quả verify (Task 2)
- `cargo test`: toàn bộ suite pass, 0 failed (122 unit tests + 64 integration tests across 15 suites, trong đó `cloudflare_clef_integration` 2 passed, 0 failed).
- `cd web && bun test`: 48 passed, 0 failed across 5 files (193 expect() calls).
- `cd web && bun ./node_modules/typescript/bin/tsc --noEmit`: exit 0.
- `cd web && bun ./node_modules/vite/bin/vite.js build`: exit 0 (`dist/` built).
- Smoke test Cloudflare thật: bỏ qua do chưa có `CLOUDFLARE_ACCOUNT_ID` và `CLOUDFLARE_API_TOKEN`.

## Review (Claude, 2026-12-06)
**Kết quả kiểm tra:**
- Test pass, bao gồm `cloudflare_clef_integration`.
- Logic đa account đúng: mỗi key mang `account_id` riêng (resolve `$ENV`, fallback về account của provider); URL dựng theo key; cooldown tính theo vị trí key nên tách riêng từng account; dedupe theo cặp (secret, account), nên một token dùng cho nhiều account vẫn ra nhiều key riêng; URL trong log chỉ hiện 4 ký tự cuối của account.
- Chưa smoke test thật vì chưa có token Cloudflare.

**Cần sửa:**
1. **[nhỏ] `base_url` có sẵn `/accounts/<id>`** thì `build_clef_upstream_url` bỏ qua `account_id` của key mà không cảnh báo gì, nên cấu hình đa account bị vô hiệu một cách âm thầm. Khi provider có cả `base_url` chứa `/accounts/` và key khai `account_id` khác nhau: validate config phải báo lỗi (hoặc ít nhất log warning), ghi rõ lý do.
2. **[nhỏ] `parse_clef_response` lỗi `success=false`** đang bị coi là lỗi có thể retry. Lỗi validation (HTTP 200 hoặc 400, request sai schema) không nên làm cooldown key và thử hết các account; chỉ nên retry khi gặp 429/5xx. Cần phân loại lỗi theo HTTP status hoặc `errors[].code`.
3. **[nhỏ] Validator chung cho `choice`** vẫn chấp nhận `criteria` dạng array (`Value::Array`), trong khi cả Clef lẫn gemini-decision đều cần object. Cần đổi `choice` sang chỉ nhận object (`options` dạng array kiểu cũ đã được chuyển thành object khi normalize).

## Kết quả fix review
Đã xử lý đủ 3 mục review từ Claude (không commit, không deploy, không đụng prod/18089):

1. **Chặn `base_url` chứa `/accounts/` xung đột với `account_id` theo từng key (`src/config/mod.rs`, `tests/cloudflare_clef_integration.rs`):**
   - Trong `validate_gateways`, nếu provider `cloudflare_clef` khai báo `base_url` chứa `/accounts/` đồng thời có ít nhất một key bật (inline hoặc trong `api_key_pool`) đặt `account_id`, config validation báo lỗi rõ ràng vì URL nhúng sẵn `/accounts/...` sẽ ghi đè routing nhiều account; giữ nguyên chế độ single-account khi chỉ dùng `/accounts/<id>` trong `base_url` và không key nào đặt `account_id`.
2. **Phân loại lỗi `parse_clef_response` để không cooldown/retry nhầm lỗi validation (`src/llm/clef.rs`, `src/llm/mod.rs`, `tests/cloudflare_clef_integration.rs`):**
   - Đổi `parse_clef_response` trả về `ClefResponseError { code, message, retryable }`: chỉ đánh dấu `retryable = true` với mã lỗi/thông điệp tạm thời (429, 5xx, rate limit/timeout/capacity/internal server error), còn lỗi schema/validation như `code = 5006` đánh dấu `retryable = false`.
   - Tại `src/llm/mod.rs` (`adapter_kind == 3`), lỗi `!err.retryable` kết thúc request và trả ngay HTTP 400 cho client mà không cooldown key hiện tại hay retry sang account khác; lỗi `err.retryable` vẫn record failure + failover sang account tiếp theo.
   - Test: bổ sung kiểm tra `retryable` vs non-retryable trong `src/llm/clef.rs` và test integration `cloudflare_clef_non_retryable_success_false_does_not_retry_or_cooldown`.
3. **Validator `choice.criteria` chỉ nhận object (`src/llm/jev.rs`):**
   - Bỏ nhánh `Value::Array` trong `validate_decision_request` cho `q_type == "choice"` — bắt buộc `criteria` là `Value::Object` có 2..=255 mục (vẫn giữ bước `normalize_decision_input` chuyển legacy `options` array ở top-level thành object).
   - Test: bổ sung case `choice` có `criteria` dạng array phải bị từ chối trong `test_normalize_string_criteria_to_instructions_and_llm_prompt`.

### Kết quả verify (Fix review)
- `cargo test`: **125 unit tests + 69 integration tests** across 16 suites (`cloudflare_clef_integration` 3/3), **0 failed**.
- `cd web && bun test`: **49 passed, 0 failed** across 5 files (198 expect() calls).
- `cd web && bun ./node_modules/typescript/bin/tsc --noEmit`: exit 0.
- `cd web && bun ./node_modules/vite/bin/vite.js build`: exit 0 (`dist/` built).
