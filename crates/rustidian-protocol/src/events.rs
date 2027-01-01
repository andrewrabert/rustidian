//! Unified real-time `ServerEvent` enum (24 canonical variants) and `EventEnvelope`.

use crate::collab::{AdvisoryLock, CollabClientKind, CollabDocKind, CollabMode, PresenceEntry};
use crate::ids::{MutationId, Revision, UserId, VaultId, VaultPath};
use crate::vault_dto::NodeTimestamps;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

/// Advisory lock lifecycle action emitted on `lock.changed` events.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockChangeAction {
    Acquired,
    Renewed,
    Released,
    Expired,
    ForceReleased,
}

/// Monotonic vault event envelope emitted by local watchers and SSE streams
/// (`GET /v1/vaults/{vault_id}/events`).
///
/// Serializes to the flat OpenAPI `VaultEventEnvelope` shape:
/// `{ "id", "event", "vault_id", "vault_revision", "timestamp", "mutation_id", "payload" }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventEnvelope {
    pub id: String,
    pub event: ServerEvent,
    pub vault_id: VaultId,
    pub vault_revision: u64,
    pub timestamp: DateTime<Utc>,
    pub mutation_id: Option<MutationId>,
}

/// All 24 canonical dot-separated wire event variants matching `openapi.yaml`
/// and `MULTIUSER_EDITING.md`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerEvent {
    NoteUpserted {
        path: VaultPath,
        revision: Revision,
        timestamps: NodeTimestamps,
        aliases: Vec<String>,
        tags: Vec<String>,
    },
    NoteDeleted {
        path: VaultPath,
    },
    NoteRenamed {
        from: VaultPath,
        to: VaultPath,
        is_folder: bool,
    },
    FolderCreated {
        path: VaultPath,
    },
    FolderDeleted {
        path: VaultPath,
    },
    AttachmentUpserted {
        path: VaultPath,
        revision: Revision,
        timestamps: NodeTimestamps,
    },
    AttachmentDeleted {
        path: VaultPath,
    },
    ConfigChanged,
    TrashChanged,
    RecoverySnapshotRecorded {
        path: VaultPath,
        version_id: u64,
    },
    RecoveryCleared,
    BookmarksUpdated,
    ExplorerOrderUpdated,
    WorkspacesUpdated,
    TableLayoutsUpdated,
    ProfileUpdated,
    AuthPermissionsChanged,
    VaultReindexed,
    VaultResyncRequired {
        reason: String,
    },
    CollabSessionStarted {
        doc_id: String,
        path: VaultPath,
        doc_kind: CollabDocKind,
        session_id: String,
        user_id: UserId,
        display_name: String,
        client_kind: CollabClientKind,
        mode: CollabMode,
        active_editors_count: u32,
    },
    CollabSessionEnded {
        doc_id: String,
        path: VaultPath,
        session_id: String,
        user_id: UserId,
        active_editors_count: u32,
        room_closed: bool,
    },
    CollabPresenceChanged {
        path: VaultPath,
        participants: Vec<PresenceEntry>,
    },
    LockChanged {
        path: VaultPath,
        action: LockChangeAction,
        lock: Option<AdvisoryLock>,
    },
    Heartbeat,
}

