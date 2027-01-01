# Rustidian Client–Server Architecture Specification

**Status:** Draft (Implementation-Ready Target Architecture)  
**Edition:** Rust 2024 (`rust-version = "1.95"`)  
**Companion Specs:** [Spec Index](./README.md) · [Auth & MCP](./api/AUTH_AND_MCP.md) · [OpenAPI](./api/openapi.yaml) · [MCP Contract](./api/mcp-contract.json) · [User Management UI](./USER_MANAGEMENT_UI.md) · [CLI Surface](./CLI_SURFACE.md) · [Surface Parity](./SURFACE_PARITY.md)

---

## 1. Goals, Non-Goals & Invariants

### 1.1 Goals

1. **Preserve Local-First Portability & Everyday Speed**:
   - The default desktop and Android experience MUST remain zero-config, zero-socket, and local-first on ordinary Markdown folders, preserving sub-second cold startup and the ~98 MiB memory footprint.
2. **Backend-Blind UI and CLI**:
   - Almost all GUI modules (`src/app.rs` views, `editor_ui`, `preview`, `file_tree`, `graph_ui`, `properties_ui`, `recovery_ui`, `workspace_ui`, `file_move_ui`, `note_embed_ui`, `page_preview`, `table_ui`) and 100% of `rustidian-cli` MUST operate against a single Rust trait seam (`rustidian-client`) without branching on whether a vault is local or remote.
   - Local-only conveniences (guest files outside a vault, `Reveal in file manager`, home-directory `elsewhere` scan, local native child-process plugins) MUST be gated strictly by `VaultCapabilities`, never by `if is_remote` checks scattered through views.
3. **One Engine Across Every Surface**:
   - Vault indexing, link resolution, backlinks, frontmatter parsing, `query` blocks, Dataview `TABLE` evaluation, graph construction, guarded renames with link rewriting, note aids (templates, daily/periodic/unique/random), and file recovery MUST live once in `rustidian-core` and be shared by `LocalClient` and `rustidian-server`.
4. **Seamless Scale from Single-Folder to Multi-User Server**:
   - Support embedded local use, a single-machine daemon (concurrent GUI + CLI + local MCP sharing one index and watcher), and remote HTTPS single-user or multi-user servers (with optional OAuth 2.1, RBAC/ACLs, and remote MCP clients such as Claude and ChatGPT).
5. **Desktop and Android Parity**:
   - Desktop (Linux, macOS) and Android (`feature = "android"`) MUST share the same `rustidian-client` stack and UI code, making remote vaults a first-class workflow on mobile while keeping local Android vaults working identically.

### 1.2 Non-Goals

- **No proprietary vault format or mandatory hosted service**: vaults on both local disk and server storage remain ordinary directories of UTF-8 Markdown, text, drawings, and attachments.
- **No `.obsidian/` writes**: Rustidian continues to treat `.obsidian/*.json` as strictly read-only compatibility inputs.
- **No Obsidian JavaScript plugin runtime**: third-party JS plugins remain unsupported; native Rust plugins (Drawboard and the Sidebar SDK) evolve over the versioned serialized process boundary.
- **No CRDT / real-time multi-cursor collaborative editing in v1**: concurrent writers are coordinated via optimistic compare-and-swap (CAS) revisions and explicit conflict-copy/overwrite resolution, preserving ordinary Markdown bytes without hidden operational logs.
- **No platform parity claims without real verification**: Windows and unverified Wayland/mobile behaviors remain gated on real-window verification per `AGENTS.md`.

### 1.3 Hard Invariants (Must Never Regress)

Every topology and backend implementation MUST uphold all of the following:

| Invariant | Current Implementation Anchor | Client–Server Guarantee |
| --- | --- | --- |
| **Ordinary Markdown bytes** | `src/vault.rs`, `src/metadata.rs` | No hidden frontmatter keys, no forced line-ending rewriting, no wrapper format; byte-for-byte preservation on read and save. |
| **Read-only `.obsidian/` imports** | `src/paths.rs::read_obsidian*` (`app.json`, `appearance.json`, `file-recovery.json`, `templates.json`, `daily-notes.json`, `zk-prefixer.json`, `plugins/periodic-notes/data.json`; 64 KiB cap, no symlinks) | Performed only inside `rustidian-core` (in-process for `LocalClient`, on server for `rustidian-server`) and exposed via `VaultBackend::vault_config()`. Clients never write `.obsidian/`. |
| **Symlink rejection** | `src/vault.rs::open_vault_file` (`openat` + `O_NOFOLLOW` + `O_NONBLOCK` + regular-file check), `safe_file_path` | Enforced in `rustidian-core` for every vault read, write, rename, copy, trash, attachment read/write, and `.obsidian/` import. |
| **NUL-byte & path-traversal rejection** | `src/paged.rs`, `src/vault.rs::safe_file_path`, `src/paths.rs::normalise` | Wire paths reject leading `/`, `..`, backslashes, control chars, and NUL bytes; text endpoints reject NUL bytes and invalid UTF-8. |
| **Atomic saves with double-checked CAS** | `src/vault.rs::PendingSave::write` (`NamedTempFile` + `persist_noclobber` / pre-temp & post-temp baseline equality + permission preservation) | Local and server writes both execute through `rustidian-core`'s atomic CAS writer, gated by `Revision` (`If-Match` / `If-None-Match`). |
| **External-change detection** | `src/watcher.rs` + `PendingSave::write` baseline check | Local `notify` and remote SSE both feed `ServerEvent`; edits made on disk outside Rustidian trigger conflict protection rather than silent overwrites. |
| **Chronological Undo/Redo** | `src/editor_ui.rs` (`TextEditState` undoer), `src/deletion_undo.rs` (high descending markers `u64::MAX - seq`), `src/table_layout.rs` (low ascending markers) | Local editor undo history stays local and synchronous, keyed by `(VaultId, VaultPath)`; deletion undo delegates physical restore through `VaultBackend::restore_trash(TrashReceipt)`. |
| **Non-blocking UI frames & zero idle CPU** | `src/app.rs` (`raw_input_hook` / `logic` / `ui`), `src/autosave.rs`, `src/paged.rs`, `egui::Context::request_repaint()` | No filesystem I/O, SQLite/redb access, or network I/O ever executes on the UI thread. |

---

## 2. Deployment Topologies

Rustidian supports three deployment topologies using the exact same `rustidian-core` engine and `rustidian-client` traits.

### Mode 1: Local Embedded (Default Desktop & Android)

- **Process model**: Single process (`rustidian` desktop binary or Android `NativeActivity`). Zero network sockets, zero auth overhead, zero HTTP serialization.
- **Wiring**: `LocalClient` owns `rustidian-core` directly, dispatching indexing, saves, renames, trash, recovery (`redb`), and `notify` watching onto dedicated worker threads—identical in latency and memory profile (~98 MiB, sub-second startup) to the current architecture.
- **Capabilities**: Full local desktop capabilities (`guest_files`, `reveal_in_file_manager`, `local_trash_restore`, `external_html_browser`, `native_plugins`, `elsewhere_scan` on desktop; platform-appropriate subset on Android).

### Mode 2: Local Daemon

- **Process model**: `rustidian-server` runs locally per user, listening on a Unix domain socket (e.g., `$XDG_RUNTIME_DIR/rustidian/server.sock` with `0600` permissions) or loopback TCP (`127.0.0.1:<port>` with `auth_mode = none` or `auth_mode = oauth2-embedded` with Personal Access Tokens).
- **Purpose**: Enables concurrent GUI windows, `rustidian-cli` invocations, and local MCP clients (via Streamable HTTP `/mcp` or `rustidian-server --stdio` proxying to the daemon) to share **one** vault index, **one** set of OS `inotify`/FSEvents watches (avoiding watch-limit exhaustion on large vaults), **one** `redb` recovery database, and serialized atomic writes.
- **Capabilities**: Server-side trash/restore, real-time SSE events, recovery history; desktop GUI may optionally retain local-only conveniences (e.g., `reveal_in_file_manager` if the daemon advertises a verified local filesystem mapping on the same host, or disable them cleanly when treated as an opaque daemon).

### Mode 3: Remote Server

- **Process model**: `rustidian-server` runs on a remote host behind TLS/HTTPS (direct rustls or reverse proxy), configured in either:
  - **Built-in OAuth 2.1 mode** (`auth_mode = oauth2-embedded`, with OAuth 2.1 AS/RS, PKCE, Dynamic Client Registration/CIMD, Personal Access Tokens, single- or multi-user accounts, RBAC roles, per-vault ACL grants, and audit log), or
  - **External IdP mode** (`auth_mode = oauth2-external`, delegating OAuth 2.1/OIDC sign-in to an external identity provider while supporting Personal Access Tokens, RBAC roles, per-vault ACL grants, and audit log).
- **Clients**: Desktop GUI, Android GUI, `rustidian-cli`, and remote MCP clients (Claude, ChatGPT, custom agents) all connect over HTTPS (`/v1/*` + `/mcp`).
- **Capabilities**: `realtime_events`, `recovery_history`, `multi_user` (when enabled); local-filesystem capabilities (`guest_files`, `reveal_in_file_manager`, `local_trash_restore`, `elsewhere_scan`) are `false`, while server-backed trash restore and host-mediated Drawboard exports work seamlessly.

### Topology Comparison

| Dimension | Mode 1: Local Embedded | Mode 2: Local Daemon | Mode 3: Remote Server |
| --- | --- | --- | --- |
| **Client Impl** | `LocalClient` | `RemoteClient` (UDS / loopback HTTP) | `RemoteClient` (HTTPS) |
| **Auth Mode** | `AuthMode::None` | `AuthMode::None` (UDS `0600`) or `AuthMode::OAuth2Embedded` (with PATs) | `AuthMode::OAuth2Embedded` or `AuthMode::OAuth2External` (both support PATs) |
| **Vault Watcher** | In-process `notify::Watch` | Shared daemon `notify::Watch` | Server `notify::Watch` + mutation broker |
| **Event Transport** | In-process channel (`ServerEvent`) | SSE over UDS / loopback (`ServerEvent`) | SSE over HTTPS with `Last-Event-ID` |
| **Recovery DB (`redb`)** | Local XDG state dir | Server state dir (single writer) | Server state dir (per-vault, single writer) |
| **MCP Access** | N/A (switch to Mode 2 for local MCP) | Local `/mcp` or `stdio` bridge | Remote `/mcp` (OAuth 2.1) |
| **Desktop/Android Footprint** | ~98 MiB, sub-second cold start | Thin GUI + shared daemon index | Thin GUI + local bounded cache |

---

## 3. Target Cargo Workspace & Crate Dependency Graph

