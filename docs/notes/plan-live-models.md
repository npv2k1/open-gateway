# Plan: Gateway group `live` — hỗ trợ live model (Gemini 4 Live và các model realtime)

Ngày: 2026-12-06. Người yêu cầu: Nguyên.
Repo: /work/workspace/apps/open-gateway (backend Rust `src/`, web `web/`).

## Quy ước làm việc
- Làm trực tiếp trên working tree hiện tại (`feat/gateway-groups`, đang có thay đổi chưa commit của các task khác). Không tạo branch, không commit, không push; Nguyên sẽ review và commit.
- Lần này chỉ làm **Phase A và B**. Xong thì dừng lại, ghi kết quả vào mục "Kết quả" cuối file. Các phase sau chờ Nguyên trả lời "Câu hỏi cho Nguyên".
- Sau mỗi phase chạy `cargo test`, rồi `cd web && bunx tsc --noEmit && bun test tests && bun run build`. Không được để test đỏ khi sang phase sau.
- Chỉ verify tới unit test và integration test chạy với upstream giả. Gọi Gemini thật chỉ làm ở bước smoke test cuối, khi Nguyên yêu cầu.
- Không đụng port 18089 và bản prod `/work/workspace/prod`.
- Không lưu secret vào code/test. Không ghi audio, video hay transcript vào log realtime, usage log hoặc capture (trừ khi capture được bật rõ ràng, xem Phase F).

## Bối cảnh
### Live API của Gemini (theo docs AI Studio, đọc ngày 2026-12-06)
- **Model:**
  - `gemini-4-live`: input audio/video/image/text, output chỉ có audio (native audio), context 128K.
  - `gemini-4-live-translate`: dịch speech-to-speech.
  - `gemini-3.8-live` và `gemini-3.8-live-extended-thinking`: thế hệ trước, vẫn stable.
- **Endpoint:** WSS `generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent`. Nếu dùng ephemeral token thì gọi `...BidiGenerateContentConstrained`, chỉ có ở v1beta.
- **Protocol:**
  - Client gửi `setup` đầu tiên, phải chờ `setupComplete` mới gửi tiếp. Sau đó có thể gửi `clientContent`, `realtimeInput` (audio/video/text/activityStart/activityEnd/audioStreamEnd), `toolResponse`, và `contextUpdate` (chỉ có ở 4-live).
  - Server gửi `serverContent` (modelTurn, interrupted, turnComplete, input/outputTranscription…), `toolCall`, `toolCallCancellation`, `usageMetadata`, `goAway{timeLeft}`, `sessionResumptionUpdate{newHandle,resumable}`, `voiceActivity`.
- **Audio:**
  - Input là PCM16 LE 16 kHz (`audio/pcm;rate=16000`).
  - Output là PCM16 LE 24 kHz.
  - Video là JPEG, tối đa 1 FPS.
- **Giới hạn:**
  - Session chỉ audio tối đa 15 phút, audio + video tối đa 2 phút (khi không bật compression).
  - Mỗi connection sống khoảng 10 phút, server báo trước bằng `goAway`.
  - Bật `contextWindowCompression.slidingWindow` thì bỏ được giới hạn thời lượng session.
  - Resumption handle còn hiệu lực 2 giờ.
- **Ephemeral token:** tạo bằng `POST /v1beta/auth_tokens`, có các field `uses`, `expireTime` (mặc định 30 phút), `newSessionExpireTime` (mặc định 1 phút) và có thể khoá cấu hình setup. Client truyền token qua `access_token=` hoặc header `Authorization: Token <name>`.
- **Usage:** `usageMetadata` có tổng token, kèm `promptTokensDetails` và `responseTokensDetails` tách theo modality (TEXT/AUDIO/VIDEO).

