# Rustidian CLI Surface Specification (`rustidian-cli`)

**Status:** Draft (Implementation-Ready Surface Contract)  
**Crate:** `crates/rustidian-cli` · **Binary:** `rustidian-cli`  
**Companion Specs:** [Spec Index](./README.md) · [Client–Server Architecture](./CLIENT_SERVER_ARCHITECTURE.md) · [Multiuser Editing](./MULTIUSER_EDITING.md) · [Auth & MCP](./api/AUTH_AND_MCP.md) · [OpenAPI](./api/openapi.yaml) · [MCP Contract](./api/mcp-contract.json)

---

## 1. Binary Identity, Server-Blind Architecture & Compatibility

### 1.1 Standalone Server-Blind Binary (`rustidian-cli`)

`rustidian-cli` is a standalone Rust binary built in `crates/rustidian-cli` with dependencies restricted strictly to `rustidian-protocol`, `rustidian-client`, and `clap` (plus terminal/keyring helpers). It **never** calls `rustidian-core` or reads/writes vault files directly on disk.

Every command constructs a `Box<dyn rustidian_client::ServerClient>` and operates strictly through the `ServerClient`, `VaultBackend`, `CollabClient`, `HistoryClient`, `ProfileClient`, and `AdminClient` trait seam defined in [CLIENT_SERVER_ARCHITECTURE.md](./CLIENT_SERVER_ARCHITECTURE.md) and [MULTIUSER_EDITING.md](./MULTIUSER_EDITING.md). Consequently, every command, flag, output schema, and exit code behaves identically across all three deployment topologies:

| Topology | Connection Target | Concrete Client Implementation | Auth Mode |
| :--- | :--- | :--- | :--- |
| **Local Embedded** | `--local <dir>`, `--server local://<dir>`, or default local vault | `LocalClient` (in-process `rustidian-core`, zero sockets, zero CRDT overhead) | `none` |
| **Local Daemon** | `--server unix:///run/user/<uid>/rustidian/server.sock` or `--server http://127.0.0.1:4193` | `RemoteClient` over UDS / loopback HTTP (`rustidian.collab.v1` enabled) | `none` or `BearerToken` |
| **Remote HTTPS Server** | `--server https://notes.example.com` or `--profile <name>` | `RemoteClient` over HTTPS (`/v1/*`, SSE, `/collab/ws`, `/mcp`) | `oauth2-embedded` or `oauth2-external` (OAuth 2.1 PKCE / PAT) |

On both **Local Daemon** and **Remote Server** topologies, `rustidian-cli` seamlessly interoperates with live multiuser collaborative sessions (desktop GUI, Android, CLI, HTTP, and MCP agents) via `note patch`, `note edit --merge crdt`, `collab`, `lock`, and `admin collab`—merging surgical CLI edits into active CRDT rooms without clobbering concurrent human keystrokes, cursors, or per-user undo stacks. Mode 1 (**Local Embedded**) returns `VaultCapabilities.realtime_collab == false` and `advisory_locks == false` and pays zero CRDT runtime overhead.

#### Hard Invariants Preserved by the CLI
- **Ordinary Markdown bytes**: `note read --format raw` and `note write <path> -` preserve exact UTF-8 bytes verbatim (no `\r\n` ↔ `\n` normalization, no trailing-newline injection, no frontmatter rewriting), and no CRDT sidecar metadata is ever written inside `<vault>/`.
- **Atomic saving & external-change detection**: all writes pass through `rustidian-core`'s atomic write + compare-and-swap (CAS) pipeline (`If-Match` / `If-None-Match`) or merge cleanly through the server's CRDT materialization pipeline when a live collaborative session is active.
- **Zero `.obsidian/` mutations**: the CLI never writes to `.obsidian/`; it reads vault configuration exclusively via `GET /v1/vaults/{vault_id}/config`.
- **Safe paths**: vault-relative paths use POSIX forward slashes (`/`), have no leading `/`, no `..`, no NUL bytes, and reject symlink escapes.

### 1.2 Relationship with the Existing `rustidian` Desktop Binary

The existing desktop GUI binary (`rustidian`, implemented in `src/main.rs`) retains **100% backward compatibility** with all existing command-line arguments and environment variables:

| Existing `rustidian` Invocation | Behavior (Unchanged) |
| :--- | :--- |
| `rustidian --version` / `-V` | Prints `Rustidian <version>` and exits `0`. |
| `rustidian --help` / `-h` | Prints desktop usage summary and exits `0`. |
| `rustidian --check-vault <VAULT_FOLDER>` | Opens and indexes a local vault folder, prints `vault=... notes=... index_us=... warnings=...`, exits `0` / `1` / `2`. |
| `rustidian --install-plugin <PACKAGE_FOLDER>` | Installs and enables an extracted native plugin package, exits `0` / `1`. |
| `rustidian [VAULT_FOLDER \| FILE \| obsidian://... \| rustidian://...]` | Opens the desktop GUI window (or hands off to the running single-instance window on Unix), resolving `RUSTIDIAN_DEFAULT_VAULT` > saved default vault > last-opened vault > bundled demo vault. |

`rustidian-cli` does **not** launch a GUI window, does **not** link `egui`/`eframe`, and is designed for fast, scriptable, headless, and interactive terminal workflows.

### 1.3 Relationship with `rustidian-server` and MCP `stdio`

Both `rustidian-server` and `rustidian-cli` can speak MCP (`2025-11-25`, `2025-06-18`, `2025-03-26`) over `stdio`, serving complementary roles:

| Entry Point | Architecture | Intended Use Case |
| :--- | :--- | :--- |
| `rustidian-server --stdio --vault <path>` | Direct embedded server engine over `stdin`/`stdout` (zero network ports, `auth_mode: "none"`). | Local single-user MCP agents (e.g., Claude Desktop, IDE agents) operating directly on a local Markdown folder without running a background daemon. |
| `rustidian-cli mcp serve --stdio` | Backend-blind MCP `stdio` bridge using the resolved CLI profile / `--server` target. | Connecting local `stdio`-only MCP hosts (such as Claude Desktop or local CLI agents) seamlessly to a **local daemon** (`unix://` / loopback), a **remote HTTPS `rustidian-server`** (forwarding OAuth 2.1 auto-refreshed tokens or `RUSTIDIAN_TOKEN` PATs to `/mcp`), or a **local embedded vault** (`--local <dir>`). |

---

## 2. Global Options, Profile Resolution & Environment Variables

### 2.1 Global Flags (Accepted on Every Command)

Global flags may appear before or after subcommands (`clap` `global = true`):

| Flag | Short | Argument / Values | Default | Description |
| :--- | :---: | :--- | :--- | :--- |
| `--server` | `-s` | `<URL \| PATH>` | *(resolved)* | Target backend: `https://...`, `http://127.0.0.1:<port>`, `unix:///path/to/server.sock`, or `local://<dir>`. |
| `--local` | `-L` | `<DIR>` | *(none)* | Convenience alias for `--server local://<DIR>` (mutually exclusive with `--server` and `--profile`). |
| `--profile` | `-p` | `<NAME>` | *(active)* | Named connection profile from `$XDG_CONFIG_HOME/rustidian/cli.toml`. |
| `--vault` | — | `<VAULT_ID_OR_NAME>` | *(resolved)* | Active vault selector (exact `vault_id` or unique case-insensitive vault name; `-V` is reserved for `--version`). |
| `--token` | — | `<TOKEN>` | *(none)* | Bearer token or PAT (`rstd_pat_...`) override. **Never** echoed to logs, stdout, or stderr. Emits a stderr warning on interactive terminals advising `--token-env` or `RUSTIDIAN_TOKEN` to avoid shell history and `ps` exposure. |
| `--token-env` | — | `<ENV_VAR>` | — | Name of an environment variable containing the Bearer token or PAT (e.g., `--token-env CI_RUSTIDIAN_PAT`). Mutually exclusive with `--token`. |
| `--format` | `-f` | `text \| json \| ndjson \| raw` | `text` | Output format on `stdout`. `raw` outputs exact unformatted bytes (for `note read`, `attachment get`, `theme-css get`, etc.). |
| `--json` | — | *(flag)* | `false` | Shorthand alias for `--format json`. Mutually exclusive with `--format`. |
| `--quiet` | `-q` | *(flag)* | `false` | Suppress non-essential stderr notices, spinners, and hints. Data output on stdout is unaffected. |
| `--verbose` | `-v` | *(repeatable)* | `0` | Increase diagnostic logging on `stderr` (`-v`: request summary; `-vv`: HTTP status/headers/SSE frames with `Authorization`, `Cookie`, and token bodies strictly redacted). |
| `--no-color` | — | *(flag)* | `false` | Disable ANSI color/styling on stdout and stderr. Automatically enabled when stdout/stderr is not a TTY or `NO_COLOR` is set. |
| `--yes` | `-y` | *(flag)* | `false` | Automatically confirm destructive prompts (e.g., `vault delete`, `recovery clear`, `admin users delete`) without reading from TTY. |
| `--timeout` | — | `<DURATION>` | `30s` | Per-request network/RPC timeout (e.g., `500ms`, `15s`, `2m`). Ignored for long-lived streams (`vault watch`, `collab watch`, `mcp serve --stdio`). |
| `--help` | `-h` | *(flag)* | — | Print help for the binary or subcommand and exit `0`. |
| `--version` | `-V` | *(flag)* | — | Print `rustidian-cli <version>` and exit `0`. |

### 2.2 Configuration & Connection Precedence Chain

When resolving the target server, credentials, vault, and formatting, `rustidian-cli` evaluates sources strictly from highest to lowest precedence:

1. **CLI flags**: `--server` / `--local`, `--profile`, `--vault`, `--token` / `--token-env`, `--format` / `--json`, `--no-color`, `--timeout`.
2. **Environment variables** (Rustidian never auto-loads `.env` files; see [docs/ENVIRONMENT.md](../ENVIRONMENT.md)):
   - `RUSTIDIAN_SERVER`: Backend URL or path (`https://...`, `http://127.0.0.1:...`, `unix://...`, `local://<dir>`).
   - `RUSTIDIAN_PROFILE`: Named profile in `cli.toml`.
   - `RUSTIDIAN_VAULT`: Active vault ID or name.
   - `RUSTIDIAN_TOKEN`: Bearer token or PAT (`rstd_pat_...`). Never logged or persisted.
   - `RUSTIDIAN_DEFAULT_VAULT`: Existing local default vault directory override (shared with the `rustidian` desktop binary; treated as `local://<dir>` when no remote server or profile is selected).
   - `RUSTIDIAN_FORMAT`: Default output format (`text`, `json`, `ndjson`, `raw`).
   - `RUSTIDIAN_TIMEOUT`: Default timeout duration (e.g., `30s`).
   - `NO_COLOR`: Standard non-empty convention disabling ANSI colors.
