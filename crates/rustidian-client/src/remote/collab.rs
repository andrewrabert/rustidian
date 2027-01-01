//! Remote [`CollabClient`] + multiplexed `rustidian.collab.v1` WebSocket session
//! manager + [`RemoteCollabDocHandle`] integrating `TextCrdt`, `ExcalidrawCrdt`,
//! `CollabUndoManager`, `CollabWal` (`0600`), 15 Hz awareness throttling, and HTTP
//! `:collab/sync` fallback.

#[cfg(not(target_arch = "wasm32"))]
use crate::registry::ServerTransport;
use crate::{
    error::ClientError,
    remote::{
        http::{HttpTransport, append_query, encode_path_segment, encode_vault_path_segments},
        runtime::{AsyncGate, TaskSpawner},
    },
    traits::{BoxFuture, CollabClient, CollabDocHandle},
};
use base64::Engine as _;
#[cfg(not(target_arch = "wasm32"))]
use futures_util::{SinkExt, StreamExt};
use http::Method;
use rustidian_core::{
    crdt::{
        CollabUndoManager, CollabWal, ExcalidrawCrdt, LocalEditKind, MAX_UPDATE_BYTES, TextCrdt,
        WalFrame, WalHeader, rebase_offline_edits,
    },
    snapshot::sha256_hex,
};
use rustidian_protocol::{
    AcquireLockRequest, ActiveTableCell, AdvisoryLock, AnchorAssoc, AwarenessPeerState,
    COLLAB_SUBPROTOCOL, CollabClientKind, CollabCloseReason, CollabDocKind, CollabEditOrigin,
    CollabEvent, CollabFlushRequest, CollabFlushResponse, CollabMode, CollabRoomSessionDto,
    CollabSessionListDto, CollabSyncRequest, CollabSyncResponse, CollabSyncState, CollabWireFrame,
    LockListResponse, MutationId, NoteCollabStatus, PresenceEntry, ProblemDetails,
    RelativeSelection, RemoteCursor, SetPresenceRequest, UndoRedoOutcome, VaultId, VaultPath,
    VaultPresenceResponse,
};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
#[cfg(not(target_arch = "wasm32"))]
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
use web_time::Instant;

const AWARENESS_MIN_INTERVAL: Duration = Duration::from_millis(66); // <= 15 Hz

enum CrdtReplica {
    Text {
        doc: TextCrdt,
        undo: CollabUndoManager,
    },
    Excalidraw {
        doc: ExcalidrawCrdt,
    },
}

impl CrdtReplica {
    fn current_text(&self) -> String {
        match self {
            Self::Text { doc, .. } => doc.text(),
            Self::Excalidraw { doc } => doc.serialize().unwrap_or_default(),
        }
    }

    fn encode_state_vector_b64(&self) -> String {
        let bytes = match self {
            Self::Text { doc, .. } => doc.encode_state_vector(),
            Self::Excalidraw { doc } => doc.encode_state_vector(),
        };
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    fn compaction_epoch(&self) -> u64 {
        match self {
            Self::Text { doc, .. } => doc.compaction_epoch(),
            Self::Excalidraw { doc } => doc.compaction_epoch(),
        }
    }
}

struct DocState {
    doc_id: String,
    path: VaultPath,
    doc_kind: CollabDocKind,
    mode: CollabMode,
    sync_state: CollabSyncState,
    actor_id: u64,
    replica: CrdtReplica,
    wal: Option<CollabWal>,
    base_text: String,
    peers: Vec<AwarenessPeerState>,
    resolved_cursors: Vec<RemoteCursor>,
    last_awareness_sent: Option<Instant>,
    closed: bool,
}

impl DocState {
    fn recompute_cursors(&mut self) -> Vec<RemoteCursor> {
        let cursors: Vec<RemoteCursor> = self
            .peers
            .iter()
            .map(|p| {
                let (anchor_char, head_char) = match (&self.replica, &p.selection) {
                    (CrdtReplica::Text { doc, .. }, Some(sel)) => (
                        doc.resolve_anchor_to_char(&sel.anchor),
                        doc.resolve_anchor_to_char(&sel.head),
                    ),
                    _ => (0, 0),
                };
                RemoteCursor {
                    session_id: p.session_id.clone(),
                    user_id: p.user_id.clone(),
                    display_name: p.display_name.clone(),
                    client_kind: p.client_kind,
                    color_slot: p.color_slot,
                    anchor_char,
                    head_char,
                    mode: p.mode.clone().unwrap_or_else(|| "live".into()),
                    active_table_cell: p.active_table_cell,
                    activity_label: p.activity_label.clone(),
                }
            })
            .collect();
        self.resolved_cursors.clone_from(&cursors);
        cursors
    }
}

struct SharedDocEntry {
    state: RwLock<DocState>,
    event_tx: async_channel::Sender<CollabEvent>,
    outbound_tx: Mutex<Option<async_channel::Sender<CollabWireFrame>>>,
    client_seq: AtomicU64,
    wal_dir: Option<PathBuf>,
}

impl SharedDocEntry {
    fn push_event(&self, event: CollabEvent) {
        let _ = self.event_tx.try_send(event);
    }

    fn send_frame(&self, frame: CollabWireFrame) -> bool {
        if let Some(tx) = self
            .outbound_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            tx.try_send(frame).is_ok()
        } else {
            false
        }
    }

    fn next_seq(&self) -> u64 {
        self.client_seq.fetch_add(1, Ordering::Relaxed)
    }

    fn ensure_wal(&self, state: &mut DocState) {
        if state.wal.is_some() {
            return;
        }
        let Some(wal_dir) = &self.wal_dir else {
            return;
        };
        let hash = sha256_hex(state.path.as_str().as_bytes());
        let file_path = wal_dir.join(format!("{}.wal", &hash[..16]));
        let base_sv = match &state.replica {
            CrdtReplica::Text { doc, .. } => doc.encode_state_vector(),
            CrdtReplica::Excalidraw { doc } => doc.encode_state_vector(),
        };
        let header = WalHeader {
            format_version: 1,
            path: state.path.as_str().to_owned(),
            doc_id: state.doc_id.clone(),
            compaction_epoch: state.replica.compaction_epoch(),
            base_sha256: sha256_hex(state.base_text.as_bytes()),
            base_state_vector: base_sv,
            base_text: state.base_text.clone(),
        };
        if let Ok(wal) = CollabWal::create(file_path, header) {
            state.wal = Some(wal);
        }
    }

