# Plan: Rerank adapter dùng model Decision làm lõi

Ngày: 2026-12-06. Người yêu cầu: Nguyên.
Repo: /work/workspace/apps/open-gateway.

## Mục tiêu
Gateway `rerank` (`POST /rerank/v1/rerank`, chuẩn Jina/Cohere) có thêm một loại provider **chạy bằng model Decision** (Cloudflare Clef, gemini-decision, Jev hoặc LLM emulation) thông qua một combo của gateway Decision. Client vẫn gọi API rerank như bình thường, chỉ việc chấm điểm bên dưới là do model Decision làm.

Lý do:
- Model Decision trả **xác suất đã được hiệu chỉnh** trong một lần forward pass, không sinh text. Rất hợp để chấm "document này có liên quan đến query không".
- Rẻ và nhanh: Clef-flash $0.038/1M token input, output không tính tiền, p50 khoảng 39 ms.
- Dùng lại được provider, key, đa account, failover và cooldown sẵn có của gateway Decision. Không phải cấu hình key lần hai.

## Quy ước
- Không tạo branch, không commit, không deploy nếu Nguyên chưa yêu cầu.
- Verify: `cargo test`, `cd web && bun test`, `tsc --noEmit`, `vite build`. Integration test dùng mock upstream.

## Hiện trạng (để biết sửa ở đâu)
- `GatewayKind::Rerank`: format provider hợp lệ hiện có `CohereRerank`, `JinaRerank`, `Template` (`src/config/gateways.rs:89`).
- Adapter rerank: `src/tasks/mod.rs` (khoảng dòng 2848) forward thẳng `{model, query, documents, ...}` lên `{base}/rerank` và trả `{results}`.
- Gọi Decision từ bên trong gateway: `LlmRouter::execute_decision_internal(...)` (`src/llm/mod.rs:2763`). Auto routing đang dùng hàm này qua `lookup_gateway_llm(decision_gateway)` (`src/llm/auto_routing.rs:314`). Handler của TaskGateway nhận được `&AppState`, nên tra được gateway Decision.

## Thiết kế

### 1. Config
Thêm provider format mới **`decision`** cho kind `rerank` (`GatewayProviderFormat::Decision`, `TaskAdapter::DecisionRerank`):
```toml
[gateways.rerank.providers.decision]
format = "decision"
decision_gateway = "decision"        # id của group kind decision; mặc định là group decision mặc định
enabled = true

[gateways.rerank.providers.decision.decision_rerank]   # tuỳ chọn, đều có mặc định
mode = "binary"                      # binary | graded
isolation = "per_document"           # per_document | batch
concurrency = 8                      # số request decision chạy song song cho một request rerank
max_documents = 1000
max_doc_chars = 8000                 # cắt bớt document dài (cắt ở biên từ), báo warning
batch_max_questions = 32             # chỉ dùng khi isolation = batch (Clef cho tối đa 64)
batch_max_chars = 48000              # tổng ký tự document trong một batch (khoảng 12k token)
instructions = "Is this document relevant and useful for answering the query?"
levels = ["Irrelevant", "Related but does not answer", "Partially answers", "Fully answers"]   # dùng cho mode graded

[[gateways.rerank.combos]]
id = "decision-rerank"
strategy = "priority"
[[gateways.rerank.combos.targets]]
provider = "decision"
model = "clef-fast"                  # = id combo trong gateway Decision
priority = 1
[[gateways.rerank.combos.targets]]
provider = "jina"                    # fallback sang reranker truyền thống (nếu có)
model = "jina-reranker-v3"
priority = 2
```
- Provider `decision` không cần `base_url` hay key. Validate: `decision_gateway` phải tồn tại và có kind `decision`; `model` của target phải là combo hoặc alias có trong gateway Decision đó. Kiểm tra lúc validate config, và kiểm tra lại lúc chạy vì config có thể hot reload.
- Chặn vòng lặp: gateway Decision không bao giờ gọi ngược sang rerank, nên không có vòng lặp. Ghi chú điều này trong code.

### 2. Thuật toán chấm điểm
Input là `query`, `documents` (chuỗi, hoặc object `{text}`; Cohere dùng `rank_fields` để chọn field), `top_n`, `return_documents`.

**Chuẩn hoá document:** lấy text theo thứ tự `text`, rồi `rank_fields`, rồi dạng chuỗi. Document rỗng được 0 điểm và không gửi lên upstream. Document quá `max_doc_chars` thì bị cắt bớt.

