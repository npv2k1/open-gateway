#!/usr/bin/env python3
"""End-to-end HTTP QA suite against live open-gateway-bundle on 127.0.0.1:18700."""

from __future__ import annotations

import json
import os
import re
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

BASE = "http://127.0.0.1:18700"
AUTH = {"Authorization": "Bearer demo-token"}
QA_DIR = Path(__file__).resolve().parent


def http_call(
    method: str,
    path: str,
    body: dict | None = None,
    headers: dict[str, str] | None = None,
    auth: bool = True,
) -> tuple[int, dict[str, str], str]:
    req_headers: dict[str, str] = {}
    if auth:
        req_headers.update(AUTH)
    if headers:
        req_headers.update(headers)
    data = None
    if body is not None:
        data = json.dumps(body).encode("utf-8")
        req_headers["Content-Type"] = "application/json"
    req = urllib.request.Request(f"{BASE}{path}", data=data, headers=req_headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=20) as resp:
            hdrs = {k.lower(): v for k, v in resp.headers.items()}
            return resp.status, hdrs, resp.read().decode("utf-8", errors="replace")
    except urllib.error.HTTPError as e:
        hdrs = {k.lower(): v for k, v in e.headers.items()}
        return e.code, hdrs, e.read().decode("utf-8", errors="replace")


