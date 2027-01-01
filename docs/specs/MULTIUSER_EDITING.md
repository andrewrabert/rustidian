# Rustidian Multiuser Collaborative Editing Specification

**Status:** Draft (Implementation-Ready Specification)  
**Edition:** Rust 2024 (`rust-version = "1.95"`)  
**Wire Subprotocol:** `rustidian.collab.v1`  
**Companion Specs:** [Spec Index](./README.md) · [Client–Server Architecture](./CLIENT_SERVER_ARCHITECTURE.md) · [Auth & MCP](./api/AUTH_AND_MCP.md) · [OpenAPI 3.1](./api/openapi.yaml) · [MCP Contract](./api/mcp-contract.json) · [User Management UI](./USER_MANAGEMENT_UI.md) · [CLI Surface](./CLI_SURFACE.md) · [Surface Parity](./SURFACE_PARITY.md)

---

## 1. Goals, Non-Goals & Invariants

### 1.1 Goals

1. **Real-Time Co-Editing Without Compromising Plain Markdown**:
   - Enable multiple users—across Linux/macOS desktop GUI, Android GUI, local daemon windows, CLI, HTTP clients, and AI/MCP agents—to edit the same Markdown note concurrently with sub-100 ms convergence, live remote cursors, and zero lost keystrokes.
   - Keep the on-disk vault strictly an ordinary folder of UTF-8 Markdown, Excalidraw scenes, and binary attachments—materialized atomically without hidden frontmatter keys, wrapper formats, or files written inside `<vault>/` or `<vault>/.obsidian/`.
2. **Structured Drawing & Binary Attachment Concurrency**:
   - Provide conflict-free element-level co-editing for Excalidraw scenes (`.excalidraw` / `.excalidraw.md`) when enabled, and lightweight renewable **advisory lease locks** for binary attachments and non-CRDT files.
3. **Offline-Resilient Convergence**:
   - Allow desktop and Android clients to keep editing seamlessly while disconnected from a remote server, persisting unacknowledged CRDT deltas to a permission-restricted local WAL and converging cleanly on reconnect via WebSocket sync or HTTP fallback.
4. **Backend-Blind UI & Zero-CRDT Local Embedded Mode**:
   - Expose all collaborative capabilities behind a single optional Rust trait seam (`VaultBackend::collab(&self) -> Option<&dyn CollabClient>`).
   - Mode 1 (**Local Embedded**) returns `None` and pays **zero** CRDT memory, CPU, or disk overhead—preserving sub-second cold startup and the ~98 MiB baseline footprint.
   - Mode 2 (**Local Daemon**, e.g., two desktop windows + CLI + local MCP sharing one daemon) and Mode 3 (**Remote Server**) implement `CollabClient` identically so `editor_ui.rs` remains 100% server-blind.
5. **First-Class Stateless HTTP, CLI & MCP Interoperability**:
   - Existing stateless `GET`/`PUT` (with `If-Match`) clients keep working unmodified.
   - Stateless callers (CLI scripts, HTTP automations, Claude/ChatGPT MCP agents) gain concurrent surgical editing via `PATCH /v1/vaults/{vault_id}/notes/{path}` (`patchNote`) and offline/batch CRDT sync via `POST /v1/vaults/{vault_id}/notes/{path}:collab/sync` (`syncNoteCollab`), seamlessly merging into live human editing sessions.

### 1.2 Non-Goals

- **No proprietary vault file format or database-only storage**: the canonical source of truth for portability, Git, and external tools remains ordinary UTF-8 Markdown files on disk.
- **No `.obsidian/` writes**: `.obsidian/*.json` stays strictly read-only.
- **No peer-to-peer WebRTC / decentralized mesh**: `rustidian-server` is the single authoritative hub per vault (both in Mode 2 Local Daemon and Mode 3 Remote Server), ensuring deterministic RBAC/ACL enforcement, auditability, and atomic disk materialization.
- **No binary CRDTs**: images, PDFs, audio, video, and opaque binaries use advisory lease locks + CAS revisions rather than byte-level CRDT merging.
- **No unverified cross-platform claims**: Linux verification via real windows (`tests/gui_smoke.py --section collab`) is required before claiming GUI parity.

### 1.3 Hard Invariants (Must Never Regress)

| Invariant | Implementation Guarantee |
| --- | --- |
| **Ordinary Markdown bytes on disk** | CRDT state, vector clocks, tombstones, and op logs live exclusively in server-side sidecar storage (`<server-state>/collab/<vault_id>/`) and client-side WAL (`$XDG_STATE_HOME/rustidian/collab-wal/`). Vault folders contain only exact UTF-8 Markdown bytes (preserving `\r\n` vs `\n`, trailing newlines, frontmatter key order, and YAML comments). |
| **Atomic disk materialization** | Every flush writes exact materialized UTF-8 bytes through `rustidian-core`'s `NamedTempFile` + `sync_all()` + permission preservation + atomic `persist()`, guarded by last-materialized digest comparison. |
| **External-change detection & ingestion** | Out-of-band edits on server disk (`vim`, `git pull`, Syncthing) are never silently clobbered. Before every flush and on `notify` watcher events, the server diffs last-materialized bytes → current disk bytes via `imara-diff` and injects a synthetic `external-fs` CRDT transaction. |
| **Symlink & path-traversal rejection** | Every collab subscription, patch, sync, flush, presence path, and lock path validates `VaultPath` (no leading `/`, no `..`, no NUL bytes) and opens disk targets via `openat` + `O_NOFOLLOW` + regular-file verification. |
| **Per-user chronological Undo/Redo** | Local `Ctrl+Z` / `Ctrl+Shift+Z` undoes **only** the local session's own CRDT transactions (never another collaborator's edits), preserves Rustidian's 500 ms pause / 1 s checkpoint grouping, and remains chronologically interleaved with `deletion_undo` (`u64::MAX - seq`) and `table_layout` markers. |
| **Non-blocking UI frames & zero idle CPU** | All CRDT WebSocket I/O, WAL persistence, and encoding/decoding execute off the UI thread via `ClientBridge` with `egui::Context::request_repaint()` wakeups. Idle open collab tabs schedule zero background repaints when no remote updates arrive. |
| **Strict RBAC/ACL & mid-session revocation** | Read-only users (`viewer` role or `VaultPermission::Read`) can observe live edits and cursors (optional) but cannot mutate CRDT state; revoking a user's grant, suspending their account, or revoking an OAuth client/PAT takes effect immediately on open WebSockets. |

### 1.4 Canonical Surface Contract Summary

All downstream specs (`openapi.yaml`, `mcp-contract.json`, `CLI_SURFACE.md`, `SURFACE_PARITY.md`, `USER_MANAGEMENT_UI.md`) align verbatim to the contract below:

- **WebSocket Endpoint & Subprotocol**: `GET /v1/vaults/{vault_id}/collab/ws` with `Sec-WebSocket-Protocol: rustidian.collab.v1`.
- **Server Capabilities (`GET /v1/capabilities` → `CapabilitiesResponse`)**:
  - `features.realtime_collab: bool`
  - `limits.max_collab_editors_per_note: u32` (default `32`)
  - `limits.collab_flush_debounce_ms: u32` (default `1500`)
  - `limits.max_collab_update_bytes: u64` (default `1048576` — 1 MiB)
- **Vault Capabilities (`VaultCapabilities`)**:
  - `realtime_collab: bool` (true when server supports `realtime_collab` AND vault `collab.enabled == true`; always `false` in Mode 1 Local Embedded)
  - `advisory_locks: bool` (true on Daemon / Remote servers supporting `/locks`; `false` in Mode 1 Local Embedded)
- **Vault Settings (`GET/PATCH /v1/vaults/{vault_id}/settings`)**:
  ```json
  {
    "collab": {
      "enabled": true,
      "max_editors_per_note": 32,
      "flush_debounce_ms": 1500,
      "show_agent_presence": true,
      "excalidraw_crdt": true
    }
  }
  ```
- **13 New HTTP Operations**:
  1. `PATCH /v1/vaults/{vault_id}/notes/{path}` (`patchNote`)
  2. `GET /v1/vaults/{vault_id}/collab/ws` (`connectCollabWs`)
  3. `GET /v1/vaults/{vault_id}/collab/sessions` (`listCollabSessions`)
  4. `GET /v1/vaults/{vault_id}/notes/{path}:collab` (`getNoteCollabStatus`)
  5. `POST /v1/vaults/{vault_id}/notes/{path}:collab/sync` (`syncNoteCollab`)
  6. `POST /v1/vaults/{vault_id}/notes/{path}:collab/flush` (`flushNoteCollab`)
  7. `GET /v1/vaults/{vault_id}/presence` (`getVaultPresence`, query `path`)
  8. `PUT /v1/vaults/{vault_id}/presence` (`setVaultPresence`)
  9. `GET /v1/vaults/{vault_id}/locks` (`listVaultLocks`, query `prefix`)
  10. `POST /v1/vaults/{vault_id}/locks/{path}` (`acquireEntryLock`)
  11. `DELETE /v1/vaults/{vault_id}/locks/{path}` (`releaseEntryLock`, query `lock_id`, `force`)
  12. `GET /v1/admin/collab/sessions` (`adminListCollabSessions`, query `vault_id`, `user_id`, `cursor`, `limit`)
  13. `DELETE /v1/admin/collab/sessions/{session_id}` (`adminDisconnectCollabSession`)
- **4 New Canonical SSE Events** (expanding `VaultEventEnvelope.event` from 20 to 24):
  - `collab.session_started`
  - `collab.session_ended`
  - `collab.presence_changed`
  - `lock.changed`
- **2 New Canonical RFC 9457 Error Codes** (expanding `ProblemCode` from 15 to 17):
  - `locked` (HTTP `423 Locked`) — active advisory lock owned by another user/session
  - `collab_limit_reached` (HTTP `409 Conflict`) — max concurrent editors on note exceeded
- **Extended `RevisionMismatchProblem` (`412 Precondition Failed`)**:
  - Adds optional `active_collab_session: bool` and `active_editors_count: u32` so stateless `PUT` clients know a live CRDT session is active and can switch to `patchNote` or `syncNoteCollab`.

---

## 2. CRDT Data Model & Dual-Layer Storage Architecture

### 2.1 Dual-Layer Architecture Overview

Rustidian separates **ephemeral/operational collaboration state** (CRDT op logs, vector clocks, awareness) from **canonical on-disk vault files** (ordinary UTF-8 Markdown). The vault directory remains untouched by CRDT metadata at all times.