**`isolation = "per_document"` (mặc định):** mỗi document là một request decision:
```json
{ "model": "<decision combo>",
  "input": { "query": "...", "document": "..." },
  "questions": { "relevant": { "type": "noul", "instructions": "<instructions>" } } }
```
- Chạy song song, giới hạn bằng `concurrency` (`futures::stream::buffer_unordered`).
- Chi phí gần bằng chế độ batch: mỗi document vẫn chỉ được tính token một lần, phần lặp lại chỉ là query và instructions. Đổi lại không có nhiễu chéo giữa các document và không bị thiên vị theo vị trí. Nhược điểm là số request nhiều, dễ chạm rate limit.

**`isolation = "batch"`:** gom document thành nhóm theo `batch_max_questions` và `batch_max_chars`:
```json
{ "input": { "query": "...", "documents": { "d0": "...", "d1": "..." } },
  "questions": { "d0": { "type": "noul", "instructions": "Is document d0 relevant and useful for answering the query?" }, ... } }
```
- Ít request hơn, hợp khi upstream giới hạn RPM. Có thể bị thiên vị theo vị trí, nên ghi rõ trong docs.

**Cách tính điểm:**
- `mode = "binary"` (mặc định): `relevance_score = answers.<q>.noul` (0..1).
- `mode = "graded"`: câu hỏi `score` với `criteria = levels`, rồi `relevance_score = Σ p_i * i / (n-1)` (kỳ vọng mức, chuẩn hoá về 0..1, tính từ `probabilities`; thiếu `probabilities` thì dùng `score/(n-1)`). Mịn hơn binary khi nhiều document cùng liên quan. Clef chỉ cho tối đa 10 mức.
- Xếp hạng giảm dần theo điểm. Điểm bằng nhau thì giữ thứ tự `index` ban đầu (sort ổn định). Cắt theo `top_n`.

**Xử lý lỗi:**
- Bất kỳ request con nào lỗi (sau khi gateway Decision đã tự failover bên trong) thì **cả request rerank lỗi**, để combo rerank chuyển sang target tiếp theo (ví dụ Jina). Không trả về một bảng xếp hạng thiếu mà không báo gì.
- Lỗi validate (thiếu query, quá `max_documents`) thì trả 400 ngay.
- Timeout tổng dùng `timeout` của request rerank. Các request con chia nhau deadline đó và bị huỷ khi hết giờ.

### 3. Response (chuẩn Jina/Cohere)
```json
{ "model": "decision-rerank",
  "results": [ { "index": 3, "relevance_score": 0.94, "document": { "text": "..." } } ],
  "usage": { "total_tokens": 1234 } }
```
- `document` chỉ có khi `return_documents = true`, giữ nguyên dạng client đã gửi.
- Thêm header `x-open-gateway-provider: decision`, `x-open-gateway-model: <combo decision>`, và `x-open-gateway-decision-calls: <số request con>`.

### 4. Usage, cost, log
- Request con gọi `execute_decision_internal` bằng `AuthenticatedClient::Master` (giống auto routing). Như vậy spend **không** bị trừ ở gateway Decision, chỉ trừ một lần ở request rerank. Mỗi request con vẫn được gateway Decision ghi log với `request_id = <rerank_request_id>_d<n>` để truy vết.
- Cộng dồn usage (`input_tokens`/`total_tokens`) từ body trả về. Cost lấy theo giá target của gateway Decision: cần `execute_decision_internal` trả thêm `cost_usd` (nếu chưa có) để rerank cộng lại. Usage log của rerank ghi tổng token, tổng cost, số request con, và latency.
- Live logs: event `attempt` của rerank có thêm `decision_calls` và `mode`. Không ghi query hay nội dung document.

### 5. UI
- Group rerank: form provider có format "Decision model" kèm dropdown chọn gateway Decision. Ô model của target gợi ý danh sách combo của gateway Decision đó.
- Khối "Decision rerank settings" (mode, isolation, concurrency, instructions, levels) có giá trị mặc định và tooltip giải thích chi phí và độ chính xác của từng lựa chọn.
- Playground rerank đã có sẵn: hiện thêm số request con và token, và highlight document top_n.

