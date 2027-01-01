# Rustidian Cross-Surface Parity Matrix & Difference Ledger

**Status:** Normative Contract (v1.0)  
**Companion Specs:** [Spec Index](./README.md) · [Client–Server Architecture](./CLIENT_SERVER_ARCHITECTURE.md) · [Multiuser Collaborative Editing](./MULTIUSER_EDITING.md) · [Auth & MCP](./api/AUTH_AND_MCP.md) · [OpenAPI 3.1](./api/openapi.yaml) · [MCP Contract](./api/mcp-contract.json) · [User Management UI](./USER_MANAGEMENT_UI.md) · [CLI Surface](./CLI_SURFACE.md) · [Obsidian Feature Coverage](../PARITY.md)

---

## 1. Purpose, Scope & Parity Rule

### 1.1 Governing Parity Contract

This document is the **single authoritative parity contract** across Rustidian's four first-class surfaces:

1. **GUI** — Native Desktop (Linux/macOS) and Android (`feature = "android"`) egui application (`rustidian` / `android`).
2. **CLI** — Backend-blind terminal binary (`rustidian-cli`, [CLI_SURFACE.md](./CLI_SURFACE.md)).
3. **HTTP** — Normative REST, SSE, Discovery, and OAuth 2.1 wire API (`/v1/*`, `/.well-known/*`, `/oauth/*`, `/mcp`, [api/openapi.yaml](./api/openapi.yaml)).
4. **MCP** — Model Context Protocol (`2025-11-25`, `2025-06-18`, `2025-03-26`) over Streamable HTTP (`/mcp`) and local `stdio` ([api/mcp-contract.json](./api/mcp-contract.json)).

**Normative Rule:**

> Functional parity across **GUI**, **CLI**, **HTTP**, and **MCP** MUST be complete for all vault, note, folder/entry/trash, attachment, search, query, Dataview, graph, note-aid, recovery, vault-metadata, synced-profile, self-service account, server administration, and multiuser collaborative editing (presence & advisory locks) capabilities. **Any** intentional, security-boundary, or modality-intrinsic difference between **GUI vs CLI** (`DIFF-GC-*`), **HTTP vs MCP** (`DIFF-HM-*`), or **Local Embedded vs Remote Server** (`DIFF-LR-*`) MUST be explicitly recorded in this single document and cross-referenced directly from the capability matrix below.

> **Scope Boundary with `docs/PARITY.md`**: [docs/PARITY.md](../PARITY.md) tracks Rustidian's **external compatibility coverage against Obsidian** (and verified real-window checks). This document (`SURFACE_PARITY.md`) tracks **internal parity across Rustidian's own four surfaces** and deployment topologies.

### 1.2 Parity Status Legend

Every cell in the 4-Surface Capability Matrix (Section 2) uses exactly one of four status badges:

| Badge | Meaning |
| :--- | :--- |
| **`Full`** | Complete, equivalent capability is available natively on this surface with full feature and invariant parity. |
| **`Adapted`** | Equivalent outcome is delivered using the surface's native idiom (e.g., `$VISUAL`/`$EDITOR` with CAS in CLI vs live egui editor in GUI; base64/resource URI in MCP vs binary streaming + HTTP `Range` in HTTP; MCP `resources/subscribe` vs HTTP SSE). Must cite a `DIFF-*` entry. |
| **`Partial`** | A well-defined subset is supported on this surface; the exact delta and workaround are explicitly documented in the cited `DIFF-*` entry. |
| **`N/A (Surface-Intrinsic)`** | Capability is structurally specific to one interaction modality or protocol layer (e.g., interactive visual pixel rendering/drag-drop/cursor folding in GUI, shell completions/piping in CLI, RFC 9728 HTTP discovery headers in HTTP, or MCP Prompts/Resources in MCP) or intentionally excluded by a documented security boundary. Must cite a `DIFF-*` entry. |

### 1.3 Verified Contract Inventory & Summary Scorecard

Programmatically cross-checked against [api/openapi.yaml](./api/openapi.yaml), [api/mcp-contract.json](./api/mcp-contract.json), [MULTIUSER_EDITING.md](./MULTIUSER_EDITING.md), [CLI_SURFACE.md](./CLI_SURFACE.md), and [USER_MANAGEMENT_UI.md](./USER_MANAGEMENT_UI.md):

#### Wire & Command Inventory Totals

| Surface Contract | Count | Exact Breakdown |
| :--- | :---: | :--- |
| **OpenAPI 3.1 (`openapi.yaml`)** | **101** paths · **137** ops | **125** `/v1/*` endpoints (`120` mapped 1:1 to MCP tools + `POST /v1/vaults/{vault_id}/workspaces` unified into `workspace_save` + `GET /v1/vaults/{vault_id}/events` SSE + `GET /v1/vaults/{vault_id}/collab/ws` WebSocket CRDT transport + `POST /v1/me/password` security-excluded + `GET /v1/health`) + **4** `/.well-known/*` + **5** `/oauth/*` + **3** `/mcp` transport ops |
| **MCP (`mcp-contract.json`)** | **120** tools | **93** `always` + **9** `auth_enabled_only` + **18** `auth_and_admin_only` tools (mapped 1:1 to `/v1/*` operations), plus **5** static resources, **14** resource templates (`rustidian://...`), **5** prompts, **23** mapped server-event notifications (+ `heartbeat` = **24** canonical SSE events), and `completion/complete` |
| **CLI (`CLI_SURFACE.md`)** | **All 16 domains** | Backend-blind `rustidian-cli` subcommands covering 100% of `/v1/*` endpoints (including collaborative `note patch`, `collab sessions/status/sync/flush/watch`, `collab presence`, `lock`, and `admin collab`) plus local profile management, `$EDITOR` CAS/CRDT `note edit`, CAS `note append`, `mcp serve --stdio`, and shell `completions` |
| **GUI (`USER_MANAGEMENT_UI.md` + `MULTIUSER_EDITING.md` + core UI)** | **All 16 domains** | Backend-blind egui workspace + 3 isolated server/account/admin surfaces (`vault_manager`, `Page::Account`, `Page::Users` with `Active Collab` monitor) + live collaborative editor chrome (avatars, remote cursors, Follow Mode, offline WAL & lock banners) + non-blocking connection health banner + native Drawboard (element-level CRDT) & Sidebar SDK plugins |

#### Capability Scorecard by Domain

Counts below tally the exact capability rows in Section 2 (`Full` / `Adapted` / `Partial` / `N/A (Surface-Intrinsic)`):

| # | Domain | Rows | GUI (`F / A / P / N`) | CLI (`F / A / P / N`) | HTTP (`F / A / P / N`) | MCP (`F / A / P / N`) |
| :---: | :--- | :---: | :---: | :---: | :---: | :---: |
| 1 | Server Connection, Discovery, Capabilities & Auth | 14 | 13 / 1 / 0 / 0 | 13 / 1 / 0 / 0 | 12 / 0 / 0 / 2 | 4 / 1 / 1 / 8 |
| 2 | Vault Registry, Lifecycle, Indexing, Config & Realtime Sync | 12 | 9 / 3 / 0 / 0 | 10 / 2 / 0 / 0 | 11 / 1 / 0 / 0 | 10 / 2 / 0 / 0 |
| 3 | Notes & Text Documents | 17 | 12 / 3 / 0 / 2 | 17 / 0 / 0 / 0 | 15 / 1 / 0 / 1 | 12 / 4 / 0 / 1 |
| 4 | Interactive Editing & Document Views | 11 | 11 / 0 / 0 / 0 | 0 / 3 / 0 / 8 | 0 / 0 / 0 / 11 | 0 / 0 / 0 / 11 |
| 5 | Folders, Moves, Renames, Link Rewriting & Trash / Undo | 7 | 7 / 0 / 0 / 0 | 7 / 0 / 0 / 0 | 7 / 0 / 0 / 0 | 7 / 0 / 0 / 0 |
| 6 | Attachments & Excalidraw Drawings | 7 | 7 / 0 / 0 / 0 | 6 / 0 / 0 / 1 | 6 / 0 / 0 / 1 | 3 / 3 / 0 / 1 |
| 7 | Search, Full-Text Query, Dataview `TABLE` & Link Resolution | 5 | 4 / 1 / 0 / 0 | 4 / 0 / 0 / 1 | 4 / 0 / 0 / 1 | 4 / 0 / 0 / 1 |
| 8 | Knowledge Graph | 4 | 4 / 0 / 0 / 0 | 3 / 0 / 0 / 1 | 3 / 0 / 0 / 1 | 3 / 0 / 0 / 1 |
| 9 | Note Aids (Templates, Daily, Periodic, Unique, Random, Home) | 7 | 7 / 0 / 0 / 0 | 7 / 0 / 0 / 0 | 7 / 0 / 0 / 0 | 7 / 0 / 0 / 0 |
| 10 | File Recovery & Snapshot History | 6 | 6 / 0 / 0 / 0 | 6 / 0 / 0 / 0 | 6 / 0 / 0 / 0 | 6 / 0 / 0 / 0 |
| 11 | Workspace, Bookmarks, Explorer Order, Table Layouts & Settings | 9 | 8 / 1 / 0 / 0 | 9 / 0 / 0 / 0 | 9 / 0 / 0 / 0 | 7 / 2 / 0 / 0 |
| 12 | Synced User Profile & Local Client Preferences | 8 | 8 / 0 / 0 / 0 | 5 / 0 / 0 / 3 | 5 / 0 / 0 / 3 | 5 / 0 / 0 / 3 |
| 13 | Self-Service Account Management | 6 | 6 / 0 / 0 / 0 | 6 / 0 / 0 / 0 | 6 / 0 / 0 / 0 | 5 / 0 / 0 / 1 |
| 14 | Admin User Management, Invites, ACLs, OAuth Clients & Audit | 7 | 7 / 0 / 0 / 0 | 7 / 0 / 0 / 0 | 7 / 0 / 0 / 0 | 7 / 0 / 0 / 0 |
| 15 | URI Resolution, Automation & Protocol Bridges | 7 | 3 / 0 / 0 / 4 | 4 / 0 / 0 / 3 | 2 / 0 / 0 / 5 | 4 / 0 / 0 / 3 |
| 16 | Multiuser Collaborative Editing, Presence & Advisory Locks | 15 | 13 / 2 / 0 / 0 | 9 / 6 / 0 / 0 | 11 / 2 / 0 / 2 | 6 / 6 / 0 / 3 |
| — | **TOTAL** | **142** | **125 / 11 / 0 / 6** | **113 / 12 / 0 / 17** | **111 / 4 / 0 / 27** | **90 / 18 / 1 / 33** |

> **Key Takeaway**: Across all **core notebook, vault, note, folder/trash, search/Dataview, graph data, note-aids, file-recovery, workspace/metadata, synced-profile, self-service account, admin, and multiuser collaborative editing (presence & advisory lock)** operations, **GUI, CLI, HTTP, and MCP achieve complete functional parity**, with only **one** deliberate non-structural exclusion (`POST /v1/me/password` excluded from MCP as a security boundary, `DIFF-HM-03`). Every other non-`Full` cell is purely **modality-intrinsic** (visual canvas/editor/remote cursors in GUI, terminal piping/completions in CLI, HTTP/OAuth/WebSocket transport layers in HTTP including `GET /v1/vaults/{vault_id}/collab/ws` `DIFF-HM-15`, or AI-native resources/prompts/annotations in MCP) or **idiom-adapted**.

---

## 2. Complete 4-Surface Capability Matrix

> **Convention**: Every row where any column is not `Full` links directly to one or more `DIFF-GC-*`, `DIFF-HM-*`, or `DIFF-LR-*` entries in Sections 3–5.

### Domain 1: Server Connection, Discovery, Capabilities & Auth (OAuth 2.1 / PAT / Optional Auth)

