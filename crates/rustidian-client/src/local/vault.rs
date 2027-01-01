//! Mode 1 (Local Embedded) [`VaultBackend`] wrapping `rustidian-core` directly.

use crate::{
    error::ClientError,
    local::{
        assets::{LocalAssetProvider, guess_mime_type, safe_existing_file},
        history::LocalHistoryClient,
    },
    traits::{
        AssetProvider, AttachmentBytes, BookmarkUpdateRequest, BoxFuture, CancellationToken,
        CollabClient, EventStream, HistoryClient, NoteListFilter, PagedNoteChunk, PagedNoteStream,
        PlannedRename, RenameExecutionResult, SyncStream, SyncUpdate, VaultBackend,
    },
};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use rustidian_core::{
    dataview,
    graph::{self, Graph},
    html_import, metadata, note_aids,
    operations::{LinkUpdates, RenamePlan},
    paths, query, search,
    snapshot::{VaultSnapshot, path_to_vault_path, sha256_hex, sha256_revision},
    structure, tab,
    vault::{self, Document, IndexProgress, Vault},
    watcher, workspaces,
};
use rustidian_protocol::{
    AttachmentSummary, BacklinksDto, BlockDto, BookmarkItemDto, BookmarksDto, ByteRangeDto,
    ConflictResolution, CopyEntryResponse, CreateDrawingRequest, CreateNoteRequest, DailyConfigDto,
    DataviewCellDto, DataviewOutcomeDto, DataviewStatus, DataviewTableDto, EntryKind,
    EventEnvelope, ExplorerOrderDto, FileMatchDto, GraphDto, GraphEdgeDto, GraphFacetsDto,
    GraphNodeDto, GraphNodeKind, GraphOptionsDto, HeadingDto, ImportAttachmentRequest,
    ImportHtmlRequest, LinkKind, LinkedMentionDto, LocalGraphRequestDto, MatchedFragmentDto,
    MatchedFragmentKind, MoveEntriesResult, MovedEntryDto, MutationId, NodeTimestamps,
    NoteAidDocumentDto, NoteAidsConfigDto, NoteBlocksDto, NoteDocumentDto, NoteLinksDto,
    NoteOutlineDto, NotePatchRequest, NotePatchResponse, NotePropertiesDto, NoteSummary,
    OutgoingLinkDto, PaginatedResponse, PeriodicConfigDto, PeriodicGranularity,
    PeriodicNoteConfigDto, ProblemCode, ProblemDetails, QueryResultDto, RecoveryConfigDto,
    RenameOutcomeDto, RenamePlanDto, RenameRewriteDto, ResolveConflictRequest, ResolveLinkResponse,
    ResolvedTargetKind, RestoredPathDto, Revision, SaveNoteRequest, SaveNoteResult, SavedTabDto,
    SearchQueryMatchDto, ServerEvent, TabViewMode, TableLayoutsDto, TemplateSummaryDto,
    TemplatesConfigDto, TrashEntryDto, TrashReceipt, TrashReceiptId, TrashRestoreResult,
    TreeFileItemDto, UniqueConfigDto, UniqueNoteMode, UniqueNoteRequest, UniqueNoteResponse,
    VaultCollabSettings, VaultConfigDto, VaultIdentity, VaultPath, VaultSettingsDto,
    VaultSettingsPatch, VaultStatusDto, VaultTreeDto, WorkspaceEntryDto, WorkspaceLayoutDto,
    WorkspaceListDto,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const PAGED_THRESHOLD_BYTES: u64 = 262_144;
const PREVIEW_BYTES: usize = 16_384;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredTrashItem {
    original_path: VaultPath,
    kind: EntryKind,
    bytes: u64,
    storage_name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredTrashManifest {
    trash_id: TrashReceiptId,
    trashed_at: DateTime<Utc>,
    items: Vec<StoredTrashItem>,
}

type EventSubscribers = Arc<Mutex<Vec<async_channel::Sender<Result<EventEnvelope, ClientError>>>>>;

/// Mode 1 (Local Embedded) implementation of [`VaultBackend`].
pub struct LocalVaultBackend {
    identity: VaultIdentity,
    root: PathBuf,
    vault_state_dir: PathBuf,
    trash_dir: PathBuf,
    vault: Arc<RwLock<Vault>>,
    settings: Arc<RwLock<VaultSettingsDto>>,
    recovery_cfg: Arc<RwLock<RecoveryConfigDto>>,
    history: LocalHistoryClient,
    assets: Arc<LocalAssetProvider>,
    pending_plans: Mutex<HashMap<String, RenamePlan>>,
    pending_link_updates: Mutex<HashMap<String, LinkUpdates>>,
    event_subscribers: EventSubscribers,
    event_seq: Arc<AtomicU64>,
    token_seq: AtomicU64,
}

impl LocalVaultBackend {
    pub(crate) fn open(
        identity: VaultIdentity,
        root: PathBuf,
        state_dir: PathBuf,
        assets: Arc<LocalAssetProvider>,
    ) -> Result<Self, ClientError> {
        let vault = Vault::open(&root).map_err(ClientError::from_local_error)?;
        let vault_arc = Arc::new(RwLock::new(vault));
        let vault_state_dir = state_dir.join("vault-state").join(identity.id.as_str());
        let trash_dir = state_dir.join("local-trash").join(identity.id.as_str());
        let recovery_db = state_dir
            .join("recovery")
            .join(format!("{}.redb", identity.id.as_str()));

        let initial_settings = load_or_seed_settings(&root, &vault_state_dir)?;
        let recovery_cfg = Arc::new(RwLock::new(initial_settings.recovery_config));
        let settings = Arc::new(RwLock::new(initial_settings));

        let settings_dir_clone = vault_state_dir.clone();
        let settings_arc_clone = Arc::clone(&settings);
        let settings_saver = Arc::new(move |cfg: RecoveryConfigDto| -> Result<(), ClientError> {
            let mut guard = settings_arc_clone
                .write()
                .unwrap_or_else(|e| e.into_inner());
            guard.recovery_config = cfg;
            save_settings_file(&settings_dir_clone, &mut guard)
        });

        let root_for_reader = root.clone();
        let note_reader = Arc::new(
            move |path: &VaultPath| -> Result<NoteDocumentDto, ClientError> {
                read_note_from_disk(&root_for_reader, path)
            },
        );

        let history = LocalHistoryClient::new(
            recovery_db,
            Arc::clone(&vault_arc),
            Arc::clone(&recovery_cfg),
            settings_saver,
            note_reader,
        );

        Ok(Self {
            identity,
            root,
            vault_state_dir,
            trash_dir,
            vault: vault_arc,
            settings,
            recovery_cfg,
            history,
            assets,
            pending_plans: Mutex::new(HashMap::new()),
            pending_link_updates: Mutex::new(HashMap::new()),
            event_subscribers: Arc::new(Mutex::new(Vec::new())),
            event_seq: Arc::new(AtomicU64::new(1)),
            token_seq: AtomicU64::new(1),
        })
    }

    fn next_token(&self, prefix: &str) -> String {
        let id = self.token_seq.fetch_add(1, Ordering::Relaxed);
        format!("{prefix}_{id}_{:08x}", fastrand::u32(..))
    }

    fn emit_event(&self, event: ServerEvent, mutation_id: Option<MutationId>) {
        let vault_revision = self
            .vault
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .revision();
        let seq = self.event_seq.fetch_add(1, Ordering::Relaxed);
        let envelope = EventEnvelope {
            id: seq.to_string(),
            event,
            vault_id: self.identity.id.clone(),
            vault_revision,
            timestamp: Utc::now(),
            mutation_id,
        };
        let mut subs = self
            .event_subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        subs.retain(|tx| tx.try_send(Ok(envelope.clone())).is_ok());
    }

    fn refresh_vault_locked(&self) -> Result<(), ClientError> {
        let fresh = Vault::open(&self.root).map_err(ClientError::from_local_error)?;
        *self.vault.write().unwrap_or_else(|e| e.into_inner()) = fresh;
        Ok(())
    }

    fn bookmarks_path(&self) -> PathBuf {
        self.vault_state_dir.join("bookmarks.json")
    }

    fn explorer_order_path(&self) -> PathBuf {
        self.vault_state_dir.join("explorer-order.json")
    }

    fn workspaces_path(&self) -> PathBuf {
        self.vault_state_dir.join("workspaces.json")
    }

    fn table_layouts_path(&self) -> PathBuf {
        self.vault_state_dir.join("table-layouts.json")
    }

    fn load_bookmarks_items(&self) -> Result<(Vec<BookmarkItemDto>, Revision), ClientError> {
        let path = self.bookmarks_path();
        if !path.exists() {
            return Ok((Vec::new(), sha256_revision(b"[]")));
        }
        let raw = fs::read(&path)?;
        let items: Vec<BookmarkItemDto> = serde_json::from_slice(&raw)?;
        Ok((items, sha256_revision(&raw)))
    }

    fn save_bookmarks_items(
        &self,
        items: Vec<BookmarkItemDto>,
    ) -> Result<BookmarksDto, ClientError> {
        let serialized = serde_json::to_vec_pretty(&items)?;
        atomic_write_state(&self.bookmarks_path(), &serialized)?;
        self.emit_event(ServerEvent::BookmarksUpdated, None);
        Ok(BookmarksDto {
            revision: sha256_revision(&serialized),
            items,
        })
    }

    fn core_note_aids_config(&self) -> note_aids::Config {
        let settings = self.settings.read().unwrap_or_else(|e| e.into_inner());
        dto_to_core_note_aids(&settings.note_aids)
    }

    fn save_note_inner(&self, req: SaveNoteRequest) -> Result<SaveNoteResult, ClientError> {
        let path = req.path.ok_or_else(|| {
            ClientError::from_problem(ProblemDetails::invalid_request(
                "SaveNoteRequest.path is required.",
            ))
        })?;
        if req.content.as_bytes().contains(&0) {
            return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                "Note content must not contain NUL bytes.",
            )));
        }

        let rel = Path::new(path.as_str());
        if !vault::is_text_document(rel) {
            return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                "Choose a supported Markdown, text, or source-code file.",
            )));
        }

        let absolute = safe_vault_target_path(&self.root, rel, true)?;
        let existing_bytes = match fs::symlink_metadata(&absolute) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                        "Cannot write over a symlink or non-regular file.",
                    )));
                }
                Some((fs::read(&absolute)?, meta))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(ClientError::from(e)),
        };

        let mut conflict_copy_of: Option<VaultPath> = None;
        let final_path: VaultPath;
        let final_absolute: PathBuf;
        let created: bool;

        match (&req.expected_revision, &existing_bytes) {
            (None, Some((disk_bytes, meta))) => match req.on_conflict {
                ConflictResolution::Fail => {
                    return Err(build_revision_mismatch_error(
                        "A note already exists at this path.",
                        disk_bytes,
                        meta,
                    ));
                }
                ConflictResolution::Copy => {
                    let (copy_vp, copy_abs) = next_conflict_copy_path(&self.root, &path)?;
                    atomic_write_new(&copy_abs, req.content.as_bytes())?;
                    conflict_copy_of = Some(path.clone());
                    final_path = copy_vp;
                    final_absolute = copy_abs;
                    created = true;
                }
                ConflictResolution::Overwrite => {
                    atomic_replace_checked(
                        &absolute,
                        disk_bytes,
                        req.content.as_bytes(),
                        Some(meta.permissions()),
                    )?;
                    final_path = path.clone();
                    final_absolute = absolute;
                    created = false;
                }
            },
            (None, None) => {
                atomic_write_new(&absolute, req.content.as_bytes())?;
                final_path = path.clone();
                final_absolute = absolute;
                created = true;
            }
            (Some(_expected), None) => match req.on_conflict {
                ConflictResolution::Fail => {
                    return Err(ClientError::from_problem(ProblemDetails::not_found(
                        format!("Note '{path}' no longer exists on disk."),
                    )));
                }
                ConflictResolution::Copy | ConflictResolution::Overwrite => {
                    atomic_write_new(&absolute, req.content.as_bytes())?;
                    final_path = path.clone();
                    final_absolute = absolute;
                    created = true;
                }
            },
            (Some(expected), Some((disk_bytes, meta))) => {
                let current_rev = sha256_revision(disk_bytes);
                if &current_rev != expected {
                    match req.on_conflict {
                        ConflictResolution::Fail => {
                            return Err(build_revision_mismatch_error(
                                "This note changed outside Rustidian. Nothing was overwritten.",
                                disk_bytes,
                                meta,
                            ));
                        }
                        ConflictResolution::Copy => {
                            let (copy_vp, copy_abs) = next_conflict_copy_path(&self.root, &path)?;
                            atomic_write_new(&copy_abs, req.content.as_bytes())?;
                            conflict_copy_of = Some(path.clone());
                            final_path = copy_vp;
                            final_absolute = copy_abs;
                            created = true;
                        }
                        ConflictResolution::Overwrite => {
                            atomic_replace_checked(
                                &absolute,
                                disk_bytes,
                                req.content.as_bytes(),
                                Some(meta.permissions()),
                            )?;
                            final_path = path.clone();
                            final_absolute = absolute;
                            created = false;
                        }
                    }
                } else {
                    atomic_replace_checked(
                        &absolute,
                        disk_bytes,
                        req.content.as_bytes(),
                        Some(meta.permissions()),
                    )?;
                    final_path = path.clone();
                    final_absolute = absolute;
                    created = false;
                }
            }
        }

        // Update in-memory vault index cleanly without full re-walk.
        let mut doc = Document::new(PathBuf::from(final_path.as_str()));
        doc.text.clone_from(&req.content);
        {
            let mut vault = self.vault.write().unwrap_or_else(|e| e.into_inner());
            vault.commit_save(&mut doc, req.content.clone());
            // Ensure any newly created parent folders appear in `vault.folders`.
            let mut cur = final_path.parent();
            let mut added_folder = false;
            while let Some(folder) = cur {
                if folder.is_root() {
                    break;
                }
                let pb = PathBuf::from(folder.as_str());
                if !vault.folders.contains(&pb) {
                    vault.folders.push(pb);
                    added_folder = true;
                }
                cur = folder.parent();
            }
            if added_folder {
                vault.folders.sort();
                vault.folders.dedup();
            }
        }

        let sha256 = sha256_hex(req.content.as_bytes());
        let revision = Revision::new(format!("sha256:{sha256}"));
        let timestamps = file_timestamps(&final_absolute);
        let modified_at = timestamps
            .modified_ms
            .and_then(DateTime::<Utc>::from_timestamp_millis)
            .unwrap_or_else(Utc::now);
        let analyzed = metadata::analyze(&req.content);
        self.emit_event(
            ServerEvent::NoteUpserted {
                path: final_path.clone(),
                revision: revision.clone(),
                timestamps,
                aliases: analyzed.aliases,
                tags: analyzed.tags,
            },
            req.mutation_id,
        );

        Ok(SaveNoteResult {
            path: final_path,
            revision,
            sha256,
            bytes: req.content.len() as u64,
            modified_at,
            created,
            conflict_copy_of,
            snapshot_version_id: None,
        })
    }
}