impl ServerEvent {
    /// All 24 canonical dot-separated SSE event names in specification order.
    pub const ALL_EVENT_NAMES: &'static [&'static str] = &[
        "note.upserted",
        "note.deleted",
        "note.renamed",
        "folder.created",
        "folder.deleted",
        "attachment.upserted",
        "attachment.deleted",
        "config.changed",
        "trash.changed",
        "recovery.snapshot_recorded",
        "recovery.cleared",
        "bookmarks.updated",
        "explorer_order.updated",
        "workspaces.updated",
        "table_layouts.updated",
        "profile.updated",
        "auth.permissions_changed",
        "vault.reindexed",
        "vault.resync_required",
        "collab.session_started",
        "collab.session_ended",
        "collab.presence_changed",
        "lock.changed",
        "heartbeat",
    ];

    #[must_use]
    pub const fn event_name(&self) -> &'static str {
        match self {
            Self::NoteUpserted { .. } => "note.upserted",
            Self::NoteDeleted { .. } => "note.deleted",
            Self::NoteRenamed { .. } => "note.renamed",
            Self::FolderCreated { .. } => "folder.created",
            Self::FolderDeleted { .. } => "folder.deleted",
            Self::AttachmentUpserted { .. } => "attachment.upserted",
            Self::AttachmentDeleted { .. } => "attachment.deleted",
            Self::ConfigChanged => "config.changed",
            Self::TrashChanged => "trash.changed",
            Self::RecoverySnapshotRecorded { .. } => "recovery.snapshot_recorded",
            Self::RecoveryCleared => "recovery.cleared",
            Self::BookmarksUpdated => "bookmarks.updated",
            Self::ExplorerOrderUpdated => "explorer_order.updated",
            Self::WorkspacesUpdated => "workspaces.updated",
            Self::TableLayoutsUpdated => "table_layouts.updated",
            Self::ProfileUpdated => "profile.updated",
            Self::AuthPermissionsChanged => "auth.permissions_changed",
            Self::VaultReindexed => "vault.reindexed",
            Self::VaultResyncRequired { .. } => "vault.resync_required",
            Self::CollabSessionStarted { .. } => "collab.session_started",
            Self::CollabSessionEnded { .. } => "collab.session_ended",
            Self::CollabPresenceChanged { .. } => "collab.presence_changed",
            Self::LockChanged { .. } => "lock.changed",
            Self::Heartbeat => "heartbeat",
        }
    }

    fn payload_value(&self) -> Result<serde_json::Value, serde_json::Error> {
        match self {
            Self::NoteUpserted {
                path,
                revision,
                timestamps,
                aliases,
                tags,
            } => serde_json::to_value(NoteUpsertedPayload {
                path,
                revision,
                timestamps,
                aliases,
                tags,
            }),
            Self::NoteDeleted { path }
            | Self::FolderCreated { path }
            | Self::FolderDeleted { path }
            | Self::AttachmentDeleted { path } => serde_json::to_value(PathPayload { path }),
            Self::NoteRenamed {
                from,
                to,
                is_folder,
            } => serde_json::to_value(NoteRenamedPayload {
                from,
                to,
                is_folder: *is_folder,
            }),
            Self::AttachmentUpserted {
                path,
                revision,
                timestamps,
            } => serde_json::to_value(AttachmentUpsertedPayload {
                path,
                revision,
                timestamps,
            }),
            Self::RecoverySnapshotRecorded { path, version_id } => {
                serde_json::to_value(RecoverySnapshotRecordedPayload {
                    path,
                    version_id: *version_id,
                })
            }
            Self::VaultResyncRequired { reason } => {
                serde_json::to_value(VaultResyncRequiredPayload { reason })
            }
            Self::CollabSessionStarted {
                doc_id,
                path,
                doc_kind,
                session_id,
                user_id,
                display_name,
                client_kind,
                mode,
                active_editors_count,
            } => serde_json::to_value(CollabSessionStartedPayload {
                doc_id,
                path,
                doc_kind: *doc_kind,
                session_id,
                user_id,
                display_name,
                client_kind: *client_kind,
                mode: *mode,
                active_editors_count: *active_editors_count,
            }),
            Self::CollabSessionEnded {
                doc_id,
                path,
                session_id,
                user_id,
                active_editors_count,
                room_closed,
            } => serde_json::to_value(CollabSessionEndedPayload {
                doc_id,
                path,
                session_id,
                user_id,
                active_editors_count: *active_editors_count,
                room_closed: *room_closed,
            }),
            Self::CollabPresenceChanged { path, participants } => {
                serde_json::to_value(CollabPresenceChangedPayload { path, participants })
            }
            Self::LockChanged { path, action, lock } => serde_json::to_value(LockChangedPayload {
                path,
                action: *action,
                lock,
            }),
            Self::ConfigChanged
            | Self::TrashChanged
            | Self::RecoveryCleared
            | Self::BookmarksUpdated
            | Self::ExplorerOrderUpdated
            | Self::WorkspacesUpdated
            | Self::TableLayoutsUpdated
            | Self::ProfileUpdated
            | Self::AuthPermissionsChanged
            | Self::VaultReindexed
            | Self::Heartbeat => Ok(serde_json::Value::Object(serde_json::Map::new())),
        }
    }

    fn from_name_and_payload(
        event_name: &str,
        payload: serde_json::Value,
    ) -> Result<Self, serde_json::Error> {
        match event_name {
            "note.upserted" => {
                let p: NoteUpsertedPayloadOwned = serde_json::from_value(payload)?;
                Ok(Self::NoteUpserted {
                    path: p.path,
                    revision: p.revision,
                    timestamps: p.timestamps,
                    aliases: p.aliases,
                    tags: p.tags,
                })
            }
            "note.deleted" => {
                let p: PathPayloadOwned = serde_json::from_value(payload)?;
                Ok(Self::NoteDeleted { path: p.path })
            }
            "note.renamed" => {
                let p: NoteRenamedPayloadOwned = serde_json::from_value(payload)?;
                Ok(Self::NoteRenamed {
                    from: p.from,
                    to: p.to,
                    is_folder: p.is_folder,
                })
            }
            "folder.created" => {
                let p: PathPayloadOwned = serde_json::from_value(payload)?;
                Ok(Self::FolderCreated { path: p.path })
            }
            "folder.deleted" => {
                let p: PathPayloadOwned = serde_json::from_value(payload)?;
                Ok(Self::FolderDeleted { path: p.path })
            }
            "attachment.upserted" => {
                let p: AttachmentUpsertedPayloadOwned = serde_json::from_value(payload)?;
                Ok(Self::AttachmentUpserted {
                    path: p.path,
                    revision: p.revision,
                    timestamps: p.timestamps,
                })
            }
            "attachment.deleted" => {
                let p: PathPayloadOwned = serde_json::from_value(payload)?;
                Ok(Self::AttachmentDeleted { path: p.path })
            }
            "config.changed" => Ok(Self::ConfigChanged),
            "trash.changed" => Ok(Self::TrashChanged),
            "recovery.snapshot_recorded" => {
                let p: RecoverySnapshotRecordedPayloadOwned = serde_json::from_value(payload)?;
                Ok(Self::RecoverySnapshotRecorded {
                    path: p.path,
                    version_id: p.version_id,
                })
            }
            "recovery.cleared" => Ok(Self::RecoveryCleared),
            "bookmarks.updated" => Ok(Self::BookmarksUpdated),
            "explorer_order.updated" => Ok(Self::ExplorerOrderUpdated),
            "workspaces.updated" => Ok(Self::WorkspacesUpdated),
            "table_layouts.updated" => Ok(Self::TableLayoutsUpdated),
            "profile.updated" => Ok(Self::ProfileUpdated),
            "auth.permissions_changed" => Ok(Self::AuthPermissionsChanged),
            "vault.reindexed" => Ok(Self::VaultReindexed),
            "vault.resync_required" => {
                let p: VaultResyncRequiredPayloadOwned = serde_json::from_value(payload)?;
                Ok(Self::VaultResyncRequired { reason: p.reason })
            }
            "collab.session_started" => {
                let p: CollabSessionStartedPayloadOwned = serde_json::from_value(payload)?;
                Ok(Self::CollabSessionStarted {
                    doc_id: p.doc_id,
                    path: p.path,
                    doc_kind: p.doc_kind,
                    session_id: p.session_id,
                    user_id: p.user_id,
                    display_name: p.display_name,
                    client_kind: p.client_kind,
                    mode: p.mode,
                    active_editors_count: p.active_editors_count,
                })
            }
            "collab.session_ended" => {
                let p: CollabSessionEndedPayloadOwned = serde_json::from_value(payload)?;
                Ok(Self::CollabSessionEnded {
                    doc_id: p.doc_id,
                    path: p.path,
                    session_id: p.session_id,
                    user_id: p.user_id,
                    active_editors_count: p.active_editors_count,
                    room_closed: p.room_closed,
                })
            }
            "collab.presence_changed" => {
                let p: CollabPresenceChangedPayloadOwned = serde_json::from_value(payload)?;
                Ok(Self::CollabPresenceChanged {
                    path: p.path,
                    participants: p.participants,
                })
            }
            "lock.changed" => {
                let p: LockChangedPayloadOwned = serde_json::from_value(payload)?;
                Ok(Self::LockChanged {
                    path: p.path,
                    action: p.action,
                    lock: p.lock,
                })
            }
            "heartbeat" => Ok(Self::Heartbeat),
            unknown => Err(serde::de::Error::custom(format!(
                "unknown server event '{unknown}'"
            ))),
        }
    }
}

