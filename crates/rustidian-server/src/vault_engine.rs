//! Server vault registry, safe atomic disk I/O, `rustidian-core` indexing/query/dataview/
//! graph/note-aids/recovery integration, server-side trash, and `notify` watcher bridge.

use crate::{
    config::ServerConfig,
    error::{ApiError, ApiResult, ServerError},
    events::EventBroker,
    store::{ServerStore, StoredTrashItem, StoredTrashRecord, VaultRecord},
};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use rustidian_core::{
    dataview,
    graph::{self, Graph},
    html_import, metadata, note_aids, paths, query,
    recovery::{self, Change, History},
    search,
    snapshot::{path_to_vault_path, sha256_hex, sha256_revision},
    structure, tab,
    vault::{self, Document, Vault},
    workspaces,
};
use rustidian_protocol::{
    AttachmentSummary, BacklinksDto, BlockDto, BookmarkItemDto, ByteRangeDto, ConflictResolution,
    CopyEntryResponse, CreateDrawingRequest, CreateNoteRequest, CreateVaultRequest, DailyConfigDto,
    DataviewCellDto, DataviewOutcomeDto, DataviewStatus, DataviewTableDto, DiffChangeKind,
    DiffLineDto, EntryKind, FileMatchDto, GraphDto, GraphEdgeDto, GraphFacetsDto, GraphNodeDto,
    GraphNodeKind, GraphOptionsDto, HeadingDto, ImportAttachmentRequest, ImportHtmlRequest,
    LinkKind, LinkedMentionDto, LocalGraphRequestDto, MatchedFragmentDto, MatchedFragmentKind,
    MoveEntriesResult, MovedEntryDto, NodeTimestamps, NoteAidDocumentDto, NoteAidsConfigDto,
    NoteBlocksDto, NoteDocumentDto, NoteLinksDto, NoteOutlineDto, NotePropertiesDto, NoteSummary,
    OutgoingLinkDto, PaginatedResponse, PeriodicConfigDto, PeriodicGranularity,
    PeriodicNoteConfigDto, ProblemDetails, QueryResultDto, RecoveryConfigDto, RecoveryDiffDto,
    RecoveryFileDto, RecoveryRestoreRequest, RecoveryVersionContentDto, RecoveryVersionDto,
    RenameOutcomeDto, RenamePlanDto, RenameRewriteDto, ResolveLinkResponse, ResolvedTargetKind,
    RestoredPathDto, Revision, SaveNoteRequest, SaveNoteResult, SavedTabDto, SearchQueryMatchDto,
    ServerEvent, TabViewMode, TemplateSummaryDto, TemplatesConfigDto, TrashEntryDto, TrashReceipt,
    TrashReceiptId, TrashRestoreResult, TreeFileItemDto, UniqueConfigDto, UniqueNoteMode,
    UniqueNoteRequest, UniqueNoteResponse, VaultCollabSettings, VaultConfigDto, VaultDetailDto,
    VaultId, VaultPath, VaultPermission, VaultSettingsDto, VaultSettingsPatch, VaultStatusDto,
    VaultSummary, VaultTreeDto, WorkspaceEntryDto, WorkspaceLayoutDto,
};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub const PAGED_THRESHOLD_BYTES: u64 = 262_144;

/// Callback invoked by the `notify` watcher when an out-of-band external filesystem edit is
/// detected on a note path. Wired to `CollabManager::on_external_fs_change`.
pub type ExternalFsHook = Arc<dyn Fn(VaultId, VaultPath) + Send + Sync>;

/// `(referrer_path, old_text, new_text)` recorded when link rewriting updates a note.
pub type RewrittenNoteDiff = (VaultPath, String, String);

/// Live state for a single registered vault.
pub struct ManagedVault {
    pub id: VaultId,
    pub root: PathBuf,
    pub vault: Arc<RwLock<Vault>>,
    pub history: History,
    self_writes: Arc<Mutex<HashMap<VaultPath, (String, Instant)>>>,
    _watcher: Mutex<Option<RecommendedWatcher>>,
}

impl ManagedVault {
    /// Marks `(path, sha256)` as recently written by the server so the `notify` watcher
    /// deduplicates self-writes and avoids spurious external-FS ingestion.
    pub fn record_self_write(&self, path: &VaultPath, sha256: &str) {
        let mut map = self.self_writes.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        map.retain(|_, (_, ts)| now.duration_since(*ts) < Duration::from_secs(5));
        map.insert(path.clone(), (sha256.to_owned(), now));
    }

    /// Returns `true` if `(path, sha256)` matches a recent server write.
    pub fn is_recent_self_write(&self, path: &VaultPath, sha256: &str) -> bool {
        let map = self.self_writes.lock().unwrap_or_else(|e| e.into_inner());
        map.get(path).is_some_and(|(h, ts)| {
            h == sha256 && Instant::now().duration_since(*ts) < Duration::from_secs(3)
        })
    }

    /// Safely reads a regular non-symlink note from disk.
    pub fn read_note_disk(&self, path: &VaultPath) -> ApiResult<NoteDocumentDto> {
        read_note_from_disk(&self.root, path, None, None)
    }

    /// Safely reads a note from disk with optional UTF-8-boundary-aligned paging.
    pub fn read_note_disk_paged(
        &self,
        path: &VaultPath,
        offset: Option<u64>,
        limit: Option<u64>,
    ) -> ApiResult<NoteDocumentDto> {
        read_note_from_disk(&self.root, path, offset, limit)
    }

    /// Atomically writes exact UTF-8 bytes for `path` (preserving permissions, rejecting symlinks
    /// and NUL bytes) and updates the in-memory `Vault` index.
    pub fn atomic_write_note_raw(
        &self,
        path: &VaultPath,
        content: &str,
        expected_disk_bytes: Option<&[u8]>,
    ) -> ApiResult<(Revision, String, DateTime<Utc>, bool)> {
        if content.as_bytes().contains(&0) {
            return Err(ApiError::invalid_request(
                "Note content must not contain NUL bytes.",
            ));
        }
        let rel = Path::new(path.as_str());
        let abs = safe_vault_target_path(&self.root, rel, true)?;
        let sha = sha256_hex(content.as_bytes());
        self.record_self_write(path, &sha);

        let created = match fs::symlink_metadata(&abs) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(ApiError::invalid_request(
                        "Cannot write over a symlink or non-regular file.",
                    ));
                }
                let baseline = match expected_disk_bytes {
                    Some(b) => b.to_vec(),
                    None => fs::read(&abs)?,
                };
                atomic_replace_checked(
                    &abs,
                    &baseline,
                    content.as_bytes(),
                    Some(meta.permissions()),
                )?;
                false
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                atomic_write_new(&abs, content.as_bytes())?;
                true
            }
            Err(e) => return Err(ApiError::from(e)),
        };

        self.commit_note_in_index(path, content);
        let rev = Revision::new(format!("sha256:{sha}"));
        let ts = file_timestamps(&abs);
        let modified_at = ts
            .modified_ms
            .and_then(DateTime::<Utc>::from_timestamp_millis)
            .unwrap_or_else(Utc::now);
        Ok((rev, sha, modified_at, created))
    }

    /// Updates the in-memory `Vault` index for `path` without a full re-walk.
    pub fn commit_note_in_index(&self, path: &VaultPath, content: &str) {
        let mut doc = Document::new(PathBuf::from(path.as_str()));
        doc.text = content.to_owned();
        let mut vault = self.vault.write().unwrap_or_else(|e| e.into_inner());
        vault.commit_save(&mut doc, content.to_owned());
        let mut cur = path.parent();
        let mut added = false;
        while let Some(folder) = cur {
            if folder.is_root() {
                break;
            }
            let pb = PathBuf::from(folder.as_str());
            if !vault.folders.contains(&pb) {
                vault.folders.push(pb);
                added = true;
            }
            cur = folder.parent();
        }
        if added {
            vault.folders.sort();
            vault.folders.dedup();
        }
    }

    /// Re-indexes the vault from disk.
    pub fn refresh_from_disk(&self) -> ApiResult<()> {
        let fresh = Vault::open(&self.root).map_err(ApiError::from_core_error)?;
        *self.vault.write().unwrap_or_else(|e| e.into_inner()) = fresh;
        Ok(())
    }

    #[must_use]
    pub fn revision(&self) -> u64 {
        self.vault
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .revision()
    }
}

/// Multi-vault registry coordinating `ServerStore`, `ManagedVault`s, `EventBroker`, and watchers.
pub struct VaultRegistry {
    config: ServerConfig,
    store: Arc<ServerStore>,
    events: Arc<EventBroker>,
    vaults: RwLock<HashMap<VaultId, Arc<ManagedVault>>>,
    external_fs_hook: RwLock<Option<ExternalFsHook>>,
}

impl VaultRegistry {
    /// Initializes the registry from persisted `ServerStore` vaults and `config.initial_vaults`.
    pub fn new(
        config: ServerConfig,
        store: Arc<ServerStore>,
        events: Arc<EventBroker>,
    ) -> Result<Self, ServerError> {
        let registry = Self {
            config,
            store,
            events,
            vaults: RwLock::new(HashMap::new()),
            external_fs_hook: RwLock::new(None),
        };

        // Load previously persisted vaults.
        let persisted = registry
            .store
            .list_vaults()
            .map_err(|e| ServerError(e.problem.to_string()))?;
        for rec in persisted {
            if rec.root_path.is_dir() {
                let _ = registry.mount_existing_record(&rec);
            }
        }

        // Register/mount any CLI-configured initial vaults.
        for (raw_id, path) in registry.config.initial_vaults.clone() {
            let vid = VaultId::new(raw_id.clone());
            let canonical = fs::canonicalize(&path).unwrap_or(path);
            if !canonical.is_dir() {
                return Err(ServerError(format!(
                    "initial vault '{}' directory does not exist: {}",
                    raw_id,
                    canonical.display()
                )));
            }
            let rec = if let Some(existing) = registry
                .store
                .get_vault(&vid)
                .map_err(|e| ServerError(e.problem.to_string()))?
            {
                existing
            } else {
                let name = canonical
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(raw_id.as_str())
                    .to_owned();
                let new_rec = default_vault_record(
                    vid.clone(),
                    name,
                    canonical.clone(),
                    VaultPermission::None,
                );
                registry
                    .store
                    .put_vault(&new_rec)
                    .map_err(|e| ServerError(e.problem.to_string()))?;
                new_rec
            };
            registry
                .mount_existing_record(&rec)
                .map_err(|e| ServerError(e.problem.to_string()))?;
        }

        Ok(registry)
    }

    /// Registers the external-FS callback (wired to `CollabManager` during `AppState` bootstrap).
    pub fn set_external_fs_hook(&self, hook: ExternalFsHook) {
        *self
            .external_fs_hook
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    fn mount_existing_record(&self, rec: &VaultRecord) -> ApiResult<Arc<ManagedVault>> {
        if let Some(existing) = self
            .vaults
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&rec.id)
            .cloned()
        {
            return Ok(existing);
        }

        let vault = Vault::open(&rec.root_path).map_err(ApiError::from_core_error)?;
        let recovery_dir = self.config.state_dir.join("recovery");
        fs::create_dir_all(&recovery_dir)?;
        let history = History::at(recovery_dir.join(format!("{}.redb", rec.id.as_str())));
        let self_writes = Arc::new(Mutex::new(HashMap::new()));
        let vault_arc = Arc::new(RwLock::new(vault));

        let managed = Arc::new(ManagedVault {
            id: rec.id.clone(),
            root: rec.root_path.clone(),
            vault: vault_arc,
            history,
            self_writes,
            _watcher: Mutex::new(None),
        });

        self.start_watcher(Arc::clone(&managed));

        self.vaults
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(rec.id.clone(), Arc::clone(&managed));
        Ok(managed)
    }

