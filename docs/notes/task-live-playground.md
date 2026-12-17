# Task: Interactive Live Playground (Phase F, phần Playground)

Ngày: 2026-12-06. Người yêu cầu: Nguyên. Người làm: codex (home vdaily).
Bối cảnh đầy đủ nằm trong `docs/notes/plan-live-models.md`. Backend WS passthrough (Phase A+B) đã xong và đang chạy trên prod.

## Quy ước
- **Chỉ làm trong worktree `/work/workspace/apps/open-gateway-live-playground`**, branch `feat/live-playground`. Không đụng `/work/workspace/apps/open-gateway`: agent khác đang sửa ở đó.
- Không commit, không push, không deploy. Không đụng prod (port 28080) và port 18089.
- Web: lần đầu chạy `cd web && bun install`. Verify bằng `bun test`, `bun ./node_modules/typescript/bin/tsc --noEmit`, `bun ./node_modules/vite/bin/vite.js build`. Nếu có sửa Rust thì thêm `cargo fmt --all`, `cargo clippy -- -D warnings`, `cargo test` (CI chặn cả fmt lẫn clippy).
- Xong thì ghi tóm tắt vào mục "Kết quả" cuối file này.

## Mục tiêu
Thay placeholder "Interactive browser audio/video Live Playground is scheduled for Phase F" (`web/src/pages/PlaygroundPage.tsx`, khối `if (groupKind === 'live')`, khoảng dòng 1129) bằng một playground thật để nói chuyện với live model ngay trong trình duyệt.

## Protocol (Gemini Live, đi qua gateway)
- WS URL: `${wsBase}/realtime?token=<credential>`. `wsBase` lấy theo `basePath` của group, như placeholder đang làm.
- Gửi `setup` đầu tiên, rồi chờ `setupComplete`:
  `{"setup":{"model":"<combo id>","generationConfig":{"responseModalities":["AUDIO"],"speechConfig":{"voiceConfig":{"prebuiltVoiceConfig":{"voiceName":"<voice>"}}}},"systemInstruction":{"parts":[{"text":"..."}]},"inputAudioTranscription":{},"outputAudioTranscription":{}}}`
- Audio từ mic: `{"realtimeInput":{"audio":{"data":"<base64 PCM16 LE 16kHz mono>","mimeType":"audio/pcm;rate=16000"}}}`, mỗi gói 20–100 ms. Khi tắt mic thì gửi `{"realtimeInput":{"audioStreamEnd":true}}`.
- Text: `{"realtimeInput":{"text":"..."}}`.
- Video từ camera hoặc chia sẻ màn hình: `{"realtimeInput":{"video":{"data":"<base64 JPEG>","mimeType":"image/jpeg"}}}`, **tối đa 1 FPS**. Ảnh resize về cạnh dài khoảng 768px.
- **Server gửi JSON qua frame BINARY** (đã kiểm chứng thực tế), nên client phải decode `Blob`/`ArrayBuffer` sang UTF-8 rồi `JSON.parse`. Frame text cũng phải xử lý được.
- Audio trả về: `serverContent.modelTurn.parts[].inlineData.data` là base64 PCM16 LE **24 kHz**.
- `serverContent.interrupted`: dừng phát ngay và xoá hàng đợi phát.
- `serverContent.inputTranscription.text` / `outputTranscription.text`: transcript, cộng dồn theo từng lượt.
- `serverContent.turnComplete`: kết thúc lượt. `usageMetadata.totalTokenCount`: token. `goAway`: báo session sắp bị ngắt. Close frame: hiện code và reason.

## Yêu cầu UI
1. **Thanh điều khiển:** chọn combo (lấy từ `combos` của group), chọn voice (gợi ý Puck, Charon, Kore, Fenrir, Aoede, cho phép tự nhập), ô system instruction (thu gọn được), nút **Connect/Disconnect**, trạng thái kết nối (idle, connecting, setup, live, closed kèm code/reason).
2. **Mic:**
   - Lấy mic bằng `getUserMedia({audio:{echoCancellation:true,noiseSuppression:true}})`.
   - Dùng **AudioWorklet** để resample xuống 16 kHz mono PCM16 (không dùng ScriptProcessor đã deprecated). Viết worklet thành file module riêng, ví dụ `web/src/lib/live/pcmCaptureWorklet.ts` và nạp qua `?worker&url` hoặc `?url` của vite.
   - Có nút mute/unmute và thanh đo mức âm lượng.
3. **Phát audio:**
   - Dùng `AudioContext({sampleRate:24000})`, xếp các buffer nối nhau liền mạch (lên lịch theo `nextStartTime`).
   - Nhận `interrupted` thì stop toàn bộ source đang phát và xoá hàng đợi.
   - Có nút điều chỉnh âm lượng.
