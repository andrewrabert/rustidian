//! Non-blocking egui async/worker bridge (`ClientBridge`) for remote servers,
//! local daemons, OAuth 2.1 PKCE loopback & PAT sign-in, remote vaults, SSE
//! event streaming, Account/Admin APIs, and live `CollabDocHandle` sessions.
//!
//! Hard invariants:
//! - **Zero startup / idle overhead in Mode 1 Local Embedded**: the internal
//!   Tokio runtime (`OnceLock<tokio::runtime::Runtime>`) is NOT initialized
//!   until the first remote or daemon command is dispatched.
//! - **Zero polling timers**: every background task pushes a typed event into
//!   an `async_channel::Sender` and invokes `egui::Context::request_repaint()`
//!   only when new state arrives.
//! - **Stale-response dropping**: every vault-scoped operation carries a
//!   monotonic `generation` counter so switching or closing vaults discards
//!   superseded completions cleanly.

#[cfg(not(target_arch = "wasm32"))]
use chrono::{Duration as ChronoDuration, Utc};
use eframe::egui;
#[cfg(target_arch = "wasm32")]
use rustidian_client::MemoryCredentialStore;
use rustidian_client::{
    AdminCollabSessionFilter, CancellationToken, ClientError, ClientRegistry, CollabDocHandle,
    CredentialStore, RemoteClient, RemoteClientConfig, SecretString, ServerClient, ServerProfile,
    StoredCredential, SyncUpdate, UserListFilter, VaultBackend, VaultSnapshot,
    remote::http::{HttpTransport, revoke_oauth_token},
};
#[cfg(not(target_arch = "wasm32"))]
use rustidian_client::{
    EncryptedFileCredentialStore,
    remote::http::{
        build_authorize_url, discover_oauth, exchange_code, generate_pkce, register_dcr,
    },
};
#[cfg(not(target_arch = "wasm32"))]
use rustidian_protocol::DcrRequest;
use rustidian_protocol::{
    AcquireLockRequest, AdminCollabSessionDto, AdminCreateUserRequest, AdminCreateUserResponse,
    AdminInviteDto, AdminOAuthClientDto, AdminResetPasswordRequest, AdminResetPasswordResponse,
    AdminUpdateUserRequest, AdminUserDto, AdminVaultGrantDto, AdvisoryLock, AuditLogEntryDto,
    AuditLogFilter, AuthMode, ChangePasswordRequest, CollabCloseReason, CollabEvent,
    CollabFlushResponse, CollabMode, CollabSyncState, ConflictResolution, CreateInviteRequest,
    CreateInviteResponse, CreateNoteRequest, CreatePatRequest, CreatePatResponse,
    CreateVaultRequest, EventEnvelope, HealthResponse, InviteStatus, LockChangeAction, MutationId,
    NoteDocumentDto, OAuthConsentDto, OAuthScope, PaginatedResponse, PatSummaryDto,
    PermissionRevokedReason, PresenceEntry, PrincipalInfo, ProblemDetails, Revision,
    SaveNoteRequest, SaveNoteResult, ServerCapabilities, ServerEvent, ServerId, SessionDto,
    TrashReceipt, UpdateProfileRequest, UpdateVaultRequest, UserId, UserProfileDto,
    VaultCollabSettings, VaultDetailDto, VaultId, VaultIdentity, VaultPath, VaultPermission,
    VaultSettingsDto, VaultSettingsPatch, VaultSummary,
};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
#[cfg(not(target_arch = "wasm32"))]
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::Notify,
};
use web_time::Instant;

#[cfg(not(target_arch = "wasm32"))]
const OAUTH_LOOPBACK_TIMEOUT: Duration = Duration::from_secs(300);
#[cfg(not(target_arch = "wasm32"))]
const OAUTH_CALLBACK_MAX_BYTES: usize = 8 * 1024;
const SSE_INITIAL_BACKOFF: Duration = Duration::from_secs(1);
const SSE_MAX_BACKOFF: Duration = Duration::from_secs(30);

/// Structured cloneable error forwarded to UI views with full RFC 9457 fidelity.
#[derive(Clone, Debug, PartialEq)]
pub struct BridgeError {
    pub message: String,
    pub problem: Option<Box<ProblemDetails>>,
    pub is_unauthorized: bool,
    pub is_revision_mismatch: bool,
    pub is_locked: bool,
    pub is_conflict: bool,
    pub is_forbidden: bool,
}

impl BridgeError {
    pub fn from_client(err: &ClientError) -> Self {
        Self {
            message: err.to_string(),
            problem: err.problem().cloned().map(Box::new),
            is_unauthorized: err.is_unauthorized(),
            is_revision_mismatch: err.is_revision_mismatch(),
            is_locked: err.is_locked(),
            is_conflict: err.is_conflict(),
            is_forbidden: err.is_forbidden(),
        }
    }

    pub fn message(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            problem: None,
            is_unauthorized: false,
            is_revision_mismatch: false,
            is_locked: false,
            is_conflict: false,
            is_forbidden: false,
        }
    }
}

impl std::fmt::Display for BridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Connection lifecycle state for one configured remote server profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerStatus {
    Connected,
    Reconnecting,
    SignedOut,
    AuthRequired,
    Offline(String),
}

/// Cached UI state for one configured remote server or local daemon profile.
#[derive(Clone, Debug)]
pub struct ServerEntryState {
    pub profile: ServerProfile,
    pub status: ServerStatus,
    pub capabilities: Option<ServerCapabilities>,
    pub principal: Option<PrincipalInfo>,
    pub vaults: Vec<VaultSummary>,
    pub vault_editors: BTreeMap<VaultId, u32>,
    pub health_rtt_ms: Option<u64>,
    pub last_error: Option<String>,
}

impl ServerEntryState {
    fn new(profile: ServerProfile) -> Self {
        let status = match profile.auth_mode {
            Some(AuthMode::None) => ServerStatus::Offline("Not connected".into()),
            Some(AuthMode::OAuth2Embedded | AuthMode::OAuth2External) => ServerStatus::SignedOut,
            None => ServerStatus::Offline("Not checked".into()),
        };
        Self {
            profile,
            status,
            capabilities: None,
            principal: None,
            vaults: Vec::new(),
            vault_editors: BTreeMap::new(),
            health_rtt_ms: None,
            last_error: None,
        }
    }
}

/// Non-blocking mid-session permission downgrade/revocation notice banner state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionBannerState {
    pub message: String,
    pub revoked_reason: Option<PermissionRevokedReason>,
    pub requires_signin: bool,
    pub has_unacked_draft: bool,
}

/// Non-blocking reconnect / offline WAL / auth-required banner state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionBannerState {
    pub message: String,
    pub auth_required: bool,
    pub pending_edits: usize,
}

/// Cancellation handle for an in-flight OAuth 2.1 PKCE loopback listener.
#[derive(Clone)]
pub struct OAuthLoopbackFlow {
    pub server_id: ServerId,
    pub cancel: CancellationToken,
    #[cfg(not(target_arch = "wasm32"))]
    cancel_notify: Arc<Notify>,
}

impl OAuthLoopbackFlow {
    #[cfg(not(target_arch = "wasm32"))]
    fn new(server_id: ServerId) -> Self {
        Self {
            server_id,
            cancel: CancellationToken::new(),
            cancel_notify: Arc::new(Notify::new()),
        }
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
        #[cfg(not(target_arch = "wasm32"))]
        self.cancel_notify.notify_waiters();
    }
}

/// Live state for the currently opened remote (Mode 2/3) vault.
pub struct ActiveRemoteVault {
    pub server_id: ServerId,
    pub vault_id: VaultId,
    pub identity: VaultIdentity,
    pub backend: Arc<dyn VaultBackend>,
    pub snapshot: Option<Arc<VaultSnapshot>>,
    pub sse_connected: bool,
    pub offline_pending_tabs: usize,
    pub collab_settings: Option<VaultCollabSettings>,
    pub collab_handles: BTreeMap<VaultPath, Box<dyn CollabDocHandle>>,
    pub active_locks: BTreeMap<VaultPath, AdvisoryLock>,
    pub vault_presence: BTreeMap<VaultPath, Vec<PresenceEntry>>,
    pub permission_banner: Option<PermissionBannerState>,
    pub connection_banner: Option<ConnectionBannerState>,
    cancel: CancellationToken,
}

impl ActiveRemoteVault {
    fn close_all(&mut self) {
        self.cancel.cancel();
        for handle in self.collab_handles.values() {
            handle.close();
        }
        self.collab_handles.clear();
    }
}

/// Bundled self-service account overview returned by `LoadAccountOverview`.
#[derive(Clone, Debug)]
pub struct AccountOverview {
    pub profile: UserProfileDto,
    pub sessions: Vec<SessionDto>,
    pub tokens: Vec<PatSummaryDto>,
    pub consents: Vec<OAuthConsentDto>,
}

/// Result of `ProbeServer`.
#[derive(Clone, Debug)]
pub struct ServerProbeResult {
    pub normalized_url: String,
    pub capabilities: ServerCapabilities,
    pub health: Option<HealthResponse>,
    pub rtt_ms: u64,
}

/// Authoritative server state bundle returned by `RefreshServer`.
#[derive(Clone, Debug)]
pub struct ServerRefreshPayload {
    pub capabilities: ServerCapabilities,
    pub principal: Option<PrincipalInfo>,
    pub vaults: Vec<VaultSummary>,
    pub vault_editors: BTreeMap<VaultId, u32>,
}

/// Authoritative sign-in payload returned by `StartOAuthLogin` and `SignInWithPat`.
#[derive(Clone, Debug)]
pub struct AuthSignedInPayload {
    pub capabilities: ServerCapabilities,
    pub principal: Option<PrincipalInfo>,
    pub vaults: Vec<VaultSummary>,
}

/// Non-blocking commands dispatched from egui UI views into [`ClientBridge`].
pub enum BridgeCommand {
    // --- Server management ---
    LoadRegistry,
    ProbeServer {
        url: String,
        allow_insecure_http: bool,
    },
    AddOrUpdateServer {
        profile: ServerProfile,
    },
    RemoveServer {
        server_id: ServerId,
    },
    RefreshServer {
        server_id: ServerId,
    },
    PingServer {
        server_id: ServerId,
    },
    StartOAuthLogin {
        server_id: ServerId,
    },
    CancelOAuthLogin {
        server_id: ServerId,
    },
    SignInWithPat {
        server_id: ServerId,
        pat: SecretString,
    },
    SignOut {
        server_id: ServerId,
    },

    // --- Remote vault lifecycle & CRUD ---
    CreateRemoteVault {
        server_id: ServerId,
        request: CreateVaultRequest,
    },
    UpdateRemoteVault {
        server_id: ServerId,
        vault_id: VaultId,
        request: UpdateVaultRequest,
        expected_etag: Option<String>,
    },
    DeleteRemoteVault {
        server_id: ServerId,
        vault_id: VaultId,
        delete_files: bool,
    },
    LoadVaultSettings {
        server_id: ServerId,
        vault_id: VaultId,
    },
    UpdateVaultSettings {
        server_id: ServerId,
        vault_id: VaultId,
        patch: Box<VaultSettingsPatch>,
    },
    OpenRemoteVault {
        server_id: ServerId,
        vault_id: VaultId,
    },
    CloseRemoteVault,
    ReadRemoteNote {
        path: VaultPath,
    },
    SaveRemoteNote {
        path: VaultPath,
        text: String,
        expected_revision: Option<Revision>,
        mutation_id: Option<MutationId>,
    },
    CreateRemoteNote {
        request: CreateNoteRequest,
    },
    DeleteRemoteEntries {
        paths: Vec<VaultPath>,
    },
    OpenCollabDoc {
        path: VaultPath,
        write: bool,
    },
    CloseCollabDoc {
        path: VaultPath,
    },
    FlushCollabDoc {
        path: VaultPath,
        capture_recovery: bool,
    },
    AcquireLock {
        path: VaultPath,
        reason: Option<String>,
    },
    ReleaseLock {
        path: VaultPath,
        lock_id: Option<String>,
        force: bool,
    },

    // --- Account (`/v1/me/*`) ---
    LoadAccountOverview {
        server_id: ServerId,
    },
    UpdateMyProfile {
        server_id: ServerId,
        patch: UpdateProfileRequest,
    },
    ChangeMyPassword {
        server_id: ServerId,
        request: ChangePasswordRequest,
    },
    RevokeMySession {
        server_id: ServerId,
        session_id: String,
    },
    RevokeOtherSessions {
        server_id: ServerId,
        session_ids: Vec<String>,
    },
    CreateMyToken {
        server_id: ServerId,
        request: CreatePatRequest,
    },
    RevokeMyToken {
        server_id: ServerId,
        token_id: String,
    },
    RevokeMyConsent {
        server_id: ServerId,
        client_id: String,
    },