impl Serialize for ServerEvent {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let wire = TaggedServerEvent {
            event: self.event_name(),
            payload: self.payload_value().map_err(serde::ser::Error::custom)?,
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ServerEvent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = TaggedServerEventOwned::deserialize(deserializer)?;
        let payload = wire
            .payload
            .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
        Self::from_name_and_payload(&wire.event, payload).map_err(de::Error::custom)
    }
}

impl Serialize for EventEnvelope {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let wire = WireEventEnvelope {
            id: &self.id,
            event: self.event.event_name(),
            vault_id: &self.vault_id,
            vault_revision: self.vault_revision,
            timestamp: self.timestamp,
            mutation_id: self.mutation_id.as_ref(),
            payload: self
                .event
                .payload_value()
                .map_err(serde::ser::Error::custom)?,
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for EventEnvelope {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = WireEventEnvelopeOwned::deserialize(deserializer)?;
        let payload = wire
            .payload
            .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
        let event =
            ServerEvent::from_name_and_payload(&wire.event, payload).map_err(de::Error::custom)?;
        Ok(Self {
            id: wire.id,
            event,
            vault_id: wire.vault_id,
            vault_revision: wire.vault_revision,
            timestamp: wire.timestamp,
            mutation_id: wire.mutation_id,
        })
    }
}

#[derive(Serialize)]
struct TaggedServerEvent<'a> {
    event: &'a str,
    payload: serde_json::Value,
}