| Capability | GUI | CLI | HTTP | MCP | Notes / Diff ID |
| :--- | :--- | :--- | :--- | :--- | :--- |
| Server liveness & readiness probe (`GET /v1/health`) | `Adapted` | `Full` | `Full` | `N/A (Surface-Intrinsic)` | GUI displays RTT/health in `Page::Account` & status pill (`DIFF-GC-16`); MCP uses JSON-RPC `ping` + `server_capabilities` (`DIFF-HM-01`). |
| Server capabilities, version, `auth_mode`, features & limits (`GET /v1/capabilities`) | `Full` | `Full` | `Full` | `Full` | `server capabilities` / `server_capabilities` tool & `rustidian://server/capabilities` resource (includes `features.realtime_collab` and `limits.max_collab_*`). |
| Optional auth mode (`auth_mode: none` loopback/UDS default, fail-closed non-loopback) | `Full` | `Full` | `Full` | `Full` | Local Embedded & UDS `0600` require zero auth; non-loopback fails closed (`DIFF-LR-06`). |
| Multi-server profile registry & switching (Local Embedded, Local Daemon, Remote HTTPS) | `Full` | `Full` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | Client-side profile store (`servers.json` / `cli.toml`); HTTP & MCP are single-server wire protocols (`DIFF-HM-02`). |
| OAuth 2.1 / RFC 9728 Protected Resource Metadata (`/.well-known/oauth-protected-resource`, `.../mcp`) | `Full` | `Full` | `Full` | `N/A (Surface-Intrinsic)` | Consumed by GUI/CLI/MCP clients during auth discovery; HTTP-layer metadata (`DIFF-HM-02`, `DIFF-HM-11`). |
| OAuth 2.1 / RFC 8414 Authorization Server Metadata & JWKS (`/.well-known/oauth-authorization-server`, `jwks.json`) | `Full` | `Full` | `Full` | `N/A (Surface-Intrinsic)` | Consumed during OAuth discovery; HTTP-layer metadata (`DIFF-HM-02`). |
| OAuth 2.1 Dynamic Client Registration (RFC 7591) & CIMD (`POST /oauth/register`) | `Full` | `Full` | `Full` | `N/A (Surface-Intrinsic)` | Used by GUI/CLI/remote MCP connectors (Claude, ChatGPT) before calling `/mcp` (`DIFF-HM-02`). |
| OAuth 2.1 Authorization Code + PKCE (`S256`) + RFC 8707 `resource` sign-in & consent (`GET`/`POST /oauth/authorize`) | `Full` | `Full` | `Full` | `N/A (Surface-Intrinsic)` | Desktop RFC 8252 loopback, Android Custom Tabs (`rustidian://oauth/callback`), CLI loopback + `--no-browser`/`--manual` (`DIFF-GC-12`, `DIFF-HM-02`). |
| OAuth 2.1 token exchange, refresh rotation, reuse detection & RFC 7009 revocation (`POST /oauth/token`, `/oauth/revoke`) | `Full` | `Full` | `Full` | `N/A (Surface-Intrinsic)` | Transparent single-flight refresh in `RemoteClient` (`DIFF-HM-02`). |
| Personal Access Token (`rstd_pat_...`) authentication & vault-scoped Bearer access | `Full` | `Full` | `Full` | `Full` | GUI PAT modal, CLI `RUSTIDIAN_TOKEN`/`--token-env`/`server login --token-stdin`, HTTP & MCP `Authorization: Bearer`. |
| External IdP Resource Server validation (`oauth2-external` JWKS / `aud` / `sub` mapping) | `Full` | `Full` | `Full` | `Full` | Server validates external JWTs across `/v1/*` and `/mcp`; password endpoints disabled (`DIFF-LR-06`). |
| Secure local credential storage (OS Keyring / Keychain / Android Keystore / encrypted file) | `Full` | `Full` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | Client-side secret storage; never written into vaults or logs (`DIFF-GC-12`, `DIFF-HM-02`). |
| Re-authentication, step-up `insufficient_scope` & connection health handling | `Full` | `Adapted` | `Full` | `Partial` | GUI shows non-blocking banner + offline tab queue (`DIFF-GC-14`, `DIFF-LR-08`); CLI prints `required_scopes` & exits `3`/`4`/`9`; HTTP emits `WWW-Authenticate` (`401`/`403`); MCP `/mcp` emits `WWW-Authenticate` while `stdio` delegates to bridge (`DIFF-HM-11`, `DIFF-HM-14`). |
| Canonical RFC 9457 `ProblemDetails` error envelope (17 canonical error codes) | `Full` | `Full` | `Full` | `Adapted` | GUI maps all 17 codes inline (including `locked` `423` and `collab_limit_reached` `409`); CLI emits JSON errors under `--json` + exit codes `0..9`; HTTP returns non-2xx `application/problem+json`; MCP returns domain errors as HTTP `200` with `isError: true` + `structuredContent` (`DIFF-HM-10`). |

---

### Domain 2: Vault Registry, Lifecycle, Indexing, Config & Realtime Sync Events

| Capability | GUI | CLI | HTTP | MCP | Notes / Diff ID |
| :--- | :--- | :--- | :--- | :--- | :--- |
| List accessible vaults (`GET /v1/vaults`) | `Full` | `Full` | `Full` | `Full` | `vault_manager` / `vault list` / `vault_list` & `rustidian://vaults`. |
| Create or register a vault (`POST /v1/vaults`) | `Full` | `Full` | `Full` | `Full` | Local folder creation or remote server vault registration (`owner`/`admin` when auth enabled). |
| Inspect vault metadata & effective ACL (`GET /v1/vaults/{vault_id}`) | `Full` | `Full` | `Full` | `Full` | `vault info` / `vault_get`. |
| Update vault metadata, pin & default permission (`PATCH /v1/vaults/{vault_id}`) | `Full` | `Full` | `Full` | `Full` | CAS `If-Match` protected (`vault update` / `vault_update`). |
| Unregister / delete vault (`DELETE /v1/vaults/{vault_id}`, safe `delete_files=false` default) | `Full` | `Full` | `Full` | `Full` | Destructive file deletion requires explicit confirmation (`--delete-files` / typed vault name). |
| Inspect vault index status, counts, revision & warnings (`GET /v1/vaults/{vault_id}/status`) | `Adapted` | `Full` | `Full` | `Full` | GUI surfaces status/warnings in chrome (`DIFF-GC-16`); CLI `vault status`, MCP `vault_status`. |
| Trigger full vault reindex (`POST /v1/vaults/{vault_id}/reindex`) | `Adapted` | `Full` | `Full` | `Full` | GUI triggers via refresh/reopen (`DIFF-GC-16`); CLI `vault reindex --wait`, MCP `vault_reindex`. |
| Read effective vault config & read-only `.obsidian/*.json` imports (`GET /v1/vaults/{vault_id}/config`) | `Full` | `Full` | `Full` | `Full` | Read-only compatibility imports (`app`, `appearance`, `file-recovery`, `templates`, `daily-notes`, `zk-prefixer`, `periodic-notes`). |
| Inspect vault tree hierarchy with explorer order & timestamps (`GET /v1/vaults/{vault_id}/tree`) | `Full` | `Full` | `Full` | `Full` | GUI file explorer, CLI `vault tree`, MCP `vault_tree` & `rustidian://vault/{vault_id}/tree`. |
| Two-phase startup sync (fast path-only listing then full content/metadata index) | `Full` | `Adapted` | `Adapted` | `Adapted` | GUI renders immediately on Phase 1 snapshot; CLI/HTTP/MCP query ready index via `/status` & `/tree` (`DIFF-GC-14`). |
| Realtime vault change events & reconnect catch-up (`GET /v1/vaults/{vault_id}/events`) | `Adapted` | `Adapted` | `Full` | `Adapted` | GUI reconciles `VaultSnapshot` silently (`DIFF-GC-14`); CLI streams `vault watch` NDJSON; HTTP serves SSE (`Last-Event-ID`); MCP uses `resources/subscribe` + notifications (`DIFF-HM-05`, `DIFF-LR-07`). |
| Symlink, path-traversal, NUL-byte rejection & zero `.obsidian/` writes | `Full` | `Full` | `Full` | `Full` | Core invariant enforced inside `rustidian-core` across all 4 surfaces. |

---

### Domain 3: Notes & Text Documents

| Capability | GUI | CLI | HTTP | MCP | Notes / Diff ID |
| :--- | :--- | :--- | :--- | :--- | :--- |
| List notes with prefix, tag, sort & cursor pagination (`GET /v1/vaults/{vault_id}/notes`) | `Full` | `Full` | `Full` | `Full` | GUI explorer/tag/Quick Open, CLI `note list`, MCP `note_list`. |
| Create note atomically (noclobber / untitled / auto-suffix) (`POST /v1/vaults/{vault_id}/notes`) | `Full` | `Full` | `Full` | `Full` | CLI `note create`, MCP `note_create`. |
| Read exact UTF-8 note bytes & metadata (`GET /v1/vaults/{vault_id}/notes/{path}`) | `Full` | `Full` | `Full` | `Adapted` | Byte-exact UTF-8 preservation across all surfaces; HTTP supports `Accept` raw/JSON negotiation whereas MCP returns JSON-RPC `structuredContent` + text (`DIFF-HM-08`). |
| Large-file paging (`>= 256 KiB` threshold, UTF-8 character-boundary chunks) | `Full` | `Full` | `Full` | `Adapted` | GUI streams 16 KiB initial preview (`paged.rs`); HTTP/CLI page by byte `?offset=&limit=`; MCP `note_read` supports both `unit: "bytes"` and `unit: "lines"` (`DIFF-HM-08`). |
| Atomic byte-exact UTF-8 save with CAS (`If-Match` / `If-None-Match: *`) (`PUT .../notes/{path}`) | `Full` | `Full` | `Full` | `Adapted` | HTTP uses `If-Match`/`If-None-Match`/`X-Rustidian-Lock-Id` headers + raw/JSON body (with `412` `active_collab_session` hint toward `PATCH` concurrent note patch in Domain 16); MCP uses `expected_revision`/`if_not_exists`/`lock_id` args + JSON string `content` (`DIFF-HM-08`, `DIFF-HM-16`). |
| Save conflict resolution (`fail` / `copy` conflict sibling / `overwrite` with recovery snapshot) | `Full` | `Full` | `Full` | `Full` | Identical conflict policy across GUI dialog, CLI `--on-conflict`, HTTP `?on_conflict=`, and MCP `on_conflict`. |
| Safe client-side CAS append loop (`note append`) | `N/A (Surface-Intrinsic)` | `Full` | `Adapted` | `Adapted` | CLI convenience command performing `GET` + `PUT` (`If-Match`) retry loop (`DIFF-GC-10`); HTTP/MCP clients compose `GET`/`note_read` + `PUT`/`note_write` or `PATCH`/`note_patch`. |
| External terminal editor CAS/CRDT workflow (`$VISUAL` / `$EDITOR` `note edit`) | `N/A (Surface-Intrinsic)` | `Full` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | Terminal workflow with no-op detection, interactive diff/conflict prompt, and optional `--merge crdt` concurrent merge (`DIFF-GC-11`, `DIFF-GC-18`); GUI uses its native egui editor. |
| Duplicate note atomically (`POST .../notes/{path}:duplicate`) | `Full` | `Full` | `Full` | `Full` | CLI `note duplicate`, MCP `note_duplicate`. |
| Import HTML to Markdown via `htmd` (`POST .../notes/{path}:import-html`) | `Full` | `Full` | `Full` | `Full` | CLI `note import-html`, MCP `note_import_html`. |
| Document heading outline extraction (`GET .../notes/{path}:outline`) | `Adapted` | `Full` | `Full` | `Full` | GUI renders live Outline panel (`DIFF-GC-16`); CLI `note outline`, MCP `note_outline` & `.../outline` resource. |
| Addressable blocks & heading/`^block-id` resolution (`GET .../notes/{path}:blocks`) | `Adapted` | `Full` | `Full` | `Full` | GUI resolves block embeds/jumps (`DIFF-GC-16`); CLI `note blocks`, MCP `note_blocks`. |
| Outgoing wikilinks & Markdown links inspection (`GET .../notes/{path}:links`) | `Adapted` | `Full` | `Full` | `Full` | GUI renders outgoing links/graph (`DIFF-GC-16`); CLI `note links`, MCP `note_links`. |
| Incoming backlinks (`GET .../notes/{path}:backlinks`) | `Full` | `Full` | `Full` | `Full` | GUI Backlinks pane, CLI `note backlinks`, MCP `note_backlinks` & `.../backlinks` resource. |
| Read parsed YAML frontmatter properties (`GET .../notes/{path}:properties`) | `Full` | `Full` | `Full` | `Full` | GUI Properties panel, CLI `note prop get`, MCP `note_properties_get` & `.../properties` resource. |
| Surgical YAML frontmatter property set (`PATCH .../notes/{path}:properties/{key}`) | `Full` | `Full` | `Full` | `Full` | Byte-span surgical edit (injected cleanly as `origin: "http-property"` into active CRDT rooms); refuses unsafe YAML (`422` / Source fallback) on all surfaces. |
| Surgical YAML frontmatter property delete (`DELETE .../notes/{path}:properties/{key}`) | `Full` | `Full` | `Full` | `Full` | Byte-span surgical removal preserving comments, surrounding bytes, and concurrent collaborative body edits. |

---