def main() -> int:
    results: dict[str, object] = {}

    # 1. Response Cache: miss -> exact hit -> semantic-hit -> bypass -> refresh -> stats/entries
    fresh_prompt = f"Explain caching latency benefits test-{int(time.time())}"
    s_miss, h_miss, _ = http_call(
        "POST",
        "/llm/v1/chat/completions",
        {"model": "cached-chat", "messages": [{"role": "user", "content": fresh_prompt}]},
    )
    s_hit, h_hit, _ = http_call(
        "POST",
        "/llm/v1/chat/completions",
        {"model": "cached-chat", "messages": [{"role": "user", "content": fresh_prompt}]},
    )
    # Use semantic topic prompt ("What is the capital of France?" seeded by run-demo or test here)
    sem_base = "Why does caching help latency in rust gateway architecture?"
    sem_para = "Explain how caching improves latency for a rust gateway!"
    http_call(
        "POST",
        "/llm/v1/chat/completions",
        {"model": "cached-chat", "messages": [{"role": "user", "content": sem_base}]},
    )
    s_sem, h_sem, _ = http_call(
        "POST",
        "/llm/v1/chat/completions",
        {"model": "cached-chat", "messages": [{"role": "user", "content": sem_para}]},
    )
    s_byp, h_byp, _ = http_call(
        "POST",
        "/llm/v1/chat/completions",
        {"model": "cached-chat", "messages": [{"role": "user", "content": fresh_prompt}]},
        headers={"x-og-cache": "bypass"},
    )
    s_ref, h_ref, _ = http_call(
        "POST",
        "/llm/v1/chat/completions",
        {"model": "cached-chat", "messages": [{"role": "user", "content": fresh_prompt}]},
        headers={"x-og-cache": "refresh"},
    )
    # Streaming request against cached-chat (miss then hit, must preserve SSE chunks)
    stream_prompt = f"Stream test prompt {int(time.time())}"
    s_strm1, h_strm1, body_strm1 = http_call(
        "POST",
        "/llm/v1/chat/completions",
        {"model": "cached-chat", "stream": True, "messages": [{"role": "user", "content": stream_prompt}]},
    )
    s_strm2, h_strm2, body_strm2 = http_call(
        "POST",
        "/llm/v1/chat/completions",
        {"model": "cached-chat", "stream": True, "messages": [{"role": "user", "content": stream_prompt}]},
    )
    _, _, stats_raw = http_call("GET", "/_gateway/api/cache/stats")
    _, _, entries_raw = http_call("GET", "/_gateway/api/cache/entries?gateway=llm&combo=cached-chat&limit=10")
    stats_json = json.loads(stats_raw)
    entries_json = json.loads(entries_raw)
    deleted_key = None
    delete_status = None
    if entries_json.get("entries"):
        deleted_key = entries_json["entries"][0]["key"]
        delete_status, _, _ = http_call("DELETE", f"/_gateway/api/cache/entries/{deleted_key}")

    results["response_cache"] = {
        "miss": {"status": s_miss, "x-og-cache": h_miss.get("x-og-cache")},
        "exact_hit": {"status": s_hit, "x-og-cache": h_hit.get("x-og-cache")},
        "semantic_hit": {
            "status": s_sem,
            "x-og-cache": h_sem.get("x-og-cache"),
            "x-og-cache-similarity": h_sem.get("x-og-cache-similarity"),
        },
        "bypass": {"status": s_byp, "x-og-cache": h_byp.get("x-og-cache")},
        "refresh": {"status": s_ref, "x-og-cache": h_ref.get("x-og-cache")},
        "stream_miss": {
            "status": s_strm1,
            "x-og-cache": h_strm1.get("x-og-cache"),
            "has_sse_done": "[DONE]" in body_strm1,
        },
        "stream_hit": {
            "status": s_strm2,
            "x-og-cache": h_strm2.get("x-og-cache"),
            "has_sse_done": "[DONE]" in body_strm2,
        },
        "stats": stats_json,
        "entries_count": len(entries_json.get("entries", [])),
        "delete_entry": {"key": deleted_key, "status": delete_status},
    }

    # 2. Alerts: test tg + hook -> trigger provider_keys_exhausted & gateway_error_rate -> wait -> reset cooldown -> resolved
    st_tg, _, body_tg = http_call("POST", "/_gateway/api/alerts/test", {"channel": "tg"})
    st_hk, _, body_hk = http_call("POST", "/_gateway/api/alerts/test", {"channel": "hook"})

    # Trigger provider_keys_exhausted (rate-limited -> 429) & gateway_error_rate
    for _ in range(5):
        http_call(
            "POST",
            "/llm/v1/chat/completions",
            {"model": "rate-limited", "messages": [{"role": "user", "content": "rate limit"}]},
        )

    time.sleep(3.2)  # allow check_interval_secs=2 evaluator tick to fire
    _, _, state_firing = http_call("GET", "/_gateway/api/alerts/state")
    _, _, events_firing = http_call("GET", "/_gateway/api/alerts/events?limit=30")

    # Reset gateway llm cooldown to recover provider_keys_exhausted
    http_call("POST", "/_gateway/api/gateways/llm/cooldown/reset", {})
    time.sleep(3.2)
    _, _, state_after = http_call("GET", "/_gateway/api/alerts/state")
    _, _, events_after = http_call("GET", "/_gateway/api/alerts/events?limit=30")

    secret_tg_tok = os.environ.get("QA_DEMO_TG_BOT_TOKEN", "999888:DEMO-SECRET-BOT-TOKEN-XYZ")
    gateway_log_txt = (QA_DIR / "gateway.log").read_text(encoding="utf-8", errors="replace")
    received_log_txt = (QA_DIR / "received.log").read_text(encoding="utf-8", errors="replace")

    results["alerts"] = {
        "test_tg": {"status": st_tg, "body": json.loads(body_tg)},
        "test_hook": {"status": st_hk, "body": json.loads(body_hk)},
        "firing_state_before_reset": json.loads(state_firing),
        "events_before_reset": json.loads(events_firing)["events"],
        "firing_state_after_reset": json.loads(state_after),
        "events_after_reset": json.loads(events_after)["events"],
        "token_leaked_in_events": secret_tg_tok in events_after,
        "token_leaked_in_gateway_log": secret_tg_tok in gateway_log_txt,
        "token_leaked_in_received_log": secret_tg_tok in received_log_txt,
        "received_log_lines": len(received_log_txt.strip().splitlines()),
    }

    # 3. Gateway Doctor: live=true -> 401 masked key, 404 model suggestions, smart failover
    st_doc, _, body_doc = http_call("POST", "/_gateway/api/doctor/run", {"live": True})
    st_last, _, body_last = http_call("GET", "/_gateway/api/doctor/last")
    doc_json = json.loads(body_doc)
    results["doctor"] = {
        "run_status": st_doc,
        "last_status": st_last,
        "score": doc_json.get("score"),
        "summary": doc_json.get("summary"),
        "secret_leaked_401": "sk-demo-401-revoked-key-0001" in body_doc,
        "secret_leaked_good": "sk-demo-good-key-0002" in body_doc,
        "last_matches_started_at": json.loads(body_last).get("started_at") == doc_json.get("started_at"),
        "findings": doc_json.get("findings", []),
    }

    # 4. Prompt Arena: snapshot SLO + Forecast -> start run -> poll to completion -> verify isolation
    _, _, slo_before_raw = http_call("GET", "/_gateway/api/llm/slo?hours=24")
    _, _, fc_before_raw = http_call("GET", "/_gateway/api/forecast")
    slo_before = json.loads(slo_before_raw)
    fc_before = json.loads(fc_before_raw)

    st_arena, _, arena_start_raw = http_call(
        "POST",
        "/_gateway/api/arena/runs",
        {
            "baseline": {"gateway": "llm", "combo": "cached-chat"},
            "candidate": {"gateway": "llm", "combo": "smart"},
            "judge": {"gateway": "llm", "combo": "judge"},
            "source": {
                "type": "prompts",
                "prompts": [
                    "Explain why semantic caching lowers LLM latency.",
                    "Compare priority failover and round-robin load balancing.",
                ],
            },
            "concurrency": 2,
        },
    )
    arena_id = json.loads(arena_start_raw)["id"]
    arena_detail = {}
    for _ in range(40):
        _, _, det_raw = http_call("GET", f"/_gateway/api/arena/runs/{arena_id}")
        arena_detail = json.loads(det_raw)
        if arena_detail.get("status") in ("completed", "failed", "cancelled"):
            break
        time.sleep(0.25)

    _, _, slo_after_raw = http_call("GET", "/_gateway/api/llm/slo?hours=24")
    _, _, fc_after_raw = http_call("GET", "/_gateway/api/forecast")
    slo_after = json.loads(slo_after_raw)
    fc_after = json.loads(fc_after_raw)

    results["arena"] = {
        "start_status": st_arena,
        "run_id": arena_id,
        "status": arena_detail.get("status"),
        "summary": arena_detail.get("summary"),
        "items_count": len(arena_detail.get("items", [])),
        "items": arena_detail.get("items", []),
        "slo_samples_before": {c["combo"]: c["samples"] for c in slo_before.get("combos", [])},
        "slo_samples_after": {c["combo"]: c["samples"] for c in slo_after.get("combos", [])},
        "forecast_mtd_before": fc_before["totals"]["mtd_usd"],
        "forecast_mtd_after": fc_after["totals"]["mtd_usd"],
        "forecast_reqs_before": fc_before["totals"]["requests_mtd"],
        "forecast_reqs_after": fc_after["totals"]["requests_mtd"],
    }

    # 5. Cost Forecast verification
    results["forecast"] = {
        "month": fc_after["month"],
        "timezone": fc_after["timezone"],
        "totals": fc_after["totals"],
        "series_len": len(fc_after["series"]),
        "breakdowns": fc_after["breakdowns"],
        "budgets": fc_after["budgets"],
    }

    # 6. UI Routes + Assets + API endpoints
    ui_paths = [
        "/_gateway/",
        "/_gateway/observe/cache",
        "/_gateway/observe/alerts",
        "/_gateway/observe/doctor",
        "/_gateway/playground?tab=arena",
        "/_gateway/observe/forecast",
    ]
    ui_checks = {}
    assets_checked = {}
    for p in ui_paths:
        st_ui, _, html = http_call("GET", p, auth=False)
        ui_checks[p] = {
            "status": st_ui,
            "has_root_div": '<div id="root">' in html,
            "has_base_script": "window.__OPEN_GATEWAY_BASE__" in html,
        }
        for asset in re.findall(r'(?:src|href)="(\./assets/[^"]+)"', html):
            rel = "/_gateway/" + asset.lstrip("./")
            if rel not in assets_checked:
                st_as, _, body_as = http_call("GET", rel, auth=False)
                assets_checked[rel] = {"status": st_as, "bytes": len(body_as)}

    api_endpoints = [
        "/_gateway/api/status",
        "/_gateway/api/cache/stats",
        "/_gateway/api/cache/entries?limit=5",
        "/_gateway/api/alerts/events?limit=5",
        "/_gateway/api/alerts/state",
        "/_gateway/api/doctor/last",
        "/_gateway/api/arena/runs",
        "/_gateway/api/forecast",
        "/_gateway/api/llm/slo?hours=24",
    ]
    api_checks = {}
    for ep in api_endpoints:
        st_ep, _, _ = http_call("GET", ep)
        api_checks[ep] = st_ep

    results["ui"] = {"pages": ui_checks, "assets": assets_checked, "api_endpoints": api_checks}

    events_after = results["alerts"]["events_after_reset"]
    exhausted_firing = any(
        ev.get("kind") == "provider_keys_exhausted"
        and ev.get("subject") == "llm:mock_rate_limited"
        and ev.get("status") == "firing"
        for ev in events_after
    )
    exhausted_resolved = any(
        ev.get("kind") == "provider_keys_exhausted"
        and ev.get("subject") == "llm:mock_rate_limited"
        and ev.get("status") == "resolved"
        for ev in events_after
    )
    exhausted_still_active = any(
        item.get("alert_key") == "provider_keys_exhausted:llm:mock_rate_limited"
        for item in results["alerts"]["firing_state_after_reset"].get("firing", [])
    )

    bypass_echo_ok = results["response_cache"]["bypass"]["x-og-cache"] == "bypass"
    scalar_key_exhausted_fired_and_resolved = (
        exhausted_firing and exhausted_resolved and not exhausted_still_active
    )
    doctor_score_gt_zero = (results["doctor"]["score"] or 0) > 0
    doctor_no_live_gemini = not any(
        "live:gemini" in (f.get("id") or "") or "live:gemini" in (f.get("subject") or "")
        for f in results["doctor"]["findings"]
    )

    checks = {
        "bypass_echo_ok": bypass_echo_ok,
        "scalar_key_exhausted_fired_and_resolved": scalar_key_exhausted_fired_and_resolved,
        "doctor_score_gt_zero": doctor_score_gt_zero,
        "doctor_no_live_gemini": doctor_no_live_gemini,
        "cache_miss_hit_sem_ok": (
            results["response_cache"]["miss"]["status"] == 200
            and results["response_cache"]["miss"]["x-og-cache"] == "miss"
            and results["response_cache"]["exact_hit"]["status"] == 200
            and results["response_cache"]["exact_hit"]["x-og-cache"] == "hit"
            and results["response_cache"]["semantic_hit"]["status"] == 200
            and results["response_cache"]["semantic_hit"]["x-og-cache"] == "semantic-hit"
        ),
        "cache_stream_and_delete_ok": (
            results["response_cache"]["stream_miss"]["has_sse_done"]
            and results["response_cache"]["stream_hit"]["x-og-cache"] == "hit"
            and results["response_cache"]["stream_hit"]["has_sse_done"]
            and results["response_cache"]["delete_entry"]["status"] == 200
        ),
        "alerts_test_and_no_leaks": (
            results["alerts"]["test_tg"]["body"]["ok"]
            and results["alerts"]["test_hook"]["body"]["ok"]
            and not results["alerts"]["token_leaked_in_events"]
            and not results["alerts"]["token_leaked_in_gateway_log"]
            and not results["alerts"]["token_leaked_in_received_log"]
        ),
        "doctor_no_secret_leak": not (
            results["doctor"]["secret_leaked_401"] or results["doctor"]["secret_leaked_good"]
        ),
        "arena_completed_and_isolated": (
            results["arena"]["status"] == "completed"
            and results["arena"]["items_count"] == 2
            and results["arena"]["slo_samples_before"] == results["arena"]["slo_samples_after"]
            and results["arena"]["forecast_mtd_before"] == results["arena"]["forecast_mtd_after"]
            and results["arena"]["forecast_reqs_before"] == results["arena"]["forecast_reqs_after"]
        ),
        "ui_assets_api_all_200": (
            all(v["status"] == 200 and v["has_root_div"] for v in ui_checks.values())
            and all(v["status"] == 200 for v in assets_checked.values())
            and all(st == 200 for st in api_checks.values())
        ),
    }
    failures = [name for name, ok in checks.items() if not ok]
    results["checks"] = checks
    results["failures"] = failures

    out_path = QA_DIR / "qa-results.json"
    out_path.write_text(json.dumps(results, indent=2), encoding="utf-8")
    print(json.dumps({
        "bypass_echo_ok": bypass_echo_ok,
        "scalar_key_exhausted_fired_and_resolved": scalar_key_exhausted_fired_and_resolved,
        "doctor_score_gt_zero": doctor_score_gt_zero,
        "doctor_no_live_gemini": doctor_no_live_gemini,
        "failures": failures,
        "cache_miss": results["response_cache"]["miss"],
        "cache_hit": results["response_cache"]["exact_hit"],
        "cache_sem": results["response_cache"]["semantic_hit"],
        "cache_bypass": results["response_cache"]["bypass"],
        "cache_stream_hit": results["response_cache"]["stream_hit"],
        "cache_delete": results["response_cache"]["delete_entry"]["status"],
        "alerts_tg_ok": results["alerts"]["test_tg"]["body"]["ok"],
        "alerts_hook_ok": results["alerts"]["test_hook"]["body"]["ok"],
        "alerts_events_count": len(events_after),
        "alerts_token_leaks": (
            results["alerts"]["token_leaked_in_events"]
            or results["alerts"]["token_leaked_in_gateway_log"]
            or results["alerts"]["token_leaked_in_received_log"]
        ),
        "doctor_score": results["doctor"]["score"],
        "doctor_summary": results["doctor"]["summary"],
        "doctor_secret_leaked": results["doctor"]["secret_leaked_401"] or results["doctor"]["secret_leaked_good"],
        "arena_status": results["arena"]["status"],
        "arena_summary": results["arena"]["summary"],
        "arena_forecast_unchanged": (
            results["arena"]["forecast_mtd_before"] == results["arena"]["forecast_mtd_after"]
            and results["arena"]["forecast_reqs_before"] == results["arena"]["forecast_reqs_after"]
        ),
        "forecast_totals": results["forecast"]["totals"],
        "ui_all_200": all(v["status"] == 200 and v["has_root_div"] for v in ui_checks.values()),
        "assets_all_200": all(v["status"] == 200 for v in assets_checked.values()),
        "api_all_200": all(st == 200 for st in api_checks.values()),
    }, indent=2))
    if failures:
        print(f"QA VERIFICATION FAILED: {failures}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
