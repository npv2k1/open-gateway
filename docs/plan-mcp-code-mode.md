# Plan khảo sát: MCP Code Mode thật (kiểu Cloudflare)

Ngày 26/12/2026. Trạng thái: đã triển khai, hướng dẫn dùng ở
[mcp-codemode.md](mcp-codemode.md).

Khác với plan:

- JS chạy trong tiến trình con, không chạy trong tiến trình gateway. Khi làm mới thấy vài hàm có
  sẵn của QuickJS (`[].join.call({ length: 2 ** 53 - 1 })`, `reverse`, `concat`, `unshift`,
  `copyWithin`) lặp mà không kiểm tra ngắt. Giới hạn CPU không dừng được chúng, chỉ kill được.
- Mặc định chỉ master token được chạy code. Bật cho virtual key bằng `allow_non_master = true`.

**Kết luận:** làm được, chạy ngay trong binary Rust, không cần thêm dịch vụ ngoài. Client chỉ thấy 2 tool `codemode__search` và `codemode__execute`. Agent viết một đoạn JavaScript gọi nhiều MCP tool, code chạy trong QuickJS nhúng qua crate `rquickjs`. Phải vá lỗ hổng quyền ở mục 3 trước.

## 1. Cloudflare làm thế nào

| Phần | Cách làm | Mình theo? |
|---|---|---|
| Tool hiện ra | Portal thay toàn bộ tool bằng `portal_codemode_search` và `portal_codemode_execute` | Có |
| Đầu vào | `{ code }`, một async arrow function JavaScript | Có, cho `execute` |
| Gọi tool | `await codemode.<tool>(args)`, hỗ trợ `Promise.all` | Có |
| Kết quả tool | Lỗi MCP thành exception; ưu tiên `structuredContent`; text được parse JSON nếu được | Có |
| Cô lập | Mỗi lần chạy một V8 isolate mới, không file, không env, `fetch` bị chặn | Có, bằng QuickJS thay V8 |
| Secret | Nằm ở host, không vào sandbox | Có, gateway vốn đang giữ key |
| Bật/tắt | `off`, `opt_in`, `default_on`, `enforced`; client dùng `?codemode=search_and_execute` hoặc `?codemode=off` | Có, giữ nguyên tên |
| Giới hạn output | SDK `openApiMcpServer` cắt ở khoảng 6.000 token | Có |
| Duyệt tool nguy hiểm | Runtime durable dừng ở tool có `requiresApproval` rồi replay | Không ở v1, xem mục 5 |

Số Cloudflare công bố: hơn 2.500 endpoint tốn khoảng 1,17 triệu token nếu mỗi endpoint là một tool, còn khoảng 1.000 token với Code Mode. Đây là API của họ, không phải số của gateway này.

Lợi ích có hai phần:
1. **Bớt schema trong context.** Lợi nhiều với client nạp hết tool lúc đầu, ít hơn với client đã tự hoãn nạp tool.
2. **Bớt kết quả trung gian.** Code tự lọc và ghép, model chỉ nhận kết quả cuối. Client nào cũng có lợi.

## 2. Gateway đang có gì

| Có sẵn | Ở đâu | Dùng lại |
|---|---|---|
| Workflow khai báo theo step, runner `codemode__run` | `src/mcp/codemode.rs` | Giữ nguyên. DSL không có vòng lặp/rẽ nhánh tuỳ ý và chạy tuần tự |
| Gọi tool có combo, allow/deny, xoay key, log | `McpGateway::call_tool_ctx` | Mọi lời gọi từ sandbox đi qua đây |
| Log cha/con `parent_id`, `max_calls` | `McpCallContext::workflow_step`, `[mcp.codemode]` | Dùng lại, thêm `source = "codemode"` |
| Tách JSON, text, lỗi từ kết quả MCP | `extract_json`, `extract_text`, `result_is_error` | Dùng lại |
| Sandbox E2B | `src/sandbox` | Không hợp, xem mục 4 |

Phần còn thiếu:
- `AggregatedToolInfo` bỏ mất `outputSchema` và `annotations`, nên chưa sinh được kiểu trả về và chưa biết tool nào chỉ đọc.
- `aggregated_tools_snapshot` gọi lại mọi upstream ở mỗi lần list và bỏ qua `nextCursor`. `search` cần cache; `chat_tools` đã có sẵn cache 60 giây và phân trang để dùng chung.

## 3. Phải vá trước: `/mcp` không kiểm tra quyền của virtual key

