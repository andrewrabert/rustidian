//! Full `rustidian.collab.v1` collaborative editing engine:
//! - Isolated per-vault `redb` sidecar store strictly under `<state_dir>/collab/<vault_id>/collab.redb`
//! - `TextCrdt` & `ExcalidrawCrdt` rooms with debounced + ceiling + last-leave + explicit + shutdown atomic materialization
//! - `imara-diff` external-FS diff ingestion (`origin = "external-fs"`, `actor_id = 0`)
//! - Live interop with HTTP `PATCH`, `PUT`, `:properties/{key}`, `rename`/`move`/`trash`, `:collab/sync`, `:collab/flush`
//! - Multiplexed WebSocket session handler with strict `Origin` check and immediate mid-session revocation/downgrade

use crate::{
    auth::{AuthContext, AuthRevocationEvent, AuthService, ResourceKind},
    config::ServerConfig,
    error::{ApiError, ApiResult},
    events::EventBroker,
    locks::LockManager,
    presence::{PresenceManager, deterministic_color_slot},
    store::ServerStore,
    vault_engine::{VaultRegistry, build_revision_mismatch_error, safe_existing_file},
};
use axum::extract::ws::{CloseFrame, Message, WebSocket};
use base64::Engine as _;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use futures_util::{SinkExt, StreamExt};
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use rustidian_core::{
    crdt::{
        EXTERNAL_ACTOR_ID, ExcalidrawCrdt, ExcalidrawStateVector, MAX_UPDATE_BYTES, StateVector,
        TextCrdt, diff_to_byte_edits,
    },
    metadata,
    snapshot::{sha256_hex, sha256_revision},
};
use rustidian_protocol::{
    AdminCollabSessionDto, AuditOutcome, AwarenessPeerState, CollabClientKind, CollabCloseReason,
    CollabDocKind, CollabEditOrigin, CollabFlushResponse, CollabMode, CollabRoomSessionDto,
    CollabSessionLimits, CollabSyncRequest, CollabSyncResponse, CollabWireFrame,
    ConflictResolution, DocModeChange, NoteCollabStatus, NotePatchRequest, NotePatchResponse,
    NotePropertiesDto, OAuthScope, ParticipantSummary, PermissionRevokedReason, PresenceEntry,
    ProblemDetails, Revision, SaveNoteRequest, SaveNoteResult, ServerEvent, UserId, VaultId,
    VaultPath, VaultPermission,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    fs,
    path::Path,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use uuid::Uuid;

const DOCS_META_TABLE: TableDefinition<&str, &str> = TableDefinition::new("docs_meta");
const PATH_INDEX_TABLE: TableDefinition<&str, &str> = TableDefinition::new("path_index");
const DOC_SNAPSHOTS_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("doc_snapshots");
const DOC_UPDATES_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("doc_updates");

const MAX_DIRTY_CEILING: Duration = Duration::from_secs(10);
const MAX_RECENT_REVISIONS: usize = 16;
const MAX_READONLY_VIOLATIONS: u32 = 3;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SidecarDocMeta {
    doc_id: String,
    path: VaultPath,
    doc_kind: CollabDocKind,
    compaction_epoch: u64,
    last_materialized_sha256: String,
    last_materialized_rev: Revision,
    update_count: u64,
}

/// Per-vault CRDT sidecar store strictly inside `<state_dir>/collab/<vault_id>/collab.redb`.
/// NEVER writes inside `<vault>/` or `<vault>/.obsidian/`.
type SidecarPayload = (Option<Vec<u8>>, Vec<Vec<u8>>);

struct CollabSidecarStore {
    db: Database,
}

impl CollabSidecarStore {
    fn open(state_dir: &Path, vault_id: &VaultId) -> ApiResult<Self> {
        let dir = state_dir.join("collab").join(vault_id.as_str());
        fs::create_dir_all(&dir)?;
        let db_path = dir.join("collab.redb");
        let db = Database::create(&db_path)
            .map_err(|e| ApiError::internal(format!("open collab sidecar: {e}")))?;
        let wt = db
            .begin_write()
            .map_err(|e| ApiError::internal(format!("init collab sidecar: {e}")))?;
        {
            let _ = wt.open_table(DOCS_META_TABLE);
            let _ = wt.open_table(PATH_INDEX_TABLE);
            let _ = wt.open_table(DOC_SNAPSHOTS_TABLE);
            let _ = wt.open_table(DOC_UPDATES_TABLE);
        }
        wt.commit()
            .map_err(|e| ApiError::internal(format!("commit collab sidecar init: {e}")))?;
        Ok(Self { db })
    }

    fn get_doc_meta_by_path(&self, path: &VaultPath) -> ApiResult<Option<SidecarDocMeta>> {
        let rt = self
            .db
            .begin_read()
            .map_err(|e| ApiError::internal(format!("sidecar read: {e}")))?;
        let path_tbl = rt
            .open_table(PATH_INDEX_TABLE)
            .map_err(|e| ApiError::internal(format!("sidecar path_index: {e}")))?;
        let Some(id_guard) = path_tbl
            .get(path.as_str())
            .map_err(|e| ApiError::internal(format!("sidecar path get: {e}")))?
        else {
            return Ok(None);
        };
        let doc_id = id_guard.value().to_owned();
        let meta_tbl = rt
            .open_table(DOCS_META_TABLE)
            .map_err(|e| ApiError::internal(format!("sidecar docs_meta: {e}")))?;
        let Some(meta_guard) = meta_tbl
            .get(doc_id.as_str())
            .map_err(|e| ApiError::internal(format!("sidecar meta get: {e}")))?
        else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_str(meta_guard.value())?))
    }

    fn save_meta_and_snapshot(
        &self,
        meta: &SidecarDocMeta,
        snapshot_bytes: &[u8],
    ) -> ApiResult<()> {
        let meta_json = serde_json::to_string(meta)?;
        let wt = self
            .db
            .begin_write()
            .map_err(|e| ApiError::internal(format!("sidecar write: {e}")))?;
        {
            let mut meta_tbl = wt
                .open_table(DOCS_META_TABLE)
                .map_err(|e| ApiError::internal(format!("sidecar docs_meta: {e}")))?;
            meta_tbl
                .insert(meta.doc_id.as_str(), meta_json.as_str())
                .map_err(|e| ApiError::internal(format!("sidecar meta insert: {e}")))?;
            let mut path_tbl = wt
                .open_table(PATH_INDEX_TABLE)
                .map_err(|e| ApiError::internal(format!("sidecar path_index: {e}")))?;
            path_tbl
                .insert(meta.path.as_str(), meta.doc_id.as_str())
                .map_err(|e| ApiError::internal(format!("sidecar path insert: {e}")))?;
            let mut snap_tbl = wt
                .open_table(DOC_SNAPSHOTS_TABLE)
                .map_err(|e| ApiError::internal(format!("sidecar snapshots: {e}")))?;
            snap_tbl
                .insert(meta.doc_id.as_str(), snapshot_bytes)
                .map_err(|e| ApiError::internal(format!("sidecar snapshot insert: {e}")))?;
        }
        wt.commit()
            .map_err(|e| ApiError::internal(format!("sidecar commit: {e}")))?;
        Ok(())
    }

    fn append_update(&self, meta: &SidecarDocMeta, seq: u64, update_bytes: &[u8]) -> ApiResult<()> {
        let meta_json = serde_json::to_string(meta)?;
        let upd_key = format!("{}:{seq:020}", meta.doc_id);
        let wt = self
            .db
            .begin_write()
            .map_err(|e| ApiError::internal(format!("sidecar write: {e}")))?;
        {
            let mut meta_tbl = wt
                .open_table(DOCS_META_TABLE)
                .map_err(|e| ApiError::internal(format!("sidecar docs_meta: {e}")))?;
            meta_tbl
                .insert(meta.doc_id.as_str(), meta_json.as_str())
                .map_err(|e| ApiError::internal(format!("sidecar meta insert: {e}")))?;
            let mut upd_tbl = wt
                .open_table(DOC_UPDATES_TABLE)
                .map_err(|e| ApiError::internal(format!("sidecar updates: {e}")))?;
            upd_tbl
                .insert(upd_key.as_str(), update_bytes)
                .map_err(|e| ApiError::internal(format!("sidecar update insert: {e}")))?;
        }
        wt.commit()
            .map_err(|e| ApiError::internal(format!("sidecar commit: {e}")))?;
        Ok(())
    }

    fn load_snapshot_and_updates(&self, doc_id: &str) -> ApiResult<SidecarPayload> {
        let rt = self
            .db
            .begin_read()
            .map_err(|e| ApiError::internal(format!("sidecar read: {e}")))?;
        let snap_tbl = rt
            .open_table(DOC_SNAPSHOTS_TABLE)
            .map_err(|e| ApiError::internal(format!("sidecar snapshots: {e}")))?;
        let snap = snap_tbl
            .get(doc_id)
            .map_err(|e| ApiError::internal(format!("sidecar snap get: {e}")))?
            .map(|g| g.value().to_vec());

        let upd_tbl = rt
            .open_table(DOC_UPDATES_TABLE)
            .map_err(|e| ApiError::internal(format!("sidecar updates: {e}")))?;
        let prefix = format!("{doc_id}:");
        let mut updates = Vec::new();
        for item in upd_tbl
            .iter()
            .map_err(|e| ApiError::internal(format!("sidecar updates iter: {e}")))?
        {
            let (k, v) =
                item.map_err(|e| ApiError::internal(format!("sidecar update entry: {e}")))?;
            if k.value().starts_with(&prefix) {
                updates.push(v.value().to_vec());
            }
        }
        Ok((snap, updates))
    }

    fn relocate_path(
        &self,
        doc_id: &str,
        old_path: &VaultPath,
        new_path: &VaultPath,
        meta: &SidecarDocMeta,
    ) -> ApiResult<()> {
        let meta_json = serde_json::to_string(meta)?;
        let wt = self
            .db
            .begin_write()
            .map_err(|e| ApiError::internal(format!("sidecar write: {e}")))?;
        {
            let mut path_tbl = wt
                .open_table(PATH_INDEX_TABLE)
                .map_err(|e| ApiError::internal(format!("sidecar path_index: {e}")))?;
            let _ = path_tbl.remove(old_path.as_str());
            path_tbl
                .insert(new_path.as_str(), doc_id)
                .map_err(|e| ApiError::internal(format!("sidecar path insert: {e}")))?;
            let mut meta_tbl = wt
                .open_table(DOCS_META_TABLE)
                .map_err(|e| ApiError::internal(format!("sidecar docs_meta: {e}")))?;
            meta_tbl
                .insert(doc_id, meta_json.as_str())
                .map_err(|e| ApiError::internal(format!("sidecar meta insert: {e}")))?;
        }
        wt.commit()
            .map_err(|e| ApiError::internal(format!("sidecar commit: {e}")))?;
        Ok(())
    }

    fn remove_path_index(&self, path: &VaultPath) -> ApiResult<()> {
        let wt = self
            .db
            .begin_write()
            .map_err(|e| ApiError::internal(format!("sidecar write: {e}")))?;
        {
            let mut path_tbl = wt
                .open_table(PATH_INDEX_TABLE)
                .map_err(|e| ApiError::internal(format!("sidecar path_index: {e}")))?;
            let _ = path_tbl.remove(path.as_str());
        }
        wt.commit()
            .map_err(|e| ApiError::internal(format!("sidecar commit: {e}")))?;
        Ok(())
    }
}

enum RoomCrdt {
    Text(Box<TextCrdt>),
    Excalidraw(Box<ExcalidrawCrdt>),
}

impl RoomCrdt {
    fn doc_kind(&self) -> CollabDocKind {
        match self {
            Self::Text(_) => CollabDocKind::Markdown,
            Self::Excalidraw(_) => CollabDocKind::Excalidraw,
        }
    }