### Hiện trạng repo
- `src/tasks/realtime.rs` đã có bridge Gemini Live, **nhưng chỉ cho STT**. Bridge này gửi `setup` cố định, chỉ đọc `inputTranscription`, và mount ở `/v1/tasks/:id/stream` và `/v1/audio/stream`. Có thể tái dùng `build_gemini_live_ws_url`, khung `try_native_bridge` (connect, setup, chờ `setupComplete`) và phần auth WS qua `?token=` / `?api_key=` (`build_effective_headers`).
- Đã có sẵn axum `ws` và `tokio-tungstenite`, không cần thêm dependency.
- `GatewayKind` (`src/config/gateways.rs`) chưa có kind `live`.

## Quyết định đề xuất (Nguyên duyệt trước khi code)
1. **Thêm kind `live`.** Group mặc định là `live`, path `/live/v1`, hiện sẵn trong UI giống các group mặc định khác. Live là session hai chiều, có state, tính tiền theo modality, nên không nhét vào group `llm` (vốn là request/response).
2. **Ingress P0 là passthrough protocol Gemini Live native**, tại WS `/live/v1/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent`, và alias ngắn `/live/v1/realtime`. Mục tiêu là SDK `google-genai` chỉ cần đổi `base_url` sang gateway là chạy. Gateway chỉ can thiệp vào:
   - `setup.model`: map tên combo sang `models/<upstream model>`.
   - Auth: thay key của client bằng key upstream.
   - Các message điều khiển session (Phase C).
   Mọi message khác chuyển nguyên vẹn hai chiều, không parse audio.
3. **Ingress OpenAI Realtime-compatible là P2** (`/live/v1/realtime?model=` theo event OpenAI Realtime). Có thể dịch sang Gemini Live, hoặc dùng upstream OpenAI `gpt-realtime` nếu thêm provider format `openai_realtime`. Chỉ làm khi Nguyên chốt cần.
4. **Combo:**
   - Failover chỉ thực hiện **lúc connect**, tức trước khi có `setupComplete`. Upstream lỗi, setup bị từ chối hoặc key hết quota thì thử target hoặc key tiếp theo, giống priority strategy hiện tại.
   - Khi session đã chạy thì không đổi provider giữa chừng, vì sẽ mất ngữ cảnh.
   - Mỗi target có thêm field `max_concurrent_sessions` (tuỳ chọn). Key và target đang hết slot thì bị bỏ qua lúc chọn.
5. **Session dài:**
   - Gateway tự bật `sessionResumption` và lưu `newHandle`.
   - Khi nhận `goAway`, hoặc upstream đóng connection bất thường, gateway **tự nối lại** upstream bằng handle, dùng cùng provider và cùng key. Socket phía client giữ nguyên.
   - Trong lúc nối lại, audio client gửi lên được đệm tối đa khoảng 2 giây. Quá thời gian đó thì gửi `goAway` cho client và đóng.
   - Client có thể tắt cơ chế này bằng `?transparent_resume=false`.
   - Nếu client không tự gửi `contextWindowCompression`, gateway tự bật sliding window theo cấu hình của target.
6. **Auth cho browser:** gateway cấp **ephemeral token của chính gateway** qua `POST /live/v1/auth_tokens`, gọi bằng virtual key hoặc master token.
   - Token có `uses`, `expire_time`, `new_session_expire_time` và có thể khoá theo combo, voice, tools.
   - Token chỉ lưu dạng hash trong SQLite. Client kết nối bằng `?access_token=`.
   - Không bao giờ đưa key upstream xuống client.
   - Token và key trên URL phải được che trong mọi log.
7. **Usage và cost:**
   - Cộng dồn `usageMetadata` theo session. Mỗi session ghi **một** usage log khi kết thúc, gồm: `gateway=live`, combo, provider, key label, thời lượng, số lần resume, token in/out theo modality, cost.
   - Mỗi target thêm giá theo modality: `audio_input_cost_per_million`, `audio_output_cost_per_million`, `video_input_cost_per_million`. Field `input/output_cost_per_million` hiện có dùng cho text.
   - `UsageInfo` có thể cần thêm field theo modality, kèm migration SQLite.
8. **Không đụng STT task cũ.** `gemini_live_stt` vẫn ở group `stt`. Phase G chỉ refactor để STT dùng chung module upstream connector mới.