### 6. Đánh giá chất lượng (script offline, không chạy trong CI)
- `scripts/eval-rerank.ts` hoặc `.py`: dùng bộ dữ liệu nhỏ có nhãn (khoảng 50 query, mỗi query 20 document; lấy một phần của MS MARCO, BEIR/SciFact, hoặc tự gán nhãn tiếng Việt). Tính NDCG@10 và MRR, so sánh với: `decision-rerank` binary, graded, per_document, batch; Jina reranker (nếu có key); và bản baseline không rerank.
- Ghi kết quả vào `docs/eval-rerank-decision.md` để chọn chế độ mặc định dựa trên số liệu thật.

## Test
- Unit test:
  - Chuẩn hoá document (chuỗi, `{text}`, `rank_fields`, rỗng, cắt document dài).
  - Chia batch theo số câu hỏi và số ký tự.
  - Dựng payload cho cả 2 chế độ isolation.
  - Tính điểm binary và graded (có và không có `probabilities`).
  - Sort ổn định, `top_n`, `return_documents`.
  - Validate config (`decision_gateway` không tồn tại hoặc sai kind, combo không tồn tại).
- Integration test (mock upstream Jev hoặc Clef sau gateway Decision):
  - Rerank 5 document cho ra thứ tự đúng theo `noul` của mock.
  - `per_document` gửi đúng 5 request; `batch` gửi `ceil(n/size)` request.
  - Mock lỗi thì combo rerank fallback sang target Jina giả.
  - Usage log rerank có tổng token và cost đúng, và spend của virtual key chỉ bị trừ một lần.
- Smoke test thật: dùng combo `gemini-decision` trên bản dev chạy port riêng (prod đã có). Có token Cloudflare thì test thêm `clef-flash`.

## Thứ tự làm
1. Config, format `decision` và validate.
2. Adapter `DecisionRerank` (chuẩn hoá, per_document, binary) và response.
3. Batch, graded, timeout và huỷ request con.
4. Usage, cost, log (thêm `cost_usd` vào kết quả của `execute_decision_internal`).
5. UI.
6. Script đánh giá chất lượng.

Mốc dùng được đầu tiên: xong bước 1 và 2.

## Câu hỏi cho Nguyên
1. Mặc định đề xuất là `per_document` + `binary`, sẽ chốt lại sau khi có số liệu đánh giá. Đồng ý không?
2. Có cho client override `instructions` theo từng request không (ví dụ field mở rộng `instructions` trong body rerank)? Mặc định trong plan: chỉ cấu hình ở provider.
3. Bộ dữ liệu đánh giá: dùng dataset công khai tiếng Anh, hay anh có dữ liệu thật (tiếng Việt) muốn dùng?

## Chỉ dẫn thực thi (giao cho agy, 2026-12-06)
- Làm trên branch `feat/rerank-decision` (đã tạo sẵn, tách từ `feat/live-gateway-clef-decision`). Không đổi branch, không commit, không push, không deploy, không đụng prod và port 18089.
- Nguyên chưa trả lời 3 câu hỏi, nên dùng mặc định: `per_document` + `binary`; `instructions` chỉ cấu hình ở provider, không cho client override.
- Làm bước 1 đến 5. Bước 6 chỉ viết script và tạo file mẫu dataset nhỏ, **không chạy** với API trả phí.
- Smoke test thật được phép: chạy bản dev trên port riêng với bản copy config prod (xong phải xoá bản copy vì có secret), gọi rerank qua combo decision `gemini-decision`.
- Chạy `cargo fmt --all`, `cargo clippy -- -D warnings` (CI chặn cả hai), `cargo test`, `bun test`, `tsc`, `vite build`.
- Xong thì ghi tóm tắt vào mục "Kết quả" dưới đây.

## Kết quả
Đã hoàn thành **Bước 1–5** và viết sẵn **Bước 6** (script & dataset mẫu, chưa chạy với API trả phí) trên branch `feat/rerank-decision` (không đổi branch, không commit, không deploy, không đụng prod/18089):