`allowed_mcp_servers` chỉ được kiểm tra trong `src/llm/mcp_tool_loop.rs`. Endpoint `/mcp` (`mcp_rpc_handler`) xác thực key nhưng chỉ dùng nó cho capture và log.

Đã tái hiện ngày 26/12/2026 với bản build từ `8ca9483` và một MCP server giả: virtual key có `allowed_mcp_servers: []` gọi `tools/list` thấy tool và gọi `tools/call` chạy được, cả hai đều HTTP 200. Tài liệu `review-mcp-tools.md` ghi danh sách rỗng nghĩa là từ chối.

Code Mode làm hậu quả nặng hơn, vì một request có thể gọi hàng chục tool.

**Cách vá:** đưa danh sách server của key vào `McpCallContext`, để `allows_server` và `allows_tool` cùng chặn. Một chỗ sửa bao được tools, resources, prompts, workflow và Code Mode.

**Ảnh hưởng:** key cũ đang dùng `/mcp` với danh sách rỗng sẽ mất quyền. Cần rà các key đó và cấp server trước khi deploy.

## 4. Chọn chỗ chạy code

| Phương án | Ưu | Nhược |
|---|---|---|
| **A. `rquickjs` nhúng (đề xuất)** | Khởi tạo 0,13 ms, thêm khoảng 1,4 MB, có giới hạn RAM và ngắt được | C chạy cùng process với gateway; lỗi bộ nhớ của QuickJS là rủi ro thật |
| B. A nhưng trong process con | Lỗi engine không chạm key trong RAM | Thêm IPC và quản lý process |
| C. `deno_core` (V8) | Engine giống Cloudflare nhất | Dependency và build nặng hơn nhiều (chưa đo) |
| D. E2B có sẵn | Cô lập mạnh nhất | Cần key và mạng ngoài, lệnh tối đa 20 giây, phải mở đường gọi ngược về gateway |

Chọn A, đặt sau một hàm `execute(code, host) -> ExecOutcome` để đổi sang B mà không sửa phần còn lại. **Nếu để key của người lạ gọi `execute` thì nên làm B luôn.**

### Kết quả probe `rquickjs 0.15.0` (bản release, Linux x86_64, giới hạn 1 giây và 32 MB)

| Thử | Kết quả |
|---|---|
| 10 tool song song, mỗi tool 50 ms | 52 ms |
| `while(true)`, kể cả bọc `try/catch` | Bị ngắt ở 1.000 ms |
| Regex bùng nổ `(a+)+` | Bị ngắt ở 1.000 ms |
| Vòng lặp microtask `await null` | Bị ngắt, trả `JobError` |
| Promise không bao giờ xong | Không tự ngắt, timeout phía host chặn ở 1.200 ms |
| Ăn hết RAM | `out of memory`, gateway không chết |
| Đệ quy vô hạn | `Maximum call stack size exceeded` |
| `fetch`, `process`, `require`, `setTimeout`, `console` | Đều `undefined` |
| `import('fs')` | Bị từ chối |
| Cú pháp TypeScript | Lỗi cú pháp |
| 200 lần chạy đồng thời | 200/200 xong trong 64 ms |

Rút ra khi code thật:
- Cần cả ngắt trong engine lẫn timeout phía host.
- Vòng lặp bận chiếm một thread của tokio, nên phải chạy ngoài worker chính và giới hạn số lần chạy đồng thời.
- Có trường hợp hết RAM chỉ trả exception `null`; phải đổi thành thông báo rõ ràng.
- Phải tự thêm `console.log`, và mô tả tool phải nói rõ "JavaScript, không TypeScript".
- Crate có sẵn binding cho 3 target của `release.yml`, nhưng mới build thử trên Linux.

## 5. Thiết kế

### Client thấy gì

`codemode__search` nhận `{ query, server?, limit? }`, trả khai báo TypeScript của các tool khớp:

```ts
/** Search issues */
gh__search(args: { q: string; limit?: number }): Promise<{ items: { number: number }[] }>
```

Đây là điểm khác Cloudflare: portal của họ bắt model viết JavaScript để tìm. Tìm theo từ khoá thì model nhỏ cũng dùng được và dễ test hơn.

`codemode__execute` nhận `{ code }`:

```js
async () => {
  const { items } = await codemode.gh__search({ q: "is:open label:bug" });
  const full = await Promise.all(items.slice(0, 10).map(i => codemode.gh__get_issue({ number: i.number })));
  return full.filter(i => i.comments > 5).map(({ number, title }) => ({ number, title }));
}
```