### Domain 4: Interactive Editing & Document Views

| Capability | GUI | CLI | HTTP | MCP | Notes / Diff ID |
| :--- | :--- | :--- | :--- | :--- | :--- |
| Live Preview, Source, Reading & Split document view modes | `Full` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | Visual egui document presentation (`DIFF-GC-01`). |
| Syntax-highlighted Markdown editing, inline styling & Reading code-block line numbers | `Full` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | Visual egui rendering (`DIFF-GC-01`); CLI delegates to `$EDITOR`. |
| Interactive Markdown tables (cell navigation, hover/menu insert, drag-resize & layout undo) | `Full` | `Adapted` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | Visual table widget in GUI (`DIFF-GC-02`); CLI edits raw Markdown + persisted `table-layouts` JSON. |
| Heading & list folding, hover link strips (with unlink) & hover page previews | `Full` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | Pointer/cursor-driven GUI interaction (`DIFF-GC-04`). |
| In-document Find & Replace, search highlights & `Alt+Up/Down` line moves | `Full` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | Interactive editor viewport operations (`DIFF-GC-04`); CLI uses `$EDITOR` / `search query`. |
| Interactive wikilink, tag & block-anchor autocomplete | `Full` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | Live cursor completion popup (`DIFF-GC-04`); MCP exposes protocol `completion/complete` for resource/prompt args (`DIFF-HM-12`). |
| Interactive task checkbox toggling (`[ ]` ↔ `[x]`, including after HTML tables) | `Full` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | One-click GUI toggle (`DIFF-GC-04`); CLI/HTTP/MCP update note bytes via CAS save. |
| In-memory chronological Undo/Redo (`TextEditState`, table-layout & deletion-undo markers) | `Full` | `Adapted` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | Local UI-thread undo stack (`DIFF-GC-03`; upgrades to per-user origin-scoped `CollabUndoManager` in collaborative sessions — see Domain 16, `DIFF-GC-18`, `DIFF-LR-11`); CLI relies on `$EDITOR` undo, `trash restore`, and `recovery restore`. |
| Native rendering of images, video cards, callouts, disclosures, LaTeX math, Mermaid, embeds & `<iframe>` cards | `Full` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | Visual pixel rendering (`DIFF-GC-01`). |
| Debounced 600 ms autosave, `AfterSave` continuations & inline-title `BodyInput` buffering | `Full` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | Continuous interactive frame-loop lifecycle (`DIFF-GC-03`); CLI/HTTP/MCP commit explicitly per call. |
| Drag-and-drop OS files & OS clipboard paste/copy into notes | `Full` | `Adapted` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | Desktop GUI gesture (`DIFF-GC-07`); CLI uses file path arguments and `stdin`/`stdout`. |

---

### Domain 5: Folders, Moves, Renames, Link Rewriting & Trash / Deletion Undo

| Capability | GUI | CLI | HTTP | MCP | Notes / Diff ID |
| :--- | :--- | :--- | :--- | :--- | :--- |
| Create folder (with optional intermediate parents) (`POST /v1/vaults/{vault_id}/folders`) | `Full` | `Full` | `Full` | `Full` | `folder create` / `folder_create`. |
| Copy folder recursively with symlink/traversal checks (`POST .../folders/copy`) | `Full` | `Full` | `Full` | `Full` | `folder copy` / `folder_copy`. |
| Rename note, attachment or folder with dry-run `plan_only` & link rewriting (`POST .../entries/rename`) | `Full` | `Full` | `Full` | `Full` | `entry rename --update-links auto\|yes\|no\|plan` / `entry_rename`; honors advisory locks (`X-Rustidian-Lock-Id` / `lock_id`) and keeps active CRDT sessions alive via `doc_relocated`. |
| Multi-entry move with optional folder creation & link rewriting (`POST .../entries/move`) | `Full` | `Full` | `Full` | `Full` | `entry move` / `entry_move`; honors advisory locks (`X-Rustidian-Lock-Id` / `lock_id`) and migrates active CRDT rooms via `doc_relocated`. |
| Reversible trash move returning `TrashReceipt` (`POST .../entries/trash`) | `Full` | `Full` | `Full` | `Full` | Local OS Trash vs server `.trash` abstracted via `TrashReceipt` (`DIFF-LR-05`); flushes & closes active CRDT rooms via `doc_closed` and enforces advisory locks. |
| List restorable trash receipts (`GET /v1/vaults/{vault_id}/trash`) | `Full` | `Full` | `Full` | `Full` | `trash list` / `trash_list` & `rustidian://vault/{vault_id}/trash`. |
| Atomic non-clobbering trash restore (`POST .../trash/{trash_id}/restore`) | `Full` | `Full` | `Full` | `Full` | GUI also interleaves with chronological deletion undo (`DIFF-GC-03`, `DIFF-LR-05`). |

---

### Domain 6: Attachments & Excalidraw Drawings

| Capability | GUI | CLI | HTTP | MCP | Notes / Diff ID |
| :--- | :--- | :--- | :--- | :--- | :--- |
| List binary attachments with prefix & pagination (`GET .../attachments`) | `Full` | `Full` | `Full` | `Full` | `attachment list` / `attachment_list`. |
| Read / download binary attachment (`GET .../attachments/{path}`) | `Full` | `Full` | `Full` | `Adapted` | HTTP streams raw bytes + `Range` (`206`); MCP returns base64 inline or `rustidian://.../attachment/{+path}` resource URI (`DIFF-HM-07`, `DIFF-LR-10`). |
| Upload / replace binary attachment atomically with CAS (`PUT .../attachments/{path}`) | `Full` | `Full` | `Full` | `Adapted` | HTTP accepts raw `application/octet-stream` + `X-Rustidian-Lock-Id`; MCP accepts `data_base64` + `lock_id` (`DIFF-HM-07`, `DIFF-HM-16`); enforces `423 Locked` on active leases. |
| Import attachment into configured `attachment_folder` with embed snippet (`POST .../attachments`) | `Full` | `Full` | `Full` | `Adapted` | HTTP accepts `multipart/form-data`; MCP accepts `data_base64` JSON (`DIFF-HM-07`). |
| Create `.excalidraw.md` / `.excalidraw` drawing note (`POST .../drawings`) | `Full` | `Full` | `Full` | `Full` | `drawing create` / `drawing_create`. |
| Read & write raw `.excalidraw.md` / `.excalidraw` bytes or decoded Excalidraw scene JSON | `Full` | `Full` | `Full` | `Full` | GUI Source view, CLI `drawing read/write --scene-json`, HTTP/MCP note endpoints. |
| Interactive Excalidraw Drawboard visual canvas plugin (gestures, flips, PNG/SVG export, live CRDT canvas) | `Full` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | Native desktop child-process plugin using Protocol v4 host RPCs; supports real-time element-level LWW-Map CRDT co-editing & peer pointers when `excalidraw_crdt` is enabled (see Domain 16, `DIFF-GC-05`, `DIFF-GC-19`, `DIFF-LR-09`). |

---

### Domain 7: Search, Full-Text Query, Dataview `TABLE` & Link Resolution

| Capability | GUI | CLI | HTTP | MCP | Notes / Diff ID |
| :--- | :--- | :--- | :--- | :--- | :--- |
| Fuzzy file, folder & link search (`nucleo-matcher`) (`GET .../search/files`) | `Full` | `Full` | `Full` | `Full` | GUI Quick Open, CLI `search files`, MCP `search_files`. |
| Full-text search grammar (`tag:`, `path:`, `file:`, `line:`, `section:`, `task:`, `[prop:val]`, `/regex/`, `OR`, `-`) (`POST .../search/query`) | `Full` | `Full` | `Full` | `Full` | GUI Search pane, CLI `search query`, MCP `search_query`. |
| Embedded `query` code blocks rendered interactively in Reading view | `Full` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | Visual Reading-mode block rendering (`DIFF-GC-09`); CLI/HTTP/MCP execute queries directly via `search/query`. |
| Dataview `TABLE` evaluation (`FROM`, `WHERE`, `SORT`, `LIMIT`, `FLATTEN`, column expressions) (`POST .../dataview/evaluate`) | `Full` | `Full` | `Full` | `Full` | GUI Reading table, CLI aligned table/`--json`, HTTP/MCP structured columns + rows. |
| Wikilink & Markdown target resolution (`POST .../links/resolve`) | `Adapted` | `Full` | `Full` | `Full` | GUI executes on link navigation/hover (`DIFF-GC-16`); CLI `search resolve-link`, MCP `link_resolve`. |

---

### Domain 8: Knowledge Graph

| Capability | GUI | CLI | HTTP | MCP | Notes / Diff ID |
| :--- | :--- | :--- | :--- | :--- | :--- |
| Global knowledge graph query (filters, facets, tags, attachments, orphans, existing-only, color groups) (`POST .../graph`) | `Full` | `Full` | `Full` | `Full` | GUI Global Graph, CLI `graph global`, MCP `graph_global` & `rustidian://vault/{vault_id}/graph`. |
| Local N-hop neighborhood graph query (depth 1–5, incoming/outgoing/neighbor links) (`POST .../graph/local`) | `Full` | `Full` | `Full` | `Full` | GUI Local Graph, CLI `graph local`, MCP `graph_local`. |
| Graph focus facets discovery (authors, note types, folders & counts) (`GET .../graph/facets`) | `Full` | `Full` | `Full` | `Full` | GUI facet filter UI, CLI `graph facets`, MCP `graph_facets`. |
| Interactive force-directed Graph canvas (node dragging, zoom/pan camera, chronology timelapse animation) | `Full` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | Interactive 2D visual physics canvas (`DIFF-GC-06`); underlying node timestamps are returned in `GraphDto`. |

---

### Domain 9: Note Aids

| Capability | GUI | CLI | HTTP | MCP | Notes / Diff ID |
| :--- | :--- | :--- | :--- | :--- | :--- |
| List vault templates (`GET /v1/vaults/{vault_id}/templates`) | `Full` | `Full` | `Full` | `Full` | `template list` / `template_list`. |
| Expand / render template placeholders (`{{title}}`, `{{date}}`, `{{time}}`, custom formats) (`POST .../templates/render`) | `Full` | `Full` | `Full` | `Full` | `template render` / `template_render` (+ MCP prompt `apply_template`). |
| Open or create Daily Note (`POST /v1/vaults/{vault_id}/daily`) | `Full` | `Full` | `Full` | `Full` | `daily open` / `daily_note_open_or_create` (+ MCP prompt `daily_briefing`). |
| Open or create Periodic Notes (`weekly`, `monthly`, `quarterly`, `yearly`) (`POST .../periodic/{periodicity}`) | `Full` | `Full` | `Full` | `Full` | `periodic <granularity>` / `periodic_note_open_or_create`. |
| Create timestamped Unique (Zettelkasten) Note or wikilink (`POST /v1/vaults/{vault_id}/unique`) | `Full` | `Full` | `Full` | `Full` | `unique create` / `unique_note_create`. |
| Pick Random Note (`GET /v1/vaults/{vault_id}/random`) | `Full` | `Full` | `Full` | `Full` | `random` / `random_note_pick`. |
| Get & set synced Home Note (`GET` / `PUT /v1/profile/home-note`) | `Full` | `Full` | `Full` | `Full` | `home get/set` / `home_note_get` & `home_note_set` & `rustidian://profile/home-note`. |

---

### Domain 10: File Recovery & Snapshot History

| Capability | GUI | CLI | HTTP | MCP | Notes / Diff ID |
| :--- | :--- | :--- | :--- | :--- | :--- |
| List files with stored File Recovery snapshots (including deleted notes) (`GET .../recovery/files`) | `Full` | `Full` | `Full` | `Full` | `recovery files` / `recovery_files_list`. |
| List snapshot versions for a file (`GET .../recovery/files/{path}/versions`) | `Full` | `Full` | `Full` | `Full` | `recovery versions` / `recovery_versions_list` & `rustidian://vault/{vault_id}/recovery/{+path}`. |
| Read exact text of a historical snapshot (`GET .../versions/{version_id}`) | `Full` | `Full` | `Full` | `Full` | `recovery show` / `recovery_version_read`. |
| Compute histogram unified diff against current file or another snapshot (`GET .../versions/{version_id}/diff`) | `Full` | `Full` | `Full` | `Full` | `recovery diff` / `recovery_version_diff`. |
| Non-destructive atomic restore of snapshot (capturing displaced live file first, CAS-checked) (`POST .../versions/{version_id}/restore`) | `Full` | `Full` | `Full` | `Full` | `recovery restore` / `recovery_version_restore`. |
| Clear File Recovery history (vault `admin` required when auth enabled) (`DELETE .../recovery`) | `Full` | `Full` | `Full` | `Full` | `recovery clear` / `recovery_clear`. |