#[derive(Deserialize)]
struct TaggedServerEventOwned {
    event: String,
    #[serde(default)]
    payload: Option<serde_json::Value>,
}

#[derive(Serialize)]
struct WireEventEnvelope<'a> {
    id: &'a str,
    event: &'a str,
    vault_id: &'a VaultId,
    vault_revision: u64,
    timestamp: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mutation_id: Option<&'a MutationId>,
    payload: serde_json::Value,
}

#[derive(Deserialize)]
struct WireEventEnvelopeOwned {
    id: String,
    event: String,
    vault_id: VaultId,
    vault_revision: u64,
    timestamp: DateTime<Utc>,
    #[serde(default)]
    mutation_id: Option<MutationId>,
    #[serde(default)]
    payload: Option<serde_json::Value>,
}

#[derive(Serialize)]
struct NoteUpsertedPayload<'a> {
    path: &'a VaultPath,
    revision: &'a Revision,
    timestamps: &'a NodeTimestamps,
    aliases: &'a [String],
    tags: &'a [String],
}

#[derive(Deserialize)]
struct NoteUpsertedPayloadOwned {
    path: VaultPath,
    revision: Revision,
    timestamps: NodeTimestamps,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Serialize)]
struct PathPayload<'a> {
    path: &'a VaultPath,
}

#[derive(Deserialize)]
struct PathPayloadOwned {
    path: VaultPath,
}

#[derive(Serialize)]
struct NoteRenamedPayload<'a> {
    from: &'a VaultPath,
    to: &'a VaultPath,
    is_folder: bool,
}

#[derive(Deserialize)]
struct NoteRenamedPayloadOwned {
    from: VaultPath,
    to: VaultPath,
    #[serde(default)]
    is_folder: bool,
}

#[derive(Serialize)]
struct AttachmentUpsertedPayload<'a> {
    path: &'a VaultPath,
    revision: &'a Revision,
    timestamps: &'a NodeTimestamps,
}

#[derive(Deserialize)]
struct AttachmentUpsertedPayloadOwned {
    path: VaultPath,
    revision: Revision,
    timestamps: NodeTimestamps,
}

#[derive(Serialize)]
struct RecoverySnapshotRecordedPayload<'a> {
    path: &'a VaultPath,
    version_id: u64,
}

#[derive(Deserialize)]
struct RecoverySnapshotRecordedPayloadOwned {
    path: VaultPath,
    version_id: u64,
}

#[derive(Serialize)]
struct VaultResyncRequiredPayload<'a> {
    reason: &'a str,
}

#[derive(Deserialize)]
struct VaultResyncRequiredPayloadOwned {
    reason: String,
}

#[derive(Serialize)]
struct CollabSessionStartedPayload<'a> {
    doc_id: &'a str,
    path: &'a VaultPath,
    doc_kind: CollabDocKind,
    session_id: &'a str,
    user_id: &'a UserId,
    display_name: &'a str,
    client_kind: CollabClientKind,
    mode: CollabMode,
    active_editors_count: u32,
}

#[derive(Deserialize)]
struct CollabSessionStartedPayloadOwned {
    doc_id: String,
    path: VaultPath,
    doc_kind: CollabDocKind,
    session_id: String,
    user_id: UserId,
    display_name: String,
    client_kind: CollabClientKind,
    mode: CollabMode,
    active_editors_count: u32,
}

#[derive(Serialize)]
struct CollabSessionEndedPayload<'a> {
    doc_id: &'a str,
    path: &'a VaultPath,
    session_id: &'a str,
    user_id: &'a UserId,
    active_editors_count: u32,
    room_closed: bool,
}

#[derive(Deserialize)]
struct CollabSessionEndedPayloadOwned {
    doc_id: String,
    path: VaultPath,
    session_id: String,
    user_id: UserId,
    active_editors_count: u32,
    room_closed: bool,
}

#[derive(Serialize)]
struct CollabPresenceChangedPayload<'a> {
    path: &'a VaultPath,
    participants: &'a [PresenceEntry],
}

#[derive(Deserialize)]
struct CollabPresenceChangedPayloadOwned {
    path: VaultPath,
    participants: Vec<PresenceEntry>,
}

#[derive(Serialize)]
struct LockChangedPayload<'a> {
    path: &'a VaultPath,
    action: LockChangeAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    lock: &'a Option<AdvisoryLock>,
}

#[derive(Deserialize)]
struct LockChangedPayloadOwned {
    path: VaultPath,
    action: LockChangeAction,
    #[serde(default)]
    lock: Option<AdvisoryLock>,
}