impl VaultBackend for LocalVaultBackend {
    fn identity(&self) -> &VaultIdentity {
        &self.identity
    }

    fn start_sync(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<SyncStream, ClientError>> {
        let (tx, rx) = async_channel::unbounded();
        let root = self.root.clone();
        let identity = self.identity.clone();
        let vault_lock = Arc::clone(&self.vault);

        let spawn_result = std::thread::Builder::new()
            .name("rustidian-sync".into())
            .spawn(move || {
                if cancel.is_cancelled() {
                    let _ = tx.send_blocking(Err(ClientError::Cancelled));
                    return;
                }
                let cancel_flag = cancel.clone();
                let listing =
                    match Vault::list_cancellable(&root, false, move || cancel_flag.is_cancelled())
                    {
                        Ok(listing) => listing,
                        Err(err) => {
                            let _ = tx.send_blocking(Err(ClientError::from_local_error(err)));
                            return;
                        }
                    };
                if cancel.is_cancelled() {
                    let _ = tx.send_blocking(Err(ClientError::Cancelled));
                    return;
                }

                let phase1_vault = Vault::from_listing(&listing);
                let total = listing.notes.len();
                let phase1_snapshot = Arc::new(VaultSnapshot::from_local_vault(
                    identity.clone(),
                    &phase1_vault,
                ));
                if tx
                    .send_blocking(Ok(SyncUpdate::Phase1(phase1_snapshot)))
                    .is_err()
                {
                    return;
                }

                let progress = Arc::new(IndexProgress::new());
                progress.set_total(total);
                let previous = vault_lock.read().unwrap_or_else(|e| e.into_inner()).clone();
                let cancel_flag = cancel.clone();
                let indexed = match Vault::open_with_snapshot_progress(
                    &root,
                    false,
                    &previous.notes,
                    move || cancel_flag.is_cancelled(),
                    Some(&progress),
                ) {
                    Ok(v) => v,
                    Err(err) => {
                        let _ = tx.send_blocking(Err(ClientError::from_local_error(err)));
                        return;
                    }
                };

                if cancel.is_cancelled() {
                    let _ = tx.send_blocking(Err(ClientError::Cancelled));
                    return;
                }
                let _ = tx.send_blocking(Ok(SyncUpdate::Progress {
                    indexed: progress.processed().max(total),
                    total,
                }));

                let complete_snapshot =
                    Arc::new(VaultSnapshot::from_local_vault(identity, &indexed));
                *vault_lock.write().unwrap_or_else(|e| e.into_inner()) = indexed;
                let _ = tx.send_blocking(Ok(SyncUpdate::Complete(complete_snapshot)));
            });

        Box::pin(async move {
            spawn_result.map_err(|e| ClientError::Io(format!("cannot spawn sync thread: {e}")))?;
            Ok(SyncStream::new(rx))
        })
    }

    fn subscribe_events(
        &self,
        _last_event_id: Option<&str>,
    ) -> BoxFuture<'_, Result<EventStream, ClientError>> {
        let (tx, rx) = async_channel::unbounded();
        self.event_subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(tx.clone());

        let root = self.root.clone();
        let vault_id = self.identity.id.clone();
        let vault_lock = Arc::clone(&self.vault);
        let event_seq = Arc::clone(&self.event_seq);
        let folders: Vec<PathBuf> = self
            .vault
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .folders
            .clone();

        // Spawn a lightweight OS notify watcher thread mapping disk changes to ServerEvent.
        let _ = std::thread::Builder::new()
            .name("rustidian-watch".into())
            .spawn(move || {
                let (notify_tx, notify_rx) = std::sync::mpsc::channel::<Vec<PathBuf>>();
                let mut watch = match watcher::Watch::new(
                    &root,
                    move |result: notify::Result<notify::Event>| {
                        if let Ok(ev) = result {
                            let _ = notify_tx.send(ev.paths);
                        }
                    },
                ) {
                    Ok(w) => w,
                    Err(_) => return,
                };
                let _ = watch.update(&folders, || false);

                while let Ok(first_paths) = notify_rx.recv() {
                    if tx.is_closed() {
                        break;
                    }
                    // Coalesce burst events in a 150ms debounce window.
                    let mut paths = first_paths;
                    let deadline = std::time::Instant::now() + Duration::from_millis(150);
                    while let Some(rem) = deadline.checked_duration_since(std::time::Instant::now())
                    {
                        match notify_rx.recv_timeout(rem) {
                            Ok(more) => paths.extend(more),
                            Err(_) => break,
                        }
                    }
                    paths.sort();
                    paths.dedup();
                    let vault_rev = vault_lock
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .revision();
                    for abs in paths {
                        let Ok(rel) = abs.strip_prefix(&root) else {
                            continue;
                        };
                        if vault::is_ignored_path(rel) {
                            if rel.starts_with(".obsidian") {
                                let seq = event_seq.fetch_add(1, Ordering::Relaxed);
                                let env = EventEnvelope {
                                    id: seq.to_string(),
                                    event: ServerEvent::ConfigChanged,
                                    vault_id: vault_id.clone(),
                                    vault_revision: vault_rev,
                                    timestamp: Utc::now(),
                                    mutation_id: None,
                                };
                                if tx.send_blocking(Ok(env)).is_err() {
                                    return;
                                }
                            }
                            continue;
                        }
                        let Some(vp) = path_to_vault_path(rel) else {
                            continue;
                        };
                        let ev = match fs::symlink_metadata(&abs) {
                            Ok(meta) if meta.is_dir() => ServerEvent::FolderCreated { path: vp },
                            Ok(meta) if meta.is_file() && vault::is_text_document(rel) => {
                                if let Ok(bytes) = fs::read(&abs) {
                                    let text = String::from_utf8_lossy(&bytes);
                                    let analyzed = metadata::analyze(&text);
                                    ServerEvent::NoteUpserted {
                                        path: vp,
                                        revision: sha256_revision(&bytes),
                                        timestamps: meta_to_timestamps(&meta),
                                        aliases: analyzed.aliases,
                                        tags: analyzed.tags,
                                    }
                                } else {
                                    continue;
                                }
                            }
                            Ok(meta) if meta.is_file() => {
                                if let Ok(bytes) = fs::read(&abs) {
                                    ServerEvent::AttachmentUpserted {
                                        path: vp,
                                        revision: sha256_revision(&bytes),
                                        timestamps: meta_to_timestamps(&meta),
                                    }
                                } else {
                                    continue;
                                }
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                                if vault::is_text_document(rel) {
                                    ServerEvent::NoteDeleted { path: vp }
                                } else {
                                    ServerEvent::AttachmentDeleted { path: vp }
                                }
                            }
                            _ => continue,
                        };
                        let seq = event_seq.fetch_add(1, Ordering::Relaxed);
                        let env = EventEnvelope {
                            id: seq.to_string(),
                            event: ev,
                            vault_id: vault_id.clone(),
                            vault_revision: vault_rev,
                            timestamp: Utc::now(),
                            mutation_id: None,
                        };
                        if tx.send_blocking(Ok(env)).is_err() {
                            return;
                        }
                    }
                }
            });

        Box::pin(async move { Ok(EventStream::new(rx)) })
    }