    fn start_watcher(&self, managed: Arc<ManagedVault>) {
        let root = managed.root.clone();
        let vault_id = managed.id.clone();
        let events = Arc::clone(&self.events);
        let managed_weak = Arc::downgrade(&managed);
        let (raw_tx, raw_rx) = std::sync::mpsc::channel::<notify::Result<Event>>();

        let Ok(mut watcher) = notify::recommended_watcher(move |res| {
            let _ = raw_tx.send(res);
        }) else {
            return;
        };
        if watcher.watch(&root, RecursiveMode::Recursive).is_err() {
            return;
        }
        *managed._watcher.lock().unwrap_or_else(|e| e.into_inner()) = Some(watcher);

        // Clone hook slot handle via Arc if we want dynamic lookup; capture a simple cloneable hook if set later:
        // We spawn a lightweight debouncing OS thread (150 ms burst window) that re-reads disk changes.
        let hook_ref = self
            .external_fs_hook
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let hook_holder = Arc::new(RwLock::new(hook_ref));
        // Store weak reference polling via a background thread that checks external writes.
        let _ = std::thread::Builder::new()
            .name(format!("rstd-watch-{}", vault_id.as_str()))
            .spawn(move || {
                let mut pending: Vec<PathBuf> = Vec::new();
                loop {
                    let next = if pending.is_empty() {
                        match raw_rx.recv() {
                            Ok(ev) => Some(ev),
                            Err(_) => break,
                        }
                    } else {
                        match raw_rx.recv_timeout(Duration::from_millis(150)) {
                            Ok(ev) => Some(ev),
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    };

                    if let Some(Ok(event)) = next {
                        if matches!(
                            event.kind,
                            EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
                        ) {
                            pending.extend(event.paths);
                        }
                        continue;
                    }

                    // Debounce window elapsed: process coalesced paths.
                    let Some(managed) = managed_weak.upgrade() else {
                        break;
                    };
                    let mut batch = std::mem::take(&mut pending);
                    batch.sort();
                    batch.dedup();

                    for abs in batch {
                        let Ok(rel) = abs.strip_prefix(&root) else {
                            continue;
                        };
                        if vault::is_ignored_path(rel) {
                            continue;
                        }
                        let Some(vp) = path_to_vault_path(rel) else {
                            continue;
                        };
                        if vault::is_text_document(rel) {
                            match fs::symlink_metadata(&abs) {
                                Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {
                                    if let Ok(bytes) = fs::read(&abs) {
                                        let sha = sha256_hex(&bytes);
                                        if managed.is_recent_self_write(&vp, &sha) {
                                            continue;
                                        }
                                        if let Ok(text) = String::from_utf8(bytes)
                                            && !text.as_bytes().contains(&0)
                                        {
                                            let meta_info = metadata::analyze(&text);
                                            managed.commit_note_in_index(&vp, &text);
                                            let ts = file_timestamps(&abs);
                                            events.publish(
                                                &vault_id,
                                                managed.revision(),
                                                ServerEvent::NoteUpserted {
                                                    path: vp.clone(),
                                                    revision: Revision::new(format!(
                                                        "sha256:{sha}"
                                                    )),
                                                    timestamps: ts,
                                                    aliases: meta_info.aliases,
                                                    tags: meta_info.tags,
                                                },
                                                None,
                                            );
                                            if let Some(hook) = hook_holder
                                                .read()
                                                .unwrap_or_else(|e| e.into_inner())
                                                .as_ref()
                                            {
                                                hook(vault_id.clone(), vp);
                                            }
                                        }
                                    }
                                }
                                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                                    let _ = managed.refresh_from_disk();
                                    events.publish(
                                        &vault_id,
                                        managed.revision(),
                                        ServerEvent::NoteDeleted { path: vp },
                                        None,
                                    );
                                }
                                _ => {}
                            }
                        }
                    }
                }
            });
    }

    /// Re-attaches external-FS watchers after `set_external_fs_hook` is installed at startup.
    pub fn restart_watchers_with_hook(&self, hook: ExternalFsHook) {
        self.set_external_fs_hook(hook);
        let all: Vec<Arc<ManagedVault>> = self
            .vaults
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        for m in all {
            *m._watcher.lock().unwrap_or_else(|e| e.into_inner()) = None;
            self.start_watcher(m);
        }
    }

    /// Returns a mounted `ManagedVault` and its persisted `VaultRecord`.
    pub fn get(&self, vault_id: &VaultId) -> ApiResult<(Arc<ManagedVault>, VaultRecord)> {
        let rec = self.store.get_vault(vault_id)?.ok_or_else(|| {
            ApiError::not_found(format!("Vault '{}' not found.", vault_id.as_str()))
        })?;
        let managed = self.mount_existing_record(&rec)?;
        Ok((managed, rec))
    }