3. **Optional Project / Directory `.rustidian` Hint** *(read-only, never auto-created)*:
   - Starting from the current working directory and walking upward (stopping at the user's home directory or filesystem mount boundary), if a regular file named `.rustidian` (non-symlink, `<= 4 KiB`) exists, `rustidian-cli` may read `profile`, `server`, and `vault` hints from it.
   - **Security rule**: `.rustidian` files **MUST NOT** contain tokens or credentials; if a `token` key is encountered, `rustidian-cli` ignores it and emits a warning on `stderr`. `rustidian-cli` never writes a `.rustidian` file into any vault folder.
4. **Active Profile in `$XDG_CONFIG_HOME/rustidian/cli.toml`**:
   - Uses `active_profile` from `cli.toml` (defaults to `~/.config/rustidian/cli.toml` on Linux, `~/Library/Application Support/rustidian/cli.toml` on macOS).
5. **Local Embedded Default Vault Fallback** (identical to `src/vaults.rs`):
   - `$XDG_DATA_HOME/rustidian/default-vault` (if present and an existing directory), otherwise
   - `$XDG_DATA_HOME/rustidian/last-vault` (first line, if present and an existing directory).
   - If none resolves and the command requires a vault, exit `2` with an actionable hint (`--local <dir>`, `--vault <id>`, or `rustidian-cli server add`).

#### `$XDG_CONFIG_HOME/rustidian/cli.toml` Schema

`cli.toml` stores non-secret connection profiles only (mode `0600` recommended, zero plaintext secrets):

```toml
version = 1
active_profile = "work"
default_format = "text"

[profiles.local-daemon]
server = "unix:///run/user/1000/rustidian/server.sock"
default_vault = "personal"

[profiles.work]
server = "https://notes.example.com"
default_vault = "engineering"
auth_method = "oauth2"         # "none" | "oauth2" | "pat"
credential_store = "keyring"   # "keyring" | "encrypted_file" | "env_only"
timeout = "30s"

[profiles.demo]
server = "local://./demo-vault"
```

### 2.3 Vault Selection Rules

For every vault-scoped command, the target `vault_id` is resolved as follows:
1. If connected via `--local <dir>` / `local://<dir>`, `LocalClient` exposes that single directory as its active vault automatically (no `--vault` required).
2. Otherwise, if `--vault <VALUE>` (or `RUSTIDIAN_VAULT` / `.rustidian` / profile `default_vault`) is set:
   - Exact match against `VaultSummary.id`.
   - Else unique case-insensitive match against `VaultSummary.name`.
   - If ambiguous (multiple vaults share the same name), fail with exit code `2` listing the matching `vault_id`s.
   - If no vault matches, fail with exit code `5` (`not_found`).
3. If no vault selector is specified, `rustidian-cli` queries `list_vaults()`:
   - If exactly **1** vault is accessible, auto-select it.
   - If **0** vaults exist, fail with exit code `5`.
   - If **>1** vaults exist, fail with exit code `2` listing available vault IDs and names on `stderr`.

### 2.4 Credential Storage & Security

- **Primary (Interactive Desktop/Workstation)**: OS Keyring via platform-native backends:
  - Linux: Secret Service (`org.freedesktop.secrets`, e.g., GNOME Keyring / KWallet)
  - macOS: Keychain Services
  - Windows: Windows Credential Manager
  - Keyring entries are keyed by `service = "rustidian-cli"` and `account = "<profile_name>@<server_origin>"`, storing a JSON bundle containing `{ access_token, refresh_token, expires_at, resource, scopes, client_id }` or `{ pat }`.
- **Headless / SSH / Container Fallback**:
  1. **Environment variable (preferred for CI/automation)**: `RUSTIDIAN_TOKEN` or `--token-env <VAR>` with a scoped PAT (`rstd_pat_...`). Never written to disk.
  2. **Opt-in encrypted file (`credential_store = "encrypted_file"`)**: `$XDG_CONFIG_HOME/rustidian/credentials.enc` (mode `0600`), AEAD-encrypted (`XChaCha20-Poly1305` / `Argon2id` passphrase or machine-sealed key). `rustidian-cli` **never** silently falls back to plaintext credential storage without explicit user opt-in (`--allow-plaintext-store` is intentionally omitted by design).
- **Automatic OAuth 2.1 Refresh**: Before sending a request with an expiring OAuth 2.1 access token (`< 60s` remaining) or upon receiving HTTP `401` with `error="invalid_token"`, `RemoteClient` performs a single-flight `POST /oauth/token` (`grant_type=refresh_token`), atomically persists the rotated refresh token into the credential store, and retries the request once. If refresh fails (e.g., revoked family), the CLI clears stale tokens and exits `3` instructing the user to run `rustidian-cli server login`.
- **Fail-Closed Plaintext Transport Guard**: `rustidian-cli` refuses to transmit Bearer tokens or PATs over non-TLS `http://` URLs unless the host is strictly loopback (`127.0.0.1`, `::1`, `localhost`) or the user explicitly opts in via `--allow-insecure-http` (never persisted silently).

---

## 3. Output, Stdin/Stdout/Stderr & Exit Code Contracts

### 3.1 Stream Separation (`stdout` vs `stderr`)

| Stream | Allowed Content | Strict Prohibitions |
| :--- | :--- | :--- |
| **`stdout`** | Exclusively the requested command output (`text` tables/listings, `json` document, `ndjson` event lines, `raw` Markdown/attachment/CSS bytes, or MCP JSON-RPC 2.0 frames in `mcp serve --stdio`). | **Never** emit spinners, prompts, progress bars, debug logs, deprecation warnings, or error messages to `stdout`. |
| **`stderr`** | Interactive prompts, confirmation questions, progress indicators (only when stderr is a TTY and `--quiet` is false), warnings, verbose traces (`-v`/`-vv`), and error diagnostics. | **Never** emit raw Bearer tokens, PATs, passwords, or OAuth refresh tokens. |

### 3.2 Output Formats (`--format`)

- **`text`** *(default)*: Human-readable aligned tables, indented trees, or concise status lines. When `stdout` is not a TTY, ANSI color codes and interactive spinners are disabled automatically; tabular columns remain clean and parseable.
- **`json`** *(alias `--json`)*: Single valid UTF-8 JSON value matching the canonical DTO schema in [api/openapi.yaml](./api/openapi.yaml). Collections return the full object (`{ "items": [...], "next_cursor": ... }` or schema-matched envelope). On error, when `--json` / `--format json` is set, `stderr` receives the structured RFC 9457 `ProblemDetails` JSON object (`{ "type", "title", "status", "code", "detail", ... }`) so scripts can inspect `code`, `current_revision`, or `required_scopes` programmatically.
- **`ndjson`**: One compact JSON object per `\n`-terminated line. Used naturally by streaming commands (`vault watch`, `collab watch`) and optionally on list commands (`note list`, `search query`, `admin audit list`) for streaming `jq`/pipeline consumption.
- **`raw`**: Exact unformatted payload bytes directly to `stdout` with zero framing or trailing newline added (`note read --format raw` / `--raw`, `attachment get`, `recovery show`, `template render`, `prefs theme-css get`). Commands without a natural raw byte payload reject `--format raw` with exit code `2`.

### 3.3 Byte-Exact `stdin` Piping

Commands that accept `-` as a content/file source read `stdin` verbatim:
- **`note write <path> -`** and **`note create <path> --stdin`**: reads all bytes from `stdin` until EOF with **zero** line-ending conversion, **zero** UTF-8 BOM stripping, and **zero** trailing-newline modification. Invalid UTF-8 or NUL bytes (`0x00`) are rejected locally before transmission with exit code `2`.
- **`attachment put <path> -`** and **`attachment import -`**: reads arbitrary binary bytes from `stdin` until EOF (up to server `limits.max_attachment_bytes`).
- **Interactive prompt guard**: whenever `stdin` is consumed for payload data (`-`), interactive confirmations and conflict prompts read from `/dev/tty` (Unix) / `CONIN$` (Windows) if available, or fail deterministically when non-interactive (requiring `--yes` or `--on-conflict`).

### 3.4 Optimistic Concurrency (CAS), Collaborative Merge & Advisory Lock Contract

All mutating commands expose uniform optimistic-concurrency and advisory-lock flags aligned with [api/AUTH_AND_MCP.md §6.3](./api/AUTH_AND_MCP.md), [MULTIUSER_EDITING.md](./MULTIUSER_EDITING.md), and [api/mcp-contract.json](./api/mcp-contract.json):

| CLI Flag | HTTP Wire Mapping | MCP Mapping | Semantics |
| :--- | :--- | :--- | :--- |
| `--if-match <REVISION>` | `If-Match: "<REVISION>"` | `expected_revision` | Commit only if current server revision equals `<REVISION>`; otherwise abort with `412 revision_mismatch` (exit `6`). |
| `--if-not-exists` | `If-None-Match: *` | `if_not_exists: true` | Atomic noclobber creation; fail with `412 revision_mismatch` / `409 conflict` (exit `6`) if target already exists. |
| `--on-conflict <POLICY>` | `?on_conflict=fail\|copy\|overwrite` | `on_conflict` | `fail` *(default)*: abort with exit `6`; `copy` *(file/note/attachment writes)*: atomically write `<stem> conflict copy.<ext>` (or `<stem> conflict copy N.<ext>`) without touching the original; `overwrite`: snapshot displaced bytes into File Recovery (for notes) and replace atomically. |
| `--lock-id <LOCK_ID>` | `X-Rustidian-Lock-Id: <LOCK_ID>` (or body/query `lock_id`) | `lock_id` | Supplies an active advisory lease lock ID when writing, patching, renaming, moving, or trashing a locked entry. Omitting or passing a non-matching lease on a locked entry fails with `423 Locked` (`locked`, exit `6`). |

Mutating commands always include the resulting `revision` in `--format json` output (and display or omit cleanly in `text` mode; `--print-revision` prints only the new `revision` token for shell capture in CAS pipelines).

When a stateless write (`note write`, `note edit --merge cas`, etc.) receives **`412 Precondition Failed`** (`revision_mismatch`), `rustidian-cli` checks the `RevisionMismatchProblem` payload for `active_collab_session` and `active_editors_count`. When `active_collab_session == true`, `stderr` explicitly surfaces the live collaborative state (e.g., `Conflict (412 revision_mismatch): live collaborative session active (active_editors_count=2). Retry with 'rustidian-cli note patch', 'rustidian-cli note edit --merge crdt', or '--on-conflict copy'.`) and includes both fields verbatim in `--json` error output.

#### `$VISUAL` / `$EDITOR` Interactive CAS & CRDT Workflow (`rustidian-cli note edit <path>`)

`note edit <path>` supports `--merge <cas|crdt>` so editing a note in an external terminal editor never silently clobbers concurrent edits from the desktop GUI, another CLI invocation, Git, or an MCP agent:

- `--merge cas` *(default on Mode 1 Local Embedded and when `VaultCapabilities.realtime_collab == false`)*: commits via `PUT /v1/vaults/{vault_id}/notes/{path}` guarded by `If-Match`.
- `--merge crdt` *(available when `VaultCapabilities.realtime_collab == true`; returns exit `7` `capability_unsupported` if unsupported)*: commits via `PATCH /v1/vaults/{vault_id}/notes/{path}` (`patchNote`) using `three_way_text` + `base_revision` (plus optional `--lock-id` and `--origin-hint`), so concurrent human collaborators' edits merge cleanly into the live CRDT room without clobbering!

Execution sequence:

1. **Read baseline**: Fetches exact note bytes and initial `revision` (`rev_0`) via `read_note` (or starts from empty buffer with `if_not_exists = true` when `--create` is passed and the note does not yet exist).
2. **Stage temp file**: Writes exact bytes to a private `0600` temporary file inside `$TMPDIR` with the original filename suffix (e.g., `rustidian-edit-XXXXXX-<stem>.md`) so editor filetype detection works properly.
3. **Launch editor**: Spawns `$VISUAL` → `$EDITOR` → platform fallback (`vi` / `nano`) attached to the controlling terminal. If the editor exits non-zero, preserves the temp file, reports its path on `stderr`, and exits `1`.
4. **No-op detection**: Compares edited bytes against baseline bytes. If byte-for-byte identical, deletes the temp file and exits `0` without issuing any write (preserving mtime and recovery history).
5. **Commit (`--merge cas` vs `--merge crdt`)**:
   - In **`cas`** mode: submits `save_note` with `If-Match: "<rev_0>"` (or `If-None-Match: *` for `--create`) and optional `X-Rustidian-Lock-Id`.
   - In **`crdt`** mode: submits `patchNote` (`PATCH /v1/vaults/{vault_id}/notes/{path}`) with `{ base_revision: rev_0, three_way_text: edited_text, lock_id, origin_hint }`. On success, prints the merged revision (and reports whether the edit merged into an active CRDT room).
6. **Conflict resolution (`412 revision_mismatch`)**:
   - If `--on-conflict copy|overwrite|fail` was passed on the command line, applies that policy automatically.
   - Else if attached to an interactive TTY, displays the server's `current_revision`, `modified_at`, and (when present) `active_collab_session` + `active_editors_count` hints on `stderr` and prompts:
     - `[m]` **Three-way CRDT merge** *(shown when `VaultCapabilities.realtime_collab == true`)* — retries via `PATCH .../notes/{path}` (`three_way_text` + `base_revision`) to merge cleanly with live collaborators.
     - `[c]` **Save conflict copy** (`on_conflict=copy`) — prints the created conflict copy path.
     - `[o]` **Overwrite** (`on_conflict=overwrite`) — snapshots displaced server bytes to File Recovery and writes edited buffer.
     - `[d]` **Show unified diff** — fetches current server bytes, displays a unified diff (server vs your edited buffer), and re-prompts.
     - `[e]` **Re-open editor** — lets you edit further before choosing again.
     - `[a]` **Abort** — leaves the temp file intact on disk, prints its path on `stderr`, and exits `6`.
   - Else (non-interactive without `--on-conflict`): leaves the temp file intact on disk, prints its path and conflict metadata (including `active_collab_session` / `active_editors_count` hints) to `stderr`, and exits `6`.

### 3.5 Complete Exit Code Table

| Exit Code | Symbolic Name | HTTP / RFC 9457 Mapping | Meaning & Recommended Script Action |
| :---: | :--- | :--- | :--- |
| **`0`** | `OK` | `2xx` (`200`, `201`, `202`, `204`, `206`) | Command succeeded. |
| **`1`** | `INTERNAL_ERROR` | `500` (`internal_error`), local unexpected I/O error | Unexpected server or local runtime failure. |
| **`2`** | `USAGE_OR_VALIDATION` | `400` (`invalid_request`, `parse_error`), `413` (`payload_too_large`), `415` (`unsupported_media_type`), `422` (`unprocessable_entity`, `invalid_params`), bad CLI flags, ambiguous vault, invalid query/YAML | Fix arguments, path, UTF-8 payload, search syntax, or YAML frontmatter. |
| **`3`** | `UNAUTHORIZED` | `401` (`unauthorized`) | Missing, expired, or invalid credentials. Run `rustidian-cli server login` or supply `RUSTIDIAN_TOKEN`. |
| **`4`** | `FORBIDDEN` | `403` (`forbidden`, `insufficient_scope`) | Insufficient OAuth scope (stderr lists `required_scopes` for step-up re-login) or denied by `ServerRole` / `VaultPermission` / PAT vault allowlist. |
| **`5`** | `NOT_FOUND` | `404` (`not_found`) | Vault, note, folder, attachment, bookmark, workspace, trash receipt, recovery version, collab session, lock, or user does not exist (or vault hidden by ACL). |
| **`6`** | `CONFLICT` | `409` (`conflict`, `collab_limit_reached`), `412` (`revision_mismatch`), `423` (`locked`) | Conflict / Precondition / Lock / Capacity: CAS precondition failed (`412` surfaces `active_collab_session` + `active_editors_count` hints when a live CRDT room is open), target already exists (`--if-not-exists`), advisory lease lock held by another user (`423 locked` — pass `--lock-id <LOCK_ID>` via `X-Rustidian-Lock-Id` if you hold the lease, wait for expiry, or admin `lock release --force`), max concurrent editors exceeded (`409 collab_limit_reached`), or last-owner invariant violation. Re-read, switch to `note patch` / `note edit --merge crdt`, or pass `--on-conflict copy\|overwrite`. |
| **`7`** | `CAPABILITY_UNSUPPORTED` | `501` (`auth_disabled`, `capability_unsupported`) | Feature disabled on target server (e.g., `admin` or `account` commands against `auth_mode: "none"`, `account password` against `oauth2-external`, or `collab` / `lock` / `note edit --merge crdt` against Mode 1 Local Embedded or a server with `realtime_collab == false` / `advisory_locks == false`). |
| **`8`** | `RATE_LIMITED` | `429` (`rate_limited`) | Exceeded server rate limit; `stderr` includes `Retry-After` seconds for backoff scripts. |
| **`9`** | `TRANSPORT_UNAVAILABLE` | `503` (`service_unavailable`), DNS/TLS/connect/timeout error, broken UDS | Server unreachable, starting up, or timed out; safe to retry with backoff. |
| **`130`** | `INTERRUPTED` | `SIGINT` (Ctrl-C) | Clean user interruption (e.g., stopping `vault watch`, `collab watch`, or `mcp serve --stdio`). |

---

## 4. Complete Command Surface

Every endpoint under `/v1/*` in [api/openapi.yaml](./api/openapi.yaml) and every tool in [api/mcp-contract.json](./api/mcp-contract.json) has a first-class, scriptable CLI command below.

> **Convention**: In the tables below, `[CAS]` indicates support for `--if-match <REV>`, `--if-not-exists`, `--on-conflict <fail|copy|overwrite>`, and (for file/note/attachment/entry mutations on locked resources) `--lock-id <LOCK_ID>` (`X-Rustidian-Lock-Id`) as applicable to that resource. Vault-relative `<path>` arguments always use forward slashes (e.g., `Projects/Roadmap.md`); the CLI automatically handles `%2F` percent-encoding for custom-method REST routes (`:outline`, `:properties`, `:collab`, etc.).

---

### 4.1 `server` (Alias: `profile`) — Connection Profiles, Discovery & Authentication

Manages connection profiles in `$XDG_CONFIG_HOME/rustidian/cli.toml`, server discovery, and OAuth 2.1 / PAT authentication.

| Command | Arguments & Key Flags | HTTP Endpoint | MCP Tool | Behavior & Output |
| :--- | :--- | :--- | :--- | :--- |
| `rustidian-cli server add <name> <url-or-path>` | `--vault <id>`, `--use` (make active), `--timeout <dur>` | *(local config)* | — | Adds a named profile (`https://...`, `http://127.0.0.1:...`, `unix:///...`, `local://<dir>`) to `cli.toml`. Validates URI syntax. |
| `rustidian-cli server list` | — | *(local config)* | — | Lists all profiles with active marker (`*`), server URL, auth method, and default vault. |
| `rustidian-cli server use <name>` | — | *(local config)* | — | Sets `active_profile = <name>` in `cli.toml`. |
| `rustidian-cli server show [name]` | — | *(local config)* | — | Displays full resolved configuration for `[name]` (or active profile) and credential storage backend (never prints token secrets). |
| `rustidian-cli server remove <name>` | `--yes` | *(local config)* | — | Deletes profile from `cli.toml` and clears its stored credentials from the keyring/encrypted store. |
| `rustidian-cli server health` | — | `GET /v1/health` | — | Checks liveness (`ok` / `degraded`), uptime, and timestamp. On `LocalClient`, reports local engine readiness (`status: "ok"`). |
| `rustidian-cli server capabilities` | — | `GET /v1/capabilities` | `server_capabilities` | Prints server version, `api_version`, `auth_mode`, `mcp_protocol_versions`, `features`, and byte/paging `limits`. |
| `rustidian-cli server login` | `--scopes <csv>`, `--no-browser`, `--manual`, `--token <pat>`, `--token-stdin`, `--resource <uri>` | `GET /.well-known/oauth-protected-resource`, `GET /.well-known/oauth-authorization-server`, `POST /oauth/register`, `GET /oauth/authorize`, `POST /oauth/token` | — | Authenticates the active/selected profile (see detailed flows below). |
| `rustidian-cli server logout` | `--all` | `POST /oauth/revoke` | — | Revokes stored refresh/access token with the server (best-effort RFC 7009) and deletes local credentials for the profile. |
| `rustidian-cli server whoami` | — | `GET /v1/me` | `account_me_get` | Prints current authenticated principal (`user_id`, `username`, `role`, effective vault grants, active token scopes). In `auth_mode: "none"`, prints synthetic local owner info. |

#### Detailed `server login` Flows

1. **Interactive OAuth 2.1 PKCE Loopback Flow** *(default when `auth_mode` is `oauth2-embedded` or `oauth2-external`)*:
   - Fetches `GET /v1/capabilities` → discovers RFC 9728 metadata (`/.well-known/oauth-protected-resource`) and RFC 8414 metadata (`/.well-known/oauth-authorization-server`).
   - Binds an ephemeral loopback listener on `http://127.0.0.1:0/callback` (RFC 8252).
   - Registers a public PKCE client via `POST /oauth/register` (`token_endpoint_auth_method: "none"`) or uses a configured CIMD URL, generates a 256-bit `code_verifier` + `S256` `code_challenge` + CSRF `state`, and sets RFC 8707 `resource` (`<base>/v1` by default, or `<base>/mcp` when requested).
   - Requests default scopes `vaults:read vaults:write notes:read notes:write notes:delete recovery:read recovery:write profile:read profile:write offline_access` (customizable via `--scopes`, e.g., adding `admin:users,admin:server`).
   - Opens the system browser to `/oauth/authorize`, waits for the loopback callback, exchanges the authorization code at `POST /oauth/token`, validates `state`, and saves tokens in the OS keyring.
2. **Headless / SSH Manual Browser Flow (`--no-browser` / `--manual`)**:
   - Prints the full PKCE authorization URL to `stderr`, prompts the user to open it on another device and paste either the redirected `http://127.0.0.1:.../?code=...&state=...` URL or the raw authorization code, then completes `POST /oauth/token`.
3. **Personal Access Token Flow (`--token-stdin` or `--token <pat>`)**:
   - Reads a `rstd_pat_...` token (preferably via stdin: `printf '%s' "$PAT" | rustidian-cli server login --token-stdin`), verifies it immediately with `GET /v1/me`, and stores it securely in the OS keyring / encrypted store for that profile.
4. **No-Auth Servers (`auth_mode == "none"`)**:
   - Reports `"Server runs with auth_mode=none; no login required."` on `stderr` and exits `0`.

```sh
rustidian-cli server add work https://notes.example.com --vault engineering --use
rustidian-cli server login --scopes "vaults:read,notes:read,notes:write,offline_access"
rustidian-cli server capabilities --json
```

---

### 4.2 `vault` — Vault Catalog, Indexing, Tree & Real-Time Event Stream

| Command | Arguments & Key Flags | HTTP Endpoint | MCP Tool | Behavior & Output |
| :--- | :--- | :--- | :--- | :--- |
| `rustidian-cli vault list` | — | `GET /v1/vaults` | `vault_list` | Lists accessible vaults (`id`, `name`, `permission`, and summary metadata). |
| `rustidian-cli vault create <name>` | `--id <slug>`, `--subdir <dir>`, `--no-create-if-missing`, `--default-permission <none\|read\|write\|admin>` | `POST /v1/vaults` | `vault_create` | Registers/creates a new vault (`owner`/`admin` required when auth enabled). |
| `rustidian-cli vault info [vault]` | *(alias: `get`)* | `GET /v1/vaults/{vault_id}` | `vault_get` | Prints vault metadata, permissions, and revision. |
| `rustidian-cli vault update [vault]` | `--name <str>`, `--pinned <bool>`, `--default-permission <perm>`, `[CAS]` | `PATCH /v1/vaults/{vault_id}` | `vault_update` | Updates vault metadata and default ACL. |
| `rustidian-cli vault delete <vault>` | `--delete-files`, `--yes` | `DELETE /v1/vaults/{vault_id}` | `vault_delete` | Unregisters vault (and deletes underlying folder only if `--delete-files` is explicitly passed; prompts unless `--yes`). |
| `rustidian-cli vault status` | — | `GET /v1/vaults/{vault_id}/status` | `vault_status` | Shows index state (`content_indexed`, note/attachment/folder counts, warnings, `vault_revision`, `busy_notes`). |
| `rustidian-cli vault reindex` | `--wait` | `POST /v1/vaults/{vault_id}/reindex` | `vault_reindex` | Triggers a full vault re-scan/re-index; `--wait` blocks until complete. |
| `rustidian-cli vault config` | — | `GET /v1/vaults/{vault_id}/config` | `vault_config` | Prints effective vault configuration merged from read-only `.obsidian/*.json` imports and vault overrides. |
| `rustidian-cli vault tree` | `--prefix <dir>`, `--include-timestamps` | `GET /v1/vaults/{vault_id}/tree` | `vault_tree` | Prints vault hierarchy as an indented ASCII/Unicode tree (`text`) or structured JSON tree (`json`). |
| `rustidian-cli vault watch` | `--since <event_id>`, `--event <type>` (repeatable), `--no-heartbeat` | `GET /v1/vaults/{vault_id}/events` | *(SSE / MCP subscriptions)* | Streams all 24 canonical real-time `ServerEvent` envelopes (including `collab.session_started`, `collab.session_ended`, `collab.presence_changed`, and `lock.changed`) until `SIGINT` (exit `130`). Defaults to `ndjson` when stdout is piped and human-readable timestamped lines on TTY. Automatically reconnects with `Last-Event-ID`; logs a stderr notice on `vault.resync_required`. |

```sh
rustidian-cli vault tree --prefix Projects --include-timestamps
rustidian-cli vault watch --format ndjson --since 1042 --event note.upserted --event note.deleted
```

---

### 4.3 `note` — Byte-Exact Note CRUD, Inspection & Surgical Frontmatter

| Command | Arguments & Key Flags | HTTP Endpoint | MCP Tool | Behavior & Output |
| :--- | :--- | :--- | :--- | :--- |
| `rustidian-cli note list` | `--prefix <dir>`, `--tag <tag>`, `--sort <path\|modified\|created\|size>`, `--limit <n>`, `--cursor <c>` | `GET /v1/vaults/{vault_id}/notes` | `note_list` | Lists notes with path, size, `paged` flag, tags, `modified_at`, and `revision`. |
| `rustidian-cli note create [path]` | `--folder <dir>`, `--content <str>`, `--file <local>`, `--stdin`, `--on-conflict <fail\|copy>`, `--auto-suffix`, `--print-revision` | `POST /v1/vaults/{vault_id}/notes` | `note_create` | Creates a new note atomically (default noclobber). If `<path>` is omitted, creates an untitled note in `--folder` (or vault root). |
| `rustidian-cli note read <path>` | `--offset <bytes>`, `--limit <bytes>`, `--raw` (alias for `--format raw`), `--metadata-only` | `GET /v1/vaults/{vault_id}/notes/{path}` | `note_read` | Reads note content. `--format raw` / `--raw` writes **exact UTF-8 bytes** to `stdout` (respecting `--offset`/`--limit` UTF-8 character-boundary paging for `>= 256 KiB` files). `--format json` returns `{ path, content, revision, sha256, bytes, total_bytes, offset, truncated, next_offset, ... }`. |
| `rustidian-cli note write <path> [source]` | `source`: `-` (stdin) or omitted with `--file <local>` / `--content <str>`; `--create-parents`, `--no-recovery`, `--print-revision`, `[CAS]` | `PUT /v1/vaults/{vault_id}/notes/{path}` | `note_write` | Writes exact UTF-8 bytes atomically. Supports `If-Match`, `If-None-Match: *`, `--lock-id`, and `--on-conflict fail\|copy\|overwrite`. On `412 revision_mismatch` with an active collaborative session, surfaces `active_collab_session` + `active_editors_count` hints on `stderr`. |
| `rustidian-cli note patch <path>` | `--edit <start>:<end>:<replacement>` *(repeatable UTF-8 byte-range surgical edits)* OR `--edits-json <file\|->` OR `--three-way <file\|->` with `--base-revision <rev>`; plus `--if-match <rev>`, `--lock-id <id>`, `--origin-hint <str>`, `--strict`, `--print-revision` | `PATCH /v1/vaults/{vault_id}/notes/{path}` (`patchNote`) | `note_patch` | Applies concurrent surgical byte-range edits or a CRDT three-way text merge anchored to `--base-revision`, seamlessly merging into any live collaborative CRDT room (preserving peer cursors and undo stacks) or committing atomically on disk when cold. Emits `NotePatchResponse` (`revision`, `sha256`, `merged_into_collab`, `applied_edits`). |
| `rustidian-cli note append <path> [source]` | `source`: `-` (stdin) or `--content <str>` / `--file <local>`; `--separator <str>` (default `\n`), `--no-separator`, `--create`, `--max-retries <n>` (default `3`), `--lock-id <id>`, `--print-revision` | `GET` + `PUT /v1/vaults/{vault_id}/notes/{path}` (`If-Match`) | `note_read` + `note_write` | Safe client-side read-modify-write loop: reads current exact bytes + `revision`, appends supplied UTF-8 bytes verbatim, and commits with `If-Match`. On `412 revision_mismatch`, automatically retries up to `--max-retries` before exiting `6`. |
| `rustidian-cli note edit <path>` | `--editor <cmd>`, `--create`, `--merge <cas\|crdt>` (default `cas` on Mode 1 Local Embedded; `crdt` uses `PATCH` three-way merge when `VaultCapabilities.realtime_collab == true`), `--on-conflict <fail\|copy\|overwrite>`, `--lock-id <id>`, `--origin-hint <str>` | `GET` + `PUT /v1/vaults/{vault_id}/notes/{path}` (`If-Match`) or `PATCH /v1/vaults/{vault_id}/notes/{path}` (`--merge crdt`) | `note_read` + `note_write` / `note_patch` | Opens note in `$VISUAL` / `$EDITOR` with full CAS or CRDT three-way merge protection and interactive conflict resolution (see §3.4). |
| `rustidian-cli note duplicate <path>` | `--to <target-path>` | `POST /v1/vaults/{vault_id}/notes/{path}:duplicate` | `note_duplicate` | Atomically duplicates note bytes to `<target-path>` (or auto-suffixed sibling path). |
| `rustidian-cli note import-html <path> <html-source>` | `<html-source>`: local `.html` file or `-` (stdin); `--source-url <url>`, `--include-source-frontmatter`, `[CAS]` | `POST /v1/vaults/{vault_id}/notes/{path}:import-html` | `note_import_html` | Converts HTML to Markdown via `rustidian-core`'s `htmd` pipeline and writes atomically to `<path>`. |
| `rustidian-cli note outline <path>` | — | `GET /v1/vaults/{vault_id}/notes/{path}:outline` | `note_outline` | Lists document headings (`level`, `text`, `slug`, `line`, `byte_offset`). |
| `rustidian-cli note blocks <path>` | `--fragment <heading-or-^block-id>` | `GET /v1/vaults/{vault_id}/notes/{path}:blocks` | `note_blocks` | Lists addressable heading/block anchors or resolves a specific `#Heading` / `^block-id` slice. |
| `rustidian-cli note links <path>` | — | `GET /v1/vaults/{vault_id}/notes/{path}:links` | `note_links` | Lists outgoing wikilinks and Markdown links with resolved target paths and unresolved flags. |
| `rustidian-cli note backlinks <path>` | — | `GET /v1/vaults/{vault_id}/notes/{path}:backlinks` | `note_backlinks` | Lists incoming backlinks with line numbers and match snippets. |
| `rustidian-cli note prop get <path> [key]` | — | `GET /v1/vaults/{vault_id}/notes/{path}:properties` | `note_properties_get` | Prints parsed YAML frontmatter properties (all keys, or a single `<key>`). |
| `rustidian-cli note prop set <path> <key> <value>` | `--type <auto\|string\|number\|bool\|list\|json>`, `[CAS]` | `PATCH /v1/vaults/{vault_id}/notes/{path}:properties/{key}` | `note_property_set` | Performs a **surgical** byte-span frontmatter edit preserving all other YAML keys, comments, and note body bytes. Refuses unsafe YAML (anchors/flow root/syntax error) with exit `2` (`422`). |
| `rustidian-cli note prop rm <path> <key>` | `[CAS]` | `DELETE /v1/vaults/{vault_id}/notes/{path}:properties/{key}` | `note_property_remove` | Surgically removes `<key>` from YAML frontmatter without reformatting surrounding bytes. |

```sh
# Byte-exact stdin write with CAS
rev=$(rustidian-cli note read Projects/Plan.md --json | jq -r '.revision')
cat updated.md | rustidian-cli note write Projects/Plan.md - --if-match "$rev"

# Surgical frontmatter edit
rustidian-cli note prop set Projects/Plan.md status active --if-match "$rev"

# Concurrent CRDT surgical patch (merges cleanly into active human sessions)
rustidian-cli note patch Projects/Plan.md \
  --base-revision "$rev" \
  --edit '120:125:ready' \
  --origin-hint "cli:release-bot"
```

---

### 4.4 `folder`, `entry` & `trash` — Tree Operations, Link-Aware Rename/Move & Reversible Trash

| Command | Arguments & Key Flags | HTTP Endpoint | MCP Tool | Behavior & Output |
| :--- | :--- | :--- | :--- | :--- |
| `rustidian-cli folder create <path>` | `--no-parents` | `POST /v1/vaults/{vault_id}/folders` | `folder_create` | Creates folder (and intermediate parents unless `--no-parents`). |
| `rustidian-cli folder copy <from> [target-parent]` | — | `POST /v1/vaults/{vault_id}/folders/copy` | `folder_copy` | Recursively copies a folder (validating symlink/traversal rules) into `<target-parent>` (or sibling if omitted). |
| `rustidian-cli entry rename <from> <to>` | `--update-links <auto\|yes\|no\|plan>` (default `auto`), `--if-match <rev>` | `POST /v1/vaults/{vault_id}/entries/rename` | `entry_rename` | Renames a note, attachment, or folder. `--update-links plan` (`plan_only`) performs a dry-run listing every note whose links would be rewritten without modifying disk. |
| `rustidian-cli entry move <source>... --to <target-folder>` | `--create-folder`, `--update-links <auto\|yes\|no\|plan>` | `POST /v1/vaults/{vault_id}/entries/move` | `entry_move` | Moves one or more entries into `<target-folder>`, optionally creating the folder and rewriting incoming links. |
| `rustidian-cli entry trash <path>...` | `--if-match <path=rev>` (repeatable), `--yes` | `POST /v1/vaults/{vault_id}/entries/trash` | `entry_trash` | Moves entries to OS Trash (`LocalClient`) or server vault trash (`RemoteClient`). Prints `trash_id` on stdout so callers can immediately undo via `trash restore`. |
| `rustidian-cli trash list` | `--limit <n>`, `--cursor <c>` | `GET /v1/vaults/{vault_id}/trash` | `trash_list` | Lists restorable trash receipts (`trash_id`, original paths, trashed timestamp, expiry). |
| `rustidian-cli trash restore <trash_id>` | `--target-path <path>`, `[CAS]` | `POST /v1/vaults/{vault_id}/trash/{trash_id}/restore` | `trash_restore` | Atomically restores trashed entries without clobbering existing files (fails exit `6` on collision unless `--target-path` resolves it). |

```sh
# Dry-run link impact before renaming
rustidian-cli entry rename Notes/Draft.md Projects/Final.md --update-links plan
rustidian-cli entry rename Notes/Draft.md Projects/Final.md --update-links yes

# Trash and undo
tid=$(rustidian-cli entry trash Notes/Old.md --yes --json | jq -r '.trash_id')
rustidian-cli trash restore "$tid"
```

---

### 4.5 `attachment` & `drawing` — Binary Assets & Excalidraw Drawings

| Command | Arguments & Key Flags | HTTP Endpoint | MCP Tool | Behavior & Output |
| :--- | :--- | :--- | :--- | :--- |
| `rustidian-cli attachment list` | `--prefix <dir>`, `--cursor <c>`, `--limit <n>` | `GET /v1/vaults/{vault_id}/attachments` | `attachment_list` | Lists binary attachments with path, MIME type, size, and revision. |
| `rustidian-cli attachment get <path>` | `-o <local-file>` (or stdout if omitted; refuses binary dump to TTY unless `--force`), `--range <start-end>` | `GET /v1/vaults/{vault_id}/attachments/{path}` | `attachment_read` | Streams exact attachment bytes (supports HTTP `Range` partial downloads). |
| `rustidian-cli attachment put <path> <local-file-or-stdin>` | `-` reads stdin; `--mime <type>`, `--create-parents`, `[CAS]` | `PUT /v1/vaults/{vault_id}/attachments/{path}` | `attachment_write` | Uploads exact binary bytes atomically at `<path>`. |
| `rustidian-cli attachment import <local-file-or-stdin>` | `--filename <name>` (required for stdin), `--for-note <note-path>`, `--folder <dir>`, `--mime <type>` | `POST /v1/vaults/{vault_id}/attachments` | `attachment_import` | Imports an attachment using the vault's configured `attachment_folder` resolution rules and returns the assigned vault path + Markdown/wiki embed syntax. |
| `rustidian-cli drawing create` | `--folder <dir>`, `--title <name>`, `--now <rfc3339>` | `POST /v1/vaults/{vault_id}/drawings` | `drawing_create` | Creates a new `.excalidraw.md` drawing note and prints its path and initial revision. |
| `rustidian-cli drawing read <path>` | `--scene-json` (extracts decoded Excalidraw scene JSON), `--raw` | `GET /v1/vaults/{vault_id}/notes/{path}` | `note_read` | Reads a `.excalidraw.md` drawing (either full Markdown bytes or decoded scene JSON with `--scene-json`). |
| `rustidian-cli drawing write <path> <source>` | `source`: `-` or `--file <local>`; `--scene-json` (wraps scene JSON into `.excalidraw.md`), `[CAS]` | `PUT /v1/vaults/{vault_id}/notes/{path}` | `note_write` | Atomically writes a `.excalidraw.md` drawing with full CAS support. |

---

### 4.6 `search` & `graph` — Fuzzy Finder, Full-Text Query, Dataview & Knowledge Graph

| Command | Arguments & Key Flags | HTTP Endpoint | MCP Tool | Behavior & Output |
| :--- | :--- | :--- | :--- | :--- |
| `rustidian-cli search files <query>` | `--kind <all\|notes\|folders\|links>` (default `all`), `--limit <n>` (default `50`) | `GET /v1/vaults/{vault_id}/search/files` | `search_files` | Fuzzy file/folder/link search backed by `rustidian-core`'s `nucleo-matcher`. |
| `rustidian-cli search query <expr>` | `--limit <n>`, `--cursor <c>`, `--no-previews` | `POST /v1/vaults/{vault_id}/search/query` | `search_query` | Executes Rustidian's full search grammar (`tag:`, `path:`, `file:`, `line:`, `section:`, `task:`, `[prop:val]`, `/regex/`, boolean `OR`/`-` negation) with line match previews. |
| `rustidian-cli search dataview [expr]` | `--file <query-file-or-stdin>`, `--source-path <note-path>`, `--today <YYYY-MM-DD>` | `POST /v1/vaults/{vault_id}/dataview/evaluate` | `dataview_evaluate` | Evaluates a Dataview `TABLE` query (`FROM`, `WHERE`, `SORT`, `LIMIT`, `FLATTEN`). Renders an aligned Unicode/ASCII table in `text` mode or columns + rows JSON in `--json` mode. |
| `rustidian-cli search resolve-link <from> <target>` | `--from <note-path>` (optional alternative to positional `<from>`) | `POST /v1/vaults/{vault_id}/links/resolve` | `link_resolve` | Resolves a wikilink or Markdown target using Rustidian's shortest-path / alias / heading resolution rules. |
| `rustidian-cli graph global` | `--filter <expr>`, `--author <name>` *(repeatable)*, `--type <note_type>` *(repeatable)*, `--folder <dir>` *(repeatable)*, `--show-authors`, `--tags`, `--attachments`, `--existing-only`, `--orphans` / `--no-orphans` (default `true`), `--group <QUERY=RRGGBBAA>` *(repeatable)* | `POST /v1/vaults/{vault_id}/graph` | `graph_global` | Computes the global knowledge graph matching `graph::Options` (`nodes`, `edges`, `timestamps`, `groups`). In `text` mode prints node/edge summary; `--json` emits full `GraphDto`. |
| `rustidian-cli graph local <path>` | `--depth <1..5>` (default `1`), `--incoming` / `--no-incoming` (default `true`), `--outgoing` / `--no-outgoing` (default `true`), `--neighbor-links` (default `false`), plus all `graph global` filter/focus/group flags | `POST /v1/vaults/{vault_id}/graph/local` | `graph_local` | Computes the N-hop local neighborhood graph centered on `<path>`. |
| `rustidian-cli graph facets` | — | `GET /v1/vaults/{vault_id}/graph/facets` | `graph_facets` | Lists available graph focus facets (distinct `authors`, `note_types`, `folders`, and counts). |

```sh
rustidian-cli search query 'tag:#project -path:Archive "atomic save"'
rustidian-cli search dataview 'TABLE status, priority FROM #project WHERE status != "done" SORT priority DESC'
rustidian-cli graph local Projects/Roadmap.md --depth 2 --neighbor-links --group 'tag:#blocked=e05252ff' --json
```

---

### 4.7 `daily`, `periodic`, `unique`, `random`, `template` & `home` — Note Aids

| Command | Arguments & Key Flags | HTTP Endpoint | MCP Tool | Behavior & Output |
| :--- | :--- | :--- | :--- | :--- |
| `rustidian-cli daily open` | `--date <YYYY-MM-DD>`, `--now <rfc3339>`, `--read` (print note content to stdout), `--path-only`, `--no-create` | `POST /v1/vaults/{vault_id}/daily` | `daily_note_open_or_create` | Opens or creates the daily note for today (or `--date`) using vault/Obsidian daily-notes config and template expansion. Prints resolved path + `created` status (or raw content with `--read`). |
| `rustidian-cli periodic <weekly\|monthly\|quarterly\|yearly>` | `--date <YYYY-MM-DD>`, `--now <rfc3339>`, `--read`, `--path-only`, `--no-create` | `POST /v1/vaults/{vault_id}/periodic/{periodicity}` | `periodic_note_open_or_create` | Opens or creates the periodic note for the target period. |
| `rustidian-cli unique create` | `--title <str>`, `--link-only` (`mode: "wikilink"`), `--now <rfc3339>`, `--read` | `POST /v1/vaults/{vault_id}/unique` | `unique_note_create` | Creates a timestamped unique (Zettelkasten) note, or with `--link-only` returns only the generated `[[...]]` wikilink without creating a file. |
| `rustidian-cli random` | `--exclude <path>`, `--read` | `GET /v1/vaults/{vault_id}/random` | `random_note_pick` | Picks a random note path from the vault (with optional `--read` to output its content). |
| `rustidian-cli template list` | — | `GET /v1/vaults/{vault_id}/templates` | `template_list` | Lists template notes discovered in the vault's configured templates folder. |
| `rustidian-cli template render [template-path]` | `--title <str>`, `--date <YYYY-MM-DD>` / `--now <rfc3339>`, `--raw-template <snippet>` (or `--raw-template -` for stdin) | `POST /v1/vaults/{vault_id}/templates/render` | `template_render` | Expands Rustidian template tokens (`{{title}}`, `{{date}}`, `{{time}}`, custom format strings) and writes rendered Markdown to stdout. |
| `rustidian-cli home get` | — | `GET /v1/profile/home-note` | `home_note_get` | Prints the configured home note (`vault_id` and `path`). |
| `rustidian-cli home set <path>` | `--vault-id <id>` (defaults to active vault), `--clear`, `[CAS]` | `PUT /v1/profile/home-note` | `home_note_set` | Sets (or clears with `--clear`) the user's synced home note target. |

---

### 4.8 `recovery` — File Recovery History, Diffs & Non-Destructive Restore

| Command | Arguments & Key Flags | HTTP Endpoint | MCP Tool | Behavior & Output |
| :--- | :--- | :--- | :--- | :--- |
| `rustidian-cli recovery files` | `--prefix <dir>`, `--limit <n>`, `--cursor <c>` | `GET /v1/vaults/{vault_id}/recovery/files` | `recovery_files_list` | Lists vault paths that have stored File Recovery snapshots (including deleted notes). |
| `rustidian-cli recovery versions <path>` | `--limit <n>`, `--cursor <c>` | `GET /v1/vaults/{vault_id}/recovery/files/{path}/versions` | `recovery_versions_list` | Lists snapshots for `<path>` (`version_id`, timestamp, byte size, sha256). |
| `rustidian-cli recovery show <path> <version_id>` | `--raw` | `GET /v1/vaults/{vault_id}/recovery/files/{path}/versions/{version_id}` | `recovery_version_read` | Outputs the exact saved text of `<version_id>`. |
| `rustidian-cli recovery diff <path> <version_id>` | `--against <current\|version_id>` (default `current`) | `GET /v1/vaults/{vault_id}/recovery/files/{path}/versions/{version_id}/diff` | `recovery_version_diff` | Prints histogram unified diff between `<version_id>` and the current file (or another `version_id`). |
| `rustidian-cli recovery restore <path> <version_id>` | `--target-path <path>`, `[CAS]` | `POST /v1/vaults/{vault_id}/recovery/files/{path}/versions/{version_id}/restore` | `recovery_version_restore` | Atomically restores `<version_id>` to `<path>` (or `<target-path>`), capturing the displaced live file into File Recovery first. |
| `rustidian-cli recovery clear` | `--yes` | `DELETE /v1/vaults/{vault_id}/recovery` | `recovery_clear` | Clears File Recovery history (requires vault `admin` permission when auth is enabled; prompts unless `--yes`). |

---

### 4.9 `bookmark`, `explorer-order`, `workspace`, `table-layouts` & `vault-settings` — Vault Metadata

| Command | Arguments & Key Flags | HTTP Endpoint | MCP Tool | Behavior & Output |
| :--- | :--- | :--- | :--- | :--- |
| `rustidian-cli bookmark list` | — | `GET /v1/vaults/{vault_id}/bookmarks` | `bookmarks_get` | Lists vault bookmarks with 0-based `index`, `path`, and optional `title`. |
| `rustidian-cli bookmark add <path>` | `--title <str>`, `--index <n>`, `[CAS]` | `POST /v1/vaults/{vault_id}/bookmarks` | `bookmark_add` | Appends or inserts a bookmark. |
| `rustidian-cli bookmark update <index>` | `--path <path>`, `--title <str>`, `--move-to <new-index>`, `[CAS]` | `PATCH /v1/vaults/{vault_id}/bookmarks/{index}` | `bookmark_update` | Updates bookmark path, title, or position. |
| `rustidian-cli bookmark rm <index>` | `[CAS]` | `DELETE /v1/vaults/{vault_id}/bookmarks/{index}` | `bookmark_remove` | Removes bookmark at `<index>`. |
| `rustidian-cli bookmark reorder` | `--file <json-file-or-stdin>` or `--indices <csv>` (e.g., `2,0,1`), `[CAS]` | `PUT /v1/vaults/{vault_id}/bookmarks` | `bookmarks_reorder` | Replaces or reorders the bookmark list atomically. |
| `rustidian-cli explorer-order get` | — | `GET /v1/vaults/{vault_id}/explorer-order` | `explorer_order_get` | Prints custom folder/file ordering map. |
| `rustidian-cli explorer-order set <json-file-or-stdin>` | `--merge`, `[CAS]` | `PUT /v1/vaults/{vault_id}/explorer-order` | `explorer_order_set` | Replaces (or merges with `--merge`) custom file explorer ordering. |
| `rustidian-cli workspace list` | — | `GET /v1/vaults/{vault_id}/workspaces` | `workspace_list` | Lists saved named workspace layouts and active workspace marker. |
| `rustidian-cli workspace show <name>` | — | `GET /v1/vaults/{vault_id}/workspaces/{name}` | `workspace_get` | Prints workspace layout details (`tabs`, `active`, sidebars, widths). |
| `rustidian-cli workspace save <name> <json-file-or-stdin>` | `--activate`, `[CAS]` | `PUT /v1/vaults/{vault_id}/workspaces/{name}` (or `POST /v1/vaults/{vault_id}/workspaces` with `--if-not-exists`) | `workspace_save` | Saves or updates a named workspace layout. |
| `rustidian-cli workspace rm <name>` | `[CAS]` | `DELETE /v1/vaults/{vault_id}/workspaces/{name}` | `workspace_delete` | Deletes a saved workspace layout. |
| `rustidian-cli workspace activate <name>` | `[CAS]` | `POST /v1/vaults/{vault_id}/workspaces/{name}/activate` | `workspace_activate` | Marks `<name>` as the active vault workspace. |
| `rustidian-cli table-layouts get` | — | `GET /v1/vaults/{vault_id}/table-layouts` | `table_layouts_get` | Prints saved Markdown table column widths. |
| `rustidian-cli table-layouts set <json-file-or-stdin>` | `--merge`, `[CAS]` | `PUT /v1/vaults/{vault_id}/table-layouts` | `table_layouts_set` | Updates saved table column layouts. |
| `rustidian-cli vault-settings get` | — | `GET /v1/vaults/{vault_id}/settings` | `vault_settings_get` | Prints mutable per-vault settings (`always_update_links`, `attachment_folder`, `note_aids`, `recovery_config`, `collab`). |
| `rustidian-cli vault-settings set` | `--always-update-links <bool>`, `--attachment-folder <dir>`, `--collab-enabled <bool>`, `--collab-max-editors <2..128>`, `--collab-flush-ms <250..10000>`, `--collab-agent-presence <bool>`, `--collab-excalidraw-crdt <bool>`, `--patch-json <file-or-stdin>`, `[CAS]` | `PATCH /v1/vaults/{vault_id}/settings` | `vault_settings_update` | Patches mutable per-vault settings including `collab.*` real-time collaboration controls (requires vault `admin` when auth is enabled). |

---

### 4.10 `prefs` & `uri` — Synced User Profile & App URI Resolution

| Command | Arguments & Key Flags | HTTP Endpoint | MCP Tool | Behavior & Output |
| :--- | :--- | :--- | :--- | :--- |
| `rustidian-cli prefs get` | — | `GET /v1/profile/preferences` | `profile_preferences_get` | Prints synced user preferences (`palette`, `appearance`, `fonts`, `font_size`, `math_percent`, `autosave`, `editor`, `ribbon_shortcuts`). |
| `rustidian-cli prefs set` | `--palette <name>`, `--appearance <system\|light\|dark>`, `--font-size <pt>`, `--math-percent <n>`, `--autosave <bool>`, `--patch-json <file-or-stdin>`, `[CAS]` | `PATCH /v1/profile/preferences` | `profile_preferences_update` | Patches synced user preferences. |
| `rustidian-cli prefs theme-css get` | `--raw` | `GET /v1/profile/theme-css` | `theme_css_get` | Prints custom CSS snippet (exact CSS bytes with `--raw`). |
| `rustidian-cli prefs theme-css set <css-file-or-stdin>` | `--clear`, `[CAS]` | `PUT /v1/profile/theme-css` | `theme_css_set` | Uploads custom user CSS (or clears it with `--clear`). |
| `rustidian-cli prefs hotkeys get` | — | `GET /v1/profile/hotkeys` | `hotkeys_get` | Prints custom hotkey bindings. |
| `rustidian-cli prefs hotkeys set <json-file-or-stdin>` | `--merge`, `[CAS]` | `PUT /v1/profile/hotkeys` | `hotkeys_set` | Updates custom hotkey bindings. |
| `rustidian-cli prefs frecency list` | `--vault <id>`, `--limit <n>` | `GET /v1/profile/frecency` | `frecency_get` | Lists Quick Open frecency entries. |
| `rustidian-cli prefs frecency record <path>` | `--opened-at <unix-s>` | `POST /v1/profile/frecency` | `frecency_record` | Records a note open event in synced frecency history. |
| `rustidian-cli prefs drawing-library get` | `--raw` | `GET /v1/profile/drawing-library` | `drawing_library_get` | Outputs synced `.excalidrawlib` JSON. |
| `rustidian-cli prefs drawing-library set <file-or-stdin>` | `--merge`, `[CAS]` | `PUT /v1/profile/drawing-library` | `drawing_library_set` | Replaces or merges synced Excalidraw library items (up to 32 MiB server limit). |
| `rustidian-cli uri resolve <uri>` | `--current-vault <id>` | `POST /v1/uri/resolve` | `uri_resolve` | Resolves an `obsidian://` or `rustidian://` deep link into `{ scheme, action, resolved_kind, vault_id, path, fragment, resource_uri }`. |

---

### 4.11 `collab` & `lock` — Real-Time Collaborative Editing, Presence & Advisory Locks

> **Capability Gating**: When targeting Mode 1 Local Embedded (`VaultCapabilities.realtime_collab == false` and `advisory_locks == false`) or a server with collaborative features disabled, `collab` and `lock` subcommands exit cleanly with code **`7`** (`capability_unsupported`). All mutating `collab` and `lock` commands enforce server RBAC, vault ACLs, OAuth scopes, and advisory lock ownership (`423 locked` → exit `6`, `409 collab_limit_reached` → exit `6`).

| Command | Arguments & Key Flags | HTTP Endpoint | MCP Tool | Behavior & Output |
| :--- | :--- | :--- | :--- | :--- |
| `rustidian-cli collab sessions` | — | `GET /v1/vaults/{vault_id}/collab/sessions` (`listCollabSessions`) | `collab_sessions_list` | Lists active collaborative CRDT rooms in the vault (`doc_id`, `path`, `doc_kind`, `editors_count`, `observers_count`, `dirty_unflushed`, participants, timestamps), sanitized to note paths visible to the caller. |
| `rustidian-cli collab status <path>` | — | `GET /v1/vaults/{vault_id}/notes/{path}:collab` (`getNoteCollabStatus`) | `collab_note_status` | Prints collaborative room status for `<path>` (`active`, `doc_id`, `doc_kind`, `compaction_epoch`, `revision`, `editors_count`, `observers_count`, `dirty_unflushed`, `participants`, and any `active_lock`). |
| `rustidian-cli collab sync <path>` | `--state-vector <b64>` *(empty string for initial pull)*, `--compaction-epoch <n>`, `--updates <b64\|file\|->` *(repeatable or stdin/file containing base64 update frames)*, `--client-seq <n>`, `--flush`, `--lock-id <id>` | `POST /v1/vaults/{vault_id}/notes/{path}:collab/sync` (`syncNoteCollab`) | `collab_note_sync` | Exchanges CRDT state vectors and pushes offline delta frames over HTTP as a WebSocket fallback. Pull-only sync requires `notes:read` + vault `read`; pushing `--updates` additionally enforces `notes:write` + vault `write` and `max_collab_update_bytes`. Prints `{ doc_id, compaction_epoch, state_vector_b64, missing_update_b64, reset_required, acked_client_seq, revision, active_editors_count }`. |
| `rustidian-cli collab flush <path>` | `--capture-recovery` | `POST /v1/vaults/{vault_id}/notes/{path}:collab/flush` (`flushNoteCollab`) | `collab_note_flush` | Immediately materializes an active room's converged CRDT bytes atomically to the ordinary Markdown/Excalidraw file on disk; `--capture-recovery` additionally records a File Recovery snapshot. Prints `{ path, revision, sha256, bytes, flushed, recovery_version_id }`. |
| `rustidian-cli collab watch [path]` | `--event <type>` *(repeatable: `doc_update`, `awareness_state`, `doc_relocated`, `doc_closed`, `permission_changed`)* | `GET /v1/vaults/{vault_id}/collab/ws` (`connectCollabWs`) | N/A (`DIFF-HM-15` — long-lived WS stream) | Connects to `GET /v1/vaults/{vault_id}/collab/ws` (`Sec-WebSocket-Protocol: rustidian.collab.v1`) in read-only observer mode (subscribing to `[path]` or observing active vault rooms) and streams live `doc_update`, `awareness_state`, `doc_relocated`, `doc_closed`, and `permission_changed` frames as `ndjson` (default when piped) or human-readable timestamped lines (default on TTY). Auto-reconnects with backoff; exits `130` on `SIGINT`. |
| `rustidian-cli collab presence get` | `--path <path>` | `GET /v1/vaults/{vault_id}/presence` (`getVaultPresence`) | `presence_get` | Lists active ephemeral collaborator and AI/MCP/CLI agent presence entries in the vault (optionally filtered to `--path`). |
| `rustidian-cli collab presence set` | `--path <path>` *(or `--clear` to clear active path)*, `--mode <reading\|editing\|drawing\|live\|source>`, `--cursor <byte>`, `--section <str>`, `--activity <str>`, `--ttl <secs>` *(5..120, default 30)* | `PUT /v1/vaults/{vault_id}/presence` (`setVaultPresence`) | `presence_set` | Publishes or refreshes an ephemeral CLI/automation presence heartbeat (`client_kind: "cli"`) with optional mode, byte cursor/section hint, and TTL (visibility obeys vault `collab.show_agent_presence`). |
| `rustidian-cli lock list` | `--prefix <dir>` | `GET /v1/vaults/{vault_id}/locks` (`listVaultLocks`) | `locks_list` | Lists active renewable advisory lease locks in the vault (`lock_id`, `path`, `owner_display_name`, `client_kind`, `reason`, `acquired_at`, `expires_at`), optionally filtered by `--prefix`. |
| `rustidian-cli lock acquire <path>` | `--ttl <secs>` *(15..600, default 120)*, `--reason <text>`, `--lock-id <id>` *(renew existing owned lease)*, `--force` *(break another user's lock; requires vault `admin` or server `owner`/`admin`)* | `POST /v1/vaults/{vault_id}/locks/{path}` (`acquireEntryLock`) | `lock_acquire` | Acquires or renews a renewable advisory lease lock on a binary attachment, non-CRDT Excalidraw scene, or note. Fails with exit `6` (`423 locked`, printing current owner and expiry on `stderr`) if held by another user without `--force`. |
| `rustidian-cli lock release <path>` | `--lock-id <id>`, `--force` *(break another user's lock; audited as `lock.force_released`)*, `--yes` | `DELETE /v1/vaults/{vault_id}/locks/{path}` (`releaseEntryLock`) | `lock_release` | Releases an active advisory lease lock on `<path>`. Breaking another user's lease requires `--force` plus vault `admin` or server `owner`/`admin` permission. |

```sh
# Inspect live rooms and flush a note with a File Recovery checkpoint
rustidian-cli collab sessions
rustidian-cli collab status Projects/Roadmap.md
rustidian-cli collab flush Projects/Roadmap.md --capture-recovery

# Acquire an advisory lease lock, upload a binary PDF safely, and release the lock
lock_id=$(rustidian-cli lock acquire Assets/Architecture.pdf --ttl 180 --reason "Updating diagram" --json | jq -r '.lock_id')
rustidian-cli attachment put Assets/Architecture.pdf ./Architecture-v2.pdf --lock-id "$lock_id"
rustidian-cli lock release Assets/Architecture.pdf --lock-id "$lock_id"
```

---

### 4.12 `account` — Self-Service User Account, Sessions, PATs & OAuth Consents

> **Auth Gating**: When targeting a `LocalClient` or a server with `auth_mode == "none"`, `account password`, `account sessions`, `account tokens`, and `account consents` return exit code **`7`** (`auth_disabled`) with a clear diagnostic message on `stderr`. `account password` also returns exit code **`7`** (`capability_unsupported`) under `oauth2-external`.

| Command | Arguments & Key Flags | HTTP Endpoint | MCP Tool | Behavior & Output |
| :--- | :--- | :--- | :--- | :--- |
| `rustidian-cli account me` | — | `GET /v1/me` | `account_me_get` | Prints current user profile, `ServerRole`, and per-vault effective grants. |
| `rustidian-cli account update` | `--display-name <str>`, `--email <addr>` | `PATCH /v1/me` | `account_me_update` | Updates current user's display name and/or email. |
| `rustidian-cli account password` | `--keep-sessions` (prompts securely with echo disabled on TTY for current & new password; never accepts plaintext passwords as positional args; supports `--password-fd` for automation) | `POST /v1/me/password` | N/A (`DIFF-HM-03` — security boundary; HTTP/CLI/GUI only) | Changes password in `oauth2-embedded` mode (revokes other sessions by default). |
| `rustidian-cli account sessions list` | — | `GET /v1/me/sessions` | `account_sessions_list` | Lists active browser and OAuth sessions with client, last-seen time, and current marker. |
| `rustidian-cli account sessions revoke <session_id>` | — | `DELETE /v1/me/sessions/{session_id}` | `account_session_revoke` | Revokes the specified session. |
| `rustidian-cli account tokens list` | — | `GET /v1/me/tokens` | `account_tokens_list` | Lists Personal Access Tokens (ID, name, public prefix, scopes, vault allowlist, expiry, last used — never secrets). |
| `rustidian-cli account tokens create <name>` | `--scopes <csv>` *(required)*, `--vaults <csv>` (optional vault allowlist), `--expires-in-days <n>` | `POST /v1/me/tokens` | `account_token_create` | Creates a scoped PAT (`rstd_pat_...`) and prints the one-time plaintext secret once to `stdout` (with a one-time reminder on `stderr`). |
| `rustidian-cli account tokens revoke <token_id>` | `--yes` | `DELETE /v1/me/tokens/{token_id}` | `account_token_revoke` | Immediately revokes a PAT. |
| `rustidian-cli account consents list` | — | `GET /v1/me/oauth-consents` | `account_oauth_consents_list` | Lists authorized OAuth 2.1 clients (e.g., Claude, ChatGPT, desktop/mobile apps) and granted scopes. |
| `rustidian-cli account consents revoke <client_id>` | `--yes` | `DELETE /v1/me/oauth-consents/{client_id}` | `account_oauth_consent_revoke` | Revokes OAuth consent and all associated refresh/access tokens for `<client_id>`. |

```sh
# Mint a read-only CI PAT scoped to one vault
rustidian-cli account tokens create ci-docs-check \
  --scopes "vaults:read,notes:read" \
  --vaults "engineering" \
  --expires-in-days 90
```

---

### 4.13 `admin` — Server Administration (Users, Vault Grants, Invites, OAuth Clients, Active Collab Sessions & Audit Log)

> **Auth & Role Gating**: All `admin` subcommands require `auth_mode != "none"` (otherwise clean exit code **`7`** `auth_disabled`), `ServerRole` in `["owner", "admin"]`, and the matching OAuth scope (`admin:users` or `admin:server`; otherwise clean exit code **`4`** `forbidden` / `insufficient_scope`).

| Command | Arguments & Key Flags | HTTP Endpoint | MCP Tool | Scope |
| :--- | :--- | :--- | :--- | :--- |
| `rustidian-cli admin users list` | `--role <owner\|admin\|member\|viewer>`, `--disabled <bool>`, `--query <substr>`, `--limit <n>`, `--cursor <c>` | `GET /v1/admin/users` | `admin_users_list` | `admin:users` |
| `rustidian-cli admin users create <username>` | `--role <role>` *(required)*, `--display-name <str>`, `--email <addr>`, `--password-stdin`, `--external-subject <sub>` | `POST /v1/admin/users` | `admin_user_create` | `admin:users` |
| `rustidian-cli admin users get <user_id>` | — | `GET /v1/admin/users/{user_id}` | `admin_user_get` | `admin:users` |
| `rustidian-cli admin users update <user_id>` | `--display-name <str>`, `--email <addr>`, `--role <role>`, `--disabled <bool>` | `PATCH /v1/admin/users/{user_id}` | `admin_user_update` | `admin:users` |
| `rustidian-cli admin users suspend <user_id>` | `--yes` | `PATCH /v1/admin/users/{user_id}` (`{ "disabled": true }`) | `admin_user_update` | `admin:users` |
| `rustidian-cli admin users reactivate <user_id>` | — | `PATCH /v1/admin/users/{user_id}` (`{ "disabled": false }`) | `admin_user_update` | `admin:users` |
| `rustidian-cli admin users delete <user_id>` | `--yes` | `DELETE /v1/admin/users/{user_id}` | `admin_user_delete` | `admin:users` |
| `rustidian-cli admin users reset-password <user_id>` | `--password-stdin` (or generates temporary password/reset token), `--keep-sessions` | `POST /v1/admin/users/{user_id}/reset-password` | `admin_user_reset_password` | `admin:users` |
| `rustidian-cli admin users revoke-sessions <user_id>` | `--include-oauth-tokens`, `--yes` | `DELETE /v1/admin/users/{user_id}/sessions` | `admin_user_revoke_sessions` | `admin:users` |
| `rustidian-cli admin grants list <user_id>` | — | `GET /v1/admin/users/{user_id}/vault-grants` | `admin_vault_grants_list` | `admin:users` |
| `rustidian-cli admin grants set <user_id> <vault_id> <none\|read\|write\|admin>` | — | `PUT /v1/admin/users/{user_id}/vault-grants/{vault_id}` | `admin_vault_grant_set` | `admin:users` |
| `rustidian-cli admin grants rm <user_id> <vault_id>` | — | `DELETE /v1/admin/users/{user_id}/vault-grants/{vault_id}` | `admin_vault_grant_remove` | `admin:users` |
| `rustidian-cli admin invites list` | `--status <pending\|accepted\|expired\|revoked>`, `--cursor <c>`, `--limit <n>` | `GET /v1/admin/invites` | `admin_invites_list` | `admin:users` |
| `rustidian-cli admin invites create` | `--role <role>` *(required)*, `--email <addr>`, `--grant <vault_id=perm>` *(repeatable)*, `--expires-in-hours <n>` (default `72`) | `POST /v1/admin/invites` | `admin_invite_create` | `admin:users` |
| `rustidian-cli admin invites revoke <invite_id>` | `--yes` | `DELETE /v1/admin/invites/{invite_id}` | `admin_invite_revoke` | `admin:users` |
| `rustidian-cli admin clients list` | `--limit <n>`, `--cursor <c>` | `GET /v1/admin/oauth-clients` | `admin_oauth_clients_list` | `admin:server` |
| `rustidian-cli admin clients revoke <client_id>` | `--yes` | `DELETE /v1/admin/oauth-clients/{client_id}` | `admin_oauth_client_revoke` | `admin:server` |
| `rustidian-cli admin collab list` | `--vault <id>`, `--user <id>`, `--cursor <c>`, `--limit <n>` | `GET /v1/admin/collab/sessions` (`adminListCollabSessions`) | `admin_collab_sessions_list` | `admin:server` |
| `rustidian-cli admin collab disconnect <session_id>` | `--yes` | `DELETE /v1/admin/collab/sessions/{session_id}` (`adminDisconnectCollabSession`) | `admin_collab_session_disconnect` | `admin:server` |
| `rustidian-cli admin audit list` | `--actor-id <user_id>`, `--action <event>`, `--vault <vault_id>`, `--since <rfc3339>`, `--until <rfc3339>`, `--cursor <c>`, `--limit <n>` | `GET /v1/admin/audit-log` | `admin_audit_log_list` | `admin:server` |

---

### 4.14 `mcp` & `completions` — MCP `stdio` Bridge, Inspection & Shell Completions

| Command | Arguments & Key Flags | Transport / Endpoint | Behavior & Output |
| :--- | :--- | :--- | :--- |
| `rustidian-cli mcp serve --stdio` | `--read-only` (restricts exposed tools to `readOnlyHint: true`), `--vault <id>` (optional scope pin), `--protocol-version <2025-11-25\|2025-06-18\|2025-03-26>` | Local `LocalClient` OR Remote `POST`/`GET`/`DELETE /mcp` | Exposes newline-delimited JSON-RPC 2.0 MCP server over `stdin`/`stdout`. **Strict framing**: `stdout` carries exclusively JSON-RPC frames; all logs go to `stderr`. When pointing at a remote `rustidian-server`, manages `Mcp-Session-Id`, `MCP-Protocol-Version`, `GET /mcp` SSE notifications (`Last-Event-ID`), and transparent OAuth 2.1 token refresh / `RUSTIDIAN_TOKEN` forwarding. On `stdin` EOF, sends `DELETE /mcp` (remote) and exits `0`. |
| `rustidian-cli mcp tools` | `--domain <name>`, `--schemas` | MCP `tools/list` | Lists live MCP tools visible to the current principal (respecting dynamic tool visibility: `admin_*` hidden unless authenticated admin, `account_*` hidden when `auth_mode == "none"`). |
| `rustidian-cli mcp resources` | `--templates` | MCP `resources/list` + `resources/templates/list` | Lists static `rustidian://...` resources and URI templates exposed by the active server. |
| `rustidian-cli completions <bash\|zsh\|fish\|powershell>` | — | *(local)* | Prints shell completion script to `stdout` generated via `clap_complete`. |

---

## 5. Ergonomics, Scripting Recipes & Verification Plan

### 5.1 End-to-End Shell Recipes

#### 1. Zero-Change Local vs Daemon vs Remote Portability
The exact same workflow runs unchanged across all three backends—only `--local` / `--server` / `--profile` changes:

```sh
# Mode 1: Local Embedded (zero daemon, zero sockets, zero auth)
rustidian-cli --local ./demo-vault note list --tag project
rustidian-cli --local ./demo-vault search dataview 'TABLE status FROM #project'

# Mode 2: Local Daemon (shared watcher & index with desktop GUI)
rustidian-cli --server unix:///run/user/1000/rustidian/server.sock --vault demo note list --tag project

# Mode 3: Remote HTTPS Server (OAuth 2.1 profile)
rustidian-cli --profile work --vault engineering note list --tag project
```

#### 2. Byte-Exact Markdown Piping & CAS Update Script
```sh
set -euo pipefail

# Capture note revision and exact bytes separately
meta=$(rustidian-cli note read Projects/Release.md --json)
rev=$(printf '%s' "$meta" | jq -r '.revision')

# Transform exact bytes and commit safely with If-Match (fails exit 6 on concurrent edit)
rustidian-cli note read Projects/Release.md --raw \
  | sed 's/status: draft/status: ready/' \
  | rustidian-cli note write Projects/Release.md - --if-match "$rev" --on-conflict fail
```

#### 3. JSON + `jq` Automation (Backlinks Audit & Surgical Tagging)
```sh
# Find orphan notes in a folder and tag them surgically without touching note bodies
rustidian-cli graph global --folder Inbox --orphans --json \
  | jq -r '.nodes[] | select(.degree == 0) | .path' \
  | while IFS= read -r path; do
      rev=$(rustidian-cli note read "$path" --metadata-only --json | jq -r '.revision')
      rustidian-cli note prop set "$path" needs_triage true --type bool --if-match "$rev"
    done
```

#### 4. Headless CI / Automation with a Scoped PAT
```sh
export RUSTIDIAN_SERVER="https://notes.example.com"
export RUSTIDIAN_VAULT="engineering"
export RUSTIDIAN_TOKEN="${CI_RUSTIDIAN_PAT}"   # Scoped to vaults:read, notes:read

# Verify zero broken wikilinks across all notes in Docs/
rustidian-cli note list --prefix Docs/ --json \
  | jq -r '.items[].path' \
  | xargs -I{} rustidian-cli note links "{}" --json \
  | jq -e 'all(.links[]; .resolved == true)'
```

#### 5. Real-Time Event Pipeline (`vault watch`)
```sh
# Stream remote or local vault edits as NDJSON and trigger a downstream hook
rustidian-cli --profile work vault watch --format ndjson --event note.upserted \
  | jq -r --unbuffered '.payload | "\(.path)\t\(.revision)"'
```

#### 6. Claude Desktop / Local MCP Host Configuration (`mcp serve --stdio`)
Bridge a local `stdio`-only MCP host directly to a remote OAuth/PAT-protected `rustidian-server` (or a local daemon/folder):

```json
{
  "mcpServers": {
    "rustidian-work": {
      "command": "rustidian-cli",
      "args": ["mcp", "serve", "--stdio", "--profile", "work"],
      "env": {
        "RUSTIDIAN_TOKEN": "${RUSTIDIAN_WORK_PAT}"
      }
    },
    "rustidian-local": {
      "command": "rustidian-cli",
      "args": ["mcp", "serve", "--stdio", "--local", "/path/to/vault"]
    }
  }
}
```

#### 7. Concurrent Multiuser Editing (`note patch`, `note edit --merge crdt` & `collab watch` NDJSON Pipeline)
Edit a note while human collaborators are actively typing in desktop/Android windows—zero clobbered keystrokes, live presence visibility, and NDJSON observation:

```sh
set -euo pipefail

# 1. Check live editors and publish brief CLI presence
rustidian-cli --profile work collab status Projects/Roadmap.md
rustidian-cli --profile work collab presence set \
  --path Projects/Roadmap.md --mode editing --ttl 30

# 2. Apply a surgical CRDT-merged edit without clobbering active human collaborators
rev=$(rustidian-cli --profile work note read Projects/Roadmap.md --metadata-only --json | jq -r '.revision')
rustidian-cli --profile work note patch Projects/Roadmap.md \
  --base-revision "$rev" \
  --edit '0:0:<!-- reviewed -->\n' \
  --origin-hint "cli:ci-reviewer"

# Or interactively edit in $VISUAL / $EDITOR with automatic 3-way CRDT merge on save:
rustidian-cli --profile work note edit Projects/Roadmap.md --merge crdt

# 3. Stream live collaborative frames (rustidian.collab.v1) as NDJSON into jq
rustidian-cli --profile work collab watch Projects/Roadmap.md --format ndjson \
  --event doc_update --event awareness_state --event doc_relocated \
  | jq -r --unbuffered '[.type, (.origin // .doc_id // ""), (.path // "")] | @tsv'
```

### 5.2 CLI Conformance & Verification Strategy

`crates/rustidian-cli` is verified by a shared black-box CLI conformance test suite (`crates/rustidian-cli/tests/conformance.rs`) that executes the **exact same command matrix** against disposable copies of `demo-vault/` across all three backends:

| Conformance Matrix Target | Setup | Assertions Verified |
| :--- | :--- | :--- |
| **Target A: Local Embedded** | `rustidian-cli --local <tmp_demo_vault>` | Byte-exact Markdown round-trip (`\r\n` & `\n`, trailing-newline preservation, no BOM/frontmatter churn), CAS `412` → exit `6`, `--on-conflict copy\|overwrite`, `note patch` atomic CAS application, surgical `note prop set/rm`, `entry rename --update-links plan\|yes`, `entry trash` + `trash restore`, `search query`, `search dataview`, `graph global\|local\|facets`, `daily`/`periodic`/`unique`/`random`/`template`, `recovery` diff & restore, `bookmark`/`workspace`/`prefs`, clean exit `7` (`capability_unsupported` / `auth_disabled`) on `admin`, `account`, `collab`, `lock`, and `note edit --merge crdt` (verifying zero CRDT overhead in Mode 1). |
| **Target B: Local Daemon (`auth_mode=none`)** | Ephemeral `rustidian-server` on loopback HTTP and UDS (`0600`) | **100% stdout, JSON schema, and exit code parity** with Target A on every shared command, plus `vault watch` SSE delivery (including `collab.*` and `lock.changed`) with `Last-Event-ID` resume; live multiuser `note patch` (`--edit`, `--edits-json`, `--three-way`) and `note edit --merge crdt` merging cleanly into active CRDT rooms without clobbering concurrent edits; `collab sessions`/`status`/`sync`/`flush --capture-recovery`/`watch` (`rustidian.collab.v1` observer NDJSON stream); `collab presence get/set`; `lock acquire`/`list`/`release` (`423 locked` → exit `6`, `--lock-id` `X-Rustidian-Lock-Id` pass-through); and `vault-settings set --collab-*`. |
| **Target C: Authenticated Server (`oauth2-embedded`)** | Ephemeral `rustidian-server` with OAuth 2.1, `owner`/`admin`/`member`/`viewer` users, and scoped PATs | `401` → exit `3`, `403` (`forbidden` & `insufficient_scope`) → exit `4`, `412` (`revision_mismatch`) surfacing `active_collab_session` + `active_editors_count` hints on `stderr`, `409` (`collab_limit_reached`) → exit `6`, `423` (`locked`) → exit `6` + admin `lock release --force`, `viewer` denied write-mode `note patch` / `collab flush` / `lock acquire` → exit `4`, `account` self-service CRUD (PAT creation/revocation, sessions, consents), `admin` user/grant/invite/client/collab (`admin collab list` & `admin collab disconnect` requiring `admin:server`)/audit workflows, PAT vault-allowlist isolation, and `mcp serve --stdio` JSON-RPC 2.0 framing (verifying `stdout` contains strictly valid JSON-RPC lines, zero log leakage, and dynamic `admin_*` tool visibility across all 120 MCP tools). |

#### Cheap-First Verification Gates (per `AGENTS.md`)
1. **Local lint & format**: `cargo fmt --check` and `cargo clippy -p rustidian-cli --all-targets`.
2. **Automated conformance tests**: `cargo test -p rustidian-cli` (runs Targets A, B, and C against disposable copies of `demo-vault/`, never touching any user vault or profile).
3. **Desktop backward-compatibility check**: `cargo test --test cli_compat` confirming existing `rustidian` binary flags (`--version`, `--help`, `--check-vault`, `--install-plugin`, URI launch) remain untouched.