    fn vault_status(&self) -> BoxFuture<'_, Result<VaultStatusDto, ClientError>> {
        let dto = {
            let vault = self.vault.read().unwrap_or_else(|e| e.into_inner());
            VaultStatusDto {
                vault_id: self.identity.id.clone(),
                revision: vault.revision(),
                content_indexed: vault.content_indexed(),
                indexing: false,
                processed: vault.notes.len() as u64,
                total: vault.notes.len() as u64,
                index_time_ms: Some(vault.index_time.as_millis() as u64),
                busy_notes: vault
                    .busy_notes()
                    .iter()
                    .filter_map(|p| path_to_vault_path(p))
                    .collect(),
                warnings: vault.warnings.clone(),
            }
        };
        Box::pin(async move { Ok(dto) })
    }

    fn reindex(&self, _force: bool) -> BoxFuture<'_, Result<VaultStatusDto, ClientError>> {
        let result = (|| -> Result<VaultStatusDto, ClientError> {
            self.refresh_vault_locked()?;
            self.emit_event(ServerEvent::VaultReindexed, None);
            let vault = self.vault.read().unwrap_or_else(|e| e.into_inner());
            Ok(VaultStatusDto {
                vault_id: self.identity.id.clone(),
                revision: vault.revision(),
                content_indexed: vault.content_indexed(),
                indexing: false,
                processed: vault.notes.len() as u64,
                total: vault.notes.len() as u64,
                index_time_ms: Some(vault.index_time.as_millis() as u64),
                busy_notes: vault
                    .busy_notes()
                    .iter()
                    .filter_map(|p| path_to_vault_path(p))
                    .collect(),
                warnings: vault.warnings.clone(),
            })
        })();
        Box::pin(async move { result })
    }

    fn vault_tree(&self) -> BoxFuture<'_, Result<VaultTreeDto, ClientError>> {
        let result = {
            let vault = self.vault.read().unwrap_or_else(|e| e.into_inner());
            let mut notes = Vec::with_capacity(vault.notes.len());
            for note in &vault.notes {
                let Some(vp) = path_to_vault_path(&note.path) else {
                    continue;
                };
                let abs = self.root.join(&note.path);
                let ts = file_timestamps(&abs);
                notes.push(TreeFileItemDto {
                    path: vp,
                    bytes: note.text.len() as u64,
                    revision: vault
                        .content_indexed()
                        .then(|| sha256_revision(note.text.as_bytes())),
                    modified_at: ts
                        .modified_ms
                        .and_then(DateTime::<Utc>::from_timestamp_millis),
                    created_at: ts
                        .created_ms
                        .and_then(DateTime::<Utc>::from_timestamp_millis),
                });
            }
            let mut attachments = Vec::with_capacity(vault.attachments.len());
            for att in &vault.attachments {
                let Some(vp) = path_to_vault_path(att) else {
                    continue;
                };
                let abs = self.root.join(att);
                let ts = file_timestamps(&abs);
                attachments.push(TreeFileItemDto {
                    path: vp,
                    bytes: ts.size_bytes,
                    revision: None,
                    modified_at: ts
                        .modified_ms
                        .and_then(DateTime::<Utc>::from_timestamp_millis),
                    created_at: ts
                        .created_ms
                        .and_then(DateTime::<Utc>::from_timestamp_millis),
                });
            }
            let folders = vault
                .folders
                .iter()
                .filter_map(|p| path_to_vault_path(p))
                .collect();
            Ok(VaultTreeDto {
                vault_id: self.identity.id.clone(),
                loose: false,
                revision: vault.revision(),
                notes,
                attachments,
                folders,
                warnings: vault.warnings.clone(),
            })
        };
        Box::pin(async move { result })
    }

    fn list_notes(
        &self,
        filter: NoteListFilter,
    ) -> BoxFuture<'_, Result<PaginatedResponse<NoteSummary>, ClientError>> {
        let result = {
            let vault = self.vault.read().unwrap_or_else(|e| e.into_inner());
            let mut items = Vec::new();
            for note in &vault.notes {
                let Some(vp) = path_to_vault_path(&note.path) else {
                    continue;
                };
                if let Some(prefix) = &filter.prefix
                    && !prefix.is_root()
                    && !vp.as_str().starts_with(prefix.as_str())
                {
                    continue;
                }
                if let Some(tag) = &filter.tag {
                    let wanted = tag.trim_start_matches('#').to_lowercase();
                    if !note
                        .tags
                        .iter()
                        .any(|t| t.trim_start_matches('#').to_lowercase() == wanted)
                    {
                        continue;
                    }
                }
                let abs = self.root.join(&note.path);
                let ts = file_timestamps(&abs);
                let sha = sha256_hex(note.text.as_bytes());
                items.push(NoteSummary {
                    path: vp,
                    title: note.title(),
                    aliases: note.aliases.clone(),
                    tags: note.tags.clone(),
                    revision: Revision::new(format!("sha256:{sha}")),
                    sha256: Some(sha),
                    bytes: note.text.len() as u64,
                    modified_at: ts
                        .modified_ms
                        .and_then(DateTime::<Utc>::from_timestamp_millis)
                        .unwrap_or_else(Utc::now),
                    created_at: ts
                        .created_ms
                        .and_then(DateTime::<Utc>::from_timestamp_millis),
                    paged: (note.text.len() as u64) > PAGED_THRESHOLD_BYTES,
                });
            }
            let offset = filter
                .cursor
                .as_deref()
                .and_then(|c| c.parse::<usize>().ok())
                .unwrap_or(0);
            let limit = filter.limit.unwrap_or(500).max(1) as usize;
            let slice: Vec<_> = items.into_iter().skip(offset).collect();
            let next_cursor = if slice.len() > limit {
                Some((offset + limit).to_string())
            } else {
                None
            };
            Ok(PaginatedResponse {
                items: slice.into_iter().take(limit).collect(),
                next_cursor,
            })
        };
        Box::pin(async move { result })
    }

    fn read_note(&self, path: &VaultPath) -> BoxFuture<'_, Result<NoteDocumentDto, ClientError>> {
        let result = read_note_from_disk(&self.root, path);
        Box::pin(async move { result })
    }

    fn read_note_paged(
        &self,
        path: &VaultPath,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<PagedNoteStream, ClientError>> {
        let (tx, rx) = async_channel::unbounded();
        let root = self.root.clone();
        let path_owned = path.clone();

        let spawn_result = std::thread::Builder::new()
            .name("rustidian-paged".into())
            .spawn(move || {
                if cancel.is_cancelled() {
                    let _ = tx.send_blocking(Err(ClientError::Cancelled));
                    return;
                }
                let abs = match safe_existing_file(&root, Path::new(path_owned.as_str())) {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = tx.send_blocking(Err(e));
                        return;
                    }
                };
                let total_bytes = fs::symlink_metadata(&abs).map(|m| m.len()).unwrap_or(0);
                if total_bytes > PAGED_THRESHOLD_BYTES {
                    use std::io::Read;
                    if let Ok(mut file) = fs::File::open(&abs) {
                        let mut buf = vec![0u8; PREVIEW_BYTES];
                        if let Ok(n) = file.read(&mut buf) {
                            buf.truncate(n);
                            // Trim trailing incomplete UTF-8 sequence cleanly.
                            while !buf.is_empty() && std::str::from_utf8(&buf).is_err() {
                                buf.pop();
                            }
                            if let Ok(preview) = String::from_utf8(buf)
                                && tx
                                    .send_blocking(Ok(PagedNoteChunk::Preview {
                                        text: preview,
                                        total_bytes,
                                    }))
                                    .is_err()
                            {
                                return;
                            }
                        }
                    }
                }
                if cancel.is_cancelled() {
                    let _ = tx.send_blocking(Err(ClientError::Cancelled));
                    return;
                }
                let doc = read_note_from_disk(&root, &path_owned);
                let _ = tx.send_blocking(doc.map(|d| PagedNoteChunk::Complete(Box::new(d))));
            });

        Box::pin(async move {
            spawn_result.map_err(|e| ClientError::Io(format!("cannot spawn paged reader: {e}")))?;
            Ok(PagedNoteStream::new(rx))
        })
    }

    fn save_note(
        &self,
        req: SaveNoteRequest,
    ) -> BoxFuture<'_, Result<SaveNoteResult, ClientError>> {
        let result = self.save_note_inner(req);
        Box::pin(async move { result })
    }

    fn patch_note(
        &self,
        req: NotePatchRequest,
    ) -> BoxFuture<'_, Result<NotePatchResponse, ClientError>> {
        let result = (|| -> Result<NotePatchResponse, ClientError> {
            let path = req.path.ok_or_else(|| {
                ClientError::from_problem(ProblemDetails::invalid_request(
                    "NotePatchRequest.path is required.",
                ))
            })?;
            if req.edits.is_some() && req.three_way_text.is_some() {
                return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                    "Specify either 'edits' or 'three_way_text', not both.",
                )));
            }
            let current = read_note_from_disk(&self.root, &path)?;
            if current.revision != req.base_revision {
                let abs = safe_existing_file(&self.root, Path::new(path.as_str()))?;
                let meta = fs::symlink_metadata(&abs)?;
                return Err(build_revision_mismatch_error(
                    "Note revision changed before patch could be applied.",
                    current.content.as_bytes(),
                    &meta,
                ));
            }
            let (new_content, applied_edits) = if let Some(edits) = req.edits {
                let updated = apply_byte_range_edits(&current.content, &edits)?;
                (updated, edits.len() as u32)
            } else if let Some(three_way) = req.three_way_text {
                (three_way, 1)
            } else {
                return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                    "NotePatchRequest must provide either 'edits' or 'three_way_text'.",
                )));
            };

            let saved = self.save_note_inner(SaveNoteRequest {
                path: Some(path),
                content: new_content,
                expected_revision: Some(req.base_revision),
                on_conflict: ConflictResolution::Fail,
                mutation_id: req.mutation_id,
                lock_id: req.lock_id,
            })?;
            Ok(NotePatchResponse {
                path: saved.path,
                revision: saved.revision,
                sha256: saved.sha256,
                bytes: saved.bytes,
                modified_at: saved.modified_at,
                merged_into_collab: false,
                applied_edits,
            })
        })();
        Box::pin(async move { result })
    }

    fn resolve_conflict(
        &self,
        req: ResolveConflictRequest,
    ) -> BoxFuture<'_, Result<NoteDocumentDto, ClientError>> {
        let result = (|| -> Result<NoteDocumentDto, ClientError> {
            let expected_revision = match req.resolution {
                ConflictResolution::Overwrite => read_note_from_disk(&self.root, &req.path)
                    .ok()
                    .map(|d| d.revision),
                ConflictResolution::Copy => Some(Revision::new("__force_copy__")),
                ConflictResolution::Fail => {
                    return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                        "ResolveConflictRequest.resolution must be 'copy' or 'overwrite'.",
                    )));
                }
            };
            let saved = self.save_note_inner(SaveNoteRequest {
                path: Some(req.path),
                content: req.content,
                expected_revision,
                on_conflict: req.resolution,
                mutation_id: req.mutation_id,
                lock_id: None,
            })?;
            read_note_from_disk(&self.root, &saved.path)
        })();
        Box::pin(async move { result })
    }

    fn create_note(
        &self,
        req: CreateNoteRequest,
    ) -> BoxFuture<'_, Result<NoteDocumentDto, ClientError>> {
        let result = (|| -> Result<NoteDocumentDto, ClientError> {
            if let Some(path) = req.path {
                let saved = self.save_note_inner(SaveNoteRequest {
                    path: Some(path),
                    content: req.content,
                    expected_revision: None,
                    on_conflict: req.on_conflict,
                    mutation_id: None,
                    lock_id: None,
                })?;
                return read_note_from_disk(&self.root, &saved.path);
            }
            let folder = req.folder.unwrap_or_else(VaultPath::root);
            let created_vp = {
                let mut vault = self.vault.write().unwrap_or_else(|e| e.into_inner());
                let doc = vault
                    .create_untitled_in(Path::new(folder.as_str()))
                    .map_err(ClientError::from_local_error)?;
                path_to_vault_path(&doc.path)
                    .ok_or_else(|| ClientError::Protocol("created note path invalid".into()))?
            };
            if !req.content.is_empty() {
                let cur = read_note_from_disk(&self.root, &created_vp)?;
                self.save_note_inner(SaveNoteRequest {
                    path: Some(created_vp.clone()),
                    content: req.content,
                    expected_revision: Some(cur.revision),
                    on_conflict: ConflictResolution::Fail,
                    mutation_id: None,
                    lock_id: None,
                })?;
            }
            read_note_from_disk(&self.root, &created_vp)
        })();
        Box::pin(async move { result })
    }

    fn duplicate_note(&self, path: &VaultPath) -> BoxFuture<'_, Result<VaultPath, ClientError>> {
        let result = (|| -> Result<VaultPath, ClientError> {
            let mut vault = self.vault.write().unwrap_or_else(|e| e.into_inner());
            let duplicated = vault
                .duplicate_file(Path::new(path.as_str()))
                .map_err(ClientError::from_local_error)?;
            path_to_vault_path(&duplicated)
                .ok_or_else(|| ClientError::Protocol("duplicated note path invalid".into()))
        })();
        Box::pin(async move { result })
    }

    fn import_html(
        &self,
        req: ImportHtmlRequest,
    ) -> BoxFuture<'_, Result<NoteDocumentDto, ClientError>> {
        let result = (|| -> Result<NoteDocumentDto, ClientError> {
            let markdown =
                html_import::convert(&req.html).map_err(ClientError::from_local_error)?;
            let folder = req.folder.unwrap_or_else(VaultPath::root);
            let stem = req
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Imported HTML");
            let safe_stem: String = stem
                .chars()
                .map(|c| {
                    if matches!(c, '/' | '\\' | '\0') {
                        '-'
                    } else {
                        c
                    }
                })
                .collect();
            let base_name = if safe_stem.ends_with(".md") {
                safe_stem
            } else {
                format!("{safe_stem}.md")
            };
            let target = next_unused_path(&self.root, &folder, &base_name)?;
            let saved = self.save_note_inner(SaveNoteRequest {
                path: Some(target),
                content: markdown,
                expected_revision: None,
                on_conflict: ConflictResolution::Fail,
                mutation_id: None,
                lock_id: None,
            })?;
            read_note_from_disk(&self.root, &saved.path)
        })();
        Box::pin(async move { result })
    }

    fn note_outline(&self, path: &VaultPath) -> BoxFuture<'_, Result<NoteOutlineDto, ClientError>> {
        let result = (|| -> Result<NoteOutlineDto, ClientError> {
            let doc = read_note_from_disk(&self.root, path)?;
            let headings = structure::outline(&doc.content)
                .into_iter()
                .map(|h| {
                    let byte_off = char_index_to_byte(&doc.content, h.character);
                    let line = byte_to_line_1based(&doc.content, byte_off);
                    HeadingDto {
                        level: h.level as u8,
                        title: h.title,
                        character: h.character,
                        line: Some(line),
                    }
                })
                .collect();
            Ok(NoteOutlineDto {
                path: doc.path,
                revision: doc.revision,
                headings,
            })
        })();
        Box::pin(async move { result })
    }

    fn note_blocks(
        &self,
        path: &VaultPath,
        fragment: Option<&str>,
    ) -> BoxFuture<'_, Result<NoteBlocksDto, ClientError>> {
        let fragment_owned = fragment.map(ToOwned::to_owned);
        let result = (|| -> Result<NoteBlocksDto, ClientError> {
            let doc = read_note_from_disk(&self.root, path)?;
            let blocks = structure::blocks(&doc.content)
                .into_iter()
                .map(|b| BlockDto {
                    start: b.range.start,
                    end: b.range.end,
                    text: b.text,
                    label: b.label,
                    id: b.id,
                })
                .collect::<Vec<_>>();
            let matched_fragment = fragment_owned.and_then(|frag| {
                let anchor_char = structure::find_anchor(&doc.content, &frag)?;
                let start = char_index_to_byte(&doc.content, anchor_char);
                let line = byte_to_line_1based(&doc.content, start);
                let kind = if frag.starts_with('^') {
                    MatchedFragmentKind::Block
                } else {
                    MatchedFragmentKind::Heading
                };
                Some(MatchedFragmentDto {
                    fragment: frag,
                    kind,
                    start,
                    end: start,
                    line,
                })
            });
            Ok(NoteBlocksDto {
                path: doc.path,
                revision: doc.revision,
                blocks,
                matched_fragment,
            })
        })();
        Box::pin(async move { result })
    }

    fn note_links(&self, path: &VaultPath) -> BoxFuture<'_, Result<NoteLinksDto, ClientError>> {
        let result = (|| -> Result<NoteLinksDto, ClientError> {
            let doc = read_note_from_disk(&self.root, path)?;
            let vault = self.vault.read().unwrap_or_else(|e| e.into_inner());
            let from = Path::new(path.as_str());
            let mut links = Vec::new();

            for (range, target) in vault::wiki_spans(&doc.content) {
                let raw = doc.content[range.clone()].to_owned();
                let embed = range.start > 0 && doc.content.as_bytes()[range.start - 1] == b'!';
                let (dest_part, display) = match target.split_once('|') {
                    Some((d, alias)) => (d, Some(alias.to_owned())),
                    None => (target.as_str(), None),
                };
                let (clean_target, fragment) = match dest_part.split_once('#') {
                    Some((t, f)) => (t.trim().to_owned(), Some(f.to_owned())),
                    None => (dest_part.trim().to_owned(), None),
                };
                let resolved = vault.resolve_destination(from, &target);
                let (resolved_path, resolved_kind) =
                    match resolved.and_then(|p| path_to_vault_path(&p)) {
                        Some(vp) => {
                            let kind = if vault::is_text_document(Path::new(vp.as_str())) {
                                ResolvedTargetKind::Note
                            } else {
                                ResolvedTargetKind::Attachment
                            };
                            (Some(vp), Some(kind))
                        }
                        None => (None, Some(ResolvedTargetKind::Unresolved)),
                    };
                links.push(OutgoingLinkDto {
                    raw,
                    target: clean_target,
                    fragment,
                    display,
                    kind: LinkKind::Wikilink,
                    embed,
                    resolved_path,
                    resolved_kind,
                    start: range.start,
                    end: range.end,
                    line: byte_to_line_1based(&doc.content, range.start),
                });
            }

            Ok(NoteLinksDto {
                path: doc.path,
                revision: doc.revision,
                links,
            })
        })();
        Box::pin(async move { result })
    }

    fn note_backlinks(&self, path: &VaultPath) -> BoxFuture<'_, Result<BacklinksDto, ClientError>> {
        let path_owned = path.clone();
        let result = {
            let vault = self.vault.read().unwrap_or_else(|e| e.into_inner());
            let mentions = vault
                .backlink_mentions(Path::new(path_owned.as_str()), &[])
                .into_iter()
                .filter_map(|m| {
                    let vp = path_to_vault_path(&m.path)?;
                    Some(LinkedMentionDto {
                        path: vp,
                        start: m.range.start,
                        end: m.range.end,
                        line: m.line,
                        before: m.before,
                        link: m.link,
                        after: m.after,
                    })
                })
                .collect();
            Ok(BacklinksDto {
                path: path_owned,
                backlinks: mentions,
            })
        };
        Box::pin(async move { result })
    }

    fn note_properties(
        &self,
        path: &VaultPath,
    ) -> BoxFuture<'_, Result<NotePropertiesDto, ClientError>> {
        let result = (|| -> Result<NotePropertiesDto, ClientError> {
            let doc = read_note_from_disk(&self.root, path)?;
            let fm = metadata::frontmatter(&doc.content).map_err(ClientError::from_local_error)?;
            let (has_frontmatter, frontmatter_range, properties) = match fm {
                Some(fm) => (
                    true,
                    Some(ByteRangeDto {
                        start: fm.range.start,
                        end: fm.range.end,
                    }),
                    fm.values.into_iter().collect(),
                ),
                None => (false, None, BTreeMap::new()),
            };
            Ok(NotePropertiesDto {
                path: doc.path,
                revision: doc.revision,
                has_frontmatter,
                frontmatter_range,
                properties,
            })
        })();
        Box::pin(async move { result })
    }

    fn patch_note_property(
        &self,
        path: &VaultPath,
        key: &str,
        value: serde_json::Value,
        expected_revision: Option<&Revision>,
    ) -> BoxFuture<'_, Result<NotePropertiesDto, ClientError>> {
        let path_owned = path.clone();
        let key_owned = key.to_owned();
        let expected = expected_revision.cloned();
        let result = (|| -> Result<NotePropertiesDto, ClientError> {
            let doc = read_note_from_disk(&self.root, &path_owned)?;
            if let Some(exp) = &expected
                && &doc.revision != exp
            {
                let abs = safe_existing_file(&self.root, Path::new(path_owned.as_str()))?;
                let meta = fs::symlink_metadata(&abs)?;
                return Err(build_revision_mismatch_error(
                    "Note changed before property update.",
                    doc.content.as_bytes(),
                    &meta,
                ));
            }
            let mut text = doc.content;
            metadata::set_property(&mut text, &key_owned, value)
                .map_err(ClientError::from_local_error)?;
            self.save_note_inner(SaveNoteRequest {
                path: Some(path_owned.clone()),
                content: text,
                expected_revision: Some(doc.revision),
                on_conflict: ConflictResolution::Fail,
                mutation_id: None,
                lock_id: None,
            })?;
            let updated = read_note_from_disk(&self.root, &path_owned)?;
            let fm =
                metadata::frontmatter(&updated.content).map_err(ClientError::from_local_error)?;
            let (has_frontmatter, frontmatter_range, properties) = match fm {
                Some(fm) => (
                    true,
                    Some(ByteRangeDto {
                        start: fm.range.start,
                        end: fm.range.end,
                    }),
                    fm.values.into_iter().collect(),
                ),
                None => (false, None, BTreeMap::new()),
            };
            Ok(NotePropertiesDto {
                path: updated.path,
                revision: updated.revision,
                has_frontmatter,
                frontmatter_range,
                properties,
            })
        })();
        Box::pin(async move { result })
    }

    fn delete_note_property(
        &self,
        path: &VaultPath,
        key: &str,
        expected_revision: Option<&Revision>,
    ) -> BoxFuture<'_, Result<NotePropertiesDto, ClientError>> {
        let path_owned = path.clone();
        let key_owned = key.to_owned();
        let expected = expected_revision.cloned();
        let result = (|| -> Result<NotePropertiesDto, ClientError> {
            let doc = read_note_from_disk(&self.root, &path_owned)?;
            if let Some(exp) = &expected
                && &doc.revision != exp
            {
                let abs = safe_existing_file(&self.root, Path::new(path_owned.as_str()))?;
                let meta = fs::symlink_metadata(&abs)?;
                return Err(build_revision_mismatch_error(
                    "Note changed before property deletion.",
                    doc.content.as_bytes(),
                    &meta,
                ));
            }
            let mut text = doc.content;
            metadata::remove_property(&mut text, &key_owned)
                .map_err(ClientError::from_local_error)?;
            self.save_note_inner(SaveNoteRequest {
                path: Some(path_owned.clone()),
                content: text,
                expected_revision: Some(doc.revision),
                on_conflict: ConflictResolution::Fail,
                mutation_id: None,
                lock_id: None,
            })?;
            let updated = read_note_from_disk(&self.root, &path_owned)?;
            let fm =
                metadata::frontmatter(&updated.content).map_err(ClientError::from_local_error)?;
            let (has_frontmatter, frontmatter_range, properties) = match fm {
                Some(fm) => (
                    true,
                    Some(ByteRangeDto {
                        start: fm.range.start,
                        end: fm.range.end,
                    }),
                    fm.values.into_iter().collect(),
                ),
                None => (false, None, BTreeMap::new()),
            };
            Ok(NotePropertiesDto {
                path: updated.path,
                revision: updated.revision,
                has_frontmatter,
                frontmatter_range,
                properties,
            })
        })();
        Box::pin(async move { result })
    }

    fn create_folder(&self, path: &VaultPath) -> BoxFuture<'_, Result<VaultPath, ClientError>> {
        let path_owned = path.clone();
        let result = (|| -> Result<VaultPath, ClientError> {
            if path_owned.is_root() {
                return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                    "Cannot create vault root folder.",
                )));
            }
            let rel = Path::new(path_owned.as_str());
            if vault::is_ignored_path(rel) {
                return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                    "Choose a visible folder path inside this vault.",
                )));
            }
            let abs = safe_vault_dir_path(&self.root, rel, true)?;
            if !abs.exists() {
                fs::create_dir(&abs)?;
            } else if !abs.is_dir() {
                return Err(ClientError::from_problem(ProblemDetails::conflict(
                    "A file already exists at this folder path.",
                )));
            }
            {
                let mut vault = self.vault.write().unwrap_or_else(|e| e.into_inner());
                let mut cur = Some(path_owned.clone());
                while let Some(folder) = cur {
                    if folder.is_root() {
                        break;
                    }
                    let pb = PathBuf::from(folder.as_str());
                    if !vault.folders.contains(&pb) {
                        vault.folders.push(pb);
                    }
                    cur = folder.parent();
                }
                vault.folders.sort();
                vault.folders.dedup();
            }
            self.emit_event(
                ServerEvent::FolderCreated {
                    path: path_owned.clone(),
                },
                None,
            );
            Ok(path_owned)
        })();
        Box::pin(async move { result })
    }

    fn create_drawing(
        &self,
        req: CreateDrawingRequest,
    ) -> BoxFuture<'_, Result<NoteDocumentDto, ClientError>> {
        let result = (|| -> Result<NoteDocumentDto, ClientError> {
            let now = req.now.unwrap_or_else(Utc::now).fixed_offset();
            let folder = req.folder.unwrap_or_else(VaultPath::root);
            let stem = req
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("Drawing {}", now.format("%Y-%m-%d %H.%M.%S")));
            let name = if stem.ends_with(".excalidraw.md") {
                stem
            } else {
                format!("{stem}.excalidraw.md")
            };
            let target = next_unused_path(&self.root, &folder, &name)?;
            let body = "---\nexcalidraw-plugin: parsed\n---\n\n# Drawing\n```json\n{\"type\":\"excalidraw\",\"version\":2,\"source\":\"rustidian\",\"elements\":[],\"appState\":{},\"files\":{}}\n```\n";
            let saved = self.save_note_inner(SaveNoteRequest {
                path: Some(target),
                content: body.to_owned(),
                expected_revision: None,
                on_conflict: ConflictResolution::Fail,
                mutation_id: None,
                lock_id: None,
            })?;
            read_note_from_disk(&self.root, &saved.path)
        })();
        Box::pin(async move { result })
    }

    fn duplicate_entry(
        &self,
        source: &VaultPath,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<VaultPath, ClientError>> {
        let source_owned = source.clone();
        let result = (|| -> Result<VaultPath, ClientError> {
            let mut vault = self.vault.write().unwrap_or_else(|e| e.into_inner());
            let rel = Path::new(source_owned.as_str());
            let duplicated = if vault.folders.iter().any(|f| f == rel) {
                vault
                    .duplicate_folder_cancellable(rel, || cancel.is_cancelled())
                    .map_err(ClientError::from_local_error)?
            } else {
                vault
                    .duplicate_file(rel)
                    .map_err(ClientError::from_local_error)?
            };
            path_to_vault_path(&duplicated)
                .ok_or_else(|| ClientError::Protocol("duplicated path invalid".into()))
        })();
        Box::pin(async move { result })
    }

    fn copy_entry(
        &self,
        source: &VaultPath,
        target_parent: &VaultPath,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<CopyEntryResponse, ClientError>> {
        let source_owned = source.clone();
        let parent_owned = target_parent.clone();
        let result = (|| -> Result<CopyEntryResponse, ClientError> {
            let mut vault = self.vault.write().unwrap_or_else(|e| e.into_inner());
            let src = Path::new(source_owned.as_str());
            let parent = Path::new(parent_owned.as_str());
            let (dest, copied_files) = if vault.folders.iter().any(|f| f == src) {
                let d = vault
                    .copy_folder_into(src, parent, || cancel.is_cancelled())
                    .map_err(ClientError::from_local_error)?;
                let count = vault
                    .notes
                    .iter()
                    .filter(|n| n.path.starts_with(&d))
                    .count()
                    + vault
                        .attachments
                        .iter()
                        .filter(|a| a.starts_with(&d))
                        .count();
                (d, count as u64)
            } else {
                let d = vault
                    .copy_file_into(src, parent)
                    .map_err(ClientError::from_local_error)?;
                (d, 1)
            };
            let to = path_to_vault_path(&dest)
                .ok_or_else(|| ClientError::Protocol("copied destination path invalid".into()))?;
            Ok(CopyEntryResponse {
                from: source_owned,
                to,
                copied_files,
                warnings: Vec::new(),
            })
        })();
        Box::pin(async move { result })
    }

    fn plan_rename(
        &self,
        from: &VaultPath,
        to: &VaultPath,
    ) -> BoxFuture<'_, Result<PlannedRename, ClientError>> {
        let from_owned = from.clone();
        let to_owned = to.clone();
        let result = (|| -> Result<PlannedRename, ClientError> {
            let vault = self.vault.read().unwrap_or_else(|e| e.into_inner());
            let from_p = Path::new(from_owned.as_str());
            let to_p = Path::new(to_owned.as_str());
            let plan = vault
                .plan_rename(from_p, to_p)
                .map_err(ClientError::from_local_error)?;

            // Collect affected entries and estimate rewrites from snapshot/backlinks.
            let is_folder = vault.folders.iter().any(|f| f == from_p);
            let mut affected_entries = vec![from_owned.clone()];
            if is_folder {
                for n in &vault.notes {
                    if n.path.starts_with(from_p)
                        && let Some(vp) = path_to_vault_path(&n.path)
                    {
                        affected_entries.push(vp);
                    }
                }
            }
            let backlinks = vault.backlink_mentions(from_p, &[]);
            let mut counts: BTreeMap<VaultPath, u32> = BTreeMap::new();
            for m in backlinks {
                if let Some(vp) = path_to_vault_path(&m.path) {
                    *counts.entry(vp).or_insert(0) += 1;
                }
            }
            let rewrites = counts
                .into_iter()
                .map(|(note_path, occurrences)| RenameRewriteDto {
                    note_path,
                    occurrences,
                })
                .collect();

            let token = self.next_token("plan");
            self.pending_plans
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(token.clone(), plan);

            Ok(PlannedRename {
                plan: RenamePlanDto {
                    planned: true,
                    from: from_owned,
                    to: to_owned,
                    affected_entries,
                    rewrites,
                },
                plan_token: token,
            })
        })();
        Box::pin(async move { result })
    }

    fn execute_rename(
        &self,
        plan_token: &str,
        update_links: bool,
    ) -> BoxFuture<'_, Result<RenameExecutionResult, ClientError>> {
        let token_owned = plan_token.to_owned();
        let result = (|| -> Result<RenameExecutionResult, ClientError> {
            let plan = self
                .pending_plans
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&token_owned)
                .ok_or_else(|| {
                    ClientError::from_problem(ProblemDetails::not_found(
                        "Rename plan token not found or already consumed.",
                    ))
                })?;

            let mut vault = self.vault.write().unwrap_or_else(|e| e.into_inner());
            let updates = vault
                .begin_rename(plan)
                .map_err(ClientError::from_local_error)?;
            let new_path = path_to_vault_path(updates.path())
                .ok_or_else(|| ClientError::Protocol("renamed path invalid".into()))?;

            if update_links {
                let outcome = vault.finish_link_updates(updates);
                let out_path = path_to_vault_path(&outcome.path).unwrap_or(new_path);
                Ok(RenameExecutionResult {
                    path: out_path,
                    updated_notes: outcome.updated_notes as u32,
                    updated_note_paths: Vec::new(),
                    pending_link_updates_token: None,
                    warnings: outcome.warnings,
                })
            } else {
                let (links_count, _) = updates.counts();
                let pending_token = if links_count > 0 {
                    let tok = self.next_token("links");
                    self.pending_link_updates
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(tok.clone(), updates);
                    Some(tok)
                } else {
                    None
                };
                Ok(RenameExecutionResult {
                    path: new_path,
                    updated_notes: 0,
                    updated_note_paths: Vec::new(),
                    pending_link_updates_token: pending_token,
                    warnings: Vec::new(),
                })
            }
        })();
        Box::pin(async move { result })
    }

    fn move_entries(
        &self,
        sources: &[VaultPath],
        target_folder: &VaultPath,
        create_folder: bool,
        update_links: bool,
    ) -> BoxFuture<'_, Result<MoveEntriesResult, ClientError>> {
        let sources_pb: Vec<PathBuf> = sources.iter().map(|p| PathBuf::from(p.as_str())).collect();
        let target_pb = PathBuf::from(target_folder.as_str());
        let result = (|| -> Result<MoveEntriesResult, ClientError> {
            let mut vault = self.vault.write().unwrap_or_else(|e| e.into_inner());
            let Some(moved) = vault
                .begin_move_entries(&sources_pb, &target_pb, create_folder)
                .map_err(ClientError::from_local_error)?
            else {
                return Ok(MoveEntriesResult {
                    planned: false,
                    moved: Vec::new(),
                    updated_notes: 0,
                    warnings: Vec::new(),
                });
            };
            let moved_dtos: Vec<MovedEntryDto> = moved
                .paths
                .iter()
                .filter_map(|(from, to)| {
                    Some(MovedEntryDto {
                        from: path_to_vault_path(from)?,
                        to: path_to_vault_path(to)?,
                    })
                })
                .collect();
            let (updated_notes, warnings) = if update_links {
                let outcome = vault.finish_link_updates(moved.updates);
                (outcome.updated_notes as u32, outcome.warnings)
            } else {
                (0, Vec::new())
            };
            Ok(MoveEntriesResult {
                planned: false,
                moved: moved_dtos,
                updated_notes,
                warnings,
            })
        })();
        Box::pin(async move { result })
    }

    fn finish_link_updates(
        &self,
        pending_token: &str,
    ) -> BoxFuture<'_, Result<RenameOutcomeDto, ClientError>> {
        let tok = pending_token.to_owned();
        let result = (|| -> Result<RenameOutcomeDto, ClientError> {
            let updates = self
                .pending_link_updates
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&tok)
                .ok_or_else(|| {
                    ClientError::from_problem(ProblemDetails::not_found(
                        "Pending link updates token not found or already applied.",
                    ))
                })?;
            let mut vault = self.vault.write().unwrap_or_else(|e| e.into_inner());
            let outcome = vault.finish_link_updates(updates);
            let path = path_to_vault_path(&outcome.path)
                .ok_or_else(|| ClientError::Protocol("invalid path in rename outcome".into()))?;
            Ok(RenameOutcomeDto {
                planned: false,
                path,
                updated_notes: outcome.updated_notes as u32,
                updated_note_paths: Vec::new(),
                warnings: outcome.warnings,
            })
        })();
        Box::pin(async move { result })
    }

    fn trash_entries(
        &self,
        paths: &[VaultPath],
    ) -> BoxFuture<'_, Result<TrashReceipt, ClientError>> {
        let paths_owned = paths.to_vec();
        let result = (|| -> Result<TrashReceipt, ClientError> {
            if paths_owned.is_empty() {
                return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                    "Specify at least one entry to trash.",
                )));
            }
            let trash_id = TrashReceiptId::new(self.next_token("tr"));
            let batch_dir = self.trash_dir.join(trash_id.as_str());
            let payload_dir = batch_dir.join("files");
            fs::create_dir_all(&payload_dir)?;

            let mut stored_items = Vec::new();
            let mut dto_entries = Vec::new();

            for (idx, vp) in paths_owned.iter().enumerate() {
                if vp.is_root() {
                    return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                        "Cannot trash vault root.",
                    )));
                }
                let rel = Path::new(vp.as_str());
                let abs = safe_existing_entry(&self.root, rel)?;
                let meta = fs::symlink_metadata(&abs)?;
                let kind = if meta.is_dir() {
                    EntryKind::Folder
                } else if vault::is_text_document(rel) {
                    EntryKind::Note
                } else {
                    EntryKind::Attachment
                };
                let bytes = entry_size_bytes(&abs);
                let storage_name = format!("item_{idx}");
                let dest = payload_dir.join(&storage_name);
                move_path_safe(&abs, &dest)?;

                stored_items.push(StoredTrashItem {
                    original_path: vp.clone(),
                    kind,
                    bytes,
                    storage_name,
                });
                dto_entries.push(TrashEntryDto {
                    original_path: vp.clone(),
                    kind,
                    bytes,
                });
            }

            let trashed_at = Utc::now();
            let manifest = StoredTrashManifest {
                trash_id: trash_id.clone(),
                trashed_at,
                items: stored_items,
            };
            let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
            atomic_write_state(&batch_dir.join("manifest.json"), &manifest_bytes)?;

            // Update vault index cleanly.
            self.refresh_vault_locked()?;
            for entry in &dto_entries {
                match entry.kind {
                    EntryKind::Note => {
                        self.emit_event(
                            ServerEvent::NoteDeleted {
                                path: entry.original_path.clone(),
                            },
                            None,
                        );
                    }
                    EntryKind::Attachment => {
                        self.assets
                            .invalidate(&self.identity.id, &entry.original_path);
                        self.emit_event(
                            ServerEvent::AttachmentDeleted {
                                path: entry.original_path.clone(),
                            },
                            None,
                        );
                    }
                    EntryKind::Folder => {
                        self.emit_event(
                            ServerEvent::FolderDeleted {
                                path: entry.original_path.clone(),
                            },
                            None,
                        );
                    }
                }
            }
            self.emit_event(ServerEvent::TrashChanged, None);

            Ok(TrashReceipt {
                trash_id,
                trashed_at,
                entries: dto_entries,
            })
        })();
        Box::pin(async move { result })
    }

    fn restore_trash(
        &self,
        receipt: &TrashReceipt,
        overwrite: bool,
    ) -> BoxFuture<'_, Result<TrashRestoreResult, ClientError>> {
        let trash_id = receipt.trash_id.clone();
        let result = (|| -> Result<TrashRestoreResult, ClientError> {
            let batch_dir = self.trash_dir.join(trash_id.as_str());
            let manifest_path = batch_dir.join("manifest.json");
            if !manifest_path.exists() {
                return Err(ClientError::from_problem(ProblemDetails::not_found(
                    format!("Trash receipt '{}' not found.", trash_id.as_str()),
                )));
            }
            let manifest: StoredTrashManifest = serde_json::from_slice(&fs::read(&manifest_path)?)?;
            let payload_dir = batch_dir.join("files");

            // Check collisions first before mutating vault disk.
            for item in &manifest.items {
                let target = safe_vault_target_path(
                    &self.root,
                    Path::new(item.original_path.as_str()),
                    true,
                )?;
                if target.exists() && !overwrite {
                    return Err(ClientError::from_problem(ProblemDetails::conflict(
                        format!(
                            "Cannot restore '{}': destination already exists.",
                            item.original_path
                        ),
                    )));
                }
            }

            let mut restored_paths = Vec::with_capacity(manifest.items.len());
            for item in &manifest.items {
                let src = payload_dir.join(&item.storage_name);
                let target = safe_vault_target_path(
                    &self.root,
                    Path::new(item.original_path.as_str()),
                    true,
                )?;
                if target.exists() && overwrite {
                    if target.is_dir() {
                        fs::remove_dir_all(&target)?;
                    } else {
                        fs::remove_file(&target)?;
                    }
                }
                move_path_safe(&src, &target)?;
                restored_paths.push(RestoredPathDto {
                    original_path: item.original_path.clone(),
                    restored_path: item.original_path.clone(),
                });
            }

            let _ = fs::remove_dir_all(&batch_dir);
            self.refresh_vault_locked()?;
            self.emit_event(ServerEvent::TrashChanged, None);

            Ok(TrashRestoreResult {
                trash_id,
                restored_paths,
            })
        })();
        Box::pin(async move { result })
    }

    fn list_trash(&self) -> BoxFuture<'_, Result<Vec<TrashEntryDto>, ClientError>> {
        let result = (|| -> Result<Vec<TrashEntryDto>, ClientError> {
            if !self.trash_dir.exists() {
                return Ok(Vec::new());
            }
            let mut entries = Vec::new();
            for dir_entry in fs::read_dir(&self.trash_dir)? {
                let dir_entry = dir_entry?;
                let manifest_path = dir_entry.path().join("manifest.json");
                if !manifest_path.is_file() {
                    continue;
                }
                if let Ok(raw) = fs::read(&manifest_path)
                    && let Ok(manifest) = serde_json::from_slice::<StoredTrashManifest>(&raw)
                {
                    for item in manifest.items {
                        entries.push(TrashEntryDto {
                            original_path: item.original_path,
                            kind: item.kind,
                            bytes: item.bytes,
                        });
                    }
                }
            }
            Ok(entries)
        })();
        Box::pin(async move { result })
    }

    fn list_attachments(&self) -> BoxFuture<'_, Result<Vec<AttachmentSummary>, ClientError>> {
        let result = {
            let vault = self.vault.read().unwrap_or_else(|e| e.into_inner());
            let mut out = Vec::with_capacity(vault.attachments.len());
            for rel in &vault.attachments {
                let Some(vp) = path_to_vault_path(rel) else {
                    continue;
                };
                if let Ok(abs) = safe_existing_file(&self.root, rel)
                    && let Ok(bytes) = fs::read(&abs)
                {
                    let sha = sha256_hex(&bytes);
                    let ts = file_timestamps(&abs);
                    out.push(AttachmentSummary {
                        content_type: guess_mime_type(vp.as_str()).to_owned(),
                        path: vp,
                        bytes: bytes.len() as u64,
                        revision: Revision::new(format!("sha256:{sha}")),
                        sha256: sha,
                        modified_at: ts
                            .modified_ms
                            .and_then(DateTime::<Utc>::from_timestamp_millis)
                            .unwrap_or_else(Utc::now),
                    });
                }
            }
            Ok(out)
        };
        Box::pin(async move { result })
    }

    fn import_attachment(
        &self,
        req: ImportAttachmentRequest,
    ) -> BoxFuture<'_, Result<AttachmentSummary, ClientError>> {
        let result = (|| -> Result<AttachmentSummary, ClientError> {
            let target_vp = if let Some(path) = req.path {
                path
            } else {
                let file_name = req.file_name.as_deref().ok_or_else(|| {
                    ClientError::from_problem(ProblemDetails::invalid_request(
                        "ImportAttachmentRequest requires 'path' or 'file_name'.",
                    ))
                })?;
                if let Some(folder) = req.folder {
                    next_unused_path(&self.root, &folder, file_name)?
                } else {
                    let from = req
                        .source_note
                        .as_ref()
                        .map(|p| PathBuf::from(p.as_str()))
                        .unwrap_or_default();
                    let mut vault = self.vault.write().unwrap_or_else(|e| e.into_inner());
                    let imported = vault
                        .import_attachment_from(&from, Path::new(file_name), &req.bytes)
                        .map_err(ClientError::from_local_error)?;
                    let vp = path_to_vault_path(&imported).ok_or_else(|| {
                        ClientError::Protocol("imported attachment path invalid".into())
                    })?;
                    let sha = sha256_hex(&req.bytes);
                    let rev = Revision::new(format!("sha256:{sha}"));
                    let abs = self.root.join(&imported);
                    let ts = file_timestamps(&abs);
                    self.assets.invalidate(&self.identity.id, &vp);
                    self.emit_event(
                        ServerEvent::AttachmentUpserted {
                            path: vp.clone(),
                            revision: rev.clone(),
                            timestamps: ts,
                        },
                        None,
                    );
                    return Ok(AttachmentSummary {
                        content_type: req
                            .content_type
                            .unwrap_or_else(|| guess_mime_type(vp.as_str()).to_owned()),
                        path: vp,
                        bytes: req.bytes.len() as u64,
                        revision: rev,
                        sha256: sha,
                        modified_at: ts
                            .modified_ms
                            .and_then(DateTime::<Utc>::from_timestamp_millis)
                            .unwrap_or_else(Utc::now),
                    });
                }
            };

            let abs = safe_vault_target_path(&self.root, Path::new(target_vp.as_str()), true)?;
            atomic_write_new(&abs, &req.bytes)?;
            self.refresh_vault_locked()?;
            self.assets.invalidate(&self.identity.id, &target_vp);
            let sha = sha256_hex(&req.bytes);
            let rev = Revision::new(format!("sha256:{sha}"));
            let ts = file_timestamps(&abs);
            self.emit_event(
                ServerEvent::AttachmentUpserted {
                    path: target_vp.clone(),
                    revision: rev.clone(),
                    timestamps: ts,
                },
                None,
            );
            Ok(AttachmentSummary {
                content_type: req
                    .content_type
                    .unwrap_or_else(|| guess_mime_type(target_vp.as_str()).to_owned()),
                path: target_vp,
                bytes: req.bytes.len() as u64,
                revision: rev,
                sha256: sha,
                modified_at: ts
                    .modified_ms
                    .and_then(DateTime::<Utc>::from_timestamp_millis)
                    .unwrap_or_else(Utc::now),
            })
        })();
        Box::pin(async move { result })
    }

    fn read_attachment(
        &self,
        path: &VaultPath,
    ) -> BoxFuture<'_, Result<AttachmentBytes, ClientError>> {
        let path_owned = path.clone();
        let result = (|| -> Result<AttachmentBytes, ClientError> {
            let abs = safe_existing_file(&self.root, Path::new(path_owned.as_str()))?;
            let bytes = fs::read(&abs)?;
            let sha = sha256_hex(&bytes);
            Ok(AttachmentBytes {
                content_type: guess_mime_type(path_owned.as_str()).to_owned(),
                path: path_owned,
                revision: Revision::new(format!("sha256:{sha}")),
                sha256: sha,
                bytes,
            })
        })();
        Box::pin(async move { result })
    }

    fn put_attachment(
        &self,
        path: &VaultPath,
        bytes: Vec<u8>,
        content_type: Option<&str>,
        expected_revision: Option<&Revision>,
        _lock_id: Option<&str>,
    ) -> BoxFuture<'_, Result<AttachmentSummary, ClientError>> {
        let path_owned = path.clone();
        let ct = content_type.map(ToOwned::to_owned);
        let expected = expected_revision.cloned();
        let result = (|| -> Result<AttachmentSummary, ClientError> {
            let abs = safe_vault_target_path(&self.root, Path::new(path_owned.as_str()), true)?;
            match fs::symlink_metadata(&abs) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() || !meta.is_file() {
                        return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                            "Cannot overwrite symlink or non-regular file.",
                        )));
                    }
                    let disk_bytes = fs::read(&abs)?;
                    if let Some(exp) = &expected
                        && &sha256_revision(&disk_bytes) != exp
                    {
                        return Err(build_revision_mismatch_error(
                            "Attachment changed externally.",
                            &disk_bytes,
                            &meta,
                        ));
                    }
                    atomic_replace_checked(&abs, &disk_bytes, &bytes, Some(meta.permissions()))?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if expected.is_some() {
                        return Err(ClientError::from_problem(ProblemDetails::not_found(
                            format!("Attachment '{path_owned}' does not exist."),
                        )));
                    }
                    atomic_write_new(&abs, &bytes)?;
                }
                Err(e) => return Err(ClientError::from(e)),
            }

            self.refresh_vault_locked()?;
            self.assets.invalidate(&self.identity.id, &path_owned);
            let sha = sha256_hex(&bytes);
            let rev = Revision::new(format!("sha256:{sha}"));
            let ts = file_timestamps(&abs);
            self.emit_event(
                ServerEvent::AttachmentUpserted {
                    path: path_owned.clone(),
                    revision: rev.clone(),
                    timestamps: ts,
                },
                None,
            );
            Ok(AttachmentSummary {
                content_type: ct.unwrap_or_else(|| guess_mime_type(path_owned.as_str()).to_owned()),
                path: path_owned,
                bytes: bytes.len() as u64,
                revision: rev,
                sha256: sha,
                modified_at: ts
                    .modified_ms
                    .and_then(DateTime::<Utc>::from_timestamp_millis)
                    .unwrap_or_else(Utc::now),
            })
        })();
        Box::pin(async move { result })
    }

    fn search_files(
        &self,
        query_str: &str,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<FileMatchDto>, ClientError>> {
        let q = query_str.to_owned();
        let result = {
            let vault = self.vault.read().unwrap_or_else(|e| e.into_inner());
            let mut matcher = search::FileMatcher::from_vault(&vault);
            let ranked = matcher.rank(&q, limit.max(1));
            let mut out = Vec::with_capacity(ranked.len());
            for (idx, p) in ranked.into_iter().enumerate() {
                let Some(vp) = path_to_vault_path(&p) else {
                    continue;
                };
                let kind = if vault::is_text_document(&p) {
                    EntryKind::Note
                } else {
                    EntryKind::Attachment
                };
                out.push(FileMatchDto {
                    title: Some(vault::file_title(&p)),
                    path: vp,
                    kind,
                    matched_alias: None,
                    score: (limit.saturating_sub(idx)) as f64,
                    indices: Vec::new(),
                });
            }
            Ok(out)
        };
        Box::pin(async move { result })
    }

    fn run_query(
        &self,
        query_str: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> BoxFuture<'_, Result<QueryResultDto, ClientError>> {
        let q = query_str.to_owned();
        let cursor_owned = cursor.map(ToOwned::to_owned);
        let result = (|| -> Result<QueryResultDto, ClientError> {
            let vault = self.vault.read().unwrap_or_else(|e| e.into_inner());
            let parsed = query::Query::parse(&q).map_err(ClientError::from_local_error)?;
            let matched_notes: Vec<_> = vault
                .notes
                .iter()
                .filter(|note| parsed.matches(note))
                .collect();
            let total_matches = matched_notes.len() as u64;
            let offset = cursor_owned
                .as_deref()
                .and_then(|c| c.parse::<usize>().ok())
                .unwrap_or(0);
            let lim = limit.unwrap_or(200).max(1) as usize;
            let remaining: Vec<_> = matched_notes.into_iter().skip(offset).collect();
            let next_cursor = if remaining.len() > lim {
                Some((offset + lim).to_string())
            } else {
                None
            };
            let matches = remaining
                .into_iter()
                .take(lim)
                .filter_map(|note| {
                    let vp = path_to_vault_path(&note.path)?;
                    Some(SearchQueryMatchDto {
                        path: vp,
                        title: note.title(),
                        preview: None,
                    })
                })
                .collect();
            Ok(QueryResultDto {
                query: q,
                vault_revision: vault.revision(),
                total_matches,
                matches,
                next_cursor,
            })
        })();
        Box::pin(async move { result })
    }

    fn evaluate_dataview(
        &self,
        source: &str,
        today: NaiveDate,
    ) -> BoxFuture<'_, Result<DataviewOutcomeDto, ClientError>> {
        let src = source.to_owned();
        let result = {
            let vault = self.vault.read().unwrap_or_else(|e| e.into_inner());
            let outcome = dataview::evaluate_on(&vault, &src, today);
            Ok(match outcome {
                dataview::Outcome::Table(table) => DataviewOutcomeDto {
                    status: DataviewStatus::Table,
                    table: Some(DataviewTableDto {
                        headers: table.headers,
                        rows: table
                            .rows
                            .into_iter()
                            .map(|row| {
                                row.into_iter()
                                    .map(|c| DataviewCellDto {
                                        text: c.text,
                                        link: c.link,
                                    })
                                    .collect()
                            })
                            .collect(),
                    }),
                    reason: None,
                },
                dataview::Outcome::Unsupported(reason) => DataviewOutcomeDto {
                    status: DataviewStatus::Unsupported,
                    table: None,
                    reason: Some(reason),
                },
            })
        };
        Box::pin(async move { result })
    }

    fn resolve_link(
        &self,
        from: Option<&VaultPath>,
        target: &str,
    ) -> BoxFuture<'_, Result<ResolveLinkResponse, ClientError>> {
        let from_pb = from.map(|p| PathBuf::from(p.as_str())).unwrap_or_default();
        let target_owned = target.to_owned();
        let result = (|| -> Result<ResolveLinkResponse, ClientError> {
            let vault = self.vault.read().unwrap_or_else(|e| e.into_inner());
            let fragment = target_owned
                .split('|')
                .next()
                .and_then(|s| s.split_once('#'))
                .map(|(_, f)| f.to_owned());
            if let Some(dest) = vault.resolve_destination(&from_pb, &target_owned)
                && let Some(vp) = path_to_vault_path(&dest)
            {
                let kind = if vault::is_text_document(&dest) {
                    ResolvedTargetKind::Note
                } else {
                    ResolvedTargetKind::Attachment
                };
                return Ok(ResolveLinkResponse {
                    resolved: true,
                    kind,
                    path: Some(vp),
                    fragment,
                });
            }
            Ok(ResolveLinkResponse {
                resolved: false,
                kind: ResolvedTargetKind::Unresolved,
                path: None,
                fragment,
            })
        })();
        Box::pin(async move { result })
    }

    fn graph_global(
        &self,
        options: &GraphOptionsDto,
    ) -> BoxFuture<'_, Result<GraphDto, ClientError>> {
        let opts = options.clone();
        let result = (|| -> Result<GraphDto, ClientError> {
            let vault = self.vault.read().unwrap_or_else(|e| e.into_inner());
            let g = Graph::from_vault(&vault);
            let core_opts = dto_to_core_graph_options(&opts, 1, true, true, false);
            let view = g
                .visible(&vault, &core_opts, None)
                .map_err(ClientError::from_local_error)?;
            Ok(build_graph_dto(&self.root, &vault, &g, &view))
        })();
        Box::pin(async move { result })
    }

    fn graph_local(
        &self,
        req: &LocalGraphRequestDto,
    ) -> BoxFuture<'_, Result<GraphDto, ClientError>> {
        let req_owned = req.clone();
        let result = (|| -> Result<GraphDto, ClientError> {
            let vault = self.vault.read().unwrap_or_else(|e| e.into_inner());
            let g = Graph::from_vault(&vault);
            let core_opts = dto_to_core_graph_options(
                &req_owned.options,
                req_owned.depth as usize,
                req_owned.incoming,
                req_owned.outgoing,
                req_owned.neighbor_links,
            );
            let view = g
                .visible(&vault, &core_opts, Some(Path::new(req_owned.root.as_str())))
                .map_err(ClientError::from_local_error)?;
            Ok(build_graph_dto(&self.root, &vault, &g, &view))
        })();
        Box::pin(async move { result })
    }

    fn graph_facets(&self) -> BoxFuture<'_, Result<GraphFacetsDto, ClientError>> {
        let result = {
            let vault = self.vault.read().unwrap_or_else(|e| e.into_inner());
            let g = Graph::from_vault(&vault);
            Ok(GraphFacetsDto {
                authors: g
                    .facets
                    .authors
                    .into_iter()
                    .map(|(k, v)| (k.to_string_lossy().into_owned(), v))
                    .collect(),
                types: g.facets.types,
                folders: g
                    .facets
                    .folders
                    .into_iter()
                    .map(|f| f.to_string_lossy().into_owned())
                    .collect(),
            })
        };
        Box::pin(async move { result })
    }

    fn list_templates(&self) -> BoxFuture<'_, Result<Vec<TemplateSummaryDto>, ClientError>> {
        let result = (|| -> Result<Vec<TemplateSummaryDto>, ClientError> {
            let cfg = self.core_note_aids_config();
            let vault = self.vault.read().unwrap_or_else(|e| e.into_inner());
            let paths = cfg
                .template_paths(&vault)
                .map_err(ClientError::from_local_error)?;
            Ok(paths
                .into_iter()
                .filter_map(|p| {
                    let vp = path_to_vault_path(&p)?;
                    Some(TemplateSummaryDto {
                        name: vault::file_title(&p),
                        path: vp,
                    })
                })
                .collect())
        })();
        Box::pin(async move { result })
    }

    fn expand_template(
        &self,
        template: &VaultPath,
        title: &str,
    ) -> BoxFuture<'_, Result<String, ClientError>> {
        let tpl = template.clone();
        let title_owned = title.to_owned();
        let result = {
            let cfg = self.core_note_aids_config();
            let vault = self.vault.read().unwrap_or_else(|e| e.into_inner());
            let now = Utc::now().fixed_offset();
            cfg.render_template(&vault, Path::new(tpl.as_str()), &title_owned, now)
                .map_err(ClientError::from_local_error)
        };
        Box::pin(async move { result })
    }

    fn open_or_create_daily(
        &self,
        date: NaiveDate,
    ) -> BoxFuture<'_, Result<NoteAidDocumentDto, ClientError>> {
        let result = (|| -> Result<NoteAidDocumentDto, ClientError> {
            let cfg = self.core_note_aids_config();
            let dt = date
                .and_hms_opt(12, 0, 0)
                .map(|ndt| Utc.from_utc_datetime(&ndt).fixed_offset())
                .unwrap_or_else(|| Utc::now().fixed_offset());
            let mut vault = self.vault.write().unwrap_or_else(|e| e.into_inner());
            let before_count = vault.notes.len();
            let path = cfg
                .create_daily(&mut vault, dt)
                .map_err(ClientError::from_local_error)?;
            let created = vault.notes.len() > before_count;
            drop(vault);
            let vp = path_to_vault_path(&path)
                .ok_or_else(|| ClientError::Protocol("daily note path invalid".into()))?;
            let note = read_note_from_disk(&self.root, &vp)?;
            Ok(NoteAidDocumentDto { created, note })
        })();
        Box::pin(async move { result })
    }

    fn open_or_create_periodic(
        &self,
        granularity: PeriodicGranularity,
        date: NaiveDate,
    ) -> BoxFuture<'_, Result<NoteAidDocumentDto, ClientError>> {
        let result = (|| -> Result<NoteAidDocumentDto, ClientError> {
            let cfg = self.core_note_aids_config();
            let period = match granularity {
                PeriodicGranularity::Weekly => note_aids::Periodicity::Weekly,
                PeriodicGranularity::Monthly => note_aids::Periodicity::Monthly,
                PeriodicGranularity::Quarterly => note_aids::Periodicity::Quarterly,
                PeriodicGranularity::Yearly => note_aids::Periodicity::Yearly,
            };
            let dt = date
                .and_hms_opt(12, 0, 0)
                .map(|ndt| Utc.from_utc_datetime(&ndt).fixed_offset())
                .unwrap_or_else(|| Utc::now().fixed_offset());
            let mut vault = self.vault.write().unwrap_or_else(|e| e.into_inner());
            let before_count = vault.notes.len();
            let path = cfg
                .create_periodic(&mut vault, period, dt)
                .map_err(ClientError::from_local_error)?;
            let created = vault.notes.len() > before_count;
            drop(vault);
            let vp = path_to_vault_path(&path)
                .ok_or_else(|| ClientError::Protocol("periodic note path invalid".into()))?;
            let note = read_note_from_disk(&self.root, &vp)?;
            Ok(NoteAidDocumentDto { created, note })
        })();
        Box::pin(async move { result })
    }

    fn create_unique_note(
        &self,
        req: UniqueNoteRequest,
    ) -> BoxFuture<'_, Result<UniqueNoteResponse, ClientError>> {
        let result = (|| -> Result<UniqueNoteResponse, ClientError> {
            let cfg = self.core_note_aids_config();
            let now = req.now.unwrap_or_else(Utc::now).fixed_offset();
            match req.mode {
                UniqueNoteMode::Wikilink => {
                    let vault = self.vault.read().unwrap_or_else(|e| e.into_inner());
                    let wikilink = cfg
                        .unique_link(&vault, now)
                        .map_err(ClientError::from_local_error)?;
                    let inner = wikilink.trim_start_matches("[[").trim_end_matches("]]");
                    let candidate = if inner.ends_with(".md") {
                        inner.to_owned()
                    } else {
                        format!("{inner}.md")
                    };
                    let path = VaultPath::new(&candidate)?;
                    Ok(UniqueNoteResponse {
                        mode: UniqueNoteMode::Wikilink,
                        path,
                        wikilink,
                        note: None,
                    })
                }
                UniqueNoteMode::Create => {
                    let mut vault = self.vault.write().unwrap_or_else(|e| e.into_inner());
                    let created_path = cfg
                        .create_unique(&mut vault, now)
                        .map_err(ClientError::from_local_error)?;
                    drop(vault);
                    let vp = path_to_vault_path(&created_path)
                        .ok_or_else(|| ClientError::Protocol("unique note path invalid".into()))?;
                    let wikilink = format!("[[{}]]", paths::wiki_destination(&created_path));
                    let note = read_note_from_disk(&self.root, &vp)?;
                    Ok(UniqueNoteResponse {
                        mode: UniqueNoteMode::Create,
                        path: vp,
                        wikilink,
                        note: Some(note),
                    })
                }
            }
        })();
        Box::pin(async move { result })
    }

    fn pick_random_note(
        &self,
        exclude: Option<&VaultPath>,
    ) -> BoxFuture<'_, Result<Option<VaultPath>, ClientError>> {
        let excl = exclude.cloned();
        let result = (|| -> Result<Option<VaultPath>, ClientError> {
            let vault = self.vault.read().unwrap_or_else(|e| e.into_inner());
            let candidates: Vec<VaultPath> = vault
                .notes
                .iter()
                .filter(|n| vault::is_markdown(&n.path))
                .filter_map(|n| path_to_vault_path(&n.path))
                .filter(|vp| excl.as_ref() != Some(vp))
                .collect();
            if candidates.is_empty() {
                return Ok(note_aids::random_note(&vault).and_then(|p| path_to_vault_path(&p)));
            }
            Ok(Some(
                candidates[fastrand::usize(..candidates.len())].clone(),
            ))
        })();
        Box::pin(async move { result })
    }

    fn vault_config(&self) -> BoxFuture<'_, Result<VaultConfigDto, ClientError>> {
        let result = (|| -> Result<VaultConfigDto, ClientError> {
            // Strictly read-only `.obsidian/*.json` imports — NEVER writes `.obsidian/`.
            let mut obsidian_defaults = BTreeMap::new();
            let mut attachment_folder_path = String::new();
            for name in [
                "app.json",
                "appearance.json",
                "file-recovery.json",
                "templates.json",
                "daily-notes.json",
                "zk-prefixer.json",
            ] {
                if let Ok(val) = paths::read_obsidian::<serde_json::Value>(&self.root, name)
                    && !val.is_null()
                {
                    if name == "app.json"
                        && let Some(folder) = val
                            .get("attachmentFolderPath")
                            .and_then(serde_json::Value::as_str)
                    {
                        attachment_folder_path = folder.to_owned();
                    }
                    obsidian_defaults.insert(name.to_owned(), val);
                }
            }
            if let Ok(val) = paths::read_obsidian_nested::<serde_json::Value>(
                &self.root,
                "plugins/periodic-notes/data.json",
            ) && !val.is_null()
            {
                obsidian_defaults.insert("plugins/periodic-notes/data.json".to_owned(), val);
            }

            let settings = self
                .settings
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let serialized = serde_json::to_vec(&(&obsidian_defaults, &settings))?;
            Ok(VaultConfigDto {
                vault_id: self.identity.id.clone(),
                revision: sha256_revision(&serialized),
                attachment_folder_path,
                obsidian_defaults,
                settings,
            })
        })();
        Box::pin(async move { result })
    }

    fn vault_settings(&self) -> BoxFuture<'_, Result<VaultSettingsDto, ClientError>> {
        let settings = self
            .settings
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        Box::pin(async move { Ok(settings) })
    }

    fn update_vault_settings(
        &self,
        patch: VaultSettingsPatch,
    ) -> BoxFuture<'_, Result<VaultSettingsDto, ClientError>> {
        let result = (|| -> Result<VaultSettingsDto, ClientError> {
            let mut settings = self.settings.write().unwrap_or_else(|e| e.into_inner());
            if let Some(v) = patch.always_update_links {
                settings.always_update_links = v;
            }
            if let Some(na) = patch.note_aids {
                settings.note_aids = na;
            }
            if let Some(rc) = patch.recovery_config {
                let core_rc = rustidian_core::recovery::Config {
                    interval_minutes: rc.interval_minutes,
                    keep_days: rc.keep_days,
                };
                core_rc.validate().map_err(ClientError::from_local_error)?;
                settings.recovery_config = rc;
                *self.recovery_cfg.write().unwrap_or_else(|e| e.into_inner()) = rc;
            }
            if let Some(af) = patch.attachment_folder {
                settings.attachment_folder = af;
            }
            if let Some(collab) = patch.collab {
                if let Some(enabled) = collab.enabled {
                    settings.collab.enabled = enabled;
                }
                if let Some(max_ed) = collab.max_editors_per_note {
                    settings.collab.max_editors_per_note = max_ed.clamp(2, 128);
                }
                if let Some(debounce) = collab.flush_debounce_ms {
                    settings.collab.flush_debounce_ms = debounce.clamp(250, 10_000);
                }
                if let Some(agent) = collab.show_agent_presence {
                    settings.collab.show_agent_presence = agent;
                }
                if let Some(excal) = collab.excalidraw_crdt {
                    settings.collab.excalidraw_crdt = excal;
                }
            }
            save_settings_file(&self.vault_state_dir, &mut settings)?;
            let out = settings.clone();
            drop(settings);
            self.emit_event(ServerEvent::ConfigChanged, None);
            Ok(out)
        })();
        Box::pin(async move { result })
    }

    fn history(&self) -> &dyn HistoryClient {
        &self.history
    }

    fn collab(&self) -> Option<&dyn CollabClient> {
        // Mode 1 (Local Embedded): strictly None (zero CRDT overhead).
        None
    }

    fn get_bookmarks(&self) -> BoxFuture<'_, Result<BookmarksDto, ClientError>> {
        let result = self
            .load_bookmarks_items()
            .map(|(items, revision)| BookmarksDto { revision, items });
        Box::pin(async move { result })
    }

    fn add_bookmark(
        &self,
        item: BookmarkItemDto,
    ) -> BoxFuture<'_, Result<BookmarksDto, ClientError>> {
        let result = (|| -> Result<BookmarksDto, ClientError> {
            let (mut items, _) = self.load_bookmarks_items()?;
            if !items.iter().any(|existing| existing.path == item.path) {
                items.push(item);
            }
            self.save_bookmarks_items(items)
        })();
        Box::pin(async move { result })
    }

    fn put_bookmarks(
        &self,
        bookmarks: Vec<BookmarkItemDto>,
        expected_revision: Option<&Revision>,
    ) -> BoxFuture<'_, Result<BookmarksDto, ClientError>> {
        let expected = expected_revision.cloned();
        let result = (|| -> Result<BookmarksDto, ClientError> {
            let (_, current_rev) = self.load_bookmarks_items()?;
            if let Some(exp) = &expected
                && exp != &current_rev
            {
                return Err(ClientError::from_problem(ProblemDetails::new(
                    ProblemCode::RevisionMismatch,
                    "Bookmarks changed since last read.",
                )));
            }
            self.save_bookmarks_items(bookmarks)
        })();
        Box::pin(async move { result })
    }

    fn update_bookmark(
        &self,
        index: usize,
        patch: BookmarkUpdateRequest,
    ) -> BoxFuture<'_, Result<BookmarksDto, ClientError>> {
        let result = (|| -> Result<BookmarksDto, ClientError> {
            let (mut items, _) = self.load_bookmarks_items()?;
            if index >= items.len() {
                return Err(ClientError::from_problem(ProblemDetails::not_found(
                    format!("Bookmark index {index} out of bounds."),
                )));
            }
            if let Some(title) = patch.title {
                let trimmed = title.trim();
                items[index].title = (!trimmed.is_empty()).then(|| trimmed.to_owned());
            }
            if let Some(new_idx) = patch.new_index {
                let item = items.remove(index);
                let clamped = new_idx.min(items.len());
                items.insert(clamped, item);
            }
            self.save_bookmarks_items(items)
        })();
        Box::pin(async move { result })
    }

    fn delete_bookmark(&self, index: usize) -> BoxFuture<'_, Result<BookmarksDto, ClientError>> {
        let result = (|| -> Result<BookmarksDto, ClientError> {
            let (mut items, _) = self.load_bookmarks_items()?;
            if index >= items.len() {
                return Err(ClientError::from_problem(ProblemDetails::not_found(
                    format!("Bookmark index {index} out of bounds."),
                )));
            }
            items.remove(index);
            self.save_bookmarks_items(items)
        })();
        Box::pin(async move { result })
    }

    fn get_explorer_order(&self) -> BoxFuture<'_, Result<ExplorerOrderDto, ClientError>> {
        let result = (|| -> Result<ExplorerOrderDto, ClientError> {
            let path = self.explorer_order_path();
            if !path.exists() {
                return Ok(ExplorerOrderDto {
                    revision: sha256_revision(b"{}"),
                    order: BTreeMap::new(),
                });
            }
            let raw = fs::read(&path)?;
            let order: BTreeMap<String, Vec<String>> = serde_json::from_slice(&raw)?;
            Ok(ExplorerOrderDto {
                revision: sha256_revision(&raw),
                order,
            })
        })();
        Box::pin(async move { result })
    }

    fn put_explorer_order(
        &self,
        order: ExplorerOrderDto,
        expected_revision: Option<&Revision>,
    ) -> BoxFuture<'_, Result<ExplorerOrderDto, ClientError>> {
        let expected = expected_revision.cloned();
        let result = (|| -> Result<ExplorerOrderDto, ClientError> {
            let path = self.explorer_order_path();
            if let Some(exp) = &expected {
                let cur_raw = if path.exists() {
                    fs::read(&path)?
                } else {
                    b"{}".to_vec()
                };
                if &sha256_revision(&cur_raw) != exp {
                    return Err(ClientError::from_problem(ProblemDetails::new(
                        ProblemCode::RevisionMismatch,
                        "Explorer order changed since last read.",
                    )));
                }
            }
            let serialized = serde_json::to_vec_pretty(&order.order)?;
            atomic_write_state(&path, &serialized)?;
            self.emit_event(ServerEvent::ExplorerOrderUpdated, None);
            Ok(ExplorerOrderDto {
                revision: sha256_revision(&serialized),
                order: order.order,
            })
        })();
        Box::pin(async move { result })
    }

    fn list_workspaces(&self) -> BoxFuture<'_, Result<WorkspaceListDto, ClientError>> {
        let result = (|| -> Result<WorkspaceListDto, ClientError> {
            let ws = workspaces::Workspaces::load(self.workspaces_path())
                .map_err(ClientError::from_local_error)?;
            let workspaces = ws
                .entries()
                .iter()
                .map(core_workspace_entry_to_dto)
                .collect::<Result<Vec<_>, _>>()?;
            Ok(WorkspaceListDto {
                active_name: ws.active().map(ToOwned::to_owned),
                workspaces,
            })
        })();
        Box::pin(async move { result })
    }

    fn get_workspace(&self, name: &str) -> BoxFuture<'_, Result<WorkspaceEntryDto, ClientError>> {
        let wanted = name.to_owned();
        let result = (|| -> Result<WorkspaceEntryDto, ClientError> {
            let ws = workspaces::Workspaces::load(self.workspaces_path())
                .map_err(ClientError::from_local_error)?;
            let entry = ws
                .entries()
                .iter()
                .find(|e| e.name == wanted)
                .ok_or_else(|| {
                    ClientError::from_problem(ProblemDetails::not_found(format!(
                        "Workspace '{wanted}' not found."
                    )))
                })?;
            core_workspace_entry_to_dto(entry)
        })();
        Box::pin(async move { result })
    }

    fn save_workspace(
        &self,
        name: &str,
        layout: WorkspaceLayoutDto,
    ) -> BoxFuture<'_, Result<WorkspaceEntryDto, ClientError>> {
        let name_owned = name.to_owned();
        let result = (|| -> Result<WorkspaceEntryDto, ClientError> {
            let mut ws = workspaces::Workspaces::load(self.workspaces_path())
                .map_err(ClientError::from_local_error)?;
            let core_layout = dto_to_core_workspace_layout(&layout);
            let now_ms = Utc::now().timestamp_millis();
            ws.save(&name_owned, core_layout, now_ms)
                .map_err(ClientError::from_local_error)?;
            let entry = ws
                .entries()
                .iter()
                .find(|e| e.name == name_owned)
                .ok_or_else(|| ClientError::Protocol("saved workspace missing".into()))?;
            let dto = core_workspace_entry_to_dto(entry)?;
            self.emit_event(ServerEvent::WorkspacesUpdated, None);
            Ok(dto)
        })();
        Box::pin(async move { result })
    }

    fn delete_workspace(&self, name: &str) -> BoxFuture<'_, Result<(), ClientError>> {
        let name_owned = name.to_owned();
        let result = (|| -> Result<(), ClientError> {
            let mut ws = workspaces::Workspaces::load(self.workspaces_path())
                .map_err(ClientError::from_local_error)?;
            if !ws.entries().iter().any(|e| e.name == name_owned) {
                return Err(ClientError::from_problem(ProblemDetails::not_found(
                    format!("Workspace '{name_owned}' not found."),
                )));
            }
            ws.remove(&name_owned)
                .map_err(ClientError::from_local_error)?;
            self.emit_event(ServerEvent::WorkspacesUpdated, None);
            Ok(())
        })();
        Box::pin(async move { result })
    }

    fn activate_workspace(
        &self,
        name: &str,
    ) -> BoxFuture<'_, Result<WorkspaceEntryDto, ClientError>> {
        let name_owned = name.to_owned();
        let result = (|| -> Result<WorkspaceEntryDto, ClientError> {
            let mut ws = workspaces::Workspaces::load(self.workspaces_path())
                .map_err(ClientError::from_local_error)?;
            ws.activate(&name_owned)
                .map_err(ClientError::from_local_error)?;
            let entry = ws
                .entries()
                .iter()
                .find(|e| e.name == name_owned)
                .ok_or_else(|| {
                    ClientError::from_problem(ProblemDetails::not_found(format!(
                        "Workspace '{name_owned}' not found."
                    )))
                })?;
            let dto = core_workspace_entry_to_dto(entry)?;
            self.emit_event(ServerEvent::WorkspacesUpdated, None);
            Ok(dto)
        })();
        Box::pin(async move { result })
    }

    fn get_table_layouts(&self) -> BoxFuture<'_, Result<TableLayoutsDto, ClientError>> {
        let result = (|| -> Result<TableLayoutsDto, ClientError> {
            let path = self.table_layouts_path();
            if !path.exists() {
                return Ok(TableLayoutsDto {
                    revision: sha256_revision(b"{}"),
                    layouts: BTreeMap::new(),
                });
            }
            let raw = fs::read(&path)?;
            let layouts: BTreeMap<String, serde_json::Value> = serde_json::from_slice(&raw)?;
            Ok(TableLayoutsDto {
                revision: sha256_revision(&raw),
                layouts,
            })
        })();
        Box::pin(async move { result })
    }

    fn put_table_layouts(
        &self,
        layouts: TableLayoutsDto,
        expected_revision: Option<&Revision>,
    ) -> BoxFuture<'_, Result<TableLayoutsDto, ClientError>> {
        let expected = expected_revision.cloned();
        let result = (|| -> Result<TableLayoutsDto, ClientError> {
            let path = self.table_layouts_path();
            if let Some(exp) = &expected {
                let cur_raw = if path.exists() {
                    fs::read(&path)?
                } else {
                    b"{}".to_vec()
                };
                if &sha256_revision(&cur_raw) != exp {
                    return Err(ClientError::from_problem(ProblemDetails::new(
                        ProblemCode::RevisionMismatch,
                        "Table layouts changed since last read.",
                    )));
                }
            }
            let serialized = serde_json::to_vec_pretty(&layouts.layouts)?;
            atomic_write_state(&path, &serialized)?;
            self.emit_event(ServerEvent::TableLayoutsUpdated, None);
            Ok(TableLayoutsDto {
                revision: sha256_revision(&serialized),
                layouts: layouts.layouts,
            })
        })();
        Box::pin(async move { result })
    }
}