```mermaid
flowchart TD
    subgraph Clients["Connected Clients (Desktop GUI, Android, CLI, MCP)"]
        C1["Editor A (CollabDocHandle + local CRDT + WAL)"]
        C2["Editor B (CollabDocHandle + local CRDT + WAL)"]
        MCP["MCP / CLI / HTTP (patchNote / syncNoteCollab)"]
    end

    subgraph Server["rustidian-server (Per-Vault Collab Room Manager)"]
        WS["WS Broker (rustidian.collab.v1) + HTTP /collab/*"]
        ROOM["Active CollabRoom (In-Memory UTF-8 Text CRDT / Excalidraw Map CRDT)"]
        SIDECAR["Server Sidecar Store (server-state/collab/vault_id/*.collab or redb)"]
        FLUSHER["Debounced Atomic Materializer (default 1500ms + last-leave + :flush)"]
        INGEST["External-FS Diff Ingestor (notify + imara-diff -> origin: external-fs)"]
        SSE["SSE Event Broker (24 canonical events)"]
        REC["File Recovery Recorder (redb)"]
    end

    subgraph Disk["Vault Folder on Disk (Zero CRDT Files Inside)"]
        MD["Ordinary UTF-8 Markdown & .excalidraw Files"]
    end

    C1 <-->|"doc_update / awareness / ack"| WS
    C2 <-->|"doc_update / awareness / ack"| WS
    MCP -->|"PATCH notes/{path} or POST :collab/sync"| WS
    WS <--> ROOM
    ROOM <-->|"persist incremental updates + compaction epoch"| SIDECAR
    ROOM -->|"materialized UTF-8 bytes"| FLUSHER
    FLUSHER -->|"NamedTempFile + sync_all + persist"| MD
    FLUSHER -->|"periodic / explicit checkpoint"| REC
    MD -->|"out-of-band edit (vim / git / Syncthing)"| INGEST
    INGEST -->|"synthetic CRDT tx (origin=external-fs)"| ROOM
    ROOM -->|"note.upserted + collab.* + lock.changed"| SSE
```

### 2.2 UTF-8 Text CRDT Model (`rustidian.collab.v1`)

1. **Algorithmic Requirements**:
   - Uses a deterministic, non-interleaving sequence CRDT in Rust—RGA/Fugue-compatible (such as `yrs` / Yjs v1-v2 encoding or `loro` FugueMax)—wrapped behind a versioned `rustidian.collab.v1` binary payload envelope so storage and wire frames remain upgradeable.
   - **Strict UTF-8 Byte/Scalar Indexing**: Internal CRDT text positions MUST align strictly on UTF-8 Unicode scalar boundaries (never splitting a multi-byte character or CRLF surrogate, and rejecting NUL bytes `\0` and invalid UTF-8).
   - **Deterministic Total Order**: Every insertion block carries a unique `(actor_id: u64, clock: u64)` ID; concurrent insertions at the same anchor break ties deterministically by `actor_id` (ascending), guaranteeing **Strong Eventual Consistency (SEC)**: any two peers that receive the same set of updates in any order converge to bit-identical UTF-8 Markdown bytes.
   - **Run-Length Encoded Updates**: Consecutive typing from a single actor coalesces into contiguous CRDT items, keeping typical keystroke updates under 40–120 bytes and full-document snapshots compact (typically 1.1×–1.4× raw Markdown size after compaction).

2. **Coordinate Mapping (`ByteOffset` ↔ `CharIndex` ↔ `RelativeAnchor`)**:
   - `rustidian-core` (`imara-diff`, YAML frontmatter spans, `patchNote` byte ranges, `pulldown-cmark` spans) operates on **UTF-8 byte offsets**.
   - `egui::TextEdit` (`CCursor`) operates on **Unicode scalar (`char`) indices**.
   - Remote cursors and selections travel over the wire as **CRDT relative positions** (`RelativeAnchor { item_id: Option<(actor_id, clock)>, assoc: Assoc }`, where `Assoc::After` sticks right and `Assoc::Before` sticks left).
   - `CollabDocHandle` maintains an O(log N) piecewise/rope index mapping `RelativeAnchor` ↔ `utf8_byte_offset` ↔ `char_index` so remote cursors resolve in microseconds on every egui frame without scanning the full document.

3. **Actor ID Allocation**:
   - `actor_id: u64` is server-assigned per WebSocket session or offline client registration (cryptographically random 53-bit safe integer or monotonic server-allocated `u64`, with `actor_id = 0` reserved exclusively for server-synthesized cold-seed and `external-fs` / `http-patch` transactions).
   - Clients MUST NEVER reuse an `actor_id` across two different devices or after losing local WAL state; if a client clears its WAL, it obtains a fresh `actor_id` on next `welcome` to prevent Lamport clock collisions.

### 2.3 Server-Side Sidecar Storage & Compaction Policy

1. **Storage Location (Strict Vault Isolation)**:
   - Stored exclusively under `<server-state>/collab/<vault_id>/`—either as a per-vault `redb` database (`collab.redb` with tables `docs_meta`, `doc_snapshots`, `doc_updates`, `doc_relocations`) or per-doc append-only sidecar files (`<doc_id>.collab`) indexed by a `redb` catalog.
   - **Hard Rule**: CRDT sidecars are **NEVER** stored inside `<vault_root>/` or `<vault_root>/.obsidian/`. Copying `<vault_root>/` to a USB stick or Git repository produces 100% pure ordinary Markdown.
   - Each tracked document has an immutable server-assigned `doc_id: Uuid` mapped bidirectionally to its current `VaultPath` in `docs_meta` (`path -> doc_id`, `doc_id -> path`, `compaction_epoch: u64`, `min_supported_sv`, `last_materialized_sha256`, `last_materialized_rev`).

2. **Cold-Note Seeding**:
   - When a collaborator subscribes to a note that has no active `CollabRoom` and no existing CRDT sidecar:
     1. Read exact on-disk UTF-8 bytes through `rustidian-core` (`open_vault_file` with `O_NOFOLLOW`, rejecting NUL bytes and files exceeding `limits.max_note_bytes`).
     2. Initialize a fresh CRDT document with `compaction_epoch = 1`, insert the exact bytes under reserved `actor_id = 0` (clock `0..len`), and record `last_materialized_sha256` and `last_materialized_rev`.
     3. Persist the initial snapshot to the sidecar store only once at least one mutating transaction occurs (read-only observers on cold notes incur zero sidecar disk writes).
   - If a sidecar already exists on disk (from an earlier session), the server loads the sidecar and immediately runs an **External-FS reconciliation check** (§2.5) against the current on-disk Markdown file before serving `doc_sync_step1`.

3. **Bounded Compaction & Garbage Collection**:
   - Unbounded CRDT tombstones would degrade memory and cold-load speed over months of editing.
   - **Compaction Trigger**: When a document's sidecar update log exceeds `256` incremental frames OR deleted tombstones exceed `35%` of live bytes (and at least `compaction_window_hours`, default `168h` / 7 days, have elapsed since the previous compaction, or explicitly after `30 days` of zero active editors):
     1. Snapshot the current live text + active structural state into a clean compacted CRDT snapshot with `compaction_epoch += 1`.
     2. Retain `prev_state_vector` metadata so the server knows whether an incoming offline client's `state_vector` predates the compaction boundary.
   - **Offline Client Behind Compaction Boundary (Full-Snapshot Fallback)**:
     - If a reconnecting client sends a `state_vector` whose `compaction_epoch` is older than the server's current `compaction_epoch` (or whose clocks were pruned):
       - The server does **NOT** silently drop the client's offline edits.
       - Instead, the server sends `doc_sync_step2` with `reset_required: true`, the full compacted snapshot, and the client's last-known `base_text` digest.
       - The client computes a minimal `imara-diff` between its offline local `base_text` (saved in its local WAL header) and its current offline buffer, rebases those edits onto the server's compacted CRDT snapshot as a fresh local transaction, and pushes the resulting update—guaranteeing convergence with zero silent data loss even after weeks offline.
   - **Idle Sidecar Pruning**: If a note has had zero collab sessions for `collab.sidecar_retention_days` (default `30` days) and its materialized disk bytes match `last_materialized_sha256`, the server may prune the sidecar completely (reverting the note to a cold note).

### 2.4 Atomic Disk Materialization

The on-disk Markdown file MUST stay fresh for `git`, backups, search indexing, Dataview, backlinks, and external tools without thrashing the filesystem on every keystroke.

1. **Flush Triggers**:
   - **Debounced flush**: `collab.flush_debounce_ms` (default `1500 ms`, configurable `250..=10000 ms`) after the last CRDT mutation, with a **max-dirty ceiling** of `10_000 ms` (so continuous rapid typing still materializes to disk at least once every 10 seconds).
   - **Last-editor-leave flush**: Immediate synchronous flush when the last write-capable participant unsubscribes or disconnects from a `CollabRoom`.
   - **Explicit flush**: `POST /v1/vaults/{vault_id}/notes/{path}:collab/flush` (`flushNoteCollab`), optionally forcing a File Recovery snapshot (`capture_recovery: true`).
   - **Graceful server shutdown**: Flushes all dirty `CollabRoom`s atomically before exit.
   - **Pre-structural-op flush**: Before any `entry_rename`, `entry_move`, `entry_trash`, `duplicate`, or `copy` targeting an active document.

2. **Atomic Write Sequence (Double-Checked External-Edit Guard)**:
   1. Acquire the per-document materialization lock (non-blocking to WS frame ingestion; CRDT continues accepting edits into memory).
   2. Read current disk bytes & SHA-256 via `open_vault_file` (`O_NOFOLLOW`).
   3. **Pre-flush external-edit check**: If disk SHA-256 differs from `last_materialized_sha256`, **abort the flush**, run External-FS Diff Ingestion (§2.5) to merge disk changes into the CRDT, broadcast the resulting `external-fs` update, and re-materialize the merged bytes!
   4. Write exact materialized UTF-8 bytes to a sibling `NamedTempFile` in the same parent directory, preserve POSIX file mode, call `sync_all()`, and atomically `persist()` over target path.
   5. Update `last_materialized_sha256`, `last_materialized_rev`, `VaultSnapshot` index (backlinks, tags, aliases, search, Dataview), and emit:
      - `doc_ack` with `materialized_revision` to WS collaborators,
      - `note.upserted` SSE event (with `mutation_id` / `collab_flush: true`) for non-WS listeners and file-tree/backlink refresh,
      - Coalesced File Recovery snapshot into `redb` per vault `recovery_config` interval.

### 2.5 External Filesystem Edit Ingestion (`origin = "external-fs"`)

When a file with an active `CollabRoom` (or warm sidecar) is modified directly on server disk outside `rustidian-server` (e.g., `vim`, `git pull`, `sed`, Syncthing):