    fn persist_and_send_update(&self, state: &mut DocState, update_bytes: Vec<u8>) {
        let seq = self.next_seq();
        let mutation_id = MutationId::new(format!("mut_{seq}_{:08x}", fastrand::u32(..)));
        let update_b64 = base64::engine::general_purpose::STANDARD.encode(&update_bytes);

        self.ensure_wal(state);
        if let Some(wal) = state.wal.as_mut() {
            let _ = wal.append(WalFrame {
                client_seq: seq,
                mutation_id: mutation_id.as_str().to_owned(),
                update_bytes,
            });
        }

        let frame =
            CollabWireFrame::client_doc_update(state.doc_id.clone(), seq, mutation_id, update_b64);
        if !self.send_frame(frame) {
            let pending = state.wal.as_ref().map_or(1, |w| w.pending_count() as u32);
            state.sync_state = CollabSyncState::Offline {
                pending_updates: pending,
            };
            self.push_event(CollabEvent::SyncStateChanged(state.sync_state));
        }
    }
}

/// Non-blocking per-tab [`CollabDocHandle`] backed by `TextCrdt` / `ExcalidrawCrdt`,
/// `CollabUndoManager`, and `CollabWal`.
pub struct RemoteCollabDocHandle {
    doc_id: String,
    entry: Arc<SharedDocEntry>,
    event_rx: async_channel::Receiver<CollabEvent>,
}

impl RemoteCollabDocHandle {
    /// Creates an in-memory / local-WAL handle directly (useful for testing or offline staging).
    #[must_use]
    pub fn from_initial_text(
        doc_id: String,
        path: VaultPath,
        mode: CollabMode,
        actor_id: u64,
        initial_text: &str,
        wal_dir: Option<PathBuf>,
    ) -> Self {
        let (event_tx, event_rx) = async_channel::unbounded();
        let doc = TextCrdt::seed_from_text(initial_text, 1).unwrap_or_default();
        let undo = CollabUndoManager::new(actor_id);
        let state = DocState {
            doc_id: doc_id.clone(),
            path,
            doc_kind: CollabDocKind::Markdown,
            mode,
            sync_state: if mode == CollabMode::Read {
                CollabSyncState::ReadOnly
            } else {
                CollabSyncState::Synced
            },
            actor_id,
            replica: CrdtReplica::Text { doc, undo },
            wal: None,
            base_text: initial_text.to_owned(),
            peers: Vec::new(),
            resolved_cursors: Vec::new(),
            last_awareness_sent: None,
            closed: false,
        };
        let entry = Arc::new(SharedDocEntry {
            state: RwLock::new(state),
            event_tx,
            outbound_tx: Mutex::new(None),
            client_seq: AtomicU64::new(1),
            wal_dir,
        });
        Self {
            doc_id,
            entry,
            event_rx,
        }
    }
}

impl CollabDocHandle for RemoteCollabDocHandle {
    fn doc_id(&self) -> &str {
        &self.doc_id
    }

    fn path(&self) -> VaultPath {
        self.entry
            .state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .path
            .clone()
    }

    fn mode(&self) -> CollabMode {
        self.entry
            .state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .mode
    }

    fn sync_state(&self) -> CollabSyncState {
        self.entry
            .state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .sync_state
    }

    fn current_text(&self) -> String {
        self.entry
            .state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .replica
            .current_text()
    }

    fn apply_local_edit(
        &self,
        start_byte: usize,
        end_byte: usize,
        replacement: &str,
        selection_before: (usize, usize),
        selection_after: (usize, usize),
        timestamp_ms: i64,
    ) -> Result<(), ClientError> {
        let mut state = self.entry.state.write().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return Err(ClientError::from_problem(ProblemDetails::conflict(
                "Collaborative document handle is closed.",
            )));
        }
        if state.mode != CollabMode::Write {
            return Err(ClientError::from_problem(ProblemDetails::forbidden(
                "Collaborative session is read-only.",
            )));
        }
        let actor_id = state.actor_id;
        let update_bytes = match &mut state.replica {
            CrdtReplica::Text { doc, undo } => {
                let kind = if replacement.len() > 16 || replacement.contains('\n') {
                    LocalEditKind::Paste
                } else {
                    LocalEditKind::Typing
                };
                let upd = undo.record_local_edit(
                    doc,
                    start_byte,
                    end_byte,
                    replacement,
                    selection_before,
                    selection_after,
                    timestamp_ms,
                    kind,
                )?;
                if upd.is_empty() {
                    return Ok(());
                }
                TextCrdt::encode_update_bytes(&upd)
            }
            CrdtReplica::Excalidraw { doc } => {
                let upd = doc.apply_local_scene_json(actor_id, replacement)?;
                if upd.is_empty() {
                    return Ok(());
                }
                ExcalidrawCrdt::encode_update_bytes(&upd)
            }
        };

