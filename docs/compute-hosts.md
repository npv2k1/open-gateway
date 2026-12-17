# Ollama over SSH

The gateway opens one SSH session per pinned host. Local HTTP clients use an ephemeral IPv4 loopback port and SSH forwards connections to the configured Ollama address on the remote network. Keep the gateway on a trusted machine. Other processes sharing its network namespace can reach that local port.

## Configure a host

Enable the dashboard, admin API and master token guard. Use an authenticated HTTPS connection or a trusted local connection to the dashboard. Provide a persistent, base64-encoded 32-byte `OPEN_GATEWAY_SECRET_KEY` to the gateway process. Protect this key separately from SQLite and keep the existing key if OAuth is already configured.

1. In **Settings → Compute hosts** (or **Observe → Compute Hosts → Manage hosts**), choose **Add host** and enter the name, SSH host, port, user and the password or private key. Use a dedicated account without sudo and restrict SSH TCP forwarding to the Ollama destination.
2. Choose **Connect**. The gateway logs in once over SSH. Only when the login succeeds does it save the host to the configuration, pin the server's SHA256 host key (trust on first use, like `ssh` accepting a new host) and store the credential encrypted in SQLite. A wrong password or unreachable address saves nothing. The pinned key is shown after connecting; compare it with the server if the network is untrusted.
3. To change a host, choose **Edit**. Leave the password or key empty to keep the saved one (the SSH user and authentication method must stay the same). If the server's host key changed, for example after a reinstall, the gateway refuses to connect and shows the new key; choose **Trust the new key and connect** only after checking it.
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
| POST | /{name}/connect | Log in with `{config, secret?, trust_new_key?}`, then save the host, pin its key and store the credential. 422 on a rejected login, 409 when the host key changed |
| POST | /{name}/test | Discover an unpinned fingerprint or test a saved connection |
| GET | /{name}/metrics | Read tunnel status, the latest snapshot and numeric history |
| POST | /{name}/detect | Queue a profile refresh on a connected tunnel (202) |
| PUT | /{name}/secret | Submit `private_key` and optional `passphrase`, or `password` |
| DELETE | /{name}/secret | Disconnect and clear the stored credential |
| DELETE | /{name} | Remove an unreferenced host and its credential |

Send the revision from the list response as `If-Match` when updating credentials through `/secret`; `/connect` and `DELETE /{name}` need no revision. Secret values are write-only. Removing a host in the dashboard also deletes its credential; when removing it through TOML, clear the credential separately. Do not put SSH secrets in TOML, provider headers or draft JSON.

## Monitoring

Open **Observe → Compute Hosts** to select an applied host, inspect its profile or use **Detect again** after a hardware or Ollama change. Expand **Manage hosts and credentials** to add, edit or remove hosts; changes apply immediately. Changing the SSH address, port, user or authentication method requires entering the credential again.

The monitor shares the pinned SSH session. It uses fixed read-only commands without a terminal or sudo. The SSH account needs permission to execute these commands to see metrics. Forwarding can still work if command execution is disabled. Each command has a timeout and a 64 KiB stdout limit. Missing measurements are null.

The gateway samples every 15 seconds while connected and keeps the latest profile and readings in memory. It checks the OS, architecture and Linux GPU on each sample and refreshes the full profile on connection, on request and every 20 samples. SQLite holds up to 240 numeric samples per SSH identity. History covers the last hour. The next sample prunes older rows. Model names stay in memory.

Linux uses MemAvailable to estimate RAM use. For multiple GPUs the monitor sums memory and power, averages utilization and reports the hottest card. Apple Silicon shows unified memory. On macOS, used RAM is estimated from free and inactive pages and GPU utilization is unavailable. The disk value refers to the root filesystem. The Ollama port is the configured SSH forwarding destination. The gateway checks the Ollama version and loaded models through the HTTP tunnel. The selector skips unreachable Ollama instances until the next successful health check. After 45 seconds the dashboard marks readings as stale.

Enable **Compute Host** in **Alerts** (rule kind `compute_host`) and select delivery channels. Separate conditions cover a disconnected tunnel, unreachable Ollama, VRAM above 95%, root disk at or above 95% and GPU temperature at or above 85 °C. Missing and stale measurements do not trigger recovery notifications. Doctor reports tunnel status and Flow Graph shows the compute host for each SSH-backed gateway provider.

## Manage Ollama models

Open **Observe → Compute Hosts**, select a connected host and choose **Ollama**. The catalog and running models come directly from the forwarded Ollama instance. Use **Details** to check capabilities and model metadata.

- **Pull model** downloads a named model on the selected machine. Progress reports individual layers. Closing the tab disconnects the progress stream while the gateway continues the pull. Reopen Ollama to see active pulls and results from the last five minutes. Repeating a pull for the same host and model joins the running job. Jobs live in memory and do not survive a gateway restart or tunnel replacement.
- **Unload** releases memory while keeping the files. **Delete** removes the model on that machine. Confirm the host and model in the dialog. Both actions take effect immediately. Existing routes remain in the configuration.
- **Create provider + combo** uses an installed tag and an enabled chat or embedding gateway. The new OpenAI-compatible provider uses the selected host and has no API key. The provider and combo share the chosen name. Review the draft and apply to start routing traffic.

Fit estimates use the installed file size and total VRAM, Apple unified memory or CPU RAM. Above 80% of capacity the UI warns that space is tight. Leave room for context, runtime overhead and concurrent workloads. On CPU machines prefer small or quantized models.

All endpoints below use the same host admin guard. Paths are relative to `/_gateway/api/hosts/{name}/ollama`. Model operations require the admin token and are independent of configuration revisions. Ollama error messages are limited to 300 characters. Use JSON bodies such as `{"model":"qwen3:4b"}` for requests with a model.

| Method | Path | Result |
| --- | --- | --- |
| GET | /tags | Installed models |
| GET | /ps | Models in memory |
| POST | /show | Metadata and capabilities |
| GET | /pulls | Latest progress for each running or recently finished model pull on this host |
| POST | /pull | SSE with JSON data lines containing layer status, digest and byte counts when available. Require a final success status. |
| POST | /unload | Send keep_alive zero through generate or set `embedding` to true to use embed |
| DELETE | /delete | Delete the specified local model |

## Local verification

Run `cargo test --test compute_hosts`. The test uses loopback SSH and HTTP fixtures, a temporary SQLite database and a test-only encryption key. It exercises first contact, host key mismatch, password and Ed25519 authentication, config reload, connection loss, fallback, recovery, concurrent channel rejection and profile changes across Linux NVIDIA, AMD, CPU, Apple Silicon and Intel Mac fixtures. It also covers admin access, Ollama downtime, model management and split, failed and truncated pull streams. Run `bun test tests/ollama.test.ts` in `web/` to check route creation, memory estimates and progress handling.