---

### Domain 11: Workspace, Bookmarks, Explorer Order, Table Layouts & Vault Settings

| Capability | GUI | CLI | HTTP | MCP | Notes / Diff ID |
| :--- | :--- | :--- | :--- | :--- | :--- |
| List vault bookmarks (`GET /v1/vaults/{vault_id}/bookmarks`) | `Full` | `Full` | `Full` | `Full` | `bookmark list` / `bookmarks_get` & `rustidian://vault/{vault_id}/bookmarks`. |
| Add, update & remove individual bookmarks (`POST .../bookmarks`, `PATCH`/`DELETE .../bookmarks/{index}`) | `Full` | `Full` | `Full` | `Full` | `bookmark add/update/rm` / `bookmark_add`, `bookmark_update`, `bookmark_remove`. |
| Replace / reorder full bookmarks list atomically (`PUT /v1/vaults/{vault_id}/bookmarks`) | `Full` | `Full` | `Full` | `Adapted` | HTTP `replaceBookmarks` vs MCP `bookmarks_reorder` (identical full ordered `items` CAS payload, `DIFF-HM-09`). |
| Get & set custom file explorer ordering (`GET`/`PUT .../explorer-order`) | `Full` | `Full` | `Full` | `Full` | GUI drag-reorder, CLI `explorer-order get/set`, MCP `explorer_order_get/set`. |
| List & inspect saved named workspace layouts (`GET .../workspaces`, `GET .../workspaces/{name}`) | `Full` | `Full` | `Full` | `Full` | `workspace list/show` / `workspace_list`, `workspace_get` & `rustidian://vault/{vault_id}/workspaces`. |
| Create / save named workspace layout (`POST .../workspaces`, `PUT .../workspaces/{name}`) | `Full` | `Full` | `Full` | `Adapted` | HTTP separates `POST /workspaces` (`createWorkspace`) and `PUT /workspaces/{name}` (`putWorkspace`); MCP unifies both in `workspace_save` with `if_not_exists` (`DIFF-HM-04`). |
| Delete & activate saved named workspace layouts (`DELETE .../workspaces/{name}`, `POST .../activate`) | `Full` | `Full` | `Full` | `Full` | `workspace rm/activate` / `workspace_delete`, `workspace_activate`. |
| Get & set saved Markdown table column layouts (`GET`/`PUT .../table-layouts`) | `Adapted` | `Full` | `Full` | `Full` | GUI updates via interactive column drag-resize (`DIFF-GC-02`, `DIFF-GC-16`); CLI `table-layouts get/set`, MCP `table_layouts_get/set`. |
| Get & patch mutable per-vault settings (`GET`/`PATCH .../settings`) | `Full` | `Full` | `Full` | `Full` | `always_update_links`, `attachment_folder`, note aids, recovery config, and Vault Collab Settings (`collab.enabled`, `max_editors_per_note`, `flush_debounce_ms`, `show_agent_presence`, `excalidraw_crdt`) (`vault-settings get/set` / `vault_settings_get/update`). |

---

### Domain 12: Synced User Profile & Local Client Preferences

| Capability | GUI | CLI | HTTP | MCP | Notes / Diff ID |
| :--- | :--- | :--- | :--- | :--- | :--- |
| Get & patch synced user preferences (palette, appearance, fonts, font size, math scale, autosave, editor, ribbon) (`GET`/`PATCH /v1/profile/preferences`) | `Full` | `Full` | `Full` | `Full` | `prefs get/set` / `profile_preferences_get/update` & `rustidian://profile/preferences`. |
| Get & set custom user CSS (`GET`/`PUT /v1/profile/theme-css`) | `Full` | `Full` | `Full` | `Full` | `prefs theme-css get/set` / `theme_css_get/set`. |
| Get & set custom hotkey bindings (`GET`/`PUT /v1/profile/hotkeys`) | `Full` | `Full` | `Full` | `Full` | `prefs hotkeys get/set` / `hotkeys_get/set`. |
| Get & record Quick Open frecency history (`GET`/`POST /v1/profile/frecency`) | `Full` | `Full` | `Full` | `Full` | `prefs frecency list/record` / `frecency_get/record`. |
| Get & set synced Drawboard drawing library (`.excalidrawlib`) (`GET`/`PUT /v1/profile/drawing-library`) | `Full` | `Full` | `Full` | `Full` | `prefs drawing-library get/set` / `drawing_library_get/set`. |
| Device-local session geometry (open tabs, tab dragging, split panes, scroll offsets, sidebar widths, UI zoom, graph camera) | `Full` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | Window/DPI-specific client state (`DIFF-GC-09`); never synced over HTTP/MCP. |
| Local native child-process plugins management (Drawboard & Sidebar SDK install/update/disable/uninstall) | `Full` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | Desktop-local host executables managed via GUI Settings or `rustidian --install-plugin` (`DIFF-GC-05`, `DIFF-LR-09`). |
| Local-only OS conveniences (`guest_files`, `$HOME` `elsewhere_scan`, `reveal_in_file_manager`, `external_html_browser`) | `Full` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | Capability-gated local desktop features (`DIFF-GC-08`, `DIFF-LR-01`, `DIFF-LR-02`, `DIFF-LR-03`, `DIFF-LR-04`). |

---

### Domain 13: Self-Service Account Management

| Capability | GUI | CLI | HTTP | MCP | Notes / Diff ID |
| :--- | :--- | :--- | :--- | :--- | :--- |
| Get current authenticated profile, role, scopes & effective vault grants (`GET /v1/me`) | `Full` | `Full` | `Full` | `Full` | `Page::Account`, `server whoami` / `account me`, `account_me_get` & `rustidian://account/me` (`DIFF-LR-06`). |
| Update own display name & email (`PATCH /v1/me`) | `Full` | `Full` | `Full` | `Full` | `Page::Account`, `account update`, `account_me_update` (hidden in `auth_mode: none`). |
| Change own password (`POST /v1/me/password`, `oauth2-embedded` only) | `Full` | `Full` | `Full` | `N/A (Surface-Intrinsic)` | **Security Boundary**: intentionally excluded from MCP tools so AI agents cannot change user passwords (`DIFF-HM-03`, `DIFF-LR-06`). |
| List & revoke active browser/OAuth sessions (`GET /v1/me/sessions`, `DELETE .../sessions/{session_id}`) | `Full` | `Full` | `Full` | `Full` | `Page::Account` (+ "Sign out others"), `account sessions list/revoke`, `account_sessions_list` / `account_session_revoke`. |
| List, create (show-once secret) & revoke Personal Access Tokens (`GET`/`POST`/`DELETE /v1/me/tokens`) | `Full` | `Full` | `Full` | `Full` | `Page::Account`, `account tokens list/create/revoke`, `account_tokens_list` / `account_token_create` / `account_token_revoke`. |
| List & revoke connected OAuth 2.1 application consents (`GET`/`DELETE /v1/me/oauth-consents`) | `Full` | `Full` | `Full` | `Full` | `Page::Account`, `account consents list/revoke`, `account_oauth_consents_list` / `account_oauth_consent_revoke`. |

---

### Domain 14: Admin User Management, Invites, Vault ACLs, OAuth Clients & Audit Log

| Capability | GUI | CLI | HTTP | MCP | Notes / Diff ID |
| :--- | :--- | :--- | :--- | :--- | :--- |
| List, search, filter & inspect users (`GET /v1/admin/users`, `GET /v1/admin/users/{user_id}`) | `Full` | `Full` | `Full` | `Full` | `Page::Users`, `admin users list/get`, `admin_users_list` / `admin_user_get` (`auth_and_admin_only`, `DIFF-HM-13`, `DIFF-LR-06`). |
| Create, update, suspend/reactivate & delete users (with last-owner guard) (`POST`/`PATCH`/`DELETE /v1/admin/users`) | `Full` | `Full` | `Full` | `Full` | `admin users create/update/suspend/reactivate/delete`, `admin_user_create/update/delete`; suspension/deletion triggers immediate mid-session collab `permission_revoked` (Domain 16). |
| Admin force password reset (`oauth2-embedded`) & force sign-out all sessions (`POST .../reset-password`, `DELETE .../sessions`) | `Full` | `Full` | `Full` | `Full` | `admin users reset-password/revoke-sessions`, `admin_user_reset_password` / `admin_user_revoke_sessions`; revokes active collab WebSockets immediately (see also Admin Active Collab Monitor in Domain 16). |
| List, set & remove per-vault user ACL grants (`GET`/`PUT`/`DELETE .../vault-grants`) | `Full` | `Full` | `Full` | `Full` | `admin grants list/set/rm`, `admin_vault_grants_list` / `admin_vault_grant_set` / `admin_vault_grant_remove`; pushes live `permission_changed`/`permission_revoked` to active collab sessions (Domain 16). |
| List, create (copy-once link/token) & revoke user invitations (`GET`/`POST`/`DELETE /v1/admin/invites`) | `Full` | `Full` | `Full` | `Full` | `admin invites list/create/revoke`, `admin_invites_list` / `admin_invite_create` / `admin_invite_revoke`. |
| List & revoke registered OAuth 2.1 clients (DCR, CIMD, Static) (`GET`/`DELETE /v1/admin/oauth-clients`) | `Full` | `Full` | `Full` | `Full` | `admin clients list/revoke`, `admin_oauth_clients_list` / `admin_oauth_client_revoke`. |
| Query cursor-paginated immutable audit log (`GET /v1/admin/audit-log`) | `Full` | `Full` | `Full` | `Full` | `admin audit list`, `admin_audit_log_list`. |

---

### Domain 15: URI Resolution, Automation & Protocol Bridges

| Capability | GUI | CLI | HTTP | MCP | Notes / Diff ID |
| :--- | :--- | :--- | :--- | :--- | :--- |
| Resolve `obsidian://` & `rustidian://` app URIs (`POST /v1/uri/resolve`) | `Full` | `Full` | `Full` | `Full` | Desktop/Android OS deep-link handler, CLI `uri resolve`, MCP `uri_resolve`. |
| MCP Streamable HTTP transport (`POST`/`GET`/`DELETE /mcp`, `Mcp-Session-Id`, `Origin` validation) | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | `Full` | `Full` | Hosted by `rustidian-server` (`/mcp`); consumed by remote MCP clients & `rustidian-cli mcp serve --stdio` (`DIFF-HM-06`). |
| MCP local `stdio` transport (`rustidian-server --stdio` & `rustidian-cli mcp serve --stdio`) | `N/A (Surface-Intrinsic)` | `Full` | `N/A (Surface-Intrinsic)` | `Full` | Newline-delimited JSON-RPC 2.0 on `stdout`, logs on `stderr` (`DIFF-GC-13`, `DIFF-HM-14`). |
| MCP AI-native primitives (5 Static Resources, 14 Resource Templates, 5 Prompts, `completion/complete`, tool `annotations` & dynamic `tools/list`) | `N/A (Surface-Intrinsic)` | `Full` | `N/A (Surface-Intrinsic)` | `Full` | CLI inspects live tools/resources via `mcp tools` & `mcp resources` (`DIFF-GC-13`, `DIFF-HM-12`, `DIFF-HM-13`). |
| Terminal automation ergonomics (`--format text\|json\|ndjson\|raw`, byte-exact `stdin`, exit codes `0..9`/`130`, `completions`) | `N/A (Surface-Intrinsic)` | `Full` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | Shell/script surface idioms (`DIFF-GC-10`, `DIFF-GC-12`). |
| Desktop binary compatibility (`rustidian --check-vault`, `--install-plugin`, Unix single-instance IPC handoff) | `Full` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | Retained on the `rustidian` desktop binary; `rustidian-cli` is a separate headless binary (`DIFF-GC-15`). |
| Android mobile host (`feature = "android"`, JNI safe-area insets, narrow-viewport stacking, Custom Tabs OAuth, lifecycle SSE pause/resume) | `Full` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | Mobile GUI host (`DIFF-GC-15`, `DIFF-LR-09`). |

---

### Domain 16: Multiuser Collaborative Editing, Presence & Advisory Locks