        self.entry.persist_and_send_update(&mut state, update_bytes);
        Ok(())
    }

    fn can_undo(&self) -> bool {
        let state = self.entry.state.read().unwrap_or_else(|e| e.into_inner());
        match &state.replica {
            CrdtReplica::Text { undo, .. } => undo.can_undo(),
            CrdtReplica::Excalidraw { .. } => false,
        }
    }

    fn can_redo(&self) -> bool {
        let state = self.entry.state.read().unwrap_or_else(|e| e.into_inner());
        match &state.replica {
            CrdtReplica::Text { undo, .. } => undo.can_redo(),
            CrdtReplica::Excalidraw { .. } => false,
        }
    }

    fn undo(&self) -> Option<UndoRedoOutcome> {
        let mut state = self.entry.state.write().unwrap_or_else(|e| e.into_inner());
        if state.mode != CollabMode::Write {
            return None;
        }
        let (maybe_update, outcome) = match &mut state.replica {
            CrdtReplica::Text { doc, undo } => undo.undo(doc)?,
            CrdtReplica::Excalidraw { .. } => return None,
        };
        if let Some(upd) = maybe_update {
            let bytes = TextCrdt::encode_update_bytes(&upd);
            self.entry.persist_and_send_update(&mut state, bytes);
        }
        Some(outcome)
    }

    fn redo(&self) -> Option<UndoRedoOutcome> {
        let mut state = self.entry.state.write().unwrap_or_else(|e| e.into_inner());
        if state.mode != CollabMode::Write {
            return None;
        }
        let (maybe_update, outcome) = match &mut state.replica {
            CrdtReplica::Text { doc, undo } => undo.redo(doc)?,
            CrdtReplica::Excalidraw { .. } => return None,
        };
        if let Some(upd) = maybe_update {
            let bytes = TextCrdt::encode_update_bytes(&upd);
            self.entry.persist_and_send_update(&mut state, bytes);
        }
        Some(outcome)
    }

    fn push_external_undo_marker(&self, marker: u64) {
        let mut state = self.entry.state.write().unwrap_or_else(|e| e.into_inner());
        if let CrdtReplica::Text { undo, .. } = &mut state.replica {
            undo.push_external_marker(marker);
        }
    }

    fn update_local_awareness(
        &self,
        anchor_char: usize,
        head_char: usize,
        mode: &str,
        active_table_cell: Option<(u32, u32, u32)>,
    ) {
        let mut state = self.entry.state.write().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return;
        }
        let now = Instant::now();
        if let Some(last) = state.last_awareness_sent
            && now.duration_since(last) < AWARENESS_MIN_INTERVAL
        {
            return;
        }
        state.last_awareness_sent = Some(now);

        let cursor = match &state.replica {
            CrdtReplica::Text { doc, .. } => Some(RelativeSelection {
                anchor: doc.anchor_from_char(anchor_char, AnchorAssoc::After),
                head: doc.anchor_from_char(head_char, AnchorAssoc::After),
            }),
            CrdtReplica::Excalidraw { .. } => None,
        };
        let frame = CollabWireFrame::AwarenessUpdate {
            doc_id: state.doc_id.clone(),
            cursor,
            mode: Some(mode.to_owned()),
            active_table_cell: active_table_cell.map(|(table, row, col)| ActiveTableCell {
                table,
                row,
                col,
            }),
            drawing_pointer: None,
            editing_section: None,
        };
        let _ = self.entry.send_frame(frame);
    }

    fn remote_cursors(&self) -> Vec<RemoteCursor> {
        self.entry
            .state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .resolved_cursors
            .clone()
    }

    fn try_recv_event(&self) -> Option<CollabEvent> {
        self.event_rx.try_recv().ok()
    }

    fn close(&self) {
        let doc_id = {
            let mut state = self.entry.state.write().unwrap_or_else(|e| e.into_inner());
            if state.closed {
                return;
            }
            state.closed = true;
            state.sync_state = CollabSyncState::Disconnected;
            state.doc_id.clone()
        };
        let _ = self
            .entry
            .send_frame(CollabWireFrame::UnsubscribeDoc { doc_id });
    }
}

/// Shared multiplexed WebSocket session state per vault.
struct MultiplexedWsSession {
    outbound_tx: async_channel::Sender<CollabWireFrame>,
    pending_by_path: Arc<RwLock<HashMap<VaultPath, Arc<SharedDocEntry>>>>,
    actor_id: Arc<AtomicU64>,
}

/// Remote implementation of [`CollabClient`] for Mode 2 (Local Daemon) and Mode 3 (Remote Server).
pub struct RemoteCollabClient {
    http: HttpTransport,
    runtime: TaskSpawner,
    vault_id: VaultId,
    wal_dir: Option<PathBuf>,
    device_id: String,
    ws_session_gate: AsyncGate,
    ws_session: Mutex<Option<Arc<MultiplexedWsSession>>>,
}

impl RemoteCollabClient {
    #[must_use]
    pub fn new(
        http: HttpTransport,
        runtime: TaskSpawner,
        vault_id: VaultId,
        wal_dir: Option<PathBuf>,
    ) -> Self {
        let device_id = format!("dev_{:016x}", fastrand::u64(..));
        Self {
            http,
            runtime,
            vault_id,
            wal_dir,
            device_id,
            ws_session_gate: AsyncGate::new(),
            ws_session: Mutex::new(None),
        }
    }

    fn vault_base(&self) -> String {
        format!("/v1/vaults/{}", encode_path_segment(self.vault_id.as_str()))
    }