## Phase A: config và kind `live`
- `GatewayKind::Live` (`as_str = "live"`).
  - Format provider hợp lệ: `gemini` (P0), `vertex` (sau này), `openai_realtime` (P2).
  - `base_url` mặc định là `https://generativelanguage.googleapis.com`, quy về `wss://` bằng `build_gemini_live_ws_url`.
- Target live thêm các field: `max_concurrent_sessions`, giá theo modality, `default_voice`, `context_compression` (`auto` | `off`), `transparent_resume` (mặc định true).
- `init` và migration: thêm group `live` mặc định gồm provider `gemini` (dùng `api_key_pool` của gemini nếu đã có) và combo `gemini-live` có 2 target: `gemini-4-live` (priority 1), `gemini-3.8-live` (priority 2).
- Validate: combo live chỉ trỏ provider thuộc group live; strategy `auto` không dùng được cho kind live.
- Catalog (`src/llm/catalog.rs`): thêm các live model kèm modality, để UI gợi ý model khi điền target.
- Test: parse, validate, migration với fixture prod (đã bỏ secret).

## Phase B: WS proxy passthrough (P0)
- Thêm module mới `src/live/` gồm:
  - `upstream.rs`: connector Gemini Live, build URL, connect.
  - `session.rs`: state machine của session.
  - `routes.rs`.
- Mount 2 route `GET {path}/ws/...BidiGenerateContent` và `GET {path}/realtime` cho mỗi group kind live. Alias `/v1/live` dispatch sang group live mặc định.
- Auth: thứ tự ưu tiên là header `Authorization`, `x-goog-api-key`, `?key=` / `?token=` / `?access_token=`. Tái dùng `build_effective_headers`. Kiểm tra virtual key và `allowed_gateways`.
- Luồng một session:
  1. Upgrade WS. Đọc **message đầu tiên** của client, bắt buộc phải là `setup`, timeout 10 giây.
  2. Resolve `setup.model` thành combo (hoặc alias). Model không có prefix `models/` cũng chấp nhận.
  3. Chọn target và key. Connect upstream, gửi `setup` đã thay `model` và bơm thêm các default (resumption, compression), rồi chờ `setupComplete`. Lỗi thì thử target hoặc key tiếp theo. Hết lựa chọn thì gửi cho client một message lỗi theo đúng close code và reason của Gemini, rồi đóng.
  4. Gửi `setupComplete` cho client. Từ đây chạy 2 task pump hai chiều (`tokio::select!`), chuyển nguyên frame text/binary.
  5. Server tap là bước chỉ đọc, không sửa nội dung: lấy `usageMetadata`, `sessionResumptionUpdate`, `goAway`, và đếm `toolCall` để làm metric.
- Backpressure: dùng channel có giới hạn. Client chậm quá ngưỡng thì đóng session với close code 1013 và ghi lý do.
- Giới hạn: số session đồng thời tối đa trên mỗi virtual key và trên toàn gateway (config `live.max_sessions`); idle timeout; giới hạn kích thước frame.
- Integration test: dựng mock Gemini Live WS server (tokio-tungstenite) để kiểm tra:
  - setup và rewrite model.
  - Passthrough audio.
  - Failover khi target 1 từ chối setup.
  - Auth sai bị từ chối.
  - Client đóng thì upstream cũng đóng, và ngược lại.

## Phase C: session dài (resume trong suốt, compression)
- Lưu `newHandle` mới nhất khi `resumable=true`.
- Khi upstream gửi `goAway` hoặc đóng với close code có thể phục hồi: connect lại cùng provider và key với `setup.sessionResumption.handle`, chờ `setupComplete`, rồi tiếp tục pump.
  - **Không** chuyển `setupComplete` thứ hai cho client.
  - Vẫn chuyển `goAway` cho client nếu client tắt transparent resume.