    // --- Admin (`/v1/admin/*`) ---
    AdminListUsers {
        server_id: ServerId,
        filter: UserListFilter,
        cursor: Option<String>,
        limit: Option<u32>,
    },
    AdminCreateUser {
        server_id: ServerId,
        request: AdminCreateUserRequest,
    },
    AdminGetUser {
        server_id: ServerId,
        user_id: UserId,
    },
    AdminUpdateUser {
        server_id: ServerId,
        user_id: UserId,
        patch: AdminUpdateUserRequest,
    },
    AdminDeleteUser {
        server_id: ServerId,
        user_id: UserId,
    },
    AdminResetPassword {
        server_id: ServerId,
        user_id: UserId,
        request: AdminResetPasswordRequest,
    },
    AdminRevokeUserSessions {
        server_id: ServerId,
        user_id: UserId,
        include_oauth_tokens: Option<bool>,
    },
    AdminSetVaultGrant {
        server_id: ServerId,
        user_id: UserId,
        vault_id: VaultId,
        permission: VaultPermission,
    },
    AdminDeleteVaultGrant {
        server_id: ServerId,
        user_id: UserId,
        vault_id: VaultId,
    },
    AdminListInvites {
        server_id: ServerId,
        status: Option<InviteStatus>,
        cursor: Option<String>,
        limit: Option<u32>,
    },
    AdminCreateInvite {
        server_id: ServerId,
        request: CreateInviteRequest,
    },
    AdminRevokeInvite {
        server_id: ServerId,
        invite_id: String,
    },
    AdminListOAuthClients {
        server_id: ServerId,
        cursor: Option<String>,
        limit: Option<u32>,
    },
    AdminRevokeOAuthClient {
        server_id: ServerId,
        client_id: String,
    },
    AdminListAuditLog {
        server_id: ServerId,
        filter: AuditLogFilter,
        cursor: Option<String>,
        limit: Option<u32>,
    },
    AdminListCollabSessions {
        server_id: ServerId,
        filter: AdminCollabSessionFilter,
        cursor: Option<String>,
        limit: Option<u32>,
    },
    AdminDisconnectCollabSession {
        server_id: ServerId,
        session_id: String,
    },
}

/// Non-blocking events drained by the UI thread via [`ClientBridge::try_recv`].
#[derive(Debug)]
pub enum BridgeEvent {
    // --- Server management ---
    RegistryLoaded {
        req_id: u64,
        result: Result<Vec<ServerProfile>, BridgeError>,
    },
    ServerProbed {
        req_id: u64,
        url: String,
        result: Result<ServerProbeResult, BridgeError>,
    },
    ServerSaved {
        req_id: u64,
        result: Result<ServerProfile, BridgeError>,
    },
    ServerRemoved {
        req_id: u64,
        server_id: ServerId,
        result: Result<bool, BridgeError>,
    },
    ServerRefreshed {
        req_id: u64,
        server_id: ServerId,
        result: Result<Box<ServerRefreshPayload>, BridgeError>,
    },
    ServerPinged {
        req_id: u64,
        server_id: ServerId,
        result: Result<(HealthResponse, u64), BridgeError>,
    },
    OAuthAuthorizeReady {
        req_id: u64,
        server_id: ServerId,
        authorize_url: String,
    },
    OAuthCancelled {
        req_id: u64,
        server_id: ServerId,
    },
    AuthSignedIn {
        req_id: u64,
        server_id: ServerId,
        result: Result<Box<AuthSignedInPayload>, BridgeError>,
    },
    AuthSignedOut {
        req_id: u64,
        server_id: ServerId,
        result: Result<(), BridgeError>,
    },

    // --- Remote vault lifecycle & CRUD ---
    RemoteVaultCreated {
        req_id: u64,
        server_id: ServerId,
        result: Result<VaultDetailDto, BridgeError>,
    },
    RemoteVaultUpdated {
        req_id: u64,
        server_id: ServerId,
        vault_id: VaultId,
        result: Result<VaultDetailDto, BridgeError>,
    },
    RemoteVaultDeleted {
        req_id: u64,
        server_id: ServerId,
        vault_id: VaultId,
        result: Result<(), BridgeError>,
    },
    VaultSettingsLoaded {
        req_id: u64,
        server_id: ServerId,
        vault_id: VaultId,
        result: Result<Box<VaultSettingsDto>, BridgeError>,
    },
    VaultSettingsUpdated {
        req_id: u64,
        server_id: ServerId,
        vault_id: VaultId,
        result: Result<Box<VaultSettingsDto>, BridgeError>,
    },
    RemoteVaultOpened {
        req_id: u64,
        server_id: ServerId,
        vault_id: VaultId,
        result: Result<VaultIdentity, BridgeError>,
    },
    RemoteVaultClosed {
        req_id: u64,
    },
    RemoteVaultSyncUpdate {
        vault_id: VaultId,
        update: Result<SyncUpdate, BridgeError>,
    },
    RemoteVaultSseState {
        vault_id: VaultId,
        connected: bool,
        error: Option<String>,
    },
    RemoteVaultEvent {
        vault_id: VaultId,
        envelope: Box<EventEnvelope>,
    },
    RemoteNoteRead {
        req_id: u64,
        path: VaultPath,
        result: Result<Box<NoteDocumentDto>, BridgeError>,
    },
    RemoteNoteSaved {
        req_id: u64,
        path: VaultPath,
        result: Result<SaveNoteResult, BridgeError>,
    },
    RemoteNoteCreated {
        req_id: u64,
        result: Result<Box<NoteDocumentDto>, BridgeError>,
    },
    RemoteEntriesDeleted {
        req_id: u64,
        paths: Vec<VaultPath>,
        result: Result<TrashReceipt, BridgeError>,
    },
    CollabDocOpened {
        req_id: u64,
        path: VaultPath,
        result: Result<CollabMode, BridgeError>,
    },
    CollabDocClosed {
        req_id: u64,
        path: VaultPath,
    },
    CollabDocFlushed {
        req_id: u64,
        path: VaultPath,
        result: Result<CollabFlushResponse, BridgeError>,
    },
    LockAcquired {
        req_id: u64,
        path: VaultPath,
        result: Result<AdvisoryLock, BridgeError>,
    },
    LockReleased {
        req_id: u64,
        path: VaultPath,
        result: Result<(), BridgeError>,
    },

    // --- Account (`/v1/me/*`) ---
    AccountOverviewLoaded {
        req_id: u64,
        server_id: ServerId,
        result: Result<AccountOverview, BridgeError>,
    },
    MyProfileUpdated {
        req_id: u64,
        server_id: ServerId,
        result: Result<UserProfileDto, BridgeError>,
    },
    MyPasswordChanged {
        req_id: u64,
        server_id: ServerId,
        result: Result<(), BridgeError>,
    },
    MySessionRevoked {
        req_id: u64,
        server_id: ServerId,
        session_id: String,
        result: Result<(), BridgeError>,
    },
    OtherSessionsRevoked {
        req_id: u64,
        server_id: ServerId,
        result: Result<usize, BridgeError>,
    },
    MyTokenCreated {
        req_id: u64,
        server_id: ServerId,
        result: Result<CreatePatResponse, BridgeError>,
    },
    MyTokenRevoked {
        req_id: u64,
        server_id: ServerId,
        token_id: String,
        result: Result<(), BridgeError>,
    },
    MyConsentRevoked {
        req_id: u64,
        server_id: ServerId,
        client_id: String,
        result: Result<(), BridgeError>,
    },

    // --- Admin (`/v1/admin/*`) ---
    AdminUsersListed {
        req_id: u64,
        server_id: ServerId,
        append: bool,
        result: Result<PaginatedResponse<AdminUserDto>, BridgeError>,
    },
    AdminUserCreated {
        req_id: u64,
        server_id: ServerId,
        result: Result<AdminCreateUserResponse, BridgeError>,
    },
    AdminUserFetched {
        req_id: u64,
        server_id: ServerId,
        user_id: UserId,
        result: Result<(AdminUserDto, Vec<AdminVaultGrantDto>), BridgeError>,
    },
    AdminUserUpdated {
        req_id: u64,
        server_id: ServerId,
        user_id: UserId,
        result: Result<AdminUserDto, BridgeError>,
    },
    AdminUserDeleted {
        req_id: u64,
        server_id: ServerId,
        user_id: UserId,
        result: Result<(), BridgeError>,
    },
    AdminPasswordReset {
        req_id: u64,
        server_id: ServerId,
        user_id: UserId,
        result: Result<AdminResetPasswordResponse, BridgeError>,
    },
    AdminUserSessionsRevoked {
        req_id: u64,
        server_id: ServerId,
        user_id: UserId,
        result: Result<(), BridgeError>,
    },
    AdminVaultGrantSet {
        req_id: u64,
        server_id: ServerId,
        user_id: UserId,
        vault_id: VaultId,
        result: Result<AdminVaultGrantDto, BridgeError>,
    },
    AdminVaultGrantDeleted {
        req_id: u64,
        server_id: ServerId,
        user_id: UserId,
        vault_id: VaultId,
        result: Result<(), BridgeError>,
    },
    AdminInvitesListed {
        req_id: u64,
        server_id: ServerId,
        append: bool,
        result: Result<PaginatedResponse<AdminInviteDto>, BridgeError>,
    },
    AdminInviteCreated {
        req_id: u64,
        server_id: ServerId,
        result: Result<CreateInviteResponse, BridgeError>,
    },
    AdminInviteRevoked {
        req_id: u64,
        server_id: ServerId,
        invite_id: String,
        result: Result<(), BridgeError>,
    },
    AdminOAuthClientsListed {
        req_id: u64,
        server_id: ServerId,
        append: bool,
        result: Result<PaginatedResponse<AdminOAuthClientDto>, BridgeError>,
    },
    AdminOAuthClientRevoked {
        req_id: u64,
        server_id: ServerId,
        client_id: String,
        result: Result<(), BridgeError>,
    },
    AdminAuditLogListed {
        req_id: u64,
        server_id: ServerId,
        append: bool,
        result: Result<PaginatedResponse<AuditLogEntryDto>, BridgeError>,
    },
    AdminCollabSessionsListed {
        req_id: u64,
        server_id: ServerId,
        append: bool,
        result: Result<PaginatedResponse<AdminCollabSessionDto>, BridgeError>,
    },
    AdminCollabSessionDisconnected {
        req_id: u64,
        server_id: ServerId,
        session_id: String,
        result: Result<(), BridgeError>,
    },
}

/// Internal channel payload allowing non-`Debug` trait objects (`Arc<dyn VaultBackend>`,
/// `Box<dyn CollabDocHandle>`) to be installed cleanly into [`ClientBridge`] inside `try_recv`.
enum BridgeMessage {
    Public {
        generation: Option<u64>,
        event: Box<BridgeEvent>,
    },
    InstallRemoteVault {
        req_id: u64,
        generation: u64,
        server_id: ServerId,
        vault_id: VaultId,
        identity: VaultIdentity,
        backend: Arc<dyn VaultBackend>,
        collab_settings: Option<VaultCollabSettings>,
        initial_locks: BTreeMap<VaultPath, AdvisoryLock>,
        initial_presence: BTreeMap<VaultPath, Vec<PresenceEntry>>,
        cancel: CancellationToken,
    },
    InstallCollabHandle {
        req_id: u64,
        generation: u64,
        path: VaultPath,
        handle: Box<dyn CollabDocHandle>,
    },
}

/// Non-blocking egui adapter over `rustidian-client` (`ClientRegistry`,
/// `EncryptedFileCredentialStore`, `RemoteClient`, `VaultBackend`, `CollabDocHandle`).
pub struct ClientBridge {
    registry: ClientRegistry,
    credentials: Arc<dyn CredentialStore>,
    wal_base_dir: PathBuf,
    #[cfg(not(target_arch = "wasm32"))]
    runtime: OnceLock<tokio::runtime::Runtime>,
    repaint_ctx: Arc<RwLock<Option<egui::Context>>>,
    tx: async_channel::Sender<BridgeMessage>,
    rx: async_channel::Receiver<BridgeMessage>,
    next_req_id: AtomicU64,
    vault_generation: u64,
    clients: BTreeMap<ServerId, Arc<RemoteClient>>,
    server_entries: BTreeMap<ServerId, ServerEntryState>,
    oauth_flows: BTreeMap<ServerId, OAuthLoopbackFlow>,
    active_remote: Option<ActiveRemoteVault>,
}

impl Default for ClientBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl ClientBridge {
    /// Creates a new [`ClientBridge`] using standard XDG data/state directories.
    /// Does **not** spawn a Tokio runtime or any background threads.
    #[must_use]
    pub fn new() -> Self {
        let data_dir = default_data_dir();
        let state_dir = default_state_dir();
        Self::with_dirs(data_dir, state_dir)
    }

    /// Creates a [`ClientBridge`] rooted at explicit data and state directories
    /// (ideal for isolated tests and disposable profiles).
    #[must_use]
    pub fn with_dirs(data_dir: PathBuf, state_dir: PathBuf) -> Self {
        let registry = ClientRegistry::new(data_dir);
        #[cfg(not(target_arch = "wasm32"))]
        let credentials: Arc<dyn CredentialStore> =
            Arc::new(EncryptedFileCredentialStore::new(&state_dir));
        #[cfg(target_arch = "wasm32")]
        let credentials: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
        let wal_base_dir = state_dir.join("collab-wal");
        let (tx, rx) = async_channel::unbounded();
        Self {
            registry,
            credentials,
            wal_base_dir,
            #[cfg(not(target_arch = "wasm32"))]
            runtime: OnceLock::new(),
            repaint_ctx: Arc::new(RwLock::new(None)),
            tx,
            rx,
            next_req_id: AtomicU64::new(1),
            vault_generation: 0,
            clients: BTreeMap::new(),
            server_entries: BTreeMap::new(),
            oauth_flows: BTreeMap::new(),
            active_remote: None,
        }
    }

    /// Registers the `egui::Context` woken whenever a background task emits an event.
    pub fn set_repaint_ctx(&mut self, ctx: egui::Context) {
        if let Ok(mut guard) = self.repaint_ctx.write() {
            *guard = Some(ctx);
        }
    }

    /// Returns whether the lazy Tokio runtime has been initialized yet.
    /// Guaranteed to stay `false` in Mode 1 Local Embedded usage.
    #[must_use]
    pub fn runtime_initialized(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.runtime.get().is_some()
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    #[must_use]
    pub fn current_generation(&self) -> u64 {
        self.vault_generation
    }

    #[must_use]
    pub fn registry(&self) -> &ClientRegistry {
        &self.registry
    }

    #[must_use]
    pub fn credential_store_label(&self) -> &'static str {
        self.credentials.backend_label()
    }