4. **Video (tuỳ chọn, mặc định tắt):** toggle Camera hoặc Share screen. Có preview nhỏ. Chụp frame bằng canvas, 1 FPS, JPEG quality khoảng 0.7. Hiện cảnh báo: "audio+video session tối đa ~2 phút nếu không bật compression".
5. **Ô nhập text:** gửi text giữa session.
6. **Transcript:** hai luồng You và Model, gộp theo lượt, tự cuộn xuống. Bấm "Copy" để copy toàn bộ.
7. **Panel event thô** (thu gọn được): log type của từng message (setupComplete, serverContent, usageMetadata, goAway, sessionResumptionUpdate, close). **Không** log base64 audio hay video; chỉ ghi số byte.
8. **Thống kê:** đồng hồ thời lượng session, tổng token theo `usageMetadata`, số byte audio vào/ra.
9. **Dọn tài nguyên:** khi Disconnect, chuyển tab, hoặc unmount thì đóng WS, stop track mic và camera, đóng AudioContext. Không để rò rỉ tài nguyên.
10. **Lỗi:** báo rõ khi bị từ chối quyền mic/camera, WS lỗi, close code 1008 (setup sai), 1013 (hết slot), 1011 (upstream lỗi).

## Xác thực
- WebSocket trên trình duyệt không gửi được header, nên dùng credential sẵn có của Playground: virtual key nếu người dùng đã nhập (`virtualKey`), nếu không thì lấy token từ `getAuthHeaders()` (bỏ tiền tố `Bearer `). Truyền qua query `?token=`.
- Không lưu token vào localStorage mới, và không in token ra panel event hay console.
- Ghi chú TODO: khi có Phase D (ephemeral token `POST {path}/auth_tokens`) thì chuyển sang dùng token ngắn hạn.

## Cấu trúc code
- Logic không phụ thuộc React viết thành module trong `web/src/lib/live/`:
  - `pcm.ts`: chuyển float32 sang PCM16, resample, base64 encode/decode, decode PCM16 sang AudioBuffer.
  - `liveClient.ts`: quản lý WS, parse frame binary và text, dispatch event theo kiểu.
  - `player.ts`: hàng đợi phát, xử lý interrupt.
- Component riêng `web/src/components/LivePlayground.tsx`. `PlaygroundPage.tsx` chỉ render component này cho kind `live`, giữ nguyên `renderGroupSelector()` và banner khi chưa có combo.
- Tái dùng style và component sẵn có (Badge, các class Tailwind trong trang).

## Test
- `web/tests/livePcm.test.ts`: chuyển float sang PCM16 (clamp ±1), resample 48k→16k (độ dài đúng), round-trip base64, decode PCM16 24k.
- `web/tests/liveClient.test.ts`: parse frame binary và text; dispatch đúng các event setupComplete, audio, transcript, interrupted, usage, goAway; frame không phải JSON được bỏ qua mà không crash.
- Thử thủ công trong trình duyệt **không bắt buộc**. Nếu muốn smoke test thật thì chạy bản dev của worktree trên một port riêng (không dùng 18089 và 28080) với bản copy config prod (xong phải xoá bản copy vì có secret). Prod đã có combo `gemini-live` (gemini-4-live → gemini-3.8-live).

## Kết quả
Đã thay placeholder trong group `live` bằng Live Playground. Playground hỗ trợ chọn combo và voice, cấu hình system instruction, gửi text, xem và copy transcript theo lượt, xem trạng thái kết nối, thống kê và log loại event.

- Mic mặc định tắt và chỉ xin quyền khi bấm **Unmute mic**. AudioWorklet gửi các gói PCM16 LE mono 16 kHz dài 40 ms. Audio đầu ra phát ở 24 kHz và xoá hàng đợi khi nhận `interrupted`.
- Camera và chia sẻ màn hình mặc định tắt, có preview và gửi JPEG tối đa 1 FPS với cạnh dài tối đa 768 px. Disconnect, chuyển tab hoặc rời Playground sẽ đóng WS, dừng capture và đóng AudioContext.
- WS dùng virtual key nếu có, sau đó mới đọc credential hiện tại từ `getAuthHeaders()`. Event panel hiển thị loại event, số byte media và close code. Đã ghi TODO chuyển sang token ngắn hạn ở Phase D.
- `bun test` pass 58/58, gồm 9 test mới cho PCM và WebSocket. `bun ./node_modules/typescript/bin/tsc --noEmit` pass. Đã chạy asset AudioWorklet từ bản build với đầu vào giả lập 48 kHz và xác nhận tạo đúng gói PCM16 mono 40 ms.
- Lệnh build Vite bằng Bun 1.4.5 gặp lỗi esbuild `The service was stopped`, tái hiện được với esbuild gọi trực tiếp từ Bun. `node ./node_modules/vite/bin/vite.js build` pass với Node 24 và có cảnh báo kích thước bundle.
- Phạm vi thay đổi gồm web và file task trong worktree `feat/live-playground`. Chưa smoke test bằng trình duyệt hoặc gọi upstream thật. Không commit, push hay deploy.

## Review (Claude, 2026-12-06)
- Sửa: bỏ việc tự ngắt session khi tab bị ẩn (`visibilitychange`). Lỗi này làm hỏng Share screen: chia sẻ và chuyển sang tab hoặc cửa sổ khác thì session bị ngắt. Giờ chỉ đóng session khi rời trang (`pagehide`), unmount hoặc Disconnect.
- Đã kiểm tra: `bun test` 58/58, `tsc` pass, `vite build` (Node) pass, asset worklet có trong bản build. Logic resample, ghép audio phát, xử lý `interrupted`, đọc frame binary và che token trong close reason đều đúng.
- Smoke test bằng trình duyệt chưa xong; Nguyên tự test trên prod.