// ============================================================================
// Pure Helper Functions
// ============================================================================

fn read_note_from_disk(root: &Path, path: &VaultPath) -> Result<NoteDocumentDto, ClientError> {
    let rel = Path::new(path.as_str());
    let abs = safe_existing_file(root, rel)?;
    let raw = fs::read(&abs)?;
    if raw.contains(&0) {
        return Err(ClientError::from_problem(
            ProblemDetails::unprocessable_entity("Text notes must not contain NUL bytes."),
        ));
    }
    let content = String::from_utf8(raw).map_err(|_| {
        ClientError::from_problem(ProblemDetails::unprocessable_entity(
            "Note file is not valid UTF-8.",
        ))
    })?;
    let sha = sha256_hex(content.as_bytes());
    let ts = file_timestamps(&abs);
    let analyzed = metadata::analyze(&content);
    let total_bytes = content.len() as u64;
    Ok(NoteDocumentDto {
        path: path.clone(),
        title: vault::file_title(rel),
        aliases: analyzed.aliases,
        tags: analyzed.tags,
        revision: Revision::new(format!("sha256:{sha}")),
        sha256: Some(sha),
        bytes: total_bytes,
        modified_at: ts
            .modified_ms
            .and_then(DateTime::<Utc>::from_timestamp_millis)
            .unwrap_or_else(Utc::now),
        created_at: ts
            .created_ms
            .and_then(DateTime::<Utc>::from_timestamp_millis),
        paged: total_bytes > PAGED_THRESHOLD_BYTES,
        content,
        total_bytes,
        offset: 0,
        truncated: false,
        next_offset: None,
    })
}