    #[cfg(not(target_arch = "wasm32"))]
    async fn ensure_ws_session(&self) -> Result<Arc<MultiplexedWsSession>, ClientError> {
        let _gate = self.ws_session_gate.lock().await;
        if let Some(existing) = self
            .ws_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            && !existing.outbound_tx.is_closed()
        {
            return Ok(Arc::clone(existing));
        }

        let ws_path = format!("{}/collab/ws", self.vault_base());
        let bearer = self.http.current_bearer()?;
        let (outbound_tx, outbound_rx) = async_channel::unbounded::<CollabWireFrame>();
        let docs_by_id: Arc<RwLock<HashMap<String, Arc<SharedDocEntry>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let pending_by_path: Arc<RwLock<HashMap<VaultPath, Arc<SharedDocEntry>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let actor_id = Arc::new(AtomicU64::new(1));

        let (welcome_tx, welcome_rx) = tokio::sync::oneshot::channel::<Result<u64, ClientError>>();

        let http = self.http.clone();
        let device_id = self.device_id.clone();
        let docs_map = Arc::clone(&docs_by_id);
        let pending_map = Arc::clone(&pending_by_path);
        let actor_id_clone = Arc::clone(&actor_id);

        self.runtime.spawn(async move {
            let connect_res = connect_collab_ws(&http, &ws_path, bearer.as_deref()).await;
            let mut ws = match connect_res {
                Ok(stream) => stream,
                Err(err) => {
                    let _ = welcome_tx.send(Err(err));
                    return;
                }
            };

            // Send Hello handshake immediately.
            let hello = CollabWireFrame::Hello {
                protocol: COLLAB_SUBPROTOCOL.to_owned(),
                client_kind: CollabClientKind::Desktop,
                client_version: env!("CARGO_PKG_VERSION").to_owned(),
                device_id,
                extensions: Vec::new(),
            };
            if let Ok(json) = serde_json::to_string(&hello)
                && ws.send(Message::Text(json.into())).await.is_err()
            {
                let _ = welcome_tx.send(Err(ClientError::Transport(
                    "failed to send collab hello".into(),
                )));
                return;
            }

            let mut welcome_sender = Some(welcome_tx);

            loop {
                tokio::select! {
                    maybe_out = outbound_rx.recv() => {
                        let Ok(frame) = maybe_out else { break; };
                        if let Ok(json) = serde_json::to_string(&frame)
                            && ws.send(Message::Text(json.into())).await.is_err()
                        {
                            break;
                        }
                    }
                    maybe_in = ws.next() => {
                        let Some(msg_res) = maybe_in else { break; };
                        let Ok(msg) = msg_res else { break; };
                        let text = match msg {
                            Message::Text(t) => t.to_string(),
                            Message::Ping(p) => {
                                let _ = ws.send(Message::Pong(p)).await;
                                continue;
                            }
                            Message::Close(_) => break,
                            _ => continue,
                        };
                        let Ok(frame) = serde_json::from_str::<CollabWireFrame>(&text) else {
                            continue;
                        };
                        match frame {
                            CollabWireFrame::Welcome { actor_id: assigned, .. } => {
                                actor_id_clone.store(assigned, Ordering::Release);
                                if let Some(tx) = welcome_sender.take() {
                                    let _ = tx.send(Ok(assigned));
                                }
                            }
                            CollabWireFrame::Ping { ts_ms } => {
                                let pong = CollabWireFrame::Pong {
                                    ts_ms,
                                    server_ts_ms: chrono::Utc::now().timestamp_millis(),
                                };
                                if let Ok(json) = serde_json::to_string(&pong) {
                                    let _ = ws.send(Message::Text(json.into())).await;
                                }
                            }
                            other => {
                                handle_inbound_frame(other, &docs_map, &pending_map);
                            }
                        }
                    }
                }
            }

            if let Some(tx) = welcome_sender.take() {
                let _ = tx.send(Err(ClientError::Transport(
                    "collab WebSocket closed before welcome".into(),
                )));
            }
            mark_docs_offline(&docs_map);
        });

        let assigned_actor = tokio::time::timeout(Duration::from_secs(10), welcome_rx)
            .await
            .map_err(|_| ClientError::Transport("collab WebSocket welcome timed out".into()))?
            .map_err(|_| ClientError::Transport("collab WebSocket task aborted".into()))??;
        actor_id.store(assigned_actor, Ordering::Release);

        let session = Arc::new(MultiplexedWsSession {
            outbound_tx,
            pending_by_path,
            actor_id,
        });
        *self.ws_session.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&session));
        Ok(session)
    }

    #[cfg(target_arch = "wasm32")]
    async fn ensure_ws_session(&self) -> Result<Arc<MultiplexedWsSession>, ClientError> {
        use wasm_bindgen::{JsCast as _, closure::Closure};

        let _gate = self.ws_session_gate.lock().await;
        if let Some(existing) = self
            .ws_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            && !existing.outbound_tx.is_closed()
        {
            return Ok(Arc::clone(existing));
        }

        // Browser WebSocket cannot attach custom Authorization headers; when
        // authenticated, fall back cleanly to HTTP `:collab/sync`.
        if self.http.current_bearer()?.is_some() {
            return Err(ClientError::Transport(
                "browser WebSocket cannot attach Authorization header; using HTTP collab sync"
                    .into(),
            ));
        }

        let ws_path = format!("{}/collab/ws", self.vault_base());
        let ws_url = self.http.websocket_url(&ws_path)?;
        let ws = web_sys::WebSocket::new_with_str(&ws_url, COLLAB_SUBPROTOCOL)
            .map_err(|e| ClientError::Transport(format!("browser WebSocket failed: {e:?}")))?;
        ws.set_binary_type(web_sys::BinaryType::Arraybuffer);

        let (outbound_tx, outbound_rx) = async_channel::unbounded::<CollabWireFrame>();
        let (inbound_tx, inbound_rx) = async_channel::unbounded::<Option<String>>();
        let (open_tx, open_rx) = async_channel::bounded::<Result<(), String>>(1);

        let open_tx_clone = open_tx.clone();
        let onopen = Closure::<dyn FnMut(web_sys::Event)>::new(move |_ev: web_sys::Event| {
            let _ = open_tx_clone.try_send(Ok(()));
        });
        ws.set_onopen(Some(onopen.as_ref().unchecked_ref()));

        let open_tx_err = open_tx.clone();
        let inbound_tx_err = inbound_tx.clone();
        let onerror =
            Closure::<dyn FnMut(web_sys::ErrorEvent)>::new(move |_ev: web_sys::ErrorEvent| {
                let _ = open_tx_err.try_send(Err("browser WebSocket error".into()));
                let _ = inbound_tx_err.try_send(None);
            });
        ws.set_onerror(Some(onerror.as_ref().unchecked_ref()));

        let inbound_tx_close = inbound_tx.clone();
        let onclose =
            Closure::<dyn FnMut(web_sys::CloseEvent)>::new(move |_ev: web_sys::CloseEvent| {
                let _ = open_tx.try_send(Err("browser WebSocket closed".into()));
                let _ = inbound_tx_close.try_send(None);
            });
        ws.set_onclose(Some(onclose.as_ref().unchecked_ref()));

        let onmessage =
            Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |ev: web_sys::MessageEvent| {
                if let Some(text) = ev.data().as_string() {
                    let _ = inbound_tx.try_send(Some(text));
                }
            });
        ws.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));

        let docs_by_id: Arc<RwLock<HashMap<String, Arc<SharedDocEntry>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let pending_by_path: Arc<RwLock<HashMap<VaultPath, Arc<SharedDocEntry>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let actor_id = Arc::new(AtomicU64::new(1));
        let (welcome_tx, welcome_rx) = async_channel::bounded::<Result<u64, ClientError>>(1);

        let device_id = self.device_id.clone();
        let docs_map = Arc::clone(&docs_by_id);
        let pending_map = Arc::clone(&pending_by_path);
        let actor_id_clone = Arc::clone(&actor_id);

        self.runtime.spawn(async move {
            let _callbacks = (onopen, onerror, onclose, onmessage);
            match open_rx.recv().await {
                Ok(Ok(())) => {}
                Ok(Err(msg)) => {
                    let _ = welcome_tx.try_send(Err(ClientError::Transport(msg)));
                    return;
                }
                Err(_) => {
                    let _ = welcome_tx
                        .try_send(Err(ClientError::Transport("WebSocket open aborted".into())));
                    return;
                }
            }

            let hello = CollabWireFrame::Hello {
                protocol: COLLAB_SUBPROTOCOL.to_owned(),
                client_kind: CollabClientKind::Desktop,
                client_version: env!("CARGO_PKG_VERSION").to_owned(),
                device_id,
                extensions: Vec::new(),
            };
            if let Ok(json) = serde_json::to_string(&hello)
                && ws.send_with_str(&json).is_err()
            {
                let _ = welcome_tx.try_send(Err(ClientError::Transport(
                    "failed to send collab hello".into(),
                )));
                return;
            }

            let mut welcome_sender = Some(welcome_tx);
            let ws_out = ws.clone();
            wasm_bindgen_futures::spawn_local(async move {
                while let Ok(frame) = outbound_rx.recv().await {
                    if let Ok(json) = serde_json::to_string(&frame)
                        && ws_out.send_with_str(&json).is_err()
                    {
                        break;
                    }
                }
                let _ = ws_out.close();
            });

            while let Ok(Some(text)) = inbound_rx.recv().await {
                let Ok(frame) = serde_json::from_str::<CollabWireFrame>(&text) else {
                    continue;
                };
                match frame {
                    CollabWireFrame::Welcome {
                        actor_id: assigned, ..
                    } => {
                        actor_id_clone.store(assigned, Ordering::Release);
                        if let Some(tx) = welcome_sender.take() {
                            let _ = tx.try_send(Ok(assigned));
                        }
                    }
                    CollabWireFrame::Ping { ts_ms } => {
                        let pong = CollabWireFrame::Pong {
                            ts_ms,
                            server_ts_ms: chrono::Utc::now().timestamp_millis(),
                        };
                        if let Ok(json) = serde_json::to_string(&pong) {
                            let _ = ws.send_with_str(&json);
                        }
                    }
                    other => {
                        handle_inbound_frame(other, &docs_map, &pending_map);
                    }
                }
            }

            if let Some(tx) = welcome_sender.take() {
                let _ = tx.try_send(Err(ClientError::Transport(
                    "collab WebSocket closed before welcome".into(),
                )));
            }
            mark_docs_offline(&docs_map);
        });

        let assigned_actor = welcome_rx
            .recv()
            .await
            .map_err(|_| ClientError::Transport("collab WebSocket task aborted".into()))??;
        actor_id.store(assigned_actor, Ordering::Release);

        let session = Arc::new(MultiplexedWsSession {
            outbound_tx,
            pending_by_path,
            actor_id,
        });
        *self.ws_session.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&session));
        Ok(session)
    }
}

