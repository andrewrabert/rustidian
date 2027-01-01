# Rustidian User Management & Server Connection UI Specification

**Status:** Draft (Implementation-Ready egui UI Specification)  
**Edition:** Rust 2024 (`rust-version = "1.95"`)  
**Companion Specs:** [Spec Index](./README.md) · [Client–Server Architecture](./CLIENT_SERVER_ARCHITECTURE.md) · [Multiuser Editing](./MULTIUSER_EDITING.md) · [Auth & MCP](./api/AUTH_AND_MCP.md) · [OpenAPI 3.1](./api/openapi.yaml) · [CLI Surface](./CLI_SURFACE.md) · [Surface Parity](./SURFACE_PARITY.md)

---

## 1. Design Principles & Server-Blind Separation

### 1.1 Architectural Boundary (Server-Blind Core UI)

All everyday notebook UI modules—editor (`src/editor_ui.rs`), live/reading preview (`src/preview.rs`), file explorer (`src/file_tree.rs`), Quick Open & search (`src/app.rs`), graph (`src/graph_ui.rs`), properties (`src/properties_ui.rs`), tables (`src/table_ui.rs`), file recovery (`src/recovery_ui.rs`), workspaces (`src/workspace_ui.rs`), embeds (`src/note_embed_ui.rs`), page preview (`src/page_preview.rs`), and move/rename dialogs (`src/file_move_ui.rs`)—MUST remain **100% blind** to whether the active vault is local or remote.

- Every workspace view operates solely on `&VaultSnapshot`, `VaultIdentity`, `VaultCapabilities`, `AssetProvider`, `ClientBridge`, and (when `VaultCapabilities::realtime_collab == true`) `CollabDocHandle`.
- Read-only enforcement (e.g., `viewer` role or `read` vault grant) flows from `identity.capabilities.can_write == false` (or `CollabDocHandle::mode() == CollabMode::Read`), never from checking server URLs or roles inside editor views.
- **Specification Ownership Boundary With [Multiuser Editing](./MULTIUSER_EDITING.md)**:
  - **`MULTIUSER_EDITING.md` §8** owns all **in-editor collaborative chrome**—the collaborator avatar stack, palette-harmonized remote cursors & selections, Follow Mode, live sync status chip, offline WAL indicator/banner, and binary advisory lock banner—all kept strictly server-blind behind `CollabDocHandle` and `VaultCapabilities`.
  - **`USER_MANAGEMENT_UI.md` (this spec)** owns **Vault Collaboration Settings** (`PATCH /v1/vaults/{vault_id}/settings`), **Live Vault Presence badges in the Server & Vault Switcher**, **Admin Active Collaborative Sessions monitoring & forced disconnect** (`Page::Users` Tab 5), and **mid-session permission downgrade/revocation UX**.
- All server connection, authentication, self-service account, and multi-user administration UI is strictly isolated into **three dedicated surfaces** plus one non-blocking workspace health banner:

| Surface | Module | Entry Points | Visibility Condition |
| :--- | :--- | :--- | :--- |
| **1. Server & Vault Switcher** | `src/vault_manager.rs` *(evolved)* | Vault switcher button, `Server: Manage servers & vaults`, `Open another vault`, `Create new vault` | Always available (local vaults + optional remote server profiles, live vault active-editor badges, and vault collaboration settings). |
| **2. Settings → Account & Server** | `src/settings_ui.rs` (`Page::Account`) + `src/account_ui.rs` | Settings sidebar (`Account & Server`), `Account: Open account & server settings`, clicking connection status pill | Visible when connected to a **Remote Server** or **Local Daemon**; also shown in **Local Embedded** mode as a compact server card offering "Connect to a remote server…" so users can discover remote workflows without cluttering local use. |
| **3. Settings → Users & Access** | `src/settings_ui.rs` (`Page::Users`) + `src/admin_ui.rs` | Settings sidebar (`Users & Access`), `Admin: Manage users & access`, `Admin: View active collaborative sessions` | **Strictly hidden** unless ALL hold: (1) `capabilities.auth_mode != AuthMode::None`, (2) `ServerClient::admin().is_some()`, and (3) caller `ServerRole` is `owner` or `admin` (with at least one of `admin:users` or `admin:server` scopes). |
| **4. Reconnect / Auth & Permission Health Banner** | `src/app.rs` (workspace strip) | Automatic on remote SSE/WS drop, offline WAL pending edits, `401` refresh failure, or mid-session `permission_changed` / `permission_revoked` frame | Hidden in Local Embedded mode and when remote connection and permissions are healthy. |

> **Zero-Overhead Local Default**: When a user only opens local folders in Mode 1 (Local Embedded, `auth_mode == "none"`), zero login prompts, zero account badges, zero network sockets, and zero admin tabs appear anywhere in the chrome.

### 1.2 Theme, Palette, Spacing & Platform Compliance

Every new modal, card, drawer, badge, table, and button MUST comply with Rustidian's existing visual system and test invariants:

1. **All 9 Built-in & Custom Palettes (`src/palette.rs`, `src/theme.rs`)**:
   - Supports all 9 palettes in both Light and Dark appearances (`System`, `Dark`, `Light`):
     1. `Original teal` (`Palette::Teal`)
     2. `Love Space` (`Palette::LoveSpace`)
     3. `Elpis Gold` (`Palette::ElpisGold`)
     4. `Signature` (`Palette::Signature`)
     5. `Kanagawa` (`Palette::Kanagawa`)
     6. `Midnight Ice` (`Palette::MidnightIce`)
     7. `Forest` (`Palette::Forest`)
     8. `Christmas` (`Palette::Christmas`)
     9. `Custom` (`Palette::Custom` — user CSS variables via `theme::custom`)
   - Never hardcode neutral gray, background, or accent RGB values. Always derive colors from `ui.visuals()` (`window_fill`, `panel_fill`, `faint_bg_color`, `text_color()`, `weak_text_color()`, `warn_fg_color`, `error_fg_color`, `selection.bg_fill`) and `theme::accent(ui)` / `theme::palette_colors(...)`.
   - Status badges (e.g., `Connected`, `Reconnecting…`, `Signed out`, `Offline`, `Suspended`) use translucent tints blended over `ui.visuals().faint_bg_color` with contrast-checked foregrounds (minimum 4.5:1 WCAG AA contrast, matching `theme::highlight_text`).
2. **Custom CSS & Button Outlines**:
   - Respect `theme::button_outlines(ctx)` for all secondary buttons (`theme::Kind::Outline`).
   - Use `theme::button(ui, label, kind)` with `theme::Kind::{Primary, Outline, Ghost, Destructive}`, `theme::text_field(...)`, `theme::dialog_frame(ctx)`, `theme::dialog_header(ui, title, close_label)`, `theme::dialog_style(ui)`, `theme::menu_style(ui)`, `theme::icon_button(...)`, `theme::icon_toggle(...)`, and `settings_ui::group(...)` / `row(...)` / `switch(...)`.
3. **Strict Spacing Scale (`tests/spacing_scale.rs`)**:
   - `tests/spacing_scale.rs` statically scans all chrome files in `src/` and **fails the build** on raw numeric gaps, margins, paddings, or control heights.
   - Every new file (`src/account_ui.rs`, `src/admin_ui.rs`, updated `src/vault_manager.rs`, `src/settings_ui.rs`) MUST exclusively use `theme::space::*` (`XXS = 2`, `XS = 4`, `S = 8`, `M = 12`, `L = 16`, `XL = 24`, `XXL = 32`, `HAIRLINE = 1`, `INSET = 12`, `ROW = 28`, `CONTROL_SM = 28`, `CONTROL = 32`, `ICON_SM = 14`, `ICON = 16`, `SETTINGS_CONTROL_WIDTH = 180`) and `theme::radius::*` (`ROW = 4`, `CONTROL = 6`, `CARD = 8`, `DIALOG = 10`).
4. **Desktop Modal Bounds & Android Full-Screen Safe-Area Dialogs**:
   - **Desktop**:
     - Vault & Server Switcher modal: width `(ctx.content_rect().width() - 96.0).clamp(160.0, 620.0)`, max height `(ctx.content_rect().height() - 96.0).max(160.0)`.
     - Settings modal (including `Page::Account` and `Page::Users`): width `(ctx.content_rect().width() - 48.0).clamp(360.0, 960.0)`, height `(ctx.content_rect().height() - 100.0).clamp(260.0, 672.0)`.
     - Nested confirmation / show-once secret modals: width `(ctx.content_rect().width() - 96.0).clamp(280.0, 480.0)`, rendered via `egui::Modal` above the parent modal with `Escape` closing only the topmost modal.
   - **Android (`cfg!(target_os = "android")`)**:
     - All dialogs (Switcher, Add Server, Sign-In, Settings `Account`/`Users`, and sub-modals) occupy the full safe area inside `ctx.content_rect()` (already inset by `android_host.rs::Screen::safe_area_insets()` covering `systemBars | displayCutout | ime`).
     - Narrow viewports (`width < 520.0`): Settings collapses its two-column sidebar+content layout into a single-column stack with a top back-bar (`← Settings`), multi-column admin tables collapse into stacked card rows (no horizontal scroll trapping), and soft-keyboard (`ime`) appearance shrinks the scroll viewport cleanly without obscuring the active `TextEdit`.
5. **New Icons (`src/theme.rs::Icon`)**:
   - Extend `theme::Icon` (keeping monochrome vector/SVG parity with existing 60 icons): `Server`, `Cloud`, `Account`, `Users`, `Shield`, `Key`, `Refresh`, `SignOut`, `Link`, `Warning` (or reuse `CalloutWarning`).

---

## 2. Surface 1: Server & Connection Manager (Vault Switcher Evolution)

`src/vault_manager.rs` evolves from a local-folder chooser into a unified **Servers & Vaults** manager while keeping the local-only workflow fast, familiar, and backwards-compatible with existing `vaults.json`, pinned `~/Desktop`, and default-vault behavior.

### 2.1 Layout & Wireframe

```text
+----------------------------------------------------------------------+
| Open another vault                                              [ X ]|
+----------------------------------------------------------------------+
| LOCAL VAULTS                                                         |
| +------------------------------------------------------------------+ |
| | [*] Desktop  ·  Pinned                                      [...] | |
| |     /home/user/Desktop                                           | |
| | [ ] notes  ·  Default                                       [...] | |
| |     /home/user/notes                                             | |
| | [ ] demo-vault                                              [...] | |
| |     /path/to/demo-vault                                          | |
| +------------------------------------------------------------------+ |
|                                                                      |
| REMOTE SERVERS                                 [ + Add server… ]     |
| +------------------------------------------------------------------+ |
| | (v) Home Server  https://notes.example.com    [● Connected] [...] | |
| |     Signed in as alice (owner) · OAuth 2.1                       | |
| |   +------------------------------------------------------------+ | |
| |   |  Work Vault        [● 2 editing] · write · 142 notes  [...] | | |
| |   |  Shared Handbook                   read  ·  38 notes  [...] | | |
| |   |  [ + Create remote vault… ]                                | | |
| |   +------------------------------------------------------------+ | |
| |                                                                  | |
| | (>) Local Daemon  unix:///run/user/1000/rustidian/server.sock    | |
| |     [● Connected] · auth: none                             [...] | |
| |                                                                  | |
| | (>) Team Wiki  https://wiki.team.internal                        | |
| |     [○ Auth required] · Sign in to browse vaults  [Sign in][...] | |
| +------------------------------------------------------------------+ |
|                                                                      |
| +------------------------------------------------------------------+ |
| | Open a local folder        Use an existing folder      [  Open  ] | |
| | ---------------------------------------------------------------- | |
| | Create a local vault       Start a new folder          [ Create ] | |
| | ---------------------------------------------------------------- | |
| | Default vault              /home/user/notes    [Use current][Clr] | |
| +------------------------------------------------------------------+ |
+----------------------------------------------------------------------+
```