- Đệm audio client trong lúc resume, theo ngưỡng thời gian và byte. Quá ngưỡng thì báo lỗi rồi đóng.
- Nếu `setup` của client chưa có `contextWindowCompression` thì bơm thêm, tuỳ theo config target.
- Test với mock: server gửi `goAway`, kiểm tra client không bị ngắt và handle được dùng lại; resume thất bại thì client nhận lỗi rõ ràng.

## Phase D: ephemeral token của gateway
- `POST {path}/auth_tokens` nhận `{ uses, expire_time, new_session_expire_time, combo?, constraints? }` và trả `{ name, expire_time }`.
- Lưu bảng SQLite `live_tokens(hash, virtual_key_id, combo, constraints_json, uses_left, expire_at, new_session_expire_at, created_at)`.
- Khi connect bằng `access_token`: kiểm tra hash, hạn dùng, `uses_left`, constraint (combo, các field setup bị khoá, voice, tools). Resume trong suốt không bị tính thêm lượt dùng. Cost được tính vào virtual key đã tạo token.
- Che `access_token`, `key` và `token` trong access log, live logs và capture.
- Test: hết hạn, hết lượt, vi phạm constraint, cost tính đúng virtual key.

## Phase E: usage, cost, observability
- Cộng dồn usage theo session. Mỗi session ghi **1** dòng usage log, có thêm các cột `session_id`, `duration_ms`, `resume_count`, `close_reason`, token theo modality (cần migration SQLite).
- Cost tính theo giá modality của target. Field nào thiếu giá thì cost bằng 0 và log warning một lần.
- Live logs SSE thêm các event `live_session_started`, `live_session_resumed` và `live_session_ended`, kèm thời lượng, token, cost, lý do đóng. Không có nội dung audio hay text.
- Metrics Prometheus: `live_sessions_active`, `live_session_duration_seconds`, `live_resume_total`, `live_setup_failures_total{reason}`.
- Combo SLO: tính tỉ lệ setup thành công và tỉ lệ session bị rớt (đóng không phải do client).

## Phase F: UI
- Group `live` hiện sẵn trong sidebar GATEWAYS, icon riêng.
- Tab `providers` và `combos`: thêm field giá theo modality, `max_concurrent_sessions`, voice mặc định, toggle compression và transparent resume.
- Tab `overview`:
  - Base URL WS.
  - Snippet SDK `google-genai`, dùng `http_options.base_url` trỏ về gateway.
  - Snippet browser: gọi `auth_tokens` rồi mở WS.
  - Số session đang mở.
- Tab `playground`:
  - Nút mic: dùng `getUserMedia` và AudioWorklet resample xuống PCM16 16 kHz, gửi `realtimeInput.audio`.
  - Phát audio 24 kHz trả về, xử lý `interrupted` bằng cách xoá hàng đợi phát.
  - Ô text input, chọn combo, chọn voice.
  - Hiện transcript in/out nếu bật transcription.
  - Panel event thô có thể thu gọn.
  - Đồng hồ thời lượng và token/cost tạm tính.
  - Playground lấy ephemeral token qua admin API, không dùng master token trên URL.
- Tab `logs`: lọc sẵn session của group live.
- Capture (nếu bật cho group live): chỉ lưu metadata và transcript, mặc định tắt audio. Muốn lưu audio phải bật flag riêng.

## Phase G: dọn dẹp, P2
- Refactor `src/tasks/realtime.rs`, phần `gemini_live_stt`, sang dùng connector `src/live/upstream.rs`. Hành vi không đổi; test STT hiện có vẫn phải pass.
- (P2, chờ Nguyên chốt) Ingress OpenAI Realtime, kèm provider `openai_realtime` hoặc lớp dịch sang Gemini.
- (P2) Provider Vertex AI Live.
- (P2) `gemini-4-live-translate`: thêm preset combo và UI chọn cặp ngôn ngữ, khi docs nêu rõ field setup.