    /// Registers and mounts a new vault (`POST /v1/vaults`).
    pub fn create_vault(
        &self,
        req: CreateVaultRequest,
    ) -> ApiResult<(Arc<ManagedVault>, VaultRecord)> {
        let name = req.name.trim().to_owned();
        if name.is_empty() {
            return Err(ApiError::invalid_request("Vault name must not be empty."));
        }
        let vid = req.id.unwrap_or_else(|| {
            let slug: String = name
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() {
                        c.to_ascii_lowercase()
                    } else {
                        '-'
                    }
                })
                .collect();
            let trimmed = slug.trim_matches('-');
            if trimmed.is_empty() {
                VaultId::new(format!("vlt_{}", &Uuid::new_v4().simple().to_string()[..8]))
            } else {
                VaultId::new(trimmed.to_owned())
            }
        });

        if self.store.get_vault(&vid)?.is_some() {
            return Err(ApiError::conflict(format!(
                "Vault '{}' already exists.",
                vid.as_str()
            )));
        }

        let base_root = self
            .config
            .vaults_root
            .clone()
            .unwrap_or_else(|| self.config.state_dir.join("vaults"));
        fs::create_dir_all(&base_root)?;
        let subdir = req
            .subdir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(vid.as_str());
        let vp_subdir = VaultPath::new(subdir)?;
        let root_path = base_root.join(vp_subdir.as_str());
        if !root_path.exists() {
            if req.create_if_missing {
                fs::create_dir_all(&root_path)?;
            } else {
                return Err(ApiError::not_found(format!(
                    "Vault directory '{}' does not exist.",
                    vp_subdir
                )));
            }
        }
        let canonical = fs::canonicalize(&root_path).unwrap_or(root_path);
        let rec = default_vault_record(vid, name, canonical, req.default_permission);
        self.store.put_vault(&rec)?;
        let managed = self.mount_existing_record(&rec)?;
        Ok((managed, rec))
    }

    /// Unregisters (and optionally deletes) a vault.
    pub fn delete_vault(&self, vault_id: &VaultId, delete_files: bool) -> ApiResult<()> {
        let Some(rec) = self.store.get_vault(vault_id)? else {
            return Err(ApiError::not_found(format!(
                "Vault '{}' not found.",
                vault_id.as_str()
            )));
        };
        self.vaults
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(vault_id);
        self.store.delete_vault(vault_id)?;
        self.events.remove_vault(vault_id);
        if delete_files && rec.root_path.exists() {
            let _ = fs::remove_dir_all(&rec.root_path);
        }
        Ok(())
    }

    /// Builds a `VaultSummary` for `rec` with the caller's effective `permission`.
    pub fn build_summary(
        &self,
        rec: &VaultRecord,
        permission: VaultPermission,
    ) -> ApiResult<VaultSummary> {
        let managed = self.mount_existing_record(rec)?;
        let vault = managed.vault.read().unwrap_or_else(|e| e.into_inner());
        Ok(VaultSummary {
            id: rec.id.clone(),
            name: rec.name.clone(),
            pinned: rec.pinned,
            loose: rec.loose,
            permission,
            note_count: vault.notes.len() as u64,
            attachment_count: vault.attachments.len() as u64,
            folder_count: vault.folders.len() as u64,
            revision: vault.revision(),
            content_indexed: vault.content_indexed(),
        })
    }

    /// Builds a `VaultDetailDto` for `rec`.
    pub fn build_detail(
        &self,
        rec: &VaultRecord,
        permission: VaultPermission,
    ) -> ApiResult<VaultDetailDto> {
        let summary = self.build_summary(rec, permission)?;
        let managed = self.mount_existing_record(rec)?;
        let warnings = managed
            .vault
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .warnings
            .clone();
        let etag = format!("vlt-{}-{}", rec.id.as_str(), summary.revision);
        Ok(VaultDetailDto {
            summary,
            etag,
            default_permission: rec.default_permission,
            index_time_ms: None,
            warnings,
            created_at: Some(rec.created_at),
        })
    }

    /// Builds a `VaultStatusDto`.
    pub fn build_status(&self, managed: &ManagedVault) -> VaultStatusDto {
        let vault = managed.vault.read().unwrap_or_else(|e| e.into_inner());
        let total = vault.notes.len() as u64;
        VaultStatusDto {
            vault_id: managed.id.clone(),
            revision: vault.revision(),
            content_indexed: vault.content_indexed(),
            indexing: false,
            processed: total,
            total,
            index_time_ms: None,
            busy_notes: vault
                .busy_notes()
                .iter()
                .filter_map(|p| path_to_vault_path(p))
                .collect(),
            warnings: vault.warnings.clone(),
        }
    }

    /// Builds a `VaultTreeDto` (Phase 1 startup tree).
    pub fn build_tree(&self, managed: &ManagedVault, rec: &VaultRecord) -> VaultTreeDto {
        let vault = managed.vault.read().unwrap_or_else(|e| e.into_inner());
        let mut notes = Vec::with_capacity(vault.notes.len());
        for note in &vault.notes {
            let Some(vp) = path_to_vault_path(&note.path) else {
                continue;
            };
            let abs = managed.root.join(&note.path);
            let ts = file_timestamps(&abs);
            let rev = if vault.content_indexed() {
                Some(sha256_revision(note.text.as_bytes()))
            } else {
                None
            };
            notes.push(TreeFileItemDto {
                path: vp,
                bytes: ts.size_bytes,
                revision: rev,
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
            let abs = managed.root.join(att);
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
            .filter_map(|f| path_to_vault_path(f))
            .collect();
        VaultTreeDto {
            vault_id: managed.id.clone(),
            loose: rec.loose,
            revision: vault.revision(),
            notes,
            attachments,
            folders,
            warnings: vault.warnings.clone(),
        }
    }

    /// Paginated `GET /v1/vaults/{vault_id}/notes`.
    pub fn list_notes(
        &self,
        managed: &ManagedVault,
        prefix: Option<&str>,
        tag: Option<&str>,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> PaginatedResponse<NoteSummary> {
        let vault = managed.vault.read().unwrap_or_else(|e| e.into_inner());
        let lim = limit
            .unwrap_or(100)
            .clamp(1, self.config.limits.max_list_limit) as usize;
        let offset = cursor.and_then(|c| c.parse::<usize>().ok()).unwrap_or(0);
        let tag_filter = tag.map(|t| t.trim_start_matches('#').to_ascii_lowercase());

        let mut summaries = Vec::new();
        for note in &vault.notes {
            let Some(vp) = path_to_vault_path(&note.path) else {
                continue;
            };
            if let Some(pref) = prefix.filter(|p| !p.is_empty())
                && !vp.as_str().starts_with(pref)
            {
                continue;
            }
            if let Some(tf) = &tag_filter
                && !note
                    .tags
                    .iter()
                    .any(|t| t.trim_start_matches('#').eq_ignore_ascii_case(tf))
            {
                continue;
            }
            let abs = managed.root.join(&note.path);
            let ts = file_timestamps(&abs);
            let bytes = note.text.len() as u64;
            let sha = sha256_hex(note.text.as_bytes());
            summaries.push(NoteSummary {
                path: vp,
                title: note.title(),
                aliases: note.aliases.clone(),
                tags: note.tags.clone(),
                revision: Revision::new(format!("sha256:{sha}")),
                sha256: Some(sha),
                bytes,
                modified_at: ts
                    .modified_ms
                    .and_then(DateTime::<Utc>::from_timestamp_millis)
                    .unwrap_or_else(Utc::now),
                created_at: ts
                    .created_ms
                    .and_then(DateTime::<Utc>::from_timestamp_millis),
                paged: bytes >= PAGED_THRESHOLD_BYTES,
            });
        }
        summaries.sort_by(|a, b| a.path.cmp(&b.path));
        let remaining: Vec<_> = summaries.into_iter().skip(offset).collect();
        let next_cursor = if remaining.len() > lim {
            Some((offset + lim).to_string())
        } else {
            None
        };
        PaginatedResponse {
            items: remaining.into_iter().take(lim).collect(),
            next_cursor,
        }
    }

    /// Reads read-only `.obsidian/*.json` defaults + current mutable settings (`GET .../config`).
    pub fn build_vault_config(&self, managed: &ManagedVault, rec: &VaultRecord) -> VaultConfigDto {
        let mut obsidian_defaults = BTreeMap::new();
        let mut attachment_folder_path = rec.settings.attachment_folder.clone();
        for name in [
            "app.json",
            "appearance.json",
            "file-recovery.json",
            "templates.json",
            "daily-notes.json",
            "zk-prefixer.json",
            "plugins/periodic-notes/data.json",
        ] {
            if let Ok(val) = paths::read_obsidian::<serde_json::Value>(&managed.root, name) {
                if name == "app.json"
                    && attachment_folder_path.is_empty()
                    && let Some(folder) = val.get("attachmentFolderPath").and_then(|v| v.as_str())
                {
                    attachment_folder_path = folder.to_owned();
                }
                obsidian_defaults.insert(name.to_owned(), val);
            }
        }
        VaultConfigDto {
            vault_id: managed.id.clone(),
            revision: rec.settings.revision.clone(),
            attachment_folder_path,
            obsidian_defaults,
            settings: rec.settings.clone(),
        }
    }

    /// Updates mutable `VaultSettingsDto` (`PATCH .../settings`).
    pub fn update_settings(
        &self,
        rec: &mut VaultRecord,
        patch: VaultSettingsPatch,
    ) -> ApiResult<VaultSettingsDto> {
        if let Some(v) = patch.always_update_links {
            rec.settings.always_update_links = v;
        }
        if let Some(v) = patch.note_aids {
            rec.settings.note_aids = v;
        }
        if let Some(v) = patch.recovery_config {
            rec.settings.recovery_config = v;
        }
        if let Some(v) = patch.attachment_folder {
            rec.settings.attachment_folder = v;
        }
        if let Some(cp) = patch.collab {
            if let Some(v) = cp.enabled {
                rec.settings.collab.enabled = v;
            }
            if let Some(v) = cp.max_editors_per_note {
                rec.settings.collab.max_editors_per_note = v.clamp(1, 256);
            }
            if let Some(v) = cp.flush_debounce_ms {
                rec.settings.collab.flush_debounce_ms = v.clamp(250, 10_000);
            }
            if let Some(v) = cp.show_agent_presence {
                rec.settings.collab.show_agent_presence = v;
            }
            if let Some(v) = cp.excalidraw_crdt {
                rec.settings.collab.excalidraw_crdt = v;
            }
        }
        let bytes = serde_json::to_vec(&rec.settings)?;
        rec.settings.revision = sha256_revision(&bytes);
        self.store.put_vault(rec)?;
        self.events
            .publish(&rec.id, 0, ServerEvent::ConfigChanged, None);
        Ok(rec.settings.clone())
    }

    /// Saves a note on disk with CAS (`If-Match` / `If-None-Match`) and `on_conflict` handling.
    pub fn save_note_disk(
        &self,
        managed: &ManagedVault,
        req: SaveNoteRequest,
        active_collab: Option<(bool, u32)>,
    ) -> ApiResult<SaveNoteResult> {
        let path = req
            .path
            .ok_or_else(|| ApiError::invalid_request("SaveNoteRequest.path is required."))?;
        if req.content.len() as u64 > self.config.limits.max_note_bytes {
            return Err(ApiError::payload_too_large(format!(
                "Note exceeds max_note_bytes ({})",
                self.config.limits.max_note_bytes
            )));
        }
        if req.content.as_bytes().contains(&0) {
            return Err(ApiError::invalid_request(
                "Note content must not contain NUL bytes.",
            ));
        }
        let rel = Path::new(path.as_str());
        if !vault::is_text_document(rel) {
            return Err(ApiError::invalid_request(
                "Choose a supported Markdown, text, or source-code file.",
            ));
        }

        let abs = safe_vault_target_path(&managed.root, rel, true)?;
        let existing = match fs::symlink_metadata(&abs) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(ApiError::invalid_request(
                        "Cannot write over a symlink or non-regular file.",
                    ));
                }
                Some((fs::read(&abs)?, meta))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(ApiError::from(e)),
        };

        let mut conflict_copy_of = None;
        let mut snapshot_version_id = None;
        let final_path: VaultPath;
        let final_abs: PathBuf;
        let created: bool;

        let new_sha = sha256_hex(req.content.as_bytes());

        match (&req.expected_revision, &existing) {
            (None, Some((disk_bytes, meta))) => match req.on_conflict {
                ConflictResolution::Fail => {
                    return Err(build_revision_mismatch_error(
                        "A note already exists at this path.",
                        disk_bytes,
                        meta,
                        active_collab,
                    ));
                }
                ConflictResolution::Copy => {
                    let (copy_vp, copy_abs) = next_conflict_copy_path(&managed.root, &path)?;
                    managed.record_self_write(&copy_vp, &new_sha);
                    atomic_write_new(&copy_abs, req.content.as_bytes())?;
                    conflict_copy_of = Some(path.clone());
                    final_path = copy_vp;
                    final_abs = copy_abs;
                    created = true;
                }
                ConflictResolution::Overwrite => {
                    snapshot_version_id = capture_displaced_snapshot(managed, &path, disk_bytes);
                    managed.record_self_write(&path, &new_sha);
                    atomic_replace_checked(
                        &abs,
                        disk_bytes,
                        req.content.as_bytes(),
                        Some(meta.permissions()),
                    )?;
                    final_path = path.clone();
                    final_abs = abs;
                    created = false;
                }
            },
            (None, None) => {
                managed.record_self_write(&path, &new_sha);
                atomic_write_new(&abs, req.content.as_bytes())?;
                final_path = path.clone();
                final_abs = abs;
                created = true;
            }
            (Some(_expected), None) => match req.on_conflict {
                ConflictResolution::Fail => {
                    return Err(ApiError::not_found(format!(
                        "Note '{}' no longer exists on disk.",
                        path
                    )));
                }
                ConflictResolution::Copy | ConflictResolution::Overwrite => {
                    managed.record_self_write(&path, &new_sha);
                    atomic_write_new(&abs, req.content.as_bytes())?;
                    final_path = path.clone();
                    final_abs = abs;
                    created = true;
                }
            },
            (Some(expected), Some((disk_bytes, meta))) => {
                let current_rev = sha256_revision(disk_bytes);
                if &current_rev != expected {
                    match req.on_conflict {
                        ConflictResolution::Fail => {
                            return Err(build_revision_mismatch_error(
                                "The note was modified externally since the expected revision.",
                                disk_bytes,
                                meta,
                                active_collab,
                            ));
                        }
                        ConflictResolution::Copy => {
                            let (copy_vp, copy_abs) =
                                next_conflict_copy_path(&managed.root, &path)?;
                            managed.record_self_write(&copy_vp, &new_sha);
                            atomic_write_new(&copy_abs, req.content.as_bytes())?;
                            conflict_copy_of = Some(path.clone());
                            final_path = copy_vp;
                            final_abs = copy_abs;
                            created = true;
                        }
                        ConflictResolution::Overwrite => {
                            snapshot_version_id =
                                capture_displaced_snapshot(managed, &path, disk_bytes);
                            managed.record_self_write(&path, &new_sha);
                            atomic_replace_checked(
                                &abs,
                                disk_bytes,
                                req.content.as_bytes(),
                                Some(meta.permissions()),
                            )?;
                            final_path = path.clone();
                            final_abs = abs;
                            created = false;
                        }
                    }
                } else {
                    managed.record_self_write(&path, &new_sha);
                    atomic_replace_checked(
                        &abs,
                        disk_bytes,
                        req.content.as_bytes(),
                        Some(meta.permissions()),
                    )?;
                    final_path = path.clone();
                    final_abs = abs;
                    created = false;
                }
            }
        }

        managed.commit_note_in_index(&final_path, &req.content);
        let revision = Revision::new(format!("sha256:{new_sha}"));
        let ts = file_timestamps(&final_abs);
        let modified_at = ts
            .modified_ms
            .and_then(DateTime::<Utc>::from_timestamp_millis)
            .unwrap_or_else(Utc::now);
        let meta_info = metadata::analyze(&req.content);

        self.events.publish(
            &managed.id,
            managed.revision(),
            ServerEvent::NoteUpserted {
                path: final_path.clone(),
                revision: revision.clone(),
                timestamps: ts,
                aliases: meta_info.aliases,
                tags: meta_info.tags,
            },
            req.mutation_id,
        );

        Ok(SaveNoteResult {
            path: final_path,
            revision,
            sha256: new_sha,
            bytes: req.content.len() as u64,
            modified_at,
            created,
            conflict_copy_of,
            snapshot_version_id,
        })
    }

    /// Creates a new note (`POST /v1/vaults/{vault_id}/notes`).
    pub fn create_note(
        &self,
        managed: &ManagedVault,
        req: CreateNoteRequest,
    ) -> ApiResult<NoteDocumentDto> {
        let target_path = if let Some(p) = req.path {
            p
        } else {
            let folder_rel = req
                .folder
                .as_ref()
                .map(|f| PathBuf::from(f.as_str()))
                .unwrap_or_default();
            let mut idx = 0usize;
            loop {
                let name = if idx == 0 {
                    "Untitled.md".to_owned()
                } else {
                    format!("Untitled {idx}.md")
                };
                let candidate = if folder_rel.as_os_str().is_empty() {
                    PathBuf::from(&name)
                } else {
                    folder_rel.join(&name)
                };
                if !managed.root.join(&candidate).exists() {
                    break path_to_vault_path(&candidate)
                        .ok_or_else(|| ApiError::internal("failed to build untitled path"))?;
                }
                idx += 1;
            }
        };

        let saved = self.save_note_disk(
            managed,
            SaveNoteRequest {
                path: Some(target_path),
                content: req.content,
                expected_revision: None,
                on_conflict: req.on_conflict,
                mutation_id: None,
                lock_id: None,
            },
            None,
        )?;
        managed.read_note_disk(&saved.path)
    }

    /// Duplicates a note into `<stem> 1.<ext>` (or next available suffix).
    pub fn duplicate_note(
        &self,
        managed: &ManagedVault,
        source: &VaultPath,
    ) -> ApiResult<VaultPath> {
        let doc = managed.read_note_disk(source)?;
        let parent = source.parent().unwrap_or_else(VaultPath::root);
        let file_name = source.file_name().unwrap_or("Note.md");
        let (stem, ext) = match file_name.rsplit_once('.') {
            Some((s, e)) => (s, format!(".{e}")),
            None => (file_name, String::new()),
        };
        let mut idx = 1usize;
        let dest = loop {
            let cand_name = format!("{stem} {idx}{ext}");
            let cand = if parent.is_root() {
                VaultPath::new(&cand_name)?
            } else {
                parent.join(&cand_name)?
            };
            if !managed.root.join(cand.as_str()).exists() {
                break cand;
            }
            idx += 1;
        };
        let _ = self.save_note_disk(
            managed,
            SaveNoteRequest {
                path: Some(dest.clone()),
                content: doc.content,
                expected_revision: None,
                on_conflict: ConflictResolution::Fail,
                mutation_id: None,
                lock_id: None,
            },
            None,
        )?;
        Ok(dest)
    }

    /// Imports HTML as Markdown (`POST .../notes/{path}:import-html`).
    pub fn import_html(
        &self,
        managed: &ManagedVault,
        req: ImportHtmlRequest,
    ) -> ApiResult<NoteDocumentDto> {
        let markdown = html_import::convert(&req.html)
            .map_err(|e| ApiError::unprocessable(format!("HTML import failed: {e}")))?;
        let raw_title = req
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Imported note");
        let safe_stem: String = raw_title
            .chars()
            .map(|c| {
                if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
                    || c.is_control()
                {
                    '-'
                } else {
                    c
                }
            })
            .collect();
        let stem = safe_stem.trim().trim_matches('.');
        let stem = if stem.is_empty() {
            "Imported note"
        } else {
            stem
        };
        let folder = req.folder.unwrap_or_else(VaultPath::root);
        let mut idx = 0usize;
        let target = loop {
            let fname = if idx == 0 {
                format!("{stem}.md")
            } else {
                format!("{stem} {idx}.md")
            };
            let cand = if folder.is_root() {
                VaultPath::new(&fname)?
            } else {
                folder.join(&fname)?
            };
            if !managed.root.join(cand.as_str()).exists() {
                break cand;
            }
            idx += 1;
        };
        let saved = self.save_note_disk(
            managed,
            SaveNoteRequest {
                path: Some(target),
                content: markdown,
                expected_revision: None,
                on_conflict: ConflictResolution::Fail,
                mutation_id: None,
                lock_id: None,
            },
            None,
        )?;
        managed.read_note_disk(&saved.path)
    }

    /// Creates a new `.excalidraw.md` drawing (`POST .../drawings`).
    pub fn create_drawing(
        &self,
        managed: &ManagedVault,
        req: CreateDrawingRequest,
    ) -> ApiResult<NoteDocumentDto> {
        let folder = req.folder.unwrap_or_else(VaultPath::root);
        let base_title = req
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                let now = req.now.unwrap_or_else(Utc::now);
                format!("Drawing {}", now.format("%Y-%m-%d %H.%M.%S"))
            });
        let clean_stem: String = base_title
            .trim_end_matches(".excalidraw.md")
            .trim_end_matches(".excalidraw")
            .chars()
            .map(|c| {
                if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
                    || c.is_control()
                {
                    '-'
                } else {
                    c
                }
            })
            .collect();
        let stem = clean_stem.trim();
        let stem = if stem.is_empty() { "Drawing" } else { stem };

        let mut idx = 0usize;
        let path = loop {
            let fname = if idx == 0 {
                format!("{stem}.excalidraw.md")
            } else {
                format!("{stem} {idx}.excalidraw.md")
            };
            let cand = if folder.is_root() {
                VaultPath::new(&fname)?
            } else {
                folder.join(&fname)?
            };
            if !managed.root.join(cand.as_str()).exists() {
                break cand;
            }
            idx += 1;
        };

        let content = format!(
            "---\nexcalidraw-plugin: parsed\ntags: [excalidraw]\n---\n\n# {stem}\n\n## Drawing\n```json\n{{\n  \"type\": \"excalidraw\",\n  \"version\": 2,\n  \"source\": \"rustidian\",\n  \"elements\": [],\n  \"appState\": {{ \"viewBackgroundColor\": \"#ffffff\" }},\n  \"files\": {{}}\n}}\n```\n"
        );
        let saved = self.save_note_disk(
            managed,
            SaveNoteRequest {
                path: Some(path),
                content,
                expected_revision: None,
                on_conflict: ConflictResolution::Fail,
                mutation_id: None,
                lock_id: None,
            },
            None,
        )?;
        managed.read_note_disk(&saved.path)
    }

    /// Creates a folder inside the vault (`POST .../folders`).
    pub fn create_folder(
        &self,
        managed: &ManagedVault,
        path: &VaultPath,
        parents: bool,
    ) -> ApiResult<bool> {
        if path.is_root() {
            return Err(ApiError::invalid_request(
                "Cannot create vault root folder.",
            ));
        }
        let rel = Path::new(path.as_str());
        if vault::is_ignored_path(rel) {
            return Err(ApiError::invalid_request(
                "Choose a visible folder path inside this vault.",
            ));
        }
        let abs = safe_vault_dir_path(&managed.root, rel, parents)?;
        let created = if !abs.exists() {
            if parents {
                fs::create_dir_all(&abs)?;
            } else {
                fs::create_dir(&abs)?;
            }
            true
        } else if abs.is_dir() {
            false
        } else {
            return Err(ApiError::conflict(
                "A file already exists at this folder path.",
            ));
        };
        {
            let mut vault = managed.vault.write().unwrap_or_else(|e| e.into_inner());
            let mut cur = Some(path.clone());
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
        if created {
            self.events.publish(
                &managed.id,
                managed.revision(),
                ServerEvent::FolderCreated { path: path.clone() },
                None,
            );
        }
        Ok(created)
    }

    /// Copies a file or folder recursively into `target_parent` (`POST .../folders/copy`).
    pub fn copy_entry(
        &self,
        managed: &ManagedVault,
        from: &VaultPath,
        target_parent: Option<&VaultPath>,
    ) -> ApiResult<CopyEntryResponse> {
        let src_abs = safe_existing_entry(&managed.root, Path::new(from.as_str()))?;
        let parent = target_parent
            .cloned()
            .or_else(|| from.parent())
            .unwrap_or_else(VaultPath::root);
        let file_name = from.file_name().unwrap_or("copy");
        let is_dir = src_abs.is_dir();

        let (stem, ext) = if !is_dir {
            match file_name.rsplit_once('.') {
                Some((s, e)) => (s, format!(".{e}")),
                None => (file_name, String::new()),
            }
        } else {
            (file_name, String::new())
        };

        let mut idx = 0usize;
        let dest_vp = loop {
            let cand_name = if idx == 0 {
                file_name.to_owned()
            } else {
                format!("{stem} {idx}{ext}")
            };
            let cand = if parent.is_root() {
                VaultPath::new(&cand_name)?
            } else {
                parent.join(&cand_name)?
            };
            if !managed.root.join(cand.as_str()).exists() {
                break cand;
            }
            idx += 1;
        };

        let dest_abs = safe_vault_target_path(&managed.root, Path::new(dest_vp.as_str()), true)?;
        let copied_files = copy_recursive_no_symlinks(&src_abs, &dest_abs)?;
        managed.refresh_from_disk()?;

        Ok(CopyEntryResponse {
            from: from.clone(),
            to: dest_vp,
            copied_files,
            warnings: Vec::new(),
        })
    }

    /// Plans a guarded rename without touching disk.
    pub fn plan_rename(
        &self,
        managed: &ManagedVault,
        from: &VaultPath,
        to: &VaultPath,
    ) -> ApiResult<RenamePlanDto> {
        let vault = managed.vault.read().unwrap_or_else(|e| e.into_inner());
        let from_p = Path::new(from.as_str());
        let to_p = Path::new(to.as_str());
        let _plan = vault
            .plan_rename(from_p, to_p)
            .map_err(ApiError::from_core_error)?;
        let is_folder = vault.folders.iter().any(|f| f == from_p);
        let mut affected_entries = vec![from.clone()];
        if is_folder {
            for n in &vault.notes {
                if n.path.starts_with(from_p)
                    && let Some(vp) = path_to_vault_path(&n.path)
                {
                    affected_entries.push(vp);
                }
            }
        }
        let mut counts: BTreeMap<VaultPath, u32> = BTreeMap::new();
        for m in vault.backlink_mentions(from_p, &[]) {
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
        Ok(RenamePlanDto {
            planned: true,
            from: from.clone(),
            to: to.clone(),
            affected_entries,
            rewrites,
        })
    }

    /// Executes a guarded rename (and optional link rewrites), returning `(RenameOutcomeDto, Vec<(VaultPath, String, String)>)`
    /// where the second tuple carries `(referrer_path, old_text, new_text)` for any rewritten referencing notes
    /// so `CollabManager` can mirror link rewrites into active live rooms!
    pub fn execute_rename(
        &self,
        managed: &ManagedVault,
        from: &VaultPath,
        to: &VaultPath,
        update_links: bool,
    ) -> ApiResult<(RenameOutcomeDto, Vec<RewrittenNoteDiff>)> {
        let from_abs = safe_existing_entry(&managed.root, Path::new(from.as_str()))?;
        let is_folder = from_abs.is_dir();

        let (plan, old_referrers) = {
            let vault = managed.vault.read().unwrap_or_else(|e| e.into_inner());
            let from_p = Path::new(from.as_str());
            let plan = vault
                .plan_rename(from_p, Path::new(to.as_str()))
                .map_err(ApiError::from_core_error)?;
            let mut old_texts = HashMap::new();
            if update_links {
                for m in vault.backlink_mentions(from_p, &[]) {
                    if let Some(vp) = path_to_vault_path(&m.path)
                        && !old_texts.contains_key(&vp)
                        && let Ok(doc) = managed.read_note_disk(&vp)
                    {
                        old_texts.insert(vp, doc.content);
                    }
                }
            }
            (plan, old_texts)
        };

        let mut updated_note_paths = Vec::new();
        let mut warnings = Vec::new();
        let mut rewritten_diffs = Vec::new();
        let mut updated_notes_count = 0u32;

        {
            let mut vault = managed.vault.write().unwrap_or_else(|e| e.into_inner());
            let updates = vault
                .begin_rename(plan)
                .map_err(ApiError::from_core_error)?;
            if update_links {
                let done = vault.finish_link_updates(updates);
                updated_notes_count = done.updated_notes as u32;
                warnings.extend(done.warnings);
                for (vp, old_text) in &old_referrers {
                    if let Ok(new_doc) = managed.read_note_disk(vp)
                        && new_doc.content != *old_text
                    {
                        managed.record_self_write(vp, &sha256_hex(new_doc.content.as_bytes()));
                        rewritten_diffs.push((vp.clone(), old_text.clone(), new_doc.content));
                        updated_note_paths.push(vp.clone());
                    }
                }
            }
        }

        managed.refresh_from_disk()?;
        self.events.publish(
            &managed.id,
            managed.revision(),
            ServerEvent::NoteRenamed {
                from: from.clone(),
                to: to.clone(),
                is_folder,
            },
            None,
        );

        Ok((
            RenameOutcomeDto {
                planned: false,
                path: to.clone(),
                updated_notes: updated_notes_count.max(updated_note_paths.len() as u32),
                updated_note_paths,
                warnings,
            },
            rewritten_diffs,
        ))
    }

    /// Moves one or more entries into `target_folder`.
    pub fn move_entries(
        &self,
        managed: &ManagedVault,
        paths: &[VaultPath],
        target_folder: &VaultPath,
        create_folder: bool,
        update_links: bool,
    ) -> ApiResult<(MoveEntriesResult, Vec<RewrittenNoteDiff>)> {
        if create_folder && !target_folder.is_root() {
            self.create_folder(managed, target_folder, true)?;
        }
        let mut moved = Vec::new();
        let mut updated_notes = 0u32;
        let mut warnings = Vec::new();
        let mut all_rewrites = Vec::new();

        for src in paths {
            let name = src.file_name().ok_or_else(|| {
                ApiError::invalid_request(format!("Cannot move vault root '{}'.", src))
            })?;
            let dest = if target_folder.is_root() {
                VaultPath::new(name)?
            } else {
                target_folder.join(name)?
            };
            if dest == *src {
                continue;
            }
            let (outcome, diffs) = self.execute_rename(managed, src, &dest, update_links)?;
            updated_notes += outcome.updated_notes;
            warnings.extend(outcome.warnings);
            all_rewrites.extend(diffs);
            moved.push(MovedEntryDto {
                from: src.clone(),
                to: outcome.path,
            });
        }

        Ok((
            MoveEntriesResult {
                planned: false,
                moved,
                updated_notes,
                warnings,
            },
            all_rewrites,
        ))
    }

    /// Moves entries into server-side trash under `<state_dir>/trash/<vault_id>/<trash_id>/`
    /// (NEVER inside `<vault>/`!).
    pub fn trash_entries(
        &self,
        managed: &ManagedVault,
        paths: &[VaultPath],
        expected_revisions: &BTreeMap<VaultPath, Revision>,
    ) -> ApiResult<TrashReceipt> {
        if paths.is_empty() {
            return Err(ApiError::invalid_request("paths must not be empty."));
        }
        // Validate every target first.
        let mut validated = Vec::with_capacity(paths.len());
        for vp in paths {
            let abs = safe_existing_entry(&managed.root, Path::new(vp.as_str()))?;
            let meta = fs::symlink_metadata(&abs)?;
            if let Some(exp) = expected_revisions.get(vp)
                && meta.is_file()
            {
                let disk_bytes = fs::read(&abs)?;
                let cur_rev = sha256_revision(&disk_bytes);
                if &cur_rev != exp {
                    return Err(build_revision_mismatch_error(
                        "Entry modified before trash.",
                        &disk_bytes,
                        &meta,
                        None,
                    ));
                }
            }
            validated.push((vp.clone(), abs, meta));
        }

        let trash_id =
            TrashReceiptId::new(format!("tr_{}", &Uuid::new_v4().simple().to_string()[..12]));
        let trashed_at = Utc::now();
        let bucket_dir = self
            .config
            .state_dir
            .join("trash")
            .join(managed.id.as_str())
            .join(trash_id.as_str());
        fs::create_dir_all(&bucket_dir)?;

        let mut stored_items = Vec::new();
        let mut dto_entries = Vec::new();
        let mut deleted_events = Vec::new();

        for (idx, (vp, abs, meta)) in validated.into_iter().enumerate() {
            let kind = if meta.is_dir() {
                EntryKind::Folder
            } else if vault::is_text_document(Path::new(vp.as_str())) {
                EntryKind::Note
            } else {
                EntryKind::Attachment
            };
            let bytes = if meta.is_file() { meta.len() } else { 0 };
            let storage_name = format!("item_{idx}");
            let dst = bucket_dir.join(&storage_name);
            move_path_cross_fs(&abs, &dst)?;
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
            deleted_events.push((vp, kind));
        }

        let record = StoredTrashRecord {
            vault_id: managed.id.clone(),
            trash_id: trash_id.clone(),
            trashed_at,
            items: stored_items,
        };
        self.store.put_trash_record(&record)?;
        managed.refresh_from_disk()?;

        let rev = managed.revision();
        for (vp, kind) in deleted_events {
            let ev = match kind {
                EntryKind::Note => ServerEvent::NoteDeleted { path: vp },
                EntryKind::Attachment => ServerEvent::AttachmentDeleted { path: vp },
                EntryKind::Folder => ServerEvent::FolderDeleted { path: vp },
            };
            self.events.publish(&managed.id, rev, ev, None);
        }
        self.events
            .publish(&managed.id, rev, ServerEvent::TrashChanged, None);

        Ok(TrashReceipt {
            trash_id,
            trashed_at,
            entries: dto_entries,
        })
    }

    /// Lists all trashed entries for `vault_id`.
    pub fn list_trash(&self, vault_id: &VaultId) -> ApiResult<Vec<TrashEntryDto>> {
        let records = self.store.list_trash_records(vault_id)?;
        let mut out = Vec::new();
        for rec in records {
            for item in rec.items {
                out.push(TrashEntryDto {
                    original_path: item.original_path,
                    kind: item.kind,
                    bytes: item.bytes,
                });
            }
        }
        Ok(out)
    }

    /// Restores a server-side trash receipt back into the vault.
    pub fn restore_trash(
        &self,
        managed: &ManagedVault,
        trash_id: &TrashReceiptId,
        overwrite: bool,
    ) -> ApiResult<TrashRestoreResult> {
        let Some(record) = self.store.get_trash_record(&managed.id, trash_id)? else {
            return Err(ApiError::not_found(format!(
                "Trash receipt '{}' not found.",
                trash_id.as_str()
            )));
        };
        let bucket_dir = self
            .config
            .state_dir
            .join("trash")
            .join(managed.id.as_str())
            .join(trash_id.as_str());

        let mut restored_paths = Vec::new();
        for item in &record.items {
            let src = bucket_dir.join(&item.storage_name);
            if !src.exists() {
                return Err(ApiError::not_found(format!(
                    "Trashed payload for '{}' is missing.",
                    item.original_path
                )));
            }
            let target_abs = safe_vault_target_path(
                &managed.root,
                Path::new(item.original_path.as_str()),
                true,
            )?;
            if target_abs.exists() {
                if !overwrite {
                    return Err(ApiError::conflict(format!(
                        "Cannot restore '{}': target path already exists.",
                        item.original_path
                    )));
                }
                if target_abs.is_dir() {
                    fs::remove_dir_all(&target_abs)?;
                } else {
                    fs::remove_file(&target_abs)?;
                }
            }
            move_path_cross_fs(&src, &target_abs)?;
            restored_paths.push(RestoredPathDto {
                original_path: item.original_path.clone(),
                restored_path: item.original_path.clone(),
            });
        }

        let _ = fs::remove_dir_all(&bucket_dir);
        self.store.delete_trash_record(&managed.id, trash_id)?;
        managed.refresh_from_disk()?;
        self.events.publish(
            &managed.id,
            managed.revision(),
            ServerEvent::TrashChanged,
            None,
        );

        Ok(TrashRestoreResult {
            trash_id: trash_id.clone(),
            restored_paths,
        })
    }

    // --- Attachments ---

    pub fn list_attachments(&self, managed: &ManagedVault) -> Vec<AttachmentSummary> {
        let vault = managed.vault.read().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for att in &vault.attachments {
            let Some(vp) = path_to_vault_path(att) else {
                continue;
            };
            let abs = managed.root.join(att);
            let Ok(bytes) = fs::read(&abs) else {
                continue;
            };
            let sha = sha256_hex(&bytes);
            let ts = file_timestamps(&abs);
            out.push(AttachmentSummary {
                content_type: guess_mime_type(vp.as_str()).to_owned(),
                bytes: bytes.len() as u64,
                revision: Revision::new(format!("sha256:{sha}")),
                sha256: sha,
                modified_at: ts
                    .modified_ms
                    .and_then(DateTime::<Utc>::from_timestamp_millis)
                    .unwrap_or_else(Utc::now),
                path: vp,
            });
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out
    }

    pub fn import_attachment(
        &self,
        managed: &ManagedVault,
        rec: &VaultRecord,
        req: ImportAttachmentRequest,
    ) -> ApiResult<AttachmentSummary> {
        if req.bytes.len() as u64 > self.config.limits.max_attachment_bytes {
            return Err(ApiError::payload_too_large(format!(
                "Attachment exceeds max_attachment_bytes ({})",
                self.config.limits.max_attachment_bytes
            )));
        }
        let target_path = if let Some(p) = req.path {
            p
        } else {
            let fname = req
                .file_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("attachment.bin");
            let folder = if let Some(f) = req.folder {
                f
            } else if !rec.settings.attachment_folder.is_empty() {
                VaultPath::new_folder(rec.settings.attachment_folder.trim_matches('/'))
                    .unwrap_or_else(|_| VaultPath::root())
            } else {
                VaultPath::root()
            };
            if folder.is_root() {
                VaultPath::new(fname)?
            } else {
                folder.join(fname)?
            }
        };

        self.put_attachment(
            managed,
            &target_path,
            req.bytes,
            req.content_type.as_deref(),
            None,
        )
    }

    pub fn read_attachment(
        &self,
        managed: &ManagedVault,
        path: &VaultPath,
    ) -> ApiResult<(Vec<u8>, String, Revision, String)> {
        let abs = safe_existing_file(&managed.root, Path::new(path.as_str()))?;
        let bytes = fs::read(&abs)?;
        let sha = sha256_hex(&bytes);
        let rev = Revision::new(format!("sha256:{sha}"));
        let mime = guess_mime_type(path.as_str()).to_owned();
        Ok((bytes, mime, rev, sha))
    }

    pub fn put_attachment(
        &self,
        managed: &ManagedVault,
        path: &VaultPath,
        bytes: Vec<u8>,
        content_type: Option<&str>,
        expected_revision: Option<&Revision>,
    ) -> ApiResult<AttachmentSummary> {
        if bytes.len() as u64 > self.config.limits.max_attachment_bytes {
            return Err(ApiError::payload_too_large(format!(
                "Attachment exceeds max_attachment_bytes ({})",
                self.config.limits.max_attachment_bytes
            )));
        }
        let rel = Path::new(path.as_str());
        let abs = safe_vault_target_path(&managed.root, rel, true)?;
        match fs::symlink_metadata(&abs) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(ApiError::invalid_request(
                        "Cannot overwrite a symlink or non-regular file.",
                    ));
                }
                let disk_bytes = fs::read(&abs)?;
                if let Some(exp) = expected_revision
                    && &sha256_revision(&disk_bytes) != exp
                {
                    return Err(build_revision_mismatch_error(
                        "Attachment changed before upload.",
                        &disk_bytes,
                        &meta,
                        None,
                    ));
                }
                atomic_replace_checked(&abs, &disk_bytes, &bytes, Some(meta.permissions()))?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                atomic_write_new(&abs, &bytes)?;
            }
            Err(e) => return Err(ApiError::from(e)),
        }

        managed.refresh_from_disk()?;
        let sha = sha256_hex(&bytes);
        let rev = Revision::new(format!("sha256:{sha}"));
        let ts = file_timestamps(&abs);
        let modified_at = ts
            .modified_ms
            .and_then(DateTime::<Utc>::from_timestamp_millis)
            .unwrap_or_else(Utc::now);
        self.events.publish(
            &managed.id,
            managed.revision(),
            ServerEvent::AttachmentUpserted {
                path: path.clone(),
                revision: rev.clone(),
                timestamps: ts,
            },
            None,
        );
        Ok(AttachmentSummary {
            path: path.clone(),
            content_type: content_type
                .unwrap_or_else(|| guess_mime_type(path.as_str()))
                .to_owned(),
            bytes: bytes.len() as u64,
            revision: rev,
            sha256: sha,
            modified_at,
        })
    }

    // --- Outline / Blocks / Links / Backlinks / Properties ---

    pub fn note_outline(
        &self,
        managed: &ManagedVault,
        path: &VaultPath,
        live_text: Option<(String, Revision)>,
    ) -> ApiResult<NoteOutlineDto> {
        let (content, revision) = match live_text {
            Some(pair) => pair,
            None => {
                let doc = managed.read_note_disk(path)?;
                (doc.content, doc.revision)
            }
        };
        let headings = structure::outline(&content)
            .into_iter()
            .map(|h| {
                let byte_off = char_index_to_byte(&content, h.character);
                HeadingDto {
                    level: h.level as u8,
                    title: h.title,
                    character: h.character,
                    line: Some(byte_to_line_1based(&content, byte_off)),
                }
            })
            .collect();
        Ok(NoteOutlineDto {
            path: path.clone(),
            revision,
            headings,
        })
    }

    pub fn note_blocks(
        &self,
        managed: &ManagedVault,
        path: &VaultPath,
        fragment: Option<&str>,
        live_text: Option<(String, Revision)>,
    ) -> ApiResult<NoteBlocksDto> {
        let (content, revision) = match live_text {
            Some(pair) => pair,
            None => {
                let doc = managed.read_note_disk(path)?;
                (doc.content, doc.revision)
            }
        };
        let blocks = structure::blocks(&content)
            .into_iter()
            .map(|b| BlockDto {
                start: b.range.start,
                end: b.range.end,
                text: b.text,
                label: b.label,
                id: b.id,
            })
            .collect();
        let matched_fragment = fragment.and_then(|frag| {
            let anchor_char = structure::find_anchor(&content, frag)?;
            let start = char_index_to_byte(&content, anchor_char);
            let line = byte_to_line_1based(&content, start);
            let kind = if frag.starts_with('^') {
                MatchedFragmentKind::Block
            } else {
                MatchedFragmentKind::Heading
            };
            Some(MatchedFragmentDto {
                fragment: frag.to_owned(),
                kind,
                start,
                end: start,
                line,
            })
        });
        Ok(NoteBlocksDto {
            path: path.clone(),
            revision,
            blocks,
            matched_fragment,
        })
    }

    pub fn note_links(
        &self,
        managed: &ManagedVault,
        path: &VaultPath,
        live_text: Option<(String, Revision)>,
    ) -> ApiResult<NoteLinksDto> {
        let (content, revision) = match live_text {
            Some(pair) => pair,
            None => {
                let doc = managed.read_note_disk(path)?;
                (doc.content, doc.revision)
            }
        };
        let vault = managed.vault.read().unwrap_or_else(|e| e.into_inner());
        let from = Path::new(path.as_str());
        let mut links = Vec::new();
        for (range, target) in vault::wiki_spans(&content) {
            let raw = content[range.clone()].to_owned();
            let embed = range.start > 0 && content.as_bytes()[range.start - 1] == b'!';
            let (dest_part, display) = match target.split_once('|') {
                Some((d, alias)) => (d, Some(alias.to_owned())),
                None => (target.as_str(), None),
            };
            let (clean_target, fragment) = match dest_part.split_once('#') {
                Some((t, f)) => (t.trim().to_owned(), Some(f.to_owned())),
                None => (dest_part.trim().to_owned(), None),
            };
            let resolved = vault.resolve_destination(from, &target);
            let (resolved_path, resolved_kind) = match resolved.and_then(|p| path_to_vault_path(&p))
            {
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
                line: byte_to_line_1based(&content, range.start),
            });
        }
        Ok(NoteLinksDto {
            path: path.clone(),
            revision,
            links,
        })
    }

    pub fn note_backlinks(&self, managed: &ManagedVault, path: &VaultPath) -> BacklinksDto {
        let vault = managed.vault.read().unwrap_or_else(|e| e.into_inner());
        let mentions = vault
            .backlink_mentions(Path::new(path.as_str()), &[])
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
        BacklinksDto {
            path: path.clone(),
            backlinks: mentions,
        }
    }

    pub fn extract_properties(
        path: &VaultPath,
        content: &str,
        revision: Revision,
    ) -> ApiResult<NotePropertiesDto> {
        let fm =
            metadata::frontmatter(content).map_err(|e| ApiError::unprocessable(e.to_string()))?;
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
            path: path.clone(),
            revision,
            has_frontmatter,
            frontmatter_range,
            properties,
        })
    }

    // --- Search, Query, Dataview, Link Resolution, Graph ---

    pub fn search_files(
        &self,
        managed: &ManagedVault,
        query_str: &str,
        limit: usize,
    ) -> Vec<FileMatchDto> {
        let vault = managed.vault.read().unwrap_or_else(|e| e.into_inner());
        let lim = limit.clamp(1, self.config.limits.max_list_limit as usize);
        let mut matcher = search::FileMatcher::from_vault(&vault);
        let ranked = matcher.rank(query_str, lim);
        ranked
            .into_iter()
            .enumerate()
            .filter_map(|(idx, p)| {
                let vp = path_to_vault_path(&p)?;
                let kind = if vault::is_text_document(&p) {
                    EntryKind::Note
                } else {
                    EntryKind::Attachment
                };
                Some(FileMatchDto {
                    title: Some(vault::file_title(&p)),
                    path: vp,
                    kind,
                    matched_alias: None,
                    score: (lim.saturating_sub(idx)) as f64,
                    indices: Vec::new(),
                })
            })
            .collect()
    }

    pub fn run_query(
        &self,
        managed: &ManagedVault,
        query_str: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> ApiResult<QueryResultDto> {
        let vault = managed.vault.read().unwrap_or_else(|e| e.into_inner());
        let parsed = query::Query::parse(query_str)
            .map_err(|e| ApiError::invalid_request(format!("Invalid query grammar: {e}")))?;
        let matched: Vec<_> = vault.notes.iter().filter(|n| parsed.matches(n)).collect();
        let total_matches = matched.len() as u64;
        let offset = cursor.and_then(|c| c.parse::<usize>().ok()).unwrap_or(0);
        let lim = limit
            .unwrap_or(100)
            .clamp(1, self.config.limits.max_list_limit) as usize;
        let remaining: Vec<_> = matched.into_iter().skip(offset).collect();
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
            query: query_str.to_owned(),
            vault_revision: vault.revision(),
            total_matches,
            matches,
            next_cursor,
        })
    }

    pub fn evaluate_dataview(&self, managed: &ManagedVault, source: &str) -> DataviewOutcomeDto {
        let vault = managed.vault.read().unwrap_or_else(|e| e.into_inner());
        let today = Utc::now().date_naive();
        match dataview::evaluate_on(&vault, source, today) {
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
        }
    }

    pub fn resolve_link(
        &self,
        managed: &ManagedVault,
        from: Option<&VaultPath>,
        target: &str,
    ) -> ResolveLinkResponse {
        let vault = managed.vault.read().unwrap_or_else(|e| e.into_inner());
        let from_pb = from.map(|p| PathBuf::from(p.as_str())).unwrap_or_default();
        let fragment = target
            .split('|')
            .next()
            .and_then(|s| s.split_once('#'))
            .map(|(_, f)| f.to_owned());
        if let Some(dest) = vault.resolve_destination(&from_pb, target)
            && let Some(vp) = path_to_vault_path(&dest)
        {
            let kind = if vault::is_text_document(&dest) {
                ResolvedTargetKind::Note
            } else {
                ResolvedTargetKind::Attachment
            };
            return ResolveLinkResponse {
                resolved: true,
                kind,
                path: Some(vp),
                fragment,
            };
        }
        ResolveLinkResponse {
            resolved: false,
            kind: ResolvedTargetKind::Unresolved,
            path: None,
            fragment,
        }
    }

    pub fn graph_global(
        &self,
        managed: &ManagedVault,
        opts: &GraphOptionsDto,
    ) -> ApiResult<GraphDto> {
        let vault = managed.vault.read().unwrap_or_else(|e| e.into_inner());
        let g = Graph::from_vault(&vault);
        let core_opts = dto_to_core_graph_options(opts, 1, true, true, false);
        let view = g
            .visible(&vault, &core_opts, None)
            .map_err(ApiError::from_core_error)?;
        Ok(build_graph_dto(&managed.root, &vault, &g, &view))
    }

    pub fn graph_local(
        &self,
        managed: &ManagedVault,
        req: &LocalGraphRequestDto,
    ) -> ApiResult<GraphDto> {
        let vault = managed.vault.read().unwrap_or_else(|e| e.into_inner());
        let g = Graph::from_vault(&vault);
        let core_opts = dto_to_core_graph_options(
            &req.options,
            req.depth as usize,
            req.incoming,
            req.outgoing,
            req.neighbor_links,
        );
        let view = g
            .visible(&vault, &core_opts, Some(Path::new(req.root.as_str())))
            .map_err(ApiError::from_core_error)?;
        Ok(build_graph_dto(&managed.root, &vault, &g, &view))
    }

    pub fn graph_facets(&self, managed: &ManagedVault) -> GraphFacetsDto {
        let vault = managed.vault.read().unwrap_or_else(|e| e.into_inner());
        let g = Graph::from_vault(&vault);
        GraphFacetsDto {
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
        }
    }

    // --- Note Aids ---

    pub fn list_templates(
        &self,
        managed: &ManagedVault,
        rec: &VaultRecord,
    ) -> ApiResult<Vec<TemplateSummaryDto>> {
        let cfg = dto_to_core_note_aids(&rec.settings.note_aids);
        let vault = managed.vault.read().unwrap_or_else(|e| e.into_inner());
        let paths = cfg
            .template_paths(&vault)
            .map_err(ApiError::from_core_error)?;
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
    }

    pub fn render_template(
        &self,
        managed: &ManagedVault,
        rec: &VaultRecord,
        template_path: Option<&VaultPath>,
        snippet: Option<&str>,
        title: &str,
        now: Option<DateTime<Utc>>,
    ) -> ApiResult<String> {
        let cfg = dto_to_core_note_aids(&rec.settings.note_aids);
        let dt = now.unwrap_or_else(Utc::now).fixed_offset();
        if let Some(tp) = template_path {
            let vault = managed.vault.read().unwrap_or_else(|e| e.into_inner());
            cfg.render_template(&vault, Path::new(tp.as_str()), title, dt)
                .map_err(ApiError::from_core_error)
        } else if let Some(s) = snippet {
            Ok(cfg.expand(s, title, dt))
        } else {
            Err(ApiError::invalid_request(
                "Provide either template_path or snippet.",
            ))
        }
    }

    pub fn open_or_create_daily(
        &self,
        managed: &ManagedVault,
        rec: &VaultRecord,
        date: Option<NaiveDate>,
        now: Option<DateTime<Utc>>,
    ) -> ApiResult<NoteAidDocumentDto> {
        let cfg = dto_to_core_note_aids(&rec.settings.note_aids);
        let dt = if let Some(d) = date {
            d.and_hms_opt(12, 0, 0)
                .map(|ndt| Utc.from_utc_datetime(&ndt).fixed_offset())
                .unwrap_or_else(|| Utc::now().fixed_offset())
        } else {
            now.unwrap_or_else(Utc::now).fixed_offset()
        };
        let mut vault = managed.vault.write().unwrap_or_else(|e| e.into_inner());
        let before = vault.notes.len();
        let path = cfg
            .create_daily(&mut vault, dt)
            .map_err(ApiError::from_core_error)?;
        let created = vault.notes.len() > before;
        drop(vault);
        let vp = path_to_vault_path(&path)
            .ok_or_else(|| ApiError::internal("invalid daily note path"))?;
        let note = managed.read_note_disk(&vp)?;
        Ok(NoteAidDocumentDto { created, note })
    }

    pub fn open_or_create_periodic(
        &self,
        managed: &ManagedVault,
        rec: &VaultRecord,
        granularity: PeriodicGranularity,
        date: Option<NaiveDate>,
        now: Option<DateTime<Utc>>,
    ) -> ApiResult<NoteAidDocumentDto> {
        let cfg = dto_to_core_note_aids(&rec.settings.note_aids);
        let period = match granularity {
            PeriodicGranularity::Weekly => note_aids::Periodicity::Weekly,
            PeriodicGranularity::Monthly => note_aids::Periodicity::Monthly,
            PeriodicGranularity::Quarterly => note_aids::Periodicity::Quarterly,
            PeriodicGranularity::Yearly => note_aids::Periodicity::Yearly,
        };
        let dt = if let Some(d) = date {
            d.and_hms_opt(12, 0, 0)
                .map(|ndt| Utc.from_utc_datetime(&ndt).fixed_offset())
                .unwrap_or_else(|| Utc::now().fixed_offset())
        } else {
            now.unwrap_or_else(Utc::now).fixed_offset()
        };
        let mut vault = managed.vault.write().unwrap_or_else(|e| e.into_inner());
        let before = vault.notes.len();
        let path = cfg
            .create_periodic(&mut vault, period, dt)
            .map_err(ApiError::from_core_error)?;
        let created = vault.notes.len() > before;
        drop(vault);
        let vp = path_to_vault_path(&path)
            .ok_or_else(|| ApiError::internal("invalid periodic note path"))?;
        let note = managed.read_note_disk(&vp)?;
        Ok(NoteAidDocumentDto { created, note })
    }

    pub fn create_unique_note(
        &self,
        managed: &ManagedVault,
        rec: &VaultRecord,
        req: UniqueNoteRequest,
    ) -> ApiResult<UniqueNoteResponse> {
        let cfg = dto_to_core_note_aids(&rec.settings.note_aids);
        let dt = req.now.unwrap_or_else(Utc::now).fixed_offset();
        match req.mode {
            UniqueNoteMode::Wikilink => {
                let vault = managed.vault.read().unwrap_or_else(|e| e.into_inner());
                let wikilink = cfg
                    .unique_link(&vault, dt)
                    .map_err(ApiError::from_core_error)?;
                let inner = wikilink.trim_start_matches("[[").trim_end_matches("]]");
                let candidate = if inner.ends_with(".md") {
                    inner.to_owned()
                } else {
                    format!("{inner}.md")
                };
                Ok(UniqueNoteResponse {
                    mode: UniqueNoteMode::Wikilink,
                    path: VaultPath::new(&candidate)?,
                    wikilink,
                    note: None,
                })
            }
            UniqueNoteMode::Create => {
                let mut vault = managed.vault.write().unwrap_or_else(|e| e.into_inner());
                let created_path = cfg
                    .create_unique(&mut vault, dt)
                    .map_err(ApiError::from_core_error)?;
                drop(vault);
                let vp = path_to_vault_path(&created_path)
                    .ok_or_else(|| ApiError::internal("invalid unique note path"))?;
                let wikilink = format!("[[{}]]", paths::wiki_destination(&created_path));
                let note = managed.read_note_disk(&vp)?;
                Ok(UniqueNoteResponse {
                    mode: UniqueNoteMode::Create,
                    path: vp,
                    wikilink,
                    note: Some(note),
                })
            }
        }
    }

    pub fn pick_random_note(
        &self,
        managed: &ManagedVault,
        exclude: Option<&VaultPath>,
    ) -> Option<VaultPath> {
        let vault = managed.vault.read().unwrap_or_else(|e| e.into_inner());
        let candidates: Vec<VaultPath> = vault
            .notes
            .iter()
            .filter(|n| vault::is_markdown(&n.path))
            .filter_map(|n| path_to_vault_path(&n.path))
            .filter(|vp| exclude != Some(vp))
            .collect();
        if candidates.is_empty() {
            note_aids::random_note(&vault).and_then(|p| path_to_vault_path(&p))
        } else {
            Some(candidates[fastrand::usize(..candidates.len())].clone())
        }
    }

    // --- File Recovery ---

    pub fn recovery_list_files(&self, managed: &ManagedVault) -> ApiResult<Vec<RecoveryFileDto>> {
        let paths = managed.history.files().map_err(ApiError::from_core_error)?;
        let mut out = Vec::new();
        for p in paths {
            let versions = managed
                .history
                .versions(&p)
                .map_err(ApiError::from_core_error)?;
            if versions.is_empty() {
                continue;
            }
            let Some(vp) = path_to_vault_path(&p) else {
                continue;
            };
            let latest = &versions[0];
            out.push(RecoveryFileDto {
                path: vp,
                version_count: versions.len() as u64,
                latest_version_id: Some(latest.id),
                latest_timestamp_ms: latest.timestamp_ms,
                total_bytes: versions.iter().map(|v| v.bytes).sum(),
            });
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }

    pub fn recovery_list_versions(
        &self,
        managed: &ManagedVault,
        path: &VaultPath,
    ) -> ApiResult<Vec<RecoveryVersionDto>> {
        let versions = managed
            .history
            .versions(Path::new(path.as_str()))
            .map_err(ApiError::from_core_error)?;
        Ok(versions
            .into_iter()
            .map(|v| RecoveryVersionDto {
                id: v.id,
                timestamp_ms: v.timestamp_ms,
                bytes: v.bytes,
            })
            .collect())
    }

    pub fn recovery_read_version(
        &self,
        managed: &ManagedVault,
        path: &VaultPath,
        version_id: u64,
    ) -> ApiResult<RecoveryVersionContentDto> {
        let p = Path::new(path.as_str());
        let versions = managed
            .history
            .versions(p)
            .map_err(ApiError::from_core_error)?;
        let meta = versions
            .into_iter()
            .find(|v| v.id == version_id)
            .ok_or_else(|| ApiError::not_found(format!("Version {version_id} not found.")))?;
        let content = managed
            .history
            .content(p, version_id)
            .map_err(ApiError::from_core_error)?;
        Ok(RecoveryVersionContentDto {
            id: meta.id,
            timestamp_ms: meta.timestamp_ms,
            bytes: meta.bytes,
            path: path.clone(),
            content,
        })
    }

    pub fn recovery_diff_version(
        &self,
        managed: &ManagedVault,
        path: &VaultPath,
        version_id: u64,
        against: Option<&str>,
    ) -> ApiResult<RecoveryDiffDto> {
        let p = Path::new(path.as_str());
        let snapshot = managed
            .history
            .content(p, version_id)
            .map_err(ApiError::from_core_error)?;
        let against_label = against.unwrap_or("current").to_owned();
        let target_text = if against_label == "current" {
            managed
                .read_note_disk(path)
                .map(|d| d.content)
                .unwrap_or_default()
        } else if let Ok(other_id) = against_label.parse::<u64>() {
            managed
                .history
                .content(p, other_id)
                .map_err(ApiError::from_core_error)?
        } else {
            return Err(ApiError::invalid_request(
                "Query parameter 'against' must be 'current' or a numeric version id.",
            ));
        };

        let raw_changes = recovery::changes(&snapshot, &target_text);
        let mut old_line = 1usize;
        let mut new_line = 1usize;
        let mut diff_lines = Vec::with_capacity(raw_changes.len());
        for (change, text) in raw_changes {
            match change {
                Change::Context => {
                    diff_lines.push(DiffLineDto {
                        change: DiffChangeKind::Context,
                        old_line: Some(old_line),
                        new_line: Some(new_line),
                        text,
                    });
                    old_line += 1;
                    new_line += 1;
                }
                Change::Removed => {
                    diff_lines.push(DiffLineDto {
                        change: DiffChangeKind::Removed,
                        old_line: Some(old_line),
                        new_line: None,
                        text,
                    });
                    old_line += 1;
                }
                Change::Added => {
                    diff_lines.push(DiffLineDto {
                        change: DiffChangeKind::Added,
                        old_line: None,
                        new_line: Some(new_line),
                        text,
                    });
                    new_line += 1;
                }
            }
        }

        Ok(RecoveryDiffDto {
            path: path.clone(),
            from_version_id: version_id,
            against: against_label,
            lines: diff_lines,
        })
    }

    pub fn recovery_capture(
        &self,
        managed: &ManagedVault,
        rec: &VaultRecord,
        path: &VaultPath,
        content: &str,
        force: bool,
    ) -> ApiResult<(bool, Option<u64>)> {
        let now_ms = Utc::now().timestamp_millis();
        let cfg = recovery::Config {
            interval_minutes: rec.settings.recovery_config.interval_minutes,
            keep_days: rec.settings.recovery_config.keep_days,
        };
        let saved = managed
            .history
            .record(Path::new(path.as_str()), content, now_ms, &cfg, force)
            .map_err(ApiError::from_core_error)?;
        let vid = if saved {
            let v = managed
                .history
                .versions(Path::new(path.as_str()))
                .ok()
                .and_then(|list| list.first().map(|x| x.id));
            if let Some(id) = v {
                self.events.publish(
                    &managed.id,
                    managed.revision(),
                    ServerEvent::RecoverySnapshotRecorded {
                        path: path.clone(),
                        version_id: id,
                    },
                    None,
                );
            }
            v
        } else {
            None
        };
        Ok((saved, vid))
    }

    pub fn recovery_restore(
        &self,
        managed: &ManagedVault,
        req: RecoveryRestoreRequest,
    ) -> ApiResult<NoteDocumentDto> {
        let p = Path::new(req.path.as_str());
        let content = managed
            .history
            .content(p, req.version_id)
            .map_err(ApiError::from_core_error)?;
        let saved = self.save_note_disk(
            managed,
            SaveNoteRequest {
                path: Some(req.path),
                content,
                expected_revision: None,
                on_conflict: req.on_conflict,
                mutation_id: None,
                lock_id: None,
            },
            None,
        )?;
        managed.read_note_disk(&saved.path)
    }

    pub fn recovery_clear(&self, managed: &ManagedVault) -> ApiResult<()> {
        managed.history.clear().map_err(ApiError::from_core_error)?;
        self.events.publish(
            &managed.id,
            managed.revision(),
            ServerEvent::RecoveryCleared,
            None,
        );
        Ok(())
    }
}