impl CollabClient for RemoteCollabClient {
    fn open_doc(
        &self,
        path: &VaultPath,
        requested_mode: CollabMode,
    ) -> BoxFuture<'_, Result<Box<dyn CollabDocHandle>, ClientError>> {
        let path_owned = path.clone();
        Box::pin(async move {
            let is_excalidraw = path_owned.as_str().ends_with(".excalidraw")
                || path_owned.as_str().ends_with(".excalidraw.md");
            let doc_kind = if is_excalidraw {
                CollabDocKind::Excalidraw
            } else {
                CollabDocKind::Markdown
            };

            // Try multiplexed WebSocket first; fall back cleanly to HTTP `:collab/sync` if WS fails.
            match self.ensure_ws_session().await {
                Ok(session) => {
                    let actor_id = session.actor_id.load(Ordering::Acquire).max(1);
                    let (event_tx, event_rx) = async_channel::unbounded();
                    let replica = if is_excalidraw {
                        let empty = r#"{"type":"excalidraw","version":2,"elements":[],"appState":{},"files":{}}"#;
                        CrdtReplica::Excalidraw {
                            doc: ExcalidrawCrdt::seed_from_source(
                                path_owned.as_str().ends_with(".md"),
                                empty,
                                1,
                            )?,
                        }
                    } else {
                        CrdtReplica::Text {
                            doc: TextCrdt::new(1),
                            undo: CollabUndoManager::new(actor_id),
                        }
                    };
                    let sv_b64 = replica.encode_state_vector_b64();
                    let initial_doc_id = format!("pending:{}", path_owned.as_str());
                    let state = DocState {
                        doc_id: initial_doc_id.clone(),
                        path: path_owned.clone(),
                        doc_kind,
                        mode: requested_mode,
                        sync_state: CollabSyncState::Connecting,
                        actor_id,
                        replica,
                        wal: None,
                        base_text: String::new(),
                        peers: Vec::new(),
                        resolved_cursors: Vec::new(),
                        last_awareness_sent: None,
                        closed: false,
                    };
                    let entry = Arc::new(SharedDocEntry {
                        state: RwLock::new(state),
                        event_tx,
                        outbound_tx: Mutex::new(Some(session.outbound_tx.clone())),
                        client_seq: AtomicU64::new(1),
                        wal_dir: self.wal_dir.clone(),
                    });
                    session
                        .pending_by_path
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(path_owned.clone(), Arc::clone(&entry));

                    let _ = session.outbound_tx.try_send(CollabWireFrame::SubscribeDoc {
                        path: path_owned.clone(),
                        mode: requested_mode,
                        state_vector: Some(sv_b64),
                        compaction_epoch: Some(1),
                        base_sha256: None,
                    });

                    Ok(Box::new(RemoteCollabDocHandle {
                        doc_id: initial_doc_id,
                        entry,
                        event_rx,
                    }) as Box<dyn CollabDocHandle>)
                }
                Err(_) => {
                    // HTTP `:collab/sync` fallback when WebSocket is blocked by proxy.
                    let empty_crdt = TextCrdt::new(1);
                    let sv_b64 = base64::engine::general_purpose::STANDARD
                        .encode(empty_crdt.encode_state_vector());
                    let sync_resp = self
                        .sync_note_http(
                            &path_owned,
                            CollabSyncRequest {
                                state_vector_b64: sv_b64,
                                compaction_epoch: Some(1),
                                updates_b64: Vec::new(),
                                client_seq: None,
                                mutation_id: None,
                                flush: false,
                                lock_id: None,
                            },
                        )
                        .await?;
                    let mut crdt = TextCrdt::new(sync_resp.compaction_epoch);
                    if !sync_resp.missing_update_b64.is_empty() {
                        let raw = base64::engine::general_purpose::STANDARD
                            .decode(&sync_resp.missing_update_b64)
                            .map_err(|e| {
                                ClientError::Protocol(format!("invalid base64 update: {e}"))
                            })?;
                        let upd = TextCrdt::decode_update_bytes(&raw, MAX_UPDATE_BYTES)?;
                        crdt.apply_update(&upd)?;
                    }
                    let text = crdt.text();
                    let handle = RemoteCollabDocHandle::from_initial_text(
                        sync_resp.doc_id,
                        path_owned,
                        requested_mode,
                        fastrand::u64(1..u64::MAX),
                        &text,
                        self.wal_dir.clone(),
                    );
                    Ok(Box::new(handle) as Box<dyn CollabDocHandle>)
                }
            }
        })
    }

    fn list_sessions(&self) -> BoxFuture<'_, Result<Vec<CollabRoomSessionDto>, ClientError>> {
        let url = format!("{}/collab/sessions", self.vault_base());
        Box::pin(async move {
            let list: CollabSessionListDto = self.http.get_json(&url).await?;
            Ok(list.sessions)
        })
    }

    fn note_status(
        &self,
        path: &VaultPath,
    ) -> BoxFuture<'_, Result<NoteCollabStatus, ClientError>> {
        let url = format!(
            "{}/notes/{}:collab",
            self.vault_base(),
            encode_path_segment(path.as_str())
        );
        Box::pin(async move { self.http.get_json(&url).await })
    }

    fn flush_note(
        &self,
        path: &VaultPath,
        capture_recovery: bool,
    ) -> BoxFuture<'_, Result<CollabFlushResponse, ClientError>> {
        let url = format!(
            "{}/notes/{}:collab/flush",
            self.vault_base(),
            encode_path_segment(path.as_str())
        );
        let req = CollabFlushRequest { capture_recovery };
        Box::pin(async move { self.http.post_json(&url, &req).await })
    }

    fn sync_note_http(
        &self,
        path: &VaultPath,
        req: CollabSyncRequest,
    ) -> BoxFuture<'_, Result<CollabSyncResponse, ClientError>> {
        let url = format!(
            "{}/notes/{}:collab/sync",
            self.vault_base(),
            encode_path_segment(path.as_str())
        );
        Box::pin(async move { self.http.post_json(&url, &req).await })
    }

    fn get_presence(
        &self,
        path: Option<&VaultPath>,
    ) -> BoxFuture<'_, Result<Vec<PresenceEntry>, ClientError>> {
        let base = format!("{}/presence", self.vault_base());
        let mut params = Vec::new();
        if let Some(p) = path {
            params.push(("path", p.as_str().to_owned()));
        }
        let url = append_query(&base, &params);
        Box::pin(async move {
            let resp: VaultPresenceResponse = self.http.get_json(&url).await?;
            Ok(resp.entries)
        })
    }

    fn set_presence(&self, req: SetPresenceRequest) -> BoxFuture<'_, Result<(), ClientError>> {
        let url = format!("{}/presence", self.vault_base());
        Box::pin(async move {
            self.http
                .request_empty(Method::PUT, &url, &[], Some(&req))
                .await
        })
    }

    fn list_locks(
        &self,
        prefix: Option<&VaultPath>,
    ) -> BoxFuture<'_, Result<Vec<AdvisoryLock>, ClientError>> {
        let base = format!("{}/locks", self.vault_base());
        let mut params = Vec::new();
        if let Some(p) = prefix {
            params.push(("prefix", p.as_str().to_owned()));
        }
        let url = append_query(&base, &params);
        Box::pin(async move {
            let resp: LockListResponse = self.http.get_json(&url).await?;
            Ok(resp.locks)
        })
    }

    fn acquire_lock(
        &self,
        path: &VaultPath,
        req: AcquireLockRequest,
    ) -> BoxFuture<'_, Result<AdvisoryLock, ClientError>> {
        let url = format!(
            "{}/locks/{}",
            self.vault_base(),
            encode_vault_path_segments(path)
        );
        Box::pin(async move { self.http.post_json(&url, &req).await })
    }

    fn release_lock(
        &self,
        path: &VaultPath,
        lock_id: Option<&str>,
        force: bool,
    ) -> BoxFuture<'_, Result<(), ClientError>> {
        let base = format!(
            "{}/locks/{}",
            self.vault_base(),
            encode_vault_path_segments(path)
        );
        let mut params = Vec::new();
        if let Some(lid) = lock_id {
            params.push(("lock_id", lid.to_owned()));
        }
        if force {
            params.push(("force", "true".to_owned()));
        }
        let url = append_query(&base, &params);
        Box::pin(async move { self.http.delete_empty(&url).await })
    }
}