## Rủi ro và lưu ý
- **Docs chưa đầy đủ:** chưa có URL đầy đủ cho `BidiGenerateContentConstrained`, chưa có hướng dẫn auth `?key=` trên WS, chưa có field setup cho chế độ translate. Code hiện có (`build_gemini_live_ws_url`) đang dùng `?key=` và chạy được cho STT; giữ nguyên cách này, và verify khi smoke test.
- **Resume đổi key (lưu ý Phase B):** resumption handle có thể gắn với project hoặc key. Ở Phase B passthrough, nếu client tự gửi `setup.sessionResumption.handle` khi reconnect, cơ chế cân bằng tải có thể chọn key/target khác khiến Gemini từ chối hoặc bỏ qua handle. Phase C sẽ bind handle theo đúng `target`/`key` cũ; nếu key đó bị rate limit giữa chừng thì không resume được.
- **Proxy làm tăng latency:** pump phải chuyển nguyên frame, không deserialize frame audio. Chỉ parse JSON frame text phía server để tap. Cần đo p50/p95 độ trễ thêm trong test.
- **Chi phí:** session audio và video tốn token rất nhanh. Bắt buộc có giới hạn session, giới hạn đồng thời và budget theo virtual key (dùng spend limit đã có).
- **Bảo mật:** WS không gửi header được từ browser, nên token phải nằm trên URL. Đó là lý do cần ephemeral token ngắn hạn (Phase D) và che token trong mọi log.

## Thứ tự và ước lượng
A (nhỏ) → B (lớn, lõi) → C (vừa) → D (vừa) → E (vừa) → F (lớn) → G.
Mốc dùng được đầu tiên: xong A và B. SDK `google-genai` kết nối được qua gateway, dùng combo và failover lúc connect.

## Câu hỏi cho Nguyên
1. Có cần ingress OpenAI Realtime-compatible (P2) không, hay chỉ cần protocol Gemini native?
2. Có cần provider live khác ngoài Gemini Developer API không (Vertex, OpenAI `gpt-realtime`)?
3. Capture có được lưu transcript của session live không? Mặc định trong plan: chỉ lưu metadata.

## Kết quả
Đã hoàn thành **Phase A và Phase B** (dừng lại theo đúng yêu cầu; chưa làm Phase C–G, không commit, không deploy, không đụng prod và port 18089):

### Phase A: Config và kind `live`
- **`src/config/gateways.rs` & `src/config/mod.rs`:**
  - Thêm `GatewayKind::Live` (`as_str = "live"`, `default_ingress = ["gemini_live"]`, format hợp lệ: `gemini`).
  - Thêm `LiveContextCompression` (`auto` | `off`), `LiveGatewayConfig` (`[live]`: `max_sessions = 64`, `max_sessions_per_key = 16`, `setup_timeout_seconds = 10`, `idle_timeout_seconds = 300`, `max_frame_bytes = 4 MiB`, `queue_capacity = 128`).
  - Thêm các field tuỳ chọn trên `GatewayTargetConfig`: `max_concurrent_sessions`, `audio_input_cost_per_million`, `audio_output_cost_per_million`, `video_input_cost_per_million`, `default_voice`, `context_compression`, `transparent_resume`.
  - Validate không cho phép `auto` strategy trên `live`, kiểm tra format provider hợp lệ trong group, `max_concurrent_sessions >= 1`, và chi phí theo modality không âm/hữu hạn.
- **`src/cli.rs` & `src/config/migration.rs`:**
  - `init` và `normalize_gateways` tự tạo group `[gateways.live]` (`/live/v1`) kèm provider `gemini` (tái sử dụng `api_key_pool`/key Gemini nếu có) và combo `gemini-live` (`gemini-4-live` priority 1 → `gemini-3.8-live` priority 2).
- **`src/llm/catalog.rs`:**
  - Thêm 4 live model (`model_type = "live"`, 128K context): `gemini-4-live`, `gemini-4-live-translate`, `gemini-3.8-live`, `gemini-3.8-live-extended-thinking`.

