# MCP Code Mode + quyền virtual key ở /mcp

Thiết kế: `docs/plan-mcp-code-mode.md`. Cách dùng: `docs/mcp-codemode.md`.

- [x] 1. Chặn `/mcp` theo `allowed_mcp_servers` của virtual key
- [x] 2. Lõi sandbox QuickJS (`src/mcp/sandbox_js.rs`) và sinh TypeScript (`src/mcp/ts_types.rs`)
- [x] 3. `codemode__search`, `codemode__execute`, log cha/con (`src/mcp/code_mode.rs`)
- [x] 4. Config `mode`, `direct_tools`, giới hạn, `?codemode=`
- [x] 5. Web UI: tab Code mode, xem code trong log
- [x] 6. Test, clippy, fmt, tài liệu
- [ ] 7. Đo token trước/sau trên catalog thật
- [ ] 8. Thử với client MCP thật trên vài tác vụ
- [ ] 9. Build thử trên Windows và macOS (mới build trên Linux)

## Review

- Sandbox đổi từ chạy trong gateway sang tiến trình con: có hàm QuickJS không ngắt được, chỉ kill được.
- Lỗi tự tìm ra khi test: code bị ngắt giữa chừng từng bị coi là lỗi cú pháp và báo thành công. Đã sửa,
  có test `stopped_code_is_not_started_again`.
- Trước khi deploy: virtual key đang dùng `/mcp` với danh sách server rỗng sẽ mất quyền. Cấp server cho
  các key đó trước.
- 5 test web trượt trong `web/tests/select.test.tsx` đã trượt sẵn trước thay đổi này.