1. The server's `notify` watcher (150 ms burst debounce, ignoring self-flushed `(path, sha256)` pairs) or the pre-flush check detects `disk_sha256 != last_materialized_sha256`.
2. Read the new UTF-8 bytes from disk (if invalid UTF-8 or NUL bytes appear, refuse ingestion, log warning, mark room `disk_diverged`, and notify clients via `error` frame rather than corrupting CRDT state; if the file was deleted on disk, transition through §2.7).
3. Compute a minimal line/token/character diff from `last_materialized_text` → `new_disk_text` using `imara-diff` (reusing the crate already in `rustidian-core`—zero new dependency!).
4. Convert the diff hunks into minimal UTF-8 byte-range delete/insert operations and apply them in **one atomic CRDT transaction** tagged `origin = "external-fs"` under `actor_id = 0`.
5. Update `last_materialized_sha256` and `last_materialized_rev`. If concurrent in-memory CRDT edits had not yet been flushed, the merged CRDT state now contains **both** the external disk edit and the concurrent collaborator edits, so the server immediately schedules a materialization flush to persist the converged result back to disk.
6. Broadcast the `doc_update` frame (`origin: "external-fs"`) to every subscribed WS collaborator and emit `note.upserted` on SSE.

```mermaid
sequenceDiagram
    participant A as Editor A (WS)
    participant S as rustidian-server (CollabRoom)
    participant FS as Vault Disk (Markdown)
    participant Ext as External Tool (git pull / vim)

    A->>S: doc_update (insert paragraph in §3)
    S->>S: Apply to CRDT (unflushed in-memory)
    Ext->>FS: Write new heading in §1
    FS-->>S: notify event (disk_sha256 != last_materialized_sha256)
    S->>FS: Read new disk bytes (O_NOFOLLOW)
    S->>S: imara-diff(last_materialized -> disk_bytes)
    S->>S: Apply synthetic CRDT tx (origin="external-fs")
    S-->>A: doc_update (origin="external-fs", §1 heading)
    S->>FS: Atomic flush (converged §1 + §3) via NamedTempFile + persist
    S-->>A: doc_ack (materialized_revision="rev_43_...")
```

### 2.6 Frontmatter & Properties Safety

`PATCH /v1/vaults/{vault_id}/notes/{path}:properties/{key}` and `DELETE .../properties/{key}` MUST remain safe during live collaborative editing:

- When no `CollabRoom` is active, existing surgical byte-span editing (`rustidian-core`) runs directly on disk.
- When a `CollabRoom` **is** active:
  1. Parse YAML frontmatter from the **live materialized CRDT text** (not stale disk bytes).
  2. Apply the exact same strict safety checks (reject YAML anchors/aliases, flow-style root mapping, duplicate keys, or syntax errors with `422 unprocessable_entity`).
  3. Compute the exact UTF-8 byte range `(start_byte, end_byte, replacement)` for the target property key/value (or frontmatter block insertion).
  4. Apply that byte-range replacement as a targeted CRDT transaction (`origin = "http-property"`), preserving all YAML comments, neighboring frontmatter keys, and concurrent edits in the Markdown body!
  5. Broadcast `doc_update` to live WS collaborators and schedule standard debounced (or immediate) disk materialization.

### 2.7 Rename, Move & Trash During Active Collab Sessions

Structural operations (`entry_rename`, `entry_move`, `entry_trash`) coordinate atomically with the `CollabRoomManager`:

1. **Rename / Move (`execute_rename` / `move_entries`)**:
   - **Pre-lock & Flush**: Briefly pause new disk flushes for affected `doc_id`(s) and flush pending CRDT bytes atomically to disk.
   - **Atomic Path Migration**: Move the file on disk via `rustidian-core` and atomically remap `docs_meta` (`old_path -> new_path`) while keeping the **exact same `doc_id` and live CRDT state** (zero disconnect, zero lost keystrokes!).
   - **Link Rewriting**: For every other note whose wiki/Markdown links are rewritten by `finish_link_updates`:
     - If that referencing note has an active `CollabRoom`, apply each link rewrite as a targeted CRDT byte-range replacement (`origin = "link-rewrite"`) rather than writing behind the room's back!
     - Otherwise, update via standard atomic CAS write on disk.
   - **WS Notification**: Send `doc_relocated { doc_id, old_path, new_path, revision }` to all subscribers of the moved document so client tabs seamlessly update their path, title, and local WAL mapping without closing the editor.
2. **Trash / Delete (`trash_entries` or external disk deletion)**:
   - Flush final CRDT state to disk before moving to server `.trash/<receipt_id>/` (preserving the latest collaborative work inside the `TrashReceipt` for undo!).
   - Archive the sidecar snapshot alongside the `TrashReceipt` (TTL-bound) so `restore_trash` can seamlessly restore the exact bytes.
   - Close the `CollabRoom`, emit `doc_closed { doc_id, path, reason: "trashed" | "deleted_externally", final_revision }` to all subscribed WS clients, and emit `collab.session_ended` + `note.deleted` on SSE.
   - Client tabs receiving `doc_closed` transition cleanly to a non-destructive read-only / "Note was moved to trash" state (offering local copy or close) without losing unsaved local buffer visibility.

---

## 3. Structured Drawings & Binary Attachments Concurrency

### 3.1 Excalidraw Collaborative Editing (`.excalidraw` / `.excalidraw.md`)

Rustidian natively parses and preserves Excalidraw documents (`src/excalidraw.rs::Drawing`), retaining surrounding Markdown notes (for `.excalidraw.md` fenced ` ```json ` / ` ```compressed-json ` blocks) and unknown JSON properties.

1. **Element-Level LWW-Map CRDT (`collab.excalidraw_crdt == true`)**:
   - When a user opens an Excalidraw document in a vault with `collab.enabled == true && collab.excalidraw_crdt == true`, the `CollabRoom` runs a **Hybrid Document CRDT**:
     - `elements`: **LWW-Map CRDT** keyed by Excalidraw element `id: String`. Each entry stores the full JSON element object and resolves concurrent updates deterministically using Excalidraw's own native versioning tuple:
       ```text
       winner = max_by (element.version: u64, element.versionNonce: u64, actor_id: u64)
       ```
       Deletions follow Excalidraw's native `isDeleted: true` tombstone with incremented `version`, naturally preventing resurrection races.
     - `element_order`: **Fractional index / RGA order list** of element IDs for deterministic z-order (`bringForward`, `sendBackward`, `toFront`, `toBack`).
     - `app_state_shared`: LWW-Register for shared scene properties (`viewBackgroundColor`, `gridSize`); strictly excludes per-user viewport state (`scrollX`, `scrollY`, `zoom`, `selectedElementIds`, `activeTool`), which stay local/awareness-only.
     - `files`: Add-only Map CRDT keyed by embedded image `fileId` (`dataURL`, `mimeType`, `created`).
     - `surrounding_markdown` (for `.excalidraw.md` only): Standard UTF-8 Text CRDT for prose/frontmatter outside the fenced `Drawing` JSON block, preserving `Drawing::serialize()`'s exact preservation of non-drawing Markdown and original `\r\n` vs `\n` line endings.
   - **Awareness for Drawings**: Collaborators broadcast `drawing_pointer: { x: f64, y: f64, tool: String, selected_element_ids: Vec<String> }` over `awareness_update` so Drawboard renders live peer pointers and selection halos via `plugin_protocol` v4 (without giving the plugin network access).
   - **Materialization**: Debounced atomic flush serializes the converged `Drawing` back to exact `.excalidraw` JSON or `.excalidraw.md` fenced Markdown on disk.

2. **Fallback Mode (`collab.excalidraw_crdt == false`)**:
   - When `collab.excalidraw_crdt` is disabled in vault settings, Drawboard automatically acquires an advisory lock via `POST /v1/vaults/{vault_id}/locks/{path}` before entering edit mode, and opens in read-only inspection mode with a lock banner if another collaborator holds the lock.

### 3.2 Advisory Lease Locks for Binary Attachments & Non-CRDT Files

Non-text assets (PDFs, images, audio, video, archives) and CRDT-disabled files use explicit **advisory lease locks**:

- **Lock Semantics**:
  - Locks are **lease-based** with TTL (`ttl_seconds`, default `120`, min `15`, max `600`) and renewable via repeated `POST /v1/vaults/{vault_id}/locks/{path}` by the same `(user_id, lock_id)` before expiry (clients heartbeat at `ttl / 2`).
  - Expired leases are automatically reaped by the server—crashed or offline clients can **never** permanently wedge a file.
  - **Enforced Writes**: Any `PUT /v1/vaults/{vault_id}/attachments/{path}`, `PUT /notes/{path}`, `PATCH /notes/{path}`, `rename`, `move`, or `trash` targeting a locked path (or a folder containing a locked path) MUST include `X-Rustidian-Lock-Id: <lock_id>` (or `lock_id` parameter) matching the active lease; otherwise the server rejects the write with **`423 Locked`** (`ProblemCode::Locked`).
  - **Force Release**: Only the lock owner (`user_id == lock.owner_user_id`), a user with `VaultPermission::Admin` on that vault, or a server `owner`/`admin` may release a lock (`force=true` required to break another user's active lease; logged to the audit log as `lock.force_released`).
  - **Lock Schema (`AdvisoryLock`)**:
    ```json
    {
      "lock_id": "lck_01J8Z7K3...",
      "vault_id": "demo",
      "path": "Assets/Architecture.pdf",
      "owner_user_id": "usr_alice",
      "owner_display_name": "Alice Rivera",
      "client_kind": "desktop",
      "reason": "Annotating diagram",
      "acquired_at": "2026-04-15T14:30:00Z",
      "expires_at": "2026-04-15T14:32:00Z"
    }
    ```
  - **`423 Locked` ProblemDetails (`LockedProblem`)**:
    ```json
    {
      "type": "https://rustidian.dev/problems/locked",
      "title": "Resource locked",
      "status": 423,
      "code": "locked",
      "detail": "Assets/Architecture.pdf is currently locked by Alice Rivera until 2026-04-15T14:32:00Z.",
      "lock": {
        "lock_id": "lck_01J8Z7K3...",
        "path": "Assets/Architecture.pdf",
        "owner_user_id": "usr_alice",
        "owner_display_name": "Alice Rivera",
        "expires_at": "2026-04-15T14:32:00Z"
      }
    }
    ```

---

## 4. Multiplexed WebSocket Wire Protocol (`rustidian.collab.v1`) & HTTP Operations

### 4.1 Connection Establishment & Handshake

- **Endpoint**: `GET /v1/vaults/{vault_id}/collab/ws` (`connectCollabWs`)
- **Required Subprotocol Header**: `Sec-WebSocket-Protocol: rustidian.collab.v1`
  - Server echoes `Sec-WebSocket-Protocol: rustidian.collab.v1` on `101 Switching Protocols`. Unsupported subprotocols fail with `400 invalid_request` (or `426 Upgrade Required`).
- **Authentication**:
  - **Native Desktop, Android, CLI & Server-to-Server Clients**: Standard `Authorization: Bearer <oauth_jwt_or_pat>` HTTP header during the WebSocket upgrade handshake.
  - **Constrained / Browser WebSocket Clients** (which cannot attach custom `Authorization` headers): Either pass a short-lived single-use WS ticket or subprotocol bearer channel (`Sec-WebSocket-Protocol: rustidian.collab.v1, rustidian.auth.<ticket>` where `<ticket>` is a 30 s single-use opaque ticket never placed in URL query strings, keeping tokens out of proxy/access logs).
  - Requires `vaults:read` + `notes:read` scope and at least `VaultPermission::Read` on `{vault_id}` to connect; subscribing in `write` mode additionally requires `notes:write` scope and `VaultPermission::Write` (and non-`viewer` `ServerRole`).
- **Strict `Origin` Header Check**:
  - Identical to `/mcp` ([AUTH_AND_MCP.md](./api/AUTH_AND_MCP.md) §5.1): absent `Origin` is permitted for native clients; present `Origin` MUST match `public_base_url`, loopback origin, or `collab.allowed_origins`; otherwise rejected with `403 forbidden` before upgrade.
- **Multiplexing**: A client opens **at most ONE WebSocket per open vault**. Multiple open tabs in the same vault multiplex over that single socket using `doc_id` / `path` routing, eliminating connection storms and proxy socket exhaustion.

### 4.2 Wire Frame Envelope & Message Catalog

Every WebSocket text frame is a UTF-8 JSON object conforming to `CollabWireFrame` (binary CRDT updates are base64url-encoded inside JSON, or optionally framed in binary WebSocket messages prefixed with a 1-byte message tag + 16-byte `doc_id` UUID when negotiated in `hello.extensions: ["binary_updates"]` to eliminate base64 overhead on large pastes).

**Common Envelope Fields**: `type` (required string discriminator), optional `doc_id` (opaque server doc ID) or `path` (`VaultPath`).

#### Client → Server Frames

| `type` | Required / Key Fields | Semantics |
| :--- | :--- | :--- |
| `hello` | `protocol: "rustidian.collab.v1"`, `client_kind: "desktop" \| "android" \| "cli" \| "mcp" \| "http"`, `client_version`, `device_id`, `extensions?: ["binary_updates"]` | Sent first after WS upgrade. Negotiates capabilities and requests a server `session_id` + `actor_id`. |
| `subscribe_doc` | `path`, `mode: "read" \| "write"`, `state_vector?: base64`, `compaction_epoch?: u64`, `base_sha256?: string` | Subscribes an open tab to a note or Excalidraw drawing. Server enforces `notes:write` + `VaultPermission::Write` + `max_editors_per_note` when `mode == "write"`. |
| `unsubscribe_doc` | `doc_id` | Cleanly detaches a closed tab from the room (triggers immediate flush if last editor). |
| `doc_update` | `doc_id`, `client_seq: u64`, `mutation_id: string`, `update: base64` | Pushes an encoded CRDT delta (size strictly `<= limits.max_collab_update_bytes`). Rejected with `error(forbidden)` if session is read-only. |
| `awareness_update` | `doc_id`, `cursor?: RelativeSelection`, `mode?: "live" \| "source" \| "reading" \| "drawing"`, `active_table_cell?: { table: u32, row: u32, col: u32 }`, `drawing_pointer?: DrawingPointer`, `editing_section?: string` | Ephemeral presence/cursor broadcast (throttled client-side to <= 15 Hz, never persisted to disk). |
| `ping` | `ts_ms: i64` | Client keepalive / RTT measurement. |

#### Server → Client Frames

| `type` | Required / Key Fields | Semantics |
| :--- | :--- | :--- |
| `welcome` | `session_id`, `actor_id: u64`, `user_id`, `display_name`, `effective_permission: "read" \| "write" \| "admin"`, `granted_scopes: [string]`, `limits: { max_collab_update_bytes, flush_debounce_ms, awareness_ttl_ms }`, `extensions: [string]` | Confirms session establishment and assigns unique `actor_id`. |
| `doc_sync_step1` | `doc_id`, `path`, `doc_kind: "markdown" \| "excalidraw"`, `compaction_epoch: u64`, `state_vector: base64`, `revision: string`, `effective_mode: "read" \| "write"`, `participants: [ParticipantSummary]` | Sent immediately upon `subscribe_doc`. Allows client to compute any offline local delta the server is missing. |
| `doc_sync_step2` | `doc_id`, `update: base64`, `reset_required: bool`, `revision: string` | Delivers all CRDT updates missing from the client's `state_vector` (or full compacted snapshot when `reset_required == true`). |
| `doc_update` | `doc_id`, `server_seq: u64`, `actor_id: u64`, `origin: "peer" \| "external-fs" \| "http-patch" \| "http-property" \| "link-rewrite"`, `user_id?: string`, `mutation_id?: string`, `update: base64` | Broadcasts a validated CRDT delta to all other subscribed peers in the room. |
| `doc_ack` | `doc_id`, `client_seq: u64`, `server_seq: u64`, `materialized_revision?: string` | Acknowledges receipt & persistence of a client's `doc_update` (and later notifies once flushed to disk so client can compact its local WAL). |
| `awareness_state` | `doc_id`, `states: [AwarenessPeerState]`, `removed_session_ids: [string]` | Broadcasts updated or expired peer cursor/selection/tool states. |
| `doc_relocated` | `doc_id`, `old_path`, `new_path`, `revision` | Emitted when an active note is renamed or moved; keeps the CRDT session alive seamlessly. |
| `doc_closed` | `doc_id`, `path`, `reason: "trashed" \| "deleted_externally" \| "collab_disabled" \| "admin_disconnected" \| "vault_closed"`, `final_revision?: string` | Cleanly terminates a document subscription. |
| `permission_changed` | `vault_id`, `effective_permission: "read" \| "write" \| "admin"`, `doc_modes: [{ doc_id, mode }]` | Pushed mid-session when an admin downgrades/upgrades a user's `VaultGrant` (e.g., `write -> read` immediately downgrades editor tabs without dropping read observation). |
| `permission_revoked` | `reason: "user_suspended" \| "grant_removed" \| "session_revoked" \| "oauth_client_revoked" \| "token_expired" \| "admin_disconnected"`, `detail: string` | Sent immediately before closing the WebSocket with WS close code `4001` (unauthorized) or `4003` (forbidden). |
| `error` | `doc_id?: string`, `client_seq?: u64`, `problem: ProblemDetails` | Non-fatal frame-level RFC 9457 error (e.g., `collab_limit_reached`, `payload_too_large`, `forbidden`, `locked`, `invalid_request`). |
| `pong` | `ts_ms: i64`, `server_ts_ms: i64` | Keepalive response. |

### 4.3 Backpressure, Frame Limits, Reconnect & HTTP Fallback

1. **Frame Size & Backpressure**:
   - Server enforces `max_collab_update_bytes` (default `1,048,576` bytes = 1 MiB) on every `doc_update` and WS message frame; oversized frames receive `error(payload_too_large)` (and close with WS `1009` if raw frame exceeds hard cap `max_collab_update_bytes + 65536`).
   - Each WS connection has a bounded outbound queue (`256` frames). If a slow consumer falls behind, awareness frames are coalesced/dropped first; if `doc_update` frames still overflow, the server closes the slow socket with WS `4008` ("Slow consumer — resync") so the client reconnects cleanly via `doc_sync_step1`/`step2`.
   - Heartbeat: server sends `ping` every `25 s`; connections missing `pong` for `60 s` are reaped and their awareness entries expire immediately.
2. **Reconnect Policy**:
   - Exponential backoff with full jitter: `base = 500 ms`, `factor = 2`, `cap = 30 s`, immediate trigger on OS network-up or user clicking `[ Retry now ]`.
   - On reconnect, the client re-subscribes all open tabs sending each tab's current CRDT `state_vector` and `compaction_epoch`; any offline edits stored in the local WAL are exchanged immediately after `doc_sync_step1`.
3. **HTTP Sync Fallback (`POST /v1/vaults/{vault_id}/notes/{path}:collab/sync`)**:
   - For restrictive corporate proxies that block WebSockets, or for stateless CLI/mobile background sync:
   - Request: `{ state_vector: base64, compaction_epoch?: u64, updates?: [base64], mutation_id?: string, flush?: bool }`
   - Response (`200 OK`): `{ doc_id, compaction_epoch, state_vector, missing_update: base64, reset_required: bool, revision, active_editors_count }`.

### 4.4 Complete Catalog of 13 New HTTP Operations & 4 New SSE Events

#### The 13 New HTTP Operations

| # | Method & Path | `operationId` | Min Vault ACL / Role | Required OAuth Scope | Purpose & Key Params / Behavior |
| :---: | :--- | :--- | :--- | :--- | :--- |
| 1 | `PATCH /v1/vaults/{vault_id}/notes/{path}` | `patchNote` | `write` (`owner`/`admin`/`member`) | `notes:write` | Concurrent surgical edits via `edits: [{ start_byte, end_byte, replacement }]` OR `three_way_text` + `base_revision` (optional `If-Match`, `X-Rustidian-Lock-Id`, `mutation_id`, `agent_label`). Merges directly into active CRDT room (or runs 3-way merge on disk when cold), returning `NotePatchResponse` (`revision`, `sha256`, `merged_into_collab`, `applied_edits`). |
| 2 | `GET /v1/vaults/{vault_id}/collab/ws` | `connectCollabWs` | `read` | `vaults:read`, `notes:read` (`notes:write` for edit mode) | Multiplexed WebSocket (`Sec-WebSocket-Protocol: rustidian.collab.v1`). |
| 3 | `GET /v1/vaults/{vault_id}/collab/sessions` | `listCollabSessions` | `read` | `vaults:read` | Lists active collaborative rooms and participants in `{vault_id}` (sanitized to visible note paths). |
| 4 | `GET /v1/vaults/{vault_id}/notes/{path}:collab` | `getNoteCollabStatus` | `read` | `notes:read` | Returns `NoteCollabStatus`: `active`, `doc_id`, `doc_kind`, `compaction_epoch`, `revision`, `editors_count`, `observers_count`, `participants`, `dirty_unflushed`, `active_lock`. |
| 5 | `POST /v1/vaults/{vault_id}/notes/{path}:collab/sync` | `syncNoteCollab` | `read` (pull-only) / `write` (when `updates` non-empty) | `notes:read` (+ `notes:write` if pushing) | HTTP CRDT state-vector exchange & offline delta push fallback. Enforces `max_collab_update_bytes`. |
| 6 | `POST /v1/vaults/{vault_id}/notes/{path}:collab/flush` | `flushNoteCollab` | `write` | `notes:write` | Immediately materializes active CRDT state atomically to disk; optional `{ capture_recovery: bool }` records a File Recovery checkpoint. Returns `{ path, revision, sha256, flushed, recovery_version_id }`. |
| 7 | `GET /v1/vaults/{vault_id}/presence` | `getVaultPresence` | `read` | `vaults:read` | Returns active ephemeral presence entries for the vault, optionally filtered by query `path`. |
| 8 | `PUT /v1/vaults/{vault_id}/presence` | `setVaultPresence` | `read` | `vaults:read` | Publishes/refreshes HTTP/MCP/CLI ephemeral presence (`path`, `activity`, `client_kind`, `section`, `ttl_seconds` default `30` max `120`). |
| 9 | `GET /v1/vaults/{vault_id}/locks` | `listVaultLocks` | `read` | `vaults:read` | Lists active advisory locks in `{vault_id}`, optionally filtered by query `prefix`. |
| 10 | `POST /v1/vaults/{vault_id}/locks/{path}` | `acquireEntryLock` | `write` | `notes:write` | Acquires or renews an advisory lease lock (`ttl_seconds`, `reason`, optional `lock_id` for renewal). Returns `200`/`201` with `AdvisoryLock` or `423 Locked` (`LockedProblem`). |
| 11 | `DELETE /v1/vaults/{vault_id}/locks/{path}` | `releaseEntryLock` | `write` (owner) or `admin` (`force=true`) | `notes:write` (or `vaults:write` for `force=true`) | Releases an advisory lock. Query params: `lock_id` (optional for owner's active lock), `force` (`bool`, default `false`, requires vault `admin` or server `owner`/`admin`). |
| 12 | `GET /v1/admin/collab/sessions` | `adminListCollabSessions` | Server `owner`/`admin` | `admin:server` | Cursor-paginated list of all live collab WebSocket sessions across all vaults. Query params: `vault_id`, `user_id`, `cursor`, `limit`. |
| 13 | `DELETE /v1/admin/collab/sessions/{session_id}` | `adminDisconnectCollabSession` | Server `owner`/`admin` | `admin:server` | Immediately flushes any dirty state, sends `permission_revoked(reason="admin_disconnected")`, closes the session WebSocket, logs an audit entry, and returns `204 No Content`. |

> **Percent-Encoding Reminder**: Consistent with [AUTH_AND_MCP.md](./api/AUTH_AND_MCP.md) §6.1, `{path}` in custom-method endpoints (`:collab`, `:collab/sync`, `:collab/flush`) MUST percent-encode `/` as `%2F`.

#### The 4 New Canonical SSE Events (Total 24)

Added to `VaultEventEnvelope.event` on `GET /v1/vaults/{vault_id}/events`:

| Event Name | Payload Fields | Purpose |
| :--- | :--- | :--- |
| `collab.session_started` | `{ doc_id, path, doc_kind, session_id, user_id, display_name, client_kind, mode, active_editors_count }` | Notifies file tree, tabs, and non-WS observers that a collaborative session started or a participant joined. |
| `collab.session_ended` | `{ doc_id, path, session_id, user_id, active_editors_count, room_closed: bool }` | Notifies observers when a participant leaves or the room closes after final flush. |
| `collab.presence_changed` | `{ path, participants: [PresenceEntry] }` | Coalesced (max 1 Hz per path) vault-level presence summary for file-tree badges and inactive tabs not subscribed over WS. |
| `lock.changed` | `{ path, action: "acquired" \| "renewed" \| "released" \| "expired" \| "force_released", lock?: AdvisoryLock }` | Immediately updates file-tree lock badges and binary attachment banners across all connected clients. |

---

## 5. Presence, Awareness & AI/MCP Agent Collaboration

### 5.1 Ephemeral Awareness Schema & TTL

Awareness state is **strictly ephemeral**—held only in server RAM, never written to `<vault>/`, `redb`, or recovery history.

```json
{
  "session_id": "cs_01J8Z9...",
  "user_id": "usr_bob",
  "display_name": "Bob Chen",
  "client_kind": "desktop",
  "color_slot": 2,
  "path": "Projects/Roadmap.md",
  "mode": "live",
  "selection": {
    "anchor": { "item_id": [48219, 104], "assoc": "after" },
    "head":   { "item_id": [48219, 118], "assoc": "after" }
  },
  "active_table_cell": null,
  "drawing_pointer": null,
  "activity_label": null,
  "updated_at": "2026-04-15T14:35:02Z",
  "expires_at": "2026-04-15T14:35:32Z"
}
```

- **TTL Expiry**: Default `30 s` (`awareness_ttl_ms = 30000`, configurable `10..=120 s`). Clients send heartbeat awareness refreshes every `15 s` while focused; stale entries expire automatically and emit `awareness_state { removed_session_ids }`.
- **Deterministic Color Slot**: Assigned by the server from `0..7` per room (rotating unused slots first, then hashing `user_id`) so every client renders the exact same semantic color index for a given collaborator, mapped through the local user's active palette (§8.2).
- **Relative Anchors Under Concurrent Edits**: Because `selection.anchor` and `selection.head` reference CRDT item IDs rather than raw integer offsets, when Alice inserts 400 characters at the top of the note, Bob's cursor at paragraph 5 stays pinned to the exact character Bob is editing with zero drift or flicker.

### 5.2 AI / MCP / CLI Concurrent Editing

AI agents (Claude, ChatGPT, IDE MCP clients) and CLI automations should never lose edits or clobber a human actively typing in the same note.

1. **Surgical Patching (`PATCH /v1/vaults/{vault_id}/notes/{path}` — `patchNote`, MCP `note_patch`)**:
   - Supports two mutually exclusive merge modes in `NotePatchRequest`:
     - **Mode A — Surgical byte-range edits**: `base_revision: Revision`, `edits: Vec<{ start_byte: usize, end_byte: usize, replacement: String }>`.
       - Server resolves `base_revision` against the CRDT's historical state vector (if within the room/sidecar history) to translate each `(start_byte, end_byte)` into exact CRDT `RelativeAnchor`s—even if human collaborators inserted/deleted text elsewhere since `base_revision`!
       - If two edits overlap the exact same mutated span ambiguously (or `base_revision` is unknown/too old and `strict: true`), returns `412 Precondition Failed` (`RevisionMismatchProblem` with `active_collab_session: true, active_editors_count: N`).
     - **Mode B — Three-way text merge**: `base_revision: Revision`, `three_way_text: String`.
       - Server retrieves the text at `base_revision` (from sidecar state snapshot or File Recovery), computes minimal `imara-diff` hunks (`base_text -> three_way_text`), maps each hunk onto CRDT relative anchors, and injects them as a single `origin = "http-patch"` CRDT transaction.
   - All live human editors immediately see the agent's edit stream into their buffer—with their own cursors preserved and their own Undo history intact!

2. **Legacy `PUT /v1/vaults/{vault_id}/notes/{path}` Interoperability**:
   - If a stateless client sends `PUT` with `If-Match: <current_revision>` while a `CollabRoom` is active:
     - If the room has zero unflushed dirty edits and `If-Match` matches `last_materialized_rev`, the server computes `imara-diff(current -> new_body)` and injects it into the active CRDT room (`origin = "http-patch"`), broadcasting to collaborators and flushing atomically.
     - If the room has active unflushed edits or `If-Match` is stale, the server returns `412 Precondition Failed` with:
       ```json
       {
         "code": "revision_mismatch",
         "current_revision": "rev_44_...",
         "current_sha256": "...",
         "modified_at": "2026-04-15T14:35:05Z",
         "active_collab_session": true,
         "active_editors_count": 2
       }
       ```
       signaling the caller to use `patchNote` or `syncNoteCollab` (or explicit `on_conflict=copy`).

3. **Ephemeral AI Agent Presence (`show_agent_presence`)**:
   - When `vault.settings.collab.show_agent_presence == true`:
     - MCP tools (`note_patch`, `note_write`, `note_read`) and CLI commands (`rustidian-cli note patch`) may call `PUT /v1/vaults/{vault_id}/presence` (or pass `agent_label` in `patchNote`) with `client_kind: "mcp" | "cli" | "http"` and optional `section` (e.g., `"§2 Architecture"`).
     - Connected GUI clients render a distinct compact badge/pill in the avatar stack (e.g., `"Claude · editing §2"` with a subtle agent glyph) that expires automatically after `ttl_seconds` (default `15 s` after patch completion).
   - When `show_agent_presence == false`, the server suppresses `client_kind != "desktop" && client_kind != "android"` from `awareness_state` and `GET /presence` broadcasts while still allowing `patchNote` edits.

---

## 6. Per-User Chronological Undo/Redo & Offline Convergence

### 6.1 Integration With Vendored `TextEditState` Undoer & Interleaved Markers

Rustidian's single-user editor relies on `egui::text_edit::TextEditState`'s undoer (grouping keystrokes by **500 ms idle pause** or **1 s max checkpoint**, verified by `tests/undo_input_behavior.rs`), interleaved chronologically with:
- `src/table_layout.rs` column-width markers (**low ascending** IDs `1, 2, ...`), and
- `src/deletion_undo.rs` trash-restore markers (**high descending** IDs `u64::MAX - seq`).

In collaborative mode, naively applying `TextEditState`'s full-string snapshot undo would overwrite remote collaborators' edits. Therefore, when a tab is attached to a `CollabDocHandle`:

1. **CRDT Local `UndoManager` (Origin-Scoped)**:
   - Every local edit captured from `editor_ui.rs` (typing, paste, formatting command, task checkbox toggle, live table cell edit) is applied to the local CRDT replica with `origin = LocalOrigin(session_id)`.
   - Remote `doc_update` frames arrive with `origin = RemoteOrigin(actor_id)` or `ExternalFs`.
   - The tab's `CollabUndoManager` tracks **only** transactions whose `origin == LocalOrigin(session_id)`.
   - **Exact Grouping Parity**: `CollabUndoManager` enforces Rustidian's exact `500 ms` pause / `1000 ms` continuous-typing capture timeout (`capture_timeout_ms = 500`, `max_group_ms = 1000`) and flushes an explicit undo boundary on cursor jumps, paste, formatting toggles, and explicit marker insertion—preserving identical keyboard feel to local mode.
   - **Executing `Ctrl+Z` / `Ctrl+Shift+Z`**:
     - `editor_ui.rs` intercepts `Undo` / `Redo` before `TextEditState`'s default snapshot restore when `tab.collab.is_some()`.
     - Invokes `CollabDocHandle::undo()` / `redo()`, which generates an inverse CRDT delta reversing **only** the local user's top undo stack item while leaving all interleaved remote edits intact, broadcasts that inverse delta via `doc_update`, and restores the local user's cursor via the item's saved `RelativeAnchor`.
2. **Chronological Interleaving With `deletion_undo` & `table_layout` Markers**:
   - `CollabUndoManager` maintains a unified timeline stack whose entries are:
     ```rust
     pub enum CollabUndoItem {
         CrdtGroup { stack_id: u64, cursor_before: RelativeSelection, cursor_after: RelativeSelection },
         TableLayoutMarker(u64),   // low ascending: 1, 2, ...
         DeletionMarker(u64),      // high descending: u64::MAX - seq
     }
     ```
   - `src/deletion_undo.rs` and `src/table_layout.rs` push/pop their exact existing marker numbers into `CollabUndoManager` when a tab is collaborative, preserving strict chronological undo across typing, table resizing, and note deletion!
3. **Zero Regression in Local Embedded Mode**:
   - When `VaultBackend::collab()` returns `None` (Mode 1), `CollabUndoManager` is never instantiated; `TextEditState`'s existing undoer runs untouched.

### 6.2 Offline Editing & Client-Side WAL Convergence

When a remote/daemon WebSocket drops while the user is editing a collaborative note:

1. **Uninterrupted Local Editing**:
   - `CollabDocHandle` continues accepting edits into its local CRDT replica with zero blocking modals or dropped keystrokes.
   - Each unacknowledged local `doc_update` (`client_seq`, `mutation_id`, raw CRDT update bytes) is appended asynchronously (via `ClientBridge` worker thread) to a bounded per-document Write-Ahead Log:
     - Path: `$XDG_STATE_HOME/rustidian/collab-wal/<server_id>/<vault_id>/<doc_id_or_path_hash>.wal`
     - Permissions: directory `0700`, file `0600` (never inside `<vault>/`, never synced, zero credentials stored inside).
     - WAL Header: `{ format_version: 1, path, doc_id, compaction_epoch, base_sha256, base_state_vector, base_text_zstd_or_raw }`, followed by length-prefixed CRC32-checked update frames.
     - Bound: default `16 MiB` per document (`64 MiB` total per vault); if exceeded while offline, consecutive frames are compacted in-place into a single local CRDT snapshot update preserving `base_text` for compaction-epoch fallback.
2. **Crash & Restart Durability**:
   - If the client app restarts while still offline, reopening the vault loads the WAL on startup, replays unacked local updates onto the cached note, and shows `Offline — N pending edits` in the status bar.
3. **Seamless Reconnect Convergence**:
   - On WebSocket reconnect (or explicit HTTP `:collab/sync`):
     1. Client sends `subscribe_doc` with its last-synced `state_vector` and `compaction_epoch`.
     2. Server responds with `doc_sync_step1` (server's `state_vector`) and `doc_sync_step2` (missing remote updates).
     3. Client applies remote updates into its local CRDT replica (automatically merging with offline edits via SEC; or rebasing via `imara-diff` if `reset_required == true`).
     4. Client sends its merged unacked local delta (`doc_update`) to the server.
     5. Once `doc_ack` confirms `materialized_revision`, the client truncates/removes the WAL file cleanly and updates the status indicator to `Synced`.
   - **Zero-Byte-Loss Guarantee**: Even if two users edited the exact same paragraph offline for hours, every non-conflicting and concurrent edit merges deterministically without silently discarding either user's text.

---

## 7. Rust Trait Seam (`CollabClient` & `CollabDocHandle`)

All types below live in `crates/rustidian-protocol` (wire DTOs) and `crates/rustidian-client` (traits & local/remote implementations). They follow Rust 2024 and the object-safe `BoxFuture` conventions established in [CLIENT_SERVER_ARCHITECTURE.md](./CLIENT_SERVER_ARCHITECTURE.md) §4.2.

### 7.1 Extensions to Existing Traits (`VaultBackend` & `AdminClient`)

```rust
// In crates/rustidian-client/src/traits.rs

pub trait VaultBackend: Send + Sync {
    // ... existing methods from CLIENT_SERVER_ARCHITECTURE.md §4.2 ...

    /// Returns `Some(&dyn CollabClient)` when backed by a Local Daemon or Remote Server
    /// that supports real-time collaboration or advisory locks.
    /// Returns `None` on Local Embedded single-user vaults (zero CRDT overhead).
    fn collab(&self) -> Option<&dyn CollabClient> {
        None
    }

    /// Concurrent surgical edit (`PATCH /v1/vaults/{vault_id}/notes/{path}`).
    /// On LocalClient, applies atomically via CAS; on RemoteClient, merges into
    /// any active server CollabRoom seamlessly.
    fn patch_note(
        &self,
        req: NotePatchRequest,
    ) -> BoxFuture<'_, Result<NotePatchResponse, ClientError>>;
}

pub trait AdminClient: Send + Sync {
    // ... existing methods from CLIENT_SERVER_ARCHITECTURE.md §4.2 ...

    /// Lists live collaborative WebSocket sessions across vaults (`GET /v1/admin/collab/sessions`).
    fn list_collab_sessions(
        &self,
        filter: AdminCollabSessionFilter,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> BoxFuture<'_, Result<AdminCollabSessionPage, ClientError>>;

    /// Force-flushes and disconnects a live collab session (`DELETE /v1/admin/collab/sessions/{session_id}`).
    fn disconnect_collab_session(
        &self,
        session_id: &str,
    ) -> BoxFuture<'_, Result<(), ClientError>>;
}
```

### 7.2 Protocol DTOs (`crates/rustidian-protocol`)

```rust
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultCollabSettings {
    pub enabled: bool,
    pub max_editors_per_note: u32,
    pub flush_debounce_ms: u32,
    pub show_agent_presence: bool,
    pub excalidraw_crdt: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollabClientKind {
    Desktop,
    Android,
    Cli,
    Mcp,
    Http,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollabMode {
    Read,
    Write,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnchorAssoc {
    Before,
    After,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelativeAnchor {
    pub item_id: Option<(u64, u64)>, // (actor_id, clock); None = document start
    pub assoc: AnchorAssoc,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelativeSelection {
    pub anchor: RelativeAnchor,
    pub head: RelativeAnchor,
}

/// Resolved remote cursor ready for synchronous egui rendering (zero locks/I/O).
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteCursor {
    pub session_id: String,
    pub user_id: UserId,
    pub display_name: String,
    pub client_kind: CollabClientKind,
    pub color_slot: u8,                  // 0..=7, mapped via active palette
    pub anchor_char: usize,              // Resolved Unicode scalar index for CCursor
    pub head_char: usize,
    pub mode: String,                    // "live" | "source" | "reading" | "drawing"
    pub active_table_cell: Option<(u32, u32, u32)>,
    pub activity_label: Option<String>,  // e.g. "Claude editing §2"
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceEntry {
    pub session_id: String,
    pub user_id: UserId,
    pub display_name: String,
    pub client_kind: CollabClientKind,
    pub color_slot: u8,
    pub path: Option<VaultPath>,
    pub mode: Option<String>,
    pub activity_label: Option<String>,
    pub updated_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvisoryLock {
    pub lock_id: String,
    pub vault_id: VaultId,
    pub path: VaultPath,
    pub owner_user_id: UserId,
    pub owner_display_name: String,
    pub client_kind: CollabClientKind,
    pub reason: Option<String>,
    pub acquired_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteRangeEdit {
    pub start_byte: usize,
    pub end_byte: usize,
    pub replacement: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum NotePatchBody {
    Edits { edits: Vec<ByteRangeEdit> },
    ThreeWay { three_way_text: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotePatchRequest {
    pub path: VaultPath,
    pub base_revision: Revision,
    pub body: NotePatchBody,
    pub mutation_id: Option<MutationId>,
    pub lock_id: Option<String>,
    pub agent_label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotePatchResponse {
    pub path: VaultPath,
    pub revision: Revision,
    pub sha256: String,
    pub bytes: u64,
    pub merged_into_collab: bool,
    pub applied_edits: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollabSyncState {
    Connecting,
    Synced,
    Syncing,
    Offline { pending_updates: u32 },
    ReadOnly,
    Disconnected,
}

#[derive(Clone, Debug)]
pub enum CollabEvent {
    /// Remote or external-fs text delta applied to local replica; UI updates its buffer.
    TextChanged {
        new_text: String,
        origin: String,
        /// Adjusted local selection after transforming through the remote delta.
        adjusted_selection: Option<(usize, usize)>,
    },
    /// Excalidraw element map updated by a peer.
    DrawingChanged {
        serialized_json: String,
    },
    /// Peer cursor / presence roster changed.
    CursorsChanged(Vec<RemoteCursor>),
    /// Connection / WAL sync state changed.
    SyncStateChanged(CollabSyncState),
    /// Server flushed CRDT bytes to disk at a new canonical revision.
    Materialized { revision: Revision },
    /// Document renamed or moved while active.
    Relocated { old_path: VaultPath, new_path: VaultPath, revision: Revision },
    /// Document closed by server (trashed, deleted, admin disconnect, collab disabled).
    Closed { reason: String, final_revision: Option<Revision> },
    /// Effective read/write permission changed mid-session.
    PermissionChanged { mode: CollabMode },
    /// Non-fatal protocol error (e.g., collab_limit_reached, payload_too_large).
    Error(ProblemDetails),
}
```

### 7.3 `CollabClient` & `CollabDocHandle` Traits (`crates/rustidian-client`)

```rust
/// Vault-scoped collaborative editing, presence, and advisory locking client.
/// Server-blind: identical interface for Local Daemon (UDS/loopback) and Remote HTTPS Server.
pub trait CollabClient: Send + Sync {
    /// Open or attach to a collaborative session for a Markdown note or Excalidraw scene.
    fn open_doc(
        &self,
        path: &VaultPath,
        requested_mode: CollabMode,
    ) -> BoxFuture<'_, Result<Box<dyn CollabDocHandle>, ClientError>>;

    /// Query active collab sessions in this vault (`GET /v1/vaults/{vault_id}/collab/sessions`).
    fn list_sessions(&self) -> BoxFuture<'_, Result<Vec<CollabSessionSummary>, ClientError>>;

    /// Query collab status for a single note (`GET /v1/vaults/{vault_id}/notes/{path}:collab`).
    fn note_status(&self, path: &VaultPath) -> BoxFuture<'_, Result<NoteCollabStatus, ClientError>>;

    /// Force atomic disk materialization (`POST /v1/vaults/{vault_id}/notes/{path}:collab/flush`).
    fn flush_note(
        &self,
        path: &VaultPath,
        capture_recovery: bool,
    ) -> BoxFuture<'_, Result<FlushCollabResponse, ClientError>>;

    /// HTTP CRDT sync fallback (`POST /v1/vaults/{vault_id}/notes/{path}:collab/sync`).
    fn sync_note_http(
        &self,
        path: &VaultPath,
        req: SyncNoteCollabRequest,
    ) -> BoxFuture<'_, Result<SyncNoteCollabResponse, ClientError>>;

    // --- Presence ---
    fn get_presence(
        &self,
        path: Option<&VaultPath>,
    ) -> BoxFuture<'_, Result<Vec<PresenceEntry>, ClientError>>;
    fn set_presence(&self, req: SetPresenceRequest) -> BoxFuture<'_, Result<(), ClientError>>;

    // --- Advisory Locks ---
    fn list_locks(
        &self,
        prefix: Option<&VaultPath>,
    ) -> BoxFuture<'_, Result<Vec<AdvisoryLock>, ClientError>>;
    fn acquire_lock(
        &self,
        path: &VaultPath,
        req: AcquireLockRequest,
    ) -> BoxFuture<'_, Result<AdvisoryLock, ClientError>>;
    fn release_lock(
        &self,
        path: &VaultPath,
        lock_id: Option<&str>,
        force: bool,
    ) -> BoxFuture<'_, Result<(), ClientError>>;
}

/// Non-blocking, per-tab handle consumed directly by `src/editor_ui.rs` and `src/excalidraw_ui.rs`
/// via `ClientBridge`—strictly zero blocking I/O on the egui UI thread.
pub trait CollabDocHandle: Send + Sync {
    fn doc_id(&self) -> &str;
    fn path(&self) -> VaultPath;
    fn mode(&self) -> CollabMode;
    fn sync_state(&self) -> CollabSyncState;

    /// Current converged UTF-8 Markdown text (or Drawing JSON) from the local CRDT replica.
    fn current_text(&self) -> String;

    /// Apply a local user edit (UTF-8 byte span) into the CRDT, WAL, and outbound WS queue.
    /// Returns immediately; never blocks UI frames.
    fn apply_local_edit(
        &self,
        start_byte: usize,
        end_byte: usize,
        replacement: &str,
        selection_before: (usize, usize),
        selection_after: (usize, usize),
        timestamp_ms: i64,
    ) -> Result<(), ClientError>;

    /// Per-user local Undo/Redo (scoped strictly to local session origin; never undoes peers).
    fn can_undo(&self) -> bool;
    fn can_redo(&self) -> bool;
    fn undo(&self) -> Option<UndoRedoOutcome>;
    fn redo(&self) -> Option<UndoRedoOutcome>;

    /// Interleave `deletion_undo` (u64::MAX - seq) or `table_layout` (1, 2, ...) markers.
    fn push_external_undo_marker(&self, marker: u64);

    /// Publish local cursor/selection & editor mode (throttled internally to <= 15 Hz).
    fn update_local_awareness(
        &self,
        anchor_char: usize,
        head_char: usize,
        mode: &str,
        active_table_cell: Option<(u32, u32, u32)>,
    );

    /// Snapshot of currently resolved remote cursors for synchronous egui painting.
    fn remote_cursors(&self) -> Vec<RemoteCursor>;

    /// Non-blocking drain of inbound events processed in `NotesApp::logic()`.
    fn try_recv_event(&self) -> Option<CollabEvent>;

    /// Cleanly unsubscribe from the room on tab close.
    fn close(&self);
}
```

### 7.4 How `editor_ui.rs` Uses `CollabDocHandle` (Server-Blind Integration)

1. In `NotesApp::logic()`: drain `handle.try_recv_event()` non-blockingly. On `CollabEvent::TextChanged`, replace `tab.document.text`, remap `TextEditState`'s local `CCursorRange` via `adjusted_selection`, and keep scroll position stable (or smoothly scroll toward followed peer's cursor if Follow Mode is active).
2. In `editor_ui.rs::show()`:
   - On local text mutation detected from `egui::TextEdit`, compute the minimal single changed UTF-8 byte span `(start_byte, end_byte, replacement)` and pass it to `handle.apply_local_edit(...)` instead of scheduling a full-file `PendingSave`.
   - Call `handle.update_local_awareness(...)` when cursor/selection changes.
   - Paint remote selections (translucent tinted rectangles behind galley lines) and 2 px remote carets + floating name flags directly from `handle.remote_cursors()` using `galley.pos_from_cursor(CCursor::new(cursor.head_char))`.
   - Zero references to WebSockets, URLs, servers, or auth modes appear anywhere inside `editor_ui.rs`.

---

## 8. GUI Editor & Admin Experience

All new chrome complies with `tests/spacing_scale.rs` (`theme::space::*` and `theme::radius::*` exclusively), supports all **9 built-in & Custom palettes** in Light and Dark appearances (`Original teal`, `Love Space`, `Elpis Gold`, `Signature`, `Kanagawa`, `Midnight Ice`, `Forest`, `Christmas`, `Custom`), respects `theme::button_outlines(ctx)`, and adapts to narrow/Android safe-area viewports (`width < 520.0`).

### 8.1 Tab & Title-Bar Collaborator Avatar Stack + Follow Mode

```text
+----------------------------------------------------------------------+
| Projects / Roadmap.md            [AR][BC][+1] [Claude §2]  [● Synced]|
+----------------------------------------------------------------------+
|  ## Milestones                                                       |
|  - Ship client–server trait seam                                     |
|  - Finalize wire protocol |<- [Bob Chen]                             |
|    ====================== (translucent Bob selection highlight)      |
+----------------------------------------------------------------------+
| Live · 412 words · 2 editors · Synced · Following: Bob Chen [Stop]   |
+----------------------------------------------------------------------+
```

1. **Avatar Stack (`collab-avatars`)**:
   - Positioned in the editor header bar (right-aligned before view-mode toggles) whenever `participants.len() > 1` (or when an AI/MCP agent is actively present and `show_agent_presence == true`).
   - Displays up to 4 circular 24 px initials avatars (colored per `color_slot` with WCAG AA >= 4.5:1 contrast text), plus a `+N` overflow chip opening a clean popover listing all participants (`display_name`, `client_kind` badge, `mode`, and `[ Follow ]` button).
   - **Agent Presence Chip**: When an MCP/CLI agent is active (`client_kind` in `{"mcp", "cli", "http"}`), renders a distinct pill (`theme::radius::CONTROL`) showing e.g. `"Claude editing §2"` with a subtle monospace/agent icon.
2. **Follow Collaborator Mode (`collab-follow:<user_id>`)**:
   - Clicking any collaborator's avatar (or `[ Follow ]` in the popover) toggles **Follow Mode** for that `session_id`:
     - Smoothly scrolls the local editor viewport to keep the followed peer's cursor (`head_char`) centered, and switches tabs automatically if the peer moves to another note in the same vault (with a subtle border tint and status bar pill `Following: Bob Chen [Stop]`).
     - Any local manual scroll, keystroke, or clicking `[Stop]` immediately exits Follow Mode without fighting the user.

### 8.2 Palette-Harmonized Remote Cursor & Selection Colors

Hardcoding neon RGB cursor colors breaks legibility across `Kanagawa`, `Elpis Gold`, `Forest`, `Christmas`, `Midnight Ice`, and `Custom` CSS themes. Instead:

- Define an 8-slot perceptual OKLCH/HSL hue ring (`color_slot: 0..=7`) whose **lightness and chroma are dynamically adapted** against `ui.visuals().window_fill`:
  - **Light appearances**: darker saturated strokes (`L ≈ 0.48..0.56`) ensuring >= 4.5:1 contrast for name-tag white/dark text and crisp 2 px vertical carets.
  - **Dark appearances**: brighter balanced strokes (`L ≈ 0.68..0.76`) avoiding eye strain on deep backgrounds (`Midnight Ice`, `Kanagawa`).
  - **Selection fill**: caret color at `alpha = 46` (18% opacity) so syntax highlighting, find matches, and Markdown prose remain fully legible underneath.
- **Floating Name Flags**:
  - Anchored directly above `head_char` (or below if on line 1, clamped inside the editor viewport rect).
  - Fully visible while the peer is actively typing/moving (2.5 s hold), then smoothly fades to a compact 6 px colored dot on top of the 2 px caret (re-expanding on pointer hover) so dense co-editing never obscures neighboring lines.

### 8.3 Status Bar States & Banners

1. **Live Sync Status Chip (`collab-status:<state>`)** *(hidden in Mode 1 Local Embedded)*:
   | State | Probe ID | Display Text | Visual Token |
   | :--- | :--- | :--- | :--- |
   | Healthy solo | `collab-status:synced` | `Synced` | Weak text + subtle positive dot |
   | Healthy multi-editor | `collab-status:synced` | `2 editors` (hover: participant list + last flush time) | Accent dot + crisp label |
   | Reconnecting / syncing | `collab-status:syncing` | `Syncing…` | `12 px` spinner + weak text |
   | Disconnected with WAL | `collab-status:offline` | `Offline — 3 pending edits` | `warn_fg_color` tint + tooltip |
   | Read-only peer | `collab-status:readonly` | `Read-only` | Muted outline pill |
2. **Offline Banner (`collab-offline-banner`)**:
   - Non-blocking slim strip (`height = theme::space::CONTROL`) shown only while disconnected with pending WAL updates: *"Working offline — N edits saved locally and will merge automatically on reconnect. [ Retry now ]"*
3. **Advisory Lock Banner (`collab-lock-banner`)**:
   - Shown on binary attachments or non-CRDT drawings when another user holds an active lease: *"Locked by Alice Rivera until 14:32 (Annotating diagram) — viewing read-only."*
   - Vault admins / server owners see a secondary `[ Force unlock… ]` button (with confirmation dialog) calling `DELETE /v1/vaults/{vault_id}/locks/{path}?force=true`.

### 8.4 Vault Collab Settings & Admin Active Collab Monitor

1. **Vault Settings → Collaboration** (in `src/settings_ui.rs`, visible only when `CapabilitiesResponse.features.realtime_collab == true` and caller has vault `admin` or `auth_mode == none`):
   - `Enable real-time collaborative editing` (`collab.enabled` switch)
   - `Maximum concurrent editors per note` (`collab.max_editors_per_note`, numeric `2..=128`, clamped by server limit)
   - `Disk flush debounce (ms)` (`collab.flush_debounce_ms`, `250..=10000`)
   - `Show AI / MCP agent presence` (`collab.show_agent_presence` switch)
   - `Element-level collaborative Excalidraw drawings` (`collab.excalidraw_crdt` switch)
2. **Admin Panel → Active Collab Sessions** (`src/admin_ui.rs`, integrated under `Settings → Users & Access` as an `Active Collab` sub-tab or section requiring `admin:server`):
   - Consumes `AdminClient::list_collab_sessions` (`GET /v1/admin/collab/sessions`) with `Vault` and `User` filters + cursor pagination.
   - Lists each live WS session: `User`, `Vault`, open `Notes` count + active paths, `Client Kind` (`desktop`/`android`/`cli`/`mcp`), `Mode`, `Connected since`, and `[ Disconnect ]` (`theme::Kind::Destructive`, confirmation modal → `AdminClient::disconnect_collab_session`).
   - Also adds 4 Command Palette entries (`Collab: Copy link to current cursor`, `Collab: Follow collaborator…`, `Collab: Stop following`, `Collab: Flush note to disk now`), gated on `VaultCapabilities::realtime_collab == true`.

### 8.5 `ui_probe` Naming Contract

All new collaborative widgets record stable kebab-case probe rects and metrics (zero secrets, tokens, or private paths):

| Probe / Metric Name | Type | Widget / Meaning |
| :--- | :--- | :--- |
| `collab-avatars` | rect | Collaborator avatar stack container in editor header. |
| `collab-avatar:<user_id>` | rect | Individual collaborator avatar button. |
| `collab-agent-badge` | rect | Active AI/MCP/CLI agent presence pill (e.g., `"Claude editing §2"`). |
| `collab-cursor:<user_id>` | rect | Painted remote caret + name flag rect inside the editor viewport. |
| `collab-follow:<user_id>` | rect | Follow button/toggle for a specific collaborator (or active follow pill). |
| `collab-follow-stop` | rect | `[Stop]` button exiting Follow Mode. |
| `collab-status:<state>` | rect | Status bar sync chip (`synced`, `syncing`, `offline`, `readonly`, `connecting`). |
| `collab-offline-banner` | rect | Non-blocking offline WAL pending-edits strip. |
| `collab-lock-banner` | rect | Advisory lock banner on binary attachments / locked drawings. |
| `collab-lock-force-release` | rect | Admin `[ Force unlock… ]` button inside lock banner. |
| `vault-settings-collab-enabled` | rect | Vault Settings `collab.enabled` toggle. |
| `vault-settings-collab-agent-presence` | rect | Vault Settings `collab.show_agent_presence` toggle. |
| `vault-settings-collab-excalidraw` | rect | Vault Settings `collab.excalidraw_crdt` toggle. |
| `admin-tab:collab` | rect | `Active Collab` tab inside `Settings → Users & Access`. |
| `admin-collab-session:<session_id>` | rect | Live collab session row in Admin monitor. |
| `admin-collab-disconnect:<session_id>` | rect | `[ Disconnect ]` button for a live collab session. |
| `collab-active-editors` | metric | Live count of editors subscribed to the active tab (`f64`). |
| `collab-pending-wal-updates` | metric | Count of unacknowledged local CRDT updates in WAL (`f64`). |

---

## 9. Security, Authorization & Verification Plan

### 9.1 Authorization & Mid-Session Revocation

1. **Strict Read-Only Enforcement**:
   - Subscribing with `mode: "write"` requires ALL of:
     1. `vault.settings.collab.enabled == true`,
     2. `ServerRole != Viewer`,
     3. `effective_vault_permission(user, vault) >= Write`,
     4. Token contains `notes:write` scope (and `vault_id` is in PAT's `vault_ids` allowlist if set).
   - If a `read`-mode connection sends `doc_update`, the server **drops the update untouched**, returns `error(forbidden)`, logs an audit warning, and closes the socket after 3 repeated violations.
2. **Immediate Mid-Session Revocation**:
   - The server's auth/admin mutation handlers subscribe the `CollabRoomManager` to an internal revocation bus:
     - **User suspended / deleted** (`PATCH /v1/admin/users/{id}`, `DELETE /v1/admin/users/{id}`): immediately flushes dirty rooms, sends `permission_revoked(reason="user_suspended")`, and closes all WS sessions for `user_id`.
     - **Vault grant removed or downgraded** (`PUT`/`DELETE .../vault-grants/{vault_id}`):
       - Downgraded to `none` → sends `permission_revoked(reason="grant_removed")` and closes WS.
       - Downgraded `write -> read` → immediately downgrades all active subscriptions on that WS to `mode: "read"` and sends `permission_changed`.
     - **OAuth consent / client / PAT / session revoked** or **JWT access token expired** (without silent refresh): sends `permission_revoked` and closes WS with code `4001`.
     - **Admin force disconnect** (`DELETE /v1/admin/collab/sessions/{session_id}`): flushes dirty rooms, sends `permission_revoked(reason="admin_disconnected")`, closes WS, and appends `admin.collab.disconnect` to the immutable audit log.

### 9.2 DoS Guardrails & Malformed Input Protection

| Threat Vector | Server Guardrail |
| :--- | :--- |
| **Room editor flooding** | Enforces `min(vault.collab.max_editors_per_note, server.limits.max_collab_editors_per_note)` (default `32`). Additional `mode: "write"` subscriptions receive `409 Conflict` (`ProblemCode::CollabLimitReached`); observers (`mode: "read"`) have a separate configurable cap (default `128`). |
| **Oversized CRDT updates / paste bombs** | Rejects any `doc_update` exceeding `limits.max_collab_update_bytes` (default `1 MiB`) and enforces `limits.max_note_bytes` on the post-apply materialized document size (rolling back the transaction if exceeded and returning `payload_too_large`). |
| **Malformed / adversarial CRDT binary payloads** | All incoming CRDT bytes are decoded in a panic-safe, bounded-allocation decoder with strict depth/length checks; malformed payloads are rejected with `error(invalid_request)` without affecting room state or other peers; repeated malformed frames disconnect the peer with WS `1008`. |
| **Awareness / update spam** | Per-session token bucket: default `60 doc_update/sec` (burst `120`) and `20 awareness_update/sec` (excess awareness frames silently coalesced; excess `doc_update` frames receive `error(rate_limited)`). |
| **Cross-site WebSocket hijacking** | Strict `Origin` allowlist verification on `GET /v1/vaults/{vault_id}/collab/ws` even when `auth_mode == "none"`. |
| **Lock hoarding** | Per-user active lock limit per vault (default `32`), capped `ttl_seconds <= 600`, automatic lease reaping, and admin `force=true` unlock. |

### 9.3 Audit Logging

When `auth_mode != "none"`, the following collaborative security events are recorded in `/v1/admin/audit-log`:
- `collab.session.rejected` (auth/ACL/limit denial)
- `collab.permission.downgraded` / `collab.permission.revoked`
- `admin.collab.disconnect`
- `lock.force_released`
- `vault.settings.collab_updated`

*(Routine keystroke `doc_update` and `awareness_update` frames are intentionally excluded from the audit log to prevent log amplification and preserve privacy; disk materializations and structural mutations continue logging under existing `note.*` audit rules.)*

### 9.4 Verification Plan & Acceptance Gates

All verification runs against disposable copies of `demo-vault/` (never real user vaults or profiles):

#### 1. Cheap Local Checks (Required on Every PR)
- `cargo fmt --check`
- `cargo clippy --workspace --all-targets`
- `cargo test --workspace` (including `tests/spacing_scale.rs` verifying zero raw spacing literals in new collab UI modules)

#### 2. Unit & Property-Based CRDT Concurrency Tests (`rustidian-core` / `rustidian-server` / `rustidian-client`)
- **Randomized Convergence (SEC)**: Fuzz 5 concurrent actors applying random Unicode (multi-byte UTF-8, emoji, CJK, CRLF/LF) inserts, deletes, and undo/redo operations under arbitrary network reordering and partition; assert **100% bit-identical final Markdown bytes** on all actors and on disk.
- **External-FS Ingestion**: Edit a live collab note on disk via direct `std::fs::write` while two WS clients type concurrently; assert zero lost external or peer edits and exact converged disk bytes.
- **Frontmatter Surgical Safety**: Execute `PATCH .../properties/{key}` while two WS editors edit the Markdown body; assert YAML comments/key order and concurrent body edits are all preserved.
- **Compaction Fallback**: Compact server sidecar past an offline peer's `compaction_epoch`, reconnect peer with offline edits, assert `reset_required` rebase preserves both remote and offline edits.
- **Rename / Move / Trash**: Rename a note and a referenced link target while two WS clients are editing; assert `doc_relocated` keeps sessions alive and link rewrites propagate cleanly.
- **Excalidraw Element CRDT & Advisory Locks**: Concurrent edits to disjoint and identical Excalidraw element IDs converge deterministically; binary attachment lock returns `423 Locked` (`ProblemCode::Locked`) to second writer, auto-expires after TTL, and yields to admin `force=true`.
- **Security Matrix**: `viewer` `doc_update` rejected; mid-session grant downgrade (`write -> read`) and user suspend immediately sever write/WS access; `max_editors_per_note` triggers `409 collab_limit_reached`; malformed CRDT bytes rejected safely; disallowed `Origin` rejected with `403`.
- **Zero-Overhead Local Mode**: Assert `LocalClient::open_vault(...).collab().is_none()` and existing `benches/vault_index.rs` + startup/memory metrics show zero regression.

#### 3. Real-Window GUI Verification (`tests/gui_smoke.py --section collab`)
Run against a disposable `rustidian-server` (`auth_mode = oauth2-embedded`) over a disposable copy of `demo-vault/` with isolated temporary XDG dirs:
1. **Two Concurrent Windows Co-Editing**:
   - Launch Window A (`alice`, `owner`) and Window B (`bob`, `member` with `write` grant) connected to the same remote `demo-vault`, opening the same note.
   - Assert `collab-avatars`, `collab-avatar:<bob_id>` in Window A, `collab-avatar:<alice_id>` in Window B, `collab-cursor:<bob_id>` rendered at Bob's live caret, and `collab-active-editors == 2.0`.
   - Type interleaved real keyboard input into Window A (paragraph 1) and Window B (paragraph 2); assert both windows converge to identical visible text and server disk contains the exact converged Markdown bytes after flush (with zero `.collab` files inside the vault folder).
2. **Per-User Chronological Undo/Redo**:
   - While both edits are present, press `Ctrl+Z` in Window A; assert ONLY Alice's edit is undone while Bob's edit remains completely intact in both windows and on disk. Press `Ctrl+Shift+Z` in Window A and verify Alice's edit reappears.
3. **Concurrent CLI / MCP `note_patch` + Agent Presence**:
   - While Window A and Window B are open on the note, execute a concurrent `PATCH /v1/vaults/demo/notes/...` (`patchNote` with `agent_label: "Claude editing §2"`).
   - Assert `collab-agent-badge` appears temporarily in Window A, the patched text converges live without moving Alice's cursor, and disk bytes match.
4. **Offline Edit & Reconnect Convergence**:
   - Pause/stop the server while Window A is open; type offline edits in Window A; assert `collab-status:offline`, `collab-offline-banner`, and `collab-pending-wal-updates >= 1.0`, while Window A stays responsive (zero blocking modals).
   - Simultaneously mutate the note on disk (or via Window B once server restarts) and bring the server back; assert Window A reconnects automatically, merges both edits cleanly, clears `collab-offline-banner`, transitions to `collab-status:synced`, and writes the exact merged UTF-8 Markdown bytes to disk.
5. **Follow Mode, Lock Banner & Admin Disconnect**:
   - Click `collab-avatar:<bob_id>` in Window A → assert `collab-follow-stop` appears and Window A scrolls to Bob's position; press local arrow key → Follow Mode exits cleanly.
   - Acquire an advisory lock on a binary attachment as `alice`, open it in Window B (`bob`) → assert `collab-lock-banner` is displayed and write controls are disabled.
   - In Window A (`owner`), open `Settings → Users & Access → admin-tab:collab`, verify `admin-collab-session:<bob_session_id>` appears, click `admin-collab-disconnect:<bob_session_id>`, and verify Window B immediately receives `permission_revoked` and disconnects cleanly.
6. **Palette & Idle-CPU Sanity**:
   - Switch between Light (`Original teal`) and Dark (`Midnight Ice`) themes with remote cursors visible; verify zero `spacing_scale.rs` violations and zero idle CPU spin when both windows sit idle.