### Phase B: WebSocket proxy passthrough
- **`src/live/` (`mod.rs`, `upstream.rs`, `session.rs`, `routes.rs`) & `src/lib.rs`:**
  - `LiveSessionTracker` kiểm soát số session đồng thời toàn gateway (`max_sessions`), theo virtual key (`max_sessions_per_key`) và theo target (`max_concurrent_sessions`).
  - `upstream.rs`: dựng URL Gemini Live WSS (`build_gemini_live_ws_url`), rewrite `setup.model` sang `models/<upstream>`, bơm mặc định `sessionResumption` / `contextWindowCompression` / `default_voice`, kết nối qua `tokio_tungstenite` và chờ `setupComplete`.
  - `session.rs`: đọc message `setup` đầu tiên (timeout `setup_timeout_seconds`), resolve combo/alias & check `allowed_models`, failover target/key ở bước connect trước `setupComplete`, chuyển tiếp `setupComplete` và bơm khung text/binary hai chiều nguyên vẹn qua channel hữu hạn (đóng `1013` nếu client chậm), kèm `tap_server_text` chỉ đọc metadata (`usageMetadata`, `sessionResumptionUpdate`, `goAway`, `toolCall`) và không log audio/video/transcript.
  - `routes.rs` & `src/gateways/mod.rs`: mount `GET {prefix}/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent`, `GET {prefix}/realtime`, và alias `GET /v1/live`; xác thực theo thứ tự `Authorization` > `x-goog-api-key` > `?key=` > `?token=` > `?access_token=`, kiểm tra `allowed_gateways`, và trả HTTP 429 khi vượt ngưỡng đồng thời.
- **Tests (`tests/live_gateway_integration.rs`):**
  - Phase A: parse/validate config & target fields, reject format/auto/cost sai, kiểm tra `init`, migration `prod_sanitized.toml`, và catalog.
  - Phase B: test trên TCP server + mock WS server cho setup & rewrite model, passthrough binary/text + tap `usageMetadata`, failover khi target 1 từ chối setup, từ chối auth 401/403, lan truyền close hai chiều, đủ 3 route WS, và giới hạn `max_sessions` trả HTTP 429 rồi nhả slot khi đóng.

### Kết quả verify (Phase A + B)
- `cargo test`: toàn bộ suite pass, 0 failed (123 unit tests + 66 integration tests across 16 suites, trong đó `live_gateway_integration` 2 passed, 0 failed).
- `cd web && bun test`: 48 passed, 0 failed across 5 files (193 expect() calls).
- `cd web && bun ./node_modules/typescript/bin/tsc --noEmit`: exit 0.
- `cd web && bun ./node_modules/vite/bin/vite.js build`: exit 0 (`dist/` built).
- Smoke test gọi Gemini Live thật: chưa chạy (dừng ở mock integration test theo quy ước Phase A+B).

## Review Phase A+B (Claude, 2026-12-06)
**Kết quả kiểm tra:**
- `cargo test`: pass toàn bộ (123 unit test, cùng tất cả integration suite). `bun test`: 48 pass. `tsc`: OK.
- Smoke test thật trên bản dev chạy riêng (port 18190), dùng bản copy config prod và thêm group live vào:
  - `ws://…/live/v1/realtime?token=…` với `setup.model="gemini-live"`: nhận `setupComplete` và `sessionResumptionUpdate`, khoảng 119 KB audio, transcript "Hello, it is wonderful to meet you today!", `usageMetadata`, rồi `turnComplete`.
  - Đường dẫn SDK `/live/v1/ws/…BidiGenerateContent?key=…` với `models/gemini-live` cũng chạy được.
  - Token sai thì bị từ chối ngay lúc upgrade.
  - Log không chứa key upstream.