The repository evolves from `[workspace] members = ["android"]` with a monolithic root crate into a clean 6-layer workspace where pure protocol types, core vault logic, client abstraction, server, CLI, and GUI have strictly enforced one-way dependencies.

```mermaid
flowchart TD
    proto["crates/rustidian-protocol (DTOs, IDs, ProblemDetails, ServerEvent, Capabilities)"]
    core["crates/rustidian-core (Vault engine, Markdown, Metadata, Query, Dataview, Graph, Recovery, Ops)"]
    client["crates/rustidian-client (ServerClient, VaultBackend, LocalClient, RemoteClient, Cache)"]
    server["crates/rustidian-server (HTTP /v1/*, SSE, MCP /mcp & stdio, OAuth 2.1, RBAC/ACL, Audit)"]
    cli["crates/rustidian-cli (Backend-blind CLI binary)"]
    gui["rustidian (Desktop GUI, eframe/egui, ClientBridge, Plugins)"]
    android["android (Android NativeActivity cdylib)"]
    draw["rustidian-drawing-plugin (Independent Drawboard executable)"]

    core --> proto
    client --> proto
    client --> core
    server --> proto
    server --> core
    cli --> proto
    cli --> client
    gui --> proto
    gui --> client
    android --> gui
    draw --> proto
```

### Crate Responsibilities & Module Mapping

#### 1. `crates/rustidian-protocol`
- **Dependencies**: `serde`, `serde_json`, `chrono` (time types only). **Zero** `egui`, `eframe`, `notify`, `redb`, `tokio`, or filesystem I/O dependencies.
- **Contents**:
  - Typed identifiers: `ServerId`, `VaultId`, `UserId`, `MutationId`, `TrashReceiptId`, `VaultPath` (validated normalized UTF-8 relative path).
  - Concurrency tokens: `Revision` (opaque ETag/content revision).
  - Discovery & capability contracts: `ServerCapabilities`, `VaultCapabilities`, `AuthMode`, `PrincipalInfo`.
  - Wire DTOs matching [api/openapi.yaml](./api/openapi.yaml): `VaultSummary`, `VaultListingDto`, `NoteSummary`, `NoteDocumentDto`, `NodeTimestamps`, `SaveNoteRequest`, `SaveNoteResult`, `ConflictResolution`, `RenamePlanDto`, `RenameOutcomeDto`, `TrashReceipt`, `TrashEntryDto`, `QueryResultDto`, `DataviewOutcomeDto`, `GraphDto`, `GraphFacetsDto`, `RecoveryVersionDto`, `RecoveryConfigDto`, `WorkspaceEntryDto`, `BookmarkDto`, `UserProfileDto`, `Admin*Dto`.
  - `ProblemDetails` (RFC 9457 error payload with machine-readable `type`, `status`, `title`, `detail`, `code`, and structured conflict/validation extensions; `412 Precondition Failed` for CAS `revision_mismatch`, `409 Conflict` for non-precondition domain conflicts, and `501 Not Implemented` for `auth_disabled` / `capability_unsupported`).
  - `ServerEvent` & `EventEnvelope { id: String, event: ServerEvent, vault_id: VaultId, vault_revision: u64, timestamp: DateTime<Utc>, mutation_id: Option<MutationId> }`.
  - Versioned plugin protocol types (`plugin_protocol` v4 asset/export RPC messages).

#### 2. `crates/rustidian-core`
- **Dependencies**: `rustidian-protocol`, `walkdir`, `pulldown-cmark`, `notify`, `nucleo-matcher`, `rustix`, `serde-saphyr`, `regex`, `tempfile`, `redb`, `imara-diff`, `htmd`, `percent-encoding`, `base64`, `fastrand`, `chrono`, `trash` (non-Android). **Zero** `egui`/`eframe`/`epaint`/`resvg`/HTTP dependencies.
- **Migrated from current `src/`**:
  - `vault.rs` (split into filesystem engine + immutable `VaultSnapshot` builder, removing `egui::Context` from `Document::request_contents` and `paged::prefetch`)
  - `operations.rs` (guarded rename/move/copy/duplicate/trash + link rewriting)
  - `paths.rs`, `metadata.rs`, `structure.rs`, `search.rs`, `query.rs`, `dataview.rs`
  - `graph.rs` (core graph model + facet extraction; layout math stays pure or in core)
  - `note_aids.rs` (templates, daily, periodic, unique, random)
  - `recovery.rs`, `recovery_capture.rs` (`redb` history store & coalescing recorder)
  - `bookmarks.rs`, `explorer_order.rs`, `workspaces.rs`, `frecency.rs`, `home_note.rs`
  - `editor.rs`, `tables.rs`, `folding.rs`, `callouts.rs`, `math.rs`, `inline_style.rs`, `highlight.rs`, `html_layout.rs`, `html_import.rs`, `excalidraw.rs`, `assets.rs` (pure Markdown image/media parsing without `file://` assumptions)
  - `url_scheme.rs`, `vaults.rs`, `watcher.rs`, `elsewhere.rs`, `paged.rs` (headless streaming reader without `egui::Context` coupling), `commands.rs`, `navigation.rs`, `tab.rs`

#### 3. `crates/rustidian-client`
- **Dependencies**: `rustidian-protocol`, `rustidian-core` (optional feature `local`, enabled by default; thin remote-only builds can disable `local`), `reqwest` / `hyper` + `rustls` (feature `remote`, enabled by default), `tokio` (runtime encapsulated internally behind traits/bridges).
- **Contents**:
  - Trait seam: `ServerClient`, `VaultBackend`, `AssetProvider`, `HistoryClient`, `ProfileClient`, `AccountClient`, `AdminClient`, `EventStream`.
  - `VaultIdentity` and `Arc<VaultSnapshot>` snapshot management.
  - `LocalClient` & `LocalVaultBackend`: wraps `rustidian-core` with background worker threads, zero network sockets, local `redb` recovery, local XDG Trash restore, local `notify` watcher mapped directly to `ServerEvent`.
  - `RemoteClient` & `RemoteVaultBackend`: HTTP/2 + SSE client speaking `/v1/*`, `ETag`/`If-Match` CAS, `Last-Event-ID` reconnection, OAuth 2.1 token refresh, bounded LRU read cache (attachments + metadata), and explicit offline policy (Section 4.5).
  - `ClientRegistry`: manages configured local and remote servers (`servers.json` / migrated `vaults.json`).

#### 4. `crates/rustidian-server`
- **Binary & Library**: `rustidian-server` binary (HTTP/SSE/MCP server, `rustidian-server --stdio` MCP stdio transport, and `admin` bootstrap helpers) plus reusable library for integration tests.
- **Dependencies**: `rustidian-protocol`, `rustidian-core`, `axum`, `tokio`, `tower-http`, `rustls`, `redb` / `sqlite` (server catalog, users, RBAC/ACL grants, OAuth 2.1 tokens/clients, audit log).
- **Contents**:
  - REST API `/v1/*` implementing [api/openapi.yaml](./api/openapi.yaml).
  - Real-time SSE broker (`GET /v1/vaults/{vault_id}/events`) merging per-vault `notify` file watcher events and API mutation events into monotonic `EventEnvelope` streams with a bounded ring buffer for `Last-Event-ID` replay.
  - MCP Streamable HTTP endpoint (`/mcp`) and `stdio` transport implementing [api/mcp-contract.json](./api/mcp-contract.json).
  - Optional Auth/OAuth 2.1 AS/RS, RBAC, vault ACLs, and audit store implementing [api/AUTH_AND_MCP.md](./api/AUTH_AND_MCP.md).
  - Server-side per-vault `.trash` store (stored under server state, never polluting vault Markdown folders) supporting `TrashReceipt` restore and TTL pruning.

#### 5. `crates/rustidian-cli`
- **Binary**: `rustidian-cli`.
- **Dependencies**: `rustidian-protocol`, `rustidian-client`, `clap`. **Never** depends on `rustidian-core` directly for vault operations (uses `LocalClient` for local folder targets and `RemoteClient` for daemon/remote URLs).
- **Contents**: Full backend-blind CLI per [CLI_SURFACE.md](./CLI_SURFACE.md).

#### 6. Root `rustidian` (+ `android`, `rustidian-drawing-plugin`, Cargo `feature = "sidebar-sdk"`)
- **Dependencies**: `rustidian-protocol`, `rustidian-client`, `egui`, `eframe`, `epaint`, `egui_commonmark`, `egui_extras`, `image`, `syntect`, `two-face`, `ratex-*`, `mermaid-rs-renderer`, `resvg`, OS platform crates. Note: `sidebar-sdk` is a Cargo feature (`feature = "sidebar-sdk"`) on the root `rustidian` crate, not a separate workspace crate.
- **Contents**:
  - `ClientBridge` (non-blocking egui adapter over `ServerClient` / `VaultBackend`).
  - All native views (`app.rs`, `editor_ui.rs`, `preview.rs`, `file_tree.rs`, `graph_ui.rs`, `properties_ui.rs`, `recovery_ui.rs`, `workspace_ui.rs`, `file_move_ui.rs`, `note_embed_ui.rs`, `page_preview.rs`, `table_ui.rs`, `settings_ui.rs`, `image_view.rs`, `media_ui.rs`, `excalidraw_ui.rs`, plus new server/auth/admin views from [USER_MANAGEMENT_UI.md](./USER_MANAGEMENT_UI.md)).
  - `android` workspace member continues compiling the shared library with `feature = "android"`.

---

## 4. The Rust Trait Seam

### 4.1 Why the Current `Vault` Struct Must Be Split

Today, `src/vault.rs::Vault` conflates **three separate responsibilities** in one `Clone`able struct:

1. **In-Memory Read Snapshot**: `notes: Vec<Note>`, `attachments: Vec<PathBuf>`, `folders: Vec<PathBuf>`, `paths: HashMap<PathBuf, usize>`, `names: HashMap<String, Vec<usize>>`, `incoming: OnceLock<...>`, `revision: u64`, `content_indexed: bool`, `busy_notes: Vec<PathBuf>`.
2. **Local Filesystem Handle**: `pub root: PathBuf`, `open_vault_file`, `safe_file_path`, `PendingSave::write`, `resolve_save_conflict`, `trash_entry`, `plan_rename`/`begin_rename`/`finish_link_updates`, `read_obsidian`.
3. **Opaque Identity Key for Caches & State**: `&vault.root` is passed throughout the UI as a `Hash`/`Eq` key for egui temporary storage, undo history, sessions, workspaces, deletion records, and dataview caches.

#### Real Coupling Audit in the Current Codebase