fn capture_displaced_snapshot(
    managed: &ManagedVault,
    path: &VaultPath,
    disk_bytes: &[u8],
) -> Option<u64> {
    let text = std::str::from_utf8(disk_bytes).ok()?;
    let now_ms = Utc::now().timestamp_millis();
    let cfg = recovery::Config {
        interval_minutes: 0.0,
        keep_days: 7.0,
    };
    if managed
        .history
        .record(Path::new(path.as_str()), text, now_ms, &cfg, true)
        .ok()?
    {
        managed
            .history
            .versions(Path::new(path.as_str()))
            .ok()
            .and_then(|v| v.first().map(|x| x.id))
    } else {
        None
    }
}

fn default_vault_record(
    id: VaultId,
    name: String,
    root_path: PathBuf,
    default_permission: VaultPermission,
) -> VaultRecord {
    let (core_na, _) = note_aids::Config::from_obsidian_partial(&root_path);
    let core_rec = recovery::Config::from_obsidian(&root_path).unwrap_or_default();
    let app_json: serde_json::Value =
        paths::read_obsidian(&root_path, "app.json").unwrap_or_default();
    let attachment_folder = app_json
        .get("attachmentFolderPath")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    let always_update_links = app_json
        .get("alwaysUpdateLinks")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let mut settings = VaultSettingsDto {
        revision: Revision::new("sha256:init"),
        always_update_links,
        note_aids: core_to_dto_note_aids(&core_na),
        recovery_config: RecoveryConfigDto {
            interval_minutes: core_rec.interval_minutes,
            keep_days: core_rec.keep_days,
        },
        attachment_folder,
        collab: VaultCollabSettings::default(),
    };
    if let Ok(b) = serde_json::to_vec(&settings) {
        settings.revision = sha256_revision(&b);
    }

    VaultRecord {
        id,
        name,
        root_path,
        pinned: false,
        loose: false,
        default_permission,
        created_at: Utc::now(),
        settings,
        bookmarks: Vec::<BookmarkItemDto>::new(),
        bookmarks_revision: sha256_revision(b"[]"),
        explorer_order: BTreeMap::new(),
        explorer_order_revision: sha256_revision(b"{}"),
        workspaces: Vec::<WorkspaceEntryDto>::new(),
        active_workspace: None,
        table_layouts: BTreeMap::new(),
        table_layouts_revision: sha256_revision(b"{}"),
    }
}