| Capability | GUI | CLI | HTTP | MCP | Notes / Diff ID |
| :--- | :--- | :--- | :--- | :--- | :--- |
| Real-time multiplexed WebSocket CRDT co-editing (`GET /v1/vaults/{vault_id}/collab/ws`, `rustidian.collab.v1`) | `Full` | `Adapted` | `Full` | `N/A (Surface-Intrinsic)` | Backend-blind `CollabClient` seam (`DIFF-LR-11`); CLI uses `collab watch` / `collab sync` / `note edit --merge crdt` (`DIFF-GC-17`, `DIFF-GC-18`); HTTP WS transport is not an MCP tool — MCP uses `note_patch`, `collab_note_sync`, `presence_*` & `resources/subscribe` (`DIFF-HM-15`). |
| Concurrent surgical / three-way CRDT note patch (`PATCH /v1/vaults/{vault_id}/notes/{path}`) | `Adapted` | `Full` | `Full` | `Adapted` | GUI streams live WS CRDT deltas and merges inbound `origin: "http-patch"` edits seamlessly (`DIFF-GC-18`); CLI `note patch` & HTTP `patchNote`; MCP `note_patch` passes `lock_id` & `expected_revision` as structured JSON args (`DIFF-HM-08`, `DIFF-HM-16`). |
| HTTP CRDT state-vector sync & offline delta submission (`POST .../notes/{path}:collab/sync`) | `Full` | `Full` | `Full` | `Adapted` | Automatic HTTP fallback & offline reconciliation in GUI (`DIFF-LR-11`); CLI `collab sync`; HTTP `syncNoteCollab` (`X-Rustidian-Lock-Id`); MCP `collab_note_sync` passes structured `lock_id` arg (`DIFF-HM-16`). |
| Force atomic disk materialization & recovery checkpoint (`POST .../notes/{path}:collab/flush`) | `Full` | `Full` | `Full` | `Full` | GUI Command Palette (`Collab: Flush note to disk now`) + automatic debounced/last-leave flush; CLI `collab flush`; HTTP `flushNoteCollab`; MCP `collab_note_flush` (`DIFF-LR-11`). |
| List active collaborative sessions in vault (`GET /v1/vaults/{vault_id}/collab/sessions`) | `Full` | `Full` | `Full` | `Full` | GUI workspace/tree live indicators; CLI `collab sessions`; HTTP `listCollabSessions`; MCP `collab_sessions_list` & subscribable `rustidian://vault/{vault_id}/collab/sessions` (`DIFF-HM-05`, `DIFF-LR-11`). |
| Inspect per-note collab status, participants & state vector (`GET .../notes/{path}:collab`) | `Adapted` | `Full` | `Full` | `Full` | GUI surfaces participant roster & sync state organically in header avatar popover & status bar (`DIFF-GC-16`); CLI `collab status`; HTTP `getNoteCollabStatus`; MCP `collab_note_status` (`DIFF-LR-11`). |
| Ephemeral vault/note presence query (`GET /v1/vaults/{vault_id}/presence`) & publish (`PUT /v1/vaults/{vault_id}/presence`) | `Full` | `Full` | `Full` | `Full` | Ephemeral RAM-only TTL presence (never written to disk); GUI WS awareness + presence; CLI `collab presence get/set`; HTTP `getVaultPresence`/`setVaultPresence`; MCP `presence_get`/`presence_set` & `rustidian://vault/{vault_id}/presence` (`DIFF-HM-05`, `DIFF-LR-11`). |
| Visual remote cursors, translucent selections, collaborator avatars & Follow Mode | `Full` | `Adapted` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | GUI-intrinsic palette-harmonized carets, fading name flags, `collab-avatars` stack & `collab-follow` auto-scroll; CLI streams presence/session events via `collab watch` & `collab presence get` (`DIFF-GC-17`, `DIFF-HM-15`, `DIFF-LR-11`). |
| Per-user origin-scoped collaborative Undo/Redo (`CollabUndoManager`) | `Full` | `Adapted` | `N/A (Surface-Intrinsic)` | `N/A (Surface-Intrinsic)` | GUI `CollabUndoManager` undoes only `LocalOrigin(session_id)` CRDT groups (500 ms / 1 s grouping) interleaved with `table_layout` & `deletion_undo` markers; CLI uses `$EDITOR` undo + `trash`/`recovery` restore (`DIFF-GC-03`, `DIFF-GC-18`, `DIFF-LR-11`). |
| Offline client WAL buffering & automatic CRDT reconnect convergence | `Full` | `Adapted` | `Adapted` | `Adapted` | GUI persists unacked CRDT deltas to `0600` local WAL (`collab-offline-banner`) and auto-converges on reconnect (with `imara-diff` compaction rebase); CLI/HTTP/MCP expose explicit `:collab/sync` state-vector convergence (`DIFF-GC-18`, `DIFF-HM-16`, `DIFF-LR-08`, `DIFF-LR-11`). |
| AI / MCP / CLI agent presence badges (`show_agent_presence`) | `Full` | `Full` | `Full` | `Full` | GUI renders `collab-agent-badge` pill when `vault.settings.collab.show_agent_presence == true`; CLI/HTTP/MCP publish ephemeral presence via `PUT /presence` & `note_patch` hints (`DIFF-LR-11`). |
| Excalidraw element-level LWW-Map CRDT co-editing (`excalidraw_crdt`) | `Full` | `Adapted` | `Adapted` | `Adapted` | GUI Drawboard runs interactive element-level LWW-Map CRDT + peer pointers (or advisory lock fallback); CLI/HTTP/MCP operate on raw scene bytes/JSON, `:collab/sync` & advisory locks (`DIFF-GC-05`, `DIFF-GC-19`, `DIFF-HM-15`, `DIFF-LR-09`, `DIFF-LR-11`). |
| Advisory lease locks for binary/non-CRDT files (`GET /locks`, `POST`/`DELETE /locks/{path}`, `423 Locked`) | `Full` | `Full` | `Full` | `Adapted` | Renewable TTL leases (15–600 s, auto-reaped) with `collab-lock-banner`, admin `force=true` release, and `423 Locked`; MCP uses `locks_list`/`lock_acquire`/`lock_release`, `rustidian://vault/{vault_id}/locks`, and structured `lock_id` input args vs HTTP `X-Rustidian-Lock-Id` header (`DIFF-HM-16`, `DIFF-LR-11`). |
| Mid-session permission downgrade & revocation (`permission_changed` / `permission_revoked`) | `Full` | `Adapted` | `Full` | `Adapted` | Server revocation bus immediately downgrades/disconnects open WS sessions (`4001`/`4003`); CLI `collab watch`/`vault watch` exits `3`/`4`; MCP emits `notifications/tools/list_changed` & enforces live ACLs (`DIFF-GC-14`, `DIFF-GC-17`, `DIFF-HM-05`, `DIFF-HM-13`, `DIFF-HM-15`, `DIFF-LR-06`, `DIFF-LR-11`). |
| Admin active collaborative sessions monitor & forced disconnect (`GET`/`DELETE /v1/admin/collab/sessions`) | `Full` | `Full` | `Full` | `Full` | GUI `Settings → Users & Access → Active Collab` (`admin-tab:collab`), CLI `admin collab sessions/disconnect`, HTTP `adminListCollabSessions`/`adminDisconnectCollabSession`, MCP `admin_collab_sessions_list`/`admin_collab_session_disconnect` (`auth_and_admin_only`, `DIFF-HM-13`, `DIFF-LR-06`, `DIFF-LR-11`). |

---

## 3. Explicit Difference Ledger — GUI vs CLI (`DIFF-GC-01` .. `DIFF-GC-19`)

Every single functionality difference between the native GUI (`rustidian` / `android`) and `rustidian-cli` is enumerated below. Both binaries share the **exact same `rustidian-client` trait seam** (`LocalClient` + `RemoteClient`), guaranteeing identical vault semantics, CAS conflict safety, byte-exact Markdown preservation, and backend-blind operation across Local Embedded, Local Daemon, and Remote Server topologies.