| File | Current Coupling to `vault.root` / Local Disk | Replacement Under the Trait Seam |
| --- | --- | --- |
| `src/app.rs` | Opens vaults by `PathBuf`; calls `paths::read_obsidian(&vault.root, ...)`; spawns `notify::Watch::new(&vault.root, ...)`; calls `recovery::History::open(&vault.root)`, `workspaces::Workspaces::open(&vault.root)`, `home_note::save(&vault.root, ...)`, `elsewhere::Index::start(..., vault.root.clone(), ...)`; passes `&vault.root` to `editor_ui::*`, `explorer_selection::vault`, `vault_manager`, and `vault.root.join(&path)`. | Holds `ServerClient`, `VaultIdentity`, `Arc<VaultSnapshot>`, and `ClientBridge`. All reads/writes/configs/events flow through `VaultBackend` + `ProfileClient`; local-only actions (`elsewhere`, `reveal_in_file_manager`, guest files) check `identity.capabilities`. |
| `src/app_storage.rs` | `DetachedSave`, `AfterSave`, `ConflictSave`, and `Copying` store `root: PathBuf` to guard against vault switches; calls `vault.prepare_save(&document)` and spawns `vault.resolve_save_conflict(&draft, copy)` on a thread. | Guards jobs by `VaultId` + `generation: u64`; submits saves and conflict resolutions through `ClientBridge` → `VaultBackend::save_note` / `resolve_conflict`. |
| `src/app_rename.rs` | Clones the entire `Vault` struct into a `rustidian-rename` worker thread; runs `vault.plan_rename`, `vault.begin_rename`, `vault.finish_link_updates`, and `vault.open_document`; replaces `self.vault` on completion. | Calls `VaultBackend::plan_rename` → `execute_rename` → `finish_link_updates` via `ClientBridge`; receives updated `VaultSnapshot` diff + reopened `NoteDocument` payloads. |
| `src/deletion_undo.rs` | Stores `Deletion { root: PathBuf, ... }`; spawns `rustidian-trash` calling `worker_vault.trash_entry(&original)` and scanning Linux XDG `.trashinfo` files + `fs::Metadata` inode identity; restores via `restore_entry(&record.root, entry)`; keys editor history by `&vault.root`. | Stores `Deletion { vault_id: VaultId, receipt: TrashReceipt, ... }`; calls `VaultBackend::trash_entries` and `VaultBackend::restore_trash(receipt)`. Local backend implements Linux XDG `.trashinfo` tracking; remote backend restores from server trash. |
| `src/graph_ui.rs` | `chronology()` calls `std::fs::metadata(source.root.join(&graph.nodes[node].path))` to obtain `created`/`modified` timestamps for timeline playback. | Reads pre-populated `NodeTimestamps` (`created_ms`, `modified_ms`) from `VaultSnapshot` (populated during local index walk or returned by server listing/index). Zero `std::fs` calls in `graph_ui.rs`. |
| `src/note_embed_ui.rs` | Reads `vault.notes` directly and calls `resolve_outside()` which walks parent directories on disk looking for `.obsidian` for guest-tab embeds. | Reads `VaultSnapshot` for in-vault notes (with on-demand `VaultBackend::read_note` fallback when not yet cached); `resolve_outside()` is gated behind `VaultCapabilities::guest_files`. |
| `src/recovery_ui.rs` | Holds `rustidian::recovery::History` (a `redb` file path) directly; checks `vault.root.join(path).try_exists()` to detect deleted notes. | Consumes `HistoryClient` through `ClientBridge`; checks note existence via `VaultSnapshot::contains_note(path)` / `VaultBackend::read_note`. |
| `src/editor_ui.rs` | Keys `Histories` temp state by `histories(&vault.root)` (`PathBuf`); drag-drop checks `file.path().strip_prefix(&vault.root)`. | Keys `Histories` by `VaultId`; drag-drop imports external OS files through `VaultBackend::import_attachment` when not already an internal path. |
| `src/preview.rs` & `src/image_view.rs` | `preview.rs` keys Dataview cache on `&vault.root`, calls `record_document_edit(..., &vault.root, ...)`, and resolves images/videos via `assets::image_uri` / `video_uri` emitting `file://` URLs; `image_view.rs` loads `format!("file://{}", absolute.display())`. | Keys caches and edit hooks by `VaultId`; resolves images, videos, and embeds through `AssetProvider` returning cached `bytes://` URIs / handles. |
| `src/workspace_ui.rs` | Calls `rustidian::workspaces::Workspaces::open(&vault.root)` synchronously on disk from the UI manager. | Loads, saves, and deletes named layouts through `ClientBridge` → `VaultBackend::list_workspaces` / `save_workspace` / `delete_workspace`. |
| `src/session.rs` | Saves `<hash(vault.root)>.json` mixing device-local tabs/scrolls with vault-level bookmarks/explorer order/table layouts and user-level appearance/palette/fonts; calls `vault.deferred_guest` / `vault.deferred_tab`. | Splits state cleanly across Ownership Matrix tiers (Section 5); local device session file is keyed by `(ServerId, VaultId)`. |
| `src/excalidraw_ui.rs` | `show(..., root: &Path, ...)` writes exported PNG/SVG/excalidraw/library files directly into `root` via `unique_export_path(root, ...)` and reads/writes `drawing-library.excalidrawlib` directly from XDG state. | Receives `VaultId` + host RPC handle (Section 7.1) for vault exports, image imports, and synced drawing library persistence. |

---

### 4.2 Concrete Rust Type & Trait Definitions

All traits below target Rust 2024. Async trait methods use `BoxFuture<'a, Result<T, ClientError>>` (or RPITIT on concrete/non-dyn traits and boxed futures on `dyn`-dispatched traits) so `Box<dyn ServerClient>` and `Box<dyn VaultBackend>` are object-safe and runtime-agnostic.

#### Identity, Capabilities & Revision Types (`rustidian-protocol`)

```rust
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Stable identifier for a configured backend endpoint.
/// For Local Embedded mode this is a deterministic sentinel (`ServerId::local()`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ServerId(pub String);

/// Stable identifier for a vault within a server.
/// Locally derived from canonical path hash or local registry UUID; remotely assigned by server.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct VaultId(pub String);

/// Validated, normalized UTF-8 vault-relative POSIX path (no leading `/`, no `..`, no NUL).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct VaultPath(String);

/// Opaque compare-and-swap revision token (e.g. SHA-256 content digest or monotonic version).
/// Maps directly to HTTP `ETag` / `If-Match` / `If-None-Match`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Revision(pub String);

/// Client-generated idempotency & self-save deduplication token.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MutationId(pub String);

/// Authentication mode enforced by the server.
/// Personal Access Tokens (`rstd_pat_...`) are supported inside both OAuth modes
/// (`OAuth2Embedded` and `OAuth2External`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthMode {
    None,
    #[serde(rename = "oauth2-embedded")]
    OAuth2Embedded,
    #[serde(rename = "oauth2-external")]
    OAuth2External,
}

/// Server discovery and limits contract matching `openapi.yaml`'s `CapabilitiesResponse`
/// (`GET /v1/capabilities`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerCapabilities {
    pub version: String,
    pub api_version: String,
    pub auth_mode: AuthMode,
    pub issuer: Option<String>,
    pub mcp_protocol_versions: Vec<String>,
    pub features: ServerFeatures,
    pub limits: ServerLimits,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerFeatures {
    pub oauth_dcr: bool,
    pub oauth_cimd: bool,
    pub sse_events: bool,
    pub file_recovery: bool,
    pub dataview_table: bool,
    pub excalidraw: bool,
    pub html_import: bool,
    pub paged_large_files: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerLimits {
    pub max_note_bytes: u64,
    pub max_attachment_bytes: u64,
    pub paged_threshold_bytes: u64,
    pub default_page_bytes: u64,
    pub max_list_limit: u32,
    pub sse_replay_buffer: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultCapabilities {
    /// Opening files outside the vault as guest tabs (local desktop only).
    pub guest_files: bool,
    /// Revealing a file/folder in the OS file manager (local desktop only).
    pub reveal_in_file_manager: bool,
    /// Restoring deleted items from the OS Trash (local) vs server trash.
    pub local_trash_restore: bool,
    /// Opening standalone `.html` files directly in the local browser without temp staging.
    pub external_html_browser: bool,
    /// Running local native child-process plugins (Drawboard, Sidebar SDK).
    pub native_plugins: bool,
    /// Scanning the local home directory (`elsewhere`) in Quick Open.
    pub elsewhere_scan: bool,
    /// Server supports multiple users, roles, and per-vault ACL grants.
    pub multi_user: bool,
    /// Authentication mode enforced by the server.
    pub auth_mode: AuthMode,
    /// Real-time change events (local `notify` or remote SSE).
    pub realtime_events: bool,
    /// File recovery version history is available for this vault.
    pub recovery_history: bool,
    /// Current principal's effective write permission on this vault.
    pub can_write: bool,
    /// Current principal can manage vault ACLs / server admin endpoints.
    pub can_admin: bool,
}

/// Replaces `&vault.root` everywhere as cache, undo, session, workspace, bookmark,
/// explorer-selection, and frecency identity key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultIdentity {
    pub id: VaultId,
    pub name: String,
    pub server_id: ServerId,
    pub capabilities: VaultCapabilities,
}
```

#### Immutable `VaultSnapshot` (Zero-I/O Synchronous UI Rendering)

```rust
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeTimestamps {
    pub created_ms: Option<i64>,
    pub modified_ms: Option<i64>,
    pub size_bytes: u64,
}

#[derive(Clone, Debug)]
pub struct NoteEntry {
    pub path: VaultPath,
    pub revision: Option<Revision>,
    pub text: Option<Arc<str>>,       // None during Phase 1 (path-only listing)
    pub aliases: Arc<[String]>,
    pub tags: Arc<[String]>,
    pub timestamps: NodeTimestamps,
    folded: OnceLock<String>,         // Lazily computed lowercase text for instant search
}

/// Immutable, `Arc`-shared snapshot installed atomically on the UI thread.
/// Every synchronous egui render pass reads strictly from `&VaultSnapshot`—never disk or network.
#[derive(Debug)]
pub struct VaultSnapshot {
    pub identity: VaultIdentity,
    pub snapshot_revision: u64,
    pub content_indexed: bool,
    pub notes: Vec<Arc<NoteEntry>>,
    pub attachments: Vec<VaultPath>,
    pub folders: Vec<VaultPath>,
    pub busy_notes: Vec<VaultPath>,
    pub timestamps: HashMap<VaultPath, NodeTimestamps>, // Notes + attachments for graph chronology
    pub warnings: Vec<String>,
    paths: HashMap<VaultPath, usize>,
    names: HashMap<String, Vec<usize>>,
    incoming: OnceLock<HashMap<VaultPath, Vec<usize>>>,
}

impl VaultSnapshot {
    pub fn revision(&self) -> u64 { self.snapshot_revision }
    pub fn content_indexed(&self) -> bool { self.content_indexed }
    pub fn contains_note(&self, path: &VaultPath) -> bool { self.paths.contains_key(path) }
    pub fn note(&self, path: &VaultPath) -> Option<&NoteEntry> { /* O(1) lookup */ }
    pub fn resolve_link(&self, from: &VaultPath, target: &str) -> Option<VaultPath> { /* pure */ }
    pub fn resolve_attachment(&self, from: &VaultPath, target: &str) -> Option<VaultPath> { /* pure */ }
    pub fn backlinks(&self, target: &VaultPath) -> Vec<LinkedMention> { /* pure, lazy OnceLock */ }
    pub fn file_matcher(&self) -> FileMatcher { /* pure nucleo-matcher index */ }
}
```