### 2.2 Grouping, Pinning & Status Badges

1. **Local Vaults Section**:
   - Preserves `src/vaults.rs` exact ordering: active pins first (`~/Desktop` if present and not dismissed, followed by the resolved default vault from `RUSTIDIAN_DEFAULT_VAULT` or saved `default-vault`), then MRU recent local folders.
   - Row menu (`[...]`) preserves existing actions: `Set as default vault` / `Clear default vault` and `Remove from list`.
   - Clicking a local vault closes the modal and switches to `LocalClient` for that folder.
2. **Remote Servers Section**:
   - Lists saved server profiles from `$XDG_DATA_HOME/rustidian/servers.json` (or extended `vaults.json` v2 schema with transparent v1 migration; never stores secrets).
   - Each server header shows: disclosure chevron, user-chosen display name (defaults to host/socket label), endpoint URL/socket, **Connection Status Badge**, and server overflow menu (`[...]`: `Refresh vaults`, `Sign in` / `Sign out`, `Edit server…`, `Account & Server settings…`, `Remove server`).
   - **Connection Status Badges** (strictly 5 states):
     | Badge | Visual Token | Meaning & Inline Action |
     | :--- | :--- | :--- |
     | `Connected` | Accent/positive dot + weak text | Healthy REST + active SSE stream (or reachable daemon). Vault list expanded/selectable. |
     | `Reconnecting…` | Warning tint + 12 px spinner | Transient network/SSE drop; exponential backoff in progress. Shows last cached vault list (dimmed with tooltip). |
     | `Signed out` | Neutral muted badge | User explicitly signed out or no token stored yet. Shows inline `Sign in` button. |
     | `Auth required` | Warning badge | `401` received and refresh token expired/revoked (or PAT revoked). Shows inline `Sign in` button. |
     | `Offline` | Error/muted badge | Unreachable host, DNS/TLS error, or daemon socket not running. Shows inline `Retry` button + hover tooltip with concise diagnostic. |
   - **Remote Vault Rows**:
     - Show vault name, optional **live active-editor count badge** (e.g., `2 editing` subtle accent pill, probe `server-vault-editors:<server_id>/<vault_id>`) when `ServerFeatures.realtime_collab == true` and active editors `> 0`, effective `VaultPermission` pill (`admin`, `write`, `read`), note count (`note_count`), and `Current` highlight if active. Active-editor counts update non-blockingly via background poll (`GET /v1/vaults/{vault_id}/collab/sessions`) while the switcher is open or live SSE events (`collab.session_started` / `collab.session_ended` on connected vaults); zero editors or `realtime_collab == false` hides the badge completely.
     - Per-vault overflow menu (`[...]`):
       - `Set as default vault` / `Clear default vault` (stores `(ServerId, VaultId)` target).
       - `Rename / Edit vault & collaboration settings…` — visible only when caller has `VaultPermission::Admin` (or `owner`/`admin` role) AND `vaults:write` scope (`PATCH /v1/vaults/{vault_id}` and, when `ServerFeatures.realtime_collab == true`, `PATCH /v1/vaults/{vault_id}/settings`).
       - `Remove vault from server…` — visible only when caller has `owner`/`admin` role, `VaultPermission::Admin`, AND `vaults:write` scope (`DELETE /v1/vaults/{vault_id}`).
   - **"+ Create remote vault…"** row inside a connected server section:
     - Visible only when `auth_mode == "none"` OR (`role` in `{owner, admin}` AND token has `vaults:write` scope).

### 2.3 Add / Edit Remote Server Modal

Triggered by `[ + Add server… ]` (or server menu `Edit server…`). Uses a nested modal (`server-add`) or sub-page inside `vault_manager.rs` (same pattern as `Page::Create`).

```text
+----------------------------------------------------------+
| Add remote server                                  [ X ] |
+----------------------------------------------------------+
| Server URL                                               |
| [ https://notes.example.com                            ] |
|                                                          |
| Display name (optional)                                  |
| [ Home Server                                          ] |
|                                                          |
| ( ) Testing connection…  [spinner]                       |
|                                                          |
| [✓] Connected to rustidian-server v0.1.0 (API v1)        |
|     Auth mode: OAuth 2.1 (Built-in)                      |
|     Features: SSE realtime · File recovery · Dataview    |
|                                                          |
|  [!] Non-TLS warning (only when plain http:// on LAN):   |
|  Plain HTTP sends credentials and notes unencrypted.     |
|  [ ] I understand and trust this private network         |
|                                                          |
|                       [ Cancel ]  [ Connect / Sign in ]  |
+----------------------------------------------------------+
```

#### URL Validation & Capability Probe Flow

1. **Normalization**: Trims whitespace, strips trailing `/`, rejects embedded credentials (`user:pass@host`), fragments, and query strings.
2. **Transport Security Rules**:
   - `https://...` — **Allowed by default** (recommended).
   - `unix:///path/to/server.sock` (Linux/macOS local daemon) — **Allowed** (desktop only; hidden on Android).
   - `http://127.0.0.1[:port]`, `http://[::1][:port]`, `http://localhost[:port]` — **Allowed** without warning (loopback local daemon/dev).
   - Non-loopback `http://...` (e.g., LAN IP or WireGuard host) — **Blocked by default**. Displays an inline warning banner (`theme::Icon::CalloutWarning` + `warn_fg_color`) explaining unencrypted transit and requires an explicit opt-in checkbox (`Allow insecure HTTP for this private network`) before `Test` / `Connect` is enabled. Note: per [AUTH_AND_MCP.md](./api/AUTH_AND_MCP.md) §2.2, `oauth2-embedded` and `oauth2-external` servers require HTTPS for non-loopback `public_base_url`; if a probed non-loopback HTTP server advertises OAuth, show a clear diagnostic that HTTPS is required for OAuth sign-in.
3. **Capability Probe (`GET /v1/capabilities`)**:
   - Triggered automatically (debounced or on `Test connection` / Enter) on a background worker via `ClientBridge` with a 10 s timeout.
   - Reads `CapabilitiesResponse`: `version`, `api_version`, `auth_mode` (`"none"` | `"oauth2-embedded"` | `"oauth2-external"`), `issuer`, `features`, `limits`.
   - Rejects incompatible `api_version != "v1"` with an actionable upgrade message.
   - **Auto-Detection Next Step**:
     - `auth_mode == "none"` → primary CTA reads **`Connect`**. Clicking saves the server profile, immediately calls `GET /v1/vaults`, and opens the server's vault list.
     - `auth_mode == "oauth2-embedded"` or `"oauth2-external"` → primary CTA reads **`Sign in…`**, with a secondary link **`Use Personal Access Token instead`**.

### 2.4 OAuth 2.1 Sign-In Flow (PKCE `S256` + RFC 8707 `resource`)

Implements the exact OAuth 2.1 Authorization Code + mandatory PKCE (`S256`) + RFC 8707 `resource` flow specified in [AUTH_AND_MCP.md](./api/AUTH_AND_MCP.md) §3.

#### Discovery & Request Construction

1. Fetch `GET /.well-known/oauth-protected-resource` (for `/v1` API) → extract `resource` (e.g., `https://notes.example.com/v1`), `authorization_servers[0]`, and `scopes_supported`.
2. Fetch `<authorization_server>/.well-known/oauth-authorization-server` → extract `authorization_endpoint`, `token_endpoint`, `registration_endpoint`, `revocation_endpoint`, `code_challenge_methods_supported` (must include `"S256"`).
3. **Client Registration**:
   - If using DCR and no cached `client_id` exists for this `(server_id, platform)`: `POST <registration_endpoint>` with `client_name: "Rustidian Desktop"` (or `"Rustidian Android"`), `redirect_uris`, `grant_types: ["authorization_code", "refresh_token"]`, `response_types: ["code"]`, `token_endpoint_auth_method: "none"`.
   - If `client_id_metadata_document_supported == true` and a first-party CIMD URL is configured, that HTTPS URL may be used directly without DCR.
4. Generate cryptographic random `state` (32 bytes base64url) and PKCE `code_verifier` (64 bytes base64url) with `code_challenge = BASE64URL(SHA256(code_verifier))`.
5. Request scopes intersecting `scopes_supported` with the full interactive desktop set: `vaults:read vaults:write notes:read notes:write notes:delete recovery:read recovery:write profile:read profile:write admin:users admin:server offline_access` (server consent & role enforcement narrows effective privileges; non-admins simply do not receive or cannot exercise admin endpoints).
6. Include `resource=<protected_resource_uri>` (RFC 8707) on BOTH `/oauth/authorize` and `/oauth/token`.

#### Platform Delivery Variants

1. **Primary Desktop Flow (Linux / macOS — RFC 8252 Loopback)**:
   - Bind an ephemeral TCP listener on `127.0.0.1:0` (strictly loopback, timeout 5 minutes).
   - Set `redirect_uri = http://127.0.0.1:<ephemeral-port>/callback`.
   - Launch the system browser via `xdg-open` / `open` with the authorization URL.
   - Display a cancellable **"Waiting for browser sign-in…"** modal:
     ```text
     +------------------------------------------------------+
     | Sign in to Home Server                         [ X ] |
     +------------------------------------------------------+
     |  (spinner) Waiting for you to finish signing in in   |
     |            your browser…                             |
     |                                                      |
     |  Server: https://notes.example.com                   |
     |  Mode:   OAuth 2.1 (Built-in)                        |
     |                                                      |
     |  Didn't open? [ Copy sign-in link ]  [ Reopen ]      |
     |  Headless?    [ Sign in with Personal Access Token ] |
     |                                                      |
     |                                         [ Cancel ]   |
     +------------------------------------------------------+
     ```
   - On callback receipt: verify `state` in constant time, respond to the browser with a clean minimal HTML page ("Signed in to Rustidian — you may close this tab"), shut down the ephemeral listener immediately, exchange `code` + `code_verifier` + `resource` at `POST <token_endpoint>`, store tokens securely, call `GET /v1/me` and `GET /v1/vaults`, and close the modal.
   - On `Cancel` or modal close: abort the loopback listener, zeroize `code_verifier`, and return cleanly without altering existing tokens.

2. **Android Flow (`cfg!(target_os = "android")`)**:
   - Uses `redirect_uri = rustidian://oauth/callback` (registered via Android `<intent-filter>` in `AndroidManifest.xml`, or verified HTTPS App Link when configured).
   - Opens Chrome Custom Tabs (preferred for shared SSO cookies and seamless return) or system browser via JNI intent.
   - Displays the same full-screen cancellable waiting state with "Copy sign-in link" and "Use Personal Access Token" fallback.
   - When Android delivers `rustidian://oauth/callback?code=...&state=...` via `onNewIntent`, `android_host.rs` forwards it into `ClientBridge`, verifying `state` and completing the PKCE token exchange.

3. **Headless / Fallback Flow (Personal Access Token)**:
   - Accessible from both Add Server and the Waiting modal via **`Use Personal Access Token`**.
   - Single password-masked `TextEdit` (`password(true)`) accepting `rstd_pat_...`, with an optional eye-reveal toggle and format validation (`starts_with("rstd_pat_")`).
   - Validates by calling `GET /v1/me` and `GET /v1/vaults` with `Authorization: Bearer <pat>`.
   - On `200 OK`: stores the PAT in secure token storage tagged as `CredentialKind::PersonalAccessToken` (no OAuth refresh loop). On `401`: displays inline error ("Invalid or expired Personal Access Token") and keeps focus in the field.