    #[must_use]
    pub fn server_entries(&self) -> &BTreeMap<ServerId, ServerEntryState> {
        &self.server_entries
    }

    #[must_use]
    pub fn active_remote(&self) -> Option<&ActiveRemoteVault> {
        self.active_remote.as_ref()
    }

    pub fn active_remote_mut(&mut self) -> Option<&mut ActiveRemoteVault> {
        self.active_remote.as_mut()
    }

    #[must_use]
    pub fn is_remote_active(&self) -> bool {
        self.active_remote.is_some()
    }

    #[must_use]
    pub fn remote_sse_connected(&self) -> bool {
        self.active_remote
            .as_ref()
            .is_some_and(|active| active.sse_connected)
    }

    #[must_use]
    pub fn remote_offline_pending_tabs(&self) -> usize {
        self.active_remote
            .as_ref()
            .map_or(0, |active| active.offline_pending_tabs)
    }

    #[must_use]
    pub fn active_collab_handle(&self, path: &VaultPath) -> Option<&dyn CollabDocHandle> {
        self.active_remote
            .as_ref()
            .and_then(|active| active.collab_handles.get(path))
            .map(Box::as_ref)
    }

    pub fn active_collab_handle_mut(
        &mut self,
        path: &VaultPath,
    ) -> Option<&mut (dyn CollabDocHandle + 'static)> {
        self.active_remote
            .as_mut()
            .and_then(|active| active.collab_handles.get_mut(path))
            .map(|boxed| &mut **boxed)
    }

    #[must_use]
    pub fn active_collab_editors(&self, path: &VaultPath) -> usize {
        let Some(active) = &self.active_remote else {
            return 0;
        };
        let from_handle = active.collab_handles.get(path).map_or(0, |h| {
            let remote = h.remote_cursors().len();
            let local = usize::from(h.mode() == CollabMode::Write);
            remote + local
        });
        let from_presence = active.vault_presence.get(path).map_or(0, Vec::len);
        from_handle.max(from_presence)
    }

    #[must_use]
    pub fn pending_wal_updates(&self) -> usize {
        let Some(active) = &self.active_remote else {
            return 0;
        };
        active
            .collab_handles
            .values()
            .map(|handle| match handle.sync_state() {
                CollabSyncState::Offline { pending_updates } => pending_updates as usize,
                _ => 0,
            })
            .sum()
    }

    #[must_use]
    pub fn can_admin(&self) -> bool {
        let Some(active) = &self.active_remote else {
            return false;
        };
        if active.identity.capabilities.auth_mode == AuthMode::None {
            return false;
        }
        if let Some(entry) = self.server_entries.get(&active.server_id)
            && let Some(principal) = &entry.principal
        {
            return principal.role.is_admin()
                && (principal.scopes.is_empty()
                    || principal.scopes.contains(&OAuthScope::AdminUsers)
                    || principal.scopes.contains(&OAuthScope::AdminServer));
        }
        active.identity.capabilities.can_admin
    }

    #[must_use]
    pub fn auth_mode(&self) -> AuthMode {
        self.active_remote
            .as_ref()
            .map_or(AuthMode::None, |active| {
                active.identity.capabilities.auth_mode
            })
    }

    #[must_use]
    pub fn has_realtime_collab(&self) -> bool {
        let Some(active) = &self.active_remote else {
            return false;
        };
        active.identity.capabilities.realtime_collab
            && active
                .collab_settings
                .as_ref()
                .is_none_or(|settings| settings.enabled)
    }

    #[must_use]
    pub fn active_server_entry(&self) -> Option<&ServerEntryState> {
        self.active_remote
            .as_ref()
            .and_then(|active| self.server_entries.get(&active.server_id))
    }

    #[must_use]
    pub fn server_entry(&self, server_id: &ServerId) -> Option<&ServerEntryState> {
        self.server_entries.get(server_id)
    }

    #[must_use]
    pub fn has_scope(&self, server_id: &ServerId, scope: OAuthScope) -> bool {
        let Some(entry) = self.server_entries.get(server_id) else {
            return false;
        };
        if entry.profile.auth_mode == Some(AuthMode::None) {
            return true;
        }
        entry
            .principal
            .as_ref()
            .is_some_and(|p| p.scopes.is_empty() || p.scopes.contains(&scope))
    }

    #[must_use]
    pub fn can_admin_server(&self, server_id: &ServerId) -> bool {
        let Some(entry) = self.server_entries.get(server_id) else {
            return false;
        };
        if entry.profile.auth_mode == Some(AuthMode::None) {
            return false;
        }
        entry.principal.as_ref().is_some_and(|p| {
            p.role.is_admin()
                && (p.scopes.is_empty()
                    || p.scopes.contains(&OAuthScope::AdminUsers)
                    || p.scopes.contains(&OAuthScope::AdminServer))
        })
    }

    #[must_use]
    pub fn server_supports_realtime_collab(&self, server_id: &ServerId) -> bool {
        self.server_entries
            .get(server_id)
            .and_then(|e| e.capabilities.as_ref())
            .is_some_and(|caps| caps.features.realtime_collab)
            || self.active_remote.as_ref().is_some_and(|a| {
                &a.server_id == server_id && a.identity.capabilities.realtime_collab
            })
    }

    #[must_use]
    pub fn has_active_oauth_flow(&self, server_id: &ServerId) -> bool {
        self.oauth_flows.contains_key(server_id)
    }

    pub fn dismiss_permission_banner(&mut self) {
        if let Some(active) = self.active_remote.as_mut() {
            active.permission_banner = None;
        }
    }

    pub fn dismiss_connection_banner(&mut self) {
        if let Some(active) = self.active_remote.as_mut() {
            active.connection_banner = None;
        }
    }

    pub fn set_offline_pending_tabs(&mut self, count: usize) {
        if let Some(active) = self.active_remote.as_mut() {
            active.offline_pending_tabs = count;
            if count > 0 && !active.sse_connected {
                active.connection_banner = Some(ConnectionBannerState {
                    message: format!(
                        "Offline — {count} pending edit(s); edits sync automatically on reconnect."
                    ),
                    auth_required: false,
                    pending_edits: count,
                });
            } else if count == 0
                && active.sse_connected
                && active
                    .connection_banner
                    .as_ref()
                    .is_some_and(|b| !b.auth_required)
            {
                active.connection_banner = None;
            }
        }
    }

    /// Drains all pending [`CollabEvent`]s across every open collaborative
    /// document handle without blocking, updating workspace banners as needed.
    pub fn poll_collab_events(&mut self) -> Vec<(VaultPath, CollabEvent)> {
        let Some(active) = self.active_remote.as_mut() else {
            return Vec::new();
        };
        let mut drained = Vec::new();
        let mut any_offline_pending = 0usize;
        let mut downgraded_mode = false;
        let mut closed_reason: Option<CollabCloseReason> = None;

        for (path, handle) in &active.collab_handles {
            while let Some(event) = handle.try_recv_event() {
                match &event {
                    CollabEvent::SyncStateChanged(CollabSyncState::Offline { pending_updates }) => {
                        any_offline_pending += *pending_updates as usize;
                    }
                    CollabEvent::PermissionChanged {
                        mode: CollabMode::Read,
                    } => {
                        downgraded_mode = true;
                    }
                    CollabEvent::Closed { reason, .. } => {
                        closed_reason = Some(*reason);
                    }
                    _ => {}
                }
                drained.push((path.clone(), event));
            }
        }

        if any_offline_pending > 0 {
            active.connection_banner = Some(ConnectionBannerState {
                message: format!(
                    "Offline — {any_offline_pending} pending edits; edits merge automatically on reconnect."
                ),
                auth_required: false,
                pending_edits: any_offline_pending,
            });
        }
        if downgraded_mode {
            let pending = active
                .collab_handles
                .values()
                .any(|h| matches!(h.sync_state(), CollabSyncState::Offline { pending_updates } if pending_updates > 0));
            active.permission_banner = Some(PermissionBannerState {
                message: format!(
                    "Your access to {} changed to read-only.",
                    active.identity.name
                ),
                revoked_reason: None,
                requires_signin: false,
                has_unacked_draft: pending,
            });
        } else if let Some(reason) = closed_reason
            && reason == CollabCloseReason::AdminDisconnected
        {
            active.permission_banner = Some(PermissionBannerState {
                message: "Your collaborative session was disconnected by a server administrator."
                    .into(),
                revoked_reason: Some(PermissionRevokedReason::AdminDisconnected),
                requires_signin: false,
                has_unacked_draft: false,
            });
        }
        drained
    }