    fn compaction_epoch(&self) -> u64 {
        match self {
            Self::Text(t) => t.compaction_epoch(),
            Self::Excalidraw(e) => e.compaction_epoch(),
        }
    }

    fn materialize_text(&self) -> ApiResult<String> {
        match self {
            Self::Text(t) => Ok(t.text()),
            Self::Excalidraw(e) => e.serialize().map_err(ApiError::from),
        }
    }

    fn encode_state_vector_b64(&self) -> String {
        let bytes = match self {
            Self::Text(t) => t.encode_state_vector(),
            Self::Excalidraw(e) => e.encode_state_vector(),
        };
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    fn encode_full_snapshot_bytes(&self) -> Vec<u8> {
        match self {
            Self::Text(t) => {
                let upd = t.encode_diff_since(&StateVector::default());
                TextCrdt::encode_update_bytes(&upd)
            }
            Self::Excalidraw(e) => {
                let upd = e.encode_diff_since(&ExcalidrawStateVector::default());
                ExcalidrawCrdt::encode_update_bytes(&upd)
            }
        }
    }

    fn encode_diff_for_client(
        &self,
        client_sv_b64: Option<&str>,
        client_epoch: Option<u64>,
    ) -> (Vec<u8>, bool) {
        let current_epoch = self.compaction_epoch();
        let reset_required = client_epoch.is_some_and(|e| e < current_epoch);
        if reset_required {
            return (self.encode_full_snapshot_bytes(), true);
        }
        match self {
            Self::Text(t) => {
                let sv = client_sv_b64
                    .and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok())
                    .and_then(|b| TextCrdt::decode_state_vector(&b).ok())
                    .unwrap_or_default();
                let diff = t.encode_diff_since(&sv);
                (TextCrdt::encode_update_bytes(&diff), false)
            }
            Self::Excalidraw(e) => {
                let sv = client_sv_b64
                    .and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok())
                    .and_then(|b| ExcalidrawCrdt::decode_state_vector(&b).ok())
                    .unwrap_or_default();
                let diff = e.encode_diff_since(&sv);
                (ExcalidrawCrdt::encode_update_bytes(&diff), false)
            }
        }
    }
}

struct RoomParticipant {
    summary: ParticipantSummary,
    tx: mpsc::UnboundedSender<CollabWireFrame>,
}

struct CollabRoomInner {
    doc_id: String,
    vault_id: VaultId,
    path: VaultPath,
    crdt: RoomCrdt,
    last_materialized_text: String,
    last_materialized_sha256: String,
    last_materialized_rev: Revision,
    dirty: bool,
    first_dirty_at: Option<Instant>,
    last_mutation_at: Option<Instant>,
    server_seq: u64,
    update_count: u64,
    started_at: DateTime<Utc>,
    last_activity_at: DateTime<Utc>,
    participants: HashMap<String, RoomParticipant>,
    awareness: HashMap<String, AwarenessPeerState>,
    recent_revisions: VecDeque<(Revision, String)>,
    sidecar_persisted: bool,
    flush_scheduled: bool,
}

impl CollabRoomInner {
    fn record_revision(&mut self, rev: Revision, text: String) {
        if self.recent_revisions.back().is_some_and(|(r, _)| r == &rev) {
            return;
        }
        if self.recent_revisions.len() >= MAX_RECENT_REVISIONS {
            self.recent_revisions.pop_front();
        }
        self.recent_revisions.push_back((rev, text));
    }

    fn text_for_revision(&self, rev: &Revision) -> Option<String> {
        if rev == &self.last_materialized_rev {
            return Some(self.last_materialized_text.clone());
        }
        if let Some((_, t)) = self.recent_revisions.iter().rev().find(|(r, _)| r == rev) {
            return Some(t.clone());
        }
        if let Ok(live) = self.crdt.materialize_text()
            && sha256_revision(live.as_bytes()) == *rev
        {
            return Some(live);
        }
        None
    }

    fn editors_count(&self) -> u32 {
        self.participants
            .values()
            .filter(|p| p.summary.mode == CollabMode::Write)
            .count() as u32
    }

    fn observers_count(&self) -> u32 {
        self.participants
            .values()
            .filter(|p| p.summary.mode == CollabMode::Read)
            .count() as u32
    }

    fn participant_summaries(&self) -> Vec<ParticipantSummary> {
        self.participants
            .values()
            .map(|p| p.summary.clone())
            .collect()
    }

    fn broadcast_except(&self, skip_session_id: Option<&str>, frame: &CollabWireFrame) {
        for (sid, part) in &self.participants {
            if skip_session_id == Some(sid.as_str()) {
                continue;
            }
            let _ = part.tx.send(frame.clone());
        }
    }

    fn sidecar_meta(&self) -> SidecarDocMeta {
        SidecarDocMeta {
            doc_id: self.doc_id.clone(),
            path: self.path.clone(),
            doc_kind: self.crdt.doc_kind(),
            compaction_epoch: self.crdt.compaction_epoch(),
            last_materialized_sha256: self.last_materialized_sha256.clone(),
            last_materialized_rev: self.last_materialized_rev.clone(),
            update_count: self.update_count,
        }
    }
}

struct CollabRoom {
    inner: RwLock<CollabRoomInner>,
    flush_lock: AsyncMutex<()>,
}

struct ActiveWsSession {
    session_id: String,
    vault_id: VaultId,
    user_id: UserId,
    display_name: String,
    client_kind: CollabClientKind,
    effective_permission: VaultPermission,
    open_docs: HashMap<String, (VaultPath, CollabMode)>,
    connected_at: DateTime<Utc>,
    last_activity_at: DateTime<Utc>,
    ip_address: Option<String>,
    user_agent: Option<String>,
}

/// Central multi-vault collaborative editing hub.
pub struct CollabManager {
    config: ServerConfig,
    store: Arc<ServerStore>,
    auth: Arc<AuthService>,
    vaults: Arc<VaultRegistry>,
    events: Arc<EventBroker>,
    locks: Arc<LockManager>,
    presence: Arc<PresenceManager>,
    rooms: RwLock<HashMap<(VaultId, VaultPath), Arc<CollabRoom>>>,
    rooms_by_doc_id: RwLock<HashMap<String, Arc<CollabRoom>>>,
    sidecars: Mutex<HashMap<VaultId, Arc<CollabSidecarStore>>>,
    ws_sessions: RwLock<HashMap<String, ActiveWsSession>>,
    actor_seq: AtomicU64,
}

impl CollabManager {
    #[must_use]
    pub fn new(
        config: ServerConfig,
        store: Arc<ServerStore>,
        auth: Arc<AuthService>,
        vaults: Arc<VaultRegistry>,
        events: Arc<EventBroker>,
        locks: Arc<LockManager>,
        presence: Arc<PresenceManager>,
    ) -> Self {
        Self {
            config,
            store,
            auth,
            vaults,
            events,
            locks,
            presence,
            rooms: RwLock::new(HashMap::new()),
            rooms_by_doc_id: RwLock::new(HashMap::new()),
            sidecars: Mutex::new(HashMap::new()),
            ws_sessions: RwLock::new(HashMap::new()),
            actor_seq: AtomicU64::new(1),
        }
    }

    fn next_actor_id(&self) -> u64 {
        self.actor_seq.fetch_add(1, Ordering::Relaxed).max(1)
    }

    fn sidecar_for(&self, vault_id: &VaultId) -> ApiResult<Arc<CollabSidecarStore>> {
        let mut map = self.sidecars.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = map.get(vault_id) {
            return Ok(Arc::clone(s));
        }
        let store = Arc::new(CollabSidecarStore::open(&self.config.state_dir, vault_id)?);
        map.insert(vault_id.clone(), Arc::clone(&store));
        Ok(store)
    }