#### Secure Token Storage Contract

- **Linux**: Primary: OS Secret Service (`org.freedesktop.secrets` via D-Bus / `keyring`) or kernel `keyutils`. Fallback (headless/minimal WM without Secret Service): restricted file `$XDG_STATE_HOME/rustidian/credentials.enc` (`0600`, parent dir `0700`) with an explicit non-blocking notice in `Page::Account` noting keyring fallback.
- **macOS**: Keychain Services (`SecItemAdd` / `SecItemCopyMatching`).
- **Android**: Android Keystore-backed encrypted preferences (`EncryptedSharedPreferences` / AES-256-GCM key in Keystore).
- **Hard Invariants**:
  - Tokens (`access_token`, `refresh_token`, `rstd_pat_...`) are **NEVER** written into vault directories, `.obsidian/`, `session.json`, `vaults.json`, crash logs, `ui_probe` dumps, or `stderr`.
  - Secret strings are zeroized on drop and redacted (`rstd_pat_****`) in all debug formatting.

### 2.5 Re-Authentication, Offline WAL & Mid-Session Revocation Banner

When working inside a remote vault, network drops, token expirations, or mid-session permission changes MUST NEVER interrupt typing, pop a blocking modal over the editor, or discard unsaved buffers / local unacknowledged WAL edits.

```text
+----------------------------------------------------------------------+
| [!] Offline — 3 pending edits; edits merge automatically on          |
|     reconnect.                          [ Retry now ] [ Switch… ]    |
+----------------------------------------------------------------------+
```

```text
+----------------------------------------------------------------------+
| [!] Session expired for Home Server — sign in again to resume sync.  |
|     Your unsaved edits are kept safely locally.                      |
|                                          [ Sign in… ] [ Dismiss ]    |
+----------------------------------------------------------------------+
```

```text
+----------------------------------------------------------------------+
| [!] Your access to Work Vault changed to read-only (2 unacked local  |
|     edits preserved in your draft).   [ Copy draft ] [ Dismiss ]     |
+----------------------------------------------------------------------+
```