/// Safely reads a regular, non-symlink note from disk with optional UTF-8 byte-range paging.
pub fn read_note_from_disk(
    root: &Path,
    path: &VaultPath,
    offset: Option<u64>,
    limit: Option<u64>,
) -> ApiResult<NoteDocumentDto> {
    let abs = safe_existing_file(root, Path::new(path.as_str()))?;
    let bytes = fs::read(&abs)?;
    if bytes.contains(&0) {
        return Err(ApiError::invalid_request(
            "File contains NUL bytes and cannot be opened as a text note.",
        ));
    }
    let full_text = String::from_utf8(bytes)
        .map_err(|_| ApiError::invalid_request("File is not valid UTF-8."))?;
    let total_bytes = full_text.len() as u64;
    let sha = sha256_hex(full_text.as_bytes());
    let revision = Revision::new(format!("sha256:{sha}"));
    let ts = file_timestamps(&abs);
    let meta = metadata::analyze(&full_text);

    let (content, actual_offset, truncated, next_offset) = if offset.is_some() || limit.is_some() {
        let mut start = (offset.unwrap_or(0) as usize).min(full_text.len());
        while start < full_text.len() && !full_text.is_char_boundary(start) {
            start += 1;
        }
        let max_len = limit.unwrap_or(full_text.len() as u64) as usize;
        let mut end = start.saturating_add(max_len).min(full_text.len());
        while end > start && !full_text.is_char_boundary(end) {
            end -= 1;
        }
        let trunc = end < full_text.len();
        let next = trunc.then_some(end as u64);
        (full_text[start..end].to_owned(), start as u64, trunc, next)
    } else {
        (full_text, 0, false, None)
    };

    Ok(NoteDocumentDto {
        path: path.clone(),
        title: vault::file_title(Path::new(path.as_str())),
        aliases: meta.aliases,
        tags: meta.tags,
        revision,
        sha256: Some(sha),
        bytes: total_bytes,
        modified_at: ts
            .modified_ms
            .and_then(DateTime::<Utc>::from_timestamp_millis)
            .unwrap_or_else(Utc::now),
        created_at: ts
            .created_ms
            .and_then(DateTime::<Utc>::from_timestamp_millis),
        paged: total_bytes >= PAGED_THRESHOLD_BYTES,
        content,
        total_bytes,
        offset: actual_offset,
        truncated,
        next_offset,
    })
}