| ID | Capability | GUI Behavior | CLI Behavior | Reason | Workaround / Equivalent |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **`DIFF-GC-01`** | Interactive Live Preview, Source, Reading & Split views; syntax highlighting; native rendering of images, video cards, callouts, disclosures, LaTeX math, Mermaid diagrams, note embeds & `<iframe>` cards | Full real-time egui visual rendering across 4 view modes, 9 palettes + custom CSS, `ratex` LaTeX, `mermaid-rs-renderer`, and media cards. | Not applicable — headless terminal interface does not render pixel layouts or interactive canvases. | Surface-Intrinsic | Read exact bytes with `rustidian-cli note read --raw`, inspect structure via `note outline`/`note blocks`/`note links`, or open in `$EDITOR` (`note edit`). |
| **`DIFF-GC-02`** | Interactive Markdown tables (cell navigation, hover/menu row & column insert, drag-resize & table-layout undo) | Visual table editor with keyboard cell traversal, hover append buttons, bounded column drag-resizing, and persisted layout undo. | Edits Markdown tables as ordinary UTF-8 Markdown (`note edit`/`note write`) and reads/writes saved column widths explicitly via `rustidian-cli table-layouts get/set`. | Surface-Intrinsic | Use `note edit` for table content and `table-layouts get/set` for programmatic column layout management. |
| **`DIFF-GC-03`** | In-memory chronological Undo/Redo (`TextEditState` with interleaved table-layout & deletion markers), debounced 600 ms autosave & inline-title `BodyInput` buffering | Local synchronous undo history per `(VaultId, VaultPath)`, continuous 600 ms debounced autosave with `AfterSave` continuations, and buffered typing across inline renames. | Stateless per-command execution; no persistent in-memory text undo stack or autosave timer. | Surface-Intrinsic | In-session text undo works inside `$VISUAL`/`$EDITOR` during `note edit`; cross-invocation undo uses `trash restore <trash_id>` and `recovery diff`/`recovery restore`. |
| **`DIFF-GC-04`** | Heading/list folding, hover link strips (with unlink), hover page previews, in-document Find/Replace, `Alt+Up/Down` line moves, live wikilink/tag/block autocomplete & click task toggling | Pointer and cursor-driven editing ergonomics inside the egui editor and preview views. | Not present as interactive viewport widgets. | Surface-Intrinsic | Use `$EDITOR` (`note edit`), `search query` (including `task:` filters), `search files`, and `note read`/`note write` with CAS. |
| **`DIFF-GC-05`** | Interactive Excalidraw Drawboard visual canvas & native child-process Sidebar SDK plugins (`--install-plugin`) | Runs versioned native desktop executables (`rustidian-drawing-plugin` via Protocol v4 host RPCs and Sidebar SDK) with interactive drawing tools, flips, and Settings lifecycle controls. | Does not render interactive canvases or manage/spawn desktop UI plugin processes. | Surface-Intrinsic | Create/inspect/edit drawing files via `drawing create`, `drawing read --scene-json`, `drawing write --scene-json`, and sync libraries via `prefs drawing-library get/set`. Install desktop plugins via `rustidian --install-plugin`. |
| **`DIFF-GC-06`** | Interactive force-directed Knowledge Graph canvas, node dragging, camera persistence & chronology timelapse animation | Live 2D physics simulation, drag interaction, pan/zoom camera, and animated timeline playback built on `VaultSnapshot` timestamps. | Computes exact graph topology, filters, color-group assignments, facets, and timestamps headlessly via `graph global`, `graph local`, and `graph facets` (`text` or `json`). | Surface-Intrinsic | Pipe `rustidian-cli graph global --json` / `graph local --json` to `jq`, Graphviz, or downstream analytics scripts. |
| **`DIFF-GC-07`** | Drag-and-drop OS files, OS clipboard paste/copy & native OS file picker | Accepts OS drag-drop and clipboard images/files (importing via `VaultBackend::import_attachment`) and opens native file pickers. | Accepts local file paths or `-` (`stdin`) for byte-exact piping and `-o <file>` or `stdout` for downloads. | Surface-Intrinsic | Use `attachment import <file\|->`, `attachment put <path> -`, `attachment get <path> -o <file>`, and `note write <path> -`. |
| **`DIFF-GC-08`** | Local desktop OS conveniences: guest files outside vault (`guest_files`), `$HOME` `elsewhere` scan, Reveal in OS file manager & standalone HTML browser open | Enabled in Local Embedded desktop mode (gated by `VaultCapabilities`) so users can browse/open files outside the vault without leaving Rustidian. | Not replicated in `rustidian-cli` because the terminal shell already operates natively on the host filesystem. | Surface-Intrinsic | Use standard OS shell commands (`xdg-open`, `open`, `rg`, `fd`) directly in the terminal, or pass `--local <dir>` for any local Markdown directory. |
| **`DIFF-GC-09`** | Device-local window geometry (open tabs, tab dragging, split panes, scroll offsets, sidebar widths, UI zoom) & embedded Reading-mode `query` code blocks | Persists per-device window/tab state locally in `$XDG_STATE_HOME/rustidian/` and renders embedded `query` / Dataview code blocks inside Reading view. | No window/tab/scroll state; executes `query` and Dataview `TABLE` expressions directly on demand and manages server-persisted named workspaces via `workspace *`. | Surface-Intrinsic | Use `rustidian-cli search query`, `rustidian-cli search dataview`, and `rustidian-cli workspace list/show/save/activate`. |
| **`DIFF-GC-10`** | Terminal piping, structured output (`--format text\|json\|ndjson\|raw`), byte-exact `stdin` writes, canonical exit codes (`0..9`, `130`), and CAS `note append` retry loop | Interactive GUI does not emit machine-parseable `stdout`/`ndjson` streams, accept piped `stdin`, or expose scriptable exit codes; appending is performed interactively in the editor. | Full UNIX pipeline ergonomics with strict `stdout`/`stderr` separation, RFC 9457 JSON errors under `--json`, exit codes `0..9`/`130`, and automatic CAS retry in `note append`. | Surface-Intrinsic | Use `rustidian-cli` for shell scripts, CI pipelines, and batch automation against the exact same local vault, daemon, or remote server. |
| **`DIFF-GC-11`** | External terminal editor CAS workflow (`rustidian-cli note edit <path>`) | Uses the built-in egui Markdown editor directly rather than spawning `$VISUAL`/`$EDITOR`. | Downloads baseline bytes + `revision` into a `0600` temp file, launches `$VISUAL`/`$EDITOR`, skips write if unchanged, commits with `If-Match`, and offers `[c]opy / [o]verwrite / [d]iff / [e]dit / [a]bort` on `412`. | Surface-Intrinsic | Equivalent CAS safety achieved via the native GUI editor's conflict-copy/overwrite dialog. |
| **`DIFF-GC-12`** | Shell completions (`bash`, `zsh`, `fish`, `powershell`), headless/SSH manual OAuth copy-paste flow (`--no-browser`/`--manual`), `.rustidian` directory hint & `RUSTIDIAN_TOKEN`/`--token-env` | GUI uses browser loopback / Android Custom Tabs OAuth + interactive PAT dialog and `servers.json` profiles (no shell completions or `.rustidian` CWD walk). | Full `clap_complete` script generation, `--no-browser`/`--manual` OAuth for SSH/headless hosts, read-only `.rustidian` directory hint (never storing tokens), and `RUSTIDIAN_TOKEN` / `--token-env`. | Surface-Intrinsic | In GUI on headless/restricted setups, use the PAT fallback dialog in `vault_manager`. |
| **`DIFF-GC-13`** | MCP `stdio` bridge & live MCP inspection (`mcp serve --stdio`, `mcp tools`, `mcp resources`) | GUI does not act as a `stdio` MCP server or render raw MCP tool/resource schemas. | Exposes newline-delimited JSON-RPC 2.0 MCP over `stdio` bridged to Local Embedded, Local Daemon, or Remote HTTPS `/mcp`, plus `mcp tools` and `mcp resources`. | Surface-Intrinsic | Point MCP hosts (e.g., Claude Desktop) at `rustidian-cli mcp serve --stdio` or `rustidian-server --stdio`, or connect remote MCP clients directly to `https://<host>/mcp`. |
| **`DIFF-GC-14`** | Real-time vault event consumption & two-phase startup indexing | Subscribes automatically in the background, applies incremental updates to `Arc<VaultSnapshot>`, reloads clean tabs, protects dirty tabs, and shows a non-blocking reconnect/auth banner. | On-demand stateless calls by default; explicit continuous event streaming via `rustidian-cli vault watch --format ndjson --since <event_id>` with `Last-Event-ID` reconnect. | Surface-Intrinsic | Use `vault watch --format ndjson` for event-driven automation hooks; use `vault status` to inspect indexing state. |
| **`DIFF-GC-15`** | Android mobile host (`feature = "android"`), Unix single-instance IPC handoff & desktop `--check-vault` | Native Linux/macOS/Android GUI binary (`rustidian`) preserving `--check-vault`, `--install-plugin`, single-instance IPC handoff, and Android JNI safe-area/lifecycle support. | Separate headless desktop/server CLI binary (`rustidian-cli`) without `egui`/`eframe` or Android `NativeActivity`. | Surface-Intrinsic | Use `rustidian` for desktop/Android interactive sessions and `rustidian-cli` for terminal/server/CI automation. |
| **`DIFF-GC-16`** | Direct low-level inspection & health commands (`server health`, `vault status`, `vault reindex`, `note outline/blocks/links`, `collab status`, `search resolve-link`, `table-layouts set`) | Surfaced organically through visual UI panels, status pills, avatar popovers, hover/click navigation, drag-resize, and automatic background refresh rather than standalone JSON dumps. | Dedicated explicit subcommands returning structured `text` or `json` output for scripting and diagnostics. | Surface-Intrinsic | Both surfaces invoke the exact same `rustidian-client` / `/v1/*` operations underneath. |
| **`DIFF-GC-17`** | Live visual remote cursors, translucent selection ranges, collaborator avatar stack, and Follow Mode | Renders palette-harmonized 8-slot 2 px remote carets, translucent selections, fading floating name flags (`collab-cursor:<user_id>`), `collab-avatars` header stack, and interactive `collab-follow` auto-scrolling/tab-following inside the egui editor. | Headless terminal cannot render pixel carets, selection overlays, or viewport follow scrolling; instead provides continuous `rustidian-cli collab watch` (NDJSON/text session, presence & lock stream) and `rustidian-cli collab presence get` / `collab sessions`. | Surface-Intrinsic | Pipe `rustidian-cli collab watch --format ndjson` or query `collab presence get --json` for real-time collaborator visibility in terminal scripts and dashboards. |
| **`DIFF-GC-18`** | Interactive keystroke-by-keystroke CRDT editing, per-user origin-scoped `CollabUndoManager`, and offline client WAL | Maintains an in-memory per-tab `CollabDocHandle` streaming sub-100 ms `doc_update` frames over `rustidian.collab.v1`, origin-scoped `Ctrl+Z`/`Ctrl+Shift+Z` (`CollabUndoManager` interleaved with `table_layout` & `deletion_undo` markers), and a persistent `0600` local CRDT WAL with automatic reconnect merge. | Stateless per-invocation CLI does not run a continuous keystroke CRDT loop, in-memory `CollabUndoManager`, or background WAL; instead merges concurrent edits safely via `note edit --merge crdt`, `note patch` (surgical byte-range or 3-way merge), and explicit `collab sync` state-vector exchange. | Surface-Intrinsic | Use `rustidian-cli note edit <path> --merge crdt` for interactive `$EDITOR` sessions alongside live GUI collaborators, `note patch` for scripted concurrent updates, and `collab sync` for offline/batch CRDT delta exchange. |
| **`DIFF-GC-19`** | Interactive real-time Excalidraw element-level CRDT canvas co-editing (`collab.excalidraw_crdt`) | Drawboard desktop plugin runs hybrid element-level LWW-Map CRDT co-editing with fractional z-order and live peer drawing pointers/selection halos via Protocol v4 host RPCs (falling back automatically to advisory locks when `excalidraw_crdt == false`). | Headless CLI does not host an interactive drawing canvas or render live peer pointers; operates on raw `.excalidraw` / `.excalidraw.md` bytes or decoded `--scene-json`, merges via `note patch` / `collab sync`, and coordinates exclusive edits with `lock acquire` / `lock release`. | Surface-Intrinsic | Use `drawing read --scene-json` / `drawing write --scene-json`, `collab sync`, and `lock acquire`/`lock release` for scripted drawing updates alongside GUI Drawboard sessions. |

---

## 4. Explicit Difference Ledger — HTTP vs MCP (`DIFF-HM-01` .. `DIFF-HM-16`)

Mathematically verified against all **101** paths / **137** operations in [api/openapi.yaml](./api/openapi.yaml) and all **120** tools (`93` `always` + `9` `auth_enabled_only` + `18` `auth_and_admin_only`), **5** static resources, **14** resource templates, **5** prompts, and **23** mapped server-event notifications (+ `heartbeat` = **24** canonical SSE events) in [api/mcp-contract.json](./api/mcp-contract.json).

**Exact Accounting (`137` HTTP operations → `120` 1:1 MCP tools + `17` explicitly documented deltas):**
- **120** `/v1/*` operations map **1:1** to the **120** MCP tools in `mcp-contract.json`.
- **1** `/v1/*` operation (`GET /v1/health`) → `DIFF-HM-01` (HTTP liveness probe; MCP uses `ping` + `server_capabilities`).
- **9** Discovery & OAuth 2.1 operations (`4` `/.well-known/*` + `5` `/oauth/*`) → `DIFF-HM-02` (HTTP transport/auth layer consumed before `/mcp`).
- **1** `/v1/*` operation (`POST /v1/me/password`) → `DIFF-HM-03` (**Security Boundary**: excluded from MCP tools).
- **1** `/v1/*` operation (`POST /v1/vaults/{vault_id}/workspaces`) → `DIFF-HM-04` (unified into MCP `workspace_save` with `if_not_exists: true`).
- **1** `/v1/*` operation (`GET /v1/vaults/{vault_id}/events`) → `DIFF-HM-05` (replaced by MCP `resources/subscribe` + notifications).
- **3** `/mcp` operations (`POST /mcp`, `GET /mcp`, `DELETE /mcp`) → `DIFF-HM-06` (the Streamable HTTP MCP transport endpoints themselves).
- **1** `/v1/*` operation (`GET /v1/vaults/{vault_id}/collab/ws`) → `DIFF-HM-15` (bidirectional WebSocket CRDT transport `rustidian.collab.v1`; MCP uses `note_patch`, `collab_note_sync`, `presence_*`, and `resources/subscribe`).
- **Total**: `120 + 1 + 9 + 1 + 1 + 1 + 3 + 1 = 137` (zero unmapped or unaccounted endpoints).

