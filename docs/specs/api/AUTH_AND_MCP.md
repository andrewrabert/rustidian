# Rustidian HTTP API, Optional Auth, OAuth 2.1 & MCP Transport Contract

- **Status**: Normative Specification (Draft v1.0)
- **Companion Machine Spec**: [`openapi.yaml`](./openapi.yaml) (OpenAPI 3.1.0)
- **Applies to**: `rustidian-server`, `rustidian-cli`, remote desktop/web clients, and MCP clients (Claude, ChatGPT, IDEs, custom agents)

---

## 1. Architecture & Surface Overview

`rustidian-server` exposes four cleanly separated HTTP path prefixes plus a local `stdio` transport:

| Surface | Path / Transport | Auth Required? | Purpose |
| :--- | :--- | :--- | :--- |
| **Core REST, SSE & Collab WS API** | `/v1/*` | Depends on `auth_mode` (`/v1/health` and `/v1/capabilities` always open) | Full vault, note, attachment, collaborative editing (`rustidian.collab.v1` WS + HTTP sync/presence/locks), search, graph, dataview, note-aids, recovery, profile, and admin API. |
| **Discovery Metadata** | `/.well-known/*` | Always open | RFC 9728 Protected Resource Metadata, RFC 8414 Authorization Server Metadata, and JWKS. |
| **Embedded OAuth 2.1 AS** | `/oauth/*` | Protocol-specific (PKCE / client auth / session) | Built-in OAuth 2.1 Authorization Server (active only when `auth_mode == "oauth2-embedded"`). |
| **MCP Streamable HTTP** | `/mcp` | Depends on `auth_mode` | Model Context Protocol (`2025-11-25`) over HTTP `POST` / `GET` (SSE) / `DELETE`. |
| **MCP Local `stdio`** | `stdin` / `stdout` | Local mode or PAT / CLI profile | Zero-port local MCP server via `rustidian-server --stdio` or `rustidian-cli mcp serve --stdio`. |

---

## 2. Optional Authentication Architecture

Authentication is explicitly selectable via `--auth-mode` / `RUSTIDIAN_AUTH_MODE` / config file (`auth.mode`). Clients discover the active mode from `GET /v1/capabilities` (`auth_mode`).

### 2.1 Modes

| `auth_mode` | Intended Deployment | Identity & Token Validation | Active Endpoints |
| :--- | :--- | :--- | :--- |
| **`none`** *(default)* | Local single-user workstation, local desktop/CLI/MCP `stdio`, loopback companion. | No `Authorization` header required. Caller executes as synthetic local `owner` with all scopes and `admin` on all registered vaults. | `/v1/*` (except `/v1/admin/*` and `/v1/me/password`, `/v1/me/sessions`, `/v1/me/tokens`, `/v1/me/oauth-consents` which return `501 Not Implemented` with `code: "auth_disabled"`). `/.well-known/oauth-*`, `/.well-known/jwks.json`, and `/oauth/*` return `501 Not Implemented` with `code: "auth_disabled"`. |
| **`oauth2-embedded`** | Self-hosted remote server, team server, Claude/ChatGPT remote MCP connector without external IdP. | Built-in OAuth 2.1 AS + local SQLite/state store for users (Argon2id passwords), sessions, refresh token families, OAuth clients, PATs, and per-vault ACLs. Access tokens are short-lived signed JWTs (EdDSA `Ed25519` default, ES256 optional). | All endpoints active, including `/.well-known/oauth-protected-resource`, `/.well-known/oauth-protected-resource/mcp`, `/.well-known/oauth-authorization-server`, `/.well-known/jwks.json`, `/oauth/*`, `/v1/me/*`, and `/v1/admin/*`. |
| **`oauth2-external`** | Organization SSO (Authelia, Authentik, Keycloak, Okta, Auth0, Entra ID, Google Workspace). | `rustidian-server` acts strictly as an OAuth 2.1 Resource Server. Validates JWTs via configured `issuer` + `jwks_uri` (with key-rotation caching) or RFC 7662 introspection, enforces `aud` matching the server's resource URI, maps `sub` to local user/ACL records (or optional JIT provisioning), and still accepts local PATs (`rstd_pat_...`) unless disabled by policy. | `/.well-known/oauth-protected-resource` and `/.well-known/oauth-protected-resource/mcp` point `authorization_servers` to the external IdP issuer. `/oauth/*`, `/.well-known/oauth-authorization-server`, `/.well-known/jwks.json`, `/v1/me/password`, and `/v1/admin/users/{id}/reset-password` return `501 Not Implemented` with `code: "capability_unsupported"` (or `"auth_disabled"`). |

### 2.2 Fail-Closed Bind & TLS Security Defaults

1. **Loopback Default for `auth_mode: "none"`**:
   - Default listen address is `127.0.0.1:4193`.
   - If `auth_mode == "none"` and the configured bind address is non-loopback (e.g., `0.0.0.0`, `::`, or a LAN/WAN interface IP), **`rustidian-server` MUST refuse to start** with a clear diagnostic error unless the operator explicitly passes `--allow-unauthenticated-remote` (intended only for trusted private mesh networks such as WireGuard/Tailscale or an authenticating reverse proxy).
2. **HTTPS Enforcement for OAuth 2.1**:
   - In `oauth2-embedded` and `oauth2-external`, the configured `public_base_url` (used as `issuer`, `resource`, and metadata URLs) MUST use `https://` unless the host is loopback (`localhost`, `127.0.0.1`, `[::1]`) for local development.
   - Behind TLS-terminating reverse proxies (Caddy, Nginx, Traefik, Cloudflare Tunnel), `rustidian-server` derives external URLs from explicit `public_base_url` config rather than trusting unvalidated `Host` / `X-Forwarded-*` headers (unless `trusted_proxies` is explicitly configured).
3. **Browser-Safe Headers**:
   - `/oauth/authorize` sets `X-Frame-Options: DENY`, `Content-Security-Policy: frame-ancestors 'none'`, `Referrer-Policy: no-referrer`, and `Cache-Control: no-store`.
   - `/oauth/token` always returns `Cache-Control: no-store` and `Pragma: no-cache`.