#### `AssetProvider` Trait (Eliminating `file://` + `vault.root.join(...)`)

```rust
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AssetState {
    /// Bytes ready to feed into `egui::Image::from_bytes` or `bytes://rustidian/...` URI.
    Ready(Arc<AssetBlob>),
    /// Fetch in progress; `egui::Context::request_repaint()` will fire on completion.
    Loading,
    /// Asset missing, denied, or unsupported.
    Missing(String),
}

#[derive(Clone, Debug)]
pub struct AssetBlob {
    pub uri: String,          // Stable `bytes://rustidian/<vault_id>/<path>@<rev>` URI
    pub mime: String,
    pub bytes: Arc<[u8]>,
    pub revision: Revision,
}

/// Abstracts image, video, embed, and data-URI resolution for `preview.rs`,
/// `image_view.rs`, `editor_ui.rs`, `note_embed_ui.rs`, and `media_ui.rs`.
pub trait AssetProvider: Send + Sync {
    /// Non-blocking poll for egui frame rendering. Starts an async fetch on cache miss
    /// and invokes the registered repaint wake callback when bytes arrive.
    fn poll_asset(
        &self,
        vault_id: &VaultId,
        path: &VaultPath,
    ) -> AssetState;

    /// Resolve a Markdown/wiki target relative to `from` into a normalized `VaultPath`
    /// or safe external/data URI, never exposing host `file://` paths for remote vaults.
    fn resolve_target(
        &self,
        snapshot: &VaultSnapshot,
        from: &VaultPath,
        target: &str,
    ) -> ResolvedAssetTarget;

    /// Provide a playable local path or authenticated stream URL for external video handoff
    /// (local file path on LocalClient; temp-staged or signed URL on RemoteClient).
    fn prepare_external_media(
        &self,
        vault_id: &VaultId,
        path: &VaultPath,
    ) -> BoxFuture<'_, Result<ExternalMediaHandle, ClientError>>;

    /// Evict cached bytes when a `ServerEvent::AttachmentUpserted` or `AttachmentDeleted` arrives.
    fn invalidate(&self, vault_id: &VaultId, path: &VaultPath);
}
```

#### `ServerClient`, `VaultBackend`, `HistoryClient`, `ProfileClient`, `AccountClient`, `AdminClient`

```rust
pub type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// Top-level session to either the embedded local engine, a local daemon, or a remote server.
pub trait ServerClient: Send + Sync {
    fn server_id(&self) -> &ServerId;
    fn capabilities(&self) -> BoxFuture<'_, Result<ServerCapabilities, ClientError>>;
    fn whoami(&self) -> BoxFuture<'_, Result<Option<PrincipalInfo>, ClientError>>;

    fn list_vaults(&self) -> BoxFuture<'_, Result<Vec<VaultSummary>, ClientError>>;
    fn create_vault(
        &self,
        req: CreateVaultRequest,
    ) -> BoxFuture<'_, Result<VaultSummary, ClientError>>;
    fn open_vault(
        &self,
        vault_id: &VaultId,
    ) -> BoxFuture<'_, Result<Box<dyn VaultBackend>, ClientError>>;

    fn profile(&self) -> &dyn ProfileClient;
    /// Returns `None` when `auth_mode == AuthMode::None` or caller is unauthenticated.
    fn account(&self) -> Option<&dyn AccountClient>;
    /// Returns `None` when `auth_mode == AuthMode::None` or caller lacks admin privileges.
    fn admin(&self) -> Option<&dyn AdminClient>;
    fn assets(&self) -> Arc<dyn AssetProvider>;

    /// Resolve an `obsidian://` or `rustidian://` URI to a vault + path + optional heading.
    fn resolve_uri(
        &self,
        uri: &str,
    ) -> BoxFuture<'_, Result<ResolvedAppUri, ClientError>>;
}

/// Command-driven vault engine shared identically by LocalClient and RemoteClient.
pub trait VaultBackend: Send + Sync {
    fn identity(&self) -> &VaultIdentity;