| ID | Capability | HTTP Behavior (`/v1/*`, `/.well-known/*`, `/oauth/*`) | MCP Behavior (`/mcp` & `stdio`) | Reason | Mapping / Equivalence |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **`DIFF-HM-01`** | Server liveness & readiness probe (`GET /v1/health`) | Dedicated unauthenticated HTTP endpoint returning `status`, `uptime_secs`, and timestamp for load balancers, systemd, and probes. | No `server_health` MCP tool. Uses standard JSON-RPC 2.0 `ping` for transport liveness and `server_capabilities` tool (or `rustidian://server/capabilities` resource) for server metadata. | Protocol-Intrinsic | Infrastructure HTTP health checks call `GET /v1/health`; MCP clients use `ping` + `server_capabilities`. |
| **`DIFF-HM-02`** | OAuth 2.1 Discovery (`/.well-known/oauth-protected-resource`, `.../mcp`, `oauth-authorization-server`, `jwks.json`) & Authorization Server (`POST /oauth/register`, `GET`/`POST /oauth/authorize`, `POST /oauth/token`, `POST /oauth/revoke`) — **9 ops** | Full HTTP endpoints implementing RFC 9728, RFC 8414, RFC 7591 DCR, CIMD, PKCE `S256`, RFC 8707 `resource`, refresh rotation, and RFC 7009 revocation. | Not exposed as MCP tools. Remote Streamable HTTP MCP clients execute this OAuth 2.1 HTTP layer *before* establishing `/mcp` sessions; local `stdio` uses `auth_mode: none` or PAT/CLI profile credentials. | Protocol-Intrinsic | Shared OAuth 2.1 transport layer authenticates both `/v1/*` and `/mcp`. |
| **`DIFF-HM-03`** | Self-service password change (`POST /v1/me/password`) | Full REST endpoint (`changeMyPassword`, `profile:write`, `oauth2-embedded` only) verifying `current_password` and updating Argon2id hash with optional revocation of other sessions. | **Explicitly excluded from MCP tools.** AI agents and LLM tool calls MUST NOT change a user's login password. Neither a dedicated `account_password_change` tool nor password parameters on `account_me_update` exist on MCP; password mutation is strictly HTTP/GUI/CLI-only. | **Security Boundary** | Users change their own password exclusively via GUI (`Page::Account`), CLI (`rustidian-cli account password`), or direct HTTP (`POST /v1/me/password`). |
| **`DIFF-HM-04`** | Create-only vs upsert named workspace (`POST /v1/vaults/{vault_id}/workspaces` vs `PUT .../workspaces/{name}`) | Exposes two separate endpoints: `POST /workspaces` (`createWorkspace`, noclobber `409` on duplicate) and `PUT /workspaces/{name}` (`putWorkspace`, create or replace with `If-Match`/`If-None-Match`). | Unifies both into a single `workspace_save` tool backed by `PUT /v1/vaults/{vault_id}/workspaces/{name}`. Passing `if_not_exists: true` maps to `If-None-Match: *`, delivering exact `POST /workspaces` noclobber semantics. | Protocol-Intrinsic | 100% functional equivalence: `workspace_save(if_not_exists=true)` ≡ `POST /workspaces`; `workspace_save(expected_revision=...)` ≡ `PUT /workspaces/{name}`. |
| **`DIFF-HM-05`** | Real-time vault delta streaming (`GET /v1/vaults/{vault_id}/events`) | Dedicated per-vault HTTP SSE stream (`text/event-stream`) with monotonic `id:` frames, `Last-Event-ID` replay ring buffer, 30 s `heartbeat`, and `vault.resync_required`. | No `vault_events` tool. Uses native MCP `resources/subscribe` & `resources/unsubscribe` pushing `notifications/resources/updated`, `notifications/resources/list_changed`, and `notifications/tools/list_changed` over `GET /mcp` SSE (also resumable with `Last-Event-ID`) or `stdio`, covering all 23 mapped server-event notifications (including `explorer_order.updated`, `table_layouts.updated`, `collab.session_started`, `collab.session_ended`, `collab.presence_changed`, and `lock.changed`; plus `heartbeat` transport keepalive = 24 canonical SSE events). | Protocol-Intrinsic | Identical underlying server event broker feeds both `/v1/vaults/{id}/events` and MCP notifications. |
| **`DIFF-HM-06`** | MCP Streamable HTTP transport routes (`POST /mcp`, `GET /mcp`, `DELETE /mcp`) — **3 ops** | Documented in `openapi.yaml` as HTTP transport endpoints managing `MCP-Protocol-Version`, `Mcp-Session-Id`, `Origin` validation, and SSE notification streams. | These 3 HTTP operations *are* the MCP Streamable HTTP transport layer itself rather than tools invoked inside MCP. | Protocol-Intrinsic | Streamable HTTP carries MCP JSON-RPC 2.0 envelopes; `stdio` carries the exact same JSON-RPC payloads without HTTP framing (`DIFF-HM-14`). |
| **`DIFF-HM-07`** | Binary attachment transport (`GET`/`PUT .../attachments/{path}`, `POST .../attachments`) | `GET` streams raw `application/octet-stream` with RFC 9110 `Range: bytes=...` (`206 Partial Content`); `PUT` accepts raw `application/octet-stream`; `POST` accepts `multipart/form-data`. | `attachment_read` returns inline `base64` (when `<= max_inline_bytes` and `inline_mode != 'resource_uri'`) or a `rustidian://vault/{vault_id}/attachment/{+path}` resource URI pointer (no HTTP `Range` slicing). `attachment_write` and `attachment_import` pass `data_base64` inside JSON-RPC arguments (~33% base64 overhead, subject to server inline byte cap). | Protocol-Intrinsic | Same atomic vault attachment storage & CAS semantics; use `inline_mode: "resource_uri"` (or HTTP `GET` with `Range`) for large binaries/videos. |
| **`DIFF-HM-08`** | Note content negotiation, CAS headers & byte/line paging (`GET`/`PUT .../notes/{path}`) | `GET` negotiates `Accept: application/json \| text/markdown \| text/plain` and slices by byte `?offset=&limit=`; `PUT` accepts raw `text/markdown`/`text/plain` or JSON with HTTP `If-Match`/`If-None-Match` headers and `?on_conflict=`. | `note_read` always returns JSON-RPC text + `structuredContent` and supports both `unit: "bytes"` and `unit: "lines"` paging (`offset`, `limit`); `note_write` carries UTF-8 `content` as a JSON string plus explicit `expected_revision`, `if_not_exists`, and `on_conflict` arguments. | Protocol-Intrinsic | Exact UTF-8 bytes and double-checked CAS semantics are preserved identically on disk. |
| **`DIFF-HM-09`** | Bulk bookmark replacement naming (`PUT /v1/vaults/{vault_id}/bookmarks`) | Operation `replaceBookmarks` replaces the complete ordered bookmark array (`GET`, `POST`, `PATCH /{index}`, `DELETE /{index}` also exist). | Tool is named `bookmarks_reorder` (mapping 1:1 to `PUT /v1/vaults/{vault_id}/bookmarks` with the exact same complete ordered `items` array + CAS), alongside granular `bookmarks_get`, `bookmark_add`, `bookmark_update`, and `bookmark_remove`. | Protocol-Intrinsic | Exact 1:1 wire mapping and semantics; LLM-friendly verb naming in MCP. |
| **`DIFF-HM-10`** | Error envelope & HTTP status delivery | Non-2xx HTTP status codes (`400`–`503`) carrying RFC 9457 `application/problem+json` (`ProblemDetails`) with 17 canonical `code` values (including `locked` `423` and `collab_limit_reached` `409`). | Transport/auth failures use HTTP `401`/`403` (`WWW-Authenticate`) and JSON-RPC protocol errors; domain/execution errors (e.g., `not_found`, `revision_mismatch`, `locked`, `collab_limit_reached`, `unprocessable_entity`) return HTTP `200` with JSON-RPC `result: { isError: true, content, structuredContent: ProblemDetails }` so LLMs can inspect `current_revision` / `active_collab_session` / `lock` and recover cleanly. | Protocol-Intrinsic | Both surfaces share the exact same 17 canonical RFC 9457 `ProblemDetails` error codes and extension fields. |
| **`DIFF-HM-11`** | Default advertised OAuth scopes (`/.well-known/oauth-protected-resource` vs `.../mcp`) | Root `/v1` metadata advertises all 12 scopes (`vaults:*`, `notes:*`, `recovery:*`, `profile:*`, `admin:*`, `offline_access`). | Path-scoped `/mcp` metadata intentionally defaults to 7 minimal notebook scopes (`vaults:read`, `notes:read`, `notes:write`, `notes:delete`, `recovery:read`, `recovery:write`, `offline_access`) for Claude/ChatGPT interoperability; `profile:*` / `admin:*` scopes are opt-in when explicitly granted. | Security Boundary / Interop | Prevents AI connectors from requesting unnecessary identity/admin scopes while still permitting admin/account MCP sessions when explicitly authorized. |
| **`DIFF-HM-12`** | MCP-only AI primitives: **5 Static Resources**, **14 Resource Templates** (`rustidian://...`, including `/collab/sessions`, `/presence`, `/locks`), **5 Prompts** (`daily_briefing`, `synthesize_topic`, `audit_backlinks`, `apply_template`, `dataview_query_helper`) & `completion/complete` | Not exposed as HTTP `/v1/*` endpoints (HTTP clients call the underlying `/v1/*` REST routes directly). | First-class MCP primitives enabling context attachment (`resources/read`), live subscriptions (`resources/subscribe`), argument autocomplete (`completion/complete` for `vault_id`, `path`, `template_path`, `scope_path`, `folder`), and guided multi-step workflows (`prompts/get`). | Protocol-Intrinsic | Every static resource and resource template resolves directly to its mapped `/v1/*` HTTP operation; prompts orchestrate existing tools. |
| **`DIFF-HM-13`** | MCP-only tool metadata & dynamic capability filtering (`annotations`, `outputSchema`, `visibility`, `notifications/tools/list_changed`) | HTTP endpoints have static OpenAPI documentation and enforce auth/RBAC at request time (`401`/`403`/`404`). | Tools carry machine-readable `annotations` (`readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`), structured `outputSchema`, and dynamic `tools/list` filtering (`always`: 93, `auth_enabled_only`: 9, `auth_and_admin_only`: 18) refreshed via `notifications/tools/list_changed` on `auth.permissions_changed`. | Protocol-Intrinsic | Enables MCP hosts (Claude, IDEs, agents) to auto-approve read-only calls, confirm destructive calls, and hide unavailable admin/account tools. |
| **`DIFF-HM-14`** | Local `stdio` transport (`rustidian-server --stdio` & `rustidian-cli mcp serve --stdio`) | HTTP `/v1/*` requires a socket (UDS, loopback TCP, or HTTPS). | Zero-port newline-delimited JSON-RPC 2.0 over `stdin`/`stdout` (with logs strictly on `stderr`), either running `rustidian-core` directly (`rustidian-server --stdio`) or bridging transparently to a daemon/remote `/mcp` (`rustidian-cli mcp serve --stdio`). | Protocol-Intrinsic | Identical MCP tool/resource/prompt contract across both `/mcp` HTTP and `stdio`. |
| **`DIFF-HM-15`** | Real-time bidirectional WebSocket CRDT transport (`GET /v1/vaults/{vault_id}/collab/ws`, `rustidian.collab.v1`) — **1 op** | Dedicated HTTP `101 Switching Protocols` WebSocket endpoint multiplexing `doc_sync_step1/2`, `doc_update`, `doc_ack`, `awareness_update/state`, `doc_relocated`, `doc_closed`, and `permission_changed/revoked` frames across open notes in a vault. | **Not exposed as an MCP tool** (MCP JSON-RPC request/response + SSE transport does not upgrade to custom WebSocket subprotocols). Instead, MCP clients perform concurrent CRDT-merged edits via `note_patch` and `collab_note_sync`, query/publish ephemeral presence via `presence_get`/`presence_set`, manage locks via `locks_list`/`lock_acquire`/`lock_release`, and receive live session/presence/lock updates via `resources/subscribe` (`rustidian://vault/{vault_id}/collab/sessions`, `.../presence`, `.../locks`). | Protocol-Intrinsic | Full functional interoperability: `note_patch` and `collab_note_sync` merge directly into active server `CollabRoom`s and stream live to connected WebSocket editors. |
| **`DIFF-HM-16`** | Advisory lock lease header (`X-Rustidian-Lock-Id`) vs structured MCP `lock_id` input parameter | Mutating HTTP endpoints guarded by advisory locks (`PUT /notes/{path}`, `PATCH /notes/{path}`, `POST :collab/sync`, `PUT /attachments/{path}`, `POST /entries/rename`, `POST /entries/move`, `POST /entries/trash`) pass the active lease token in the `X-Rustidian-Lock-Id` HTTP request header (returning `423 Locked` `LockedProblem` when another user holds a lease). | MCP JSON-RPC tool calls do not carry per-call custom HTTP headers; instead, lock-aware MCP write tools (`note_write`, `note_patch`, `collab_note_sync`, `attachment_write`, `entry_rename`, `entry_move`, `entry_trash`) pass `lock_id` as a structured JSON argument (mapped internally by the server/bridge to `X-Rustidian-Lock-Id`, with `423 Locked` delivered via `isError: true` + `structuredContent: LockedProblem`). | Protocol-Intrinsic | Identical server-side advisory lock enforcement and `423 Locked` semantics across HTTP and MCP. |

---

## 5. Explicit Difference Ledger — Local vs Remote Server (`DIFF-LR-01` .. `DIFF-LR-11`)

Both the GUI and `rustidian-cli` remain **100% backend-blind**: every difference between **Mode 1 (Local Embedded)**, **Mode 2 (Local Daemon)**, and **Mode 3 (Remote Server)** is declared through `VaultCapabilities` and `ServerCapabilities` (never via scattered `if is_remote` branches).

