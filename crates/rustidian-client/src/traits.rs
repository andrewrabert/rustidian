//! Backend-blind Rust trait seam shared by `LocalClient`, `RemoteClient`,
//! `rustidian-cli`, and the desktop/Android GUI (`ClientBridge`).

use crate::error::ClientError;
use chrono::NaiveDate;
use rustidian_core::snapshot::VaultSnapshot;
use rustidian_protocol::{
    AcquireLockRequest, AdminCollabSessionDto, AdminCreateUserRequest, AdminCreateUserResponse,
    AdminInviteDto, AdminOAuthClientDto, AdminResetPasswordRequest, AdminResetPasswordResponse,
    AdminUpdateUserRequest, AdminUserDto, AdminVaultGrantDto, AdvisoryLock, AttachmentSummary,
    AuditLogEntryDto, AuditLogFilter, BacklinksDto, BookmarkItemDto, BookmarksDto,
    ChangePasswordRequest, CollabEvent, CollabFlushResponse, CollabMode, CollabRoomSessionDto,
    CollabSyncRequest, CollabSyncResponse, CollabSyncState, CopyEntryResponse,
    CreateDrawingRequest, CreateInviteRequest, CreateInviteResponse, CreateNoteRequest,
    CreatePatRequest, CreatePatResponse, CreateVaultRequest, DataviewOutcomeDto, DrawingLibraryDto,
    EventEnvelope, ExplorerOrderDto, FileMatchDto, FrecencyDto, FrecencyRecordRequest, GraphDto,
    GraphFacetsDto, GraphOptionsDto, HealthResponse, HomeNoteDto, HomeNoteTargetDto, HotkeysDto,
    ImportAttachmentRequest, ImportHtmlRequest, InviteStatus, LocalGraphRequestDto,
    MoveEntriesResult, NoteAidDocumentDto, NoteBlocksDto, NoteCollabStatus, NoteDocumentDto,
    NoteLinksDto, NoteOutlineDto, NotePatchRequest, NotePatchResponse, NotePropertiesDto,
    NoteSummary, OAuthConsentDto, PaginatedResponse, PatSummaryDto, PeriodicGranularity,
    PresenceEntry, PrincipalInfo, ProfilePreferencesDto, ProfilePreferencesPatch, QueryResultDto,
    RecoveryConfigDto, RecoveryDiffDto, RecoveryFileDto, RecoveryRestoreRequest,
    RecoveryVersionContentDto, RecoveryVersionDto, RemoteCursor, RenameOutcomeDto, RenamePlanDto,
    ResolveConflictRequest, ResolveLinkResponse, ResolvedAppUri, Revision, SaveNoteRequest,
    SaveNoteResult, ServerCapabilities, ServerId, ServerRole, SessionDto, SetPresenceRequest,
    TableLayoutsDto, TemplateSummaryDto, ThemeCssDto, TrashEntryDto, TrashReceipt,
    TrashRestoreResult, UndoRedoOutcome, UniqueNoteRequest, UniqueNoteResponse,
    UpdateProfileRequest, UpdateVaultRequest, UserId, UserProfileDto, VaultConfigDto,
    VaultDetailDto, VaultId, VaultIdentity, VaultPath, VaultPermission, VaultSettingsDto,
    VaultSettingsPatch, VaultStatusDto, VaultSummary, VaultTreeDto, WorkspaceEntryDto,
    WorkspaceLayoutDto, WorkspaceListDto,
};
use std::{
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// Object-safe boxed future used by dynamically dispatched client traits.
#[cfg(not(target_arch = "wasm32"))]
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Object-safe boxed future used by dynamically dispatched client traits on single-threaded `wasm32`.
#[cfg(target_arch = "wasm32")]
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// Lightweight cooperative cancellation token shared across async/threaded operations.
#[derive(Clone, Debug, Default)]
pub struct CancellationToken(Arc<AtomicBool>);

impl CancellationToken {
    #[must_use]
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// Callback invoked when asynchronous asset fetches or background updates complete
/// (for example `egui::Context::request_repaint()`).
pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

// ============================================================================
// Streaming Types (Two-Phase Sync, Real-Time Events, Paged Large Notes)
// ============================================================================

/// Incremental update emitted during two-phase vault startup sync.
#[derive(Clone, Debug)]
pub enum SyncUpdate {
    /// Phase 1: fast path-only snapshot (`content_indexed == false`).
    Phase1(Arc<VaultSnapshot>),
    /// Phase 2 progress: notes content-indexed so far out of total.
    Progress { indexed: usize, total: usize },
    /// Phase 2 complete: full content, metadata, aliases, tags, and timestamps.
    Complete(Arc<VaultSnapshot>),
}

/// Async stream of [`SyncUpdate`] messages backed by an `async-channel` receiver.
#[derive(Clone, Debug)]
pub struct SyncStream {
    rx: async_channel::Receiver<Result<SyncUpdate, ClientError>>,
}

impl SyncStream {
    #[must_use]
    pub fn new(rx: async_channel::Receiver<Result<SyncUpdate, ClientError>>) -> Self {
        Self { rx }
    }

    pub async fn recv(&self) -> Option<Result<SyncUpdate, ClientError>> {
        self.rx.recv().await.ok()
    }

    pub fn try_recv(&self) -> Option<Result<SyncUpdate, ClientError>> {
        self.rx.try_recv().ok()
    }

    #[must_use]
    pub fn into_receiver(self) -> async_channel::Receiver<Result<SyncUpdate, ClientError>> {
        self.rx
    }
}

/// Async stream of canonical [`EventEnvelope`] notifications (local `notify` or remote SSE).
#[derive(Clone, Debug)]
pub struct EventStream {
    rx: async_channel::Receiver<Result<EventEnvelope, ClientError>>,
}

impl EventStream {
    #[must_use]
    pub fn new(rx: async_channel::Receiver<Result<EventEnvelope, ClientError>>) -> Self {
        Self { rx }
    }

    pub async fn recv(&self) -> Option<Result<EventEnvelope, ClientError>> {
        self.rx.recv().await.ok()
    }

    pub fn try_recv(&self) -> Option<Result<EventEnvelope, ClientError>> {
        self.rx.try_recv().ok()
    }

    #[must_use]
    pub fn into_receiver(self) -> async_channel::Receiver<Result<EventEnvelope, ClientError>> {
        self.rx
    }
}

/// Chunk emitted by [`VaultBackend::read_note_paged`] for large files (> 256 KiB).
#[derive(Clone, Debug)]
pub enum PagedNoteChunk {
    /// Initial UTF-8 preview prefix (typically <= 16 KiB) for immediate display.
    Preview { text: String, total_bytes: u64 },
    /// Complete canonical note document once fully read.
    Complete(Box<NoteDocumentDto>),
}

/// Async stream of [`PagedNoteChunk`] items.
#[derive(Clone, Debug)]
pub struct PagedNoteStream {
    rx: async_channel::Receiver<Result<PagedNoteChunk, ClientError>>,
}

impl PagedNoteStream {
    #[must_use]
    pub fn new(rx: async_channel::Receiver<Result<PagedNoteChunk, ClientError>>) -> Self {
        Self { rx }
    }

    pub async fn recv(&self) -> Option<Result<PagedNoteChunk, ClientError>> {
        self.rx.recv().await.ok()
    }

    pub fn try_recv(&self) -> Option<Result<PagedNoteChunk, ClientError>> {
        self.rx.try_recv().ok()
    }

    #[must_use]
    pub fn into_receiver(self) -> async_channel::Receiver<Result<PagedNoteChunk, ClientError>> {
        self.rx
    }
}

// ============================================================================
// Assets & Attachments Helper Types
// ============================================================================

/// Cached binary asset ready for UI rendering (`bytes://rustidian/<vault_id>/<path>@<rev>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetBlob {
    pub uri: String,
    pub mime: String,
    pub bytes: Arc<[u8]>,
    pub revision: Revision,
}

/// Non-blocking poll state returned by [`AssetProvider::poll_asset`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AssetState {
    Ready(Arc<AssetBlob>),
    Loading,
    Missing(String),
}