    fn active_room(&self, vault_id: &VaultId, path: &VaultPath) -> Option<Arc<CollabRoom>> {
        self.rooms
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(vault_id.clone(), path.clone()))
            .cloned()
    }

    fn active_room_by_id(&self, doc_id: &str) -> Option<Arc<CollabRoom>> {
        self.rooms_by_doc_id
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(doc_id)
            .cloned()
    }

    /// Returns `(is_active, editors_count)` for a note path.
    #[must_use]
    pub fn active_session_counts(&self, vault_id: &VaultId, path: &VaultPath) -> (bool, u32) {
        if let Some(room) = self.active_room(vault_id, path) {
            let guard = room.inner.read().unwrap_or_else(|e| e.into_inner());
            (true, guard.editors_count())
        } else {
            (false, 0)
        }
    }

    /// Returns live materialized `(text, revision)` if a room is currently active for `(vault_id, path)`.
    #[must_use]
    pub fn live_text_and_revision(
        &self,
        vault_id: &VaultId,
        path: &VaultPath,
    ) -> Option<(String, Revision)> {
        let room = self.active_room(vault_id, path)?;
        let guard = room.inner.read().unwrap_or_else(|e| e.into_inner());
        let text = guard.crdt.materialize_text().ok()?;
        let rev = sha256_revision(text.as_bytes());
        Some((text, rev))
    }

    /// Opens or gets an active `CollabRoom`, cold-seeding from disk or restoring from sidecar
    /// with immediate external-FS reconciliation.
    fn get_or_open_room(&self, vault_id: &VaultId, path: &VaultPath) -> ApiResult<Arc<CollabRoom>> {
        if let Some(existing) = self.active_room(vault_id, path) {
            return Ok(existing);
        }

        let (managed, rec) = self.vaults.get(vault_id)?;
        let doc = managed.read_note_disk(path)?;
        if doc.content.len() as u64 > self.config.limits.max_note_bytes {
            return Err(ApiError::payload_too_large(format!(
                "Note exceeds max_note_bytes ({})",
                self.config.limits.max_note_bytes
            )));
        }

        let is_excalidraw_path =
            path.as_str().ends_with(".excalidraw") || path.as_str().ends_with(".excalidraw.md");
        let use_excalidraw = is_excalidraw_path && rec.settings.collab.excalidraw_crdt;
        let disk_sha = sha256_hex(doc.content.as_bytes());
        let disk_rev = Revision::new(format!("sha256:{disk_sha}"));

        let sidecar = self.sidecar_for(vault_id)?;
        let (
            doc_id,
            mut crdt,
            mut last_mat_text,
            mut last_mat_sha,
            mut last_mat_rev,
            update_count,
            sidecar_persisted,
        ) = if let Some(meta) = sidecar.get_doc_meta_by_path(path)? {
            let (snap, updates) = sidecar.load_snapshot_and_updates(&meta.doc_id)?;
            let restored = restore_crdt_from_sidecar(
                meta.doc_kind,
                path.as_str().ends_with(".md"),
                meta.compaction_epoch,
                snap.as_deref(),
                &updates,
            );
            if let Ok(mut restored_crdt) = restored {
                let prev_text = restored_crdt.materialize_text().unwrap_or_default();
                let prev_sha = sha256_hex(prev_text.as_bytes());
                if prev_sha != disk_sha {
                    // External-FS reconciliation on warm sidecar load!
                    if let RoomCrdt::Text(ref mut tc) = restored_crdt {
                        let _ = tc.ingest_external_text(&prev_text, &doc.content);
                    } else if use_excalidraw
                        && let Ok(fresh) = ExcalidrawCrdt::seed_from_source(
                            path.as_str().ends_with(".md"),
                            &doc.content,
                            meta.compaction_epoch,
                        )
                    {
                        restored_crdt = RoomCrdt::Excalidraw(Box::new(fresh));
                    }
                }
                (
                    meta.doc_id,
                    restored_crdt,
                    doc.content.clone(),
                    disk_sha.clone(),
                    disk_rev.clone(),
                    meta.update_count,
                    true,
                )
            } else {
                let fresh = seed_fresh_crdt(use_excalidraw, path, &doc.content, 1)?;
                (
                    meta.doc_id,
                    fresh,
                    doc.content.clone(),
                    disk_sha.clone(),
                    disk_rev.clone(),
                    0,
                    false,
                )
            }
        } else {
            let fresh = seed_fresh_crdt(use_excalidraw, path, &doc.content, 1)?;
            (
                format!("doc_{}", Uuid::new_v4().simple()),
                fresh,
                doc.content.clone(),
                disk_sha.clone(),
                disk_rev.clone(),
                0,
                false,
            )
        };

        let _ = (
            &mut crdt,
            &mut last_mat_text,
            &mut last_mat_sha,
            &mut last_mat_rev,
        );
        let now = Utc::now();
        let mut recent_revisions = VecDeque::new();
        recent_revisions.push_back((disk_rev.clone(), doc.content));

        let room = Arc::new(CollabRoom {
            inner: RwLock::new(CollabRoomInner {
                doc_id: doc_id.clone(),
                vault_id: vault_id.clone(),
                path: path.clone(),
                crdt,
                last_materialized_text: last_mat_text,
                last_materialized_sha256: last_mat_sha,
                last_materialized_rev: last_mat_rev,
                dirty: false,
                first_dirty_at: None,
                last_mutation_at: None,
                server_seq: update_count,
                update_count,
                started_at: now,
                last_activity_at: now,
                participants: HashMap::new(),
                awareness: HashMap::new(),
                recent_revisions,
                sidecar_persisted,
                flush_scheduled: false,
            }),
            flush_lock: AsyncMutex::new(()),
        });

        let mut rooms = self.rooms.write().unwrap_or_else(|e| e.into_inner());
        if let Some(race_winner) = rooms.get(&(vault_id.clone(), path.clone())).cloned() {
            return Ok(race_winner);
        }
        rooms.insert((vault_id.clone(), path.clone()), Arc::clone(&room));
        self.rooms_by_doc_id
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(doc_id, Arc::clone(&room));
        Ok(room)
    }

    fn schedule_debounced_flush(self: &Arc<Self>, vault_id: VaultId, path: VaultPath) {
        let Some(room) = self.active_room(&vault_id, &path) else {
            return;
        };
        let debounce_ms = self
            .store
            .get_vault(&vault_id)
            .ok()
            .flatten()
            .map_or(self.config.limits.collab_flush_debounce_ms, |v| {
                v.settings.collab.flush_debounce_ms
            });
        {
            let mut guard = room.inner.write().unwrap_or_else(|e| e.into_inner());
            if guard.flush_scheduled {
                return;
            }
            guard.flush_scheduled = true;
        }
        let mgr = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(
                    u64::from(debounce_ms).clamp(150, 10_000),
                ))
                .await;
                let Some(room) = mgr.active_room(&vault_id, &path) else {
                    return;
                };
                let should_flush = {
                    let guard = room.inner.read().unwrap_or_else(|e| e.into_inner());
                    if !guard.dirty {
                        false
                    } else {
                        let since_last = guard
                            .last_mutation_at
                            .map_or(Duration::ZERO, |t| t.elapsed());
                        let since_first =
                            guard.first_dirty_at.map_or(Duration::ZERO, |t| t.elapsed());
                        since_last >= Duration::from_millis(u64::from(debounce_ms))
                            || since_first >= MAX_DIRTY_CEILING
                    }
                };
                if should_flush {
                    let _ = mgr.flush_room(&room, false).await;
                    let still_dirty = {
                        let mut guard = room.inner.write().unwrap_or_else(|e| e.into_inner());
                        if !guard.dirty {
                            guard.flush_scheduled = false;
                            false
                        } else {
                            true
                        }
                    };
                    if !still_dirty {
                        return;
                    }
                } else {
                    let mut guard = room.inner.write().unwrap_or_else(|e| e.into_inner());
                    if !guard.dirty {
                        guard.flush_scheduled = false;
                        return;
                    }
                }
            }
        });
    }

    /// Atomically materializes a room's CRDT state to disk with double-checked SHA-256
    /// external-edit guard!
    async fn flush_room(
        &self,
        room: &Arc<CollabRoom>,
        capture_recovery: bool,
    ) -> ApiResult<CollabFlushResponse> {
        let _flush_guard = room.flush_lock.lock().await;

        let (vault_id, path, last_mat_text, last_mat_sha, dirty) = {
            let guard = room.inner.read().unwrap_or_else(|e| e.into_inner());
            (
                guard.vault_id.clone(),
                guard.path.clone(),
                guard.last_materialized_text.clone(),
                guard.last_materialized_sha256.clone(),
                guard.dirty,
            )
        };

        let (managed, rec) = self.vaults.get(&vault_id)?;

        // Step 1: Double-check current disk bytes for external edits before flushing!
        let abs = safe_existing_file(&managed.root, Path::new(path.as_str()))?;
        let current_disk_bytes = fs::read(&abs)?;
        let current_disk_sha = sha256_hex(&current_disk_bytes);

        if current_disk_sha != last_mat_sha {
            // External edit occurred on disk! Ingest via imara-diff BEFORE materializing!
            if let Ok(new_disk_text) = String::from_utf8(current_disk_bytes.clone())
                && !new_disk_text.as_bytes().contains(&0)
            {
                let ext_update_frame = {
                    let mut guard = room.inner.write().unwrap_or_else(|e| e.into_inner());
                    let maybe_upd = match &mut guard.crdt {
                        RoomCrdt::Text(tc) => tc
                            .ingest_external_text(&last_mat_text, &new_disk_text)
                            .ok()
                            .flatten()
                            .map(|u| TextCrdt::encode_update_bytes(&u)),
                        RoomCrdt::Excalidraw(_) => None,
                    };
                    guard.last_materialized_text = new_disk_text;
                    guard.last_materialized_sha256 = current_disk_sha.clone();
                    guard.last_materialized_rev =
                        Revision::new(format!("sha256:{current_disk_sha}"));
                    maybe_upd.map(|raw| {
                        guard.server_seq += 1;
                        guard.update_count += 1;
                        guard.dirty = true;
                        let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
                        let frame = CollabWireFrame::server_doc_update(
                            guard.doc_id.clone(),
                            guard.server_seq,
                            EXTERNAL_ACTOR_ID,
                            CollabEditOrigin::ExternalFs,
                            None,
                            None,
                            b64,
                        );
                        guard.broadcast_except(None, &frame);
                        (guard.sidecar_meta(), guard.server_seq, raw)
                    })
                };
                if let Some((meta, seq, raw)) = ext_update_frame
                    && let Ok(sidecar) = self.sidecar_for(&vault_id)
                {
                    let _ = sidecar.append_update(&meta, seq, &raw);
                }
            }
        }

        // Step 2: Materialize converged UTF-8 bytes to disk atomically.
        let (materialized, current_sha) = {
            let guard = room.inner.read().unwrap_or_else(|e| e.into_inner());
            let text = guard.crdt.materialize_text()?;
            let sha = sha256_hex(text.as_bytes());
            (text, sha)
        };

        let mut actually_flushed = false;
        let final_rev: Revision;
        if dirty || current_sha != current_disk_sha {
            let (rev, sha, _mod_at, _created) =
                managed.atomic_write_note_raw(&path, &materialized, Some(&current_disk_bytes))?;
            final_rev = rev.clone();
            actually_flushed = true;

            let (doc_id, server_seq, meta, snap) = {
                let mut guard = room.inner.write().unwrap_or_else(|e| e.into_inner());
                guard.last_materialized_text = materialized.clone();
                guard.last_materialized_sha256 = sha.clone();
                guard.last_materialized_rev = rev.clone();
                guard.dirty = false;
                guard.first_dirty_at = None;
                guard.record_revision(rev.clone(), materialized.clone());
                let ack = CollabWireFrame::DocAck {
                    doc_id: guard.doc_id.clone(),
                    client_seq: 0,
                    server_seq: guard.server_seq,
                    materialized_revision: Some(rev.clone()),
                };
                guard.broadcast_except(None, &ack);
                (
                    guard.doc_id.clone(),
                    guard.server_seq,
                    guard.sidecar_meta(),
                    guard.crdt.encode_full_snapshot_bytes(),
                )
            };
            let _ = (doc_id, server_seq);
            if let Ok(sidecar) = self.sidecar_for(&vault_id) {
                let _ = sidecar.save_meta_and_snapshot(&meta, &snap);
            }

            let meta_info = rustidian_core::metadata::analyze(&materialized);
            let ts = crate::vault_engine::file_timestamps(&abs);
            self.events.publish(
                &vault_id,
                managed.revision(),
                ServerEvent::NoteUpserted {
                    path: path.clone(),
                    revision: rev,
                    timestamps: ts,
                    aliases: meta_info.aliases,
                    tags: meta_info.tags,
                },
                None,
            );
        } else {
            final_rev = Revision::new(format!("sha256:{current_sha}"));
        }

        let recovery_version_id = if capture_recovery {
            self.vaults
                .recovery_capture(&managed, &rec, &path, &materialized, true)
                .ok()
                .and_then(|(_, vid)| vid)
        } else if actually_flushed {
            self.vaults
                .recovery_capture(&managed, &rec, &path, &materialized, false)
                .ok()
                .and_then(|(_, vid)| vid)
        } else {
            None
        };

        Ok(CollabFlushResponse {
            path,
            revision: final_rev,
            sha256: current_sha,
            bytes: materialized.len() as u64,
            flushed: actually_flushed,
            recovery_version_id,
        })
    }

    /// Triggered by the `notify` watcher when an external process modifies a note on disk.
    pub async fn on_external_fs_change(self: Arc<Self>, vault_id: VaultId, path: VaultPath) {
        let Some(room) = self.active_room(&vault_id, &path) else {
            return;
        };
        let Ok((managed, _)) = self.vaults.get(&vault_id) else {
            return;
        };
        let Ok(doc) = managed.read_note_disk(&path) else {
            return;
        };
        let disk_sha = sha256_hex(doc.content.as_bytes());
        let needs_converged_flush = {
            let mut guard = room.inner.write().unwrap_or_else(|e| e.into_inner());
            if disk_sha == guard.last_materialized_sha256 {
                return;
            }
            let prev_text = guard.last_materialized_text.clone();
            let raw_update = match &mut guard.crdt {
                RoomCrdt::Text(tc) => match tc.ingest_external_text(&prev_text, &doc.content) {
                    Ok(Some(upd)) if !upd.is_empty() => Some(TextCrdt::encode_update_bytes(&upd)),
                    _ => None,
                },
                RoomCrdt::Excalidraw(_) => None,
            };
            guard.last_materialized_text = doc.content.clone();
            guard.last_materialized_sha256 = disk_sha.clone();
            let mat_rev = Revision::new(format!("sha256:{disk_sha}"));
            guard.last_materialized_rev = mat_rev.clone();
            guard.record_revision(mat_rev, doc.content.clone());

            if let Some(raw) = raw_update {
                guard.server_seq += 1;
                guard.update_count += 1;
                guard.last_activity_at = Utc::now();
                let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
                let frame = CollabWireFrame::server_doc_update(
                    guard.doc_id.clone(),
                    guard.server_seq,
                    EXTERNAL_ACTOR_ID,
                    CollabEditOrigin::ExternalFs,
                    None,
                    None,
                    b64,
                );
                guard.broadcast_except(None, &frame);
                let live = guard.crdt.materialize_text().unwrap_or_default();
                let diverged_from_disk = live != doc.content;
                if diverged_from_disk {
                    guard.dirty = true;
                    if guard.first_dirty_at.is_none() {
                        guard.first_dirty_at = Some(Instant::now());
                    }
                    guard.last_mutation_at = Some(Instant::now());
                }
                if let Ok(sidecar) = self.sidecar_for(&vault_id) {
                    let meta = guard.sidecar_meta();
                    let _ = sidecar.append_update(&meta, guard.server_seq, &raw);
                }
                diverged_from_disk
            } else {
                false
            }
        };

        if needs_converged_flush {
            let _ = self.flush_room(&room, false).await;
        }
    }

    /// Flushes ALL dirty active `CollabRoom`s atomically (called on graceful shutdown).
    pub async fn flush_all(&self) {
        let all: Vec<Arc<CollabRoom>> = self
            .rooms
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        for room in all {
            let _ = self.flush_room(&room, false).await;
        }
    }

    // =========================================================================
    // Live HTTP Interop (`PATCH`, `PUT`, `:properties`, `rename`, `trash`)
    // =========================================================================

    /// Handles `PATCH /v1/vaults/{vault_id}/notes/{path}` (`patchNote`).
    /// Merges directly into an active `CollabRoom` (`origin = HttpPatch`) or performs atomic
    /// 3-way/byte-range patch on disk when cold!
    pub async fn patch_note(
        self: &Arc<Self>,
        vault_id: &VaultId,
        path: &VaultPath,
        req: NotePatchRequest,
        actor_user_id: &UserId,
    ) -> ApiResult<NotePatchResponse> {
        let (managed, _) = self.vaults.get(vault_id)?;
        if req.edits.is_some() && req.three_way_text.is_some() {
            return Err(ApiError::invalid_request(
                "Provide either 'edits' or 'three_way_text', not both.",
            ));
        }
        if req.edits.is_none() && req.three_way_text.is_none() {
            return Err(ApiError::invalid_request(
                "Provide either 'edits' or 'three_way_text'.",
            ));
        }

        if let Some(room) = self.active_room(vault_id, path) {
            let (raw_update, applied_edits, merged_text, _rev, _sha) = {
                let mut guard = room.inner.write().unwrap_or_else(|e| e.into_inner());
                let base_text = match guard.text_for_revision(&req.base_revision) {
                    Some(t) => t,
                    None if req.strict => {
                        let cur = guard.crdt.materialize_text()?;
                        let cur_sha = sha256_hex(cur.as_bytes());
                        let problem = ProblemDetails::revision_mismatch(
                            "base_revision is unknown or superseded in active collab session.",
                            Revision::new(format!("sha256:{cur_sha}")),
                            cur_sha,
                            Utc::now(),
                        )
                        .with_collab_session(true, guard.editors_count());
                        return Err(ApiError::new(problem));
                    }
                    None => guard.crdt.materialize_text()?,
                };

                let edits: Vec<(usize, usize, String)> = if let Some(list) = &req.edits {
                    list.iter()
                        .map(|e| (e.start_byte, e.end_byte, e.replacement.clone()))
                        .collect()
                } else {
                    let target = req.three_way_text.as_deref().unwrap_or("");
                    diff_to_byte_edits(&base_text, target)
                };
                let edit_count = edits.len() as u32;

                let raw = match &mut guard.crdt {
                    RoomCrdt::Text(tc) => {
                        let upd = tc.apply_patch_at_base(&base_text, &edits, EXTERNAL_ACTOR_ID)?;
                        TextCrdt::encode_update_bytes(&upd)
                    }
                    RoomCrdt::Excalidraw(_) => {
                        return Err(ApiError::unprocessable(
                            "PATCH text edits are not supported on active Excalidraw CRDT rooms.",
                        ));
                    }
                };
                let live_text = guard.crdt.materialize_text()?;
                if live_text.len() as u64 > self.config.limits.max_note_bytes {
                    return Err(ApiError::payload_too_large(
                        "Patched note exceeds max_note_bytes.",
                    ));
                }
                let sha = sha256_hex(live_text.as_bytes());
                let rev = Revision::new(format!("sha256:{sha}"));

                guard.server_seq += 1;
                guard.update_count += 1;
                guard.dirty = true;
                if guard.first_dirty_at.is_none() {
                    guard.first_dirty_at = Some(Instant::now());
                }
                guard.last_mutation_at = Some(Instant::now());
                guard.last_activity_at = Utc::now();
                guard.record_revision(rev.clone(), live_text.clone());

                let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
                let frame = CollabWireFrame::server_doc_update(
                    guard.doc_id.clone(),
                    guard.server_seq,
                    EXTERNAL_ACTOR_ID,
                    CollabEditOrigin::HttpPatch,
                    Some(actor_user_id.clone()),
                    req.mutation_id.clone(),
                    b64,
                );
                guard.broadcast_except(None, &frame);
                if let Ok(sidecar) = self.sidecar_for(vault_id) {
                    if !guard.sidecar_persisted {
                        let snap = guard.crdt.encode_full_snapshot_bytes();
                        let _ = sidecar.save_meta_and_snapshot(&guard.sidecar_meta(), &snap);
                        guard.sidecar_persisted = true;
                    } else {
                        let _ =
                            sidecar.append_update(&guard.sidecar_meta(), guard.server_seq, &raw);
                    }
                }
                (raw, edit_count, live_text, rev, sha)
            };
            let _ = raw_update;
            // Flush immediately so stateless HTTP callers observe persisted bytes on subsequent GET!
            let flushed = self.flush_room(&room, false).await?;
            return Ok(NotePatchResponse {
                path: path.clone(),
                revision: flushed.revision,
                sha256: flushed.sha256,
                bytes: merged_text.len() as u64,
                modified_at: Utc::now(),
                merged_into_collab: true,
                applied_edits,
            });
        }

        // Cold note path: apply byte-range edits or 3-way merge atomically on disk.
        let doc = managed.read_note_disk(path)?;
        let abs = safe_existing_file(&managed.root, Path::new(path.as_str()))?;
        let meta = fs::symlink_metadata(&abs)?;
        if req.strict && doc.revision != req.base_revision {
            return Err(build_revision_mismatch_error(
                "Note changed since base_revision.",
                doc.content.as_bytes(),
                &meta,
                Some((false, 0)),
            ));
        }

        let (new_text, applied_edits) = if let Some(edits) = req.edits {
            let mut tc = TextCrdt::seed_from_text(&doc.content, 1)?;
            let tuples: Vec<(usize, usize, String)> = edits
                .into_iter()
                .map(|e| (e.start_byte, e.end_byte, e.replacement))
                .collect();
            let count = tuples.len() as u32;
            let _ = tc.apply_patch_at_base(&doc.content, &tuples, EXTERNAL_ACTOR_ID)?;
            (tc.text(), count)
        } else {
            let target = req.three_way_text.unwrap_or_default();
            if target.as_bytes().contains(&0) {
                return Err(ApiError::invalid_request(
                    "Content must not contain NUL bytes.",
                ));
            }
            (target, 1)
        };

        let saved = self.vaults.save_note_disk(
            &managed,
            SaveNoteRequest {
                path: Some(path.clone()),
                content: new_text,
                expected_revision: Some(doc.revision),
                on_conflict: ConflictResolution::Fail,
                mutation_id: req.mutation_id,
                lock_id: req.lock_id,
            },
            Some((false, 0)),
        )?;

        Ok(NotePatchResponse {
            path: saved.path,
            revision: saved.revision,
            sha256: saved.sha256,
            bytes: saved.bytes,
            modified_at: saved.modified_at,
            merged_into_collab: false,
            applied_edits,
        })
    }

    /// Handles `PUT /v1/vaults/{vault_id}/notes/{path}` with live collab room interop:
    /// - Against an active dirty/stale room, returns `412 revision_mismatch` with
    ///   `active_collab_session: true, active_editors_count: N`.
    /// - Against an active clean room with matching revision, diffs into the live room!
    pub async fn put_note_with_collab(
        self: &Arc<Self>,
        vault_id: &VaultId,
        path: &VaultPath,
        req: SaveNoteRequest,
        actor_user_id: &UserId,
    ) -> ApiResult<SaveNoteResult> {
        let (managed, _) = self.vaults.get(vault_id)?;
        if let Some(room) = self.active_room(vault_id, path) {
            let (is_dirty, editors, cur_text, cur_rev, cur_sha) = {
                let guard = room.inner.read().unwrap_or_else(|e| e.into_inner());
                let text = guard.crdt.materialize_text()?;
                let sha = sha256_hex(text.as_bytes());
                let rev = Revision::new(format!("sha256:{sha}"));
                (guard.dirty, guard.editors_count(), text, rev, sha)
            };

            let rev_matches = req
                .expected_revision
                .as_ref()
                .is_none_or(|exp| exp == &cur_rev);
            if (is_dirty || !rev_matches) && req.on_conflict == ConflictResolution::Fail {
                let problem = ProblemDetails::revision_mismatch(
                    "Note has an active collaborative session; use PATCH or :collab/sync.",
                    cur_rev,
                    cur_sha,
                    Utc::now(),
                )
                .with_collab_session(true, editors);
                return Err(ApiError::new(problem));
            }
            if req.on_conflict == ConflictResolution::Copy {
                return self
                    .vaults
                    .save_note_disk(&managed, req, Some((true, editors)));
            }

            // Diff incoming content into active room & flush atomically!
            {
                let mut guard = room.inner.write().unwrap_or_else(|e| e.into_inner());
                let raw = match &mut guard.crdt {
                    RoomCrdt::Text(tc) => {
                        let edits = diff_to_byte_edits(&cur_text, &req.content);
                        let upd = tc.apply_patch_at_base(&cur_text, &edits, EXTERNAL_ACTOR_ID)?;
                        TextCrdt::encode_update_bytes(&upd)
                    }
                    RoomCrdt::Excalidraw(ec) => {
                        let upd = ec.apply_local_scene_json(EXTERNAL_ACTOR_ID, &req.content)?;
                        ExcalidrawCrdt::encode_update_bytes(&upd)
                    }
                };
                guard.server_seq += 1;
                guard.update_count += 1;
                guard.dirty = true;
                guard.last_mutation_at = Some(Instant::now());
                guard.last_activity_at = Utc::now();
                let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
                let frame = CollabWireFrame::server_doc_update(
                    guard.doc_id.clone(),
                    guard.server_seq,
                    EXTERNAL_ACTOR_ID,
                    CollabEditOrigin::HttpPatch,
                    Some(actor_user_id.clone()),
                    req.mutation_id.clone(),
                    b64,
                );
                guard.broadcast_except(None, &frame);
            }
            let flushed = self.flush_room(&room, false).await?;
            return Ok(SaveNoteResult {
                path: path.clone(),
                revision: flushed.revision,
                sha256: flushed.sha256,
                bytes: flushed.bytes,
                modified_at: Utc::now(),
                created: false,
                conflict_copy_of: None,
                snapshot_version_id: flushed.recovery_version_id,
            });
        }

        self.vaults.save_note_disk(&managed, req, Some((false, 0)))
    }

    /// Surgical frontmatter property mutation (`PATCH` / `DELETE ...:properties/{key}`),
    /// routing through the live CRDT (`origin = HttpProperty`) when a room is active!
    pub async fn mutate_note_property(
        self: &Arc<Self>,
        vault_id: &VaultId,
        path: &VaultPath,
        key: &str,
        value: Option<serde_json::Value>,
        expected_revision: Option<&Revision>,
        actor_user_id: &UserId,
    ) -> ApiResult<NotePropertiesDto> {
        let (managed, _) = self.vaults.get(vault_id)?;
        if let Some(room) = self.active_room(vault_id, path) {
            {
                let mut guard = room.inner.write().unwrap_or_else(|e| e.into_inner());
                let old_text = guard.crdt.materialize_text()?;
                let old_sha = sha256_hex(old_text.as_bytes());
                let old_rev = Revision::new(format!("sha256:{old_sha}"));
                if let Some(exp) = expected_revision
                    && exp != &old_rev
                {
                    let problem = ProblemDetails::revision_mismatch(
                        "Note changed before property mutation.",
                        old_rev,
                        old_sha,
                        Utc::now(),
                    )
                    .with_collab_session(true, guard.editors_count());
                    return Err(ApiError::new(problem));
                }
                let mut new_text = old_text.clone();
                match value {
                    Some(v) => metadata::set_property(&mut new_text, key, v)
                        .map_err(|e| ApiError::unprocessable(e.to_string()))?,
                    None => metadata::remove_property(&mut new_text, key)
                        .map_err(|e| ApiError::unprocessable(e.to_string()))?,
                }
                if let RoomCrdt::Text(ref mut tc) = guard.crdt {
                    let edits = diff_to_byte_edits(&old_text, &new_text);
                    let upd = tc.apply_patch_at_base(&old_text, &edits, EXTERNAL_ACTOR_ID)?;
                    let raw = TextCrdt::encode_update_bytes(&upd);
                    guard.server_seq += 1;
                    guard.update_count += 1;
                    guard.dirty = true;
                    guard.last_mutation_at = Some(Instant::now());
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
                    let frame = CollabWireFrame::server_doc_update(
                        guard.doc_id.clone(),
                        guard.server_seq,
                        EXTERNAL_ACTOR_ID,
                        CollabEditOrigin::HttpProperty,
                        Some(actor_user_id.clone()),
                        None,
                        b64,
                    );
                    guard.broadcast_except(None, &frame);
                }
            }
            let _ = self.flush_room(&room, false).await?;
            let (text, rev) = self
                .live_text_and_revision(vault_id, path)
                .ok_or_else(|| ApiError::internal("room vanished"))?;
            return VaultRegistry::extract_properties(path, &text, rev);
        }

        // Cold note path
        let doc = managed.read_note_disk(path)?;
        if let Some(exp) = expected_revision
            && exp != &doc.revision
        {
            let abs = safe_existing_file(&managed.root, Path::new(path.as_str()))?;
            let meta = fs::symlink_metadata(&abs)?;
            return Err(build_revision_mismatch_error(
                "Note changed before property mutation.",
                doc.content.as_bytes(),
                &meta,
                Some((false, 0)),
            ));
        }
        let mut new_text = doc.content;
        match value {
            Some(v) => metadata::set_property(&mut new_text, key, v)
                .map_err(|e| ApiError::unprocessable(e.to_string()))?,
            None => metadata::remove_property(&mut new_text, key)
                .map_err(|e| ApiError::unprocessable(e.to_string()))?,
        }
        let saved = self.vaults.save_note_disk(
            &managed,
            SaveNoteRequest {
                path: Some(path.clone()),
                content: new_text.clone(),
                expected_revision: Some(doc.revision),
                on_conflict: ConflictResolution::Fail,
                mutation_id: None,
                lock_id: None,
            },
            Some((false, 0)),
        )?;
        VaultRegistry::extract_properties(path, &new_text, saved.revision)
    }

    /// Pre-flushes any active room under `path` (exact or folder prefix) before structural ops.
    pub async fn preflush_subtree(&self, vault_id: &VaultId, path: &VaultPath) {
        let prefix = format!("{}/", path.as_str());
        let matching: Vec<Arc<CollabRoom>> = self
            .rooms
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|((vid, p), _)| {
                vid == vault_id && (p == path || p.as_str().starts_with(&prefix))
            })
            .map(|(_, r)| Arc::clone(r))
            .collect();
        for room in matching {
            let _ = self.flush_room(&room, false).await;
        }
    }

    /// Migrates active rooms on rename/move (preserving `doc_id` and emitting `DocRelocated`)
    /// and applies link rewrites to any referencing active rooms (`origin = LinkRewrite`).
    pub async fn post_rename_sync(
        &self,
        vault_id: &VaultId,
        from: &VaultPath,
        to: &VaultPath,
        rewritten_referrers: &[(VaultPath, String, String)],
    ) {
        let from_prefix = format!("{}/", from.as_str());
        let to_relocate: Vec<(VaultPath, VaultPath, Arc<CollabRoom>)> = {
            let mut rooms = self.rooms.write().unwrap_or_else(|e| e.into_inner());
            let mut found = Vec::new();
            let keys: Vec<(VaultId, VaultPath)> = rooms
                .keys()
                .filter(|(vid, p)| {
                    vid == vault_id && (p == from || p.as_str().starts_with(&from_prefix))
                })
                .cloned()
                .collect();
            for key in keys {
                if let Some(room) = rooms.remove(&key) {
                    let old_p = key.1;
                    let new_p = if old_p == *from {
                        to.clone()
                    } else if let Some(rest) = old_p.as_str().strip_prefix(&from_prefix) {
                        to.join(rest).unwrap_or_else(|_| old_p.clone())
                    } else {
                        old_p.clone()
                    };
                    rooms.insert((vault_id.clone(), new_p.clone()), Arc::clone(&room));
                    found.push((old_p, new_p, room));
                }
            }
            found
        };

        for (old_p, new_p, room) in to_relocate {
            self.locks.relocate(vault_id, &old_p, &new_p);
            let (doc_id, meta, frame) = {
                let mut guard = room.inner.write().unwrap_or_else(|e| e.into_inner());
                guard.path = new_p.clone();
                let frame = CollabWireFrame::DocRelocated {
                    doc_id: guard.doc_id.clone(),
                    old_path: old_p.clone(),
                    new_path: new_p.clone(),
                    revision: guard.last_materialized_rev.clone(),
                };
                guard.broadcast_except(None, &frame);
                (guard.doc_id.clone(), guard.sidecar_meta(), frame)
            };
            let _ = frame;
            if let Ok(sidecar) = self.sidecar_for(vault_id) {
                let _ = sidecar.relocate_path(&doc_id, &old_p, &new_p, &meta);
            }
        }

        // Apply link rewrites into any active referencing rooms (`origin = LinkRewrite`).
        for (ref_path, old_text, new_text) in rewritten_referrers {
            if let Some(room) = self.active_room(vault_id, ref_path) {
                let mut guard = room.inner.write().unwrap_or_else(|e| e.into_inner());
                if let RoomCrdt::Text(ref mut tc) = guard.crdt {
                    let edits = diff_to_byte_edits(old_text, new_text);
                    if let Ok(upd) = tc.apply_patch_at_base(old_text, &edits, EXTERNAL_ACTOR_ID)
                        && !upd.is_empty()
                    {
                        let raw = TextCrdt::encode_update_bytes(&upd);
                        guard.server_seq += 1;
                        guard.update_count += 1;
                        guard.last_materialized_text = new_text.clone();
                        let sha = sha256_hex(new_text.as_bytes());
                        guard.last_materialized_sha256 = sha.clone();
                        guard.last_materialized_rev = Revision::new(format!("sha256:{sha}"));
                        let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
                        let frame = CollabWireFrame::server_doc_update(
                            guard.doc_id.clone(),
                            guard.server_seq,
                            EXTERNAL_ACTOR_ID,
                            CollabEditOrigin::LinkRewrite,
                            None,
                            None,
                            b64,
                        );
                        guard.broadcast_except(None, &frame);
                    }
                }
            }
        }
    }

    /// Closes any active rooms under trashed paths, emitting `DocClosed(reason="trashed")` and
    /// `collab.session_ended` SSE events.
    pub async fn close_rooms_for_trash(
        &self,
        vault_id: &VaultId,
        paths: &[VaultPath],
        reason: CollabCloseReason,
    ) {
        let mut closing = Vec::new();
        {
            let mut rooms = self.rooms.write().unwrap_or_else(|e| e.into_inner());
            let mut by_id = self
                .rooms_by_doc_id
                .write()
                .unwrap_or_else(|e| e.into_inner());
            for target in paths {
                let prefix = format!("{}/", target.as_str());
                let keys: Vec<(VaultId, VaultPath)> = rooms
                    .keys()
                    .filter(|(vid, p)| {
                        vid == vault_id && (p == target || p.as_str().starts_with(&prefix))
                    })
                    .cloned()
                    .collect();
                for k in keys {
                    if let Some(room) = rooms.remove(&k) {
                        let doc_id = room
                            .inner
                            .read()
                            .unwrap_or_else(|e| e.into_inner())
                            .doc_id
                            .clone();
                        by_id.remove(&doc_id);
                        closing.push(room);
                    }
                }
            }
        }
        for room in closing {
            let (doc_id, path, final_rev, participants) = {
                let mut guard = room.inner.write().unwrap_or_else(|e| e.into_inner());
                let frame = CollabWireFrame::DocClosed {
                    doc_id: guard.doc_id.clone(),
                    path: guard.path.clone(),
                    reason,
                    final_revision: Some(guard.last_materialized_rev.clone()),
                };
                guard.broadcast_except(None, &frame);
                let parts: Vec<(String, UserId)> = guard
                    .participants
                    .drain()
                    .map(|(sid, p)| (sid, p.summary.user_id))
                    .collect();
                (
                    guard.doc_id.clone(),
                    guard.path.clone(),
                    guard.last_materialized_rev.clone(),
                    parts,
                )
            };
            let _ = final_rev;
            if let Ok(sidecar) = self.sidecar_for(vault_id) {
                let _ = sidecar.remove_path_index(&path);
            }
            for (sid, uid) in participants {
                self.events.publish(
                    vault_id,
                    0,
                    ServerEvent::CollabSessionEnded {
                        doc_id: doc_id.clone(),
                        path: path.clone(),
                        session_id: sid,
                        user_id: uid,
                        active_editors_count: 0,
                        room_closed: true,
                    },
                    None,
                );
            }
        }
    }

    // =========================================================================
    // HTTP Collab Endpoints (`:collab`, `:collab/sync`, `:collab/flush`, `/sessions`)
    // =========================================================================

    pub fn note_status(&self, vault_id: &VaultId, path: &VaultPath) -> ApiResult<NoteCollabStatus> {
        let (managed, _) = self.vaults.get(vault_id)?;
        let active_lock = self.locks.get(vault_id, path);
        if let Some(room) = self.active_room(vault_id, path) {
            let guard = room.inner.read().unwrap_or_else(|e| e.into_inner());
            let live_text = guard.crdt.materialize_text().unwrap_or_default();
            let rev = sha256_revision(live_text.as_bytes());
            return Ok(NoteCollabStatus {
                path: path.clone(),
                active: true,
                doc_id: Some(guard.doc_id.clone()),
                doc_kind: guard.crdt.doc_kind(),
                compaction_epoch: Some(guard.crdt.compaction_epoch()),
                revision: rev,
                editors_count: guard.editors_count(),
                observers_count: guard.observers_count(),
                dirty_unflushed: guard.dirty,
                participants: guard.participant_summaries(),
                active_lock,
            });
        }

        let doc = managed.read_note_disk(path)?;
        let doc_kind = if path.as_str().ends_with(".excalidraw")
            || path.as_str().ends_with(".excalidraw.md")
        {
            CollabDocKind::Excalidraw
        } else {
            CollabDocKind::Markdown
        };
        Ok(NoteCollabStatus {
            path: path.clone(),
            active: false,
            doc_id: None,
            doc_kind,
            compaction_epoch: None,
            revision: doc.revision,
            editors_count: 0,
            observers_count: 0,
            dirty_unflushed: false,
            participants: Vec::new(),
            active_lock,
        })
    }

    pub async fn sync_note_http(
        self: &Arc<Self>,
        vault_id: &VaultId,
        path: &VaultPath,
        req: CollabSyncRequest,
        can_write: bool,
        user_id: &UserId,
    ) -> ApiResult<CollabSyncResponse> {
        let has_writes = !req.updates_b64.is_empty() || req.flush;
        if has_writes && !can_write {
            return Err(ApiError::forbidden(
                "Submitting collaborative updates requires write permission.",
            ));
        }

        let room = self.get_or_open_room(vault_id, path)?;
        let max_bytes = self.config.limits.max_collab_update_bytes as usize;
        let mut applied_any = false;

        if !req.updates_b64.is_empty() {
            let mut guard = room.inner.write().unwrap_or_else(|e| e.into_inner());
            for b64 in &req.updates_b64 {
                let raw = base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|e| {
                        ApiError::invalid_request(format!("invalid base64 update: {e}"))
                    })?;
                if raw.len() > max_bytes {
                    return Err(ApiError::payload_too_large(format!(
                        "Update exceeds max_collab_update_bytes ({max_bytes})"
                    )));
                }
                match &mut guard.crdt {
                    RoomCrdt::Text(tc) => {
                        let upd = TextCrdt::decode_update_bytes(&raw, max_bytes)?;
                        let res = tc.apply_update(&upd)?;
                        if res.changed || res.applied_ops > 0 {
                            applied_any = true;
                        }
                    }
                    RoomCrdt::Excalidraw(ec) => {
                        let upd = ExcalidrawCrdt::decode_update_bytes(&raw, max_bytes)?;
                        let res = ec.apply_update(&upd)?;
                        if res.changed || res.applied_ops > 0 {
                            applied_any = true;
                        }
                    }
                }
                guard.server_seq += 1;
                guard.update_count += 1;
                guard.dirty = true;
                if guard.first_dirty_at.is_none() {
                    guard.first_dirty_at = Some(Instant::now());
                }
                guard.last_mutation_at = Some(Instant::now());
                guard.last_activity_at = Utc::now();
                if let Ok(live) = guard.crdt.materialize_text() {
                    let rev = sha256_revision(live.as_bytes());
                    guard.record_revision(rev, live);
                }

                let frame = CollabWireFrame::server_doc_update(
                    guard.doc_id.clone(),
                    guard.server_seq,
                    EXTERNAL_ACTOR_ID,
                    CollabEditOrigin::Peer,
                    Some(user_id.clone()),
                    req.mutation_id.clone(),
                    b64.clone(),
                );
                guard.broadcast_except(None, &frame);
                if let Ok(sidecar) = self.sidecar_for(vault_id) {
                    if !guard.sidecar_persisted {
                        let snap = guard.crdt.encode_full_snapshot_bytes();
                        let _ = sidecar.save_meta_and_snapshot(&guard.sidecar_meta(), &snap);
                        guard.sidecar_persisted = true;
                    } else {
                        let _ =
                            sidecar.append_update(&guard.sidecar_meta(), guard.server_seq, &raw);
                    }
                }
            }
        }

        if req.flush {
            let _ = self.flush_room(&room, false).await?;
        } else if applied_any {
            self.schedule_debounced_flush(vault_id.clone(), path.clone());
        }

        let guard = room.inner.read().unwrap_or_else(|e| e.into_inner());
        let (diff_bytes, reset_required) = guard
            .crdt
            .encode_diff_for_client(Some(req.state_vector_b64.as_str()), req.compaction_epoch);
        let missing_update_b64 = base64::engine::general_purpose::STANDARD.encode(diff_bytes);
        let live_text = guard.crdt.materialize_text().unwrap_or_default();
        let rev = sha256_revision(live_text.as_bytes());
        Ok(CollabSyncResponse {
            doc_id: guard.doc_id.clone(),
            path: path.clone(),
            compaction_epoch: guard.crdt.compaction_epoch(),
            state_vector_b64: guard.crdt.encode_state_vector_b64(),
            missing_update_b64,
            reset_required,
            acked_client_seq: req.client_seq,
            revision: rev,
            active_editors_count: guard.editors_count(),
        })
    }

    pub async fn flush_note(
        &self,
        vault_id: &VaultId,
        path: &VaultPath,
        capture_recovery: bool,
    ) -> ApiResult<CollabFlushResponse> {
        if let Some(room) = self.active_room(vault_id, path) {
            return self.flush_room(&room, capture_recovery).await;
        }
        let (managed, rec) = self.vaults.get(vault_id)?;
        let doc = managed.read_note_disk(path)?;
        let sha = sha256_hex(doc.content.as_bytes());
        let recovery_version_id = if capture_recovery {
            self.vaults
                .recovery_capture(&managed, &rec, path, &doc.content, true)
                .ok()
                .and_then(|(_, vid)| vid)
        } else {
            None
        };
        Ok(CollabFlushResponse {
            path: path.clone(),
            revision: doc.revision,
            sha256: sha,
            bytes: doc.content.len() as u64,
            flushed: false,
            recovery_version_id,
        })
    }

    pub fn list_vault_sessions(&self, vault_id: &VaultId) -> Vec<CollabRoomSessionDto> {
        let rooms = self.rooms.read().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for ((vid, _), room) in rooms.iter() {
            if vid != vault_id {
                continue;
            }
            let guard = room.inner.read().unwrap_or_else(|e| e.into_inner());
            if guard.participants.is_empty() {
                continue;
            }
            out.push(CollabRoomSessionDto {
                doc_id: guard.doc_id.clone(),
                path: guard.path.clone(),
                doc_kind: guard.crdt.doc_kind(),
                compaction_epoch: guard.crdt.compaction_epoch(),
                revision: guard.last_materialized_rev.clone(),
                editors_count: guard.editors_count(),
                observers_count: guard.observers_count(),
                dirty_unflushed: guard.dirty,
                participants: guard.participant_summaries(),
                started_at: guard.started_at,
                last_activity_at: Some(guard.last_activity_at),
            });
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out
    }

    pub fn admin_list_sessions(
        &self,
        vault_id: Option<&VaultId>,
        user_id: Option<&UserId>,
        offset: usize,
        limit: usize,
    ) -> (Vec<AdminCollabSessionDto>, Option<String>) {
        let sessions = self.ws_sessions.read().unwrap_or_else(|e| e.into_inner());
        let mut all: Vec<AdminCollabSessionDto> = sessions
            .values()
            .filter(|s| vault_id.is_none_or(|v| &s.vault_id == v))
            .filter(|s| user_id.is_none_or(|u| &s.user_id == u))
            .map(|s| AdminCollabSessionDto {
                session_id: s.session_id.clone(),
                vault_id: s.vault_id.clone(),
                user_id: s.user_id.clone(),
                display_name: s.display_name.clone(),
                client_kind: s.client_kind,
                effective_permission: s.effective_permission,
                open_paths: s.open_docs.values().map(|(p, _)| p.clone()).collect(),
                connected_at: s.connected_at,
                last_activity_at: s.last_activity_at,
                ip_address: s.ip_address.clone(),
                user_agent: s.user_agent.clone(),
            })
            .collect();
        all.sort_by_key(|b| std::cmp::Reverse(b.connected_at));
        let remaining: Vec<_> = all.into_iter().skip(offset).collect();
        let next_cursor = if remaining.len() > limit {
            Some((offset + limit).to_string())
        } else {
            None
        };
        (remaining.into_iter().take(limit).collect(), next_cursor)
    }

    pub async fn admin_disconnect_session(
        &self,
        admin_ctx: &AuthContext,
        session_id: &str,
    ) -> ApiResult<()> {
        let (vault_id, paths) = {
            let sessions = self.ws_sessions.read().unwrap_or_else(|e| e.into_inner());
            let Some(sess) = sessions.get(session_id) else {
                return Err(ApiError::not_found(format!(
                    "Collab session '{session_id}' not found."
                )));
            };
            (
                sess.vault_id.clone(),
                sess.open_docs
                    .values()
                    .map(|(p, _)| p.clone())
                    .collect::<Vec<_>>(),
            )
        };

        // Flush any dirty rooms touched by this session first.
        for p in &paths {
            if let Some(room) = self.active_room(&vault_id, p) {
                let _ = self.flush_room(&room, false).await;
            }
        }

        // Notify live WS loop immediately via revocation broadcast!
        self.auth
            .broadcast_revocation(AuthRevocationEvent::AdminDisconnectCollabSession {
                collab_session_id: session_id.to_owned(),
            });

        let mut details = BTreeMap::new();
        details.insert(
            "session_id".into(),
            serde_json::Value::String(session_id.to_owned()),
        );
        self.auth.record_audit(
            Some(admin_ctx),
            "admin.collab.disconnect",
            AuditOutcome::Success,
            Some(vault_id),
            Some(session_id.to_owned()),
            details,
        );
        Ok(())
    }

    // =========================================================================
    // Multiplexed WebSocket Session Handler (`rustidian.collab.v1`)
    // =========================================================================

    pub async fn handle_ws_connection(
        self: Arc<Self>,
        socket: WebSocket,
        vault_id: VaultId,
        ctx: AuthContext,
        mut effective_permission: VaultPermission,
        mut shutdown_rx: tokio::sync::broadcast::Receiver<()>,
    ) {
        let session_id = format!("cs_{}", &Uuid::new_v4().simple().to_string()[..16]);
        let actor_id = self.next_actor_id();
        let color_slot = deterministic_color_slot(ctx.user_id.as_str());
        let (mut ws_sink, mut ws_stream) = socket.split();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<CollabWireFrame>();
        let mut rev_rx = self.auth.subscribe_revocations();

        let flush_debounce_ms = self
            .store
            .get_vault(&vault_id)
            .ok()
            .flatten()
            .map_or(self.config.limits.collab_flush_debounce_ms, |v| {
                v.settings.collab.flush_debounce_ms
            });

        // Register WS session metadata.
        {
            let now = Utc::now();
            self.ws_sessions
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .insert(
                    session_id.clone(),
                    ActiveWsSession {
                        session_id: session_id.clone(),
                        vault_id: vault_id.clone(),
                        user_id: ctx.user_id.clone(),
                        display_name: ctx.display_name.clone(),
                        client_kind: CollabClientKind::Desktop,
                        effective_permission,
                        open_docs: HashMap::new(),
                        connected_at: now,
                        last_activity_at: now,
                        ip_address: ctx.ip_address.clone(),
                        user_agent: ctx.user_agent.clone(),
                    },
                );
        }

        let mut client_kind = CollabClientKind::Desktop;
        let mut subscribed_docs: HashMap<String, (VaultPath, CollabMode)> = HashMap::new();
        let mut readonly_violations = 0u32;
        let mut ping_interval = tokio::time::interval(Duration::from_secs(25));
        ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut close_code: Option<(u16, String)> = None;

        loop {
            tokio::select! {
                _ = shutdown_rx.recv() => {
                    self.flush_session_docs(&vault_id, &subscribed_docs).await;
                    close_code = Some((1001, "server shutting down".into()));
                    break;
                }
                _ = ping_interval.tick() => {
                    let ping = CollabWireFrame::Ping {
                        ts_ms: Utc::now().timestamp_millis(),
                    };
                    let _ = out_tx.send(ping);
                }
                maybe_out = out_rx.recv() => {
                    let Some(frame) = maybe_out else { break; };
                    if let Ok(json) = serde_json::to_string(&frame)
                        && ws_sink.send(Message::Text(json.into())).await.is_err()
                    {
                        break;
                    }
                }
                rev_res = rev_rx.recv() => {
                    let Ok(ev) = rev_res else { continue; };
                    match ev {
                        AuthRevocationEvent::AdminDisconnectCollabSession { collab_session_id }
                            if collab_session_id == session_id =>
                        {
                            self.flush_session_docs(&vault_id, &subscribed_docs).await;
                            let frame = CollabWireFrame::PermissionRevoked {
                                reason: PermissionRevokedReason::AdminDisconnected,
                                detail: "Session disconnected by server administrator.".into(),
                            };
                            if let Ok(json) = serde_json::to_string(&frame) {
                                let _ = ws_sink.send(Message::Text(json.into())).await;
                            }
                            close_code = Some((4003, "admin_disconnected".into()));
                            break;
                        }
                        AuthRevocationEvent::UserRevoked { user_id, reason, detail }
                            if user_id == ctx.user_id =>
                        {
                            self.flush_session_docs(&vault_id, &subscribed_docs).await;
                            let frame = CollabWireFrame::PermissionRevoked { reason, detail: detail.clone() };
                            if let Ok(json) = serde_json::to_string(&frame) {
                                let _ = ws_sink.send(Message::Text(json.into())).await;
                            }
                            close_code = Some((4003, detail));
                            break;
                        }
                        AuthRevocationEvent::SessionRevoked { session_id: rev_sid, reason, detail }
                            if ctx.session_id.as_deref() == Some(rev_sid.as_str()) =>
                        {
                            self.flush_session_docs(&vault_id, &subscribed_docs).await;
                            let frame = CollabWireFrame::PermissionRevoked { reason, detail: detail.clone() };
                            if let Ok(json) = serde_json::to_string(&frame) {
                                let _ = ws_sink.send(Message::Text(json.into())).await;
                            }
                            close_code = Some((4001, detail));
                            break;
                        }
                        AuthRevocationEvent::PatRevoked { pat_id, reason, detail }
                            if ctx.pat_id.as_deref() == Some(pat_id.as_str()) =>
                        {
                            self.flush_session_docs(&vault_id, &subscribed_docs).await;
                            let frame = CollabWireFrame::PermissionRevoked { reason, detail: detail.clone() };
                            if let Ok(json) = serde_json::to_string(&frame) {
                                let _ = ws_sink.send(Message::Text(json.into())).await;
                            }
                            close_code = Some((4001, detail));
                            break;
                        }
                        AuthRevocationEvent::OAuthClientRevoked { client_id, user_id, reason, detail }
                            if ctx.client_id.as_deref() == Some(client_id.as_str())
                                && user_id.as_ref().is_none_or(|u| u == &ctx.user_id) =>
                        {
                            self.flush_session_docs(&vault_id, &subscribed_docs).await;
                            let frame = CollabWireFrame::PermissionRevoked { reason, detail: detail.clone() };
                            if let Ok(json) = serde_json::to_string(&frame) {
                                let _ = ws_sink.send(Message::Text(json.into())).await;
                            }
                            close_code = Some((4001, detail));
                            break;
                        }
                        AuthRevocationEvent::VaultGrantChanged { user_id, vault_id: ev_vid, new_permission }
                            if user_id == ctx.user_id && ev_vid == vault_id =>
                        {
                            effective_permission = new_permission;
                            if new_permission == VaultPermission::None {
                                self.flush_session_docs(&vault_id, &subscribed_docs).await;
                                let frame = CollabWireFrame::PermissionRevoked {
                                    reason: PermissionRevokedReason::GrantRemoved,
                                    detail: "Vault access grant was removed.".into(),
                                };
                                if let Ok(json) = serde_json::to_string(&frame) {
                                    let _ = ws_sink.send(Message::Text(json.into())).await;
                                }
                                close_code = Some((4003, "grant_removed".into()));
                                break;
                            } else if !new_permission.can_write() {
                                // Downgrade all write subscriptions to read-only immediately!
                                let mut doc_modes = Vec::new();
                                for (doc_id, (_, mode)) in subscribed_docs.iter_mut() {
                                    if *mode == CollabMode::Write {
                                        *mode = CollabMode::Read;
                                        if let Some(room) = self.active_room_by_id(doc_id) {
                                            let mut g = room.inner.write().unwrap_or_else(|e| e.into_inner());
                                            if let Some(part) = g.participants.get_mut(&session_id) {
                                                part.summary.mode = CollabMode::Read;
                                            }
                                        }
                                        doc_modes.push(DocModeChange {
                                            doc_id: doc_id.clone(),
                                            mode: CollabMode::Read,
                                        });
                                    }
                                }
                                let frame = CollabWireFrame::PermissionChanged {
                                    vault_id: vault_id.clone(),
                                    effective_permission: new_permission,
                                    doc_modes,
                                };
                                let _ = out_tx.send(frame);
                            }
                        }
                        _ => {}
                    }
                }
                maybe_in = ws_stream.next() => {
                    let Some(Ok(msg)) = maybe_in else { break; };
                    let raw_text = match msg {
                        Message::Text(t) => t.to_string(),
                        Message::Ping(p) => {
                            let _ = ws_sink.send(Message::Pong(p)).await;
                            continue;
                        }
                        Message::Close(_) => break,
                        _ => continue,
                    };
                    if raw_text.len() > (self.config.limits.max_collab_update_bytes as usize + 65_536) {
                        close_code = Some((1009, "frame exceeds hard cap".into()));
                        break;
                    }
                    let Ok(frame) = serde_json::from_str::<CollabWireFrame>(&raw_text) else {
                        let _ = out_tx.send(CollabWireFrame::Error {
                            doc_id: None,
                            client_seq: None,
                            problem: Box::new(ProblemDetails::invalid_request("Malformed collab wire frame.")),
                        });
                        continue;
                    };

                    if let Some(sess) = self.ws_sessions.write().unwrap_or_else(|e| e.into_inner()).get_mut(&session_id) {
                        sess.last_activity_at = Utc::now();
                    }

                    match frame {
                        CollabWireFrame::Hello { client_kind: ck, .. } => {
                            client_kind = ck;
                            if let Some(sess) = self.ws_sessions.write().unwrap_or_else(|e| e.into_inner()).get_mut(&session_id) {
                                sess.client_kind = ck;
                            }
                            let welcome = CollabWireFrame::Welcome {
                                session_id: session_id.clone(),
                                actor_id,
                                user_id: ctx.user_id.clone(),
                                display_name: ctx.display_name.clone(),
                                effective_permission,
                                granted_scopes: ctx.scopes.clone(),
                                limits: CollabSessionLimits {
                                    max_collab_update_bytes: self.config.limits.max_collab_update_bytes,
                                    flush_debounce_ms,
                                    awareness_ttl_ms: 30_000,
                                },
                                extensions: Vec::new(),
                            };
                            let _ = out_tx.send(welcome);
                        }
                        CollabWireFrame::Ping { ts_ms } => {
                            let _ = out_tx.send(CollabWireFrame::Pong {
                                ts_ms,
                                server_ts_ms: Utc::now().timestamp_millis(),
                            });
                        }
                        CollabWireFrame::SubscribeDoc {
                            path,
                            mode,
                            state_vector,
                            compaction_epoch,
                            ..
                        } => {
                            let can_write = effective_permission.can_write()
                                && ctx.role != rustidian_protocol::ServerRole::Viewer
                                && (self.auth.auth_mode() == rustidian_protocol::AuthMode::None
                                    || ctx.has_scope(OAuthScope::NotesWrite));
                            let effective_mode = if mode == CollabMode::Write && can_write {
                                CollabMode::Write
                            } else {
                                CollabMode::Read
                            };

                            let room = match self.get_or_open_room(&vault_id, &path) {
                                Ok(r) => r,
                                Err(err) => {
                                    let _ = out_tx.send(CollabWireFrame::Error {
                                        doc_id: None,
                                        client_seq: None,
                                        problem: err.problem,
                                    });
                                    continue;
                                }
                            };

                            let max_editors = self
                                .store
                                .get_vault(&vault_id)
                                .ok()
                                .flatten()
                                .map_or(self.config.limits.max_collab_editors_per_note, |v| {
                                    v.settings
                                        .collab
                                        .max_editors_per_note
                                        .min(self.config.limits.max_collab_editors_per_note)
                                });

                            let subscribe_result = {
                                let mut guard = room.inner.write().unwrap_or_else(|e| e.into_inner());
                                if effective_mode == CollabMode::Write
                                    && !guard.participants.contains_key(&session_id)
                                    && guard.editors_count() >= max_editors
                                {
                                    Err(ProblemDetails::collab_limit_reached(format!(
                                        "Maximum concurrent editors ({max_editors}) reached for '{path}'."
                                    )))
                                } else {
                                    let summary = ParticipantSummary {
                                        session_id: session_id.clone(),
                                        user_id: ctx.user_id.clone(),
                                        display_name: ctx.display_name.clone(),
                                        client_kind,
                                        mode: effective_mode,
                                        color_slot,
                                        activity_label: None,
                                        joined_at: Utc::now(),
                                    };
                                    guard.participants.insert(
                                        session_id.clone(),
                                        RoomParticipant {
                                            summary,
                                            tx: out_tx.clone(),
                                        },
                                    );
                                    guard.last_activity_at = Utc::now();

                                    let (diff_bytes, reset_required) = guard
                                        .crdt
                                        .encode_diff_for_client(state_vector.as_deref(), compaction_epoch);
                                    let diff_b64 = base64::engine::general_purpose::STANDARD.encode(diff_bytes);
                                    let live_text = guard.crdt.materialize_text().unwrap_or_default();
                                    let rev = sha256_revision(live_text.as_bytes());
                                    let step1 = CollabWireFrame::DocSyncStep1 {
                                        doc_id: guard.doc_id.clone(),
                                        path: guard.path.clone(),
                                        doc_kind: guard.crdt.doc_kind(),
                                        compaction_epoch: guard.crdt.compaction_epoch(),
                                        state_vector: guard.crdt.encode_state_vector_b64(),
                                        revision: rev.clone(),
                                        effective_mode,
                                        participants: guard.participant_summaries(),
                                    };
                                    let step2 = CollabWireFrame::DocSyncStep2 {
                                        doc_id: guard.doc_id.clone(),
                                        update: diff_b64,
                                        reset_required,
                                        revision: rev,
                                    };
                                    let awareness_states: Vec<AwarenessPeerState> =
                                        guard.awareness.values().cloned().collect();
                                    Ok((
                                        guard.doc_id.clone(),
                                        guard.crdt.doc_kind(),
                                        guard.editors_count(),
                                        step1,
                                        step2,
                                        awareness_states,
                                    ))
                                }
                            };

                            match subscribe_result {
                                Ok((doc_id, doc_kind, editors_count, step1, step2, awareness_states)) => {
                                    subscribed_docs.insert(doc_id.clone(), (path.clone(), effective_mode));
                                    if let Some(sess) = self.ws_sessions.write().unwrap_or_else(|e| e.into_inner()).get_mut(&session_id) {
                                        sess.open_docs.insert(doc_id.clone(), (path.clone(), effective_mode));
                                    }
                                    let _ = out_tx.send(step1);
                                    let _ = out_tx.send(step2);
                                    if !awareness_states.is_empty() {
                                        let _ = out_tx.send(CollabWireFrame::AwarenessState {
                                            doc_id: doc_id.clone(),
                                            states: awareness_states,
                                            removed_session_ids: Vec::new(),
                                        });
                                    }
                                    self.events.publish(
                                        &vault_id,
                                        0,
                                        ServerEvent::CollabSessionStarted {
                                            doc_id,
                                            path: path.clone(),
                                            doc_kind,
                                            session_id: session_id.clone(),
                                            user_id: ctx.user_id.clone(),
                                            display_name: ctx.display_name.clone(),
                                            client_kind,
                                            mode: effective_mode,
                                            active_editors_count: editors_count,
                                        },
                                        None,
                                    );
                                    let now = Utc::now();
                                    self.presence.upsert_ws_entry(
                                        &vault_id,
                                        PresenceEntry {
                                            session_id: session_id.clone(),
                                            user_id: ctx.user_id.clone(),
                                            display_name: ctx.display_name.clone(),
                                            client_kind,
                                            color_slot,
                                            path: Some(path),
                                            mode: Some(if effective_mode == CollabMode::Write {
                                                "live".into()
                                            } else {
                                                "reading".into()
                                            }),
                                            activity_label: None,
                                            section: None,
                                            updated_at: now,
                                            expires_at: now + ChronoDuration::seconds(30),
                                        },
                                    );
                                }
                                Err(problem) => {
                                    let _ = out_tx.send(CollabWireFrame::Error {
                                        doc_id: None,
                                        client_seq: None,
                                        problem: Box::new(problem),
                                    });
                                }
                            }
                        }
                        CollabWireFrame::UnsubscribeDoc { doc_id } => {
                            if let Some((path, _)) = subscribed_docs.remove(&doc_id) {
                                if let Some(sess) = self.ws_sessions.write().unwrap_or_else(|e| e.into_inner()).get_mut(&session_id) {
                                    sess.open_docs.remove(&doc_id);
                                }
                                self.leave_room(&vault_id, &doc_id, &path, &session_id, &ctx.user_id)
                                    .await;
                            }
                        }
                        CollabWireFrame::DocUpdate {
                            doc_id,
                            update,
                            client_seq,
                            mutation_id,
                            ..
                        } => {
                            let Some((path, mode)) = subscribed_docs.get(&doc_id).cloned() else {
                                let _ = out_tx.send(CollabWireFrame::Error {
                                    doc_id: Some(doc_id),
                                    client_seq,
                                    problem: Box::new(ProblemDetails::not_found("Not subscribed to document.")),
                                });
                                continue;
                            };
                            if mode != CollabMode::Write {
                                readonly_violations += 1;
                                let _ = out_tx.send(CollabWireFrame::Error {
                                    doc_id: Some(doc_id),
                                    client_seq,
                                    problem: Box::new(ProblemDetails::forbidden(
                                        "Read-only collaborative sessions cannot submit updates.",
                                    )),
                                });
                                if readonly_violations >= MAX_READONLY_VIOLATIONS {
                                    close_code = Some((4003, "repeated read-only write violation".into()));
                                    break;
                                }
                                continue;
                            }
                            let max_bytes = self.config.limits.max_collab_update_bytes as usize;
                            let raw = match base64::engine::general_purpose::STANDARD.decode(&update) {
                                Ok(r) if r.len() <= max_bytes => r,
                                Ok(_) => {
                                    let _ = out_tx.send(CollabWireFrame::Error {
                                        doc_id: Some(doc_id),
                                        client_seq,
                                        problem: Box::new(ProblemDetails::payload_too_large(format!(
                                            "Update exceeds max_collab_update_bytes ({max_bytes})"
                                        ))),
                                    });
                                    continue;
                                }
                                Err(_) => {
                                    let _ = out_tx.send(CollabWireFrame::Error {
                                        doc_id: Some(doc_id),
                                        client_seq,
                                        problem: Box::new(ProblemDetails::invalid_request("Invalid base64 update.")),
                                    });
                                    continue;
                                }
                            };

                            let Some(room) = self.active_room_by_id(&doc_id) else {
                                continue;
                            };
                            let apply_res = {
                                let mut guard = room.inner.write().unwrap_or_else(|e| e.into_inner());
                                let res = match &mut guard.crdt {
                                    RoomCrdt::Text(tc) => TextCrdt::decode_update_bytes(&raw, max_bytes)
                                        .and_then(|u| tc.apply_update(&u)),
                                    RoomCrdt::Excalidraw(ec) => {
                                        ExcalidrawCrdt::decode_update_bytes(&raw, max_bytes)
                                            .and_then(|u| ec.apply_update(&u))
                                    }
                                };
                                match res {
                                    Ok(_) => {
                                        guard.server_seq += 1;
                                        guard.update_count += 1;
                                        guard.dirty = true;
                                        if guard.first_dirty_at.is_none() {
                                            guard.first_dirty_at = Some(Instant::now());
                                        }
                                        guard.last_mutation_at = Some(Instant::now());
                                        guard.last_activity_at = Utc::now();
                                        if let Ok(live) = guard.crdt.materialize_text() {
                                            let rev = sha256_revision(live.as_bytes());
                                            guard.record_revision(rev, live);
                                        }

                                        let bcast = CollabWireFrame::server_doc_update(
                                            guard.doc_id.clone(),
                                            guard.server_seq,
                                            actor_id,
                                            CollabEditOrigin::Peer,
                                            Some(ctx.user_id.clone()),
                                            mutation_id,
                                            update,
                                        );
                                        guard.broadcast_except(Some(&session_id), &bcast);
                                        if let Ok(sidecar) = self.sidecar_for(&vault_id) {
                                            if !guard.sidecar_persisted {
                                                let snap = guard.crdt.encode_full_snapshot_bytes();
                                                let _ = sidecar.save_meta_and_snapshot(&guard.sidecar_meta(), &snap);
                                                guard.sidecar_persisted = true;
                                            } else {
                                                let _ = sidecar.append_update(&guard.sidecar_meta(), guard.server_seq, &raw);
                                            }
                                        }
                                        Ok(guard.server_seq)
                                    }
                                    Err(e) => Err(ApiError::from(e).problem),
                                }
                            };

                            match apply_res {
                                Ok(server_seq) => {
                                    let _ = out_tx.send(CollabWireFrame::DocAck {
                                        doc_id,
                                        client_seq: client_seq.unwrap_or(0),
                                        server_seq,
                                        materialized_revision: None,
                                    });
                                    self.schedule_debounced_flush(vault_id.clone(), path);
                                }
                                Err(problem) => {
                                    let _ = out_tx.send(CollabWireFrame::Error {
                                        doc_id: Some(doc_id),
                                        client_seq,
                                        problem,
                                    });
                                }
                            }
                        }
                        CollabWireFrame::AwarenessUpdate {
                            doc_id,
                            cursor,
                            mode,
                            active_table_cell,
                            drawing_pointer,
                            editing_section,
                        } => {
                            let Some(room) = self.active_room_by_id(&doc_id) else {
                                continue;
                            };
                            let now = Utc::now();
                            let peer_state = {
                                let mut guard = room.inner.write().unwrap_or_else(|e| e.into_inner());
                                let st = AwarenessPeerState {
                                    session_id: session_id.clone(),
                                    user_id: ctx.user_id.clone(),
                                    display_name: ctx.display_name.clone(),
                                    client_kind,
                                    color_slot,
                                    path: Some(guard.path.clone()),
                                    mode,
                                    selection: cursor,
                                    active_table_cell,
                                    drawing_pointer,
                                    activity_label: editing_section,
                                    updated_at: now,
                                    expires_at: now + ChronoDuration::seconds(30),
                                };
                                guard.awareness.insert(session_id.clone(), st.clone());
                                let bcast = CollabWireFrame::AwarenessState {
                                    doc_id: doc_id.clone(),
                                    states: vec![st.clone()],
                                    removed_session_ids: Vec::new(),
                                };
                                guard.broadcast_except(Some(&session_id), &bcast);
                                st
                            };
                            self.presence.upsert_ws_entry(
                                &vault_id,
                                PresenceEntry {
                                    session_id: session_id.clone(),
                                    user_id: ctx.user_id.clone(),
                                    display_name: ctx.display_name.clone(),
                                    client_kind,
                                    color_slot,
                                    path: peer_state.path,
                                    mode: peer_state.mode,
                                    activity_label: peer_state.activity_label,
                                    section: None,
                                    updated_at: now,
                                    expires_at: now + ChronoDuration::seconds(30),
                                },
                            );
                        }
                        _ => {}
                    }
                }
            }
        }

        if let Some((code, reason)) = close_code {
            let _ = ws_sink
                .send(Message::Close(Some(CloseFrame {
                    code,
                    reason: reason.into(),
                })))
                .await;
        }

        // Cleanup session & flush any rooms where we were the last editor.
        self.ws_sessions
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&session_id);
        self.presence.remove_session(&vault_id, &session_id);

        for (doc_id, (path, _)) in subscribed_docs {
            self.leave_room(&vault_id, &doc_id, &path, &session_id, &ctx.user_id)
                .await;
        }
    }

    async fn flush_session_docs(
        &self,
        vault_id: &VaultId,
        docs: &HashMap<String, (VaultPath, CollabMode)>,
    ) {
        for (path, _) in docs.values() {
            if let Some(room) = self.active_room(vault_id, path) {
                let _ = self.flush_room(&room, false).await;
            }
        }
    }

    async fn leave_room(
        &self,
        vault_id: &VaultId,
        doc_id: &str,
        path: &VaultPath,
        session_id: &str,
        user_id: &UserId,
    ) {
        let Some(room) = self.active_room_by_id(doc_id) else {
            return;
        };
        let (remaining_editors, remaining_participants) = {
            let mut guard = room.inner.write().unwrap_or_else(|e| e.into_inner());
            guard.participants.remove(session_id);
            if guard.awareness.remove(session_id).is_some() {
                let bcast = CollabWireFrame::AwarenessState {
                    doc_id: doc_id.to_owned(),
                    states: Vec::new(),
                    removed_session_ids: vec![session_id.to_owned()],
                };
                guard.broadcast_except(None, &bcast);
            }
            (guard.editors_count(), guard.participants.len())
        };

        // Last-editor-leave immediate flush!
        if remaining_editors == 0 {
            let _ = self.flush_room(&room, false).await;
        }

        let room_closed = if remaining_participants == 0 {
            let mut rooms = self.rooms.write().unwrap_or_else(|e| e.into_inner());
            let mut by_id = self
                .rooms_by_doc_id
                .write()
                .unwrap_or_else(|e| e.into_inner());
            let still_empty = room
                .inner
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .participants
                .is_empty();
            if still_empty {
                rooms.remove(&(vault_id.clone(), path.clone()));
                by_id.remove(doc_id);
                true
            } else {
                false
            }
        } else {
            false
        };

        self.events.publish(
            vault_id,
            0,
            ServerEvent::CollabSessionEnded {
                doc_id: doc_id.to_owned(),
                path: path.clone(),
                session_id: session_id.to_owned(),
                user_id: user_id.clone(),
                active_editors_count: remaining_editors,
                room_closed,
            },
            None,
        );
    }
}