/// Validates every ancestor is a real directory (not a symlink) and final target is a regular file.
pub fn safe_existing_file(root: &Path, relative: &Path) -> ApiResult<PathBuf> {
    let abs = safe_existing_entry(root, relative)?;
    let meta = fs::symlink_metadata(&abs)?;
    if !meta.is_file() {
        return Err(ApiError::not_found(format!(
            "'{}' is not a regular file.",
            relative.display()
        )));
    }
    Ok(abs)
}

/// Validates every ancestor is a real directory (not a symlink) and final target exists (not symlink).
pub fn safe_existing_entry(root: &Path, relative: &Path) -> ApiResult<PathBuf> {
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(ApiError::invalid_request(
            "Path must be a normalized relative path inside the vault.",
        ));
    }
    let mut cur = root.to_path_buf();
    let components: Vec<_> = relative.components().collect();
    for (idx, part) in components.iter().enumerate() {
        cur.push(part);
        let meta = match fs::symlink_metadata(&cur) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(ApiError::not_found(format!(
                    "'{}' not found.",
                    relative.display()
                )));
            }
            Err(e) => return Err(ApiError::from(e)),
        };
        if meta.file_type().is_symlink() {
            return Err(ApiError::invalid_request(
                "Symlinks are not permitted inside vaults.",
            ));
        }
        if idx + 1 < components.len() && !meta.is_dir() {
            return Err(ApiError::invalid_request(
                "Parent path component is not a directory.",
            ));
        }
    }
    Ok(cur)
}