- **Placement**: Non-blocking slim banner (`height = theme::space::CONTROL`) docked directly above the editor/workspace pane (or above the status bar on narrow/Android viewports), styled with `ui.visuals().faint_bg_color` + `1 px` bottom border and `warn_fg_color` icon.
- **Trigger Conditions**:
  1. **Disconnected / Offline WAL buffering**:
     - **Collaborative vaults (`VaultCapabilities.realtime_collab == true`)**: Aligned with [MULTIUSER_EDITING.md](./MULTIUSER_EDITING.md) §6.2 & §8.3, `CollabDocHandle` continues accepting edits uninterrupted into the local CRDT replica and permission-restricted local WAL (`$XDG_STATE_HOME/rustidian/collab-wal/`, `0600`). The banner displays *"Offline — N pending edits; edits merge automatically on reconnect"* + `[ Retry now ]` (or *"Reconnecting to `<server>`…"* when zero pending edits). On reconnect, CRDT state-vector sync (or `imara-diff` compaction-epoch rebase if `reset_required == true`) merges offline edits automatically and clears the banner once `doc_ack` confirms materialization.
     - **Non-collaborative CAS vaults (`realtime_collab == false`)**: Shows `Reconnecting to <server>…` + count of `OfflinePending` dirty tabs if `> 0` + `[ Retry now ]`. Disappears automatically once SSE reconnects and catch-up completes.
  2. **`401 Unauthorized` after refresh attempt fails** (e.g., refresh token revoked, reuse detected, or PAT revoked): Transitions server status to `Auth required`, pauses background saves / WS sync (preserving each tab's local WAL or `expected_revision` and dirty buffer safely without loss), and shows `[ Sign in… ]`. Completing sign-in automatically reconnects `CollabDocHandle` / replays queued saves with their original `If-Match` headers.
  3. **Immediate mid-session permission downgrade or revocation** (when a `permission_changed` or `permission_revoked` WebSocket frame arrives per [MULTIUSER_EDITING.md](./MULTIUSER_EDITING.md) §4.2 & §9.1):
     - **`permission_changed` (e.g., `write -> read`)**: Immediately switches affected open collaborative tabs cleanly to read-only mode (`CollabMode::Read`) without closing the editor or losing local unacknowledged WAL edits, displaying a calm non-blocking notice (`workspace-permission-banner`) with `[ Copy draft ]` (if unacked local edits exist) and `[ Dismiss ]`.
     - **`permission_revoked` (`user_suspended`, `grant_removed`, `session_revoked`, `oauth_client_revoked`, `token_expired`, `admin_disconnected`)**: Cleanly detaches the closed collaborative room while keeping the open buffer and any local unacknowledged draft intact in read-only view, showing the reason in `workspace-permission-banner` with `[ Sign in… ]` (for auth/session revocation or expiry) or `[ Copy draft ]` / `[ Switch vault… ]` (for suspension, grant removal, or admin disconnect).
  4. **Read-only vault notice** (quiet indicator in status bar, not a warning banner): When `capabilities.can_write == false`, displays a subtle `Read-only` chip in the status bar with tooltip explaining the user's `VaultPermission::Read` / `ServerRole::Viewer` access.

### 2.6 Create / Edit / Delete Remote Vault & Vault Collaboration Settings Flows

1. **Create Remote Vault (`POST /v1/vaults`)**:
   - Fields: `Name` (required, 1..=128 chars), optional `Vault ID` (slug `^[A-Za-z0-9._-]+$`, auto-derived from name if empty), optional `Subdirectory` (`subdir`, relative beneath server's configured vaults root), `Default access for members` dropdown (`None`, `Read`, `Write`, `Admin`; defaults to `None`).
   - Submitting calls `POST /v1/vaults` (`create_if_missing: true`). On `201 Created`, appends the vault to the server list and optionally opens it immediately.
2. **Edit Remote Vault & Vault Collaboration Settings (`PATCH /v1/vaults/{vault_id}` & `PATCH /v1/vaults/{vault_id}/settings`)**:
   - **Vault Metadata (`PATCH /v1/vaults/{vault_id}`)**: Pre-populates `name`, `pinned`, and `default_permission` from `GET /v1/vaults/{vault_id}` (retaining its `ETag`), saving with `If-Match: "<etag>"`. On `412 Precondition Failed`, reloads latest `VaultDetail` and shows an inline conflict hint.
   - **Collaboration Settings Section (`PATCH /v1/vaults/{vault_id}/settings`)**:
     - Rendered inside the vault edit/settings modal (and mirrored in Settings → Vault for the active vault) **only when** `ServerFeatures.realtime_collab == true` AND caller has vault `admin` (`VaultPermission::Admin` or `owner`/`admin` role) with `vaults:write` scope (or `auth_mode == "none"` on Local Daemon).
     - Fetches `GET /v1/vaults/{vault_id}/settings` (`VaultBackend::vault_settings`) and persists changes via `PATCH /v1/vaults/{vault_id}/settings` (`VaultBackend::patch_vault_settings`) under the `collab` object:
       | Control | Setting Key | Constraints & Behavior |
       | :--- | :--- | :--- |
       | `Enable real-time collaborative editing` | `collab.enabled` | Boolean switch (`settings-collab-enabled`). Disabling flushes active rooms and sends `doc_closed(reason="collab_disabled")` to connected peers. |
       | `Max concurrent editors per note` | `collab.max_editors_per_note` | Numeric input (`settings-collab-max-editors`), range `2..=128`, clamped to server `limits.max_collab_editors_per_note` (default `32`). Disabled while `collab.enabled == false`. |
       | `Disk flush debounce (ms)` | `collab.flush_debounce_ms` | Numeric input (`settings-collab-flush-ms`), range `250..=10000` (default `1500` ms). Disabled while `collab.enabled == false`. |
       | `Show AI / MCP agent presence` | `collab.show_agent_presence` | Boolean switch (`settings-collab-agent-presence`, default `true`). Controls whether MCP/CLI/HTTP agent presence chips appear in collaborator stacks. |
       | `Collaborative Excalidraw drawings` | `collab.excalidraw_crdt` | Boolean switch (`settings-collab-excalidraw`, default `true`). When off, Drawboard falls back to renewable advisory locks. |
     - Saving updates disables the Save button with a `14 px` spinner until `200 OK` (no optimistic mutation) and records `vault.settings.collab_updated` in the server audit log.
3. **Remove / Delete Remote Vault (`DELETE /v1/vaults/{vault_id}`)**:
   - Defaults safely to **unregister only** (`delete_files=false`): *"Remove `<vault>` from the server catalog? Markdown files on the server disk will NOT be deleted."*
   - Optional unchecked danger toggle (`Also permanently delete Markdown files on server disk`, sets `delete_files=true`) requires typing the exact vault name to enable the destructive button (`theme::Kind::Destructive`). If server policy forbids `delete_files=true`, `403 forbidden` is displayed inline without closing the modal.

---

## 3. Surface 2: Settings → Account & Server (`Page::Account`)

Added to `settings_ui::Page` as `Page::Account` (navigation label: `"Account & Server"`, probe ID: `settings-page:Account`, icon: `Icon::Account`). Appears in a dedicated **`Server & Account`** section header in the Settings sidebar (above or below `Options`).

### 3.1 Graceful Degradation by Topology & `auth_mode`

| Mode | Server Overview Card | My Profile | Change Password | Active Sessions | PATs | Connected OAuth Apps |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| **Local Embedded (`auth_mode == none`)** | Compact card ("Local Embedded · Zero network") + `[ Connect to a server… ]` CTA | Hidden | Hidden | Hidden | Hidden | Hidden |
| **Local Daemon (`auth_mode == none`)** | Full card (UDS/loopback, version, SSE status, latency) + `[ Switch server… ]` | Hidden (quiet note: *"Authentication is disabled on this local daemon"*) | Hidden | Hidden | Hidden | Hidden |
| **Remote (`oauth2-embedded`)** | Full card + `[ Switch server… ]` + `[ Sign out ]` | Full (`PATCH /v1/me`) | Shown (`POST /v1/me/password`) | Shown | Shown | Shown |
| **Remote (`oauth2-external`)** | Full card + IdP issuer URL + `[ Switch server… ]` + `[ Sign out ]` | Shown (display name/email editable if server permits; read-only note if IdP-managed) | **Hidden** — replaced by info row: *"Password is managed by your identity provider (`<issuer>`)."* + `[ Open IdP ]` link if HTTPS | Shown | Shown (unless `403` / `501` `capability_unsupported`) | Shown |
| **Remote (Signed Out / `Auth required`)** | Card showing `Signed out` / `Auth required` + `[ Sign in… ]` + `[ Switch server… ]` | Hidden | Hidden | Hidden | Hidden | Hidden |

> **Scope Gating**: If the active token (e.g., a narrowly scoped PAT) lacks `profile:write`, read-only sections still display data when `profile:read` is present, while mutating controls (Edit display name, Change password, Create/Revoke PAT, Revoke session/consent) are disabled with hover tooltip *"Requires `profile:write` scope"*.

### 3.2 Wireframe (`Page::Account` in `oauth2-embedded` Mode)

```text
+----------------------------------------------------------------------+
| Account & Server                                                [ X ]|
+----------------------------------------------------------------------+
| Server                                                               |
| +------------------------------------------------------------------+ |
| | Home Server                                     [● Connected]    | |
| | https://notes.example.com · Remote HTTPS · v0.1.0                | |
| | Auth: OAuth 2.1 (Built-in) · SSE live · RTT 18 ms                | |
| | Credentials: OS Keyring                                          | |
| |                         [ Switch server… ]  [ Sign out ]         | |
| +------------------------------------------------------------------+ |
|                                                                      |
| My Profile                                                           |
| +------------------------------------------------------------------+ |
| | Username            alice                            [ owner ]   | |
| | Display name        [ Alice Rivera                   ]  [ Save ] | |
| | Email               [ alice@example.com              ]           | |
| | Password            Updated via built-in auth  [ Change pass… ]  | |
| +------------------------------------------------------------------+ |
|                                                                      |
| Active Sessions                               [ Sign out others ]    |
| +------------------------------------------------------------------+ |
| | Rustidian Desktop (Linux)  ·  Current session                    | |
| | 203.0.113.10 · Created 3d ago · Last seen just now               | |
| | ---------------------------------------------------------------- | |
| | Rustidian Android (Pixel)                              [ Revoke ]| |
| | 198.51.100.4 · Created 9d ago · Last seen 2h ago                 | |
| +------------------------------------------------------------------+ |
|                                                                      |
| Personal Access Tokens                        [ + Create token… ]    |
| +------------------------------------------------------------------+ |
| | Laptop CLI  `rstd_pat_9f4k2m8q`                        [ Revoke ]| |
| | Scopes: vaults:read, notes:read, notes:write · Expires in 82d    | |
| | Last used 14m ago · Vaults: All accessible                       | |
| +------------------------------------------------------------------+ |
|                                                                      |
| Connected OAuth Applications                                         |
| +------------------------------------------------------------------+ |
| | Claude  [DCR]                                          [ Revoke ]| |
| | Resource: https://notes.example.com/mcp                          | |
| | Scopes: vaults:read, notes:read, notes:write, offline_access     | |
| | Granted 5d ago · Last used 20m ago                               | |
| +------------------------------------------------------------------+ |
+----------------------------------------------------------------------+
```

### 3.3 Section-by-Section Behavior & API Mapping

1. **Server Overview Card**:
   - Displays: server display name, endpoint URL/socket, topology mode (`Local Embedded`, `Local Daemon`, `Remote HTTPS`, `Remote HTTP (LAN)`), `auth_mode` label, server `version` from `/v1/capabilities`, live SSE state (`SSE live` / `Reconnecting…` / `SSE disabled`), last measured ping RTT (from `/v1/health`), and credential storage backend (`OS Keyring` / `Encrypted local store` / `None`).
   - **`Switch server…`**: Opens Surface 1 (`vault_manager`).
   - **`Sign out`**:
     - Calls `POST /oauth/revoke` for the stored `refresh_token` (best-effort in `oauth2-embedded` / when `revocation_endpoint` exists), deletes local keyring credentials for `server_id`, disconnects SSE, and switches back to the last local vault or shows the Server Switcher with `Signed out` status.
     - If unsaved dirty tabs exist in the current remote vault, flushes autosaves first (or prompts Save / Discard / Cancel) so zero user bytes are lost on sign-out.

2. **My Profile (`GET /v1/me`, `PATCH /v1/me`, `POST /v1/me/password`)**:
   - Displays `username` (immutable), `role` pill (`owner`, `admin`, `member`, `viewer`), editable `display_name` (1..=128 chars), and editable `email` (optional, valid email format or empty to clear).
   - `Save` button enables only when `display_name` or `email` differs from server baseline and is valid; shows spinner while `PATCH /v1/me` is in flight.
   - **Change Password Modal (`POST /v1/me/password`)** *(strictly hidden when `auth_mode != "oauth2-embedded"`)*:
     - Fields: `Current password`, `New password` (min 12 chars per `ChangePasswordRequest`), `Confirm new password` (client-side match check), checkbox `Sign out all other sessions` (`revoke_other_sessions`, default `true`).
     - Validation: disables `Update password` until current is non-empty, new >= 12 chars, and confirmation matches.
     - On `204 No Content`: clears password buffers from memory, closes modal, shows status `"Password updated"`, and refreshes Active Sessions.
     - On `401` / `400`: displays inline error ("Current password is incorrect" or validation detail) without clearing the modal.

3. **Active Sessions (`GET /v1/me/sessions`, `DELETE /v1/me/sessions/{session_id}`)**:
   - Lists `UserSession` items sorted with `current == true` pinned first, then `last_seen_at` descending.
   - Each row displays: `client_name` (fallback to concise parsed `user_agent`), `Current session` badge (when `current == true`), `ip_address`, relative + hover-ISO `created_at`, `last_seen_at`, and `expires_at`.
   - Individual `Revoke` button is hidden on the current session (use `Sign out` instead).
   - **`Sign out other sessions`**: Visible whenever `sessions.len() > 1`; confirms once and issues parallel/sequential `DELETE /v1/me/sessions/{session_id}` for every non-current session, refreshing the list upon completion.

4. **Personal Access Tokens (`GET /v1/me/tokens`, `POST /v1/me/tokens`, `DELETE /v1/me/tokens/{token_id}`)**:
   - Lists `PersonalAccessToken` items: `name`, monospaced `prefix` (`rstd_pat_...`), scope chips, `vault_ids` summary (`All accessible` or comma-separated vault names), `created_at`, `last_used_at` (or `Never used`), and `expires_at` (or `No expiration`).
   - **Create PAT Modal (`POST /v1/me/tokens`)**:
     - `Token name` (required, 1..=128 chars, e.g., `"Workstation CLI"`).
     - **Scopes Picker**: Grouped checkboxes (`Vaults`: `vaults:read`, `vaults:write`; `Notes`: `notes:read`, `notes:write`, `notes:delete`; `Recovery`: `recovery:read`, `recovery:write`; `Profile`: `profile:read`, `profile:write`; `Admin`: `admin:users`, `admin:server`).
       - **Strict Subset Rule**: Only scopes permitted by the caller's own `CurrentUserProfile.scopes` and `ServerRole` are selectable; disallowed scopes are omitted (or shown disabled for admins lacking a scope). Never includes `offline_access` (PATs do not mint OAuth refresh tokens).
       - Quick presets: `Read-only notes`, `CLI / MCP read-write`, `Custom`.
     - **Vault Scope**: Radio choice `All accessible vaults` (`vault_ids: null`) vs `Selected vaults only` (checkbox list of vaults from `GET /v1/vaults`).
     - **Expiration**: ComboBox (`30 days`, `90 days`, `1 year`, `No expiration`, `Custom days (1–3650)`).
   - **Show-Secret-Once Copy Modal (`account-token-secret`)**:
     - Immediately replaces the Create PAT form upon `201 Created` (`CreatePatResponse`).
     - Displays a prominent warning callout (`warn_fg_color`): *"Copy this token now. You won't be able to see it again after closing this dialog."*
     - Monospace selectable read-only box showing `token` (`rstd_pat_...`) + `[ Copy token ]` button (`ctx.copy_text(token)`) that flips to `"Copied ✓"` for 2 seconds.
     - Closing clears `token` from UI state (zeroized) and refreshes `GET /v1/me/tokens`.
   - **Revoke PAT**: Clicking `Revoke` prompts an inline/nested confirmation (*"Revoke `<name>`? Any CLI or MCP integration using this token will immediately lose access."*) → `DELETE /v1/me/tokens/{token_id}`.

5. **Connected OAuth Applications (`GET /v1/me/oauth-consents`, `DELETE /v1/me/oauth-consents/{client_id}`)**:
   - Lists `OAuthConsent` items (e.g., Claude, ChatGPT, `rustidian-cli`, IDE MCP connectors).
   - Displays `client_name`, `client_kind` badge (`DCR`, `CIMD`, `Static`), `client_id` (shows verified host/URL for `cimd` clients), `resources` (e.g., `/mcp` vs `/v1`), granted `scopes` chips, `granted_at`, and `last_used_at`.
   - **`Revoke`**: Confirmation (*"Revoke `<client_name>`? All active access and refresh tokens for this app will stop working immediately."*) → `DELETE /v1/me/oauth-consents/{client_id}`.

---

## 4. Surface 3: Settings → Users & Access (`Page::Users`, Admin-Only)

Added to `settings_ui::Page` as `Page::Users` (navigation label: `"Users & Access"`, probe ID: `settings-page:Users`, icon: `Icon::Users`).

### 4.1 Strict Capability, Role & Scope Gating Matrix

| Condition | UI Enforcement | Server Backing Check |
| :--- | :--- | :--- |
| `auth_mode == "none"` OR `ServerClient::admin().is_none()` OR `role` not in `{owner, admin}` | `Page::Users` omitted from `Page::ALL` navigation, search results, and Command Palette. | `/v1/admin/*` returns `501 Not Implemented` (`auth_disabled`) or `403` (`forbidden`). |
| Caller has `admin:users` but NOT `admin:server` | Tabs `Users` & `Invitations` enabled; tabs `OAuth Clients`, `Audit Log`, & `Active Collab` hidden (or shown disabled with scope tooltip). | `/v1/admin/oauth-clients`, `/v1/admin/audit-log`, & `/v1/admin/collab/sessions` require `admin:server`. |
| Caller has `admin:server` but NOT `admin:users` | Tabs `OAuth Clients`, `Audit Log`, & `Active Collab` (if `realtime_collab == true`) enabled; tabs `Users` & `Invitations` hidden. | `/v1/admin/users*` & `/v1/admin/invites*` require `admin:users`. |
| `ServerFeatures.realtime_collab == false` | Tab 5 (`Active Collab`) is strictly hidden (and `Admin: View active collaborative sessions` is unavailable). | `/v1/admin/collab/sessions` returns `501 Not Implemented` (`capability_unsupported`). |
| Caller role is `admin` (not `owner`) | In Create User / Edit User / Create Invite: `owner` role option is **disabled** (tooltip: *"Only server owners can assign the Owner role"*). On existing `owner` rows: role picker, Suspend, Reset Password, Force Sign-Out, and Delete are **disabled**. | `PATCH`/`DELETE` returns `403 forbidden`. |
| Target user is the **last active `owner`** | Role dropdown (demotion), Suspend toggle, and Delete button are **disabled** with explicit tooltip: *"At least one active owner must remain on the server."* | Server enforces atomically and returns `409 conflict`. |
| `auth_mode == "oauth2-external"` | Password field in Create User and `Reset Password` action in User Detail are **hidden**; `External subject (sub)` field is shown instead. | `POST .../reset-password` returns `501 Not Implemented` (`capability_unsupported`). |

### 4.2 Top-Level Tab Bar & Wireframe

```text
+----------------------------------------------------------------------+
| Users & Access                                                  [ X ]|
+----------------------------------------------------------------------+
| [ Users ] [ Invitations ] [ OAuth Clients ] [ Audit Log ] [ Active Collab ] |
+----------------------------------------------------------------------+
| [ Search name, username, email… ] [Role: All v] [Status: Active v]   |
|                                                  [ + Create user… ]  |
+----------------------------------------------------------------------+
| User                    Role      Status    Vaults   Last active     |
| -------------------------------------------------------------------- |
| Alice Rivera            [owner ]  Active    All      Just now    [>] |
| @alice · alice@ex.com                                                |
| -------------------------------------------------------------------- |
| Bob Chen                [member]  Active    3        2h ago      [>] |
| @bob · bob@ex.com                                                    |
| -------------------------------------------------------------------- |
| Dana Patel              [viewer]  Suspended 1        14d ago     [>] |
| @dana · dana@ex.com                                                  |
| -------------------------------------------------------------------- |
| Showing 3 users                                    [ Load more… ]    |
+----------------------------------------------------------------------+
```

### 4.3 Tab 1 — Users Directory (`/v1/admin/users`)

1. **Filters & Pagination**:
   - Search `TextEdit` (`q` parameter, debounced 250 ms) matching `username`, `display_name`, or `email`.
   - Role ComboBox: `All`, `Owner`, `Admin`, `Member`, `Viewer` (`role` query param).
   - Status ComboBox: `All`, `Active` (`disabled=false`), `Suspended` (`disabled=true`).
   - Cursor pagination (`cursor`, `limit=50`): displays `[ Load more… ]` button whenever `next_cursor.is_some()` (never blocks or fetches all pages eagerly).
   - Clicking any user row opens the **User Detail Drawer / Sub-view** (`admin-user-detail`) with a `← Back to users` header.

2. **Create User Modal (`POST /v1/admin/users`)**:
   - Fields:
     - `Username` (required, 2..=64 chars, validated live against `^[a-zA-Z0-9._-]+$`).
     - `Display name` (optional; defaults to username).
     - `Email` (optional; format validated when non-empty).
     - `Server role` (`owner` [owner-only], `admin`, `member` [default], `viewer`).
     - **In `oauth2-embedded` mode**:
       - Toggle/radio: `Set initial password` (password field, min 12 chars, or `[ Generate random ]` button that fills a 20-char high-entropy password and displays a show-once copy card upon `201 Created`) OR shortcut link `"Prefer an invite link? Create invitation →"` switching directly to Tab 2's Create Invite modal.
     - **In `oauth2-external` mode**:
       - `External IdP subject (sub)` (`external_subject`, optional/recommended for pre-provisioning before first SSO login). Password controls are omitted.
   - On `409 Conflict`: highlights the conflicting `Username` or `Email` field inline.

3. **User Detail Sub-view (`GET /v1/admin/users/{user_id}` + `GET .../vault-grants`)**:

```text
+----------------------------------------------------------------------+
| <- Users   Bob Chen (@bob)                              [ Active ]   |
+----------------------------------------------------------------------+
| Profile & Role                                                       |
| +------------------------------------------------------------------+ |
| | Display name    [ Bob Chen                       ]               | |
| | Email           [ bob@example.com                ]               | |
| | Server role     [ Member                      v  ]   [ Save ]    | |
| | Account status  Active · Created 2026-01-12          [ Suspend ] | |
| +------------------------------------------------------------------+ |
|                                                                      |
| Vault Access Grants                                                  |
| Role "member" inherits each vault's default permission unless an     |
| explicit override is set below.                                      |
| +------------------------------------------------------------------+ |
| | Work Vault      Default: none    Grant: [ Write               v ]| |
| | Shared Handbook Default: read    Grant: [ Default (read)      v ]| |
| | Private Notes   Default: none    Grant: [ None                v ]| |
| +------------------------------------------------------------------+ |
|                                                                      |
| Security & Danger Zone                                               |
| +------------------------------------------------------------------+ |
| | Reset password   Generates temp password & revokes sessions [Rst]| |
| | Force sign-out   Revoke all active sessions & refresh tokens [So]| |
| | Delete user      Permanently delete user & revoke tokens   [Del] | |
| +------------------------------------------------------------------+ |
+----------------------------------------------------------------------+
```

   - **Edit Profile & Role (`PATCH /v1/admin/users/{user_id}`)**: Updates `display_name`, `email`, and/or `role`.
   - **Suspend / Reactivate (`PATCH /v1/admin/users/{user_id}` `{ disabled: bool }`)**:
     - Suspending asks for confirmation (*"Suspend `@bob`? They will be unable to sign in or use existing tokens, and any active collaborative WebSocket sessions will be terminated immediately."*).
     - On server confirmation, active collaborative WebSocket sessions for this user are flushed and **immediately terminated** via `permission_revoked(reason="user_suspended")`.
     - Disabled when target is the last active `owner` or caller is `admin` viewing an `owner`.
   - **Per-Vault Access Grants (`GET /v1/admin/users/{user_id}/vault-grants`, `PUT .../vault-grants/{vault_id}`, `DELETE .../vault-grants/{vault_id}`)**:
     - Lists every vault known to the server (`GET /v1/vaults`) paired with the user's explicit `VaultGrant` (if any) and the vault's `default_permission`.
     - Per-vault ComboBox options:
       - `Default (<effective_default>)` → calls `DELETE /v1/admin/users/{user_id}/vault-grants/{vault_id}` (removes explicit override so permission reverts to role/vault default).
       - `None` / `Read` / `Write` / `Admin` → calls `PUT /v1/admin/users/{user_id}/vault-grants/{vault_id}` with `{"permission": "..."}`.
     - **Immediate Mid-Session Collab Enforcement**: Downgrading a user's effective permission from `write`/`admin` to `read` immediately sends `permission_changed` on their open collaborative WebSocket sessions for that vault (switching open tabs to read-only without dropping observation); removing access (`none`) immediately flushes dirty state, sends `permission_revoked(reason="grant_removed")`, and closes those collaborative WebSocket sessions.
     - **Role × Grant Interaction Hint** (displayed clearly above the matrix):
       - **`owner`**: Always has `admin` on all vaults and cannot be locked out (grant dropdowns disabled with note *"Owners always have Admin access on every vault"*).
       - **`admin`**: Defaults to `admin` on all vaults unless explicitly overridden.
       - **`member`**: Inherits each vault's `default_permission` unless explicitly overridden.
       - **`viewer`**: Strictly capped at `read`; `Write` and `Admin` options are disabled with tooltip *"Viewer role is read-only. Promote to Member to grant Write access."*
   - **Reset Password (`POST /v1/admin/users/{user_id}/reset-password`)** *(only in `oauth2-embedded`)*:
     - Confirmation modal with optional custom password (or leave blank to server-generate) and `revoke_sessions: true` (checked by default).
     - On `200 OK` (`AdminResetPasswordResponse`): if `temporary_password` is returned, opens a **show-once copy modal** displaying the temporary password and `sessions_revoked` count.
   - **Force Sign-Out All Sessions (`DELETE /v1/admin/users/{user_id}/sessions?include_oauth_tokens=...`)**:
     - Confirmation modal with optional `Also revoke OAuth access & refresh tokens` toggle (`include_oauth_tokens`, default `true`) → revokes all browser sessions (and OAuth refresh/access token families when enabled) (`204 No Content`), **immediately terminating** the user's active collaborative WebSocket sessions via `permission_revoked(reason="session_revoked")`, and updates status notice.
   - **Delete User (`DELETE /v1/admin/users/{user_id}`)**:
     - Opens a destructive confirmation modal requiring the admin to **type the exact `username`** before the `Delete user` (`theme::Kind::Destructive`) button enables. Explicitly warns that all tokens and active collaborative WebSocket sessions for this user are **immediately terminated** (`permission_revoked(reason="user_suspended")`).
     - Disabled with tooltip on the last active `owner` (and when an `admin` views an `owner`). Also handles server `409 Conflict` gracefully in case of a concurrent owner demotion.

### 4.4 Tab 2 — Invitations (`/v1/admin/invites`)

1. **Create Invite Modal (`POST /v1/admin/invites`)**:
   - Fields:
     - `Email` (optional; restricts or annotates recipient).
     - `Server role` (`owner` [owner-only], `admin`, `member` [default], `viewer`).
     - `Initial vault grants` (compact list of server vaults with `Default` / `None` / `Read` / `Write` / `Admin` dropdowns; respects `viewer` read-only cap).
     - `Expires in` (`24 hours`, `72 hours` [default], `7 days`, `30 days` — maps to `expires_in_hours` in `1..=720`).
   - On `201 Created` (`CreateInviteResponse`): opens a **Copy-Once Invite Modal** (`admin-invite-secret`) displaying `invite_url` (and `invite_token`) with `[ Copy invite link ]` button and explicit warning that the raw token is only shown once.
2. **Invitations List (`GET /v1/admin/invites`)**:
   - Cursor-paginated list showing status badge (`pending`, `redeemed`, `expired`, `revoked`), recipient email (or *"Open invite"*), assigned `role`, count of initial `vault_grants`, creator, `expires_at` / `redeemed_by`.
   - For `pending` invites: `[ Revoke ]` button → confirmation → `DELETE /v1/admin/invites/{invite_id}` (`204 No Content`).

### 4.5 Tab 3 — OAuth Clients (`/v1/admin/oauth-clients`)

- Requires `admin:server` scope.
- Cursor-paginated list (`GET /v1/admin/oauth-clients`) with client-side search filter over `client_name`, `client_id`, and `redirect_uris`.
- Each row/card displays (`OAuthClientSummary`):
  - `client_name` + registration type badge from `OAuthClientSummary.kind` (`dcr | cimd | static`, corresponding to `OAuthConsent.client_kind` in §3.3): **`DCR`** (Dynamic Client Registration, RFC 7591), **`CIMD`** (Client ID Metadata Document), or **`Static`**.
  - Monospace `client_id` (for CIMD, the verified HTTPS metadata URL).
  - `token_endpoint_auth_method` (e.g., `none (PKCE)`), expandable/tooltipped list of `redirect_uris`.
  - `created_at` and `last_used_at` (plus active user count if provided by server extension).
- **`Revoke Client` (`DELETE /v1/admin/oauth-clients/{client_id}`)**:
  - Destructive confirmation modal with explicit warning: *"Revoke `<client_name>`? All access tokens, refresh tokens, and active collaborative WebSocket sessions issued to ALL users for this client will be invalidated immediately."*
  - On `204 No Content`: removes client from list and reports status.

### 4.6 Tab 4 — Audit Log (`/v1/admin/audit-log`)

- Requires `admin:server` scope. Read-only immutable security & mutation trail.
- **Filter Toolbar**:
  - `Actor` (`actor_id` text filter).
  - `Action` (ComboBox/editable prefix filter: `All`, `oauth.*`, `admin.*`, `user.*`, `pat.*`, `vault.*`, `note.*`, `collab.*`, `lock.*`, or custom prefix).
  - `Vault` (ComboBox: `All vaults` or specific `vault_id`).
  - `Date range` (`Last 24 hours`, `Last 7 days`, `Last 30 days`, `All time`, or custom ISO `since` / `until`).
  - `[ Refresh ]` button.
- **Cursor-Paginated Table**:
  - Columns: `Time` (local formatted timestamp + exact UTC ISO on hover), `Actor` (`actor_id` + `actor_kind` badge: `user`, `oauth_client`, `pat`, `system`, `anonymous`), `Action` (monospace, e.g., `admin.user.create`, `oauth.refresh_reuse_detected`, `admin.grant.update`, `collab.session.disconnected` / `admin.collab.disconnect`, `lock.force_released`, `collab.permission.downgraded`, `collab.permission.revoked`, `collab.session.rejected`, `vault.settings.collab_updated`), `Target` (`vault_id` / `resource`), `Outcome` (`success` / `denied` / `error` badge), `IP` (`ip_address`).
  - Clicking a row expands an inline read-only details drawer showing pretty-printed `details` JSON and `id` (with `[ Copy JSON ]`).
  - `[ Load more… ]` appends the next cursor page (`limit=50`).

### 4.7 Tab 5 — Active Collab Sessions (`/v1/admin/collab/sessions`)

- Strictly gated on **`admin:server` scope** AND **`ServerFeatures.realtime_collab == true`** (hidden otherwise).
- Backed by `GET /v1/admin/collab/sessions` (`adminListCollabSessions`) and `DELETE /v1/admin/collab/sessions/{session_id}` (`adminDisconnectCollabSession`).

```text
+----------------------------------------------------------------------+
| [ Vault: All vaults v ] [ User: Filter by user… ]       [ Refresh ]  |
+----------------------------------------------------------------------+
| Session / User          Vault     Open Notes      Client  Mode  Act  |
| -------------------------------------------------------------------- |
| Bob Chen (@bob) [write] demo      Projects/Road…  gui     editing    |
| cs_01J8Z9… · Connected 14m ago · Active 8s ago         [ Disconnect ]|
| -------------------------------------------------------------------- |
| Claude MCP     [write]  demo      Notes/API.md    mcp     editing    |
| cs_01J8ZA… · Connected 2m ago · Active 2s ago          [ Disconnect ]|
| -------------------------------------------------------------------- |
| Showing 2 active sessions                          [ Load more… ]    |
+----------------------------------------------------------------------+
```

- **Filter Toolbar & Pagination**:
  - `Vault` ComboBox (`admin-collab-filter-vault`, maps to `vault_id` query param): `All vaults` or any server vault.
  - `User` filter (`admin-collab-filter-user`, maps to `user_id` query param, debounced 250 ms or selectable from directory).
  - `[ Refresh ]` button and cursor pagination (`[ Load more… ]` when `next_cursor.is_some()`, `limit=50`).
- **Session Row Columns / Fields**:
  - **`session_id`**: Abbreviated monospace ID (full `session_id` on hover / copyable tooltip).
  - **User**: `display_name`, username/`user_id`, and role / `effective_permission` pill (`admin`, `write`, `read`).
  - **`vault_id`**: Target vault name / ID.
  - **Open note `path`(s)**: Primary open `VaultPath` (with `+N more` tooltip/expandable list when multiplexed across multiple `open_paths`).
  - **`client_kind`**: Badge showing `gui` (`desktop` / `android`), `cli`, `mcp`, or `http`.
  - **`mode`**: Live activity/subscription mode badge (`reading`, `editing`, `drawing`).
  - **Timestamps**: Relative `connected_at` (connected-since) and `last_activity_at` (exact UTC ISO on hover).
  - **One-Click `[ Disconnect ]` Action (`admin-collab-disconnect:<session_id>`)**:
    - Styled with `theme::Kind::Destructive`; opens a confirmation modal (*"Disconnect `<display_name>`'s session (`<session_id>`) on `<vault_id>`? Pending edits will be flushed to disk and the peer will be disconnected immediately."* with confirm button `admin-collab-disconnect-confirm`).
    - Calls `DELETE /v1/admin/collab/sessions/{session_id}` (disabled with `14 px` spinner while in flight; never optimistic).
    - Server immediately flushes dirty CRDT state, emits `permission_revoked(reason="admin_disconnected")` to the peer, closes the WebSocket, logs the disconnect in `/v1/admin/audit-log`, and returns `204 No Content`, removing the row cleanly.
- **Narrow / Android Viewport**: Collapses table columns into stacked cards matching §1.2.4 without horizontal scroll trapping.

---

## 5. Non-Blocking State Machine & egui Implementation Architecture

### 5.1 Frame-Loop Integration (`src/app.rs` + `ClientBridge`)

Rustidian's `eframe::App` loop (`raw_input_hook` → `logic` → `ui`) MUST NEVER execute blocking HTTP requests, keyring lookups, or loopback socket waits on the UI thread.

```mermaid
flowchart LR
    UI["egui ui() — pure synchronous render from UI state structs"]
    CMD["BridgeCommand { req_id, server_id, generation, cancel, op }"]
    WORKER["tokio Worker / OS Keyring / OAuth Loopback Listener"]
    EVT["BridgeEvent { req_id, server_id, generation, result }"]
    LOGIC["NotesApp::logic() — bridge.try_recv() + state transition"]

    UI -- "enqueue non-blocking" --> CMD
    CMD --> WORKER
    WORKER -- "mpsc::send + ctx.request_repaint()" --> EVT
    EVT --> LOGIC
    LOGIC -- "update state structs" --> UI
```

#### Core Rules

1. **Monotonic Request Generation & Stale-Response Dropping**:
   - Every async request carries `(req_id: u64, server_id: ServerId, generation: u64)` plus a `CancellationToken`.
   - Switching servers, signing out, or closing a dialog increments `generation` and calls `cancel.cancel()`.
   - `NotesApp::logic()` drains `bridge.try_recv()` non-blockingly every frame and silently drops any `BridgeEvent` whose `generation` or `server_id` no longer matches.
2. **Repaint Wakeups (Zero Idle CPU)**:
   - Every background task invokes `ctx.request_repaint()` once when sending its `BridgeEvent`.
   - Active spinners (`in_flight > 0` or OAuth browser wait) request repaints only while visible; once idle, zero repaints are scheduled (preserving `tests/gui_smoke.py --section idle-cpu`).
3. **Optimistic vs Disabled-While-Pending Policy**:
   - **Never** use optimistic UI for security/auth/admin mutations (role changes, suspensions, vault grants, password resets, token revocations, client revocations, user deletion). Instead, disable the triggered control (and show a `14 px` `egui::Spinner`) until the server confirms `2xx`, then apply the authoritative server DTO.
   - **Read queries** (directory search, tab switch, pagination): show cached data dimmed or an inline loading row while fetching; cancel superseded search requests via `CancellationToken` on new keystrokes (250 ms debounce).
4. **UI State Structs**:
   - `ServerManagerState` (inside `src/vault_manager.rs`): holds local `Vaults`, saved `Vec<ServerProfile>`, per-server `ConnectionStatus`, cached `Vec<VaultSummary>`, `AddServerForm`, `AuthFlowState`, and `RemoteVaultModal`.
   - `AccountSettingsState` (inside `src/account_ui.rs`): lazily fetches `/v1/me`, `/v1/me/sessions`, `/v1/me/tokens`, `/v1/me/oauth-consents` only when `Page::Account` is opened (and on explicit refresh/mutation); clears sensitive transient buffers (`ChangePasswordForm`, `OneTimeSecretModal`) on close.
   - `AdminSettingsState` (inside `src/admin_ui.rs`): holds active `AdminTab` (`Users`, `Invitations`, `OAuthClients`, `AuditLog`, `CollabSessions`), per-tab cursor state & filters, `SelectedUserDetail` (profile + grants), and nested modal state (`CreateUserModal`, `CreateInviteModal`, `ResetPasswordModal`, `ConfirmDeleteUserModal`, `DisconnectCollabSessionModal`); cleared immediately on sign-out or server switch.

### 5.2 Trait Seam Alignment (`rustidian-client`)

To keep `src/account_ui.rs`, `src/admin_ui.rs`, and `src/vault_manager.rs` free of raw `reqwest` calls, `ServerClient` exposes focused sub-traits aligned 1:1 with [openapi.yaml](./api/openapi.yaml), [CLIENT_SERVER_ARCHITECTURE.md](./CLIENT_SERVER_ARCHITECTURE.md) §4.2, and [MULTIUSER_EDITING.md](./MULTIUSER_EDITING.md) §7 (with vault collaboration settings read/updated via `VaultBackend::vault_settings` / `patch_vault_settings`, and in-editor collaboration mediated via `VaultBackend::collab() -> Option<&dyn CollabClient>`):

- **`AccountClient`** (`ServerClient::account() -> Option<&dyn AccountClient>`, `None` when `auth_mode == none`):
  - `get_me() -> CurrentUserProfile` (`GET /v1/me`)
  - `update_me(UpdateMeRequest) -> CurrentUserProfile` (`PATCH /v1/me`)
  - `change_password(ChangePasswordRequest) -> ()` (`POST /v1/me/password`)
  - `list_sessions() -> Vec<UserSession>` (`GET /v1/me/sessions`)
  - `revoke_session(session_id) -> ()` (`DELETE /v1/me/sessions/{session_id}`)
  - `list_tokens() -> Vec<PersonalAccessToken>` (`GET /v1/me/tokens`)
  - `create_token(CreatePatRequest) -> CreatePatResponse` (`POST /v1/me/tokens`)
  - `revoke_token(token_id) -> ()` (`DELETE /v1/me/tokens/{token_id}`)
  - `list_oauth_consents() -> Vec<OAuthConsent>` (`GET /v1/me/oauth-consents`)
  - `revoke_oauth_consent(client_id) -> ()` (`DELETE /v1/me/oauth-consents/{client_id}`)
- **`AdminClient`** (`ServerClient::admin() -> Option<&dyn AdminClient>`, `None` when `auth_mode == none` or caller is neither `owner` nor `admin`):
  - `list_users(UserListQuery) -> UserPage` (`GET /v1/admin/users`)
  - `get_user(user_id) -> UserRecord` (`GET /v1/admin/users/{user_id}`)
  - `create_user(AdminCreateUserRequest) -> UserRecord` (`POST /v1/admin/users`)
  - `update_user(user_id, AdminUpdateUserRequest) -> UserRecord` (`PATCH /v1/admin/users/{user_id}`)
  - `delete_user(user_id) -> ()` (`DELETE /v1/admin/users/{user_id}`)
  - `reset_user_password(user_id, AdminResetPasswordRequest) -> AdminResetPasswordResponse` (`POST /v1/admin/users/{user_id}/reset-password`)
  - `revoke_user_sessions(user_id, include_oauth_tokens: Option<bool>) -> ()` (`DELETE /v1/admin/users/{user_id}/sessions?include_oauth_tokens=...`)
  - `list_user_vault_grants(user_id) -> Vec<VaultGrant>` (`GET /v1/admin/users/{user_id}/vault-grants`)
  - `set_user_vault_grant(user_id, vault_id, VaultPermission) -> VaultGrant` (`PUT /v1/admin/users/{user_id}/vault-grants/{vault_id}`)
  - `delete_user_vault_grant(user_id, vault_id) -> ()` (`DELETE /v1/admin/users/{user_id}/vault-grants/{vault_id}`)
  - `list_invites(CursorQuery) -> InvitePage` (`GET /v1/admin/invites`)
  - `create_invite(CreateInviteRequest) -> CreateInviteResponse` (`POST /v1/admin/invites`)
  - `revoke_invite(invite_id) -> ()` (`DELETE /v1/admin/invites/{invite_id}`)
  - `list_oauth_clients(CursorQuery) -> OAuthClientPage` (`GET /v1/admin/oauth-clients`)
  - `revoke_oauth_client(client_id) -> ()` (`DELETE /v1/admin/oauth-clients/{client_id}`)
  - `query_audit_log(AuditLogQuery) -> AuditLogPage` (`GET /v1/admin/audit-log`)
  - `list_collab_sessions(filter: AdminCollabSessionFilter, cursor: Option<&str>, limit: Option<u32>) -> AdminCollabSessionPage` (`GET /v1/admin/collab/sessions`)
  - `disconnect_collab_session(session_id: &str) -> ()` (`DELETE /v1/admin/collab/sessions/{session_id}`)

### 5.3 Command Palette Additions (`src/commands.rs`)

Add ten commands to `src/commands.rs::ALL` (five server/account/admin commands + five collaborative workflow commands; all `Scope::Global`, empty default shortcut so existing hotkeys never collide, customizable in `Page::Hotkeys`), gated in `NotesApp::command_available(name)` alongside `plugin_command_available`:

| Command Name | `Scope` | Availability Predicate | Action |
| :--- | :--- | :--- | :--- |
| `Server: Manage servers & vaults` | `Scope::Global` | Always available | Opens Surface 1 (`vault_manager` chooser). |
| `Server: Sign in` | `Scope::Global` | Active or configured remote server with `auth_mode != none` AND currently signed out / `Auth required` | Launches OAuth 2.1 PKCE sign-in (or opens PAT entry) for the active/selected remote server. |
| `Server: Sign out` | `Scope::Global` | Connected to a remote server with `auth_mode != none` AND currently signed in | Runs sign-out flow (flushes/confirms dirty tabs, revokes token, clears keyring). |
| `Account: Open account & server settings` | `Scope::Global` | Always available | Opens Settings directly on `Page::Account`. |
| `Admin: Manage users & access` | `Scope::Global` | `auth_mode != none` AND `ServerClient::admin().is_some()` AND `role` in `{owner, admin}` | Opens Settings directly on `Page::Users`. |
| `Collab: Follow collaborator…` | `Scope::Global` | `VaultCapabilities.realtime_collab == true` AND active tab has `> 1` participant | Opens the collaborator picker popover to follow a peer's live cursor/tab ([MULTIUSER_EDITING.md](./MULTIUSER_EDITING.md) §8.1). |
| `Collab: Stop following` | `Scope::Global` | `VaultCapabilities.realtime_collab == true` AND Follow Mode is active | Exits Follow Mode immediately. |
| `Collab: Flush note to disk` | `Scope::Global` | `VaultCapabilities.realtime_collab == true` AND active tab is an open write-mode collaborative note | Invokes `CollabClient::flush_note` (`POST /v1/vaults/{vault_id}/notes/{path}:collab/flush`) to materialize CRDT bytes atomically to disk. |
| `Collab: Release advisory lock` | `Scope::Global` | `VaultCapabilities.advisory_locks == true` AND active entry holds an advisory lock owned by caller (or caller has vault `admin` / server `owner`/`admin` for force release) | Releases (`force=false`) or prompts confirmation to force-release (`force=true`) via `DELETE /v1/vaults/{vault_id}/locks/{path}`. |
| `Admin: View active collaborative sessions` | `Scope::Global` | `auth_mode != none` AND `ServerFeatures.realtime_collab == true` AND `ServerClient::admin().is_some()` AND `role` in `{owner, admin}` AND token has `admin:server` scope | Opens Settings directly on `Page::Users` with Tab 5 (`Active Collab`) selected. |

### 5.4 Canonical RFC 9457 & Network Error Handling Matrix

Every non-2xx API response parses `application/problem+json` (`ProblemDetails`) and maps deterministically to UI feedback without losing form input or unsaved editor state:

| HTTP Status | `ProblemCode` | UI Presentation & Recovery Behavior |
| :---: | :--- | :--- |
| `400` | `invalid_request` | Inline form error showing `detail` (e.g., invalid username pattern, malformed URL, invalid password length). Keeps form open & focused. |
| `401` | `unauthorized` | Client automatically attempts **one** silent `refresh_token` rotation first. If refresh fails (or credential is a PAT / reuse detected), transitions server badge to `Auth required`, shows non-blocking Re-auth Banner in workspace (or inline `[ Sign in… ]` in Settings/Switcher), preserves all dirty editor buffers and local WAL deltas. |
| `403` | `insufficient_scope` | Inline warning naming `required_scopes` (e.g., *"Your current token lacks `admin:users` scope."*). For OAuth sessions, offers `[ Re-authorize with additional scopes ]` (step-up PKCE); for PATs, suggests creating a PAT with the required scope. |
| `403` | `forbidden` | Inline permission notice (e.g., *"Only server owners can modify owner accounts"* or *"You don't have permission for this vault"*). No step-up button (re-auth cannot elevate RBAC/ACL). Refreshes `/v1/me` if role appears stale. |
| `404` | `not_found` | Inline notice (*"This user, invite, token, or vault no longer exists"*), removes stale row from list, and returns from detail drawer to parent list. |
| `409` | `conflict` | Inline conflict banner inside active modal: duplicate username/email highlights field; **last-owner guard** displays *"Cannot demote, suspend, or delete the last active server owner"* and refreshes the user list. |
| `409` | `collab_limit_reached` | Non-blocking workspace banner/notice (*"This note has reached its maximum concurrent editors (`max_editors_per_note`). Opened in read-only mode until another editor leaves."*). Keeps note readable, preserves any local draft, and offers `[ Retry edit mode ]`. |
| `412` | `revision_mismatch` | In vault settings (`PATCH /v1/vaults/{vault_id}`): reloads latest `VaultDetail` and shows *"Vault settings were updated by someone else — review and save again."* In note editing: if `RevisionMismatchProblem.active_collab_session == true` (with `active_editors_count`), informs the user that `active_editors_count` collaborators are currently editing the note and offers to attach via live collaboration (`CollabDocHandle`) or merge via `patchNote`; otherwise opens the standard conflict-copy/overwrite dialog. |
| `422` | `unprocessable_entity` | Inline validation message displaying `detail` without closing the dialog. |
| `423` | `locked` | Parses `LockedProblem.lock` (`owner_display_name`, `expires_at`, `reason`, `lock_id`). Shows the non-blocking advisory lock banner (*"Locked by `<owner>` until `<time>` — viewing read-only"*), disables mutating controls for the locked entry, and for vault `admin` / server `owner`/`admin` offers `[ Force unlock… ]` (confirmation modal → `DELETE /v1/vaults/{vault_id}/locks/{path}?force=true`). |
| `429` | `rate_limited` | Reads `Retry-After` header; disables submit button with live countdown (*"Too many requests — retry in 12 s"*) and schedules a single wakeup via `ctx.request_repaint_after`. |
| `501` | `auth_disabled` / `capability_unsupported` | Gracefully hides or disables unsupported controls (e.g., password change/reset in `oauth2-external`, admin panels when `auth_mode == none`, or unimplemented server features) and shows a calm informational notice rather than an error toast. |
| `500` / `503` | `internal_error` / `service_unavailable` | Concise inline error + `[ Retry ]` button; logs `request_id` to `stderr` for server diagnostics (never displays raw stack traces). |
| *(network)* | Timeout / DNS / Connection refused | Marks server `Offline`, shows concise cause (*"Could not reach `notes.example.com`: connection timed out"*), preserves open dirty tabs in `OfflinePending`, offers `[ Retry ]`. |
| *(TLS)* | Invalid / untrusted certificate | **Fails closed** (never auto-bypasses TLS verification). Displays explicit TLS certificate error (*"TLS certificate for `notes.example.com` is not trusted by your system trust store"*) with guidance to install the CA certificate at the OS level. |

---

## 6. UI Probe Contract (`tests/gui_smoke.py` Verification Spec)

### 6.1 Naming Conventions

All `ui_probe::record` and `ui_probe::metric` identifiers follow Rustidian's existing kebab-case convention (`<surface>-<element>[:<stable-id>]`, matching `vault-manager`, `vault-recent:<path>`, `settings-page:<key>`, `settings-plugin:<id>`).

- **Stability Rule**: Settings page probes for the new pages use stable enum keys (`settings-page:Account` and `settings-page:Users`) rather than display strings so copy tweaks never break GUI tests, while existing 11 pages retain their exact existing keys (`settings-page:Appearance`, etc.).
- **Zero Secrets in Probes**: Never embed tokens, passwords, invite secrets, or `code_verifier` values in probe names or metrics.

### 6.2 Complete `ui_probe` Table

#### Surface 1: Server & Vault Switcher (`src/vault_manager.rs`)

| Probe / Metric Name | Type | Widget / Meaning |
| :--- | :--- | :--- |
| `server-manager` | rect | Root switcher modal frame (co-recorded alongside legacy `vault-manager` for backwards compatibility). |
| `server-add` | rect | `[ + Add server… ]` button in the Remote Servers section. |
| `server-row:<server_id>` | rect | Collapsible server header row. |
| `server-status:<server_id>` | rect | Connection status badge (`Connected`, `Reconnecting…`, `Signed out`, `Auth required`, `Offline`). |
| `server-more:<server_id>` | rect | Server overflow `[...]` menu button. |
| `server-signin:<server_id>` | rect | Inline `Sign in` button on signed-out / auth-required server row. |
| `server-vault:<server_id>/<vault_id>` | rect | Clickable remote vault row. |
| `server-vault-editors:<server_id>/<vault_id>` | rect | Optional live active-editor badge on remote vault row (visible only when `realtime_collab == true` and editors `> 0`). |
| `server-vault-more:<server_id>/<vault_id>` | rect | Remote vault overflow `[...]` menu button. |
| `server-vault-create:<server_id>` | rect | `[ + Create remote vault… ]` button under a server. |
| `server-add-url` | rect | Server URL `TextEdit` in Add Server modal. |
| `server-add-name` | rect | Display name `TextEdit` in Add Server modal. |
| `server-add-insecure-optin` | rect | Non-TLS LAN warning opt-in checkbox (only present for non-loopback `http://`). |
| `server-add-probe-status` | rect | Capability probe result summary box. |
| `server-add-submit` | rect | `Connect` / `Sign in…` primary button. |
| `server-add-use-pat` | rect | `Use Personal Access Token` fallback button. |
| `server-auth-wait` | rect | "Waiting for browser sign-in…" modal frame. |
| `server-auth-copy-link` | rect | `[ Copy sign-in link ]` button in OAuth waiting modal. |
| `server-auth-cancel` | rect | `[ Cancel ]` button in OAuth waiting modal. |
| `server-pat-input` | rect | Masked `rstd_pat_...` `TextEdit`. |
| `server-pat-submit` | rect | Submit PAT primary button. |
| `server-vault-form-name` | rect | Vault name `TextEdit` in Create/Edit Remote Vault modal. |
| `server-vault-form-submit` | rect | Create / Save remote vault primary button. |
| `server-vault-delete-confirm` | rect | Destructive delete/unregister confirmation button. |
| `settings-collab-enabled` | rect | Vault Collaboration Settings `collab.enabled` toggle switch. |
| `settings-collab-max-editors` | rect | Vault Collaboration Settings `collab.max_editors_per_note` numeric input. |
| `settings-collab-flush-ms` | rect | Vault Collaboration Settings `collab.flush_debounce_ms` numeric input. |
| `settings-collab-agent-presence` | rect | Vault Collaboration Settings `collab.show_agent_presence` toggle switch. |
| `settings-collab-excalidraw` | rect | Vault Collaboration Settings `collab.excalidraw_crdt` toggle switch. |
| `workspace-connection-banner` | rect | Non-blocking reconnect / offline WAL / auth-required strip above workspace. |
| `workspace-connection-action` | rect | Primary CTA (`Retry now` / `Sign in…`) inside the connection banner. |
| `workspace-permission-banner` | rect | Non-blocking mid-session `permission_changed` / `permission_revoked` notice strip. |
| `remote-sse-connected` | metric | `1.0` when SSE stream is live, `0.0` otherwise. |
| `remote-offline-pending-tabs` | metric | Count of dirty tabs waiting to sync while disconnected/unauthenticated. |

#### Surface 2: Settings → Account & Server (`src/settings_ui.rs`, `src/account_ui.rs`)

| Probe / Metric Name | Type | Widget / Meaning |
| :--- | :--- | :--- |
| `settings-page:Account` | rect | Sidebar navigation item for `Account & Server`. |
| `account-server-card` | rect | Server Overview card frame. |
| `account-switch-server` | rect | `[ Switch server… ]` button. |
| `account-sign-out` | rect | `[ Sign out ]` button. |
| `account-profile-role` | rect | Caller role badge (`owner`/`admin`/`member`/`viewer`). |
| `account-profile-display-name` | rect | Editable display name `TextEdit`. |
| `account-profile-email` | rect | Editable email `TextEdit`. |
| `account-profile-save` | rect | `[ Save ]` profile button. |
| `account-password-open` | rect | `[ Change password… ]` button (absent in `oauth2-external`). |
| `account-password-current` | rect | Current password `TextEdit`. |
| `account-password-new` | rect | New password `TextEdit`. |
| `account-password-confirm` | rect | Confirm new password `TextEdit`. |
| `account-password-submit` | rect | `[ Update password ]` button. |
| `account-sessions-revoke-others` | rect | `[ Sign out others ]` button. |
| `account-session:<session_id>` | rect | Session row rect. |
| `account-session-revoke:<session_id>` | rect | Individual session `[ Revoke ]` button. |
| `account-token-create` | rect | `[ + Create token… ]` button. |
| `account-token-name` | rect | PAT name `TextEdit` in Create PAT modal. |
| `account-token-scope:<scope>` | rect | Scope checkbox (e.g., `account-token-scope:notes:write`). |
| `account-token-submit` | rect | `[ Create token ]` submit button. |
| `account-token-secret` | rect | Show-once secret modal frame (`rstd_pat_...` display). |
| `account-token-secret-copy` | rect | `[ Copy token ]` button inside show-once modal. |
| `account-token-secret-close` | rect | `[ Done ]` / close button on show-once modal. |
| `account-token:<token_id>` | rect | PAT row rect. |
| `account-token-revoke:<token_id>` | rect | PAT `[ Revoke ]` button. |
| `account-consent:<client_id>` | rect | Connected OAuth application row rect. |
| `account-consent-revoke:<client_id>` | rect | OAuth consent `[ Revoke ]` button. |

#### Surface 3: Settings → Users & Access (`src/settings_ui.rs`, `src/admin_ui.rs`)

| Probe / Metric Name | Type | Widget / Meaning |
| :--- | :--- | :--- |
| `settings-page:Users` | rect | Sidebar navigation item for `Users & Access` (MUST be absent for `member`/`viewer`/`none`). |
| `admin-tab:users` | rect | `Users` sub-tab button. |
| `admin-tab:invites` | rect | `Invitations` sub-tab button. |
| `admin-tab:oauth-clients` | rect | `OAuth Clients` sub-tab button. |
| `admin-tab:audit-log` | rect | `Audit Log` sub-tab button. |
| `admin-tab:collab` | rect | `Active Collab` sub-tab button (absent when `realtime_collab == false` or lacking `admin:server`). |
| `admin-user-search` | rect | Directory search input (`q`). |
| `admin-user-filter-role` | rect | Role filter ComboBox. |
| `admin-user-filter-status` | rect | Status filter ComboBox. |
| `admin-user-create` | rect | `[ + Create user… ]` button. |
| `admin-user:<user_id>` | rect | Clickable user row in Users Directory. |
| `admin-user-load-more` | rect | `[ Load more… ]` cursor pagination button. |
| `admin-user-create-username` | rect | Username field in Create User modal. |
| `admin-user-create-role` | rect | Role ComboBox in Create User modal. |
| `admin-user-create-password` | rect | Initial password field (absent in `oauth2-external`). |
| `admin-user-create-submit` | rect | `[ Create user ]` button. |
| `admin-user-detail` | rect | User Detail sub-view container. |
| `admin-user-detail-back` | rect | `← Users` back button. |
| `admin-user-detail-role` | rect | Role selector in User Detail. |
| `admin-user-detail-save` | rect | `[ Save ]` profile/role button. |
| `admin-user-detail-suspend` | rect | `[ Suspend ]` / `[ Reactivate ]` button. |
| `admin-user-detail-reset-password` | rect | `[ Reset password ]` button (absent in `oauth2-external`). |
| `admin-user-detail-temp-password` | rect | Show-once temporary password modal frame. |
| `admin-user-detail-force-signout` | rect | `[ Force sign-out ]` button. |
| `admin-user-detail-delete` | rect | `[ Delete user ]` button. |
| `admin-user-delete-input` | rect | Typed username confirmation `TextEdit`. |
| `admin-user-delete-confirm` | rect | Final destructive delete button. |
| `admin-grant:<vault_id>` | rect | Per-vault access grant ComboBox in User Detail. |
| `admin-invite-create` | rect | `[ + Create invite… ]` button. |
| `admin-invite-submit` | rect | Submit Create Invite button. |
| `admin-invite-secret` | rect | Copy-once invite URL/token modal frame. |
| `admin-invite:<invite_id>` | rect | Invite row rect. |
| `admin-invite-revoke:<invite_id>` | rect | Revoke unused invite button. |
| `admin-oauth-client:<client_id>` | rect | OAuth client row rect. |
| `admin-oauth-client-revoke:<client_id>` | rect | `[ Revoke ]` OAuth client button. |
| `admin-audit-filter-action` | rect | Audit log action filter control. |
| `admin-audit-row:<entry_id>` | rect | Audit log entry row rect. |
| `admin-audit-load-more` | rect | Audit log `[ Load more… ]` button. |
| `admin-collab-filter-vault` | rect | Vault filter ComboBox in Active Collab Sessions tab. |
| `admin-collab-filter-user` | rect | User filter control in Active Collab Sessions tab. |
| `admin-collab-session:<session_id>` | rect | Live collaborative session row rect in Active Collab Sessions tab. |
| `admin-collab-disconnect:<session_id>` | rect | `[ Disconnect ]` action button on a live collaborative session row. |
| `admin-collab-disconnect-confirm` | rect | Destructive confirm button in the Disconnect Session confirmation modal. |

> **Editor-Canvas Collaborative Probes**: In-editor collaborative widgets (`collab-avatars`, `collab-avatar:<user_id>`, `collab-agent-badge`, `collab-cursor:<user_id>`, `collab-follow:<user_id>`, `collab-follow-stop`, `collab-status:<state>`, `collab-offline-banner`, `collab-lock-banner`, `collab-lock-force-release`, `collab-active-editors`, `collab-pending-wal-updates`) are specified in [MULTIUSER_EDITING.md](./MULTIUSER_EDITING.md) §8.5 and verified under `tests/gui_smoke.py --section collab` ([MULTIUSER_EDITING.md](./MULTIUSER_EDITING.md) §9.4).

### 6.3 `tests/gui_smoke.py` Verification Sections

Add two targeted sections to `tests/gui_smoke.py` (executed against a disposable `rustidian-server` spawned on an ephemeral loopback port over a disposable copy of `demo-vault/`, with isolated temporary `XDG_DATA_HOME` / `XDG_STATE_HOME`), complementing `--section collab` in [MULTIUSER_EDITING.md](./MULTIUSER_EDITING.md) §9.4:

#### Section 1: `--section remote-server`

1. **Local-mode cleanliness**: Launch on local disposable `demo-vault/` (`auth_mode: none`); open Settings; assert `settings-page:Users` is **absent**, `workspace-connection-banner` is **absent**, and `idle-cpu` remains unaffected.
2. **Add Server & Capability Probe (`oauth2-embedded`)**: Open Switcher (`server-manager`), click `server-add`, enter loopback server URL, verify `server-add-probe-status` displays `"OAuth 2.1 (Built-in)"`.
3. **Non-TLS LAN Guard**: Temporarily type `http://192.0.2.10:4193` into `server-add-url`; assert `server-add-insecure-optin` appears and `server-add-submit` stays disabled until checked. Restore loopback URL.
4. **Sign-In (OAuth Loopback + PAT Fallback)**:
   - Click `server-add-submit`; assert `server-auth-wait`, `server-auth-copy-link`, and `server-auth-cancel` appear; cancel and verify clean return.
   - Click `server-add-use-pat`, enter a test owner PAT (`rstd_pat_...`), submit, assert `server-status:<id>` transitions to `Connected` and remote `demo-vault` appears as `server-vault:<id>/demo` (with `server-vault-editors:<id>/demo` appearing once a collaborative editor attaches).
5. **Open Remote Vault & Non-Blocking Disconnect / WAL Resilience**:
   - Click remote `demo-vault`, verify editor opens and `remote-sse-connected == 1.0`.
   - Type an edit into a note, then stop the test server while dirty.
   - Assert `workspace-connection-banner` appears, `remote-offline-pending-tabs >= 1.0` (or `collab-pending-wal-updates >= 1.0` when `realtime_collab == true`), the editor remains responsive to further typing (zero modal lockup), and restarting the server clears the banner and persists the exact edited Markdown bytes on server disk.
6. **Remote Vault CRUD & Vault Collaboration Settings**: Create a new remote vault (`server-vault-create:<id>`), open its settings modal, verify `settings-collab-enabled`, `settings-collab-max-editors`, `settings-collab-flush-ms`, `settings-collab-agent-presence`, and `settings-collab-excalidraw` persist via `PATCH /v1/vaults/{vault_id}/settings`, then unregister the vault (`delete_files=false`) and verify server disk files remain untouched.

#### Section 2: `--section user-management`

1. **Account & Server (`Page::Account`)**:
   - Open Settings → `settings-page:Account`.
   - Edit `account-profile-display-name` and click `account-profile-save`; reload settings and assert updated display name persists.
   - Click `account-token-create`, name token, toggle `account-token-scope:notes:read`, submit; assert `account-token-secret` modal appears with `account-token-secret-copy`; close modal; assert new `account-token:<id>` appears in list and secret is no longer present in DOM/probe; revoke token and assert removal.
   - Verify seeded session appears (`account-session:<id>`) and seeded OAuth consent appears (`account-consent:<client_id>`) and can be revoked cleanly.
2. **Admin Role Gating (`member` vs `owner`)**:
   - Sign in as a `member` user; open Settings; assert `settings-page:Users` is **absent** and `Admin: Manage users & access` is absent from Command Palette.
   - Sign back in as `owner`; open Settings; assert `settings-page:Users` is present and clickable.
3. **Users Directory, Last-Owner Guard & Per-Vault Grants (`admin-tab:users`)**:
   - Open `owner`'s own detail view (`admin-user:<owner_id>`); verify role demotion, suspend, and delete controls are disabled (last-owner protection).
   - Click `admin-user-create`, create user `bob` (`member`), verify `admin-user:<bob_id>` appears and search filter (`admin-user-search`) isolates `bob`.
   - Open `bob`'s detail view, change `admin-grant:demo` to `Read`, verify server `GET /v1/admin/users/<bob_id>/vault-grants` reflects `read`.
   - Trigger `admin-user-detail-reset-password`, assert `admin-user-detail-temp-password` show-once modal appears.
   - Trigger `admin-user-detail-delete`, verify `admin-user-delete-confirm` stays disabled until `bob` is typed into `admin-user-delete-input`, then confirm and assert `bob` is removed.
4. **Invitations, OAuth Clients, Active Collab Sessions & Audit Log**:
   - `admin-tab:invites`: create invite → assert `admin-invite-secret` modal appears → close → revoke pending invite.
   - `admin-tab:oauth-clients`: verify registered test DCR client appears (`admin-oauth-client:<id>`) → revoke client → assert removal.
   - `admin-tab:collab`: with a secondary collaborative session connected on `demo`, filter via `admin-collab-filter-vault` and `admin-collab-filter-user`, verify `admin-collab-session:<session_id>` renders, click `admin-collab-disconnect:<session_id>` and confirm via `admin-collab-disconnect-confirm`; assert the target peer immediately receives `permission_revoked` (showing `workspace-permission-banner` without discarding any local draft) and the session row disappears.
   - `admin-tab:audit-log`: verify audit rows (`admin-audit-row:<id>`) record the user creation, grant update, password reset, invite creation, client revocation, and collaborative session disconnect executed in the steps above.
5. **Palette & Narrow Viewport Sanity**:
   - Resize window to narrow mobile aspect ratio (`412 × 915`) and switch between Light (`Original teal`) and Dark (`Midnight Ice`) themes while `Page::Account` and `Page::Users` (including `admin-tab:collab`) are open; assert zero clipped/off-screen primary buttons and zero `spacing_scale.rs` violations.
   - *(Full two-window live co-editing, remote cursors, Follow Mode, per-user Undo/Redo, offline WAL merge, and advisory lock banner checks run in `tests/gui_smoke.py --section collab`, specified in [MULTIUSER_EDITING.md](./MULTIUSER_EDITING.md) §9.4.)*