fn build_revision_mismatch_error(
    detail: &str,
    disk_bytes: &[u8],
    meta: &fs::Metadata,
) -> ClientError {
    let sha = sha256_hex(disk_bytes);
    let rev = Revision::new(format!("sha256:{sha}"));
    let modified_at = meta
        .modified()
        .ok()
        .and_then(system_time_to_dt)
        .unwrap_or_else(Utc::now);
    ClientError::from_problem(ProblemDetails::revision_mismatch(
        detail,
        rev,
        sha,
        modified_at,
    ))
}

fn safe_vault_target_path(
    root: &Path,
    relative: &Path,
    create_parents: bool,
) -> Result<PathBuf, ClientError> {
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        || vault::is_ignored_path(relative)
    {
        return Err(ClientError::from_problem(ProblemDetails::invalid_request(
            "Choose a visible relative path inside the vault.",
        )));
    }
    let mut parent = root.to_path_buf();
    if let Some(parents) = relative.parent() {
        for part in parents.components() {
            parent.push(part);
            match fs::symlink_metadata(&parent) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                        "Linked folders cannot be edited.",
                    )));
                }
                Ok(meta) if !meta.is_dir() => {
                    return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                        "A parent path component is not a folder.",
                    )));
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && create_parents => {
                    fs::create_dir(&parent)?;
                }
                Err(e) => return Err(ClientError::from(e)),
            }
        }
    }
    let target = root.join(relative);
    if let Ok(meta) = fs::symlink_metadata(&target)
        && meta.file_type().is_symlink()
    {
        return Err(ClientError::from_problem(ProblemDetails::invalid_request(
            "Linked files cannot be edited.",
        )));
    }
    Ok(target)
}