### 2.3 External IdP Token Validation (`oauth2-external`)

When `auth_mode == "oauth2-external"`, every incoming JWT bearer token MUST pass all checks:
1. Cryptographic signature verified against the external IdP's JWKS (`alg` allowlisted; `none` and symmetric HMAC algorithms rejected).
2. `iss` exact match with configured external issuer.
3. `aud` contains the canonical resource identifier (e.g., `https://notes.example.com/mcp` for `/mcp`, `https://notes.example.com/v1` for `/v1`, or configured resource alias).
4. `exp` is in the future and `nbf` / `iat` are valid within a max clock skew of `60s`.
5. `scope` (or `scp` array) parsed into canonical Rustidian scopes (with optional configurable claim-mapping table).
6. `sub` mapped to a non-disabled local user record to resolve `ServerRole` and per-vault `VaultPermission`.

---

## 3. OAuth 2.1 Profile for MCP, ChatGPT & Claude

Rustidian implements **OAuth 2.1** aligned with the **MCP Authorization Specification (`2025-11-25`)** so remote AI connectors (Claude, ChatGPT, VS Code, Cursor, custom MCP clients) and first-party desktop/web/CLI clients work out of the box with zero custom hacks.

### 3.1 Protected Resource Metadata (RFC 9728)

`rustidian-server` serves both the root and path-scoped RFC 9728 metadata documents:

- `GET /.well-known/oauth-protected-resource` (for `/v1` API)
- `GET /.well-known/oauth-protected-resource/mcp` (path-scoped for `/mcp` Streamable HTTP)

#### Example: `GET /.well-known/oauth-protected-resource/mcp`

```json
{
  "resource": "https://notes.example.com/mcp",
  "authorization_servers": [
    "https://notes.example.com"
  ],
  "scopes_supported": [
    "vaults:read",
    "notes:read",
    "notes:write",
    "notes:delete",
    "recovery:read",
    "recovery:write",
    "offline_access"
  ],
  "bearer_methods_supported": [
    "header"
  ],
  "resource_documentation": "https://notes.example.com/docs/mcp"
}
```

#### Example: `GET /.well-known/oauth-protected-resource` (REST `/v1`)

```json
{
  "resource": "https://notes.example.com/v1",
  "authorization_servers": [
    "https://notes.example.com"
  ],
  "scopes_supported": [
    "vaults:read",
    "vaults:write",
    "notes:read",
    "notes:write",
    "notes:delete",
    "recovery:read",
    "recovery:write",
    "profile:read",
    "profile:write",
    "admin:users",
    "admin:server",
    "offline_access"
  ],
  "bearer_methods_supported": [
    "header"
  ]
}
```

> **Interoperability Note**: Notice `scopes_supported` on `/mcp` intentionally advertises only the minimal scopes relevant to MCP note/vault workflows—avoiding `openid`, `email`, `profile`, or `admin:*` unless explicitly enabled—so Claude and ChatGPT do not request unnecessary identity scopes or fail consent validation.

### 3.2 `WWW-Authenticate` Challenge Headers (`401` and `403`)

Every unauthenticated or invalid-token request MUST return `401 Unauthorized` with a `WWW-Authenticate` header carrying `resource_metadata` per RFC 9728 Section 5.1 and MCP `2025-11-25`:

**Missing token on `/mcp`:**

```http
HTTP/1.1 401 Unauthorized
WWW-Authenticate: Bearer realm="rustidian", resource_metadata="https://notes.example.com/.well-known/oauth-protected-resource/mcp", scope="vaults:read notes:read"
Content-Type: application/problem+json

{
  "type": "https://rustidian.dev/problems/unauthorized",
  "title": "Authentication required",
  "status": 401,
  "code": "unauthorized",
  "detail": "Provide a valid OAuth 2.1 Bearer token."
}
```

**Expired, malformed, or wrong-audience token on `/v1/*`:**

```http
HTTP/1.1 401 Unauthorized
WWW-Authenticate: Bearer realm="rustidian", resource_metadata="https://notes.example.com/.well-known/oauth-protected-resource", error="invalid_token", error_description="Access token expired or audience mismatch"
Content-Type: application/problem+json
```

**Valid token missing a required scope (Step-Up Authorization, `403 Forbidden`):**

```http
HTTP/1.1 403 Forbidden
WWW-Authenticate: Bearer realm="rustidian", resource_metadata="https://notes.example.com/.well-known/oauth-protected-resource/mcp", error="insufficient_scope", scope="vaults:read notes:read notes:write"
Content-Type: application/problem+json

{
  "type": "https://rustidian.dev/problems/insufficient-scope",
  "title": "Insufficient OAuth scope",
  "status": 403,
  "code": "insufficient_scope",
  "detail": "This operation requires scope 'notes:write'.",
  "required_scopes": ["notes:write"]
}
```

> **Distinction between `insufficient_scope` and `forbidden`**:
> - Missing OAuth scope → `403` with `code: "insufficient_scope"` AND `WWW-Authenticate: Bearer ..., error="insufficient_scope", scope="..."` (signals MCP clients to trigger incremental/step-up OAuth consent).
> - User's `ServerRole` or per-vault `VaultPermission` denies the action → `403` with `code: "forbidden"` and NO `insufficient_scope` challenge (re-authorizing will not grant the user higher ACLs).

### 3.3 Authorization Server Metadata (RFC 8414)

Active when `auth_mode == "oauth2-embedded"`: `GET /.well-known/oauth-authorization-server`.

```json
{
  "issuer": "https://notes.example.com",
  "authorization_endpoint": "https://notes.example.com/oauth/authorize",
  "token_endpoint": "https://notes.example.com/oauth/token",
  "registration_endpoint": "https://notes.example.com/oauth/register",
  "revocation_endpoint": "https://notes.example.com/oauth/revoke",
  "jwks_uri": "https://notes.example.com/.well-known/jwks.json",
  "response_types_supported": ["code"],
  "grant_types_supported": ["authorization_code", "refresh_token"],
  "token_endpoint_auth_methods_supported": [
    "none",
    "client_secret_post",
    "client_secret_basic"
  ],
  "code_challenge_methods_supported": ["S256"],
  "scopes_supported": [
    "vaults:read",
    "vaults:write",
    "notes:read",
    "notes:write",
    "notes:delete",
    "recovery:read",
    "recovery:write",
    "profile:read",
    "profile:write",
    "admin:users",
    "admin:server",
    "offline_access"
  ],
  "client_id_metadata_document_supported": true,
  "resource_indicators_supported": true
}
```