/// Result of resolving an image/media link relative to a note without `file://` leaks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedAssetTarget {
    VaultAsset(VaultPath),
    DataUri(String),
    ExternalUrl(String),
    Unresolved(String),
}

/// Playable handle for external media / standalone HTML handoff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExternalMediaHandle {
    /// Direct local vault file (Mode 1 Local Embedded).
    LocalPath(PathBuf),
    /// Staged temporary file (`0600`) downloaded from a remote server.
    StagedTempFile(PathBuf),
    /// Authenticated HTTP stream URL for media players.
    StreamUrl { url: String },
}

/// Raw attachment payload returned by [`VaultBackend::read_attachment`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentBytes {
    pub path: VaultPath,
    pub content_type: String,
    pub revision: Revision,
    pub sha256: String,
    pub bytes: Vec<u8>,
}

/// Result of [`VaultBackend::plan_rename`], pairing the preview DTO with an execution token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedRename {
    pub plan: RenamePlanDto,
    pub plan_token: String,
}

/// Result of [`VaultBackend::execute_rename`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameExecutionResult {
    pub path: VaultPath,
    pub updated_notes: u32,
    pub updated_note_paths: Vec<VaultPath>,
    /// Present when `update_links == false` and the caller may still commit deferred rewrites
    /// via [`VaultBackend::finish_link_updates`].
    pub pending_link_updates_token: Option<String>,
    pub warnings: Vec<String>,
}

