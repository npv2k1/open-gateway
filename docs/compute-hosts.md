# Ollama over SSH

The gateway opens one SSH session per pinned host. Local HTTP clients use an ephemeral IPv4 loopback port and SSH forwards connections to the configured Ollama address on the remote network. Keep the gateway on a trusted machine. Other processes sharing its network namespace can reach that local port.

## Configure a host

Enable the dashboard, admin API and master token guard. Use an authenticated HTTPS connection or a trusted local connection to the dashboard. Provide a persistent, base64-encoded 32-byte `OPEN_GATEWAY_SECRET_KEY` to the gateway process. Protect this key separately from SQLite and keep the existing key if OAuth is already configured.

1. In **Settings → Compute hosts**, add the SSH hostname, user, port and authentication method. Use a dedicated account without sudo and restrict SSH TCP forwarding to the Ollama destination. Save the draft and apply it.
2. Choose **Get fingerprint**. Check the SHA256 fingerprint through an independent trusted channel. Choose **Confirm fingerprint in draft** and apply the change. Discovery stops before authentication.
3. Under **Manage SSH credential**, supply the private key and optional passphrase or the password. **Save credential and test** replaces the encrypted SQLite entry immediately. The gateway tests the SSH forward and requests Ollama's `/api/version`.
4. In an LLM or embedding group, choose the OpenAI-compatible adapter and **Ollama via SSH**. Use the exact local Ollama model name in the combo. Check any existing API credentials and headers before switching a provider to a new destination.

The same host and provider definitions can be written to TOML. Adapt the group and model names to your installation. The optional backup below refers to an existing provider named `cloud`.

```toml
[hosts.gpu]
host = "gpu.internal"
port = 22
user = "runner"
auth = "key"
# Set fingerprint to the verified OpenSSH SHA256 fingerprint or confirm it in Settings.

[hosts.gpu.ollama]
host = "127.0.0.1"
port = 11434

[gateways.llm.providers.local]
format = "openai"
host = "gpu"

[[gateways.llm.combos]]
id = "local-first"
strategy = "priority"
targets = [
  { provider = "local", model = "qwen3:8b", priority = 1 },
  { provider = "cloud", model = "backup", priority = 2 },
]
```

A host reference overrides the provider base URL with the tunnel's `/v1` endpoint. When the tunnel is unavailable the selector skips that provider. Choose a cloud fallback only if the requests can be sent to that provider. An interrupted stream cannot resume on a different provider.

Transport failures retry after 1, 2, 4 seconds and so on up to 60 seconds. On a fingerprint mismatch, investigate the key change before editing the pin. Rejected credentials require a manual test or update. The encrypted credential is bound to the host name, SSH address, port, user, authentication method and pin. Re-enter it after changing these fields.

## Admin API

Use the configured master token header. The default prefix is `/_gateway/api/hosts`. All configuration changes through this API apply immediately.

| Method | Relative path | Purpose |
| --- | --- | --- |
| GET | / | List hosts, tunnel states and the configuration revision |
| POST | / | Create a host with a JSON object containing `name` and `config` |
| GET, PUT | /{name} | Read a host or replace its config with a host object |
| POST | /{name}/test | Discover an unpinned fingerprint or test a saved connection |
| PUT | /{name}/secret | Submit `private_key` and optional `passphrase`, or `password` |
| DELETE | /{name}/secret | Disconnect and clear the stored credential |
| DELETE | /{name} | Remove an unreferenced host and its credential |

Send the revision from the list response as `If-Match` when updating credentials. Secret values are write-only. When removing a host through Settings or TOML, clear the credential separately. Do not put SSH secrets in TOML, provider headers or draft JSON.

## Local verification

Run `cargo test --test compute_hosts`. The test uses loopback SSH and HTTP fixtures, a temporary SQLite database and a test-only encryption key. It exercises first contact, host key mismatch, password and Ed25519 authentication, config reload, connection loss, fallback and recovery.