Trả `{ result, logs, calls }`. Khi lỗi trả `isError: true` kèm danh sách tool **đã chạy xong**, để agent không gọi lại lệnh ghi.

### Config

```toml
[mcp.codemode]
mode = "opt_in"              # off | opt_in | default_on | enforced; mặc định off
direct_tools = ["*__delete_*"]  # vẫn hiện trực tiếp, sandbox không gọi được
timeout_seconds = 60         # tổng, tính cả thời gian chờ tool
cpu_ms = 1000                # chỉ tính lúc JavaScript chạy
memory_mb = 32
max_concurrent_calls = 8
max_output_chars = 24000
max_calls = 50               # đã có
```

Client bật bằng URL: `/mcp?codemode=search_and_execute`. Dùng query thay vì header vì nhiều connector chỉ cho nhập URL. `x-mcp-combo` vẫn dùng chung được.

### Quy tắc

1. Bật Code Mode thì ẩn tool upstream; còn lại 2 tool codemode, workflow `wf__*` và các `direct_tools`.
2. Quyền kiểm tra ở host tại từng lời gọi, không dựa vào danh sách đã hiện.
3. Sandbox không gọi được workflow, runner hoặc chính nó.
4. Tên tool không hợp lệ trong JS vẫn gọi được qua `codemode["ten-tool"]`.
5. Log lưu code trong dòng cha, mỗi lời gọi tool một dòng con.

### Hạn chế cần biết

- **Mất hỏi duyệt theo từng tool.** Client chỉ hỏi một lần cho `execute`, sau đó code gọi tool nào cũng được. `direct_tools` giữ các tool ghi/xoá ở ngoài để client vẫn hỏi như cũ. Wildcard hiện chỉ hỗ trợ `*` ở cuối, nên `*__delete_*` cần mở rộng `pattern_matches`.
- **Không có rollback.** Code lỗi giữa chừng thì các lệnh ghi trước đó vẫn đã xảy ra.
- **Upstream đã có Code Mode riêng** thì nên lấy bản tắt Code Mode, hoặc đưa vào `direct_tools`.
- Thiếu `outputSchema` thì kiểu trả về là `unknown`; agent phải chạy thử một lần để xem dữ liệu.

## 6. Các bước

| # | Việc | Xong khi |
|---|---|---|
| 1 | Vá quyền virtual key ở `/mcp` | Test: key rỗng không list/gọi được; key có quyền chỉ thấy đúng server; master không đổi |
| 2 | Đo catalog thật: số tool, token của `tools/list`, tỉ lệ có `outputSchema` | Có bảng số trước/sau; tiết kiệm dưới 50% thì xem lại có nên làm tiếp |
| 3 | Lõi: `src/mcp/sandbox_js.rs`, sinh TypeScript từ JSON Schema, cache catalog, `search` và `execute` | Các ca ở mục 4 thành unit test; test tích hợp với MCP giả |
| 4 | `mode`, query param, `direct_tools`, log, cập nhật `docs/mcp-codemode.md` | Test đủ 4 mode; bản ghi cha/con đúng |
| 5 | Web UI: chọn mode, ô chạy thử code, xem code trong log | `bun test`, `tsc`, `vite build` qua |
| 6 | Thử với client thật trên 5 tác vụ, so với không dùng Code Mode | Bảng token, số lượt gọi, tỉ lệ đúng |

Chưa làm ở v1: dừng chờ duyệt rồi replay, lưu snippet thành tool, import OpenAPI, cú pháp TypeScript, Code Mode trong MCP tool loop của LLM gateway.

## 7. Cần chốt

1. **Ai được gọi `execute`?** Chỉ master và key nội bộ thì dùng A. Có key của người ngoài thì dùng B.
2. **Vá mục 3 riêng ngay, hay đi chung với Code Mode?** Đề xuất vá riêng ngay.

## Nguồn

- [Code Mode: give agents an entire API in 1,000 tokens](https://blog.cloudflare.com/code-mode-mcp/)
- [Code Mode](https://blog.cloudflare.com/code-mode/)
- [MCP server portals](https://developers.cloudflare.com/cloudflare-one/access-controls/ai-controls/mcp-portals/)
- [Code Mode: how it works](https://developers.cloudflare.com/agents/tools/codemode/how-it-works/)
- [Code Mode API reference](https://developers.cloudflare.com/agents/tools/codemode/api-reference/)
- [Build a Code Mode MCP server](https://developers.cloudflare.com/agents/model-context-protocol/guides/build-codemode-mcp-server/)