fn mark_docs_offline(docs_map: &Arc<RwLock<HashMap<String, Arc<SharedDocEntry>>>>) {
    let entries: Vec<Arc<SharedDocEntry>> = docs_map
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .cloned()
        .collect();
    for entry in entries {
        let mut st = entry.state.write().unwrap_or_else(|e| e.into_inner());
        if !st.closed {
            let pending = st.wal.as_ref().map_or(0, |w| w.pending_count() as u32);
            st.sync_state = CollabSyncState::Offline {
                pending_updates: pending,
            };
            entry.push_event(CollabEvent::SyncStateChanged(st.sync_state));
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
enum CollabWsStream {
    Tcp(
        Box<
            tokio_tungstenite::WebSocketStream<
                tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
            >,
        >,
    ),
    #[cfg(unix)]
    Unix(Box<tokio_tungstenite::WebSocketStream<tokio::net::UnixStream>>),
}

#[cfg(not(target_arch = "wasm32"))]
impl CollabWsStream {
    async fn send(&mut self, msg: Message) -> Result<(), tokio_tungstenite::tungstenite::Error> {
        match self {
            Self::Tcp(s) => s.send(msg).await,
            #[cfg(unix)]
            Self::Unix(s) => s.send(msg).await,
        }
    }

    async fn next(&mut self) -> Option<Result<Message, tokio_tungstenite::tungstenite::Error>> {
        match self {
            Self::Tcp(s) => s.next().await,
            #[cfg(unix)]
            Self::Unix(s) => s.next().await,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
async fn connect_collab_ws(
    http: &HttpTransport,
    ws_path: &str,
    bearer: Option<&str>,
) -> Result<CollabWsStream, ClientError> {
    match &http.endpoint().transport {
        #[cfg(unix)]
        ServerTransport::UnixSocket(socket_path) => {
            let stream = tokio::net::UnixStream::connect(socket_path)
                .await
                .map_err(|e| {
                    ClientError::Transport(format!("UDS collab WS connect failed: {e}"))
                })?;
            let url = format!("ws://localhost{ws_path}");
            let mut req = url
                .into_client_request()
                .map_err(|e| ClientError::Protocol(e.to_string()))?;
            req.headers_mut().insert(
                "Sec-WebSocket-Protocol",
                http::HeaderValue::from_static(COLLAB_SUBPROTOCOL),
            );
            if let Some(tok) = bearer
                && let Ok(val) = http::HeaderValue::from_str(&format!("Bearer {tok}"))
            {
                req.headers_mut().insert("Authorization", val);
            }
            let (ws, _) = tokio_tungstenite::client_async(req, stream)
                .await
                .map_err(|e| {
                    ClientError::Transport(format!("UDS collab WS handshake failed: {e}"))
                })?;
            Ok(CollabWsStream::Unix(Box::new(ws)))
        }
        #[cfg(not(unix))]
        ServerTransport::UnixSocket(_) => Err(ClientError::Transport(
            "Unix domain sockets unsupported on this platform".into(),
        )),
        _ => {
            let url = http.websocket_url(ws_path)?;
            let mut req = url
                .into_client_request()
                .map_err(|e| ClientError::Protocol(e.to_string()))?;
            req.headers_mut().insert(
                "Sec-WebSocket-Protocol",
                http::HeaderValue::from_static(COLLAB_SUBPROTOCOL),
            );
            if let Some(tok) = bearer
                && let Ok(val) = http::HeaderValue::from_str(&format!("Bearer {tok}"))
            {
                req.headers_mut().insert("Authorization", val);
            }
            let (ws, _) = tokio_tungstenite::connect_async(req)
                .await
                .map_err(|e| ClientError::Transport(format!("collab WS connect failed: {e}")))?;
            Ok(CollabWsStream::Tcp(Box::new(ws)))
        }
    }
}

fn handle_inbound_frame(
    frame: CollabWireFrame,
    docs_by_id: &Arc<RwLock<HashMap<String, Arc<SharedDocEntry>>>>,
    pending_by_path: &Arc<RwLock<HashMap<VaultPath, Arc<SharedDocEntry>>>>,
) {
    match frame {
        CollabWireFrame::DocSyncStep1 {
            doc_id,
            path,
            doc_kind,
            effective_mode,
            ..
        } => {
            let entry = pending_by_path
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&path)
                .or_else(|| {
                    docs_by_id
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&doc_id)
                        .cloned()
                });
            if let Some(entry) = entry {
                {
                    let mut st = entry.state.write().unwrap_or_else(|e| e.into_inner());
                    st.doc_id = doc_id.clone();
                    st.doc_kind = doc_kind;
                    st.mode = effective_mode;
                    st.sync_state = CollabSyncState::Syncing;
                }
                docs_by_id
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(doc_id, Arc::clone(&entry));
                entry.push_event(CollabEvent::SyncStateChanged(CollabSyncState::Syncing));
            }
        }
        CollabWireFrame::DocSyncStep2 {
            doc_id,
            update,
            reset_required,
            revision,
        } => {
            let entry = docs_by_id
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(&doc_id)
                .cloned();
            if let Some(entry) = entry {
                let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(&update) else {
                    return;
                };
                let mut st = entry.state.write().unwrap_or_else(|e| e.into_inner());
                let actor_id = st.actor_id;
                let base_text = st.base_text.clone();
                let mut rebased_bytes: Option<Vec<u8>> = None;
                match &mut st.replica {
                    CrdtReplica::Text { doc, .. } => {
                        if let Ok(upd) = TextCrdt::decode_update_bytes(&raw, MAX_UPDATE_BYTES) {
                            if reset_required {
                                let offline_text = doc.text();
                                let mut fresh = TextCrdt::new(upd.compaction_epoch);
                                if fresh.apply_update(&upd).is_ok() {
                                    let rebased = rebase_offline_edits(
                                        &base_text,
                                        &offline_text,
                                        &mut fresh,
                                        actor_id,
                                    );
                                    *doc = fresh;
                                    if let Ok(Some(rebased_upd)) = rebased
                                        && !rebased_upd.is_empty()
                                    {
                                        rebased_bytes =
                                            Some(TextCrdt::encode_update_bytes(&rebased_upd));
                                    }
                                }
                            } else {
                                let _ = doc.apply_update(&upd);
                            }
                            let text = doc.text();
                            st.base_text = text.clone();
                            st.sync_state = if st.mode == CollabMode::Read {
                                CollabSyncState::ReadOnly
                            } else {
                                CollabSyncState::Synced
                            };
                            entry.push_event(CollabEvent::TextChanged {
                                new_text: text,
                                origin: CollabEditOrigin::Peer,
                                adjusted_selection: None,
                            });
                            entry.push_event(CollabEvent::Materialized { revision });
                            entry.push_event(CollabEvent::SyncStateChanged(st.sync_state));
                        }
                    }
                    CrdtReplica::Excalidraw { doc } => {
                        if let Ok(upd) = ExcalidrawCrdt::decode_update_bytes(&raw, MAX_UPDATE_BYTES)
                            && doc.apply_update(&upd).is_ok()
                            && let Ok(serialized_json) = doc.serialize()
                        {
                            st.sync_state = if st.mode == CollabMode::Read {
                                CollabSyncState::ReadOnly
                            } else {
                                CollabSyncState::Synced
                            };
                            entry.push_event(CollabEvent::DrawingChanged { serialized_json });
                            entry.push_event(CollabEvent::Materialized { revision });
                            entry.push_event(CollabEvent::SyncStateChanged(st.sync_state));
                        }
                    }
                }
                if let Some(bytes) = rebased_bytes {
                    entry.persist_and_send_update(&mut st, bytes);
                }
            }
        }
        CollabWireFrame::DocUpdate {
            doc_id,
            update,
            origin,
            ..
        } => {
            let entry = docs_by_id
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(&doc_id)
                .cloned();
            if let Some(entry) = entry {
                let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(&update) else {
                    return;
                };
                let mut st = entry.state.write().unwrap_or_else(|e| e.into_inner());
                let origin = origin.unwrap_or(CollabEditOrigin::Peer);
                match &mut st.replica {
                    CrdtReplica::Text { doc, .. } => {
                        if let Ok(upd) = TextCrdt::decode_update_bytes(&raw, MAX_UPDATE_BYTES)
                            && doc.apply_update(&upd).is_ok()
                        {
                            let new_text = doc.text();
                            let cursors = st.recompute_cursors();
                            entry.push_event(CollabEvent::TextChanged {
                                new_text,
                                origin,
                                adjusted_selection: None,
                            });
                            if !cursors.is_empty() {
                                entry.push_event(CollabEvent::CursorsChanged(cursors));
                            }
                        }
                    }
                    CrdtReplica::Excalidraw { doc } => {
                        if let Ok(upd) = ExcalidrawCrdt::decode_update_bytes(&raw, MAX_UPDATE_BYTES)
                            && doc.apply_update(&upd).is_ok()
                            && let Ok(serialized_json) = doc.serialize()
                        {
                            entry.push_event(CollabEvent::DrawingChanged { serialized_json });
                        }
                    }
                }
            }
        }
        CollabWireFrame::DocAck {
            doc_id,
            client_seq,
            materialized_revision,
            ..
        } => {
            let entry = docs_by_id
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(&doc_id)
                .cloned();
            if let Some(entry) = entry {
                let mut st = entry.state.write().unwrap_or_else(|e| e.into_inner());
                if let Some(wal) = st.wal.as_mut() {
                    let _ = wal.ack_up_to(client_seq);
                }
                if let Some(rev) = materialized_revision {
                    st.base_text = st.replica.current_text();
                    entry.push_event(CollabEvent::Materialized { revision: rev });
                }
                let pending = st.wal.as_ref().map_or(0, |w| w.pending_count() as u32);
                if pending == 0 && st.mode == CollabMode::Write {
                    st.sync_state = CollabSyncState::Synced;
                    entry.push_event(CollabEvent::SyncStateChanged(CollabSyncState::Synced));
                }
            }
        }
        CollabWireFrame::AwarenessState {
            doc_id,
            states,
            removed_session_ids,
        } => {
            let entry = docs_by_id
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(&doc_id)
                .cloned();
            if let Some(entry) = entry {
                let mut st = entry.state.write().unwrap_or_else(|e| e.into_inner());
                st.peers
                    .retain(|p| !removed_session_ids.contains(&p.session_id));
                for peer in states {
                    if let Some(existing) = st
                        .peers
                        .iter_mut()
                        .find(|p| p.session_id == peer.session_id)
                    {
                        *existing = peer;
                    } else {
                        st.peers.push(peer);
                    }
                }
                let cursors = st.recompute_cursors();
                entry.push_event(CollabEvent::CursorsChanged(cursors));
            }
        }
        CollabWireFrame::DocRelocated {
            doc_id,
            old_path,
            new_path,
            revision,
        } => {
            let entry = docs_by_id
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(&doc_id)
                .cloned();
            if let Some(entry) = entry {
                let mut st = entry.state.write().unwrap_or_else(|e| e.into_inner());
                st.path = new_path.clone();
                entry.push_event(CollabEvent::Relocated {
                    old_path,
                    new_path,
                    revision,
                });
            }
        }
        CollabWireFrame::DocClosed {
            doc_id,
            reason,
            final_revision,
            ..
        } => {
            let entry = docs_by_id
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&doc_id);
            if let Some(entry) = entry {
                let mut st = entry.state.write().unwrap_or_else(|e| e.into_inner());
                st.closed = true;
                st.sync_state = CollabSyncState::Disconnected;
                entry.push_event(CollabEvent::Closed {
                    reason,
                    final_revision,
                });
            }
        }
        CollabWireFrame::PermissionChanged { doc_modes, .. } => {
            let docs = docs_by_id.read().unwrap_or_else(|e| e.into_inner());
            for change in doc_modes {
                if let Some(entry) = docs.get(&change.doc_id) {
                    let mut st = entry.state.write().unwrap_or_else(|e| e.into_inner());
                    st.mode = change.mode;
                    if change.mode == CollabMode::Read {
                        st.sync_state = CollabSyncState::ReadOnly;
                    }
                    entry.push_event(CollabEvent::PermissionChanged { mode: change.mode });
                }
            }
        }
        CollabWireFrame::PermissionRevoked { .. } => {
            let entries: Vec<Arc<SharedDocEntry>> = docs_by_id
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .drain()
                .map(|(_, e)| e)
                .collect();
            for entry in entries {
                let mut st = entry.state.write().unwrap_or_else(|e| e.into_inner());
                st.closed = true;
                st.sync_state = CollabSyncState::Disconnected;
                entry.push_event(CollabEvent::Closed {
                    reason: CollabCloseReason::AdminDisconnected,
                    final_revision: None,
                });
            }
        }
        CollabWireFrame::Error {
            doc_id, problem, ..
        } => {
            if let Some(did) = doc_id
                && let Some(entry) = docs_by_id
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&did)
                    .cloned()
            {
                entry.push_event(CollabEvent::Error(problem));
            }
        }
        _ => {}
    }
}