/// Query filter for [`VaultBackend::list_notes`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NoteListFilter {
    pub prefix: Option<VaultPath>,
    pub tag: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

/// Update payload for [`VaultBackend::update_bookmark`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BookmarkUpdateRequest {
    pub title: Option<String>,
    pub new_index: Option<usize>,
}

/// Query filter for [`AdminClient::list_users`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UserListFilter {
    pub q: Option<String>,
    pub role: Option<ServerRole>,
    pub disabled: Option<bool>,
}

/// Query filter for [`AdminClient::list_collab_sessions`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AdminCollabSessionFilter {
    pub vault_id: Option<VaultId>,
    pub user_id: Option<UserId>,
}

// ============================================================================
// AssetProvider Trait
// ============================================================================

/// Abstracts image, media, and embed resolution for UI views without exposing `file://`.
pub trait AssetProvider: Send + Sync {
    /// Non-blocking poll for immediate-mode rendering. Kicks off an async/background fetch
    /// on cache miss and calls the registered wake callback once bytes arrive.
    fn poll_asset(&self, vault_id: &VaultId, path: &VaultPath) -> AssetState;

    /// Resolve a Markdown/wiki media target relative to `from` without touching disk/network.
    fn resolve_target(
        &self,
        snapshot: &VaultSnapshot,
        from: &VaultPath,
        target: &str,
    ) -> ResolvedAssetTarget;

    /// Prepare a local path, staged temp file, or stream URL for external media handoff.
    fn prepare_external_media(
        &self,
        vault_id: &VaultId,
        path: &VaultPath,
    ) -> BoxFuture<'_, Result<ExternalMediaHandle, ClientError>>;

    /// Evict cached bytes when an attachment changes or is deleted.
    fn invalidate(&self, vault_id: &VaultId, path: &VaultPath);

    /// Register a wake callback triggered whenever a background asset fetch finishes.
    fn set_wake_callback(&self, wake: Option<WakeCallback>);
}

// ============================================================================
// ServerClient Trait
// ============================================================================

/// Top-level session to either Mode 1 (Local Embedded), Mode 2 (Local Daemon),
/// or Mode 3 (Remote HTTPS Server).
pub trait ServerClient: Send + Sync {
    fn server_id(&self) -> &ServerId;
    fn health(&self) -> BoxFuture<'_, Result<HealthResponse, ClientError>>;
    fn capabilities(&self) -> BoxFuture<'_, Result<ServerCapabilities, ClientError>>;
    fn whoami(&self) -> BoxFuture<'_, Result<Option<PrincipalInfo>, ClientError>>;

    fn list_vaults(&self) -> BoxFuture<'_, Result<Vec<VaultSummary>, ClientError>>;
    fn create_vault(
        &self,
        req: CreateVaultRequest,
    ) -> BoxFuture<'_, Result<VaultDetailDto, ClientError>>;
    fn update_vault(
        &self,
        vault_id: &VaultId,
        req: UpdateVaultRequest,
        expected_etag: Option<&str>,
    ) -> BoxFuture<'_, Result<VaultDetailDto, ClientError>>;
    fn delete_vault(
        &self,
        vault_id: &VaultId,
        delete_files: bool,
    ) -> BoxFuture<'_, Result<(), ClientError>>;
    fn open_vault(
        &self,
        vault_id: &VaultId,
    ) -> BoxFuture<'_, Result<Box<dyn VaultBackend>, ClientError>>;