### 3.4 Dual Client Identification: RFC 7591 DCR + CIMD

To support both existing OAuth 2.1 / ChatGPT / Claude connectors (which use Dynamic Client Registration) and newer MCP `2025-11-25` clients (which use Client ID Metadata Documents), `rustidian-server` MUST support **both** mechanisms simultaneously:

1. **RFC 7591 Dynamic Client Registration (`POST /oauth/register`)**:
   - Accepts public PKCE clients with `token_endpoint_auth_method: "none"` (no `client_secret` issued) as well as confidential clients (`client_secret_post` / `client_secret_basic`).
   - Validates `redirect_uris`: every URI MUST be `https://` or an RFC 8252 loopback URI (`http://127.0.0.1[:port]/...`, `http://[::1][:port]/...`, `http://localhost[:port]/...`), or an allowlisted native custom URI scheme (e.g., `rustidian://oauth/callback`). Wildcards, fragments (`#`), and non-loopback `http://` are rejected.
   - Rate-limited per IP and prunable via `DELETE /v1/admin/oauth-clients/{client_id}` (and automatic garbage collection of unused DCR clients after 30 days of zero issued tokens).

2. **OAuth Client ID Metadata Documents (CIMD, MCP `2025-11-25`)**:
   - When `client_id` in `/oauth/authorize` or `/oauth/token` is a valid `https://` URL with a non-empty path component (e.g., `https://client.example.com/oauth/client-metadata.json`), the server fetches the JSON document and verifies:
     - `document.client_id === client_id` (exact string match).
     - `redirect_uri` is an exact element of `document.redirect_uris`.
     - `token_endpoint_auth_method` is `"none"` (public PKCE client) or a supported public-key method; symmetric shared secrets (`client_secret_*`) are forbidden in CIMD documents.
   - **SSRF Defenses on CIMD Fetch**:
     - MUST enforce HTTPS (no HTTP downgrade, max 2 redirects, each re-validated).
     - MUST resolve DNS and block private/loopback/link-local/metadata IP ranges (`127.0.0.0/8`, `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `169.254.0.0/16`, `::1`, `fc00::/7`, `fe80::/10`).
     - Response body capped at `64 KiB`, timeout `5s`, cached honoring `Cache-Control` (clamped to `[60s, 24h]`).

### 3.5 Authorization Code + Mandatory PKCE (`S256`)

- **Allowed grants**: `authorization_code` and `refresh_token` ONLY. Implicit (`response_type=token`) and Resource Owner Password Credentials (`grant_type=password`) grants are **strictly forbidden**.
- **PKCE**:
  - `code_challenge` and `code_challenge_method=S256` are **mandatory** on every `/oauth/authorize` request (for both public and confidential clients).
  - `code_challenge_method=plain` MUST be rejected with `invalid_request`.
  - `code_verifier` is verified in constant time at `/oauth/token` using `BASE64URL(SHA256(ASCII(code_verifier))) == code_challenge`.
- **Authorization Code lifetime**: Single-use, expires in `60` seconds, bound to `(client_id, redirect_uri, user_id, approved_scopes, resource, code_challenge)`. Replaying an already-redeemed authorization code revokes any tokens issued from that code.
- **Consent Screen**: Displays client name (and verified origin host for CIMD), requested scopes with human-readable descriptions, target `resource`, and user's vaults accessible under those scopes. Consent is CSRF-protected and recorded per `(user_id, client_id, scope_set, resource)`.

### 3.6 Resource Indicators (RFC 8707)

- Clients SHOULD send `resource` on both `/oauth/authorize` and `/oauth/token` (e.g., `resource=https://notes.example.com/mcp` or `resource=https://notes.example.com/v1`).
- On `/oauth/token`, if `resource` was passed during `/oauth/authorize`, the token request's `resource` MUST match (or be a subset of) the authorized resource; otherwise reject with `invalid_target`.
- The issued JWT access token embeds `aud` set to the exact canonical resource URI (defaulting to the server's configured primary API/MCP resource if omitted by legacy clients only when explicitly permitted by server config; strict mode enforces explicit `resource`).
- The Resource Server rejects any token whose `aud` does not match the target endpoint's resource URI (`/mcp` vs `/v1`), preventing confused-deputy token replay across services.

### 3.7 Refresh Token Rotation, Reuse Detection & Revocation (RFC 7009)

- Refresh tokens are issued only when `offline_access` is requested and granted.
- Access token TTL: `900s` (15 minutes, configurable `300s..3600s`).
- Refresh token TTL: `30 days` sliding / `90 days` absolute maximum (configurable).
- **Mandatory Rotation**: Every `POST /oauth/token` with `grant_type=refresh_token` issues a brand-new refresh token and immediately invalidates the presented refresh token.
- **Reuse Detection**: Each refresh token belongs to a `family_id`. If an already-rotated (used) refresh token is presented again, the server MUST immediately revoke the **entire token family** (all refresh tokens and outstanding sessions in that chain), log an `oauth.refresh_reuse_detected` audit event, and return `400 {"error": "invalid_grant"}`.
- **Revocation (`POST /oauth/revoke`)**: Implements RFC 7009. Revoking a refresh token revokes its entire `family_id`. Always returns `200 OK` for syntactically valid requests.

### 3.8 Claude & ChatGPT Remote MCP Interoperability Checklist

Implementations MUST pass all items below before claiming remote MCP compatibility:

- [ ] **Path-scoped RFC 9728 metadata**: Both `GET /.well-known/oauth-protected-resource/mcp` and `GET /.well-known/oauth-protected-resource` return `200 application/json` with valid `resource` and `authorization_servers`.
- [ ] **Exact `WWW-Authenticate` on `401`**: Unauthenticated `POST /mcp` returns `401` with `Bearer realm="rustidian", resource_metadata="https://<host>/.well-known/oauth-protected-resource/mcp", scope="vaults:read notes:read"`.
- [ ] **Minimal advertised scopes**: Do NOT advertise `openid`, `email`, or `profile` in `scopes_supported` unless external OIDC requires them; keep MCP defaults focused (`vaults:read`, `notes:read`, `notes:write`, `notes:delete`, `recovery:read`, `recovery:write`, `offline_access`).
- [ ] **Dynamic Client Registration (RFC 7591)**: `POST /oauth/register` accepts public PKCE clients (`token_endpoint_auth_method: "none"`) with dynamic `redirect_uris` (including `https://claude.ai/api/mcp/auth_callback`, `https://claude.com/api/mcp/auth_callback`, `https://chatgpt.com/connector_platform_oauth_redirect`, and loopback callbacks) and returns `201 Created` with `client_id`.
- [ ] **CIMD support**: `/.well-known/oauth-authorization-server` advertises `"client_id_metadata_document_supported": true` and resolves HTTPS URL `client_id`s safely.
- [ ] **PKCE `S256` + RFC 8707 `resource`**: Both `/oauth/authorize` and `/oauth/token` accept and validate `code_challenge_method=S256` and `resource=https://<host>/mcp`.
- [ ] **Refresh tokens (`offline_access`)**: Granted cleanly with rotation so long-lived Claude/ChatGPT connectors stay connected without repeated interactive logins.
- [ ] **CORS & Preflight (Reverse Proxy Responsibility)**: `rustidian-server` does **not** emit CORS headers or handle browser `OPTIONS` preflight requests; CORS is the responsibility of the reverse proxy (e.g., Caddy, nginx, Traefik, or a local dev proxy) deployed in front of `rustidian-server`. When exposing `/v1/*`, `/mcp`, `/.well-known/*`, or `/oauth/*` to browser-based clients or MCP inspectors, configure the reverse proxy to return appropriate `Access-Control-Allow-Origin`, `Access-Control-Allow-Methods`, `Access-Control-Allow-Headers` (including `Authorization`, `Content-Type`, `Accept`, `If-Match`, `If-None-Match`, `MCP-Protocol-Version`, `Mcp-Session-Id`, `Last-Event-ID`, `X-Rustidian-Lock-Id`, `X-Rustidian-Mutation-Id`), and `Access-Control-Expose-Headers` (`ETag`, `Mcp-Session-Id`, `MCP-Protocol-Version`, `WWW-Authenticate`).
- [ ] **Valid TLS certificate**: Public deployment terminates TLS 1.2+/1.3 with a publicly trusted CA certificate (no self-signed certs for Claude/ChatGPT cloud connectors).

### 3.9 Personal Access Tokens (PATs) for CLI & Local `stdio`

Personal Access Tokens provide non-interactive authentication for `rustidian-cli`, automation scripts, and `rustidian-cli mcp serve --stdio` talking to a remote `rustidian-server`:

- **Format**: `rstd_pat_<8-char-public-id>_<32-byte-base64url-secret>` (e.g., `rstd_pat_9f4k2m8q_...`).
- **Storage**: Only the public prefix and `SHA-256(secret)` (or keyed HMAC-SHA256) are stored on the server; plaintext is returned **once** in `POST /v1/me/tokens`.
- **Scoping**: Each PAT carries an explicit subset of `OAuthScope`s and an optional `vault_ids` allowlist. Effective permissions are the intersection of the PAT's scopes/vaults and the owning user's current role & vault grants.
- **Strict Separation**: PATs are accepted in `Authorization: Bearer rstd_pat_...` on `/v1/*` and `/mcp`, and are **never** accepted on `/oauth/*` endpoints, cannot mint OAuth refresh tokens, and cannot elevate beyond their owning user's live permissions.

---

## 4. RBAC & Per-Vault ACL Matrix

Authorization is evaluated as a **strict conjunction** whenever `auth_mode != "none"`:

```text
allowed(caller, vault, op) =
    token_has_required_scopes(caller.token, op)
    AND token_vault_allowlist_permits(caller.token, vault)   // if PAT has vault_ids
    AND effective_vault_permission(caller.user, vault) >= required_vault_permission(op)
    AND server_role_permits(caller.user.role, op)
```

### 4.1 Server Roles (`ServerRole`)

| Role | Default Vault ACL (when no explicit `VaultGrant` exists) | User & Server Admin Capabilities |
| :--- | :--- | :--- |
| **`owner`** | `admin` on all vaults (cannot be locked out) | Full control: manage all users (including `owner`/`admin`), vault grants, vaults, invites, OAuth clients, audit log, and server settings. The last active `owner` cannot be demoted, disabled, or deleted. |
| **`admin`** | `admin` on all vaults unless explicitly overridden | Manage `member` and `viewer` accounts, invites, per-vault grants, vaults, OAuth clients, and read audit log. Cannot modify or delete `owner` accounts or promote users to `owner`. |
| **`member`** | Vault's `default_permission` (typically `none` or `read`) unless explicitly granted | Standard user; accesses vaults per explicit `VaultGrant`; manages own `/v1/me/*` and `/v1/profile/*`. |
| **`viewer`** | Capped at `read` even if vault default is higher (explicit `write`/`admin` grant rejected for `viewer`) | Read-only user across granted vaults; manages own `/v1/me/*` and `/v1/profile/*`. |

### 4.2 Per-Vault ACL (`VaultPermission`) × OAuth Scopes Matrix

| Operation Group | Minimum `VaultPermission` | Required `ServerRole` | Required OAuth Scope(s) |
| :--- | :--- | :--- | :--- |
| `GET /v1/health`, `GET /v1/capabilities`, `GET /.well-known/*` | — | Any (unauthenticated) | *(none)* |
| `GET /v1/vaults`, `GET /v1/vaults/{id}`, `/status`, `/config`, `/tree`, `/events`, `/bookmarks`, `/explorer-order`, `/workspaces`, `/table-layouts`, `/settings`, `POST /v1/uri/resolve` | `read` | Any | `vaults:read` |
| `POST /v1/vaults`, `DELETE /v1/vaults/{id}` | — (`admin` on target for DELETE) | `owner`, `admin` | `vaults:write` |
| `PATCH /v1/vaults/{id}`, `POST /reindex`, `PATCH /settings` | `admin` | Any with vault `admin` | `vaults:write` |
| Read notes, outline, blocks, links, backlinks, properties, attachments, search, query, dataview, resolve links, graph, facets, templates, random, list trash | `read` | Any | `notes:read` |
| `GET /v1/vaults/{id}/collab/ws` (`connectCollabWs`) — subscribe read-only | `read` | Any | `notes:read` *(upgrading a room subscription to `write` mode additionally requires `VaultPermission::Write`, non-`viewer` `ServerRole`, and `notes:write`)* |
| `GET /v1/vaults/{id}/collab/sessions`, `GET /v1/vaults/{id}/notes/{path}:collab`, `GET /v1/vaults/{id}/presence`, `PUT /v1/vaults/{id}/presence`, `GET /v1/vaults/{id}/locks` | `read` | Any | `notes:read` *(viewers may publish reading-only presence; non-GUI agent presence obeys `vault.settings.collab.show_agent_presence`)* |
| `POST /v1/vaults/{id}/notes/{path}:collab/sync` (`syncNoteCollab`) | `read` (pull-only) / `write` (when `updates_b64` non-empty) | Any (`read`) / `owner`, `admin`, `member` (`write`) | `notes:read` *(submitting non-empty `updates_b64` or `flush: true` also requires `notes:write` + vault `write`)* |
| Create/update/patch/duplicate notes (`PUT`/`PATCH /notes/{path}`), flush collab (`POST /notes/{path}:collab/flush`), acquire/renew advisory lock (`POST /locks/{path}` with `force=false`), release own lock (`DELETE /locks/{path}` with `force=false`), import HTML, patch/delete properties, upload/import attachments, create folders/copy folders, rename/move entries, create drawings, daily/periodic/unique notes, restore trash, edit bookmarks/explorer-order/workspaces/table-layouts | `write` | `owner`, `admin`, `member` | `notes:write` |
| Force-acquire or force-release another user's advisory lock (`POST` or `DELETE /v1/vaults/{id}/locks/{path}` with `force=true`) | `admin` | Any with vault `admin` (or server `owner`/`admin`) | `notes:write` *(audited as `lock.force_released`)* |
| `POST /v1/vaults/{id}/entries/trash` | `write` | `owner`, `admin`, `member` | `notes:delete` |
| List/read/diff File Recovery snapshots | `read` | Any | `recovery:read` |
| Restore File Recovery snapshot | `write` | `owner`, `admin`, `member` | `recovery:write` |
| Clear all File Recovery snapshots (`DELETE /recovery`) | `admin` | Any with vault `admin` | `recovery:write` |
| `GET /v1/me*`, `GET /v1/profile/*` | — | Any authenticated user | `profile:read` |
| `PATCH /v1/me`, `POST /v1/me/password`, manage own sessions/PATs/consents, update `/v1/profile/*` | — | Any authenticated user | `profile:write` |
| `/v1/admin/users*`, `/v1/admin/invites*` | — | `owner`, `admin` | `admin:users` |
| `/v1/admin/oauth-clients*`, `/v1/admin/audit-log`, `GET /v1/admin/collab/sessions`, `DELETE /v1/admin/collab/sessions/{session_id}` | — | `owner`, `admin` | `admin:server` |

> **Vault Visibility & Existence Privacy**: When a caller has `VaultPermission == "none"` for a vault, `GET /v1/vaults` omits that vault, and direct requests to `/v1/vaults/{vault_id}/*` return `404 Not Found` (avoiding vault-ID enumeration) unless the caller has `admin:users`/`admin:server`.

### 4.3 WebSocket Collaboration Authentication & Mid-Session Revocation

Real-time collaborative editing runs over a single multiplexed WebSocket per open vault at `GET /v1/vaults/{vault_id}/collab/ws` (`connectCollabWs`) as specified in [MULTIUSER_EDITING.md](../MULTIUSER_EDITING.md) §4 & §9.1.

1. **Subprotocol Negotiation**:
   - Clients MUST send `Sec-WebSocket-Protocol: rustidian.collab.v1` on the HTTP upgrade request. The server echoes `Sec-WebSocket-Protocol: rustidian.collab.v1` on `101 Switching Protocols` and rejects missing or unsupported subprotocols with `400 invalid_request`.
2. **Bearer Authentication & Constrained Browser Clients**:
   - **Native Desktop, Android, CLI & Server-to-Server Clients**: Authenticate with the standard `Authorization: Bearer <oauth_jwt_or_pat>` HTTP header during the WebSocket upgrade handshake.
   - **Browser WebSocket Clients** (which cannot attach custom `Authorization` headers to `new WebSocket(...)`): May pass a short-lived (`<= 30 s`), single-use opaque ticket via the WebSocket subprotocol list (`Sec-WebSocket-Protocol: rustidian.collab.v1, rustidian.auth.<ticket>`). Bearer tokens and WS tickets MUST NEVER be placed in URL query strings so credentials never leak into reverse-proxy, CDN, or server access logs.
   - Connecting requires `notes:read` scope and at least `VaultPermission::Read` on `{vault_id}`. Upgrading any document subscription (`subscribe_doc`) to `mode: "write"` additionally requires `vault.settings.collab.enabled == true`, `ServerRole != Viewer`, `VaultPermission::Write`, and `notes:write` scope (plus `vault_id` allowed by PAT `vault_ids` if applicable). Any `doc_update` frame sent on a read-only subscription is dropped untouched with `error(forbidden)`, logged, and disconnects the peer after repeated violations.
3. **Strict `Origin` Header Validation (CSWSH Defense)**:
   - Identical to `/mcp` (§5.1), `rustidian-server` validates the HTTP `Origin` header on every upgrade to `/v1/vaults/{vault_id}/collab/ws` even when `auth_mode == "none"`:
     - Absent `Origin` is permitted for native desktop/Android/CLI clients.
     - Present `Origin` MUST match `public_base_url`, a loopback origin (`http://127.0.0.1:<port>` / `http://localhost:<port>`), or an explicit `collab.allowed_origins` entry; otherwise the upgrade is rejected before switching protocols with `403 Forbidden` (`code: "forbidden"`).
4. **Immediate Mid-Session Revocation & Permission Changes**:
   - Every live WebSocket session subscribes to the server's internal authorization revocation bus:
     - **Grant downgrade (`write -> read`)**: Immediately downgrades all active `write` document subscriptions on the socket to `mode: "read"` and pushes a `permission_changed` frame so read-only observation continues safely without allowing further mutations.
     - **Grant removal (`-> none`), user suspension/deletion, session/PAT/OAuth client revocation, JWT expiry without refresh, or admin force disconnect (`DELETE /v1/admin/collab/sessions/{session_id}`)**: Immediately flushes any dirty in-memory CRDT state to disk, sends a `permission_revoked` frame (`reason`: `grant_removed`, `user_suspended`, `session_revoked`, `oauth_client_revoked`, `token_expired`, or `admin_disconnected`), and closes the WebSocket with close code `4001` (unauthorized) or `4003` (forbidden).

---

## 5. MCP Transport Specification

`rustidian-server` and `rustidian-cli` expose the Model Context Protocol over two transports that share identical JSON-RPC 2.0 semantics, tool/resource schemas, and authorization checks.

### 5.1 Streamable HTTP Transport (`/mcp`)

Conforms to **MCP Streamable HTTP (`2025-11-25`)** with backward compatibility for **`2025-06-18`** and **`2025-03-26`**.

#### Protocol Version Negotiation
- On `initialize`, the client sends `params.protocolVersion`; the server negotiates the highest mutually supported version from `["2025-11-25", "2025-06-18", "2025-03-26"]`.
- Subsequent HTTP requests MUST include `MCP-Protocol-Version: <negotiated-version>` (defaulting to `2025-03-26` only if omitted by legacy clients). Unsupported versions receive `400 Bad Request`.

#### Session Lifecycle (`Mcp-Session-Id`)
- On successful `initialize` via `POST /mcp`, the server generates a cryptographically random opaque `Mcp-Session-Id` (128+ bits of entropy, printable ASCII `0x21..=0x7E`) and returns it in the `Mcp-Session-Id` response header.
- All subsequent `POST /mcp`, `GET /mcp`, and `DELETE /mcp` calls for that session MUST include `Mcp-Session-Id`.
- Every session is bound to `(user_id, client_id, token_subject)` when auth is enabled; presenting another user's `Mcp-Session-Id` returns `403 Forbidden`.
- If a session expires or was terminated, the server returns `404 Not Found`; the client MUST start a fresh session with `initialize`.
- `DELETE /mcp` terminates the session immediately and returns `204 No Content`.

#### HTTP Method Semantics
- **`POST /mcp`**:
  - Client sends `Content-Type: application/json` and `Accept: application/json, text/event-stream`.
  - Body is a JSON-RPC 2.0 request, notification, or client response.
  - Notifications and client responses return `202 Accepted` with empty body.
  - Requests return either `200 OK` with `Content-Type: application/json` (fast synchronous calls) or `200 OK` with `Content-Type: text/event-stream` (streaming progress notifications followed by final JSON-RPC response).
- **`GET /mcp`**:
  - Client sends `Accept: text/event-stream` (and `Mcp-Session-Id`).
  - Opens a server-initiated SSE stream for `notifications/resources/updated`, `notifications/resources/list_changed`, and server requests.
  - Supports **`Last-Event-ID`** resumability: every SSE event carries a per-stream monotonic `id:`; reconnecting with `Last-Event-ID` replays missed events from the session buffer (default 256 events / 5 minutes).
- **`DELETE /mcp`**:
  - Terminates the session and closes any attached SSE streams.

#### Strict `Origin` Header Validation (DNS Rebinding Defense)
Even when `auth_mode == "none"` on `127.0.0.1`, `rustidian-server` MUST validate the HTTP `Origin` header on every request to `/mcp`:
- If `Origin` is absent (non-browser CLI / native MCP client / server-to-server connector), the request is allowed.
- If `Origin` is present, it MUST match either:
  1. The server's own origin (`public_base_url` or loopback `http://127.0.0.1:<port>` / `http://localhost:<port>`), OR
  2. An entry in the explicit `mcp.allowed_origins` allowlist.
- Any disallowed `Origin` MUST be rejected with **`403 Forbidden`** (`code: "forbidden"`) before processing JSON-RPC payloads.

#### MCP Authorization & Tool Error Mapping
- Transport-level missing/invalid token → HTTP `401` with `WWW-Authenticate` (`resource_metadata`).
- Tool call requiring a scope not in the caller's token (e.g., calling `write_note` with only `notes:read`) → HTTP `403` with `WWW-Authenticate: Bearer ..., error="insufficient_scope", scope="vaults:read notes:read notes:write"` so MCP clients can perform step-up authorization.
- Domain errors (note not found, `revision_mismatch` on CAS write, invalid query grammar) → HTTP `200` with JSON-RPC `result: { isError: true, content: [...] }` carrying the structured `ProblemDetails` fields (`code`, `current_revision`, etc.) so the LLM can recover cleanly (e.g., re-read note and retry CAS).

### 5.2 Local `stdio` Transport

Two entry points expose identical newline-delimited JSON-RPC 2.0 over `stdin`/`stdout`:

1. **`rustidian-server --stdio --vault <path>`**: Direct embedded engine process (zero network sockets opened, runs with `auth_mode: "none"` scoped strictly to the configured vault(s)).
2. **`rustidian-cli mcp serve --stdio [--profile <name>]`**: Thin local `stdio` bridge that forwards MCP calls to a remote `rustidian-server` over HTTPS using either:
   - `RUSTIDIAN_TOKEN` environment variable (PAT `rstd_pat_...` or OAuth access token), OR
   - Stored CLI profile credentials (`rustidian-cli server login`, OAuth 2.1 PKCE with rotating refresh token stored in OS keyring / `0600` config file).

**Framing & I/O Rules (Normative)**:
- Messages are UTF-8 JSON-RPC 2.0 objects separated by a single `\n` (no embedded unescaped newlines).
- **`stdout` is reserved exclusively for MCP JSON-RPC frames.** All logs, warnings, indexing progress, and diagnostics MUST be written exclusively to **`stderr`**.
- Exiting `stdin` (EOF) triggers a clean flush of any in-flight atomic saves and graceful shutdown with exit code `0`.

---

## 6. HTTP Wire Conventions

### 6.1 Versioning & Path Rules

- All REST endpoints live under `/v1`. Additive fields and optional query parameters are backward-compatible within `/v1`; breaking contract changes increment the major path prefix (`/v2`).
- Vault-relative paths (`{path}`) MUST use POSIX forward slashes (`/`), MUST NOT start with `/`, MUST NOT contain `..` or NUL bytes, and MUST resolve inside the vault root (symlinks escaping the vault root are rejected with `400 invalid_request` or `403 forbidden`).
- For custom-method note endpoints with a colon suffix (`/v1/vaults/{vault_id}/notes/{path}:outline`, `:blocks`, `:links`, `:backlinks`, `:properties`, `:properties/{key}`, `:duplicate`, `:import-html`, `:collab`, `:collab/sync`, `:collab/flush`), clients MUST percent-encode `/` inside `{path}` as `%2F` (e.g., `GET /v1/vaults/demo/notes/Projects%2FRoadmap.md:outline`).

### 6.2 Byte-Exact Markdown & Atomic Save Guarantees

Rustidian's core invariant applies identically over HTTP and MCP:
1. **No silent rewriting**: `GET /v1/vaults/{id}/notes/{path}` returns the exact UTF-8 bytes from disk (preserving `\r\n` vs `\n`, trailing newlines, frontmatter ordering, and YAML comments). `PUT` persists the exact supplied UTF-8 bytes.
2. **Atomic persistence**: Every write streams to a sibling staging file in the same directory, calls `fsync`, and atomically renames over the target path (creating parent directories if needed).
3. **External-change detection**: The server watches vault directories (and checks file metadata + SHA-256 on save) so edits made by external editors, Git, or desktop Rustidian immediately bump `revision` and emit SSE events.
4. **Surgical frontmatter edits**: `PATCH` / `DELETE /v1/vaults/{id}/notes/{path}:properties/{key}` edits only the byte span of the target key in YAML frontmatter. If the frontmatter contains unsupported constructs (YAML anchors/aliases, flow-style root mapping, duplicate keys, or syntax errors), the server MUST refuse rather than rewrite the file, returning `422 Unprocessable Entity` (`code: "unprocessable_entity"`).

### 6.3 Optimistic Concurrency (CAS), `ETag` & Conflict Policy

Every note, attachment, and mutable vault/profile metadata document exposes:
- `revision`: Opaque revision string (e.g., `rev_42_9f86d081`) combining vault revision / mtime metadata and content digest.
- `ETag`: Strong quoted HTTP entity tag matching `revision` (e.g., `"rev_42_9f86d081"`).
- `sha256`: Lowercase hex SHA-256 digest of the exact file bytes.

| Write Scenario | Request Header / Param | Server Behavior |
| :--- | :--- | :--- |
| Normal CAS update | `If-Match: "<rev>"` | Succeeds (`200`) if current revision matches; otherwise fails with `412 Precondition Failed` (`revision_mismatch`). |
| Create-only (noclobber) | `If-None-Match: "*"` | Succeeds (`201`) if path does not exist; fails with `412` (`revision_mismatch`) if path already exists. |
| Conflict copy | `If-Match: "<stale>"` + `on_conflict=copy` | Preserves existing file untouched; writes incoming bytes atomically to `<stem> conflict copy.<ext>` (or `<stem> conflict copy N.<ext>` if that path already exists, matching `src/vault.rs`), returns `201 Created` with `conflict_copy_of: "<original-path>"`. |
| Force overwrite | `on_conflict=overwrite` | Captures displaced disk bytes into File Recovery first, then atomically writes incoming bytes (`200 OK` with `snapshot_version_id`). |
| Unconditional `PUT` | *(no `If-Match`, default `on_conflict=fail`)* | Allowed for simple scripts; still snapshots displaced bytes into File Recovery per vault policy. Interactive clients (desktop, web, MCP) SHOULD always send `If-Match`. |
| Concurrent surgical `PATCH` (`patchNote`) | `base_revision` + `edits` OR `three_way_text` (optional `If-Match`, `X-Rustidian-Lock-Id`) | When a live CRDT `CollabRoom` is active, maps `edits` (UTF-8 byte spans) or `imara-diff` hunks from `three_way_text` onto CRDT relative anchors and injects one atomic `origin="http-patch"` transaction—merging cleanly with live human edits without moving peer cursors or disrupting undo history. Returns `412` (`revision_mismatch`) if `strict: true` and `base_revision` is unknown or overlaps an ambiguous edit. |

**`412 Precondition Failed` payload (`RevisionMismatchProblem`)**:

When a stateless `PUT` fails while a collaborative session is active on the note, `RevisionMismatchProblem` includes optional `active_collab_session` and `active_editors_count` fields signaling the caller to switch to `PATCH /v1/vaults/{vault_id}/notes/{path}` (`patchNote`) or `POST /v1/vaults/{vault_id}/notes/{path}:collab/sync` (`syncNoteCollab`):

```json
{
  "type": "https://rustidian.dev/problems/revision-mismatch",
  "title": "Revision mismatch",
  "status": 412,
  "code": "revision_mismatch",
  "detail": "The note was modified externally since revision rev_41_a1b2c3d4.",
  "current_revision": "rev_42_9f86d081",
  "current_sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
  "modified_at": "2026-04-15T14:32:10Z",
  "active_collab_session": true,
  "active_editors_count": 2
}
```

### 6.4 Large-File Byte-Range Paging (`>= 256 KiB`)

Mirroring Rustidian's `src/paged.rs` threshold (`262,144` bytes / `16,384`-byte page size):
- Notes with `bytes >= 262144` set `paged: true` in `NoteSummary`.
- `GET /v1/vaults/{id}/notes/{path}?offset=0&limit=16384` returns a UTF-8 character-boundary-aligned slice (`content`), `total_bytes`, `offset`, `truncated: true`, and `next_offset` so mobile/web/MCP clients can read multi-megabyte notes incrementally without OOM or invalid UTF-8 splits.
- Attachments (`GET /v1/vaults/{id}/attachments/{path}`) support standard RFC 9110 HTTP `Range: bytes=...` (`206 Partial Content`).

### 6.5 Realtime Vault Events (SSE)

`GET /v1/vaults/{vault_id}/events` streams `text/event-stream` frames:

```text
id: 1042
event: note.upserted
data: {"id":"1042","event":"note.upserted","vault_id":"demo","vault_revision":42,"timestamp":"2026-04-15T14:32:10Z","mutation_id":"mut_01J8Z...","payload":{"path":"Projects/Roadmap.md","revision":"rev_42_9f86d081","bytes":4812}}

id: 1043
event: heartbeat
data: {"id":"1043","event":"heartbeat","vault_id":"demo","vault_revision":42,"timestamp":"2026-04-15T14:32:40Z","mutation_id":null,"payload":{}}
```

- **Envelope (`VaultEventEnvelope`)**: Required fields `id`, `event`, `vault_id`, `vault_revision`, `timestamp`, `payload`; optional nullable `mutation_id` (client-supplied or server-generated mutation correlation ID for self-save deduplication).
- **Canonical event types (24)**: `note.upserted`, `note.deleted`, `note.renamed`, `folder.created`, `folder.deleted`, `attachment.upserted`, `attachment.deleted`, `config.changed`, `trash.changed`, `recovery.snapshot_recorded`, `recovery.cleared`, `bookmarks.updated`, `explorer_order.updated`, `workspaces.updated`, `table_layouts.updated`, `profile.updated`, `auth.permissions_changed`, `vault.reindexed`, `vault.resync_required`, `collab.session_started`, `collab.session_ended`, `collab.presence_changed`, `lock.changed`, `heartbeat`.
- **Resumability**: Clients reconnect with `Last-Event-ID: 1042` (or `?last_event_id=1042`). If the event is still in the server's ring buffer (default 2,048 events), all subsequent events are replayed in order. If evicted, the server emits `event: vault.resync_required` so the client refreshes `/tree` and open tabs.
- **Keepalive**: Server sends an `event: heartbeat` JSON frame every 30 seconds to prevent idle reverse-proxy timeouts.

### 6.6 Pagination

Collection endpoints (`/v1/vaults/{id}/notes`, `/attachments`, `/trash`, `/search/query`, `/v1/admin/users`, `/invites`, `/oauth-clients`, `/audit-log`) use opaque cursor pagination:
- Query params: `cursor` (opaque URL-safe string) and `limit` (default `100`, max `500`).
- Response fields: `items` (or `matches`) and `next_cursor` (`null` when no more pages remain).

### 6.7 Rate Limiting

- Rate-limited endpoints return `429 Too Many Requests` (`code: "rate_limited"`) with `Retry-After: <seconds>` and standard `RateLimit-Limit`, `RateLimit-Remaining`, `RateLimit-Reset` headers.
- Default tiers (configurable; disabled on loopback when `auth_mode == "none"`):
  - Auth / OAuth (`/oauth/token`, `/oauth/register`, `/oauth/authorize` POST): strict per-IP and per-account token bucket (e.g., `20 req/min` burst `10`).
  - Vault reads / search / graph: generous bucket (e.g., `300 req/min` per user/token).
  - Vault writes / uploads: moderate bucket (e.g., `120 req/min` per user/token).

### 6.8 RFC 9457 Problem Details Error Contract

All non-2xx error responses on `/v1/*` (and non-OAuth errors) MUST return `Content-Type: application/problem+json` conforming to RFC 9457 with one of the 17 canonical `code` values:

| `code` | Typical HTTP Status | Retryable? | Notes |
| :--- | :---: | :---: | :--- |
| `invalid_request` | `400` | No | Malformed JSON, invalid query grammar, invalid path/traversal, unsupported MCP protocol version. |
| `unauthorized` | `401` | After re-auth | Missing, expired, invalid, or wrong-audience token; includes `WWW-Authenticate`. |
| `insufficient_scope` | `403` | After step-up | Valid token lacks required OAuth scope; includes `WWW-Authenticate` (`error="insufficient_scope"`) and `required_scopes`. |
| `forbidden` | `403` | No | Denied by `ServerRole`, `VaultPermission`, PAT `vault_ids`, or disallowed MCP/collab `Origin`. |
| `not_found` | `404` | No | Vault, note, attachment, version, trash item, user, or expired MCP session not found. |
| `conflict` | `409` | No | Target already exists (noclobber `POST`), duplicate username/workspace, or last-owner invariant. |
| `collab_limit_reached` | `409` | After editor leaves | Active collaborative editors on the target note reached `min(vault.collab.max_editors_per_note, server.limits.max_collab_editors_per_note)`. |
| `revision_mismatch` | `412` | After merge | `If-Match` / `If-None-Match` failed; includes `current_revision`, `current_sha256`, `modified_at`, and optional `active_collab_session` / `active_editors_count`. |
| `payload_too_large` | `413` | No | Body exceeds `limits.max_note_bytes`, `limits.max_attachment_bytes`, or `limits.max_collab_update_bytes`. |
| `unsupported_media_type` | `415` | No | Unsupported request `Content-Type`. |
| `unprocessable_entity` | `422` | No | Unsafe surgical YAML frontmatter isolation, invalid byte-range edit bounds, or unconvertible HTML input. |
| `locked` | `423` | After unlock/expiry | Target entry is held under an active advisory lease lock by another user/session; returns `LockedProblem` (`lock_id`, `owner_user_id`, `owner_display_name`, `expires_at`, `reason`). |
| `rate_limited` | `429` | Yes | Exceeded rate limit; honor `Retry-After`. |
| `auth_disabled` | `501` | No | OAuth or account endpoint called while `auth_mode == "none"`. |
| `capability_unsupported` | `501` | No | Operation not supported in current `auth_mode` (e.g., `/v1/me/password` in `oauth2-external`). |
| `internal_error` | `500` | Maybe | Unexpected server/I/O error (never leaks stack traces or host paths to clients). |
| `service_unavailable` | `503` | Yes | Server starting, shutting down, or vault temporarily unavailable. |