    /// Non-blocking drain of the next completed [`BridgeEvent`], applying
    /// authoritative state updates to `server_entries` and `active_remote` first.
    pub fn try_recv(&mut self) -> Option<BridgeEvent> {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                BridgeMessage::InstallRemoteVault {
                    req_id,
                    generation,
                    server_id,
                    vault_id,
                    identity,
                    backend,
                    collab_settings,
                    initial_locks,
                    initial_presence,
                    cancel,
                } => {
                    if generation != self.vault_generation {
                        cancel.cancel();
                        continue;
                    }
                    if let Some(mut prev) = self.active_remote.take() {
                        prev.close_all();
                    }
                    let id_clone = identity.clone();
                    self.active_remote = Some(ActiveRemoteVault {
                        server_id: server_id.clone(),
                        vault_id: vault_id.clone(),
                        identity,
                        backend,
                        snapshot: None,
                        sse_connected: false,
                        offline_pending_tabs: 0,
                        collab_settings,
                        collab_handles: BTreeMap::new(),
                        active_locks: initial_locks,
                        vault_presence: initial_presence,
                        permission_banner: None,
                        connection_banner: None,
                        cancel,
                    });
                    return Some(BridgeEvent::RemoteVaultOpened {
                        req_id,
                        server_id,
                        vault_id,
                        result: Ok(id_clone),
                    });
                }
                BridgeMessage::InstallCollabHandle {
                    req_id,
                    generation,
                    path,
                    handle,
                } => {
                    if generation != self.vault_generation {
                        handle.close();
                        continue;
                    }
                    let mode = handle.mode();
                    if let Some(active) = self.active_remote.as_mut() {
                        if let Some(prev) = active.collab_handles.insert(path.clone(), handle) {
                            prev.close();
                        }
                        return Some(BridgeEvent::CollabDocOpened {
                            req_id,
                            path,
                            result: Ok(mode),
                        });
                    }
                    handle.close();
                }
                BridgeMessage::Public { generation, event } => {
                    if let Some(event_gen) = generation
                        && event_gen != self.vault_generation
                    {
                        continue;
                    }
                    let event = *event;
                    self.apply_event_state(&event);
                    return Some(event);
                }
            }
        }
        None
    }

    fn apply_event_state(&mut self, event: &BridgeEvent) {
        match event {
            BridgeEvent::RegistryLoaded {
                result: Ok(profiles),
                ..
            } => {
                let mut next = BTreeMap::new();
                for profile in profiles {
                    let entry = self
                        .server_entries
                        .get(&profile.id)
                        .cloned()
                        .map(|mut existing| {
                            existing.profile = profile.clone();
                            existing
                        })
                        .unwrap_or_else(|| ServerEntryState::new(profile.clone()));
                    next.insert(profile.id.clone(), entry);
                }
                self.server_entries = next;
            }
            BridgeEvent::ServerSaved {
                result: Ok(profile),
                ..
            } => {
                let entry = self
                    .server_entries
                    .entry(profile.id.clone())
                    .or_insert_with(|| ServerEntryState::new(profile.clone()));
                entry.profile = profile.clone();
                self.clients.remove(&profile.id);
            }
            BridgeEvent::ServerRemoved {
                server_id,
                result: Ok(_),
                ..
            } => {
                self.server_entries.remove(server_id);
                self.clients.remove(server_id);
                if let Some(flow) = self.oauth_flows.remove(server_id) {
                    flow.cancel();
                }
            }
            BridgeEvent::ServerRefreshed {
                server_id, result, ..
            } => {
                if let Some(entry) = self.server_entries.get_mut(server_id) {
                    match result {
                        Ok(payload) => {
                            entry.profile.auth_mode = Some(payload.capabilities.auth_mode);
                            entry.capabilities = Some(payload.capabilities.clone());
                            entry.principal = payload.principal.clone();
                            entry.vaults = payload.vaults.clone();
                            entry.vault_editors = payload.vault_editors.clone();
                            entry.status = ServerStatus::Connected;
                            entry.last_error = None;
                        }
                        Err(err) => {
                            entry.last_error = Some(err.message.clone());
                            if err.is_unauthorized {
                                entry.status = ServerStatus::AuthRequired;
                            } else {
                                entry.status = ServerStatus::Offline(err.message.clone());
                            }
                        }
                    }
                }
            }
            BridgeEvent::ServerPinged {
                server_id, result, ..
            } => {
                if let Some(entry) = self.server_entries.get_mut(server_id) {
                    match result {
                        Ok((_, rtt_ms)) => {
                            entry.health_rtt_ms = Some(*rtt_ms);
                        }
                        Err(err) => {
                            entry.last_error = Some(err.message.clone());
                        }
                    }
                }
            }
            BridgeEvent::AuthSignedIn {
                server_id, result, ..
            } => {
                self.oauth_flows.remove(server_id);
                if let Some(entry) = self.server_entries.get_mut(server_id) {
                    match result {
                        Ok(payload) => {
                            entry.profile.auth_mode = Some(payload.capabilities.auth_mode);
                            entry.capabilities = Some(payload.capabilities.clone());
                            entry.principal = payload.principal.clone();
                            entry.vaults = payload.vaults.clone();
                            entry.status = ServerStatus::Connected;
                            entry.last_error = None;
                        }
                        Err(err) => {
                            entry.last_error = Some(err.message.clone());
                            entry.status = if err.is_unauthorized {
                                ServerStatus::AuthRequired
                            } else {
                                ServerStatus::Offline(err.message.clone())
                            };
                        }
                    }
                }
                if let Some(active) = self.active_remote.as_mut()
                    && &active.server_id == server_id
                    && result.is_ok()
                {
                    active.connection_banner = None;
                }
            }
            BridgeEvent::AuthSignedOut {
                server_id,
                result: Ok(()),
                ..
            } => {
                self.clients.remove(server_id);
                if let Some(flow) = self.oauth_flows.remove(server_id) {
                    flow.cancel();
                }
                if let Some(entry) = self.server_entries.get_mut(server_id) {
                    entry.status = ServerStatus::SignedOut;
                    entry.principal = None;
                    entry.vaults.clear();
                    entry.vault_editors.clear();
                    entry.last_error = None;
                }
                if self
                    .active_remote
                    .as_ref()
                    .is_some_and(|a| &a.server_id == server_id)
                {
                    self.vault_generation = self.vault_generation.wrapping_add(1);
                    if let Some(mut active) = self.active_remote.take() {
                        active.close_all();
                    }
                }
            }
            BridgeEvent::RemoteVaultCreated {
                server_id,
                result: Ok(detail),
                ..
            } => {
                if let Some(entry) = self.server_entries.get_mut(server_id) {
                    entry.vaults.retain(|v| v.id != detail.summary.id);
                    entry.vaults.push(detail.summary.clone());
                }
            }
            BridgeEvent::RemoteVaultUpdated {
                server_id,
                result: Ok(detail),
                ..
            } => {
                if let Some(entry) = self.server_entries.get_mut(server_id)
                    && let Some(slot) = entry.vaults.iter_mut().find(|v| v.id == detail.summary.id)
                {
                    *slot = detail.summary.clone();
                }
            }
            BridgeEvent::RemoteVaultDeleted {
                server_id,
                vault_id,
                result: Ok(()),
                ..
            } => {
                if let Some(entry) = self.server_entries.get_mut(server_id) {
                    entry.vaults.retain(|v| &v.id != vault_id);
                    entry.vault_editors.remove(vault_id);
                }
            }
            BridgeEvent::VaultSettingsLoaded {
                server_id,
                vault_id,
                result: Ok(settings),
                ..
            }
            | BridgeEvent::VaultSettingsUpdated {
                server_id,
                vault_id,
                result: Ok(settings),
                ..
            } => {
                if let Some(active) = self.active_remote.as_mut()
                    && &active.server_id == server_id
                    && &active.vault_id == vault_id
                {
                    active.collab_settings = Some(settings.collab.clone());
                }
            }
            BridgeEvent::RemoteVaultSyncUpdate {
                vault_id,
                update: Ok(update),
            } => {
                if let Some(active) = self.active_remote.as_mut()
                    && &active.vault_id == vault_id
                {
                    match update {
                        SyncUpdate::Phase1(snap) | SyncUpdate::Complete(snap) => {
                            active.snapshot = Some(Arc::clone(snap));
                        }
                        SyncUpdate::Progress { .. } => {}
                    }
                }
            }
            BridgeEvent::RemoteVaultSseState {
                vault_id,
                connected,
                error,
            } => {
                if let Some(active) = self.active_remote.as_mut()
                    && &active.vault_id == vault_id
                {
                    active.sse_connected = *connected;
                    if *connected {
                        if active.offline_pending_tabs == 0 {
                            active.connection_banner = None;
                        }
                        if let Some(entry) = self.server_entries.get_mut(&active.server_id) {
                            entry.status = ServerStatus::Connected;
                        }
                    } else {
                        let msg = error.clone().unwrap_or_else(|| {
                            format!("Reconnecting to {}…", active.identity.name)
                        });
                        active.connection_banner = Some(ConnectionBannerState {
                            message: msg,
                            auth_required: false,
                            pending_edits: active.offline_pending_tabs,
                        });
                        if let Some(entry) = self.server_entries.get_mut(&active.server_id) {
                            entry.status = ServerStatus::Reconnecting;
                        }
                    }
                }
            }
            BridgeEvent::RemoteVaultEvent { vault_id, envelope } => {
                let active_server = self
                    .active_remote
                    .as_ref()
                    .filter(|a| &a.vault_id == vault_id)
                    .map(|a| a.server_id.clone());
                if let Some(active) = self.active_remote.as_mut()
                    && &active.vault_id == vault_id
                {
                    active.sse_connected = true;
                    match &envelope.event {
                        ServerEvent::LockChanged { path, action, lock } => match action {
                            LockChangeAction::Acquired | LockChangeAction::Renewed => {
                                if let Some(lock) = lock {
                                    active.active_locks.insert(path.clone(), lock.clone());
                                }
                            }
                            LockChangeAction::Released
                            | LockChangeAction::ForceReleased
                            | LockChangeAction::Expired => {
                                active.active_locks.remove(path);
                            }
                        },
                        ServerEvent::CollabPresenceChanged { path, participants } => {
                            if participants.is_empty() {
                                active.vault_presence.remove(path);
                            } else {
                                active
                                    .vault_presence
                                    .insert(path.clone(), participants.clone());
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(server_id) = active_server
                    && let Some(entry) = self.server_entries.get_mut(&server_id)
                {
                    match &envelope.event {
                        ServerEvent::CollabSessionStarted {
                            active_editors_count,
                            ..
                        }
                        | ServerEvent::CollabSessionEnded {
                            active_editors_count,
                            ..
                        } => {
                            if *active_editors_count == 0 {
                                entry.vault_editors.remove(vault_id);
                            } else {
                                entry
                                    .vault_editors
                                    .insert(vault_id.clone(), *active_editors_count);
                            }
                        }
                        _ => {}
                    }
                }
            }
            BridgeEvent::LockAcquired {
                path,
                result: Ok(lock),
                ..
            } => {
                if let Some(active) = self.active_remote.as_mut() {
                    active.active_locks.insert(path.clone(), lock.clone());
                }
            }
            BridgeEvent::LockReleased {
                path,
                result: Ok(()),
                ..
            } => {
                if let Some(active) = self.active_remote.as_mut() {
                    active.active_locks.remove(path);
                }
            }
            BridgeEvent::MyProfileUpdated {
                server_id,
                result: Ok(profile),
                ..
            } => {
                if let Some(entry) = self.server_entries.get_mut(server_id)
                    && let Some(principal) = entry.principal.as_mut()
                {
                    principal.display_name.clone_from(&profile.display_name);
                    principal.email.clone_from(&profile.email);
                }
            }
            _ => {}
        }
    }

    /// Dispatches a non-blocking [`BridgeCommand`] and returns its monotonic `req_id`.
    pub fn send(&mut self, cmd: BridgeCommand) -> u64 {
        let req_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        match cmd {
            // Pure local registry commands: ZERO Tokio runtime initialization!
            BridgeCommand::LoadRegistry => {
                let res = self
                    .registry
                    .list_servers()
                    .map_err(|e| BridgeError::from_client(&e));
                self.emit_public(
                    None,
                    BridgeEvent::RegistryLoaded {
                        req_id,
                        result: res,
                    },
                );
            }
            BridgeCommand::AddOrUpdateServer { profile } => {
                let res = self
                    .registry
                    .upsert_server(profile)
                    .map_err(|e| BridgeError::from_client(&e));
                self.emit_public(
                    None,
                    BridgeEvent::ServerSaved {
                        req_id,
                        result: res,
                    },
                );
            }
            BridgeCommand::RemoveServer { server_id } => {
                let _ = self.credentials.delete(&server_id);
                let res = self
                    .registry
                    .remove_server(&server_id)
                    .map_err(|e| BridgeError::from_client(&e));
                self.emit_public(
                    None,
                    BridgeEvent::ServerRemoved {
                        req_id,
                        server_id,
                        result: res,
                    },
                );
            }
            BridgeCommand::CancelOAuthLogin { server_id } => {
                if let Some(flow) = self.oauth_flows.remove(&server_id) {
                    flow.cancel();
                }
                self.emit_public(None, BridgeEvent::OAuthCancelled { req_id, server_id });
            }
            BridgeCommand::CloseRemoteVault => {
                self.vault_generation = self.vault_generation.wrapping_add(1);
                if let Some(mut active) = self.active_remote.take() {
                    active.close_all();
                }
                self.emit_public(None, BridgeEvent::RemoteVaultClosed { req_id });
            }
            BridgeCommand::CloseCollabDoc { path } => {
                if let Some(active) = self.active_remote.as_mut()
                    && let Some(handle) = active.collab_handles.remove(&path)
                {
                    handle.close();
                }
                self.emit_public(
                    Some(self.vault_generation),
                    BridgeEvent::CollabDocClosed { req_id, path },
                );
            }

            // Network / remote commands: lazily initialize Tokio runtime on first use.
            BridgeCommand::ProbeServer {
                url,
                allow_insecure_http,
            } => {
                let creds = Arc::clone(&self.credentials);
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = probe_server_task(&url, allow_insecure_http, creds).await;
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::ServerProbed {
                            req_id,
                            url,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::RefreshServer { server_id } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::ServerRefreshed {
                                req_id,
                                server_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = refresh_server_task(client).await;
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::ServerRefreshed {
                            req_id,
                            server_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::PingServer { server_id } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::ServerPinged {
                                req_id,
                                server_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let started = Instant::now();
                    let result = client
                        .health()
                        .await
                        .map(|h| (h, started.elapsed().as_millis() as u64))
                        .map_err(|e| BridgeError::from_client(&e));
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::ServerPinged {
                            req_id,
                            server_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::StartOAuthLogin { server_id } => {
                if let Some(prev) = self.oauth_flows.remove(&server_id) {
                    prev.cancel();
                }
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::AuthSignedIn {
                                req_id,
                                server_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = client;
                    self.emit_public(
                        None,
                        BridgeEvent::AuthSignedIn {
                            req_id,
                            server_id,
                            result: Err(BridgeError::message(
                                "Interactive OAuth loopback sign-in requires the desktop or mobile app. Sign in with a Personal Access Token (PAT) in the browser.",
                            )),
                        },
                    );
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let flow = OAuthLoopbackFlow::new(server_id.clone());
                    self.oauth_flows.insert(server_id.clone(), flow.clone());
                    let creds = Arc::clone(&self.credentials);
                    let tx = self.tx.clone();
                    let ctx = Arc::clone(&self.repaint_ctx);
                    self.spawn_remote(async move {
                        oauth_loopback_task(req_id, server_id, client, creds, flow, tx, ctx).await;
                    });
                }
            }
            BridgeCommand::SignInWithPat { server_id, pat } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::AuthSignedIn {
                                req_id,
                                server_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let creds = Arc::clone(&self.credentials);
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = sign_in_pat_task(&server_id, pat, client, creds).await;
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::AuthSignedIn {
                            req_id,
                            server_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::SignOut { server_id } => {
                let client = self.clients.get(&server_id).cloned();
                let creds = Arc::clone(&self.credentials);
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = sign_out_task(&server_id, client, creds).await;
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::AuthSignedOut {
                            req_id,
                            server_id,
                            result,
                        },
                    );
                });
            }

            // --- Remote vault CRUD & lifecycle ---
            BridgeCommand::CreateRemoteVault { server_id, request } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::RemoteVaultCreated {
                                req_id,
                                server_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = client
                        .create_vault(request)
                        .await
                        .map_err(|e| BridgeError::from_client(&e));
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::RemoteVaultCreated {
                            req_id,
                            server_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::UpdateRemoteVault {
                server_id,
                vault_id,
                request,
                expected_etag,
            } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::RemoteVaultUpdated {
                                req_id,
                                server_id,
                                vault_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = client
                        .update_vault(&vault_id, request, expected_etag.as_deref())
                        .await
                        .map_err(|e| BridgeError::from_client(&e));
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::RemoteVaultUpdated {
                            req_id,
                            server_id,
                            vault_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::DeleteRemoteVault {
                server_id,
                vault_id,
                delete_files,
            } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::RemoteVaultDeleted {
                                req_id,
                                server_id,
                                vault_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = client
                        .delete_vault(&vault_id, delete_files)
                        .await
                        .map_err(|e| BridgeError::from_client(&e));
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::RemoteVaultDeleted {
                            req_id,
                            server_id,
                            vault_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::LoadVaultSettings {
                server_id,
                vault_id,
            } => {
                let active_backend = self
                    .active_remote
                    .as_ref()
                    .filter(|a| a.server_id == server_id && a.vault_id == vault_id)
                    .map(|a| Arc::clone(&a.backend));
                let client = if active_backend.is_none() {
                    match self.ensure_client(&server_id) {
                        Ok(c) => Some(c),
                        Err(err) => {
                            self.emit_public(
                                None,
                                BridgeEvent::VaultSettingsLoaded {
                                    req_id,
                                    server_id,
                                    vault_id,
                                    result: Err(err),
                                },
                            );
                            return req_id;
                        }
                    }
                } else {
                    None
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = async {
                        if let Some(backend) = active_backend {
                            backend.vault_settings().await
                        } else {
                            let c = client.expect("client checked");
                            let backend = c.open_vault(&vault_id).await?;
                            backend.vault_settings().await
                        }
                    }
                    .await
                    .map(Box::new)
                    .map_err(|e| BridgeError::from_client(&e));
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::VaultSettingsLoaded {
                            req_id,
                            server_id,
                            vault_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::UpdateVaultSettings {
                server_id,
                vault_id,
                patch,
            } => {
                let active_backend = self
                    .active_remote
                    .as_ref()
                    .filter(|a| a.server_id == server_id && a.vault_id == vault_id)
                    .map(|a| Arc::clone(&a.backend));
                let client = if active_backend.is_none() {
                    match self.ensure_client(&server_id) {
                        Ok(c) => Some(c),
                        Err(err) => {
                            self.emit_public(
                                None,
                                BridgeEvent::VaultSettingsUpdated {
                                    req_id,
                                    server_id,
                                    vault_id,
                                    result: Err(err),
                                },
                            );
                            return req_id;
                        }
                    }
                } else {
                    None
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = async {
                        if let Some(backend) = active_backend {
                            backend.update_vault_settings(*patch).await
                        } else {
                            let c = client.expect("client checked");
                            let backend = c.open_vault(&vault_id).await?;
                            backend.update_vault_settings(*patch).await
                        }
                    }
                    .await
                    .map(Box::new)
                    .map_err(|e| BridgeError::from_client(&e));
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::VaultSettingsUpdated {
                            req_id,
                            server_id,
                            vault_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::OpenRemoteVault {
                server_id,
                vault_id,
            } => {
                self.vault_generation = self.vault_generation.wrapping_add(1);
                let generation = self.vault_generation;
                if let Some(mut prev) = self.active_remote.take() {
                    prev.close_all();
                }
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            Some(generation),
                            BridgeEvent::RemoteVaultOpened {
                                req_id,
                                server_id,
                                vault_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    open_remote_vault_task(
                        req_id, generation, server_id, vault_id, client, tx, ctx,
                    )
                    .await;
                });
            }
            BridgeCommand::ReadRemoteNote { path } => {
                let Some((generation, backend)) = self.active_backend() else {
                    self.emit_public(
                        None,
                        BridgeEvent::RemoteNoteRead {
                            req_id,
                            path,
                            result: Err(BridgeError::message("No active remote vault.")),
                        },
                    );
                    return req_id;
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = backend
                        .read_note(&path)
                        .await
                        .map(Box::new)
                        .map_err(|e| BridgeError::from_client(&e));
                    send_public(
                        &tx,
                        &ctx,
                        Some(generation),
                        BridgeEvent::RemoteNoteRead {
                            req_id,
                            path,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::SaveRemoteNote {
                path,
                text,
                expected_revision,
                mutation_id,
            } => {
                let Some((generation, backend)) = self.active_backend() else {
                    self.emit_public(
                        None,
                        BridgeEvent::RemoteNoteSaved {
                            req_id,
                            path,
                            result: Err(BridgeError::message("No active remote vault.")),
                        },
                    );
                    return req_id;
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let req = SaveNoteRequest {
                        path: Some(path.clone()),
                        content: text,
                        expected_revision,
                        on_conflict: ConflictResolution::Fail,
                        mutation_id,
                        lock_id: None,
                    };
                    let result = backend
                        .save_note(req)
                        .await
                        .map_err(|e| BridgeError::from_client(&e));
                    send_public(
                        &tx,
                        &ctx,
                        Some(generation),
                        BridgeEvent::RemoteNoteSaved {
                            req_id,
                            path,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::CreateRemoteNote { request } => {
                let Some((generation, backend)) = self.active_backend() else {
                    self.emit_public(
                        None,
                        BridgeEvent::RemoteNoteCreated {
                            req_id,
                            result: Err(BridgeError::message("No active remote vault.")),
                        },
                    );
                    return req_id;
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = backend
                        .create_note(request)
                        .await
                        .map(Box::new)
                        .map_err(|e| BridgeError::from_client(&e));
                    send_public(
                        &tx,
                        &ctx,
                        Some(generation),
                        BridgeEvent::RemoteNoteCreated { req_id, result },
                    );
                });
            }
            BridgeCommand::DeleteRemoteEntries { paths } => {
                let Some((generation, backend)) = self.active_backend() else {
                    self.emit_public(
                        None,
                        BridgeEvent::RemoteEntriesDeleted {
                            req_id,
                            paths,
                            result: Err(BridgeError::message("No active remote vault.")),
                        },
                    );
                    return req_id;
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = backend
                        .trash_entries(&paths)
                        .await
                        .map_err(|e| BridgeError::from_client(&e));
                    send_public(
                        &tx,
                        &ctx,
                        Some(generation),
                        BridgeEvent::RemoteEntriesDeleted {
                            req_id,
                            paths,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::OpenCollabDoc { path, write } => {
                let Some((generation, backend)) = self.active_backend() else {
                    self.emit_public(
                        None,
                        BridgeEvent::CollabDocOpened {
                            req_id,
                            path,
                            result: Err(BridgeError::message("No active remote vault.")),
                        },
                    );
                    return req_id;
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let mode = if write {
                        CollabMode::Write
                    } else {
                        CollabMode::Read
                    };
                    let Some(collab) = backend.collab() else {
                        send_public(
                            &tx,
                            &ctx,
                            Some(generation),
                            BridgeEvent::CollabDocOpened {
                                req_id,
                                path,
                                result: Err(BridgeError::message(
                                    "Collaborative editing is unavailable on this vault.",
                                )),
                            },
                        );
                        return;
                    };
                    match collab.open_doc(&path, mode).await {
                        Ok(handle) => {
                            let _ = tx.try_send(BridgeMessage::InstallCollabHandle {
                                req_id,
                                generation,
                                path,
                                handle,
                            });
                            wake_ctx(&ctx);
                        }
                        Err(err) => {
                            send_public(
                                &tx,
                                &ctx,
                                Some(generation),
                                BridgeEvent::CollabDocOpened {
                                    req_id,
                                    path,
                                    result: Err(BridgeError::from_client(&err)),
                                },
                            );
                        }
                    }
                });
            }
            BridgeCommand::FlushCollabDoc {
                path,
                capture_recovery,
            } => {
                let Some((generation, backend)) = self.active_backend() else {
                    self.emit_public(
                        None,
                        BridgeEvent::CollabDocFlushed {
                            req_id,
                            path,
                            result: Err(BridgeError::message("No active remote vault.")),
                        },
                    );
                    return req_id;
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match backend.collab() {
                        Some(collab) => collab
                            .flush_note(&path, capture_recovery)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message(
                            "Collaborative editing is unavailable on this vault.",
                        )),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        Some(generation),
                        BridgeEvent::CollabDocFlushed {
                            req_id,
                            path,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::AcquireLock { path, reason } => {
                let Some((generation, backend)) = self.active_backend() else {
                    self.emit_public(
                        None,
                        BridgeEvent::LockAcquired {
                            req_id,
                            path,
                            result: Err(BridgeError::message("No active remote vault.")),
                        },
                    );
                    return req_id;
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match backend.collab() {
                        Some(collab) => collab
                            .acquire_lock(
                                &path,
                                AcquireLockRequest {
                                    ttl_seconds: None,
                                    reason,
                                    lock_id: None,
                                    force: false,
                                },
                            )
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message(
                            "Advisory locks are unavailable on this vault.",
                        )),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        Some(generation),
                        BridgeEvent::LockAcquired {
                            req_id,
                            path,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::ReleaseLock {
                path,
                lock_id,
                force,
            } => {
                let Some((generation, backend)) = self.active_backend() else {
                    self.emit_public(
                        None,
                        BridgeEvent::LockReleased {
                            req_id,
                            path,
                            result: Err(BridgeError::message("No active remote vault.")),
                        },
                    );
                    return req_id;
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match backend.collab() {
                        Some(collab) => collab
                            .release_lock(&path, lock_id.as_deref(), force)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message(
                            "Advisory locks are unavailable on this vault.",
                        )),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        Some(generation),
                        BridgeEvent::LockReleased {
                            req_id,
                            path,
                            result,
                        },
                    );
                });
            }

            // --- Account (`/v1/me/*`) ---
            BridgeCommand::LoadAccountOverview { server_id } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::AccountOverviewLoaded {
                                req_id,
                                server_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = async {
                        let account = client.account().ok_or_else(|| {
                            BridgeError::message("Authentication is disabled on this server.")
                        })?;
                        let profile = account
                            .get_me()
                            .await
                            .map_err(|e| BridgeError::from_client(&e))?;
                        let sessions = account.list_sessions().await.unwrap_or_default();
                        let tokens = account.list_tokens().await.unwrap_or_default();
                        let consents = account.list_oauth_consents().await.unwrap_or_default();
                        Ok(AccountOverview {
                            profile,
                            sessions,
                            tokens,
                            consents,
                        })
                    }
                    .await;
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::AccountOverviewLoaded {
                            req_id,
                            server_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::UpdateMyProfile { server_id, patch } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::MyProfileUpdated {
                                req_id,
                                server_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match client.account() {
                        Some(account) => account
                            .update_me(patch)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message(
                            "Authentication is disabled on this server.",
                        )),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::MyProfileUpdated {
                            req_id,
                            server_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::ChangeMyPassword { server_id, request } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::MyPasswordChanged {
                                req_id,
                                server_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match client.account() {
                        Some(account) => account
                            .change_password(request)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message(
                            "Authentication is disabled on this server.",
                        )),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::MyPasswordChanged {
                            req_id,
                            server_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::RevokeMySession {
                server_id,
                session_id,
            } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::MySessionRevoked {
                                req_id,
                                server_id,
                                session_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match client.account() {
                        Some(account) => account
                            .revoke_session(&session_id)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message(
                            "Authentication is disabled on this server.",
                        )),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::MySessionRevoked {
                            req_id,
                            server_id,
                            session_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::RevokeOtherSessions {
                server_id,
                session_ids,
            } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::OtherSessionsRevoked {
                                req_id,
                                server_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = async {
                        let account = client.account().ok_or_else(|| {
                            BridgeError::message("Authentication is disabled on this server.")
                        })?;
                        let mut revoked = 0usize;
                        for sid in &session_ids {
                            account
                                .revoke_session(sid)
                                .await
                                .map_err(|e| BridgeError::from_client(&e))?;
                            revoked += 1;
                        }
                        Ok(revoked)
                    }
                    .await;
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::OtherSessionsRevoked {
                            req_id,
                            server_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::CreateMyToken { server_id, request } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::MyTokenCreated {
                                req_id,
                                server_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match client.account() {
                        Some(account) => account
                            .create_token(request)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message(
                            "Authentication is disabled on this server.",
                        )),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::MyTokenCreated {
                            req_id,
                            server_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::RevokeMyToken {
                server_id,
                token_id,
            } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::MyTokenRevoked {
                                req_id,
                                server_id,
                                token_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match client.account() {
                        Some(account) => account
                            .revoke_token(&token_id)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message(
                            "Authentication is disabled on this server.",
                        )),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::MyTokenRevoked {
                            req_id,
                            server_id,
                            token_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::RevokeMyConsent {
                server_id,
                client_id,
            } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::MyConsentRevoked {
                                req_id,
                                server_id,
                                client_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match client.account() {
                        Some(account) => account
                            .revoke_oauth_consent(&client_id)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message(
                            "Authentication is disabled on this server.",
                        )),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::MyConsentRevoked {
                            req_id,
                            server_id,
                            client_id,
                            result,
                        },
                    );
                });
            }

            // --- Admin (`/v1/admin/*`) ---
            BridgeCommand::AdminListUsers {
                server_id,
                filter,
                cursor,
                limit,
            } => {
                let append = cursor.is_some();
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::AdminUsersListed {
                                req_id,
                                server_id,
                                append,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match client.admin() {
                        Some(admin) => admin
                            .list_users(filter, cursor.as_deref(), limit)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message("Admin access is unavailable.")),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::AdminUsersListed {
                            req_id,
                            server_id,
                            append,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::AdminCreateUser { server_id, request } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::AdminUserCreated {
                                req_id,
                                server_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match client.admin() {
                        Some(admin) => admin
                            .create_user(request)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message("Admin access is unavailable.")),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::AdminUserCreated {
                            req_id,
                            server_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::AdminGetUser { server_id, user_id } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::AdminUserFetched {
                                req_id,
                                server_id,
                                user_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = async {
                        let admin = client
                            .admin()
                            .ok_or_else(|| BridgeError::message("Admin access is unavailable."))?;
                        let user = admin
                            .get_user(&user_id)
                            .await
                            .map_err(|e| BridgeError::from_client(&e))?;
                        let grants = admin
                            .list_user_vault_grants(&user_id)
                            .await
                            .unwrap_or_default();
                        Ok((user, grants))
                    }
                    .await;
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::AdminUserFetched {
                            req_id,
                            server_id,
                            user_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::AdminUpdateUser {
                server_id,
                user_id,
                patch,
            } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::AdminUserUpdated {
                                req_id,
                                server_id,
                                user_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match client.admin() {
                        Some(admin) => admin
                            .update_user(&user_id, patch)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message("Admin access is unavailable.")),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::AdminUserUpdated {
                            req_id,
                            server_id,
                            user_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::AdminDeleteUser { server_id, user_id } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::AdminUserDeleted {
                                req_id,
                                server_id,
                                user_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match client.admin() {
                        Some(admin) => admin
                            .delete_user(&user_id)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message("Admin access is unavailable.")),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::AdminUserDeleted {
                            req_id,
                            server_id,
                            user_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::AdminResetPassword {
                server_id,
                user_id,
                request,
            } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::AdminPasswordReset {
                                req_id,
                                server_id,
                                user_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match client.admin() {
                        Some(admin) => admin
                            .reset_user_password(&user_id, request)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message("Admin access is unavailable.")),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::AdminPasswordReset {
                            req_id,
                            server_id,
                            user_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::AdminRevokeUserSessions {
                server_id,
                user_id,
                include_oauth_tokens,
            } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::AdminUserSessionsRevoked {
                                req_id,
                                server_id,
                                user_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match client.admin() {
                        Some(admin) => admin
                            .revoke_user_sessions(&user_id, include_oauth_tokens)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message("Admin access is unavailable.")),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::AdminUserSessionsRevoked {
                            req_id,
                            server_id,
                            user_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::AdminSetVaultGrant {
                server_id,
                user_id,
                vault_id,
                permission,
            } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::AdminVaultGrantSet {
                                req_id,
                                server_id,
                                user_id,
                                vault_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match client.admin() {
                        Some(admin) => admin
                            .set_user_vault_grant(&user_id, &vault_id, permission)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message("Admin access is unavailable.")),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::AdminVaultGrantSet {
                            req_id,
                            server_id,
                            user_id,
                            vault_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::AdminDeleteVaultGrant {
                server_id,
                user_id,
                vault_id,
            } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::AdminVaultGrantDeleted {
                                req_id,
                                server_id,
                                user_id,
                                vault_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match client.admin() {
                        Some(admin) => admin
                            .delete_user_vault_grant(&user_id, &vault_id)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message("Admin access is unavailable.")),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::AdminVaultGrantDeleted {
                            req_id,
                            server_id,
                            user_id,
                            vault_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::AdminListInvites {
                server_id,
                status,
                cursor,
                limit,
            } => {
                let append = cursor.is_some();
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::AdminInvitesListed {
                                req_id,
                                server_id,
                                append,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match client.admin() {
                        Some(admin) => admin
                            .list_invites(status, cursor.as_deref(), limit)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message("Admin access is unavailable.")),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::AdminInvitesListed {
                            req_id,
                            server_id,
                            append,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::AdminCreateInvite { server_id, request } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::AdminInviteCreated {
                                req_id,
                                server_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match client.admin() {
                        Some(admin) => admin
                            .create_invite(request)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message("Admin access is unavailable.")),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::AdminInviteCreated {
                            req_id,
                            server_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::AdminRevokeInvite {
                server_id,
                invite_id,
            } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::AdminInviteRevoked {
                                req_id,
                                server_id,
                                invite_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match client.admin() {
                        Some(admin) => admin
                            .revoke_invite(&invite_id)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message("Admin access is unavailable.")),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::AdminInviteRevoked {
                            req_id,
                            server_id,
                            invite_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::AdminListOAuthClients {
                server_id,
                cursor,
                limit,
            } => {
                let append = cursor.is_some();
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::AdminOAuthClientsListed {
                                req_id,
                                server_id,
                                append,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match client.admin() {
                        Some(admin) => admin
                            .list_oauth_clients(cursor.as_deref(), limit)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message("Admin access is unavailable.")),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::AdminOAuthClientsListed {
                            req_id,
                            server_id,
                            append,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::AdminRevokeOAuthClient {
                server_id,
                client_id,
            } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::AdminOAuthClientRevoked {
                                req_id,
                                server_id,
                                client_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match client.admin() {
                        Some(admin) => admin
                            .revoke_oauth_client(&client_id)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message("Admin access is unavailable.")),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::AdminOAuthClientRevoked {
                            req_id,
                            server_id,
                            client_id,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::AdminListAuditLog {
                server_id,
                filter,
                cursor,
                limit,
            } => {
                let append = cursor.is_some();
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::AdminAuditLogListed {
                                req_id,
                                server_id,
                                append,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match client.admin() {
                        Some(admin) => admin
                            .list_audit_log(filter, cursor.as_deref(), limit)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message("Admin access is unavailable.")),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::AdminAuditLogListed {
                            req_id,
                            server_id,
                            append,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::AdminListCollabSessions {
                server_id,
                filter,
                cursor,
                limit,
            } => {
                let append = cursor.is_some();
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::AdminCollabSessionsListed {
                                req_id,
                                server_id,
                                append,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match client.admin() {
                        Some(admin) => admin
                            .list_collab_sessions(filter, cursor.as_deref(), limit)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message("Admin access is unavailable.")),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::AdminCollabSessionsListed {
                            req_id,
                            server_id,
                            append,
                            result,
                        },
                    );
                });
            }
            BridgeCommand::AdminDisconnectCollabSession {
                server_id,
                session_id,
            } => {
                let client = match self.ensure_client(&server_id) {
                    Ok(c) => c,
                    Err(err) => {
                        self.emit_public(
                            None,
                            BridgeEvent::AdminCollabSessionDisconnected {
                                req_id,
                                server_id,
                                session_id,
                                result: Err(err),
                            },
                        );
                        return req_id;
                    }
                };
                let tx = self.tx.clone();
                let ctx = Arc::clone(&self.repaint_ctx);
                self.spawn_remote(async move {
                    let result = match client.admin() {
                        Some(admin) => admin
                            .disconnect_collab_session(&session_id)
                            .await
                            .map_err(|e| BridgeError::from_client(&e)),
                        None => Err(BridgeError::message("Admin access is unavailable.")),
                    };
                    send_public(
                        &tx,
                        &ctx,
                        None,
                        BridgeEvent::AdminCollabSessionDisconnected {
                            req_id,
                            server_id,
                            session_id,
                            result,
                        },
                    );
                });
            }
        }
        req_id
    }

    fn active_backend(&self) -> Option<(u64, Arc<dyn VaultBackend>)> {
        self.active_remote
            .as_ref()
            .map(|active| (self.vault_generation, Arc::clone(&active.backend)))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn ensure_runtime(&self) -> &tokio::runtime::Runtime {
        self.runtime.get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .thread_name("rustidian-bridge")
                .build()
                .expect("failed to build rustidian client bridge Tokio runtime")
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn spawn_remote<F>(&self, fut: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        self.ensure_runtime().spawn(fut);
    }

    #[cfg(target_arch = "wasm32")]
    fn spawn_remote<F>(&self, fut: F)
    where
        F: std::future::Future<Output = ()> + 'static,
    {
        wasm_bindgen_futures::spawn_local(fut);
    }

    fn ensure_client(&mut self, server_id: &ServerId) -> Result<Arc<RemoteClient>, BridgeError> {
        if let Some(existing) = self.clients.get(server_id) {
            return Ok(Arc::clone(existing));
        }
        let profile = self
            .server_entries
            .get(server_id)
            .map(|e| e.profile.clone())
            .or_else(|| {
                self.registry
                    .list_servers()
                    .ok()
                    .and_then(|list| list.into_iter().find(|p| &p.id == server_id))
            })
            .ok_or_else(|| BridgeError::message(format!("Unknown server '{server_id}'.")))?;

        #[cfg(not(target_arch = "wasm32"))]
        let _enter = self.ensure_runtime().enter();
        let mut config = RemoteClientConfig::new(
            profile.id.clone(),
            profile.url,
            Arc::clone(&self.credentials),
        );
        config.allow_insecure_http = profile.allow_insecure_http;
        #[cfg(not(target_arch = "wasm32"))]
        {
            config.wal_base_dir = Some(self.wal_base_dir.clone());
        }
        let client = Arc::new(RemoteClient::new(config).map_err(|e| BridgeError::from_client(&e))?);
        self.clients.insert(server_id.clone(), Arc::clone(&client));
        Ok(client)
    }

    fn emit_public(&self, generation: Option<u64>, event: BridgeEvent) {
        send_public(&self.tx, &self.repaint_ctx, generation, event);
    }
}

fn wake_ctx(repaint_ctx: &Arc<RwLock<Option<egui::Context>>>) {
    if let Ok(guard) = repaint_ctx.read()
        && let Some(ctx) = guard.as_ref()
    {
        ctx.request_repaint();
    }
}

fn send_public(
    tx: &async_channel::Sender<BridgeMessage>,
    repaint_ctx: &Arc<RwLock<Option<egui::Context>>>,
    generation: Option<u64>,
    event: BridgeEvent,
) {
    let _ = tx.try_send(BridgeMessage::Public {
        generation,
        event: Box::new(event),
    });
    wake_ctx(repaint_ctx);
}

fn default_data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .map(|base| rustidian::paths::app_directory(&base))
        .unwrap_or_else(|| PathBuf::from(".rustidian-data"))
}

fn default_state_dir() -> PathBuf {
    rustidian::paths::state_base()
        .map(|base| rustidian::paths::app_directory(&base))
        .unwrap_or_else(|| PathBuf::from(".rustidian-state"))
}

async fn probe_server_task(
    url: &str,
    allow_insecure_http: bool,
    credentials: Arc<dyn CredentialStore>,
) -> Result<ServerProbeResult, BridgeError> {
    let probe_id = ServerId::new("probe");
    let http = HttpTransport::new(probe_id, url, allow_insecure_http, credentials)
        .map_err(|e| BridgeError::from_client(&e))?;
    let normalized_url = http.endpoint().normalized.clone();
    let started = Instant::now();
    let caps: ServerCapabilities = http
        .get_json("/v1/capabilities")
        .await
        .map_err(|e| BridgeError::from_client(&e))?;
    let rtt_ms = started.elapsed().as_millis() as u64;
    if caps.api_version != "v1" {
        return Err(BridgeError::message(format!(
            "Unsupported server API version '{}' (expected 'v1').",
            caps.api_version
        )));
    }
    let health = http.get_json::<HealthResponse>("/v1/health").await.ok();
    Ok(ServerProbeResult {
        normalized_url,
        capabilities: caps,
        health,
        rtt_ms,
    })
}

async fn refresh_server_task(
    client: Arc<RemoteClient>,
) -> Result<Box<ServerRefreshPayload>, BridgeError> {
    let caps = client
        .capabilities()
        .await
        .map_err(|e| BridgeError::from_client(&e))?;
    let principal = if caps.auth_mode != AuthMode::None {
        client
            .whoami()
            .await
            .map_err(|e| BridgeError::from_client(&e))?
    } else {
        None
    };
    let vaults = client
        .list_vaults()
        .await
        .map_err(|e| BridgeError::from_client(&e))?;
    let mut vault_editors = BTreeMap::new();
    if caps.features.realtime_collab {
        for v in &vaults {
            if let Ok(backend) = client.open_vault(&v.id).await
                && let Some(collab) = backend.collab()
                && let Ok(sessions) = collab.list_sessions().await
            {
                let count: u32 = sessions.iter().map(|s| s.editors_count).sum();
                if count > 0 {
                    vault_editors.insert(v.id.clone(), count);
                }
            }
        }
    }
    Ok(Box::new(ServerRefreshPayload {
        capabilities: caps,
        principal,
        vaults,
        vault_editors,
    }))
}

async fn sign_in_pat_task(
    server_id: &ServerId,
    pat: SecretString,
    client: Arc<RemoteClient>,
    credentials: Arc<dyn CredentialStore>,
) -> Result<Box<AuthSignedInPayload>, BridgeError> {
    let previous = credentials.get(server_id).ok().flatten();
    credentials
        .set(
            server_id,
            StoredCredential::PersonalAccessToken { token: pat },
        )
        .map_err(|e| BridgeError::from_client(&e))?;
    let outcome = async {
        let caps = client
            .capabilities()
            .await
            .map_err(|e| BridgeError::from_client(&e))?;
        let principal = client
            .whoami()
            .await
            .map_err(|e| BridgeError::from_client(&e))?;
        let vaults = client
            .list_vaults()
            .await
            .map_err(|e| BridgeError::from_client(&e))?;
        Ok(Box::new(AuthSignedInPayload {
            capabilities: caps,
            principal,
            vaults,
        }))
    }
    .await;
    if outcome.is_err() {
        match previous {
            Some(prev) => {
                let _ = credentials.set(server_id, prev);
            }
            None => {
                let _ = credentials.delete(server_id);
            }
        }
    }
    outcome
}

async fn sign_out_task(
    server_id: &ServerId,
    client: Option<Arc<RemoteClient>>,
    credentials: Arc<dyn CredentialStore>,
) -> Result<(), BridgeError> {
    if let Ok(Some(StoredCredential::OAuth2 {
        access_token,
        refresh_token,
        client_id,
        revocation_endpoint: Some(rev_ep),
        ..
    })) = credentials.get(server_id)
        && let Some(c) = client
    {
        let token = refresh_token
            .as_ref()
            .map_or(access_token.expose(), SecretString::expose);
        let _ = revoke_oauth_token(
            c.transport().reqwest_client(),
            &rev_ep,
            token,
            client_id.as_deref(),
        )
        .await;
    }
    credentials
        .delete(server_id)
        .map_err(|e| BridgeError::from_client(&e))
}

#[cfg(not(target_arch = "wasm32"))]
async fn oauth_loopback_task(
    req_id: u64,
    server_id: ServerId,
    client: Arc<RemoteClient>,
    credentials: Arc<dyn CredentialStore>,
    flow: OAuthLoopbackFlow,
    tx: async_channel::Sender<BridgeMessage>,
    ctx: Arc<RwLock<Option<egui::Context>>>,
) {
    let outcome =
        run_oauth_loopback_inner(req_id, &server_id, &client, &credentials, &flow, &tx, &ctx).await;
    if flow.cancel.is_cancelled() {
        send_public(
            &tx,
            &ctx,
            None,
            BridgeEvent::OAuthCancelled { req_id, server_id },
        );
        return;
    }
    send_public(
        &tx,
        &ctx,
        None,
        BridgeEvent::AuthSignedIn {
            req_id,
            server_id,
            result: outcome,
        },
    );
}

#[cfg(not(target_arch = "wasm32"))]
async fn run_oauth_loopback_inner(
    req_id: u64,
    server_id: &ServerId,
    client: &Arc<RemoteClient>,
    credentials: &Arc<dyn CredentialStore>,
    flow: &OAuthLoopbackFlow,
    tx: &async_channel::Sender<BridgeMessage>,
    ctx: &Arc<RwLock<Option<egui::Context>>>,
) -> Result<Box<AuthSignedInPayload>, BridgeError> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| BridgeError::message(format!("Cannot bind local OAuth callback port: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| BridgeError::message(format!("Cannot inspect OAuth callback port: {e}")))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");

    let (prm, asm) = discover_oauth(client.transport())
        .await
        .map_err(|e| BridgeError::from_client(&e))?;

    let client_id = if let Some(reg_ep) = asm.registration_endpoint.as_deref() {
        let dcr_req = DcrRequest {
            client_name: Some(if cfg!(target_os = "android") {
                "Rustidian Android".into()
            } else {
                "Rustidian Desktop".into()
            }),
            redirect_uris: vec![redirect_uri.clone()],
            grant_types: vec!["authorization_code".into(), "refresh_token".into()],
            response_types: vec!["code".into()],
            token_endpoint_auth_method: Some("none".into()),
            scope: None,
            client_uri: None,
            software_id: Some("rustidian-desktop".into()),
            software_version: Some(env!("CARGO_PKG_VERSION").into()),
        };
        let dcr = register_dcr(client.transport().reqwest_client(), reg_ep, &dcr_req)
            .await
            .map_err(|e| BridgeError::from_client(&e))?;
        dcr.client_id
    } else {
        "rustidian-desktop".to_owned()
    };

    let desired_scopes = [
        "vaults:read",
        "vaults:write",
        "notes:read",
        "notes:write",
        "notes:delete",
        "recovery:read",
        "recovery:write",
        "profile:read",
        "profile:write",
        "admin:users",
        "admin:server",
        "offline_access",
    ];
    let selected_scopes: Vec<&str> = if prm.scopes_supported.is_empty() {
        desired_scopes.to_vec()
    } else {
        desired_scopes
            .into_iter()
            .filter(|s| prm.scopes_supported.iter().any(|sup| sup.as_str() == *s))
            .collect()
    };
    let pkce = generate_pkce();
    let authorize_url = build_authorize_url(
        &asm.authorization_endpoint,
        &client_id,
        &redirect_uri,
        &selected_scopes,
        &prm.resource,
        &pkce,
    )
    .map_err(|e| BridgeError::from_client(&e))?;

    send_public(
        tx,
        ctx,
        None,
        BridgeEvent::OAuthAuthorizeReady {
            req_id,
            server_id: server_id.clone(),
            authorize_url,
        },
    );

    let code = wait_for_oauth_callback(listener, &pkce.state, flow).await?;
    let token_resp = exchange_code(
        client.transport().reqwest_client(),
        &asm.token_endpoint,
        &code,
        pkce.verifier.expose(),
        &redirect_uri,
        &client_id,
        &prm.resource,
    )
    .await
    .map_err(|e| BridgeError::from_client(&e))?;

    let expires_at = Some(Utc::now() + ChronoDuration::seconds(token_resp.expires_in as i64));
    let granted_scopes = token_resp
        .scope
        .split_whitespace()
        .map(ToOwned::to_owned)
        .collect();
    credentials
        .set(
            server_id,
            StoredCredential::OAuth2 {
                access_token: SecretString::new(token_resp.access_token),
                refresh_token: token_resp.refresh_token.map(SecretString::new),
                expires_at,
                client_id: Some(client_id),
                resource: Some(prm.resource),
                token_endpoint: Some(asm.token_endpoint),
                revocation_endpoint: asm.revocation_endpoint,
                scopes: granted_scopes,
            },
        )
        .map_err(|e| BridgeError::from_client(&e))?;

    let caps = client
        .refresh_session_metadata()
        .await
        .map_err(|e| BridgeError::from_client(&e))?;
    let principal = client
        .whoami()
        .await
        .map_err(|e| BridgeError::from_client(&e))?;
    let vaults = client
        .list_vaults()
        .await
        .map_err(|e| BridgeError::from_client(&e))?;
    Ok(Box::new(AuthSignedInPayload {
        capabilities: caps,
        principal,
        vaults,
    }))
}

#[cfg(not(target_arch = "wasm32"))]
async fn wait_for_oauth_callback(
    listener: TcpListener,
    expected_state: &str,
    flow: &OAuthLoopbackFlow,
) -> Result<String, BridgeError> {
    let deadline = tokio::time::sleep(OAUTH_LOOPBACK_TIMEOUT);
    tokio::pin!(deadline);

    loop {
        if flow.cancel.is_cancelled() {
            return Err(BridgeError::message("Sign-in cancelled."));
        }
        let accept_res = tokio::select! {
            () = &mut deadline => {
                return Err(BridgeError::message("Sign-in timed out after 5 minutes."));
            }
            () = flow.cancel_notify.notified() => {
                return Err(BridgeError::message("Sign-in cancelled."));
            }
            accepted = listener.accept() => accepted,
        };
        let (mut stream, _) = accept_res
            .map_err(|e| BridgeError::message(format!("OAuth callback accept error: {e}")))?;

        let mut buf = vec![0u8; OAUTH_CALLBACK_MAX_BYTES];
        let n = match tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf)).await {
            Ok(Ok(n)) if n > 0 => n,
            _ => continue,
        };
        let req_text = String::from_utf8_lossy(&buf[..n]);
        let first_line = req_text.lines().next().unwrap_or("");
        let mut parts = first_line.split_whitespace();
        let method = parts.next().unwrap_or("");
        let target = parts.next().unwrap_or("");
        if method != "GET" || !target.starts_with("/callback") {
            let _ = write_http_response(
                &mut stream,
                "404 Not Found",
                "<!doctype html><title>Rustidian</title><p>Not found.</p>",
            )
            .await;
            continue;
        }

        let parsed = url::Url::parse(&format!("http://127.0.0.1{target}"))
            .map_err(|e| BridgeError::message(format!("Malformed OAuth callback URL: {e}")))?;
        let mut code = None;
        let mut state = None;
        let mut oauth_error = None;
        let mut oauth_error_desc = None;
        for (k, v) in parsed.query_pairs() {
            match k.as_ref() {
                "code" => code = Some(v.into_owned()),
                "state" => state = Some(v.into_owned()),
                "error" => oauth_error = Some(v.into_owned()),
                "error_description" => oauth_error_desc = Some(v.into_owned()),
                _ => {}
            }
        }
        if let Some(err) = oauth_error {
            let detail = oauth_error_desc.unwrap_or(err);
            let _ = write_http_response(
                &mut stream,
                "400 Bad Request",
                "<!doctype html><title>Rustidian</title><p>Sign-in was declined or failed. You may close this tab.</p>",
            )
            .await;
            return Err(BridgeError::message(format!(
                "OAuth sign-in error: {detail}"
            )));
        }
        let Some(got_state) = state else {
            let _ = write_http_response(
                &mut stream,
                "400 Bad Request",
                "<!doctype html><title>Rustidian</title><p>Missing OAuth state.</p>",
            )
            .await;
            return Err(BridgeError::message("OAuth callback missing state."));
        };
        if !constant_time_eq(got_state.as_bytes(), expected_state.as_bytes()) {
            let _ = write_http_response(
                &mut stream,
                "400 Bad Request",
                "<!doctype html><title>Rustidian</title><p>OAuth state mismatch.</p>",
            )
            .await;
            return Err(BridgeError::message("OAuth callback state mismatch."));
        }
        let Some(code) = code.filter(|c| !c.is_empty()) else {
            let _ = write_http_response(
                &mut stream,
                "400 Bad Request",
                "<!doctype html><title>Rustidian</title><p>Missing authorization code.</p>",
            )
            .await;
            return Err(BridgeError::message(
                "OAuth callback missing authorization code.",
            ));
        };

        let _ = write_http_response(
            &mut stream,
            "200 OK",
            "<!doctype html><meta charset=\"utf-8\"><title>Signed in to Rustidian</title><p>Signed in to Rustidian — you may close this tab.</p>",
        )
        .await;
        return Ok(code);
    }
}

#[cfg(not(target_arch = "wasm32"))]
async fn write_http_response(
    stream: &mut tokio::net::TcpStream,
    status: &str,
    body: &str,
) -> std::io::Result<()> {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.shutdown().await
}

#[cfg(not(target_arch = "wasm32"))]
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_bg<F>(fut: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    tokio::spawn(fut);
}

#[cfg(target_arch = "wasm32")]
fn spawn_bg<F>(fut: F)
where
    F: std::future::Future<Output = ()> + 'static,
{
    wasm_bindgen_futures::spawn_local(fut);
}

async fn open_remote_vault_task(
    req_id: u64,
    generation: u64,
    server_id: ServerId,
    vault_id: VaultId,
    client: Arc<RemoteClient>,
    tx: async_channel::Sender<BridgeMessage>,
    ctx: Arc<RwLock<Option<egui::Context>>>,
) {
    let backend: Arc<dyn VaultBackend> = match client.open_vault(&vault_id).await {
        Ok(b) => Arc::from(b),
        Err(err) => {
            send_public(
                &tx,
                &ctx,
                Some(generation),
                BridgeEvent::RemoteVaultOpened {
                    req_id,
                    server_id,
                    vault_id,
                    result: Err(BridgeError::from_client(&err)),
                },
            );
            return;
        }
    };
    let identity = backend.identity().clone();
    let collab_settings = backend.vault_settings().await.ok().map(|s| s.collab);
    let mut initial_locks = BTreeMap::new();
    let mut initial_presence: BTreeMap<VaultPath, Vec<PresenceEntry>> = BTreeMap::new();
    if let Some(collab) = backend.collab() {
        if let Ok(locks) = collab.list_locks(None).await {
            for lock in locks {
                initial_locks.insert(lock.path.clone(), lock);
            }
        }
        if let Ok(entries) = collab.get_presence(None).await {
            for entry in entries {
                if let Some(path) = entry.path.clone() {
                    initial_presence.entry(path).or_default().push(entry);
                }
            }
        }
    }

    let cancel = CancellationToken::new();
    let _ = tx.try_send(BridgeMessage::InstallRemoteVault {
        req_id,
        generation,
        server_id,
        vault_id: vault_id.clone(),
        identity: identity.clone(),
        backend: Arc::clone(&backend),
        collab_settings,
        initial_locks,
        initial_presence,
        cancel: cancel.clone(),
    });
    wake_ctx(&ctx);

    // Spawn two-phase initial sync task.
    {
        let sync_backend = Arc::clone(&backend);
        let sync_vault_id = vault_id.clone();
        let sync_cancel = cancel.clone();
        let sync_tx = tx.clone();
        let sync_ctx = Arc::clone(&ctx);
        spawn_bg(async move {
            run_sync_stream(
                sync_backend,
                sync_vault_id,
                generation,
                sync_cancel,
                sync_tx,
                sync_ctx,
            )
            .await;
        });
    }

    // Spawn SSE subscription + exponential-backoff reconnect task when enabled.
    if identity.capabilities.realtime_events {
        let sse_backend = Arc::clone(&backend);
        let sse_vault_id = vault_id;
        let sse_cancel = cancel;
        let sse_tx = tx;
        let sse_ctx = ctx;
        spawn_bg(async move {
            run_sse_loop(
                sse_backend,
                sse_vault_id,
                generation,
                sse_cancel,
                sse_tx,
                sse_ctx,
            )
            .await;
        });
    }
}

async fn run_sync_stream(
    backend: Arc<dyn VaultBackend>,
    vault_id: VaultId,
    generation: u64,
    cancel: CancellationToken,
    tx: async_channel::Sender<BridgeMessage>,
    ctx: Arc<RwLock<Option<egui::Context>>>,
) {
    let stream = match backend.start_sync(cancel.clone()).await {
        Ok(s) => s,
        Err(err) => {
            if !cancel.is_cancelled() {
                send_public(
                    &tx,
                    &ctx,
                    Some(generation),
                    BridgeEvent::RemoteVaultSyncUpdate {
                        vault_id,
                        update: Err(BridgeError::from_client(&err)),
                    },
                );
            }
            return;
        }
    };
    while let Some(item) = stream.recv().await {
        if cancel.is_cancelled() {
            break;
        }
        send_public(
            &tx,
            &ctx,
            Some(generation),
            BridgeEvent::RemoteVaultSyncUpdate {
                vault_id: vault_id.clone(),
                update: item.map_err(|e| BridgeError::from_client(&e)),
            },
        );
    }
}

async fn run_sse_loop(
    backend: Arc<dyn VaultBackend>,
    vault_id: VaultId,
    generation: u64,
    cancel: CancellationToken,
    tx: async_channel::Sender<BridgeMessage>,
    ctx: Arc<RwLock<Option<egui::Context>>>,
) {
    let mut last_event_id: Option<String> = None;
    let mut backoff = SSE_INITIAL_BACKOFF;

    while !cancel.is_cancelled() {
        match backend.subscribe_events(last_event_id.as_deref()).await {
            Ok(stream) => {
                backoff = SSE_INITIAL_BACKOFF;
                send_public(
                    &tx,
                    &ctx,
                    Some(generation),
                    BridgeEvent::RemoteVaultSseState {
                        vault_id: vault_id.clone(),
                        connected: true,
                        error: None,
                    },
                );
                while let Some(item) = stream.recv().await {
                    if cancel.is_cancelled() {
                        return;
                    }
                    match item {
                        Ok(envelope) => {
                            if !envelope.id.is_empty() {
                                last_event_id = Some(envelope.id.clone());
                            }
                            let needs_resync =
                                matches!(envelope.event, ServerEvent::VaultResyncRequired { .. });
                            send_public(
                                &tx,
                                &ctx,
                                Some(generation),
                                BridgeEvent::RemoteVaultEvent {
                                    vault_id: vault_id.clone(),
                                    envelope: Box::new(envelope),
                                },
                            );
                            if needs_resync {
                                let b = Arc::clone(&backend);
                                let v = vault_id.clone();
                                let c = cancel.clone();
                                let t = tx.clone();
                                let r = Arc::clone(&ctx);
                                spawn_bg(async move {
                                    run_sync_stream(b, v, generation, c, t, r).await;
                                });
                            }
                        }
                        Err(err) => {
                            send_public(
                                &tx,
                                &ctx,
                                Some(generation),
                                BridgeEvent::RemoteVaultSseState {
                                    vault_id: vault_id.clone(),
                                    connected: false,
                                    error: Some(err.to_string()),
                                },
                            );
                            break;
                        }
                    }
                }
            }
            Err(err) => {
                send_public(
                    &tx,
                    &ctx,
                    Some(generation),
                    BridgeEvent::RemoteVaultSseState {
                        vault_id: vault_id.clone(),
                        connected: false,
                        error: Some(err.to_string()),
                    },
                );
            }
        }
        if cancel.is_cancelled() {
            break;
        }
        rustidian_client::remote::sleep(backoff).await;
        backoff = (backoff * 2).min(SSE_MAX_BACKOFF);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustidian_protocol::ServerRole;
    use std::time::{Duration, Instant};

    fn wait_for_event<F>(bridge: &mut ClientBridge, timeout: Duration, mut pred: F) -> BridgeEvent
    where
        F: FnMut(&BridgeEvent) -> bool,
    {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            while let Some(ev) = bridge.try_recv() {
                if pred(&ev) {
                    return ev;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for expected BridgeEvent");
    }

    #[test]
    fn local_embedded_startup_initializes_zero_tokio_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let mut bridge = ClientBridge::with_dirs(dir.path().join("data"), dir.path().join("state"));
        assert!(!bridge.runtime_initialized());
        assert!(!bridge.is_remote_active());
        assert!(!bridge.remote_sse_connected());
        assert_eq!(bridge.remote_offline_pending_tabs(), 0);
        assert_eq!(bridge.pending_wal_updates(), 0);
        assert!(!bridge.can_admin());
        assert_eq!(bridge.auth_mode(), AuthMode::None);
        assert!(!bridge.has_realtime_collab());
        assert_eq!(bridge.credential_store_label(), "Encrypted local store");

        let req_id = bridge.send(BridgeCommand::LoadRegistry);
        let ev = bridge.try_recv().expect("registry loaded synchronously");
        assert!(matches!(
            ev,
            BridgeEvent::RegistryLoaded {
                req_id: id,
                result: Ok(ref list)
            } if id == req_id && list.is_empty()
        ));
        assert!(
            !bridge.runtime_initialized(),
            "LoadRegistry must never spin up Tokio in Mode 1 Local Embedded"
        );
    }

    #[test]
    fn server_registry_persists_and_reloads_without_starting_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let state = dir.path().join("state");

        let profile = ServerProfile {
            id: ServerId::new("srv_home"),
            name: "Home Server".into(),
            url: "https://notes.example.com/".into(),
            allow_insecure_http: false,
            auth_mode: Some(AuthMode::OAuth2Embedded),
            pinned_vaults: Vec::new(),
            created_at: Utc::now(),
        };
        {
            let mut bridge = ClientBridge::with_dirs(data.clone(), state.clone());
            bridge.send(BridgeCommand::AddOrUpdateServer {
                profile: profile.clone(),
            });
            let ev = bridge.try_recv().expect("saved synchronously");
            assert!(matches!(
                ev,
                BridgeEvent::ServerSaved { result: Ok(ref p), .. }
                    if p.url == "https://notes.example.com"
            ));
            assert!(!bridge.runtime_initialized());
        }

        let mut bridge2 = ClientBridge::with_dirs(data, state);
        bridge2.send(BridgeCommand::LoadRegistry);
        let _ = bridge2.try_recv().expect("reloaded synchronously");
        assert_eq!(bridge2.server_entries().len(), 1);
        assert_eq!(
            bridge2.server_entries()[&ServerId::new("srv_home")]
                .profile
                .name,
            "Home Server"
        );
        assert!(!bridge2.runtime_initialized());

        bridge2.send(BridgeCommand::RemoveServer {
            server_id: ServerId::new("srv_home"),
        });
        let _ = bridge2.try_recv().expect("removed synchronously");
        assert!(bridge2.server_entries().is_empty());
    }

    #[test]
    fn remote_probe_pat_signin_vault_edit_and_collab_end_to_end() {
        let tmp = tempfile::tempdir().unwrap();
        let vault_dir = tmp.path().join("vaults/demo");
        std::fs::create_dir_all(&vault_dir).unwrap();
        std::fs::write(vault_dir.join("Welcome.md"), "# Welcome\n\nInitial text.\n").unwrap();

        let server_rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        let pat_file = tmp.path().join("owner.pat");
        let mut config = rustidian_server::ServerConfig::loopback(tmp.path().join("server-state"));
        config.listen_addr = "127.0.0.1:0".parse().unwrap();
        config.vaults_root = Some(tmp.path().join("vaults"));
        config.initial_vaults = vec![("demo".into(), vault_dir.clone())];
        config.auth_mode = AuthMode::OAuth2Embedded;
        config.bootstrap_owner = Some(("alice".into(), "OwnerSecretPass123!".into()));
        config.bootstrap_owner_pat_file = Some(pat_file.clone());
        let handle = server_rt
            .block_on(rustidian_server::spawn_test_server(config))
            .expect("spawn test server");
        let base_url = handle.base_url.clone();
        let pat_token = std::fs::read_to_string(&pat_file)
            .expect("read bootstrapped owner PAT")
            .trim()
            .to_owned();

        let mut bridge = ClientBridge::with_dirs(
            tmp.path().join("client-data"),
            tmp.path().join("client-state"),
        );
        assert!(!bridge.runtime_initialized());

        // 1. Probe server
        bridge.send(BridgeCommand::ProbeServer {
            url: base_url.clone(),
            allow_insecure_http: false,
        });
        let probe_ev = wait_for_event(&mut bridge, Duration::from_secs(10), |e| {
            matches!(e, BridgeEvent::ServerProbed { .. })
        });
        let BridgeEvent::ServerProbed {
            result: Ok(probe), ..
        } = probe_ev
        else {
            panic!("probe failed: {probe_ev:?}");
        };
        assert_eq!(probe.capabilities.auth_mode, AuthMode::OAuth2Embedded);
        assert!(probe.capabilities.features.realtime_collab);
        assert!(bridge.runtime_initialized());

        // 2. Save server profile + Sign in with PAT
        let server_id = ServerId::new("srv_test");
        bridge.send(BridgeCommand::AddOrUpdateServer {
            profile: ServerProfile {
                id: server_id.clone(),
                name: "Test Server".into(),
                url: probe.normalized_url,
                allow_insecure_http: false,
                auth_mode: Some(AuthMode::OAuth2Embedded),
                pinned_vaults: Vec::new(),
                created_at: Utc::now(),
            },
        });
        let _ = bridge.try_recv();

        bridge.send(BridgeCommand::SignInWithPat {
            server_id: server_id.clone(),
            pat: SecretString::new(pat_token),
        });
        let signin_ev = wait_for_event(&mut bridge, Duration::from_secs(10), |e| {
            matches!(e, BridgeEvent::AuthSignedIn { .. })
        });
        let BridgeEvent::AuthSignedIn {
            result: Ok(payload),
            ..
        } = signin_ev
        else {
            panic!("PAT sign-in failed: {signin_ev:?}");
        };
        let principal = payload.principal.expect("principal present");
        let vaults = payload.vaults;
        assert_eq!(principal.username, "alice");
        assert_eq!(principal.role, ServerRole::Owner);
        assert!(vaults.iter().any(|v| v.id.as_str() == "demo"));
        assert_eq!(
            bridge.server_entries()[&server_id].status,
            ServerStatus::Connected
        );

        // 3. Open remote vault & wait for snapshot + SSE
        bridge.send(BridgeCommand::OpenRemoteVault {
            server_id: server_id.clone(),
            vault_id: VaultId::new("demo"),
        });
        let open_ev = wait_for_event(&mut bridge, Duration::from_secs(10), |e| {
            matches!(e, BridgeEvent::RemoteVaultOpened { .. })
        });
        assert!(matches!(
            open_ev,
            BridgeEvent::RemoteVaultOpened { result: Ok(_), .. }
        ));
        assert!(bridge.is_remote_active());
        assert!(bridge.can_admin());
        assert!(bridge.has_realtime_collab());

        let _ = wait_for_event(&mut bridge, Duration::from_secs(10), |e| {
            matches!(
                e,
                BridgeEvent::RemoteVaultSyncUpdate {
                    update: Ok(SyncUpdate::Complete(_)),
                    ..
                }
            )
        });
        assert!(
            bridge
                .active_remote()
                .and_then(|a| a.snapshot.as_ref())
                .is_some()
        );

        // 4. Read + Save remote note
        let welcome = VaultPath::new("Welcome.md").unwrap();
        bridge.send(BridgeCommand::ReadRemoteNote {
            path: welcome.clone(),
        });
        let read_ev = wait_for_event(&mut bridge, Duration::from_secs(10), |e| {
            matches!(e, BridgeEvent::RemoteNoteRead { .. })
        });
        let BridgeEvent::RemoteNoteRead {
            result: Ok(doc), ..
        } = read_ev
        else {
            panic!("read note failed: {read_ev:?}");
        };
        assert_eq!(doc.content, "# Welcome\n\nInitial text.\n");

        bridge.send(BridgeCommand::SaveRemoteNote {
            path: welcome.clone(),
            text: "# Welcome\n\nUpdated via ClientBridge.\n".into(),
            expected_revision: Some(doc.revision),
            mutation_id: Some(MutationId::new("mut_bridge_1")),
        });
        let save_ev = wait_for_event(&mut bridge, Duration::from_secs(10), |e| {
            matches!(e, BridgeEvent::RemoteNoteSaved { .. })
        });
        assert!(matches!(
            save_ev,
            BridgeEvent::RemoteNoteSaved { result: Ok(_), .. }
        ));

        // 5. Open live CollabDocHandle, edit locally, flush to disk
        bridge.send(BridgeCommand::OpenCollabDoc {
            path: welcome.clone(),
            write: true,
        });
        let collab_ev = wait_for_event(&mut bridge, Duration::from_secs(10), |e| {
            matches!(e, BridgeEvent::CollabDocOpened { .. })
        });
        assert!(matches!(
            collab_ev,
            BridgeEvent::CollabDocOpened {
                result: Ok(CollabMode::Write),
                ..
            }
        ));
        assert!(bridge.active_collab_handle(&welcome).is_some());

        // Wait for initial CRDT sync before editing
        let sync_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < sync_deadline {
            let _ = bridge.poll_collab_events();
            if bridge
                .active_collab_handle(&welcome)
                .is_some_and(|h| h.current_text().contains("Updated via ClientBridge"))
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let current = bridge
            .active_collab_handle(&welcome)
            .unwrap()
            .current_text();
        assert!(current.contains("Updated via ClientBridge"));
        let end = current.len();
        bridge
            .active_collab_handle(&welcome)
            .unwrap()
            .apply_local_edit(
                end,
                end,
                " + Collab!",
                (end, end),
                (end + 10, end + 10),
                100,
            )
            .unwrap();
        std::thread::sleep(Duration::from_millis(120));

        bridge.send(BridgeCommand::FlushCollabDoc {
            path: welcome.clone(),
            capture_recovery: false,
        });
        let flush_ev = wait_for_event(&mut bridge, Duration::from_secs(10), |e| {
            matches!(e, BridgeEvent::CollabDocFlushed { .. })
        });
        assert!(matches!(
            flush_ev,
            BridgeEvent::CollabDocFlushed { result: Ok(_), .. }
        ));
        let disk_text = std::fs::read_to_string(vault_dir.join("Welcome.md")).unwrap();
        assert!(disk_text.contains("+ Collab!"));

        // 6. Account & Admin endpoints
        bridge.send(BridgeCommand::LoadAccountOverview {
            server_id: server_id.clone(),
        });
        let acct_ev = wait_for_event(&mut bridge, Duration::from_secs(10), |e| {
            matches!(e, BridgeEvent::AccountOverviewLoaded { .. })
        });
        assert!(matches!(
            acct_ev,
            BridgeEvent::AccountOverviewLoaded { result: Ok(ref ov), .. }
                if ov.profile.username == "alice" && !ov.tokens.is_empty()
        ));

        bridge.send(BridgeCommand::AdminListUsers {
            server_id: server_id.clone(),
            filter: UserListFilter::default(),
            cursor: None,
            limit: Some(20),
        });
        let users_ev = wait_for_event(&mut bridge, Duration::from_secs(10), |e| {
            matches!(e, BridgeEvent::AdminUsersListed { .. })
        });
        assert!(matches!(
            users_ev,
            BridgeEvent::AdminUsersListed { result: Ok(ref page), .. }
                if page.items.iter().any(|u| u.username == "alice")
        ));

        // 7. Close vault + Sign out
        bridge.send(BridgeCommand::CloseRemoteVault);
        let _ = bridge.try_recv();
        assert!(!bridge.is_remote_active());

        bridge.send(BridgeCommand::SignOut {
            server_id: server_id.clone(),
        });
        let signout_ev = wait_for_event(&mut bridge, Duration::from_secs(10), |e| {
            matches!(e, BridgeEvent::AuthSignedOut { .. })
        });
        assert!(matches!(
            signout_ev,
            BridgeEvent::AuthSignedOut { result: Ok(()), .. }
        ));
        assert_eq!(
            bridge.server_entries()[&server_id].status,
            ServerStatus::SignedOut
        );

        server_rt.block_on(handle.shutdown());
    }
}