1. **Bước 1 — Config, format `decision` & validate (`src/config/gateways.rs`, `src/config/mod.rs`, `src/config/migration.rs`):**
   - Thêm `GatewayProviderFormat::Decision` (`"decision"`), `TaskAdapter::DecisionRerank` (`"decision_rerank"`), thêm `Decision` vào `GatewayKind::Rerank.valid_formats()`.
   - Thêm `DecisionRerankMode` (`binary` | `graded`, mặc định `binary`), `DecisionRerankIsolation` (`per_document` | `batch`, mặc định `per_document`), `DecisionRerankConfig` (mặc định: `concurrency=8`, `max_documents=1000`, `max_doc_chars=8000`, `batch_max_questions=32`, `batch_max_chars=48000`, `instructions="Is this document relevant and useful for answering the query?"`, `levels=["Irrelevant","Related but does not answer","Partially answers","Fully answers"]`), kèm `decision_gateway` và `decision_rerank` trên `GatewayProviderConfig`.
   - `validate_gateways`: cho phép bỏ trống `base_url`/key với format `decision`, kiểm tra `decision_gateway` tồn tại và mang kind `decision`, kiểm tra `decision_rerank` hợp lệ (`levels.len() >= 2` cho `graded`, `batch_max_questions` trong `1..=1000`, ...), kiểm tra mỗi target `model` khớp combo hoặc alias trong gateway Decision đích, kèm comment chặn vòng lặp (`GatewayKind::Decision` không gọi ngược sang `Rerank`).

2. **Bước 2 & 3 — Adapter `DecisionRerank` (`src/tasks/decision_rerank.rs`):**
   - Chuẩn hoá document theo thứ tự `text` → `rank_fields` → chuỗi; cắt bớt theo biên từ UTF-8 nếu quá `max_doc_chars` (log warning không chứa query/nội dung document); document rỗng được 0 điểm và bỏ qua upstream.
   - Hỗ trợ `per_document` (mặc định) và `batch` (gom theo `batch_max_questions` & `batch_max_chars`; lưu ý khả năng thiên vị vị trí đã ghi trong plan & tooltip UI).
   - Tính điểm `binary` (`noul`) và `graded` (`Σ p_i * i / (n-1)` theo `probabilities`, fallback về `score/(n-1)`).
   - Chạy song song qua `futures::stream::buffer_unordered(concurrency)` trong deadline tổng `timeout` (`tokio::time::timeout_at`): bất kỳ request con nào lỗi hoặc hết giờ đều huỷ ngay các request con còn lại để combo rerank fallback sang target tiếp theo (vd Jina); lỗi input (`query` rỗng, vượt `max_documents`) trả 400 ngay.
   - Sort giảm dần ổn định theo `(score desc, index asc)`, cắt theo `top_n`, trả `{ model, results, usage }` với `document` chỉ xuất hiện khi `return_documents = true` và giữ nguyên định dạng gốc của client.

3. **Bước 4 — Usage, cost, spend & Live logs (`src/llm/mod.rs`, `src/live_logs.rs`, `src/tasks/mod.rs`):**
   - `LlmRouter::execute_decision_internal_with_path` trả thêm `"cost_usd"`.
   - Handler rerank gọi gateway Decision bằng `AuthenticatedClient::Master` với `request_id = <rerank_id>_d<n>` (tránh trừ spend 2 lần ở gateway Decision).
   - `TaskGateway` cộng dồn `prompt_tokens`/`completion_tokens`/`total_tokens` và `cost_usd`, ghi 1 dòng `usage_logs` trên gateway `rerank`, trừ `spend_usd` virtual key qua `storage.record_virtual_key_spend` một lần duy nhất, gắn header `x-open-gateway-decision-calls`, và phát `LiveLogEvent::Attempt` kèm `decision_calls` và `mode`.

4. **Bước 5 — UI (`web/src/types.ts`, `web/src/lib/gatewayMeta.ts`, `web/src/components/Badges.tsx`, `web/src/lib/liveLogsParser.ts`, `web/src/pages/GatewayGroupPage.tsx`, `web/src/pages/PlaygroundPage.tsx`):**
   - Hỗ trợ format `decision (Decision model)` trong group `rerank`, ẩn phần Base URL/Auth, thêm dropdown chọn `Decision Gateway` và khối **Decision Rerank Settings** kèm mặc định & tooltip chi phí/độ chính xác.
   - Ô model target trên tab Combos tự gợi ý danh sách combo của gateway Decision đã chọn.
   - Rerank Playground hỗ trợ nhập `Top N`, gửi `return_documents: true`, hiển thị bảng xếp hạng highlight top N cùng badge `decision calls` và `total_tokens`.

