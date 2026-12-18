# MCP OAuth authorization server

Some MCP clients (Gemini, ChatGPT connectors, ...) only connect with standard
OAuth and cannot send a static `Authorization` token. `[mcp.oauth]` puts an
OAuth 2.1 authorization server in front of the MCP endpoint.

```toml
[mcp.oauth]
enabled = true
issuer = "https://og.example.com"     # public origin; unset = from X-Forwarded-* / Host
allow_dynamic_registration = true     # RFC 7591
# redirect_uri_allowlist = ["https://"]
access_token_ttl_seconds = 3600
refresh_token_ttl_seconds = 2592000

# Optional pre-registered client, for apps that ask for a client ID and secret
[[mcp.oauth.clients]]
client_id = "gemini"
client_secret = "$MCP_OAUTH_GEMINI_SECRET"   # literal or $ENV; omit for a public client
name = "Gemini"
redirect_uris = ["https://example.googleusercontent.com/callback"]
```

Requires `master_access_token.enabled`.

## Endpoints

| Path | Purpose |
| --- | --- |
| `/.well-known/oauth-protected-resource/mcp` | RFC 9728 metadata; a 401 from `/mcp` points here in `WWW-Authenticate` |
| `/.well-known/oauth-authorization-server` | RFC 8414 metadata |
| `/oauth/register` | Dynamic client registration |
| `/oauth/authorize` | Consent page |
| `/oauth/token` | `authorization_code` (PKCE S256 required) and `refresh_token` |
| `/oauth/revoke` | RFC 7009 |

## Flow

1. The client calls `/mcp`, gets 401, and follows the metadata.
2. It registers (or uses a pre-registered client ID) and opens `/oauth/authorize`.
3. The owner signs in on the consent page with the master access token or PIN,
   and picks what the app acts as: full MCP access (master) or a virtual key,
   whose MCP server allow-list, budget and limits then apply.
4. The client exchanges the code for an access token (1 hour) and a refresh
   token (30 days). Refresh tokens rotate; presenting a used one revokes the grant.

Access tokens (`ogmcp_at_...`) work only on the MCP endpoint. Codes, tokens and
registered client secrets are stored as SHA-256 hashes in the SQLite database
(`mcp_oauth_*` tables). Disabling or deleting the virtual key, or removing a
pre-registered client from the config, cuts its grants off immediately.