fn safe_vault_dir_path(
    root: &Path,
    relative: &Path,
    create_parents: bool,
) -> Result<PathBuf, ClientError> {
    safe_vault_target_path(root, relative, create_parents)
}

fn safe_existing_entry(root: &Path, relative: &Path) -> Result<PathBuf, ClientError> {
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(ClientError::from_problem(ProblemDetails::invalid_request(
            "Choose a relative path inside the vault.",
        )));
    }
    let mut cur = root.to_path_buf();
    for part in relative.components() {
        cur.push(part);
        let meta = fs::symlink_metadata(&cur)?;
        if meta.file_type().is_symlink() {
            return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                "Symlinks cannot be modified inside the vault.",
            )));
        }
    }
    Ok(cur)
}

fn atomic_write_new(target: &Path, bytes: &[u8]) -> Result<(), ClientError> {
    let parent = target
        .parent()
        .ok_or_else(|| ClientError::Io("target has no parent directory".into()))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(target).map_err(|e| {
        if e.error.kind() == std::io::ErrorKind::AlreadyExists {
            ClientError::from_problem(ProblemDetails::new(
                ProblemCode::RevisionMismatch,
                "A file already exists at this path.",
            ))
        } else {
            ClientError::Io(e.error.to_string())
        }
    })?;
    Ok(())
}