| ID | Capability / Flag | Local Embedded (Mode 1) | Local Daemon (Mode 2) / Remote Server (Mode 3) | Reason | Client Behavior / Mitigation |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **`DIFF-LR-01`** | Guest files outside vault (`VaultCapabilities::guest_files`) | `true` on desktop (`false` on Android): opens external files as guest tabs and resolves cross-vault embeds (`note_embed_ui::resolve_outside`). | `false`: server storage is strictly sandboxed inside registered vault roots (symlink/path escape rejected). | Capability-Gated (Security/Topology) | Opening a local OS file opens it in a local window or offers to import it into the active remote vault. |
| **`DIFF-LR-02`** | Home-directory `$HOME` scan in Quick Open (`VaultCapabilities::elsewhere_scan`) | `true` on desktop (`false` on Android): `src/elsewhere.rs` indexes local `$HOME` text files and folders outside the active vault. | `false`: server never scans a client's `$HOME` directory. | Capability-Gated (Topology) | Quick Open searches the active remote vault (and other accessible vaults on the server). |
| **`DIFF-LR-03`** | Reveal in OS file manager (`VaultCapabilities::reveal_in_file_manager`) | `true` on desktop (`false` on Android): opens OS file manager highlighting the note/folder. | `false` on Remote Server (optional on same-host Local Daemon only if verified local mapping exists). | Capability-Gated (Topology) | Action cleanly omitted from context menu and Command Palette when `false`. |
| **`DIFF-LR-04`** | Standalone HTML browser open (`VaultCapabilities::external_html_browser`) | `true` on desktop (`false` on Android): opens local `.html` file directly via `xdg-open` / `open`. | `false`: remote notes have no direct local file path. | Capability-Gated (Topology) | Opens Source view directly or downloads to a private `0600` temp file with an explicit notice before launching the browser. |
| **`DIFF-LR-05`** | Trash & Deletion Undo backing store (`VaultCapabilities::local_trash_restore`) | `true` on desktop: OS Trash via `trash` crate + Linux XDG `.trashinfo` `(dev, ino)` identity verification. | `false`: server-managed per-vault `.trash/<receipt_id>/` (outside Markdown folders) with TTL pruning and `POST .../trash/{trash_id}/restore`. | Capability-Gated (Topology) | Both return an opaque `TrashReceipt` so GUI chronological deletion undo and CLI `entry trash` / `trash restore` work identically. |
| **`DIFF-LR-06`** | Authentication, RBAC, Per-Vault ACLs, Account & Admin surfaces (`auth_mode`, `multi_user`, `can_write`, `can_admin`) | `auth_mode: none`, `multi_user: false`, synthetic local owner (`can_write = true`, zero login prompts, `Page::Users` hidden, `/v1/admin/*` and `/v1/me/*` auth endpoints disabled with HTTP `501` `auth_disabled` / CLI exit `7`). | Mode 2 defaults to `none` (UDS `0600`) or bearer token; Mode 3 supports `oauth2-embedded` (full account/password/admin UI) or `oauth2-external` (external IdP SSO; password endpoints return HTTP `501` `capability_unsupported` / CLI exit `7` and are hidden in UI). | Capability-Gated (Auth Mode) | Read-only grants (`viewer` / `VaultPermission::Read`) flow solely through `capabilities.can_write == false`; admin UI/MCP tools dynamically hide when unavailable. |
| **`DIFF-LR-07`** | Real-time change watching & event delivery (`VaultCapabilities::realtime_events`) | In-process `notify::RecommendedWatcher` (150 ms debounce, zero network sockets, zero idle CPU). | Shared server `notify` watcher + mutation broker streaming SSE `EventEnvelope`s (`Last-Event-ID` ring buffer, 25–30 s heartbeat, `vault.resync_required` fallback). | Capability-Gated (Topology) | Both emit the identical `ServerEvent` enum with `MutationId` self-save deduplication. |
| **`DIFF-LR-08`** | Offline editing, caching & reconnection | Always local on disk; zero network latency, zero read cache needed, zero offline banner. | Bounded 256 MiB disk LRU read cache (`(VaultPath, Revision)`), non-blocking reconnect/auth health banner, dirty tabs enter `OfflinePending` preserving original `If-Match` revision, structural ops (rename/move/delete) paused while offline. | Capability-Gated (Topology) | Reconnect automatically replays queued CAS saves (triggering standard conflict-copy/overwrite if edited remotely while offline). |
| **`DIFF-LR-09`** | Native child-process plugins (`VaultCapabilities::native_plugins`) | `true` on desktop (`false` on Android): Drawboard & Sidebar SDK run locally; Protocol v4 host RPCs route to `LocalClient`. | `true` on desktop (`false` on Android): identical Protocol v4 host RPCs route exports, asset reads, and synced drawing library through authenticated `RemoteClient` (plugin holds zero network stack or tokens). | Capability-Gated (Platform) | Full Drawboard editing & export parity on remote desktop vaults without expanding plugin trust boundaries. |
| **`DIFF-LR-10`** | Attachment & media resolution (`AssetProvider`) | Reads local vault files directly without copying into a remote cache. | Fetches via authenticated HTTP (`GET /v1/vaults/{id}/attachments/{path}`), serves egui via `bytes://rustidian/<vault_id>/<path>@<rev>` from LRU cache (never exposing host `file://` paths); stages/signs external video handoff. | Capability-Gated (Topology) | `preview.rs`, `image_view.rs`, and `media_ui.rs` remain 100% blind to local vs remote storage. |
| **`DIFF-LR-11`** | Real-time CRDT collaborative editing, presence & advisory locks (`VaultCapabilities::realtime_collab`, `VaultCapabilities::advisory_locks`, `VaultBackend::collab()`) | `realtime_collab: false`, `advisory_locks: false`, and `VaultBackend::collab() -> None`: pays **zero** CRDT memory, CPU, sidecar, or WAL overhead, keeping sub-second cold startup and standard single-user `TextEditState` undo/autosave untouched. | `realtime_collab: true` (when enabled in vault settings) and `advisory_locks: true` on both Mode 2 Local Daemon (e.g., multiple local windows + CLI + local MCP sharing one daemon) and Mode 3 Remote Server: runs dual-layer server CRDT sidecar storage (`<server-state>/collab/<vault_id>/`, zero files inside `<vault>/`), multiplexed `rustidian.collab.v1` WS rooms, external-FS `imara-diff` ingestion, client `0600` offline WAL, `CollabUndoManager`, ephemeral presence, and TTL advisory locks. | Capability-Gated (Topology) | UI and CLI remain 100% server-blind: all collaborative chrome, avatar stacks, Follow Mode, sync chips, and lock banners gate solely on `VaultCapabilities` and `VaultBackend::collab().is_some()`, while `patch_note` degrades cleanly to atomic local CAS on Mode 1. |

---

## 6. Parity Maintenance & CI Enforcement Rules

### 6.1 Contract-First PR Rule

Any pull request that adds, modifies, renames, deprecates, or removes a user-visible capability, HTTP endpoint, MCP tool/resource/prompt, CLI command, or GUI control MUST update the specification suite **in the same PR (or prior contract PR)**:

1. **Wire contract**: Update [api/openapi.yaml](./api/openapi.yaml) and [api/mcp-contract.json](./api/mcp-contract.json) together (and [MULTIUSER_EDITING.md](./MULTIUSER_EDITING.md) for any CRDT/presence/lock change).
2. **Client surfaces**: Update [CLI_SURFACE.md](./CLI_SURFACE.md) and, when UI flows or `ui_probe` IDs change, [USER_MANAGEMENT_UI.md](./USER_MANAGEMENT_UI.md) / [MULTIUSER_EDITING.md](./MULTIUSER_EDITING.md).
3. **Parity & Difference Ledger**: Update this document (`SURFACE_PARITY.md`):
   - Add/update the capability row in Section 2 and keep the Scorecard counts in Section 1.3 exact.
   - If any surface column is not `Full`, add or link a `DIFF-GC-*`, `DIFF-HM-*`, or `DIFF-LR-*` entry justifying the delta (and never leave an undocumented gap).
4. **Obsidian compatibility**: If external Obsidian workflow coverage or verified real-window checks change, update [docs/PARITY.md](../PARITY.md) per `AGENTS.md`.

### 6.2 Automated CI Parity Gate

CI MUST run a fast, deterministic contract-parity verification check (e.g., `scripts/check_surface_parity.py` invoked alongside `cargo fmt --check` and `cargo clippy`) that parses `openapi.yaml`, `mcp-contract.json`, `CLI_SURFACE.md`, and `SURFACE_PARITY.md` and **fails the build** on any of the following violations:

1. **OpenAPI ↔ MCP Completeness (`137` OpenAPI ops = `120` MCP tools + `17` documented deltas)**:
   - Assert exact OpenAPI inventory (`101` paths, `137` operations: `125` `/v1/*` + `4` `/.well-known/*` + `5` `/oauth/*` + `3` `/mcp`), exact MCP tool count (`120` tools: `93` `always` + `9` `auth_enabled_only` + `18` `auth_and_admin_only`), and exact SSE event count (`24` canonical SSE events = `23` mapped MCP server-event notifications + `heartbeat`).
   - Every `/v1/*` operation in `openapi.yaml` MUST either map 1:1 to an MCP tool in `mcp-contract.json` (`http_mapping.method` + `http_mapping.path` + `operation_id`) OR be explicitly listed in an allowlisted `DIFF-HM-*` entry in `SURFACE_PARITY.md` (`GET /v1/health`, `POST /v1/me/password`, `GET /v1/vaults/{vault_id}/events`, `POST /v1/vaults/{vault_id}/workspaces`, `GET /v1/vaults/{vault_id}/collab/ws` — plus the `4` `/.well-known/*`, `5` `/oauth/*`, and `3` `/mcp` transport ops = **17** total explicitly documented unmapped HTTP operations).
   - Every MCP tool's `http_mapping` MUST reference a valid `(method, path, operationId)` in `openapi.yaml`.
   - Security boundary guard: `POST /v1/me/password` MUST NOT be exposed as an MCP tool, and no MCP tool schema (including `account_me_update`) may accept self-service password-change parameters.
2. **OpenAPI ↔ CLI Completeness**:
   - Every `/v1/*` operation in `openapi.yaml` MUST appear in [CLI_SURFACE.md](./CLI_SURFACE.md) (or cite an explicit `DIFF-GC-*` entry).
3. **Matrix & Ledger Integrity (`SURFACE_PARITY.md`)**:
   - Every cell in Section 2 whose status is `Adapted`, `Partial`, or `N/A (Surface-Intrinsic)` MUST reference at least one existing `DIFF-GC-*`, `DIFF-HM-*`, or `DIFF-LR-*` ID in its `Notes / Diff ID` column.
   - Every `DIFF-*` ID referenced in Section 2 MUST be defined in Sections 3–5, with no duplicate or orphaned ledger IDs.
   - Every row count and `F / A / P / N` breakdown in the Section 1.3 Scorecard Table MUST match the exact rows of Section 2 across all 16 domains.

### 6.3 Cross-Surface Runtime Verification Gates

Per `AGENTS.md` and [docs/VERIFYING.md](../VERIFYING.md), parity claims require real execution against disposable copies of `demo-vault/` (never real user vaults or profiles):

| Layer | Mandatory Verification Suite | Parity Guarantee |
| :--- | :--- | :--- |
| **Shared Client Seam** | `cargo test -p rustidian-client` (single trait conformance suite executed identically against `LocalClient` and `RemoteClient` over UDS & HTTPS, including `patch_note`, `CollabClient`, advisory locks, and zero-overhead `LocalClient::collab().is_none()`) | Guarantees Local Embedded, Local Daemon, and Remote Server uphold identical byte-exact Markdown, CAS, link-rewriting, trash, recovery, search, and collaborative semantics. |
| **HTTP, WebSocket & OAuth 2.1** | `cargo test -p rustidian-server` (OpenAPI 137-op response/error schema validation, 17 RFC 9457 codes including `423 locked` & `409 collab_limit_reached`, `If-Match`/`412`, 24 SSE events with `Last-Event-ID` & `vault.resync_required`, `rustidian.collab.v1` WS CRDT convergence, external-FS ingestion, compaction rebase, Excalidraw CRDT, mid-session revocation, and PKCE/DCR/CIMD/refresh-reuse/RBAC/ACL matrix) | Guarantees normative `/v1/*`, `/.well-known/*`, `/oauth/*`, and `rustidian.collab.v1` conformance and fail-closed authorization. |
| **MCP (`/mcp` & `stdio`)** | MCP contract conformance suite validating all 120 tools, 5 static resources, 14 resource templates, 5 prompts, 23 mapped server-event notifications, `Origin` defense, `isError` ProblemDetails recovery (including `locked` & `collab_limit_reached`), structured `lock_id` forwarding, dynamic `tools/list` filtering, `POST /v1/me/password` exclusion, and `stdio` stdout framing | Guarantees HTTP ↔ MCP parity and Claude/ChatGPT remote connector interoperability. |
| **CLI (`rustidian-cli`)** | `crates/rustidian-cli/tests/conformance.rs` running identical command scripts across Target A (Local Embedded), Target B (Local Daemon), and Target C (Authenticated Remote Server) — including `note patch`, `note edit --merge crdt`, `collab`, `presence`, `lock`, and `admin collab` — plus `cli_compat` for desktop `rustidian` | Guarantees 100% stdout/JSON/exit-code parity across all 3 topologies and zero desktop CLI regressions. |
| **GUI (`rustidian` & `android`)** | `tests/spacing_scale.rs`, `tests/undo_input_behavior.rs`, `tests/gui_smoke.py` (all existing sections plus `--section remote-server`, `--section user-management`, and `--section collab` on exact candidate binary SHA-256), and `cargo check --manifest-path android/Cargo.toml` | Guarantees real-window behavior, two-window live CRDT convergence, per-user undo, offline WAL reconnect, Follow Mode, advisory lock banners, admin disconnect, theme/palette/narrow-viewport compliance, and zero idle-CPU regressions. |
