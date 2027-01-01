//! Multiuser collaborative editing (`rustidian.collab.v1`) wire frames, presence,
//! awareness, advisory lease locks, and client-side handle event types.

use crate::ids::{MutationId, OAuthScope, Revision, UserId, VaultId, VaultPath, VaultPermission};
use crate::problem::ProblemDetails;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Canonical WebSocket subprotocol name negotiated via `Sec-WebSocket-Protocol`.
pub const COLLAB_SUBPROTOCOL: &str = "rustidian.collab.v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollabDocKind {
    Markdown,
    Excalidraw,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollabMode {
    Read,
    Write,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CollabSyncState {
    Connecting,
    Synced,
    Syncing,
    Offline { pending_updates: u32 },
    ReadOnly,
    Disconnected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollabClientKind {
    Desktop,
    Android,
    Cli,
    Mcp,
    Http,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnchorAssoc {
    Before,
    After,
}

/// CRDT-relative document position stable across concurrent insertions/deletions.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RelativeAnchor {
    /// `(actor_id, clock)` of the anchored CRDT item; `None` represents document start.
    pub item_id: Option<(u64, u64)>,
    pub assoc: AnchorAssoc,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RelativeSelection {
    pub anchor: RelativeAnchor,
    pub head: RelativeAnchor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ActiveTableCell {
    pub table: u32,
    pub row: u32,
    pub col: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DrawingPointer {
    pub x: f64,
    pub y: f64,
    pub tool: String,
    #[serde(default)]
    pub selected_element_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParticipantSummary {
    pub session_id: String,
    pub user_id: UserId,
    pub display_name: String,
    pub client_kind: CollabClientKind,
    pub mode: CollabMode,
    pub color_slot: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_label: Option<String>,
    pub joined_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AwarenessPeerState {
    pub session_id: String,
    pub user_id: UserId,
    pub display_name: String,
    pub client_kind: CollabClientKind,
    pub color_slot: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<VaultPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<RelativeSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_table_cell: Option<ActiveTableCell>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drawing_pointer: Option<DrawingPointer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_label: Option<String>,
    pub updated_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceEntry {
    pub session_id: String,
    pub user_id: UserId,
    pub display_name: String,
    pub client_kind: CollabClientKind,
    pub color_slot: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<VaultPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    pub updated_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultPresenceResponse {
    pub vault_id: VaultId,
    pub entries: Vec<PresenceEntry>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetPresenceRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<VaultPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_kind: Option<CollabClientKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvisoryLock {
    pub lock_id: String,
    pub vault_id: VaultId,
    pub path: VaultPath,
    pub owner_user_id: UserId,
    pub owner_display_name: String,
    pub client_kind: CollabClientKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub acquired_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockListResponse {
    pub vault_id: VaultId,
    pub locks: Vec<AdvisoryLock>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcquireLockRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_id: Option<String>,
    #[serde(default)]
    pub force: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteCollabStatus {
    pub path: VaultPath,
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_id: Option<String>,
    pub doc_kind: CollabDocKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_epoch: Option<u64>,
    pub revision: Revision,
    pub editors_count: u32,
    pub observers_count: u32,
    pub dirty_unflushed: bool,
    pub participants: Vec<ParticipantSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_lock: Option<AdvisoryLock>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollabSyncRequest {
    pub state_vector_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_epoch: Option<u64>,
    #[serde(default)]
    pub updates_b64: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mutation_id: Option<MutationId>,
    #[serde(default)]
    pub flush: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollabSyncResponse {
    pub doc_id: String,
    pub path: VaultPath,
    pub compaction_epoch: u64,
    pub state_vector_b64: String,
    pub missing_update_b64: String,
    pub reset_required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acked_client_seq: Option<u64>,
    pub revision: Revision,
    pub active_editors_count: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollabFlushRequest {
    #[serde(default)]
    pub capture_recovery: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollabFlushResponse {
    pub path: VaultPath,
    pub revision: Revision,
    pub sha256: String,
    pub bytes: u64,
    pub flushed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_version_id: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollabRoomSessionDto {
    pub doc_id: String,
    pub path: VaultPath,
    pub doc_kind: CollabDocKind,
    pub compaction_epoch: u64,
    pub revision: Revision,
    pub editors_count: u32,
    pub observers_count: u32,
    pub dirty_unflushed: bool,
    pub participants: Vec<ParticipantSummary>,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollabSessionListDto {
    pub vault_id: VaultId,
    pub sessions: Vec<CollabRoomSessionDto>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminCollabSessionDto {
    pub session_id: String,
    pub vault_id: VaultId,
    pub user_id: UserId,
    pub display_name: String,
    pub client_kind: CollabClientKind,
    pub effective_permission: VaultPermission,
    pub open_paths: Vec<VaultPath>,
    pub connected_at: DateTime<Utc>,
    pub last_activity_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
}

/// Origin tag attached to collaborative CRDT deltas broadcast by the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CollabEditOrigin {
    Peer,
    ExternalFs,
    HttpPatch,
    HttpProperty,
    LinkRewrite,
}

/// Reason a server closes an active document subscription (`doc_closed`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollabCloseReason {
    Trashed,
    DeletedExternally,
    CollabDisabled,
    AdminDisconnected,
    VaultClosed,
}

/// Reason a WebSocket session is terminated mid-flight (`permission_revoked`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionRevokedReason {
    UserSuspended,
    GrantRemoved,
    SessionRevoked,
    #[serde(rename = "oauth_client_revoked")]
    OAuthClientRevoked,
    TokenExpired,
    AdminDisconnected,
}

/// Runtime limits sent by the server inside the `welcome` handshake frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollabSessionLimits {
    pub max_collab_update_bytes: u64,
    pub flush_debounce_ms: u32,
    pub awareness_ttl_ms: u32,
}

/// Document mode change entry sent inside `permission_changed`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocModeChange {
    pub doc_id: String,
    pub mode: CollabMode,
}

/// Multiplexed `rustidian.collab.v1` JSON wire frames (client→server and server→client).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CollabWireFrame {
    // --- Client → Server ---
    Hello {
        protocol: String,
        client_kind: CollabClientKind,
        client_version: String,
        device_id: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        extensions: Vec<String>,
    },
    SubscribeDoc {
        path: VaultPath,
        mode: CollabMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state_vector: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        compaction_epoch: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base_sha256: Option<String>,
    },
    UnsubscribeDoc {
        doc_id: String,
    },
    AwarenessUpdate {
        doc_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<RelativeSelection>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active_table_cell: Option<ActiveTableCell>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        drawing_pointer: Option<DrawingPointer>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        editing_section: Option<String>,
    },
    Ping {
        ts_ms: i64,
    },

    // --- Bidirectional (`doc_update`) ---
    /// CRDT delta frame. Client→server sets `client_seq`; server→client sets
    /// `server_seq`, `actor_id`, `origin`, and optional `user_id`.
    DocUpdate {
        doc_id: String,
        update: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_seq: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        server_seq: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor_id: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<CollabEditOrigin>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_id: Option<UserId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mutation_id: Option<MutationId>,
    },

    // --- Server → Client ---
    Welcome {
        session_id: String,
        actor_id: u64,
        user_id: UserId,
        display_name: String,
        effective_permission: VaultPermission,
        granted_scopes: Vec<OAuthScope>,
        limits: CollabSessionLimits,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        extensions: Vec<String>,
    },
    DocSyncStep1 {
        doc_id: String,
        path: VaultPath,
        doc_kind: CollabDocKind,
        compaction_epoch: u64,
        state_vector: String,
        revision: Revision,
        effective_mode: CollabMode,
        participants: Vec<ParticipantSummary>,
    },
    DocSyncStep2 {
        doc_id: String,
        update: String,
        reset_required: bool,
        revision: Revision,
    },
    DocAck {
        doc_id: String,
        client_seq: u64,
        server_seq: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        materialized_revision: Option<Revision>,
    },
    AwarenessState {
        doc_id: String,
        states: Vec<AwarenessPeerState>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        removed_session_ids: Vec<String>,
    },
    DocRelocated {
        doc_id: String,
        old_path: VaultPath,
        new_path: VaultPath,
        revision: Revision,
    },
    DocClosed {
        doc_id: String,
        path: VaultPath,
        reason: CollabCloseReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        final_revision: Option<Revision>,
    },
    PermissionChanged {
        vault_id: VaultId,
        effective_permission: VaultPermission,
        doc_modes: Vec<DocModeChange>,
    },
    PermissionRevoked {
        reason: PermissionRevokedReason,
        detail: String,
    },
    Error {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        doc_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_seq: Option<u64>,
        problem: Box<ProblemDetails>,
    },
    Pong {
        ts_ms: i64,
        server_ts_ms: i64,
    },
}

impl CollabWireFrame {
    /// Builds a client→server `doc_update` frame.
    #[must_use]
    pub fn client_doc_update(
        doc_id: impl Into<String>,
        client_seq: u64,
        mutation_id: MutationId,
        update: impl Into<String>,
    ) -> Self {
        Self::DocUpdate {
            doc_id: doc_id.into(),
            update: update.into(),
            client_seq: Some(client_seq),
            server_seq: None,
            actor_id: None,
            origin: None,
            user_id: None,
            mutation_id: Some(mutation_id),
        }
    }

    /// Builds a server→client `doc_update` broadcast frame.
    #[must_use]
    pub fn server_doc_update(
        doc_id: impl Into<String>,
        server_seq: u64,
        actor_id: u64,
        origin: CollabEditOrigin,
        user_id: Option<UserId>,
        mutation_id: Option<MutationId>,
        update: impl Into<String>,
    ) -> Self {
        Self::DocUpdate {
            doc_id: doc_id.into(),
            update: update.into(),
            client_seq: None,
            server_seq: Some(server_seq),
            actor_id: Some(actor_id),
            origin: Some(origin),
            user_id,
            mutation_id,
        }
    }
}

/// Resolved remote cursor ready for synchronous UI rendering (zero locks/I/O).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteCursor {
    pub session_id: String,
    pub user_id: UserId,
    pub display_name: String,
    pub client_kind: CollabClientKind,
    pub color_slot: u8,
    pub anchor_char: usize,
    pub head_char: usize,
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_table_cell: Option<ActiveTableCell>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_label: Option<String>,
}

/// Non-blocking events delivered from `CollabDocHandle` into the UI frame loop.
#[derive(Clone, Debug, PartialEq)]
pub enum CollabEvent {
    TextChanged {
        new_text: String,
        origin: CollabEditOrigin,
        adjusted_selection: Option<(usize, usize)>,
    },
    DrawingChanged {
        serialized_json: String,
    },
    CursorsChanged(Vec<RemoteCursor>),
    SyncStateChanged(CollabSyncState),
    Materialized {
        revision: Revision,
    },
    Relocated {
        old_path: VaultPath,
        new_path: VaultPath,
        revision: Revision,
    },
    Closed {
        reason: CollabCloseReason,
        final_revision: Option<Revision>,
    },
    PermissionChanged {
        mode: CollabMode,
    },
    Error(Box<ProblemDetails>),
}

/// Result of executing a per-user collaborative Undo or Redo step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UndoRedoOutcome {
    /// A local origin-scoped CRDT edit group was inverted.
    TextUpdated {
        new_text: String,
        selection: Option<(usize, usize)>,
    },
    /// An interleaved external marker (`table_layout` low ascending or `deletion_undo`
    /// high descending) was reached in chronological order.
    ExternalMarker(u64),
}