/// Validates and prepares a target file path inside `root`, rejecting symlinks along the path.
pub fn safe_vault_target_path(
    root: &Path,
    relative: &Path,
    create_parents: bool,
) -> ApiResult<PathBuf> {
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(ApiError::invalid_request(
            "Path must be a normalized relative path inside the vault.",
        ));
    }
    let components: Vec<_> = relative.components().collect();
    let mut cur = root.to_path_buf();
    for (idx, part) in components.iter().enumerate() {
        cur.push(part);
        let is_last = idx + 1 == components.len();
        if !is_last {
            match fs::symlink_metadata(&cur) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(ApiError::invalid_request(
                            "Symlinks are not permitted inside vaults.",
                        ));
                    }
                    if !meta.is_dir() {
                        return Err(ApiError::conflict(
                            "A file already exists at parent folder path.",
                        ));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if create_parents {
                        fs::create_dir(&cur)?;
                    } else {
                        return Err(ApiError::not_found("Parent folder does not exist."));
                    }
                }
                Err(e) => return Err(ApiError::from(e)),
            }
        } else if let Ok(meta) = fs::symlink_metadata(&cur)
            && meta.file_type().is_symlink()
        {
            return Err(ApiError::invalid_request(
                "Symlinks are not permitted inside vaults.",
            ));
        }
    }
    Ok(cur)
}