**Cần sửa trước khi deploy:**
1. **[quan trọng] Group live không xuất hiện trên config đang dùng schema `gateways` (prod).** Code chỉ tạo `[gateways.live]` khi migrate từ config `[llm]` cũ. Cần đảm bảo group mặc định `live` luôn có (hoặc được tạo khi load hoặc init), giống yêu cầu "group mặc định phải hiện sẵn".
2. **[quan trọng] UI chưa biết kind `live`.** `web/src/types.ts` (`GatewayKind`) và `web/src/lib/gatewayMeta.ts` (`ALL_GATEWAY_KINDS`, icon, label, format provider hợp lệ) chưa có `live`. Cần thêm tối thiểu: sidebar hiện group live; tab providers và combos sửa được các field live (`max_concurrent_sessions`, `default_voice`, `context_compression`, `transparent_resume`); tab overview có URL WS. Phải kiểm tra lưu config từ UI **không làm mất** các field live của target (round-trip qua `normalizeTargetForKind`). Playground live vẫn để Phase F.
3. **[quan trọng] Session live không ghi usage log và không trừ spend của virtual key.** `tap_stats` đã thu thập nhưng không được dùng, nên virtual key có budget vẫn dùng live không giới hạn, và không có log nào cho biết model nào đã phục vụ. Tối thiểu trước khi bật trên prod: khi session kết thúc thì ghi 1 dòng usage log (gateway, combo, provider, model, key label, thời lượng, token in/out/total, close reason) và cộng spend như request thường (kéo phần lõi của Phase E lên làm sớm).
4. **[nhỏ] Client đóng session bằng 1000 thì nhận về 1006.** Khi nhận `Close` từ client, gateway gửi Close lên upstream rồi `break`, nhưng không gửi lại Close frame cho client. Cần echo Close frame (cùng code) về client trước khi kết thúc. Thêm assert close code trong integration test.
5. **[nhỏ] `build_gemini_live_ws_url` bị trùng** giữa `src/live/upstream.rs` và `src/tasks/realtime.rs`. Cho `tasks/realtime.rs` gọi bản trong `live/upstream.rs` (một phần của Phase G, làm luôn được vì rất nhỏ).
6. **[nhỏ] Client gửi `setup.sessionResumption.handle`** có thể bị gateway chọn sang key hoặc target khác, khiến resume thất bại. Hiện chỉ cần ghi chú trong docs; Phase C sẽ xử lý bằng cách gắn handle với key.

## Kết quả fix review Phase A+B
Đã xử lý toàn bộ 6 mục review từ Claude (không commit, không deploy, không đụng prod/18089):

1. **Group `live` mặc định trên config đang dùng schema `[gateways.*]` (`src/config/migration.rs`, `src/live/upstream.rs`):**
   - Tách logic tạo `[gateways.live]` thành helper `ensure_default_live_gateway` và gọi luôn cả khi `!self.gateways.is_empty()` trong `normalize_gateways` (chỉ chèn khi chưa có group nào mang `kind = "live"`, chưa có key `"live"`, và đường dẫn `/live/v1` chưa bị group khác chiếm).
   - Helper tìm và tái sử dụng provider `gemini` (`api_key_pool`, `oauth_pool`, `api_key`, `api_keys`) từ `[gateways.*]` hiện có (ưu tiên `llm` → `decision` → các group khác), chuẩn hoá `base_url` thành `https://generativelanguage.googleapis.com`; đồng thời `build_gemini_live_ws_url` bóc hậu tố `/v1beta` hoặc `/v1` trước khi nối đường dẫn `BidiGenerateContent`.
   - Test: thêm `gateways_schema_without_live_auto_creates_live_and_reuses_gemini_pool` (`tests/live_gateway_integration.rs`) và cập nhật assertion đếm group ở `tests/gateway_groups_integration.rs`.
2. **Hỗ trợ tối thiểu kind `live` trên UI (`web/src/types.ts`, `web/src/lib/gatewayMeta.ts`, `web/src/pages/GatewayGroupPage.tsx`, `web/src/pages/PlaygroundPage.tsx`, `web/tests/gatewayUsability.test.ts`):**
   - Thêm `'live'` vào `GatewayKind`, `ALL_GATEWAY_KINDS`, `GATEWAY_KIND_META` (icon `Radio`, label `Live Realtime (WebSocket)`, validFormats `['gemini']`, endpoints WS), `isCatalogModelForKind`, `filterCatalogForKind`, `defaultVirtualGroup`, `aliasPlaceholderForKind`, `resolvePlaygroundEndpoint`.
   - Tab **Overview**: hiển thị URL WebSocket (`ws://` / `wss://` + `/realtime` và `/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent`) kèm snippet `wscat`.
   - Tab **Combos**: hiển thị và lưu đủ các field live của target (`max_concurrent_sessions`, `default_voice`, `context_compression`, `transparent_resume`, `audio_input_cost_per_million`, `audio_output_cost_per_million`, `video_input_cost_per_million`); `normalizeTargetForKind` giữ nguyên toàn bộ field live khi lưu (có unit test round-trip trong `gatewayUsability.test.ts`).
   - Tab **Playground**: hiển thị placeholder rõ ràng với endpoint WS cho kind `live` (Interactive Live Playground giữ cho Phase F).
