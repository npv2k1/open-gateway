"""Run against an isolated gateway: SANDBOX_TEST_TOKEN=... python tests/sandbox_contract.py e2b"""
import argparse
import json
import os
from urllib.error import HTTPError
from urllib.request import Request, urlopen
from uuid import uuid4


def lifecycle(base, provider, token):
    def call(method, suffix="", body=None, extra=None, expected=200, auth=True):
        headers = {"Content-Type": "application/json", **(extra or {})}
        if auth:
            headers[os.getenv("SANDBOX_TEST_HEADER", "Authorization")] = token
        request = Request(base + suffix, headers=headers, method=method,
                          data=json.dumps(body).encode() if body is not None else None)
        try:
            response = urlopen(request, timeout=65)
        except HTTPError as exc:
            response = exc
        with response:
            assert response.status == expected, (method, suffix, response.status)
            raw = response.read()
            return json.loads(raw) if expected != 401 else None

    call("POST", body={"provider": provider}, expected=401, auth=False)
    call("GET", "/" + str(uuid4()), expected=404)
    request_id = {"Idempotency-Key": str(uuid4())}
    created = call("POST", body={"provider": provider}, extra=request_id)
    session = "/" + created["id"]
    try:
        assert call("POST", body={"provider": provider}, extra=request_id) == created
        assert call("GET", session)["state"] == "running"
        result = call("POST", session + "/commands", {"command": "printf hello; printf test-error >&2; exit 7"})
        assert result == {"stdout": "hello", "stderr": "test-error", "exit_code": 7}
    finally:
        assert call("DELETE", session)["state"] == "closed"
    assert call("GET", session)["state"] == "closed"
    assert call("DELETE", session)["state"] == "closed"
    print(provider, "PASS create/replay/status/command/close; auth and unknown ID")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("provider", choices=["e2b", "sbx"])
    parser.add_argument("--base", default="http://127.0.0.1:19843/_gateway/api/sandboxes")
    args = parser.parse_args()
    lifecycle(args.base, args.provider, os.environ["SANDBOX_TEST_TOKEN"])