    // --- Two-phase startup sync & real-time event stream ---
    /// Phase 1 emits a fast path-only `VaultSnapshot` (`content_indexed = false`);
    /// Phase 2 streams progress and completes with full content & metadata snapshot.
    fn start_sync(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<SyncStream, ClientError>>;

    /// Subscribe to real-time vault mutations (local `notify` or remote SSE).
    fn subscribe_events(
        &self,
        last_event_id: Option<&str>,
    ) -> BoxFuture<'_, Result<EventStream, ClientError>>;

    // --- Note reading & paged streaming ---
    fn read_note(&self, path: &VaultPath) -> BoxFuture<'_, Result<NoteDocument, ClientError>>;
    /// Streams an initial 16 KiB preview for files above 256 KiB before delivering the full baseline.
    fn read_note_paged(
        &self,
        path: &VaultPath,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<PagedNoteStream, ClientError>>;

    // --- Atomic CAS saving & conflict resolution ---
    fn save_note(
        &self,
        req: SaveNoteRequest, // path, text, expected_revision: Option<Revision>, mutation_id
    ) -> BoxFuture<'_, Result<SaveNoteResult, ClientError>>;

    fn resolve_conflict(
        &self,
        req: ResolveConflictRequest, // path, text, resolution: ConflictResolution::Copy | Overwrite
    ) -> BoxFuture<'_, Result<NoteDocument, ClientError>>;

    // --- Creation, duplication, copy, rename & move ---
    fn create_note(
        &self,
        req: CreateNoteRequest, // folder, optional title/name, initial text
    ) -> BoxFuture<'_, Result<NoteDocument, ClientError>>;
    fn create_folder(&self, path: &VaultPath) -> BoxFuture<'_, Result<VaultPath, ClientError>>;
    fn create_drawing(
        &self,
        folder: &VaultPath,
        name: Option<&str>,
    ) -> BoxFuture<'_, Result<NoteDocument, ClientError>>;
    fn duplicate_entry(
        &self,
        source: &VaultPath,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<VaultPath, ClientError>>;
    fn copy_entry(
        &self,
        source: &VaultPath,
        target_parent: &VaultPath,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<VaultPath, ClientError>>;

    fn plan_rename(
        &self,
        from: &VaultPath,
        to: &VaultPath,
    ) -> BoxFuture<'_, Result<RenamePlanDto, ClientError>>;
    fn execute_rename(
        &self,
        plan_token: &str,
        update_links: bool,
    ) -> BoxFuture<'_, Result<RenameExecutionResult, ClientError>>;
    fn move_entries(
        &self,
        sources: &[VaultPath],
        target_folder: &VaultPath,
        update_links: bool,
    ) -> BoxFuture<'_, Result<MoveEntriesResult, ClientError>>;
    fn finish_link_updates(
        &self,
        pending_token: &str,
    ) -> BoxFuture<'_, Result<RenameOutcomeDto, ClientError>>;

    // --- Trash & Undoable Restore ---
    fn trash_entries(
        &self,
        paths: &[VaultPath],
    ) -> BoxFuture<'_, Result<TrashReceipt, ClientError>>;
    fn restore_trash(
        &self,
        receipt: &TrashReceipt,
    ) -> BoxFuture<'_, Result<TrashRestoreResult, ClientError>>;
    fn list_trash(&self) -> BoxFuture<'_, Result<Vec<TrashEntryDto>, ClientError>>;

    // --- Attachments & HTML Import ---
    fn import_attachment(
        &self,
        req: ImportAttachmentRequest,
    ) -> BoxFuture<'_, Result<VaultPath, ClientError>>;
    fn read_attachment(
        &self,
        path: &VaultPath,
    ) -> BoxFuture<'_, Result<AttachmentBytes, ClientError>>;
    fn import_html(
        &self,
        req: ImportHtmlRequest,
    ) -> BoxFuture<'_, Result<NoteDocument, ClientError>>;

    // --- Search, Query, Dataview & Graph ---
    fn search_files(
        &self,
        query: &str,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<FileMatchDto>, ClientError>>;
    fn run_query(
        &self,
        query: &str,
    ) -> BoxFuture<'_, Result<QueryResultDto, ClientError>>;
    fn evaluate_dataview(
        &self,
        source: &str,
        today: chrono::NaiveDate,
    ) -> BoxFuture<'_, Result<DataviewOutcomeDto, ClientError>>;
    fn graph_global(
        &self,
        options: &GraphOptionsDto,
    ) -> BoxFuture<'_, Result<GraphDto, ClientError>>;
    fn graph_local(
        &self,
        center: &VaultPath,
        options: &GraphOptionsDto,
    ) -> BoxFuture<'_, Result<GraphDto, ClientError>>;
    fn graph_facets(&self) -> BoxFuture<'_, Result<GraphFacetsDto, ClientError>>;

    // --- Note Aids (Templates, Daily, Periodic, Unique, Random) ---
    fn list_templates(&self) -> BoxFuture<'_, Result<Vec<VaultPath>, ClientError>>;
    fn expand_template(
        &self,
        template: &VaultPath,
        title: &str,
    ) -> BoxFuture<'_, Result<String, ClientError>>;
    fn open_or_create_daily(
        &self,
        date: chrono::NaiveDate,
    ) -> BoxFuture<'_, Result<NoteDocument, ClientError>>;
    fn open_or_create_periodic(
        &self,
        granularity: PeriodicGranularity,
        date: chrono::NaiveDate,
    ) -> BoxFuture<'_, Result<NoteDocument, ClientError>>;
    fn create_unique_note(&self) -> BoxFuture<'_, Result<NoteDocument, ClientError>>;
    fn pick_random_note(
        &self,
        exclude: Option<&VaultPath>,
    ) -> BoxFuture<'_, Result<Option<VaultPath>, ClientError>>;

    // --- Vault Config (Read-Only `.obsidian/` Defaults) & Mutable Vault Settings ---
    /// Reads read-only `.obsidian/*.json` compatibility defaults (`GET /v1/vaults/{vault_id}/config`).
    /// Never writes `.obsidian/`.
    fn vault_config(&self) -> BoxFuture<'_, Result<VaultConfigDto, ClientError>>;
    /// Reads mutable vault settings (note-aids, recovery overrides, etc.) via `GET /v1/vaults/{vault_id}/settings`.
    fn vault_settings(&self) -> BoxFuture<'_, Result<VaultSettingsDto, ClientError>>;
    /// Updates mutable vault settings via `PATCH /v1/vaults/{vault_id}/settings`.
    fn update_vault_settings(
        &self,
        patch: VaultSettingsPatch,
    ) -> BoxFuture<'_, Result<VaultSettingsDto, ClientError>>;

    fn history(&self) -> &dyn HistoryClient;

    fn get_bookmarks(&self) -> BoxFuture<'_, Result<BookmarksDto, ClientError>>;
    fn put_bookmarks(&self, bookmarks: BookmarksDto) -> BoxFuture<'_, Result<(), ClientError>>;

    fn get_explorer_order(&self) -> BoxFuture<'_, Result<ExplorerOrderDto, ClientError>>;
    fn put_explorer_order(&self, order: ExplorerOrderDto) -> BoxFuture<'_, Result<(), ClientError>>;

    fn list_workspaces(&self) -> BoxFuture<'_, Result<WorkspaceListDto, ClientError>>;
    fn save_workspace(
        &self,
        name: &str,
        layout: WorkspaceLayoutDto,
    ) -> BoxFuture<'_, Result<WorkspaceEntryDto, ClientError>>;
    fn delete_workspace(&self, name: &str) -> BoxFuture<'_, Result<(), ClientError>>;

    fn get_table_layouts(&self) -> BoxFuture<'_, Result<TableLayoutsDto, ClientError>>;
    fn put_table_layouts(&self, layouts: TableLayoutsDto) -> BoxFuture<'_, Result<(), ClientError>>;
}

/// Abstracts `recovery::History` + `recovery_capture::Recorder` (local `redb` vs remote HTTP).
pub trait HistoryClient: Send + Sync {
    fn list_files(&self) -> BoxFuture<'_, Result<Vec<VaultPath>, ClientError>>;
    fn list_versions(&self, path: &VaultPath) -> BoxFuture<'_, Result<Vec<RecoveryVersionDto>, ClientError>>;
    fn read_version(
        &self,
        path: &VaultPath,
        version_id: u64,
    ) -> BoxFuture<'_, Result<String, ClientError>>;
    fn capture_snapshot(
        &self,
        path: &VaultPath,
        text: &str,
        force: bool,
    ) -> BoxFuture<'_, Result<bool, ClientError>>;
    fn configure(&self, config: RecoveryConfigDto) -> BoxFuture<'_, Result<(), ClientError>>;
    fn clear(&self) -> BoxFuture<'_, Result<(), ClientError>>;
}

/// Synced user profile (local XDG files on LocalClient; `/v1/profile/*` on RemoteClient).
pub trait ProfileClient: Send + Sync {
    fn get_preferences(&self) -> BoxFuture<'_, Result<UserPreferencesDto, ClientError>>;
    fn patch_preferences(
        &self,
        patch: UserPreferencesPatch,
    ) -> BoxFuture<'_, Result<UserPreferencesDto, ClientError>>;
    fn get_theme_css(&self) -> BoxFuture<'_, Result<Option<String>, ClientError>>;
    fn put_theme_css(&self, css: Option<String>) -> BoxFuture<'_, Result<(), ClientError>>;
    fn get_hotkeys(&self) -> BoxFuture<'_, Result<HotkeyBindingsDto, ClientError>>;
    fn put_hotkeys(&self, bindings: HotkeyBindingsDto) -> BoxFuture<'_, Result<(), ClientError>>;
    fn get_home_note(&self) -> BoxFuture<'_, Result<HomeNoteStateDto, ClientError>>;
    fn put_home_note(&self, state: HomeNoteStateDto) -> BoxFuture<'_, Result<(), ClientError>>;
    fn get_frecency(&self) -> BoxFuture<'_, Result<FrecencyDto, ClientError>>;
    fn record_open(&self, vault_id: &VaultId, path: &VaultPath) -> BoxFuture<'_, Result<(), ClientError>>;
    fn get_drawing_library(&self) -> BoxFuture<'_, Result<Option<String>, ClientError>>;
    fn put_drawing_library(&self, json: String) -> BoxFuture<'_, Result<(), ClientError>>;
}

/// Self-service authenticated account management (`/v1/me`, `/v1/me/password`,
/// `/v1/me/sessions`, `/v1/me/tokens`, `/v1/me/oauth-consents`).
/// Returns `501 Not Implemented` (`auth_disabled` / `capability_unsupported`) when
/// `auth_mode == AuthMode::None` or when password changes are unavailable in `oauth2-external`.
pub trait AccountClient: Send + Sync {
    fn get_me(&self) -> BoxFuture<'_, Result<CurrentUserProfile, ClientError>>;
    fn update_me(
        &self,
        patch: UpdateMeRequest,
    ) -> BoxFuture<'_, Result<CurrentUserProfile, ClientError>>;
    fn change_password(
        &self,
        req: ChangePasswordRequest,
    ) -> BoxFuture<'_, Result<(), ClientError>>;
    fn list_sessions(&self) -> BoxFuture<'_, Result<Vec<UserSession>, ClientError>>;
    fn revoke_session(&self, session_id: &str) -> BoxFuture<'_, Result<(), ClientError>>;
    fn list_tokens(&self) -> BoxFuture<'_, Result<Vec<PersonalAccessToken>, ClientError>>;
    fn create_token(
        &self,
        req: CreatePatRequest,
    ) -> BoxFuture<'_, Result<CreatePatResponse, ClientError>>;
    fn revoke_token(&self, token_id: &str) -> BoxFuture<'_, Result<(), ClientError>>;
    fn list_oauth_consents(&self) -> BoxFuture<'_, Result<Vec<OAuthConsent>, ClientError>>;
    fn revoke_oauth_consent(&self, client_id: &str) -> BoxFuture<'_, Result<(), ClientError>>;
}

/// Server administration (users, invites, vault grants, OAuth clients, audit log).
/// Returns `501 Not Implemented` (`auth_disabled` / `capability_unsupported`) when
/// `auth_mode == AuthMode::None` or an operation is unsupported in `oauth2-external`,
/// or `403 Forbidden` for non-admins.
pub trait AdminClient: Send + Sync {
    fn list_users(
        &self,
        filter: UserListFilter,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> BoxFuture<'_, Result<UserPage, ClientError>>;
    fn create_user(
        &self,
        req: AdminCreateUserRequest,
    ) -> BoxFuture<'_, Result<UserRecord, ClientError>>;
    fn get_user(&self, user_id: &UserId) -> BoxFuture<'_, Result<UserRecord, ClientError>>;
    fn update_user(
        &self,
        user_id: &UserId,
        patch: AdminUpdateUserRequest,
    ) -> BoxFuture<'_, Result<UserRecord, ClientError>>;
    fn delete_user(&self, user_id: &UserId) -> BoxFuture<'_, Result<(), ClientError>>;
    fn reset_user_password(
        &self,
        user_id: &UserId,
        req: AdminResetPasswordRequest,
    ) -> BoxFuture<'_, Result<AdminResetPasswordResponse, ClientError>>;
    fn revoke_user_sessions(
        &self,
        user_id: &UserId,
        include_oauth_tokens: Option<bool>,
    ) -> BoxFuture<'_, Result<(), ClientError>>;
    fn list_user_vault_grants(
        &self,
        user_id: &UserId,
    ) -> BoxFuture<'_, Result<Vec<VaultGrant>, ClientError>>;
    fn set_user_vault_grant(
        &self,
        user_id: &UserId,
        vault_id: &VaultId,
        permission: VaultPermission,
    ) -> BoxFuture<'_, Result<VaultGrant, ClientError>>;
    fn delete_user_vault_grant(
        &self,
        user_id: &UserId,
        vault_id: &VaultId,
    ) -> BoxFuture<'_, Result<(), ClientError>>;
    fn list_invites(
        &self,
        status: Option<InviteStatus>,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> BoxFuture<'_, Result<InvitePage, ClientError>>;
    fn create_invite(
        &self,
        req: CreateInviteRequest,
    ) -> BoxFuture<'_, Result<CreateInviteResponse, ClientError>>;
    fn revoke_invite(&self, invite_id: &str) -> BoxFuture<'_, Result<(), ClientError>>;
    fn list_oauth_clients(
        &self,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> BoxFuture<'_, Result<OAuthClientPage, ClientError>>;
    fn revoke_oauth_client(&self, client_id: &str) -> BoxFuture<'_, Result<(), ClientError>>;
    fn list_audit_log(
        &self,
        filter: AuditLogFilter,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> BoxFuture<'_, Result<AuditLogPage, ClientError>>;
}
```

### 4.3 Sync vs Async & `egui` Frame Integration (`ClientBridge`)

`eframe::App` runs a deterministic three-phase synchronous frame loop in `src/app.rs`:
1. `raw_input_hook(&mut self, ctx, raw)` — pre-frame input routing (hotkey translation, sidebar plugin typing, inline-title `BodyInput` buffering during rename).
2. `logic(&mut self, ctx, frame)` — poll background results, schedule debounced autosaves and refreshes, reconcile tabs and snapshots.
3. `ui(&mut self, ui, frame)` — immediate-mode rendering purely from in-memory state (`&VaultSnapshot`, open `Tab`s, `AssetProvider::poll_asset`).

`ClientBridge` is the thin adapter that bridges asynchronous `ServerClient` / `VaultBackend` calls onto this synchronous frame loop with **zero idle CPU** and **zero blocking calls on the UI thread**:

- **Runtime ownership**:
  - For `LocalClient`, `ClientBridge` can run directly on lightweight worker threads (matching current startup cost and thread naming: `rustidian-index`, `rustidian-autosave`, `rustidian-rename`, `rustidian-trash`, `rustidian-file`).
  - For `RemoteClient`, `ClientBridge` owns a single lightweight `tokio` multi-thread runtime (lazy-initialized only when a remote or daemon connection is opened, so Mode 1 pays **zero** async runtime startup overhead).
- **Channel & Wakeup Protocol**:
  - UI submits typed `BridgeCommand { generation: u64, vault_id: VaultId, cancel: CancellationToken, op: ... }` via an unbounded/bounded MPSC channel.
  - Background tasks push `BridgeEvent { generation: u64, vault_id: VaultId, payload: ... }` into an MPSC inbox and immediately call `egui::Context::request_repaint()`.
  - `NotesApp::logic()` drains `bridge.try_recv()` non-blockingly every frame; stale responses whose `generation` or `vault_id` no longer matches the active vault are silently discarded.
- **Preservation of Existing Worker Semantics**:
  - **Autosave 600 ms debounce**: remains on the UI timer (`Duration::from_millis(600)` after last edit, using `ctx.request_repaint_after(remaining)`). Once due, `ClientBridge` submits `VaultBackend::save_note` serialized per tab (`in_flight: HashSet<u64>`) so slow disks or network RTT never stall frames and writes commit strictly in submission order.
  - **`AfterSave` continuations (`src/app_storage.rs`)**: stay on the UI thread, keyed by `VaultId` instead of `PathBuf`, releasing deferred actions (rename, close, switch vault, quit) only after `BridgeEvent::Saved` confirms persistence.
  - **Rename `BodyInput` buffering (`src/app_rename.rs`)**: unchanged in `raw_input_hook`; keystrokes typed after pressing Enter in an inline title stay buffered until `BridgeEvent::RenameFinished` completes and restores editor focus.
  - **Paged 256 KiB streaming (`src/paged.rs`)**: `VaultBackend::read_note_paged` emits an immediate 16 KiB `Preview(String)` chunk (local file read or HTTP `Range: bytes=0-16383` / chunked stream) followed by `Complete(NoteDocument)`, waking egui on each message. Linux `fadvise` prefetch remains an optional no-op hint on `LocalClient`.
  - **150 ms watcher debounce**: local `notify` bursts coalesce in 150 ms windows before emitting `ServerEvent` / refreshing; remote SSE events apply incrementally directly to the in-memory `VaultSnapshot` (coalescing bursts within a frame) without needing full re-walks.

### 4.4 Local Cache & Offline Policy (`RemoteClient`)

To keep remote vaults responsive and safe when connectivity fluctuates:

1. **In-Memory Snapshot**: Full `VaultSnapshot` metadata (paths, titles, aliases, tags, timestamps, revisions) lives in memory for instant file tree, Quick Open (`nucleo-matcher`), backlinks, and local graph rendering.
2. **Bounded Disk Read Cache**: Optional encrypted/permission-restricted cache under `$XDG_CACHE_HOME/rustidian/<server_id>/<vault_id>/` (default cap 256 MiB LRU) caches immutable revision-keyed attachment blobs (`(VaultPath, Revision)`) and recently read note bodies for instant cold reopen and offline reading.
3. **Explicit Offline Write Policy (No Silent Merge Corruption)**:
   - Open dirty tabs remain editable in memory if the network drops; autosave enters `OfflinePending` state with a clear non-modal status indicator and exponential backoff retry (preserving the original `expected_revision`).
   - On reconnect, pending saves submit with their original `If-Match: <revision>`. If the note did not change on the server, the save succeeds cleanly; if another client modified it while offline, standard `412 Precondition Failed` (`code: "revision_mismatch"`) handling prompts **Save conflict copy** or **Overwrite**.
   - Structural mutations (rename, move, delete) are disabled while disconnected with a clear notice rather than building an opaque offline mutation log that could violate ordinary Markdown expectations.

---

## 5. State & Storage Ownership Matrix

Every persisted file in the current codebase maps to one of four clear ownership tiers:

1. **Vault Content**: Ordinary Markdown/text/drawing/attachment files inside the vault folder (local disk or server vault storage).
2. **Server Vault State**: Per-vault operational metadata stored outside the vault folder (local `$XDG_STATE_HOME/rustidian/` in Mode 1; server state DB/directory in Modes 2 & 3). Never written into `.obsidian/`.
3. **Synced User Profile**: Cross-vault user preferences and assets (local `$XDG_STATE_HOME/rustidian/` in Mode 1; `/v1/profile/*` per authenticated user on server in Modes 2 & 3).
4. **Device-Local Client State**: Machine/window-specific state that always stays on the client device (never synced across devices).

### Complete Persisted-File Classification

| Current File / Module | Current Location | Target Tier | Mode 1 (Local Embedded) | Modes 2 & 3 (Daemon / Remote) |
| --- | --- | --- | --- | --- |
| Vault notes, drawings, attachments | `<vault_root>/**` | **Vault Content** | Local folder (unchanged) | Server vault folder (ordinary files on server disk) |
| `.obsidian/{app,appearance,file-recovery,templates,daily-notes,zk-prefixer}.json`, `.obsidian/plugins/periodic-notes/data.json` | `<vault_root>/.obsidian/**` (read-only) | **Vault Content (Read-Only Import)** | Read by `rustidian-core` | Read by `rustidian-server` (`rustidian-core`); served via `GET /v1/vaults/{vault_id}/config` |
| Recovery snapshots (`recovery.rs`) | `$XDG_STATE_HOME/rustidian/recovery/<hash>.redb` | **Server Vault State** | Local `redb` (unchanged) | Server-managed per-vault `redb` via `/v1/vaults/{vault_id}/recovery/*` |
| Named workspace layouts (`workspaces.rs`) | `$XDG_STATE_HOME/rustidian/workspaces/<hash>.json` | **Server Vault State** | Local JSON (keyed by `VaultId`) | Server store via `/v1/vaults/{vault_id}/workspaces/*` |
| Bookmarks (`bookmarks.rs`) | Embedded in `<hash>.json` session | **Server Vault State** | Split out or persisted via `LocalVaultBackend` | Server store via `/v1/vaults/{vault_id}/bookmarks` |
| Explorer custom order (`explorer_order.rs`) | Embedded in `<hash>.json` session | **Server Vault State** | Persisted via `LocalVaultBackend` | Server store via `/v1/vaults/{vault_id}/explorer-order` |
| Table column layouts (`table_layout.rs`) | Embedded in `<hash>.json` session | **Server Vault State** | Persisted via `LocalVaultBackend` | Server store via `/v1/vaults/{vault_id}/table-layouts` |
| Vault note-aids & recovery overrides | Embedded in `<hash>.json` session | **Server Vault State** | Persisted via `LocalVaultBackend` | Server store via `/v1/vaults/{vault_id}/settings` |
| Trash metadata for Undo | Linux XDG Trash (`.trashinfo`) | **Server Vault State** (Mode 2/3) / OS Trash (Mode 1) | OS Trash (`trash` crate + `.trashinfo`) | Server `.trash/<vault_id>/<receipt_id>` via `/v1/vaults/{vault_id}/trash/*` |
| Color palette (`palette.rs`) | `$XDG_STATE_HOME/rustidian/palette` | **Synced User Profile** | Local file | `/v1/profile/preferences` (cached locally for instant startup) |
| Appearance Light/Dark/System (`palette.rs`) | `$XDG_STATE_HOME/rustidian/appearance` | **Synced User Profile** | Local file | `/v1/profile/preferences` |
| Button outlines (`theme.rs`) | `$XDG_STATE_HOME/rustidian/button-outlines` | **Synced User Profile** | Local file | `/v1/profile/preferences` |
| Custom CSS (`theme/custom.rs`) | `$XDG_STATE_HOME/rustidian/theme.css` | **Synced User Profile** | Local file | `/v1/profile/theme-css` |
| Custom hotkeys (`hotkeys.rs`) | `$XDG_STATE_HOME/rustidian/ui-preferences/hotkeys` | **Synced User Profile** | Local file | `/v1/profile/hotkeys` |
| Ribbon shortcut visibility (`theme/preferences.rs`) | `$XDG_STATE_HOME/rustidian/ui-preferences/shortcut-*` | **Synced User Profile** | Local file | `/v1/profile/preferences` |
| Math scale percent (`theme/preferences.rs`) | `$XDG_STATE_HOME/rustidian/ui-preferences/math-percent` | **Synced User Profile** | Local file | `/v1/profile/preferences` |
| Editor preferences, fonts, doc font size | Embedded in `<hash>.json` session | **Synced User Profile** | Migrated from session to profile | `/v1/profile/preferences` |
| Home note (`home_note.rs`) | `$XDG_STATE_HOME/rustidian/home-note.json` | **Synced User Profile** | Local file (`VaultId` + `VaultPath`) | `/v1/profile/home-note` |
| Quick Open frecency (`frecency.rs`) | `$XDG_STATE_HOME/rustidian/history/opens.json` | **Synced User Profile** | Local file (keyed by `(VaultId, VaultPath)`) | `/v1/profile/frecency` |
| Drawboard library (`excalidraw_ui/library_panel.rs`) | `$XDG_STATE_HOME/rustidian/drawing-library.excalidrawlib` | **Synced User Profile** | Local file | `/v1/profile/drawing-library` |
| Active session (open tabs, active tab, pinned, scroll offsets, sidebar widths/toggles, UI zoom, graph camera, guest tabs) (`session.rs`) | `$XDG_STATE_HOME/rustidian/<hash>.json` | **Device-Local Client State** | Local JSON keyed by `(ServerId, VaultId)` | Local JSON keyed by `(ServerId, VaultId)` (never synced; window/DPI-specific) |
| Recent vaults & server connections (`vaults.rs`) | `$XDG_DATA_HOME/rustidian/vaults.json` | **Device-Local Client State** | Local JSON (extended with server profiles) | Local JSON (`servers` + cached vault bookmarks) |
| Installed native plugin packages (`plugin_settings.rs`, `plugin_packages.rs`) | `$XDG_STATE_HOME/rustidian/plugins.json` + `$XDG_DATA_HOME/rustidian/plugins/` | **Device-Local Client State** | Local executable registry | Local executable registry (binaries are host-OS specific) |
| OAuth tokens & refresh credentials | OS keychain / restricted client credentials file | **Device-Local Client State** | Unused | Client-only secure storage (never written to vaults) |
| Attachment/note read cache | `$XDG_CACHE_HOME/rustidian/` | **Device-Local Client State** | Unused | Bounded 256 MiB LRU cache |

> [!IMPORTANT]
> **Decomposing `src/session.rs` cleanly**: Today `Session` in `src/session.rs` serializes a single JSON blob combining device-local UI geometry (`tabs`, `scrolls`, `sidebar_widths`, `ui_zoom`), vault-level data (`bookmarks`, `explorer_order`, `table_layouts`, `note_aids`, `recovery_config`), and user-level preferences (`appearance`, `palette`, `fonts`, `editor_preferences`, `autosave_enabled`, `always_update_links`, `confirm_trash`). During migration, `Session` is split along the table above with transparent one-time read migration from legacy `<hash>.json` files so existing users lose zero state on upgrade.

---

## 6. Concurrency, Conflict Handling, Real-Time Sync & Undo/Redo

### 6.1 Revision / ETag Compare-and-Swap (CAS) Model

Every note read returns an opaque `Revision` derived canonically from the note's saved bytes (e.g., `"sha256:<hex>"` of exact UTF-8 bytes, matching the double-checked byte-equality semantics of `PendingSave::write`).

- **Creating a new note**: `expected_revision = None` → HTTP `If-None-Match: *` → local `NamedTempFile::persist_noclobber(&absolute)`. Fails with `412 Precondition Failed` (`ProblemDetails` `code: "revision_mismatch"` / `AlreadyExists`) if a file already exists at that path.
- **Updating an existing note**: `expected_revision = Some(rev)` → HTTP `If-Match: "<rev>"` → local double-checked write:
  1. Read current bytes on disk and verify their digest matches `expected_revision` (in Mode 1, byte-for-byte comparison with baseline).
  2. Write new bytes to a `NamedTempFile` in the same directory with preserved POSIX permissions (`0o644` / existing mode) and `sync_all`.
  3. Re-read target bytes immediately before atomic `rename` (`persist`) to close the race window.
  4. On mismatch at step 1 or 3, delete the temp file and return `412 Precondition Failed` (`ProblemDetails` `code: "revision_mismatch"` / `NoteChangedExternally`) with the server's current revision metadata—**zero bytes overwritten**.
- **HTTP Status Conventions (`ProblemDetails`)**:
  - `412 Precondition Failed` (`code: "revision_mismatch"`): `If-Match` / `If-None-Match` CAS precondition failures.
  - `409 Conflict`: non-precondition domain conflicts (e.g., duplicate username/email, last-owner guard).
  - `501 Not Implemented`: `auth_disabled` (auth/admin endpoints when `auth_mode == AuthMode::None`) and `capability_unsupported` (e.g., local password reset/change under `AuthMode::OAuth2External`).
- **Conflict Resolution** (`VaultBackend::resolve_conflict`):
  - **`ConflictResolution::Copy`**: atomically creates `<stem> conflict copy.<ext>` (or `<stem> conflict copy N.<ext>`) using `persist_noclobber` / `If-None-Match: *` in the same parent folder, preserving both versions verbatim.
  - **`ConflictResolution::Overwrite`**: re-fetches current on-disk revision and executes an explicit checked write (`If-Match: <latest_rev>`) so a second concurrent external edit during overwrite confirmation is still caught.

### 6.2 Unified `ServerEvent` Pipeline (Local `notify` & Remote SSE)

Both local `notify::RecommendedWatcher` (`src/watcher.rs`) and remote SSE (`GET /v1/vaults/{vault_id}/events`) emit the exact same `EventEnvelope` / `ServerEvent` enum matching `openapi.yaml`'s `VaultEventEnvelope`:

```rust
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub id: String,
    pub event: ServerEvent,
    pub vault_id: VaultId,
    pub vault_revision: u64,
    pub timestamp: chrono::DateTime<chrono::Utc>,
    pub mutation_id: Option<MutationId>,
}

/// 20 canonical dot-separated wire event variants matching `openapi.yaml`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", content = "payload")]
pub enum ServerEvent {
    #[serde(rename = "note.upserted")]
    NoteUpserted {
        path: VaultPath,
        revision: Revision,
        timestamps: NodeTimestamps,
        aliases: Vec<String>,
        tags: Vec<String>,
    },
    #[serde(rename = "note.deleted")]
    NoteDeleted { path: VaultPath },
    #[serde(rename = "note.renamed")]
    NoteRenamed { from: VaultPath, to: VaultPath, is_folder: bool },
    #[serde(rename = "folder.created")]
    FolderCreated { path: VaultPath },
    #[serde(rename = "folder.deleted")]
    FolderDeleted { path: VaultPath },
    #[serde(rename = "attachment.upserted")]
    AttachmentUpserted { path: VaultPath, revision: Revision, timestamps: NodeTimestamps },
    #[serde(rename = "attachment.deleted")]
    AttachmentDeleted { path: VaultPath },
    #[serde(rename = "config.changed")]
    ConfigChanged,
    #[serde(rename = "trash.changed")]
    TrashChanged,
    #[serde(rename = "recovery.snapshot_recorded")]
    RecoverySnapshotRecorded { path: VaultPath, version_id: u64 },
    #[serde(rename = "recovery.cleared")]
    RecoveryCleared,
    #[serde(rename = "bookmarks.updated")]
    BookmarksUpdated,
    #[serde(rename = "explorer_order.updated")]
    ExplorerOrderUpdated,
    #[serde(rename = "workspaces.updated")]
    WorkspacesUpdated,
    #[serde(rename = "table_layouts.updated")]
    TableLayoutsUpdated,
    #[serde(rename = "profile.updated")]
    ProfileUpdated,
    #[serde(rename = "auth.permissions_changed")]
    AuthPermissionsChanged,
    #[serde(rename = "vault.reindexed")]
    VaultReindexed,
    /// Emitted when the server event ring buffer overflowed or watcher lost sync.
    #[serde(rename = "vault.resync_required")]
    VaultResyncRequired { reason: String },
    #[serde(rename = "heartbeat")]
    Heartbeat,
}
```

#### Self-Save Deduplication
- Every mutating call (`save_note`, `create_note`, `execute_rename`, `trash_entries`, etc.) carries a client-generated `MutationId`.
- The server attaches that `MutationId` to the resulting `EventEnvelope`. Locally, `LocalVaultBackend` maintains a short-lived `(VaultPath, Revision)` / `MutationId` suppression window (matching current `watcher` behavior) so the originating client does not double-reload its own committed save or spuriously flag an external conflict.
- Another open window, CLI process, or remote client sees a different `MutationId` and immediately updates its `VaultSnapshot`, reloads clean tabs, or marks dirty tabs as externally modified.

#### SSE Reconnection & `Last-Event-ID`
- The server maintains a per-vault monotonic string event ID sequence and an in-memory replay ring buffer (default `2,048` events, matching `ServerLimits::sse_replay_buffer`).
- On network drop, `RemoteClient` reconnects with exponential jittered backoff sending `Last-Event-ID: <last_seen_id>`.
- If `<last_seen_id>` is still within the ring buffer, the server replays missed events in order with zero full-vault scan.
- If the gap exceeds the ring buffer (or the server restarted with a new epoch), the server emits `ServerEvent::VaultResyncRequired` (`vault.resync_required`, or HTTP `410 Gone` on resume), prompting `RemoteClient` to execute a lightweight delta/two-phase sync (`start_sync`).
- Heartbeat `event: heartbeat` JSON frames (`ServerEvent::Heartbeat`) every `30s` detect half-open connections through proxies and mobile NATs.

### 6.3 Chronological Undo/Redo & Trash Undo

1. **Text & Table Layout Undo/Redo (100% Local & Synchronous)**:
   - `egui::text_edit::TextEditState` undoer remains exclusively on the client UI thread, keyed by `(VaultId, VaultPath)`.
   - Interleaved table-layout undo continues using low ascending markers (`1, 2, …`).
   - Interleaved deletion undo continues using high descending markers (`u64::MAX - seq`) inserted into open documents' `TextEditState` undoers (`src/deletion_undo.rs`).
   - When an undo step restores text locally, it marks the tab dirty and flows through normal debounced CAS autosave—meaning Undo never silently clobbers an external edit made after the original edit.
2. **Trash Undo Across Topologies (`TrashReceipt`)**:
   - `VaultBackend::trash_entries(&paths)` returns a `TrashReceipt { id: TrashReceiptId, entries: Vec<TrashedItemReceipt>, expires_at: Option<i64> }`.
   - **Mode 1 (`LocalClient`)**: moves entries to OS Trash via `trash` crate and records Linux XDG `.trashinfo` path + `(dev, ino)` identity inside the local receipt map—preserving the exact safety guarantee that emptying/reusing OS Trash can never restore the wrong file.
   - **Modes 2 & 3 (`rustidian-server`)**: atomically moves entries into server-managed per-vault `.trash/<receipt_id>/` with original relative paths and digests recorded in server metadata. `VaultBackend::restore_trash(&receipt)` atomically restores each entry (rejecting overwrite if a new file already occupies the path, or returning per-entry status), emitting `NoteUpserted`/`FolderCreated` events to all connected clients.

---

## 7. Plugin & Platform Boundaries

### 7.1 Drawboard & Sidebar SDK IPC Evolution (`plugin_protocol` v3 → v4)

Today, `src/plugin_protocol.rs` (`VERSION = 3`) passes `pub vault: PathBuf` inside every `Frame` packet. Both plugins interact with it differently:

- **Sidebar SDK (`src/sidebar.rs`, `src/plugins/sidebar.rs`)**: already sandboxed—receives no note text, selection, or vault path (`Frame.vault` is unused/empty). It requires no vault filesystem access and continues working identically against remote vaults.
- **Drawboard (`src/bin/drawing_plugin.rs`, `src/plugins/drawing.rs`, `src/excalidraw_ui.rs`)**: currently uses `Frame.vault` (`root: &Path`) for four local filesystem operations:
  1. Exporting `.png`, `.svg`, `.excalidraw`, or `.excalidrawlib` into the vault (`unique_export_path(root, ...)` in `src/excalidraw_ui/files.rs` and `library_panel.rs`).
  2. Seeding the native OS file picker's initial directory when inserting images or importing libraries (`native_picker::Kind::File`, `Some(root)`).
  3. Reading/writing the user's persistent drawing library (`drawing-library.excalidrawlib`).
  4. Resolving embedded vault image assets when displaying/exporting scenes.

#### Protocol v4 Design (Host-Mediated Asset, Export & Library RPCs)

To make Drawboard work identically on remote vaults without giving the plugin process direct filesystem or network credentials:

1. Replace `Frame.vault: PathBuf` with:
   ```rust
   pub vault_id: VaultId,
   pub capabilities: PluginVaultCapabilities, // e.g. can_write, local_picker_dir: Option<PathBuf>
   pub host_responses: Vec<PluginHostResponse>, // Async completions from prior frame requests
   ```
2. Extend `Painted` with:
   ```rust
   pub host_requests: Vec<PluginHostRequest>,
   ```
   where `PluginHostRequest` supports:
   - `ReadVaultAsset { request_id: u64, path: VaultPath }` → host fetches via `AssetProvider` / `VaultBackend::read_attachment` and returns `PluginHostResponse::AssetBytes { request_id, result }`.
   - `ExportToVault { request_id: u64, suggested_folder: VaultPath, stem: String, extension: String, bytes: Vec<u8> }` → host atomically picks a unique unused `VaultPath` and calls `VaultBackend::import_attachment` / `create_note`, returning `PluginHostResponse::Exported { request_id, result: Result<VaultPath, String> }`.
   - `LoadDrawingLibrary { request_id: u64 }` / `SaveDrawingLibrary { request_id: u64, json: String }` → host proxies through `ProfileClient::get_drawing_library` / `put_drawing_library` so the drawing library syncs across devices!
   - `PickLocalFile { request_id: u64, title: String, filters: Vec<String> }` → host opens the native OS file picker, reads the chosen bytes (for image insert or `.excalidrawlib` import), and delivers bytes back without the plugin needing vault filesystem paths.
3. `rustidian-drawing-plugin` stays an independent versioned native binary (`--plugin-check 4`) with zero network stack and zero auth tokens; all remote I/O flows through the host's authenticated `VaultBackend` and `ProfileClient`.

### 7.2 Capability-Gated Local-Only Features

| Feature | Capability Flag | Local Embedded Behavior | Remote Server Behavior |
| --- | --- | --- | --- |
| **Guest files outside vault** (`Vault::open_guest`, `note_embed_ui::resolve_outside`) | `guest_files` | Fully enabled (CLI file arguments, external links, cross-vault home note). | Disabled for remote vault context; local files open in a local window or prompt to import into the vault. |
| **Home directory scan** (`src/elsewhere.rs`) | `elsewhere_scan` | Ctrl+O searches local `$HOME` text files & folders outside the vault. | Hidden in Quick Open when connected to a remote vault; searches only the active vault (and other vaults on the server if permitted). |
| **Reveal in file manager** | `reveal_in_file_manager` | Launches OS file manager pointing at the file/folder. | Action hidden/omitted from context menu and command palette. |
| **Standalone HTML browser open** (`src/standalone_html.rs`) | `external_html_browser` | Opens local file directly via `xdg-open` / `open`. | Either opens Source view directly or downloads to a restricted temporary file (`0600`) before handing off to browser, with explicit status notice. |
| **OS Trash vs Server Trash** | `local_trash_restore` | Moves to OS Trash (`trash` crate); restores via `.trashinfo`. | Moves to server vault trash; restores via `POST /v1/vaults/{vault_id}/trash/{trash_id}/restore`. |
| **Native child-process plugins** | `native_plugins` | Enabled on Linux/macOS desktop. | Enabled on Linux/macOS desktop (using Protocol v4 host RPCs); disabled on Android. |

### 7.3 Android (`feature = "android"`) Parity & Ergonomics

- `android/` (`src/android_host.rs`) already configures `XDG_DATA_HOME`, `XDG_STATE_HOME`, and `XDG_CONFIG_HOME` inside app-private storage and provides `Screen::safe_area_insets()` via JNI (`WindowInsets$Type::systemBars | displayCutout | ime`).
- Under the client–server architecture:
  - Android compiles `rustidian-client` with both `local` (sandboxed on-device vaults) and `remote` (HTTPS `rustls` client) enabled, making **Remote Server** a primary mobile workflow (no third-party file sync apps required).
  - `native_plugins`, `guest_files`, `elsewhere_scan`, `reveal_in_file_manager`, and `external_html_browser` are `false` on Android (`cfg(target_os = "android")`).
  - OAuth 2.1 login on Android uses Chrome Custom Tabs / system browser with `rustidian://oauth/callback` deep link (PKCE) or Device Authorization Grant fallback, detailed in [USER_MANAGEMENT_UI.md](./USER_MANAGEMENT_UI.md) and [api/AUTH_AND_MCP.md](./api/AUTH_AND_MCP.md).
  - SSE streams automatically pause/resume cleanly around Android lifecycle backgrounding (`MainEvent::Pause` / `Resume`) using `Last-Event-ID` catch-up so battery usage stays minimal.

---

## 8. Phased Migration Plan

Each phase keeps `main` green, shippable, and verifiable without a "big bang" rewrite. Local Embedded mode must pass every existing test and GUI smoke check at every phase.

### Phase 0: Workspace & Protocol Foundation
- **Work**:
  - Add `crates/rustidian-protocol` to Cargo workspace with IDs (`ServerId`, `VaultId`, `VaultPath`, `Revision`, `MutationId`), `ServerCapabilities`, `VaultCapabilities`, `VaultIdentity`, `ProblemDetails`, `ServerEvent`, and core DTOs.
  - Extract pure `crates/rustidian-core` from current `src/` library modules while keeping root `rustidian` re-exporting or depending on it.
  - Remove the two remaining `egui::Context` leaks in core modules (`Document::request_contents` and `paged::prefetch` moved to thin UI wrappers).
- **Verification Gate**:
  - `cargo fmt --check`
  - `cargo clippy --workspace --all-targets`
  - `cargo test --workspace` (all existing 600+ unit/integration tests + `tests/undo_input_behavior.rs` green)
  - `cargo bench --no-run` (`benches/vault_index.rs` compiles cleanly)

### Phase 1: Rust Trait Seam & `LocalClient` (`crates/rustidian-client`)
- **Work**:
  - Define `ServerClient`, `VaultBackend`, `VaultSnapshot` (with `NodeTimestamps`), `AssetProvider`, `HistoryClient`, `ProfileClient`, `AccountClient`, and `AdminClient` in `crates/rustidian-client`.
  - Implement `LocalClient` and `LocalVaultBackend` wrapping `rustidian-core` (in-process threads, zero sockets, local `redb`, local `notify` → `ServerEvent`, local XDG Trash → `TrashReceipt`).
  - Split `session.rs` storage cleanly with automatic read-only migration from legacy `<hash>.json` files.
- **Verification Gate**:
  - `cargo test -p rustidian-client` (trait conformance test suite running against `LocalClient` on disposable copies of `demo-vault/`)
  - `cargo clippy --workspace --all-targets`

### Phase 2: Migrate GUI to `ClientBridge` & Backend-Blind Views
- **Work**:
  - Introduce `ClientBridge` in root `rustidian`.
  - Replace every `&vault.root` key and direct `std::fs` call in `app.rs`, `app_storage.rs`, `app_rename.rs`, `deletion_undo.rs`, `graph_ui.rs`, `note_embed_ui.rs`, `recovery_ui.rs`, `editor_ui.rs`, `preview.rs`, `image_view.rs`, `workspace_ui.rs`, and `session.rs` with `VaultIdentity`, `Arc<VaultSnapshot>`, `AssetProvider`, and `ClientBridge` commands.
  - Upgrade `plugin_protocol` to `VERSION = 4` (host-mediated asset/export/library RPCs) and update `rustidian-drawing-plugin` + `src/plugins/drawing.rs`.
  - Gate `guest_files`, `elsewhere_scan`, `reveal_in_file_manager`, and `external_html_browser` via `VaultCapabilities`.
- **Verification Gate**:
  - `cargo test --workspace` + `tests/undo_input_behavior.rs`
  - Full Linux GUI smoke suite via `tests/gui_smoke.py` covering `startup`, `background-io`, `deletion-undo`, `title`, `tasks`, `properties`, `table-edit`, `table-select`, `table-edges`, `page-preview`, `note-dialogs`, `quick-create`, `reading-links`, `drawing`, `drawing-gestures`, `drawing-menu`, `drawing-library`, and `settings`
  - Verify zero startup/memory regression on `demo-vault/` and benchmark suite

### Phase 3: `rustidian-server` Core REST + SSE & `RemoteClient`
- **Work**:
  - Implement `crates/rustidian-server` with `/v1/*` endpoints ([api/openapi.yaml](./api/openapi.yaml)), atomic CAS `ETag`/`If-Match` (`412 Precondition Failed`), server-side `.trash` + `TrashReceipt`, `notify` + mutation SSE broker (`Last-Event-ID`), and `AuthMode::None` (UDS `0600` / loopback) with auth-layer hooks ready for `AuthMode::OAuth2Embedded` and `AuthMode::OAuth2External` (including PATs).
  - Implement `RemoteClient`, `RemoteVaultBackend`, `RemoteAssetProvider` (with bounded disk LRU cache), `RemoteHistoryClient`, and `RemoteProfileClient` in `crates/rustidian-client`.
  - Run the **exact same trait conformance test suite** from Phase 1 against both `LocalClient` and `RemoteClient` (loopback & UDS).
- **Verification Gate**:
  - `cargo test --workspace` (shared trait conformance suite passes 100% on both `LocalClient` and `RemoteClient`)
  - Conflict, SSE reconnect (`Last-Event-ID` & `VaultResyncRequired`), and self-save deduplication integration tests
  - `tests/gui_smoke.py` run with GUI pointed at a local `rustidian-server` daemon instance on a disposable copy of `demo-vault/`

### Phase 4: `rustidian-cli` & MCP Server (`/mcp` + `stdio`)
- **Work**:
  - Implement `crates/rustidian-cli` consuming only `rustidian-client` ([CLI_SURFACE.md](./CLI_SURFACE.md)).
  - Implement MCP Streamable HTTP (`/mcp`) and `rustidian-server --stdio` matching [api/mcp-contract.json](./api/mcp-contract.json).
- **Verification Gate**:
  - CLI end-to-end tests running identical command scripts against (a) a local folder via `LocalClient`, (b) a local daemon UDS, and (c) an HTTP server
  - MCP protocol contract tests validating schemas, error codes, CAS conflict reporting, and read/write isolation

### Phase 5: OAuth 2.1, Multi-User RBAC/ACLs, Audit Log & Admin UI
- **Work**:
  - Implement optional `AuthMode::OAuth2Embedded` and `AuthMode::OAuth2External` (OAuth 2.1 AS/RS, PKCE, DCR/CIMD, scoped tokens & Personal Access Tokens), user/invite store, per-vault ACL enforcement, and append-only audit log in `rustidian-server` ([api/AUTH_AND_MCP.md](./api/AUTH_AND_MCP.md)).
  - Implement `AccountClient` and `AdminClient` in `RemoteClient` and the native Server/Account/Admin views in the GUI ([USER_MANAGEMENT_UI.md](./USER_MANAGEMENT_UI.md)).
- **Verification Gate**:
  - Security & authorization test matrix (unauthorized access, cross-vault ACL isolation, revoked tokens, PKCE mismatch, audit trail completeness)
  - `tests/gui_smoke.py` additions for server switcher, sign-in flow, read-only vault gating, and admin panels

### Phase 6: Android Remote Support & Hardening
- **Work**:
  - Wire Android OAuth browser callback (`rustidian://oauth/callback`), lifecycle SSE pause/resume, and offline status UX in `android/` + `src/android_host.rs`.
  - End-to-end parity verification against [SURFACE_PARITY.md](./SURFACE_PARITY.md) and release packaging updates (`docs/RELEASING.md`, `justfile`, CI workflows).
- **Verification Gate**:
  - Android cross-compilation & CI checks (`cargo check --manifest-path android/Cargo.toml`)
  - Full workspace lint, test, OpenAPI/MCP contract validation, and GUI smoke verification on release candidate binaries