fn seed_fresh_crdt(
    use_excalidraw: bool,
    path: &VaultPath,
    content: &str,
    epoch: u64,
) -> ApiResult<RoomCrdt> {
    if use_excalidraw {
        let is_md = path.as_str().ends_with(".md");
        if let Ok(ec) = ExcalidrawCrdt::seed_from_source(is_md, content, epoch) {
            return Ok(RoomCrdt::Excalidraw(Box::new(ec)));
        }
    }
    Ok(RoomCrdt::Text(Box::new(TextCrdt::seed_from_text(
        content, epoch,
    )?)))
}

fn restore_crdt_from_sidecar(
    doc_kind: CollabDocKind,
    is_md: bool,
    epoch: u64,
    snapshot: Option<&[u8]>,
    updates: &[Vec<u8>],
) -> ApiResult<RoomCrdt> {
    match doc_kind {
        CollabDocKind::Markdown => {
            let mut tc = TextCrdt::new(epoch);
            if let Some(s) = snapshot {
                let upd = TextCrdt::decode_update_bytes(s, MAX_UPDATE_BYTES)?;
                tc.apply_update(&upd)?;
            }
            for u in updates {
                let upd = TextCrdt::decode_update_bytes(u, MAX_UPDATE_BYTES)?;
                tc.apply_update(&upd)?;
            }
            Ok(RoomCrdt::Text(Box::new(tc)))
        }
        CollabDocKind::Excalidraw => {
            let empty =
                r#"{"type":"excalidraw","version":2,"elements":[],"appState":{},"files":{}}"#;
            let mut ec = ExcalidrawCrdt::seed_from_source(is_md, empty, epoch)?;
            if let Some(s) = snapshot {
                let upd = ExcalidrawCrdt::decode_update_bytes(s, MAX_UPDATE_BYTES)?;
                ec.apply_update(&upd)?;
            }
            for u in updates {
                let upd = ExcalidrawCrdt::decode_update_bytes(u, MAX_UPDATE_BYTES)?;
                ec.apply_update(&upd)?;
            }
            Ok(RoomCrdt::Excalidraw(Box::new(ec)))
        }
    }
}

#[allow(dead_code)]
fn _resource_kind_check(_: ResourceKind) {}