5. **Bước 6 — Script eval & dataset mẫu (`scripts/eval-rerank.ts`, `scripts/eval-rerank-sample.jsonl`):**
   - Đã viết script tính **NDCG@10** & **MRR** so sánh baseline không rerank với các combo rerank và xuất báo cáo Markdown (kèm file JSONL 5 query mẫu). **Chưa chạy** script này với API trả phí theo đúng chỉ dẫn.

6. **Tests & Verify:**
   - Unit tests (`src/tasks/decision_rerank.rs`): 5/5 passed (chuẩn hoá/cắt biên từ, chia batch, payload `per_document`/`batch`, chấm điểm `binary`/`graded` có & không có `probabilities`, sort ổn định/`top_n`/`return_documents`).
   - Integration tests (`tests/decision_rerank_integration.rs`): 2/2 passed (validate config lỗi, rerank 5 docs `per_document`+`binary` = 5 calls, `batch`+`graded` = `ceil(5/2)=3` calls, fallback sang mock Jina khi Clef lỗi, usage log & trừ `spend_usd` đúng 1 lần).
   - `cargo fmt --all -- --check`: exit 0.
   - `cargo clippy -- -D warnings`: exit 0 (0 warnings). `cargo clippy --test decision_rerank_integration -- -D warnings`: exit 0.
   - `cargo test`: **130 unit tests + 71 integration tests** across 17 suites, **0 failed**.
   - `cd web && bun test`: **50 passed, 0 failed** across 5 files (199 expect() calls).
   - `cd web && bun ./node_modules/typescript/bin/tsc --noEmit`: exit 0.
   - `cd web && bun ./node_modules/vite/bin/vite.js build`: exit 0 (`dist/` built).
   - Smoke test thật qua bản copy config prod: bỏ qua trong môi trường sandbox (không gọi ra mạng/không đụng prod & port 18089).

## Review (Claude, 2026-12-06)
Agy đã bỏ qua smoke test thật. Claude tự chạy với combo `gemini-decision` thật và tìm ra 2 bug mà test dùng mock không bắt được. Cả hai đã được sửa:
1. **gemini-decision từ chối `input` dạng object** (`'type' parameter is required at 'input[0]'`). Upstream chỉ nhận chuỗi, hoặc mảng phần tử có field `type`.
   - Rerank giờ gửi `input` dạng text: `Query:\n...\n\nDocument:\n...`; chế độ batch dùng `Documents:` kèm marker `[dN]`.
   - Sửa chung ở tầng gateway Decision: `jev::prepare_gemini_decision_input` tự chuyển object, hoặc mảng không có `type`, sang JSON text trước khi gửi gemini-decision. Client gọi API Decision trực tiếp cũng được hưởng.
2. **Chế độ graded luôn cho 0 điểm.** Upstream trả `probabilities` với key là index (`"0"`, `"1"`, ...) kèm `legend`, còn code tra theo nhãn. Giờ code tra theo index trước, không có mới tra theo nhãn.
- Mock trong `tests/decision_rerank_integration.rs` đã được sửa cho khớp với upstream thật (`state` là chuỗi, `probabilities` theo index). Thêm unit test cho cả hai trường hợp.

**Smoke test thật** (query "How do I get a refund for a damaged product?", 5 document, có 1 document rỗng):
| combo | thứ tự (index:điểm) | token | số request con |
|---|---|---|---|
| binary + per_document | 1:0.97, 3:0.62, 0:0.03, 2:0.01, 4:0 | 508 | 4 |
| graded + per_document | 1:0.97, 3:0.59, 0:0.06, 2:0.02, 4:0 | 588 | 4 |
| binary + batch | 1:0.98, 3:0.58, 2:0.04, 0:0.02, 4:0 | 372 | 1 |
- Cả 3 chế độ đều xếp đúng hai document về hoàn tiền lên đầu. Document rỗng được 0 điểm và không gọi upstream. `return_documents` và `top_n` hoạt động đúng.
- Usage log: rerank ghi 1 dòng chứa tổng token và tổng cost; mỗi request con có log riêng ở gateway Decision với `request_id` dạng `<id>_dN` và không có virtual key (chạy bằng quyền master), nên spend chỉ bị trừ một lần.
- Lưu ý: với document ngắn, batch rẻ hơn per_document khoảng 27%, vì query và instructions bị lặp lại ở mỗi request. Plan ghi "chi phí gần bằng" là chưa chính xác với document ngắn. Cần chạy bước 6 (eval) để chọn chế độ mặc định dựa trên số liệu.