3. **Ghi usage log, tính chi phí, trừ spend & chặn budget cho session live (`src/live/session.rs`, `src/llm/mod.rs`):**
   - Giữ `UpstreamQuotaCharge` khi `admit_upstream` thành công và truyền xuống `LlmRouter::record_live_session_usage` khi kết thúc session (kể cả timeout, frame quá cỡ, backpressure, upstream close hay client close).
   - `tap_server_text` đọc thêm `promptTokensDetails` / `responseTokensDetails` theo modality (`AUDIO`, `VIDEO`, `TEXT`) để `estimate_live_session_cost_usd` tính chi phí theo giá modality (hoặc fallback về `input/output_cost_per_million`).
   - Ghi 1 bản ghi vào `usage_logs` (`gateway`, `ingress_format = "live"`, combo, provider, model, key label, token in/out/total, `cost_usd`, `latency_ms` thời lượng session, `ttft_ms` thời gian setup, `status_code` & `error_message` lý do đóng), cộng `spend_usd` virtual key, settle quota key upstream; kết nối WS sau đó sẽ bị `authenticate` từ chối `429` trước khi upgrade nếu vượt `max_budget_usd`.
   - Test: thêm `live_session_writes_usage_log_deducts_spend_and_enforces_budget` (`tests/live_gateway_integration.rs`) và unit test `calculates_modality_and_fallback_live_session_costs` (`src/live/session.rs`).
4. **Echo Close frame đúng close code khi client đóng (`src/live/session.rs`):**
   - Trong `writer_task`, khi gửi khung `AxumWsMsg::Close` mà `cl_tx.send(...)` báo lỗi (do `tungstenite` bên dưới đã tự đẩy khung Close phản hồi vào hàng đợi khi `cl_rx` đọc Close từ client), vẫn gọi `cl_tx.flush().await` trước khi thoát; đồng thời đóng gọn ở nhánh pre-setup close. Client nhận lại đúng `Close(1000)` thay vì `1006 ResetWithoutClosingHandshake` (đã assert trong `phase_b_live_ws_passthrough_failover_auth_close_and_limits`).
5. **Gộp `build_gemini_live_ws_url` (`src/tasks/realtime.rs`):**
   - Xoá hàm trùng trong `src/tasks/realtime.rs`, thay bằng `pub use crate::live::upstream::build_gemini_live_ws_url;`.
6. **Ghi chú `setup.sessionResumption.handle` (`docs/notes/plan-live-models.md`):**
   - Đã cập nhật lưu ý ở mục "Rủi ro và lưu ý" về việc ở Phase B, client tự gửi `sessionResumption.handle` khi reconnect có thể trúng key/target khác; Phase C sẽ bind handle theo key.

### Kết quả verify (Fix review)
- `cargo test`: **125 unit tests + 69 integration tests** across 16 suites (`live_gateway_integration` 4/4, `cloudflare_clef_integration` 3/3, `gateway_groups_integration` 2/2, `gateway_migration` 8/8, ...), **0 failed**.
- `cd web && bun test`: **49 passed, 0 failed** across 5 files (198 expect() calls).
- `cd web && bun ./node_modules/typescript/bin/tsc --noEmit`: exit 0.
- `cd web && bun ./node_modules/vite/bin/vite.js build`: exit 0 (`dist/` built).