    fn profile(&self) -> &dyn ProfileClient;
    /// `None` when `auth_mode == AuthMode::None` or caller is unauthenticated.
    fn account(&self) -> Option<&dyn AccountClient>;
    /// `None` when `auth_mode == AuthMode::None` or caller lacks admin privileges.
    fn admin(&self) -> Option<&dyn AdminClient>;
    fn assets(&self) -> Arc<dyn AssetProvider>;

    /// Resolve an `obsidian://` or `rustidian://` URI to a vault + optional path/fragment.
    fn resolve_uri(
        &self,
        uri: &str,
        current_vault_id: Option<&VaultId>,
    ) -> BoxFuture<'_, Result<ResolvedAppUri, ClientError>>;
}

// ============================================================================
// VaultBackend Trait
// ============================================================================

/// Backend-blind vault engine shared identically by `LocalClient` and `RemoteClient`.
pub trait VaultBackend: Send + Sync {
    fn identity(&self) -> &VaultIdentity;

    // --- Two-phase startup sync, status, reindex & real-time events ---
    fn start_sync(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<SyncStream, ClientError>>;
    fn subscribe_events(
        &self,
        last_event_id: Option<&str>,
    ) -> BoxFuture<'_, Result<EventStream, ClientError>>;
    fn vault_status(&self) -> BoxFuture<'_, Result<VaultStatusDto, ClientError>>;
    fn reindex(&self, force: bool) -> BoxFuture<'_, Result<VaultStatusDto, ClientError>>;
    fn vault_tree(&self) -> BoxFuture<'_, Result<VaultTreeDto, ClientError>>;

    // --- Notes CRUD, CAS, patching, conflict resolution & inspection ---
    fn list_notes(
        &self,
        filter: NoteListFilter,
    ) -> BoxFuture<'_, Result<PaginatedResponse<NoteSummary>, ClientError>>;
    fn read_note(&self, path: &VaultPath) -> BoxFuture<'_, Result<NoteDocumentDto, ClientError>>;
    fn read_note_paged(
        &self,
        path: &VaultPath,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<PagedNoteStream, ClientError>>;
    fn save_note(&self, req: SaveNoteRequest)
    -> BoxFuture<'_, Result<SaveNoteResult, ClientError>>;
    fn patch_note(
        &self,
        req: NotePatchRequest,
    ) -> BoxFuture<'_, Result<NotePatchResponse, ClientError>>;
    fn resolve_conflict(
        &self,
        req: ResolveConflictRequest,
    ) -> BoxFuture<'_, Result<NoteDocumentDto, ClientError>>;
    fn create_note(
        &self,
        req: CreateNoteRequest,
    ) -> BoxFuture<'_, Result<NoteDocumentDto, ClientError>>;
    fn duplicate_note(&self, path: &VaultPath) -> BoxFuture<'_, Result<VaultPath, ClientError>>;
    fn import_html(
        &self,
        req: ImportHtmlRequest,
    ) -> BoxFuture<'_, Result<NoteDocumentDto, ClientError>>;

    fn note_outline(&self, path: &VaultPath) -> BoxFuture<'_, Result<NoteOutlineDto, ClientError>>;
    fn note_blocks(
        &self,
        path: &VaultPath,
        fragment: Option<&str>,
    ) -> BoxFuture<'_, Result<NoteBlocksDto, ClientError>>;
    fn note_links(&self, path: &VaultPath) -> BoxFuture<'_, Result<NoteLinksDto, ClientError>>;
    fn note_backlinks(&self, path: &VaultPath) -> BoxFuture<'_, Result<BacklinksDto, ClientError>>;
    fn note_properties(
        &self,
        path: &VaultPath,
    ) -> BoxFuture<'_, Result<NotePropertiesDto, ClientError>>;
    fn patch_note_property(
        &self,
        path: &VaultPath,
        key: &str,
        value: serde_json::Value,
        expected_revision: Option<&Revision>,
    ) -> BoxFuture<'_, Result<NotePropertiesDto, ClientError>>;
    fn delete_note_property(
        &self,
        path: &VaultPath,
        key: &str,
        expected_revision: Option<&Revision>,
    ) -> BoxFuture<'_, Result<NotePropertiesDto, ClientError>>;

    // --- Folders, drawings, duplicate, copy, rename & move ---
    fn create_folder(&self, path: &VaultPath) -> BoxFuture<'_, Result<VaultPath, ClientError>>;
    fn create_drawing(
        &self,
        req: CreateDrawingRequest,
    ) -> BoxFuture<'_, Result<NoteDocumentDto, ClientError>>;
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
    ) -> BoxFuture<'_, Result<CopyEntryResponse, ClientError>>;
    fn plan_rename(
        &self,
        from: &VaultPath,
        to: &VaultPath,
    ) -> BoxFuture<'_, Result<PlannedRename, ClientError>>;
    fn execute_rename(
        &self,
        plan_token: &str,
        update_links: bool,
    ) -> BoxFuture<'_, Result<RenameExecutionResult, ClientError>>;
    fn move_entries(
        &self,
        sources: &[VaultPath],
        target_folder: &VaultPath,
        create_folder: bool,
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
        overwrite: bool,
    ) -> BoxFuture<'_, Result<TrashRestoreResult, ClientError>>;
    fn list_trash(&self) -> BoxFuture<'_, Result<Vec<TrashEntryDto>, ClientError>>;

    // --- Attachments ---
    fn list_attachments(&self) -> BoxFuture<'_, Result<Vec<AttachmentSummary>, ClientError>>;
    fn import_attachment(
        &self,
        req: ImportAttachmentRequest,
    ) -> BoxFuture<'_, Result<AttachmentSummary, ClientError>>;
    fn read_attachment(
        &self,
        path: &VaultPath,
    ) -> BoxFuture<'_, Result<AttachmentBytes, ClientError>>;
    fn put_attachment(
        &self,
        path: &VaultPath,
        bytes: Vec<u8>,
        content_type: Option<&str>,
        expected_revision: Option<&Revision>,
        lock_id: Option<&str>,
    ) -> BoxFuture<'_, Result<AttachmentSummary, ClientError>>;

    // --- Search, Query, Dataview, Links & Graph ---
    fn search_files(
        &self,
        query: &str,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<FileMatchDto>, ClientError>>;
    fn run_query(
        &self,
        query: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> BoxFuture<'_, Result<QueryResultDto, ClientError>>;
    fn evaluate_dataview(
        &self,
        source: &str,
        today: NaiveDate,
    ) -> BoxFuture<'_, Result<DataviewOutcomeDto, ClientError>>;
    fn resolve_link(
        &self,
        from: Option<&VaultPath>,
        target: &str,
    ) -> BoxFuture<'_, Result<ResolveLinkResponse, ClientError>>;
    fn graph_global(
        &self,
        options: &GraphOptionsDto,
    ) -> BoxFuture<'_, Result<GraphDto, ClientError>>;
    fn graph_local(
        &self,
        req: &LocalGraphRequestDto,
    ) -> BoxFuture<'_, Result<GraphDto, ClientError>>;
    fn graph_facets(&self) -> BoxFuture<'_, Result<GraphFacetsDto, ClientError>>;

    // --- Note Aids (Templates, Daily, Periodic, Unique, Random) ---
    fn list_templates(&self) -> BoxFuture<'_, Result<Vec<TemplateSummaryDto>, ClientError>>;
    fn expand_template(
        &self,
        template: &VaultPath,
        title: &str,
    ) -> BoxFuture<'_, Result<String, ClientError>>;
    fn open_or_create_daily(
        &self,
        date: NaiveDate,
    ) -> BoxFuture<'_, Result<NoteAidDocumentDto, ClientError>>;
    fn open_or_create_periodic(
        &self,
        granularity: PeriodicGranularity,
        date: NaiveDate,
    ) -> BoxFuture<'_, Result<NoteAidDocumentDto, ClientError>>;
    fn create_unique_note(
        &self,
        req: UniqueNoteRequest,
    ) -> BoxFuture<'_, Result<UniqueNoteResponse, ClientError>>;
    fn pick_random_note(
        &self,
        exclude: Option<&VaultPath>,
    ) -> BoxFuture<'_, Result<Option<VaultPath>, ClientError>>;

    // --- Vault Config (Read-Only `.obsidian/`) & Mutable Settings ---
    fn vault_config(&self) -> BoxFuture<'_, Result<VaultConfigDto, ClientError>>;
    fn vault_settings(&self) -> BoxFuture<'_, Result<VaultSettingsDto, ClientError>>;
    fn update_vault_settings(
        &self,
        patch: VaultSettingsPatch,
    ) -> BoxFuture<'_, Result<VaultSettingsDto, ClientError>>;

    // --- Sub-clients ---
    fn history(&self) -> &dyn HistoryClient;

    /// Returns `Some(&dyn CollabClient)` on Mode 2 (Local Daemon) and Mode 3 (Remote Server).
    /// Returns `None` on Mode 1 (Local Embedded) for zero CRDT overhead.
    fn collab(&self) -> Option<&dyn CollabClient> {
        None
    }

    // --- Vault-Scoped Operational State (Bookmarks, Order, Workspaces, Table Layouts) ---
    fn get_bookmarks(&self) -> BoxFuture<'_, Result<BookmarksDto, ClientError>>;
    fn add_bookmark(
        &self,
        item: BookmarkItemDto,
    ) -> BoxFuture<'_, Result<BookmarksDto, ClientError>>;
    fn put_bookmarks(
        &self,
        bookmarks: Vec<BookmarkItemDto>,
        expected_revision: Option<&Revision>,
    ) -> BoxFuture<'_, Result<BookmarksDto, ClientError>>;
    fn update_bookmark(
        &self,
        index: usize,
        patch: BookmarkUpdateRequest,
    ) -> BoxFuture<'_, Result<BookmarksDto, ClientError>>;
    fn delete_bookmark(&self, index: usize) -> BoxFuture<'_, Result<BookmarksDto, ClientError>>;

    fn get_explorer_order(&self) -> BoxFuture<'_, Result<ExplorerOrderDto, ClientError>>;
    fn put_explorer_order(
        &self,
        order: ExplorerOrderDto,
        expected_revision: Option<&Revision>,
    ) -> BoxFuture<'_, Result<ExplorerOrderDto, ClientError>>;

    fn list_workspaces(&self) -> BoxFuture<'_, Result<WorkspaceListDto, ClientError>>;
    fn get_workspace(&self, name: &str) -> BoxFuture<'_, Result<WorkspaceEntryDto, ClientError>>;
    fn save_workspace(
        &self,
        name: &str,
        layout: WorkspaceLayoutDto,
    ) -> BoxFuture<'_, Result<WorkspaceEntryDto, ClientError>>;
    fn delete_workspace(&self, name: &str) -> BoxFuture<'_, Result<(), ClientError>>;
    fn activate_workspace(
        &self,
        name: &str,
    ) -> BoxFuture<'_, Result<WorkspaceEntryDto, ClientError>>;

    fn get_table_layouts(&self) -> BoxFuture<'_, Result<TableLayoutsDto, ClientError>>;
    fn put_table_layouts(
        &self,
        layouts: TableLayoutsDto,
        expected_revision: Option<&Revision>,
    ) -> BoxFuture<'_, Result<TableLayoutsDto, ClientError>>;
}

// ============================================================================
// HistoryClient Trait (File Recovery)
// ============================================================================

pub trait HistoryClient: Send + Sync {
    fn list_files(&self) -> BoxFuture<'_, Result<Vec<RecoveryFileDto>, ClientError>>;
    fn list_versions(
        &self,
        path: &VaultPath,
    ) -> BoxFuture<'_, Result<Vec<RecoveryVersionDto>, ClientError>>;
    fn read_version(
        &self,
        path: &VaultPath,
        version_id: u64,
    ) -> BoxFuture<'_, Result<RecoveryVersionContentDto, ClientError>>;
    fn diff_version(
        &self,
        path: &VaultPath,
        version_id: u64,
        against: Option<&str>,
    ) -> BoxFuture<'_, Result<RecoveryDiffDto, ClientError>>;
    fn restore_version(
        &self,
        req: RecoveryRestoreRequest,
    ) -> BoxFuture<'_, Result<NoteDocumentDto, ClientError>>;
    fn capture_snapshot(
        &self,
        path: &VaultPath,
        content: &str,
        force: bool,
    ) -> BoxFuture<'_, Result<bool, ClientError>>;
    fn configure(
        &self,
        config: RecoveryConfigDto,
    ) -> BoxFuture<'_, Result<RecoveryConfigDto, ClientError>>;
    fn clear(&self) -> BoxFuture<'_, Result<(), ClientError>>;
}

// ============================================================================
// ProfileClient Trait (Synced User Profile)
// ============================================================================

pub trait ProfileClient: Send + Sync {
    fn get_preferences(&self) -> BoxFuture<'_, Result<ProfilePreferencesDto, ClientError>>;
    fn patch_preferences(
        &self,
        patch: ProfilePreferencesPatch,
    ) -> BoxFuture<'_, Result<ProfilePreferencesDto, ClientError>>;
    fn get_theme_css(&self) -> BoxFuture<'_, Result<ThemeCssDto, ClientError>>;
    fn put_theme_css(&self, css: String) -> BoxFuture<'_, Result<ThemeCssDto, ClientError>>;
    fn get_hotkeys(&self) -> BoxFuture<'_, Result<HotkeysDto, ClientError>>;
    fn put_hotkeys(
        &self,
        bindings: std::collections::BTreeMap<String, Vec<String>>,
    ) -> BoxFuture<'_, Result<HotkeysDto, ClientError>>;
    fn get_home_note(&self) -> BoxFuture<'_, Result<HomeNoteDto, ClientError>>;
    fn put_home_note(
        &self,
        target: Option<HomeNoteTargetDto>,
    ) -> BoxFuture<'_, Result<HomeNoteDto, ClientError>>;
    fn get_frecency(&self, limit: Option<usize>)
    -> BoxFuture<'_, Result<FrecencyDto, ClientError>>;
    fn record_open(&self, req: FrecencyRecordRequest) -> BoxFuture<'_, Result<(), ClientError>>;
    fn get_drawing_library(&self) -> BoxFuture<'_, Result<DrawingLibraryDto, ClientError>>;
    fn put_drawing_library(
        &self,
        library: DrawingLibraryDto,
    ) -> BoxFuture<'_, Result<DrawingLibraryDto, ClientError>>;
}

// ============================================================================
// AccountClient Trait (`/v1/me/*`)
// ============================================================================

pub trait AccountClient: Send + Sync {
    fn get_me(&self) -> BoxFuture<'_, Result<UserProfileDto, ClientError>>;
    fn update_me(
        &self,
        patch: UpdateProfileRequest,
    ) -> BoxFuture<'_, Result<UserProfileDto, ClientError>>;
    fn change_password(&self, req: ChangePasswordRequest)
    -> BoxFuture<'_, Result<(), ClientError>>;
    fn list_sessions(&self) -> BoxFuture<'_, Result<Vec<SessionDto>, ClientError>>;
    fn revoke_session(&self, session_id: &str) -> BoxFuture<'_, Result<(), ClientError>>;
    fn list_tokens(&self) -> BoxFuture<'_, Result<Vec<PatSummaryDto>, ClientError>>;
    fn create_token(
        &self,
        req: CreatePatRequest,
    ) -> BoxFuture<'_, Result<CreatePatResponse, ClientError>>;
    fn revoke_token(&self, token_id: &str) -> BoxFuture<'_, Result<(), ClientError>>;
    fn list_oauth_consents(&self) -> BoxFuture<'_, Result<Vec<OAuthConsentDto>, ClientError>>;
    fn revoke_oauth_consent(&self, client_id: &str) -> BoxFuture<'_, Result<(), ClientError>>;
}

// ============================================================================
// AdminClient Trait (`/v1/admin/*`)
// ============================================================================

pub trait AdminClient: Send + Sync {
    fn list_users(
        &self,
        filter: UserListFilter,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> BoxFuture<'_, Result<PaginatedResponse<AdminUserDto>, ClientError>>;
    fn create_user(
        &self,
        req: AdminCreateUserRequest,
    ) -> BoxFuture<'_, Result<AdminCreateUserResponse, ClientError>>;
    fn get_user(&self, user_id: &UserId) -> BoxFuture<'_, Result<AdminUserDto, ClientError>>;
    fn update_user(
        &self,
        user_id: &UserId,
        patch: AdminUpdateUserRequest,
    ) -> BoxFuture<'_, Result<AdminUserDto, ClientError>>;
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
    ) -> BoxFuture<'_, Result<Vec<AdminVaultGrantDto>, ClientError>>;
    fn set_user_vault_grant(
        &self,
        user_id: &UserId,
        vault_id: &VaultId,
        permission: VaultPermission,
    ) -> BoxFuture<'_, Result<AdminVaultGrantDto, ClientError>>;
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
    ) -> BoxFuture<'_, Result<PaginatedResponse<AdminInviteDto>, ClientError>>;
    fn create_invite(
        &self,
        req: CreateInviteRequest,
    ) -> BoxFuture<'_, Result<CreateInviteResponse, ClientError>>;
    fn revoke_invite(&self, invite_id: &str) -> BoxFuture<'_, Result<(), ClientError>>;
    fn list_oauth_clients(
        &self,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> BoxFuture<'_, Result<PaginatedResponse<AdminOAuthClientDto>, ClientError>>;
    fn revoke_oauth_client(&self, client_id: &str) -> BoxFuture<'_, Result<(), ClientError>>;
    fn list_audit_log(
        &self,
        filter: AuditLogFilter,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> BoxFuture<'_, Result<PaginatedResponse<AuditLogEntryDto>, ClientError>>;
    fn list_collab_sessions(
        &self,
        filter: AdminCollabSessionFilter,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> BoxFuture<'_, Result<PaginatedResponse<AdminCollabSessionDto>, ClientError>>;
    fn disconnect_collab_session(&self, session_id: &str)
    -> BoxFuture<'_, Result<(), ClientError>>;
}

// ============================================================================
// CollabClient & CollabDocHandle Traits (`rustidian.collab.v1`)
// ============================================================================

/// Vault-scoped collaborative editing, presence, and advisory locking client.
pub trait CollabClient: Send + Sync {
    fn open_doc(
        &self,
        path: &VaultPath,
        requested_mode: CollabMode,
    ) -> BoxFuture<'_, Result<Box<dyn CollabDocHandle>, ClientError>>;
    fn list_sessions(&self) -> BoxFuture<'_, Result<Vec<CollabRoomSessionDto>, ClientError>>;
    fn note_status(&self, path: &VaultPath)
    -> BoxFuture<'_, Result<NoteCollabStatus, ClientError>>;
    fn flush_note(
        &self,
        path: &VaultPath,
        capture_recovery: bool,
    ) -> BoxFuture<'_, Result<CollabFlushResponse, ClientError>>;
    fn sync_note_http(
        &self,
        path: &VaultPath,
        req: CollabSyncRequest,
    ) -> BoxFuture<'_, Result<CollabSyncResponse, ClientError>>;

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

/// Non-blocking, per-tab collaborative document handle consumed directly by editors.
pub trait CollabDocHandle: Send + Sync {
    fn doc_id(&self) -> &str;
    fn path(&self) -> VaultPath;
    fn mode(&self) -> CollabMode;
    fn sync_state(&self) -> CollabSyncState;
    fn current_text(&self) -> String;

    fn apply_local_edit(
        &self,
        start_byte: usize,
        end_byte: usize,
        replacement: &str,
        selection_before: (usize, usize),
        selection_after: (usize, usize),
        timestamp_ms: i64,
    ) -> Result<(), ClientError>;

    fn can_undo(&self) -> bool;
    fn can_redo(&self) -> bool;
    fn undo(&self) -> Option<UndoRedoOutcome>;
    fn redo(&self) -> Option<UndoRedoOutcome>;
    fn push_external_undo_marker(&self, marker: u64);

    fn update_local_awareness(
        &self,
        anchor_char: usize,
        head_char: usize,
        mode: &str,
        active_table_cell: Option<(u32, u32, u32)>,
    );

    fn remote_cursors(&self) -> Vec<RemoteCursor>;
    fn try_recv_event(&self) -> Option<CollabEvent>;
    fn close(&self);
}
