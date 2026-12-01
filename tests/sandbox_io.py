"""Exercise the authenticated PTY and binary file APIs against a live sandbox gateway."""
import argparse
import base64
import json
import os
from urllib.error import HTTPError
from urllib.request import Request, urlopen
from uuid import uuid4


def exercise(base, provider):
    headers = {os.getenv("SANDBOX_TEST_HEADER", "Authorization"): os.environ["SANDBOX_TEST_TOKEN"]}

    def request(method, path="", body=None, extra=None):
        h = {**headers, **(extra or {})}
        if isinstance(body, dict):
            body = json.dumps(body).encode()
            h["Content-Type"] = "application/json"
        return urlopen(Request(base + path, data=body, method=method, headers=h), timeout=60)

    with request("POST", body={"provider": provider}, extra={"Idempotency-Key": str(uuid4())}) as r:
        sid = "/" + json.load(r)["id"]
    try:
        path = sid + "/files?path=/home/user/binary%20test"
        for data in [b"", bytes(range(256)) * 150]:
            with request("PUT", path, data) as r:
                assert json.load(r)["bytes"] == len(data)
            with request("GET", path) as r:
                assert r.headers.get_content_type() == "application/octet-stream"
                assert r.read() == data
        try:
            request("PUT", path, b"x" * (8 * 1024 * 1024 + 1))
        except HTTPError as error:
            assert error.code == 413
        else:
            raise AssertionError("Oversize upload accepted")
        term = sid + "/terminals"
        with request("POST", term, {"rows": 20, "cols": 75}) as stream:
            tid = json.loads(stream.readline())["terminal"]
            endpoint = term + "/" + tid
            for frame in [
                {"type": "resize", "rows": 29, "cols": 91},
                {"type": "input", "data": "stty size; printf 'io-%s' $((4+5)); exit 3\r"},
            ]:
                with request("POST", endpoint, frame) as r:
                    assert r.status == 204
            output = bytearray()
            exit_code = None
            for line in stream:
                frame = json.loads(line)
                if "data" in frame:
                    output.extend(base64.b64decode(frame["data"], validate=True))
                else:
                    exit_code = frame["body"]["exit_code"]
            assert b"29 91" in output and b"io-9" in output and exit_code == 3
        print(provider, "PASS binary and empty files, upload limit, PTY resize, input, output and exit")
    finally:
        with request("DELETE", sid) as r:
            assert json.load(r)["state"] == "closed"


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--base", required=True)
    parser.add_argument("--provider", default="e2b")
    args = parser.parse_args()
    exercise(args.base, args.provider)
