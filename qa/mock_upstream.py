#!/usr/bin/env python3
"""Stdlib-only OpenAI + Telegram + Webhook mock upstream for open-gateway bundle QA.

Binds strictly to 127.0.0.1:18711 (never 18089).
Supports:
  - GET  /health
  - GET  /v1/models, /models
  - POST /v1/chat/completions, /chat/completions (streaming SSE + non-streaming + failure switches)
  - POST /v1/embeddings, /embeddings (deterministic topic/trigram vectors for semantic cache QA)
  - POST /bot<token>/sendMessage (Fake Telegram sink -> qa/received.log)
  - POST /webhook (Generic alert webhook sink -> qa/received.log)
"""

from __future__ import annotations

import hashlib
import json
import math
import os
import re
import sys
import time
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

HOST = "127.0.0.1"
PORT = int(os.environ.get("QA_MOCK_PORT", "18711"))
QA_DIR = Path(__file__).resolve().parent
RECEIVED_LOG = QA_DIR / "received.log"
REVOKED_KEY_PREFIX = "sk-demo-401-revoked"

AVAILABLE_MODELS = [
    {"id": "mock-chat", "object": "model", "created": 1700000000, "owned_by": "mock"},
    {"id": "mock-smart", "object": "model", "created": 1700000000, "owned_by": "mock"},
    {"id": "mock-judge", "object": "model", "created": 1700000000, "owned_by": "mock"},
    {"id": "mock-embed-v1", "object": "model", "created": 1700000000, "owned_by": "mock"},
]


def utc_now_iso() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def append_received(entry: dict[str, Any]) -> None:
    line = json.dumps(entry, ensure_ascii=False)
    with RECEIVED_LOG.open("a", encoding="utf-8") as fh:
        fh.write(line + "\n")


def last_user_text(messages: Any) -> str:
    if not isinstance(messages, list):
        return ""
    for msg in reversed(messages):
        if isinstance(msg, dict) and msg.get("role") == "user":
            content = msg.get("content", "")
            if isinstance(content, str):
                return content
            if isinstance(content, list):
                parts = [
                    p.get("text", "")
                    for p in content
                    if isinstance(p, dict) and p.get("type") == "text"
                ]
                return "\n".join(parts)
    return ""


def deterministic_embedding(text: str) -> list[float]:
    """Build a 16-d normalized vector where topic paraphrases align closely."""
    vec = [0.0] * 16
    norm_text = text.lower()
    # Normalize common paraphrase tokens into canonical semantic stems
    stem_groups = [
        ("paris", "france", "capital", "city", "french"),
        ("rust", "cargo", "compiler", "borrow", "async"),
        ("cache", "latency", "redis", "sqlite", "speed"),
        ("weather", "rain", "sun", "temperature", "forecast"),
    ]
    tokens = re.findall(r"[a-z0-9]+", norm_text)
    for tok in tokens:
        matched_bucket = None
        for idx, group in enumerate(stem_groups):
            if tok in group:
                matched_bucket = idx
                break
        if matched_bucket is not None:
            vec[matched_bucket] += 4.0
        else:
            # Weak residual across remaining dimensions for non-keyword nuance
            h = int(hashlib.sha256(tok.encode("utf-8")).hexdigest()[:8], 16)
            vec[4 + (h % 12)] += 0.35

    if not any(vec):
        vec[4] = 1.0
    norm = math.sqrt(sum(x * x for x in vec))
    return [round(x / norm, 6) for x in vec]


def build_chat_completion(model: str, prompt: str, is_judge: bool) -> dict[str, Any]:
    if is_judge:
        # Compare candidate ("smart") vs baseline ("cached-chat") deterministically
        text = json.dumps(
            {
                "winner": "B",
                "reason": "Answer B provides clearer structure and covers all key details.",
            }
        )
    else:
        digest = hashlib.sha1(f"{model}:{prompt}".encode("utf-8")).hexdigest()[:8]
        if "france" in prompt.lower() or "capital" in prompt.lower():
            text = f"The capital of France is Paris. (model={model}, ref={digest})"
        else:
            text = f"[{model}] Deterministic response ({digest}): {prompt[:160]}"

    prompt_tokens = max(20, min(500, len(prompt.split()) * 10 + 100))
    completion_tokens = max(20, len(text.split()) * 8 + 40)
    return {
        "id": f"chatcmpl-mock-{int(time.time() * 1000)}",
        "object": "chat.completion",
        "created": int(time.time()),
        "model": model,
        "choices": [
            {
                "index": 0,
                "message": {"role": "assistant", "content": text},
                "finish_reason": "stop",
            }
        ],
        "usage": {
            "prompt_tokens": prompt_tokens,
            "completion_tokens": completion_tokens,
            "total_tokens": prompt_tokens + completion_tokens,
        },
    }


class MockHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt: str, *args: Any) -> None:
        # Suppress default noisy stderr logging; critical details go to qa/mock.log
        msg = fmt % args
        sys.stdout.write(f"[{utc_now_iso()}] {self.address_string()} {msg}\n")
        sys.stdout.flush()

    def _read_json(self) -> Any:
        length = int(self.headers.get("Content-Length", "0") or "0")
        raw = self.rfile.read(length) if length > 0 else b"{}"
        try:
            return json.loads(raw.decode("utf-8"))
        except Exception:
            return {}

    def _send_json(self, status: int, obj: Any) -> None:
        raw = json.dumps(obj).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def _is_revoked_key(self) -> bool:
        auth = self.headers.get("Authorization", "")
        return REVOKED_KEY_PREFIX in auth

    def do_GET(self) -> None:
        path = self.path.split("?", 1)[0]
        if path == "/health":
            self._send_json(200, {"status": "ok", "mock": True})
            return

        if path in ("/v1/models", "/models"):
            if self._is_revoked_key():
                self._send_json(
                    401,
                    {
                        "error": {
                            "message": "Invalid API key provided",
                            "type": "authentication_error",
                        }
                    },
                )
                return
            self._send_json(200, {"object": "list", "data": AVAILABLE_MODELS})
            return

        self._send_json(404, {"error": {"message": f"Unknown path {path}"}})

    def do_POST(self) -> None:
        path = self.path.split("?", 1)[0]

        # Fake Telegram sendMessage endpoint
        if re.fullmatch(r"/bot[^/]+/sendMessage", path):
            payload = self._read_json()
            append_received(
                {
                    "at": utc_now_iso(),
                    "sink": "telegram",
                    "path": "/bot***REDACTED***/sendMessage",
                    "chat_id": payload.get("chat_id"),
                    "parse_mode": payload.get("parse_mode"),
                    "text": payload.get("text"),
                }
            )
            self._send_json(200, {"ok": True, "result": {"message_id": 1001}})
            return

        # Fake Webhook sink
        if path == "/webhook":
            payload = self._read_json()
            append_received(
                {
                    "at": utc_now_iso(),
                    "sink": "webhook",
                    "path": "/webhook",
                    "payload": payload,
                }
            )
            self._send_json(200, {"ok": True})
            return

        # Embeddings endpoint
        if path in ("/v1/embeddings", "/embeddings"):
            if self._is_revoked_key():
                self._send_json(
                    401, {"error": {"message": "Invalid API key", "type": "authentication_error"}}
                )
                return
            body = self._read_json()
            model = str(body.get("model", "mock-embed-v1"))
            inp = body.get("input", "")
            inputs = inp if isinstance(inp, list) else [str(inp)]
            data = [
                {"object": "embedding", "index": i, "embedding": deterministic_embedding(str(t))}
                for i, t in enumerate(inputs)
            ]
            tokens = sum(max(4, len(str(t).split()) * 2) for t in inputs)
            self._send_json(
                200,
                {
                    "object": "list",
                    "data": data,
                    "model": model,
                    "usage": {"prompt_tokens": tokens, "total_tokens": tokens},
                },
            )
            return

        # Chat completions endpoint
        if path in ("/v1/chat/completions", "/chat/completions"):
            if self._is_revoked_key():
                self._send_json(
                    401,
                    {
                        "error": {
                            "message": "Incorrect API key provided",
                            "type": "authentication_error",
                        }
                    },
                )
                return

            body = self._read_json()
            model = str(body.get("model", "mock-chat"))

            if model == "mock-401":
                self._send_json(
                    401, {"error": {"message": "Unauthorized mock-401", "type": "authentication_error"}}
                )
                return
            if model == "mock-404":
                self._send_json(
                    404,
                    {
                        "error": {
                            "message": "The model `mock-404` does not exist",
                            "type": "invalid_request_error",
                        }
                    },
                )
                return
            if model == "mock-429":
                self._send_json(
                    429,
                    {"error": {"message": "Rate limit reached on mock-429", "type": "rate_limit_error"}},
                )
                return
            if model == "mock-flaky":
                self._send_json(
                    503,
                    {
                        "error": {
                            "message": "Upstream mock-flaky temporarily overloaded",
                            "type": "server_error",
                        }
                    },
                )
                return

            prompt = last_user_text(body.get("messages"))
            resp_fmt = body.get("response_format") or {}
            is_judge = model == "mock-judge" or (
                isinstance(resp_fmt, dict) and resp_fmt.get("type") == "json_object"
            )
            completion = build_chat_completion(model, prompt, is_judge)

            if body.get("stream"):
                content = completion["choices"][0]["message"]["content"]
                cid = completion["id"]
                created = completion["created"]
                chunk1 = {
                    "id": cid,
                    "object": "chat.completion.chunk",
                    "created": created,
                    "model": model,
                    "choices": [{"index": 0, "delta": {"role": "assistant", "content": content}, "finish_reason": None}],
                }
                chunk2 = {
                    "id": cid,
                    "object": "chat.completion.chunk",
                    "created": created,
                    "model": model,
                    "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                    "usage": completion["usage"],
                }
                sse = (
                    f"data: {json.dumps(chunk1)}\n\n"
                    f"data: {json.dumps(chunk2)}\n\n"
                    "data: [DONE]\n\n"
                ).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream; charset=utf-8")
                self.send_header("Cache-Control", "no-cache")
                self.send_header("Content-Length", str(len(sse)))
                self.end_headers()
                self.wfile.write(sse)
                return

            self._send_json(200, completion)
            return

        self._send_json(404, {"error": {"message": f"Unknown POST path {path}"}})


def main() -> None:
    server = ThreadingHTTPServer((HOST, PORT), MockHandler)
    sys.stdout.write(f"[{utc_now_iso()}] Mock upstream listening on http://{HOST}:{PORT}\n")
    sys.stdout.flush()
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()


if __name__ == "__main__":
    main()