fn safe_vault_dir_path(root: &Path, relative: &Path, create_parents: bool) -> ApiResult<PathBuf> {
    safe_vault_target_path(root, relative, create_parents)
}

/// Atomically writes a new file via sibling `NamedTempFile` + `sync_all()` + `persist_noclobber`.
pub fn atomic_write_new(target: &Path, bytes: &[u8]) -> ApiResult<()> {
    let parent = target
        .parent()
        .ok_or_else(|| ApiError::invalid_request("Target has no parent directory."))?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(target)
        .map_err(|e| ApiError::from(e.error))?;
    Ok(())
}

/// Atomically replaces an existing file with double-checked baseline comparison and
/// permission preservation.
pub fn atomic_replace_checked(
    target: &Path,
    expected_baseline: &[u8],
    new_bytes: &[u8],
    permissions: Option<fs::Permissions>,
) -> ApiResult<()> {
    let parent = target
        .parent()
        .ok_or_else(|| ApiError::invalid_request("Target has no parent directory."))?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(new_bytes)?;
    tmp.as_file().sync_all()?;
    if let Some(perms) = permissions {
        let _ = fs::set_permissions(tmp.path(), perms);
    }
    // Post-temp double-check against concurrent disk mutation.
    let current = fs::read(target)?;
    if current != expected_baseline {
        let meta = fs::symlink_metadata(target)?;
        return Err(build_revision_mismatch_error(
            "File changed concurrently during atomic save.",
            &current,
            &meta,
            None,
        ));
    }
    tmp.persist(target).map_err(|e| ApiError::from(e.error))?;
    Ok(())
}

pub fn build_revision_mismatch_error(
    detail: &str,
    disk_bytes: &[u8],
    meta: &fs::Metadata,
    active_collab: Option<(bool, u32)>,
) -> ApiError {
    let sha = sha256_hex(disk_bytes);
    let rev = Revision::new(format!("sha256:{sha}"));
    let modified_at = meta
        .modified()
        .ok()
        .and_then(system_time_to_ms)
        .and_then(DateTime::<Utc>::from_timestamp_millis)
        .unwrap_or_else(Utc::now);
    let mut problem = ProblemDetails::revision_mismatch(detail, rev, sha, modified_at);
    if let Some((active, editors)) = active_collab {
        problem = problem.with_collab_session(active, editors);
    }
    ApiError::new(problem)
}

fn next_conflict_copy_path(root: &Path, original: &VaultPath) -> ApiResult<(VaultPath, PathBuf)> {
    let parent = original.parent().unwrap_or_else(VaultPath::root);
    let file_name = original.file_name().unwrap_or("note.md");
    let (stem, ext) = match file_name.rsplit_once('.') {
        Some((s, e)) => (s, format!(".{e}")),
        None => (file_name, String::new()),
    };
    let mut n = 0usize;
    loop {
        let cand_name = if n == 0 {
            format!("{stem} conflict copy{ext}")
        } else {
            format!("{stem} conflict copy {n}{ext}")
        };
        let vp = if parent.is_root() {
            VaultPath::new(&cand_name)?
        } else {
            parent.join(&cand_name)?
        };
        let abs = root.join(vp.as_str());
        if !abs.exists() {
            return Ok((vp, abs));
        }
        n += 1;
    }
}

fn copy_recursive_no_symlinks(src: &Path, dst: &Path) -> ApiResult<u64> {
    let meta = fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        return Err(ApiError::invalid_request(
            "Symlinks are not permitted inside vaults.",
        ));
    }
    if meta.is_file() {
        let bytes = fs::read(src)?;
        atomic_write_new(dst, &bytes)?;
        return Ok(1);
    }
    fs::create_dir_all(dst)?;
    let mut count = 0u64;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        count += copy_recursive_no_symlinks(&entry.path(), &dst.join(name))?;
    }
    Ok(count)
}

fn move_path_cross_fs(src: &Path, dst: &Path) -> ApiResult<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    let _ = copy_recursive_no_symlinks(src, dst)?;
    if src.is_dir() {
        fs::remove_dir_all(src)?;
    } else {
        fs::remove_file(src)?;
    }
    Ok(())
}

pub fn file_timestamps(abs: &Path) -> NodeTimestamps {
    let Ok(meta) = fs::symlink_metadata(abs) else {
        return NodeTimestamps::default();
    };
    if !meta.is_file() {
        return NodeTimestamps::default();
    }
    NodeTimestamps {
        created_ms: meta.created().ok().and_then(system_time_to_ms),
        modified_ms: meta.modified().ok().and_then(system_time_to_ms),
        size_bytes: meta.len(),
    }
}

fn system_time_to_ms(time: SystemTime) -> Option<i64> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).ok(),
        Err(err) => i64::try_from(err.duration().as_millis())
            .ok()
            .and_then(i64::checked_neg),
    }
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

#[must_use]
pub fn guess_mime_type(path: &str) -> &'static str {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("bmp") => "image/bmp",
        Some("avif") => "image/avif",
        Some("mp4" | "m4v") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mov") => "video/quicktime",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("ogg") => "audio/ogg",
        Some("flac") => "audio/flac",
        Some("pdf") => "application/pdf",
        Some("md" | "markdown") => "text/markdown; charset=utf-8",
        Some("json" | "excalidraw") => "application/json",
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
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

#[allow(dead_code)]
fn _core_view_helpers(
    _: TabViewMode,
    _: tab::View,
    _: workspaces::Entry,
    _: SavedTabDto,
    _: WorkspaceLayoutDto,
) {
}
