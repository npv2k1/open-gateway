# Admin sandbox API

Enable the admin API and master access token in the gateway configuration. Enable the web UI to use Sandbox → Sandbox Playground. The HTTP API uses the configured master token header. A virtual LLM key cannot authorize sandbox operations.

## Server configuration

The Dockerfile installs the E2B Python SDK. For a native gateway install the same version into a virtual environment. Set these environment variables on the gateway process and restart it. The SQLite directory must exist and be writable. Keep it on persistent storage for gateway restarts.

```sh
python3 -m venv .venv-sandbox
.venv-sandbox/bin/pip install e2b==2.67.1
export OPEN_GATEWAY_SANDBOX_PYTHON="$PWD/.venv-sandbox/bin/python"
export OPEN_GATEWAY_SANDBOX_DB=/var/lib/open-gateway/sandbox.sqlite
export OPEN_GATEWAY_E2B_KEYS='example-team-a-key,example-team-b-key'
```

Use server secrets for actual key values. The admin configuration JSON contains no sandbox keys. Bindings store the provider, remote ID and a key fingerprint. Retain the original key for active sessions. Reordering keys preserves bindings. E2B uses the SDK's default control-plane endpoint `https://api.e2b.app` and the `POST /v2/sandboxes` creation route. The SDK handles guest command transport. The gateway requests a 180-second sandbox lifetime, applies the configured outbound internet setting and limits each command to 20 seconds. Each returned output stream is limited to 65,536 characters.

Under **Sandbox → Sandboxes**, admins can browse gateway sessions, open a running session, check its current status, run commands and close it. **New sandbox** creates a session from the same screen. The inventory shows the last recorded state and the number of configured server keys per provider.

### Provider configuration

Open **Sandbox → Providers**. Add an API key to its provider, or change which keys accept new sessions. Changes apply to subsequent requests. Existing sessions retain their original account for status, commands and close. The browser receives key fingerprints, sources and enabled flags. A saved secret cannot be read back through the API. SBX keys can be staged while its adapter is unavailable.

Admin-managed secrets and switches persist in a separate owner-only SQLite file. Set `OPEN_GATEWAY_SANDBOX_KEYS_DB` to an absolute path in a private directory on persistent storage. The default is the inventory database path with `.keys` appended. Back up this file as a secret. Environment keys remain in their original environment configuration.

Under the same HTTP prefix, use `GET /providers`, `PUT /providers/{name}` with `{"enabled":true}`, `POST /providers/{name}/keys` with `{"key":"example"}`, or `PUT /providers/{name}/keys/{fingerprint}` with `{"enabled":false}`. All four routes require admin authentication.

## HTTP contract

Prefix each path with `{ui.path}/api/sandboxes`. Requests with a body use JSON.

| Method and suffix | Input | Successful JSON response |
| --- | --- | --- |
| GET (root) | Optional `before` cursor from `next_before` | `sessions` (ID, provider and last known state), `next_before`, and provider availability/key counts |
| POST (root) | `{"provider":"e2b"}` plus a UUID in the `Idempotency-Key` header | `{"id":"<gateway-uuid>","state":"running"}` |
| GET /{id} | | `{"state":"running"}` |
| POST /{id}/commands | `{"command":"printf hello"}` | `{"stdout":"hello","stderr":"","exit_code":0}` |
| DELETE /{id} | | `{"state":"closed"}` |

Reuse the same idempotency key for retries of the same creation. A successful replay returns the gateway ID. Concurrent or ambiguous creates return 409 `create_outcome_unknown`. The reservation stays in SQLite, including across restarts. A timeout may leave an E2B sandbox running until its lifetime expires. Key failover occurs only for an explicit upstream create rejection (402 or 429). Exhausting the pool returns 429 `quota_exhausted`. Removing a bound key returns 503 `bound_key_missing`. An empty key pool returns 503 `no_keys`. Unknown IDs return 404 `unknown_id` and request timeouts return 504 `timeout`. Closing an already closed ID succeeds.

The API reserves the provider name `sbx` and returns 503 `provider_unavailable`. Its service identity, endpoint, authentication and test account still need confirmation.

## Verification

Run the same HTTP contract against an isolated configured gateway for each available provider.

```sh
SANDBOX_TEST_TOKEN='example-admin-token' python3 tests/sandbox_contract.py e2b --base http://localhost:8080/_gateway/api/sandboxes
.venv-sandbox/bin/python tests/sandbox_accounts.py
```

On 2026-12-01, the HTTP contract passed against live E2B, including replay, unknown ID, unauthenticated request and repeated close. Chrome exercised provider selection, the SBX unavailable error, E2B creation, status, command output and close. The command returned stdout `hello`, stderr `test-error` and exit code 7. Browser responses and the isolated gateway log were checked for E2B credentials. An HTTP fixture returned 402 and 429 separately to the real SDK. In each run it observed one create with the first key, one with the second, then close with the second key after reordering the pool. Five account tests covered pool exhaustion, missing keys, affinity, unknown IDs and ambiguous creates. A simulated timeout verified that replay makes no second provider call. SBX lifecycle testing is pending service access.

## E2B outbound internet

In **Sandbox → Providers → E2B**, set the default for new sessions. An unconfigured gateway starts with outbound internet blocked. At creation, **Outbound internet** can inherit the provider default or explicitly allow or block access. Within **Manage** or **Sandbox Playground**, change **Allow outbound internet for this sandbox** to apply the setting to the running session.

The admin API accepts `PUT /providers/e2b/network` with `{"allow_internet_access":true}` for the default. On create, omit `allow_internet_access` to inherit or pass a boolean to override. Use `GET /{id}/network` to read E2B's reported state and `PUT /{id}/network` with the same boolean body to change it. The live setting covers outbound internet only. For a session with externally managed egress rules, the gateway returns 409 to preserve those rules when E2B would replace the policy.

## Terminal and files

Open a running session in Sandbox Playground or select **Manage** on the Sandboxes page. **Open terminal** starts an interactive E2B Bash PTY. Keyboard input, Ctrl+C and window-size changes go to the guest. Disconnecting ends that shell. Other sandbox operations continue until the sandbox closes or expires.

All endpoints below use the existing admin header and the gateway session ID. Provider credentials stay on the server.

| Method | Path under the sandbox API | Body and result |
| --- | --- | --- |
| POST | `/{id}/terminals` | Send `{"rows":24,"cols":80}`. The response is a streaming NDJSON sequence with `{"terminal":"…"}`, base64 output frames `{"data":"…"}`, and a final status/body containing the exit code or error. Cancel the response stream to disconnect. |
| POST | `/{id}/terminals/{terminal}` | Send `{"type":"input","data":"pwd\r"}` or `{"type":"resize","rows":30,"cols":100}`. A 204 response acknowledges queueing. |
| PUT | `/{id}/files?path=<encoded-guest-path>` | Send raw file bytes. Replaces the file at the selected guest path and returns its byte count. |
| GET | `/{id}/files?path=<encoded-guest-path>` | Downloads the file as an octet-stream attachment. |

The file limit is 8 MiB per transfer. Each PTY uses the same 180-second session window as the adapter. Up to eight live terminals are accepted by a gateway process.

Use a writable guest path such as `/home/user/example.bin` for repeated uploads. The E2B base template can deny overwrites in `/tmp`; a file permission rejection returns 403. To run the terminal and file contract, set `SANDBOX_TEST_TOKEN` and run `python3 tests/sandbox_io.py --base http://localhost:8080/_gateway/api/sandboxes`.