fn atomic_replace_checked(
    target: &Path,
    expected_before: &[u8],
    new_bytes: &[u8],
    permissions: Option<fs::Permissions>,
) -> Result<(), ClientError> {
    let parent = target
        .parent()
        .ok_or_else(|| ClientError::Io("target has no parent directory".into()))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    if let Some(perms) = permissions {
        let _ = fs::set_permissions(temp.path(), perms);
    }
    temp.write_all(new_bytes)?;
    temp.as_file().sync_all()?;

    // Post-temp double-check before atomic rename closes external-edit race window.
    let current_now = fs::read(target)?;
    if current_now != expected_before {
        let meta = fs::symlink_metadata(target)?;
        return Err(build_revision_mismatch_error(
            "This note changed outside Rustidian during save. Nothing was overwritten.",
            &current_now,
            &meta,
        ));
    }

    temp.persist(target)
        .map_err(|e| ClientError::Io(e.error.to_string()))?;
    Ok(())
}

fn atomic_write_state(target: &Path, bytes: &[u8]) -> Result<(), ClientError> {
    let parent = target
        .parent()
        .ok_or_else(|| ClientError::Io("state file has no parent directory".into()))?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(target)
        .map_err(|e| ClientError::Io(e.error.to_string()))?;
    Ok(())
}

fn next_conflict_copy_path(
    root: &Path,
    original: &VaultPath,
) -> Result<(VaultPath, PathBuf), ClientError> {
    let parent = original.parent().unwrap_or_else(VaultPath::root);
    let file_name = original.file_name().unwrap_or("Untitled.md");
    let p = Path::new(file_name);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("Untitled");
    let ext = p.extension().and_then(|s| s.to_str());
    for n in 0..u64::MAX {
        let suffix = if n == 0 {
            String::new()
        } else {
            format!(" {n}")
        };
        let name = match ext {
            Some(ext) if !ext.is_empty() => format!("{stem} conflict copy{suffix}.{ext}"),
            _ => format!("{stem} conflict copy{suffix}"),
        };
        let candidate = if parent.is_root() {
            VaultPath::new(&name)?
        } else {
            parent.join(&name)?
        };
        let abs = root.join(candidate.as_str());
        if fs::symlink_metadata(&abs).is_err() {
            let safe = safe_vault_target_path(root, Path::new(candidate.as_str()), true)?;
            return Ok((candidate, safe));
        }
    }
    Err(ClientError::from_problem(ProblemDetails::conflict(
        "Cannot find an available conflict copy name.",
    )))
}

fn next_unused_path(
    root: &Path,
    folder: &VaultPath,
    file_name: &str,
) -> Result<VaultPath, ClientError> {
    let p = Path::new(file_name);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("Untitled");
    let ext = p.extension().and_then(|s| s.to_str());
    for n in 0..u64::MAX {
        let name = if n == 0 {
            file_name.to_owned()
        } else {
            match ext {
                Some(ext) if !ext.is_empty() => format!("{stem} {n}.{ext}"),
                _ => format!("{stem} {n}"),
            }
        };
        let candidate = if folder.is_root() {
            VaultPath::new(&name)?
        } else {
            folder.join(&name)?
        };
        let abs = root.join(candidate.as_str());
        if fs::symlink_metadata(&abs).is_err() {
            return Ok(candidate);
        }
    }
    Err(ClientError::from_problem(ProblemDetails::conflict(
        "Cannot find an unused filename.",
    )))
}

fn apply_byte_range_edits(
    source: &str,
    edits: &[rustidian_protocol::ByteRangeEdit],
) -> Result<String, ClientError> {
    let mut sorted = edits.to_vec();
    sorted.sort_by_key(|e| (e.start_byte, e.end_byte));
    for edit in &sorted {
        if edit.start_byte > edit.end_byte
            || edit.end_byte > source.len()
            || !source.is_char_boundary(edit.start_byte)
            || !source.is_char_boundary(edit.end_byte)
        {
            return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                format!(
                    "Invalid byte range {}..{} for document of length {}.",
                    edit.start_byte,
                    edit.end_byte,
                    source.len()
                ),
            )));
        }
        if edit.replacement.as_bytes().contains(&0) {
            return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                "Patch replacement must not contain NUL bytes.",
            )));
        }
    }
    if sorted.windows(2).any(|w| w[0].end_byte > w[1].start_byte) {
        return Err(ClientError::from_problem(ProblemDetails::invalid_request(
            "Patch byte ranges must not overlap.",
        )));
    }
    let mut out = source.to_owned();
    for edit in sorted.into_iter().rev() {
        out.replace_range(edit.start_byte..edit.end_byte, &edit.replacement);
    }
    Ok(out)
}

fn move_path_safe(src: &Path, dst: &Path) -> Result<(), ClientError> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            // Cross-device fallback (e.g. /tmp vs home dir).
            copy_recursive(src, dst)?;
            if src.is_dir() {
                fs::remove_dir_all(src)?;
            } else {
                fs::remove_file(src)?;
            }
            Ok(())
        }
    }
}

fn copy_recursive(src: &Path, dst: &Path) -> Result<(), ClientError> {
    let meta = fs::symlink_metadata(src)?;
    if meta.is_dir() {
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else if meta.is_file() {
        fs::copy(src, dst)?;
    }
    Ok(())
}

fn entry_size_bytes(path: &Path) -> u64 {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => meta.len(),
        Ok(meta) if meta.is_dir() => fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| entry_size_bytes(&e.path()))
            .sum(),
        _ => 0,
    }
}

fn system_time_to_ms(time: SystemTime) -> Option<i64> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => i64::try_from(duration.as_millis()).ok(),
        Err(error) => i64::try_from(error.duration().as_millis())
            .ok()
            .and_then(i64::checked_neg),
    }
}

fn system_time_to_dt(time: SystemTime) -> Option<DateTime<Utc>> {
    system_time_to_ms(time).and_then(DateTime::<Utc>::from_timestamp_millis)
}

fn meta_to_timestamps(meta: &fs::Metadata) -> NodeTimestamps {
    NodeTimestamps {
        created_ms: meta.created().ok().and_then(system_time_to_ms),
        modified_ms: meta.modified().ok().and_then(system_time_to_ms),
        size_bytes: meta.len(),
    }
}

fn file_timestamps(path: &Path) -> NodeTimestamps {
    fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.is_file())
        .map(|m| meta_to_timestamps(&m))
        .unwrap_or_default()
}

fn char_index_to_byte(text: &str, char_idx: usize) -> usize {
    text.char_indices()
        .nth(char_idx)
        .map_or(text.len(), |(b, _)| b)
}

fn byte_to_line_1based(text: &str, byte_offset: usize) -> usize {
    let clamped = byte_offset.min(text.len());
    text[..clamped].bytes().filter(|&b| b == b'\n').count() + 1
}

fn load_or_seed_settings(
    root: &Path,
    vault_state_dir: &Path,
) -> Result<VaultSettingsDto, ClientError> {
    let path = vault_state_dir.join("settings.json");
    if path.exists() {
        let raw = fs::read(&path)?;
        let mut dto: VaultSettingsDto = serde_json::from_slice(&raw)?;
        dto.revision = sha256_revision(&raw);
        return Ok(dto);
    }
    let (core_na, _) = note_aids::Config::from_obsidian_partial(root);
    let core_rec = rustidian_core::recovery::Config::from_obsidian(root).unwrap_or_default();
    let app_json: serde_json::Value = paths::read_obsidian(root, "app.json").unwrap_or_default();
    let attachment_folder = app_json
        .get("attachmentFolderPath")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_owned();
    let always_update_links = app_json
        .get("alwaysUpdateLinks")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    let mut dto = VaultSettingsDto {
        revision: Revision::new("sha256:initial"),
        always_update_links,
        note_aids: core_to_dto_note_aids(&core_na),
        recovery_config: RecoveryConfigDto {
            interval_minutes: core_rec.interval_minutes,
            keep_days: core_rec.keep_days,
        },
        attachment_folder,
        collab: VaultCollabSettings {
            enabled: false,
            ..VaultCollabSettings::default()
        },
    };
    let bytes = serde_json::to_vec(&dto)?;
    dto.revision = sha256_revision(&bytes);
    Ok(dto)
}

fn save_settings_file(
    vault_state_dir: &Path,
    settings: &mut VaultSettingsDto,
) -> Result<(), ClientError> {
    let serialized = serde_json::to_vec_pretty(settings)?;
    settings.revision = sha256_revision(&serialized);
    let final_bytes = serde_json::to_vec_pretty(settings)?;
    atomic_write_state(&vault_state_dir.join("settings.json"), &final_bytes)
}

fn core_to_dto_note_aids(cfg: &note_aids::Config) -> NoteAidsConfigDto {
    NoteAidsConfigDto {
        templates: TemplatesConfigDto {
            folder: cfg.templates.folder.clone(),
            date_format: cfg.templates.date_format.clone(),
            time_format: cfg.templates.time_format.clone(),
        },
        daily: DailyConfigDto {
            folder: cfg.daily.folder.clone(),
            format: cfg.daily.format.clone(),
            template: cfg.daily.template.clone(),
        },
        unique: UniqueConfigDto {
            folder: cfg.unique.folder.clone(),
            format: cfg.unique.format.clone(),
            template: cfg.unique.template.clone(),
        },
        periodic: PeriodicConfigDto {
            weekly: PeriodicNoteConfigDto {
                enabled: cfg.periodic.weekly.enabled,
                format: cfg.periodic.weekly.format.clone(),
                folder: cfg.periodic.weekly.folder.clone(),
                template: cfg.periodic.weekly.template.clone(),
            },
            monthly: PeriodicNoteConfigDto {
                enabled: cfg.periodic.monthly.enabled,
                format: cfg.periodic.monthly.format.clone(),
                folder: cfg.periodic.monthly.folder.clone(),
                template: cfg.periodic.monthly.template.clone(),
            },
            quarterly: PeriodicNoteConfigDto {
                enabled: cfg.periodic.quarterly.enabled,
                format: cfg.periodic.quarterly.format.clone(),
                folder: cfg.periodic.quarterly.folder.clone(),
                template: cfg.periodic.quarterly.template.clone(),
            },
            yearly: PeriodicNoteConfigDto {
                enabled: cfg.periodic.yearly.enabled,
                format: cfg.periodic.yearly.format.clone(),
                folder: cfg.periodic.yearly.folder.clone(),
                template: cfg.periodic.yearly.template.clone(),
            },
        },
    }
}

fn dto_to_core_note_aids(dto: &NoteAidsConfigDto) -> note_aids::Config {
    note_aids::Config {
        templates: note_aids::Templates {
            folder: dto.templates.folder.clone(),
            date_format: dto.templates.date_format.clone(),
            time_format: dto.templates.time_format.clone(),
        },
        daily: note_aids::Daily {
            folder: dto.daily.folder.clone(),
            format: dto.daily.format.clone(),
            template: dto.daily.template.clone(),
        },
        unique: note_aids::Unique {
            folder: dto.unique.folder.clone(),
            format: dto.unique.format.clone(),
            template: dto.unique.template.clone(),
        },
        periodic: note_aids::Periodic {
            weekly: note_aids::PeriodicNote {
                enabled: dto.periodic.weekly.enabled,
                format: dto.periodic.weekly.format.clone(),
                folder: dto.periodic.weekly.folder.clone(),
                template: dto.periodic.weekly.template.clone(),
            },
            monthly: note_aids::PeriodicNote {
                enabled: dto.periodic.monthly.enabled,
                format: dto.periodic.monthly.format.clone(),
                folder: dto.periodic.monthly.folder.clone(),
                template: dto.periodic.monthly.template.clone(),
            },
            quarterly: note_aids::PeriodicNote {
                enabled: dto.periodic.quarterly.enabled,
                format: dto.periodic.quarterly.format.clone(),
                folder: dto.periodic.quarterly.folder.clone(),
                template: dto.periodic.quarterly.template.clone(),
            },
            yearly: note_aids::PeriodicNote {
                enabled: dto.periodic.yearly.enabled,
                format: dto.periodic.yearly.format.clone(),
                folder: dto.periodic.yearly.folder.clone(),
                template: dto.periodic.yearly.template.clone(),
            },
        },
    }
}

fn dto_to_core_graph_options(
    opts: &GraphOptionsDto,
    depth: usize,
    incoming: bool,
    outgoing: bool,
    neighbor_links: bool,
) -> graph::Options {
    graph::Options {
        filter: opts.filter.clone(),
        focus: graph::Focus {
            author: opts.focus.author.iter().map(PathBuf::from).collect(),
            note_type: opts.focus.note_type.iter().cloned().collect(),
            folder: opts.focus.folder.iter().map(PathBuf::from).collect(),
            show_authors: opts.focus.show_authors,
        },
        groups: opts
            .groups
            .iter()
            .map(|g| graph::Group {
                query: g.query.clone(),
                color: g.color,
            })
            .collect(),
        tags: opts.tags,
        attachments: opts.attachments,
        existing_only: opts.existing_only,
        orphans: opts.orphans,
        depth,
        incoming,
        outgoing,
        neighbor_links,
    }
}

fn build_graph_dto(root: &Path, vault: &Vault, g: &Graph, view: &graph::View) -> GraphDto {
    let nodes = view
        .nodes
        .iter()
        .map(|&idx| {
            let node = &g.nodes[idx];
            let kind = match node.kind {
                graph::Kind::Note => GraphNodeKind::Note,
                graph::Kind::Unresolved => GraphNodeKind::Unresolved,
                graph::Kind::Attachment => GraphNodeKind::Attachment,
                graph::Kind::Tag => GraphNodeKind::Tag,
                graph::Kind::Author => GraphNodeKind::Author,
            };
            let ts = if matches!(node.kind, graph::Kind::Note | graph::Kind::Attachment) {
                file_timestamps(&root.join(&node.path))
            } else {
                NodeTimestamps::default()
            };
            GraphNodeDto {
                index: idx,
                path: node.path.to_string_lossy().into_owned(),
                label: node.label.clone(),
                kind,
                created_at: ts
                    .created_ms
                    .and_then(DateTime::<Utc>::from_timestamp_millis),
                modified_at: ts
                    .modified_ms
                    .and_then(DateTime::<Utc>::from_timestamp_millis),
            }
        })
        .collect();
    let edges = view
        .edges
        .iter()
        .map(|e| GraphEdgeDto {
            from: e.from,
            to: e.to,
        })
        .collect();
    let groups = view
        .groups
        .iter()
        .map(|(node_idx, group_idx)| (node_idx.to_string(), *group_idx))
        .collect();
    GraphDto {
        vault_revision: vault.revision(),
        nodes,
        edges,
        groups,
        orphans: view.orphans.clone(),
    }
}

fn core_view_to_dto(view: tab::View) -> TabViewMode {
    match view {
        tab::View::Source => TabViewMode::Source,
        tab::View::Read => TabViewMode::Reading,
        tab::View::Live | tab::View::Split | tab::View::Graph => TabViewMode::LivePreview,
    }
}

fn dto_view_to_core(view: TabViewMode) -> tab::View {
    match view {
        TabViewMode::Source => tab::View::Source,
        TabViewMode::LivePreview => tab::View::Live,
        TabViewMode::Reading => tab::View::Read,
    }
}

fn core_workspace_entry_to_dto(
    entry: &workspaces::Entry,
) -> Result<WorkspaceEntryDto, ClientError> {
    let tabs = entry
        .layout
        .tabs
        .iter()
        .map(|t| {
            let path = if t.path.as_os_str().is_empty() {
                VaultPath::root()
            } else {
                path_to_vault_path(&t.path).ok_or_else(|| {
                    ClientError::Protocol(format!("invalid workspace tab path {:?}", t.path))
                })?
            };
            Ok(SavedTabDto {
                path,
                view: core_view_to_dto(t.view),
                editing_view: core_view_to_dto(t.editing_view),
                pinned: t.pinned,
            })
        })
        .collect::<Result<Vec<_>, ClientError>>()?;
    let layout = WorkspaceLayoutDto {
        tabs,
        active: entry.layout.active,
        left: entry.layout.left,
        right: entry.layout.right,
        left_width: entry.layout.left_width,
        right_width: entry.layout.right_width,
        right_tab: entry.layout.right_tab,
    };
    let rev_bytes = serde_json::to_vec(&layout)?;
    Ok(WorkspaceEntryDto {
        name: entry.name.clone(),
        revision: sha256_revision(&rev_bytes),
        modified_ms: entry.modified_ms,
        layout,
    })
}

fn dto_to_core_workspace_layout(dto: &WorkspaceLayoutDto) -> workspaces::Layout {
    workspaces::Layout {
        tabs: dto
            .tabs
            .iter()
            .map(|t| workspaces::SavedTab {
                path: PathBuf::from(t.path.as_str()),
                view: dto_view_to_core(t.view),
                editing_view: dto_view_to_core(t.editing_view),
                pinned: t.pinned,
            })
            .collect(),
        active: dto.active,
        left: dto.left,
        right: dto.right,
        left_width: dto.left_width,
        right_width: dto.right_width,
        right_tab: dto.right_tab,
    }
}
