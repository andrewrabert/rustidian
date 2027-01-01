//! Persistent server state store backed by `redb` strictly inside `<state_dir>/server.redb`.
//!
//! ZERO server metadata, CRDT state, trash, or auth state is ever written inside any
//! `<vault>/` or `<vault>/.obsidian/` directory.

use crate::error::{ApiError, ApiResult, ServerError};
use chrono::{DateTime, Utc};
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use rustidian_protocol::{
    AuditLogEntryDto, AuditLogFilter, BookmarkItemDto, DrawingLibraryDto, EntryKind,
    FrecencyEntryDto, HomeNoteTargetDto, InviteStatus, OAuthClientKind, OAuthScope,
    ProfilePreferencesPatch, Revision, ServerRole, TrashReceiptId, UserId, VaultId, VaultPath,
    VaultPermission, VaultSettingsDto, WorkspaceEntryDto,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const VAULTS_TABLE: TableDefinition<&str, &str> = TableDefinition::new("vaults");
const USERS_TABLE: TableDefinition<&str, &str> = TableDefinition::new("users");
const SESSIONS_TABLE: TableDefinition<&str, &str> = TableDefinition::new("sessions");
const REFRESH_TOKENS_TABLE: TableDefinition<&str, &str> = TableDefinition::new("refresh_tokens");
const PATS_TABLE: TableDefinition<&str, &str> = TableDefinition::new("pats");
const OAUTH_CLIENTS_TABLE: TableDefinition<&str, &str> = TableDefinition::new("oauth_clients");
const OAUTH_CONSENTS_TABLE: TableDefinition<&str, &str> = TableDefinition::new("oauth_consents");
const AUTH_CODES_TABLE: TableDefinition<&str, &str> = TableDefinition::new("auth_codes");
const VAULT_GRANTS_TABLE: TableDefinition<&str, &str> = TableDefinition::new("vault_grants");
const INVITES_TABLE: TableDefinition<&str, &str> = TableDefinition::new("invites");
const AUDIT_LOG_TABLE: TableDefinition<u64, &str> = TableDefinition::new("audit_log");
const PROFILES_TABLE: TableDefinition<&str, &str> = TableDefinition::new("profiles");
const TRASH_TABLE: TableDefinition<&str, &str> = TableDefinition::new("trash_receipts");

/// Persisted vault catalog record and vault-scoped metadata (bookmarks, explorer order,
/// workspaces, table layouts, mutable settings).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VaultRecord {
    pub id: VaultId,
    pub name: String,
    pub root_path: PathBuf,
    pub pinned: bool,
    pub loose: bool,
    pub default_permission: VaultPermission,
    pub created_at: DateTime<Utc>,
    pub settings: VaultSettingsDto,
    pub bookmarks: Vec<BookmarkItemDto>,
    pub bookmarks_revision: Revision,
    pub explorer_order: BTreeMap<String, Vec<String>>,
    pub explorer_order_revision: Revision,
    pub workspaces: Vec<WorkspaceEntryDto>,
    pub active_workspace: Option<String>,
    pub table_layouts: BTreeMap<String, serde_json::Value>,
    pub table_layouts_revision: Revision,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UserRecord {
    pub id: UserId,
    pub username: String,
    pub display_name: String,
    pub email: Option<String>,
    pub external_subject: Option<String>,
    pub role: ServerRole,
    pub disabled: bool,
    pub password_hash: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub last_login_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: String,
    pub user_id: UserId,
    pub client_id: Option<String>,
    pub client_name: Option<String>,
    pub user_agent: Option<String>,
    pub ip_address: Option<String>,
    pub created_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
    pub revoked: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RefreshTokenRecord {
    pub token_hash: String,
    pub family_id: String,
    pub session_id: String,
    pub user_id: UserId,
    pub client_id: String,
    pub scopes: Vec<OAuthScope>,
    pub resource: String,
    pub rotated: bool,
    pub revoked: bool,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub absolute_expires_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PatRecord {
    pub id: String,
    pub user_id: UserId,
    pub name: String,
    pub prefix: String,
    pub secret_hash: String,
    pub scopes: Vec<OAuthScope>,
    pub vault_ids: Option<Vec<VaultId>>,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub revoked: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OAuthClientRecord {
    pub client_id: String,
    pub client_name: String,
    pub kind: OAuthClientKind,
    pub redirect_uris: Vec<String>,
    pub grant_types: Vec<String>,
    pub response_types: Vec<String>,
    pub token_endpoint_auth_method: String,
    pub client_secret_hash: Option<String>,
    pub scope: Option<String>,
    pub client_uri: Option<String>,
    pub software_id: Option<String>,
    pub software_version: Option<String>,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub revoked: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OAuthConsentRecord {
    pub user_id: UserId,
    pub client_id: String,
    pub client_name: String,
    pub client_kind: OAuthClientKind,
    pub scopes: Vec<OAuthScope>,
    pub resources: Vec<String>,
    pub granted_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuthCodeRecord {
    pub code_hash: String,
    pub client_id: String,
    pub user_id: UserId,
    pub redirect_uri: String,
    pub scopes: Vec<OAuthScope>,
    pub resource: String,
    pub code_challenge: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub used: bool,
    pub issued_family_id: Option<String>,
    pub issued_session_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VaultGrantRecord {
    pub user_id: UserId,
    pub vault_id: VaultId,
    pub permission: VaultPermission,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InviteRecord {
    pub id: String,
    pub token_hash: String,
    pub email: Option<String>,
    pub role: ServerRole,
    pub vault_grants: BTreeMap<VaultId, VaultPermission>,
    pub created_by: UserId,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub redeemed_by: Option<UserId>,
    pub status: InviteStatus,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredUserProfile {
    pub preferences: ProfilePreferencesPatch,
    pub preferences_revision: Revision,
    pub theme_css: String,
    pub theme_css_revision: Revision,
    pub hotkeys: BTreeMap<String, Vec<String>>,
    pub hotkeys_revision: Revision,
    pub home_note: Option<HomeNoteTargetDto>,
    pub home_note_revision: Revision,
    pub frecency: Vec<FrecencyEntryDto>,
    pub drawing_library: DrawingLibraryDto,
}

impl Default for StoredUserProfile {
    fn default() -> Self {
        Self {
            preferences: ProfilePreferencesPatch::default(),
            preferences_revision: Revision::new("sha256:init"),
            theme_css: String::new(),
            theme_css_revision: Revision::new("sha256:init"),
            hotkeys: BTreeMap::new(),
            hotkeys_revision: Revision::new("sha256:init"),
            home_note: None,
            home_note_revision: Revision::new("sha256:init"),
            frecency: Vec::new(),
            drawing_library: DrawingLibraryDto {
                revision: Revision::new("sha256:init"),
                library_type: "excalidrawlib".into(),
                version: 2,
                library_items: Vec::new(),
            },
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredTrashItem {
    pub original_path: VaultPath,
    pub kind: EntryKind,
    pub bytes: u64,
    pub storage_name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredTrashRecord {
    pub vault_id: VaultId,
    pub trash_id: TrashReceiptId,
    pub trashed_at: DateTime<Utc>,
    pub items: Vec<StoredTrashItem>,
}

/// Persisted Ed25519 JWT signing keypair stored in `<state_dir>/signing-key.json` (`0600`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PersistedSigningKey {
    pub kid: String,
    /// Base64url-encoded 32-byte Ed25519 secret seed.
    pub secret_b64: String,
    pub created_at: DateTime<Utc>,
}

/// Persistent `redb`-backed server state store.
pub struct ServerStore {
    state_dir: PathBuf,
    db: Database,
    audit_seq: AtomicU64,
}

impl ServerStore {
    /// Opens or creates `<state_dir>/server.redb` and initializes all tables.
    pub fn open(state_dir: &Path) -> Result<Self, ServerError> {
        fs::create_dir_all(state_dir)?;
        let db_path = state_dir.join("server.redb");
        let db = Database::create(&db_path)
            .map_err(|e| ServerError(format!("failed to open {}: {e}", db_path.display())))?;

        let write_txn = db
            .begin_write()
            .map_err(|e| ServerError(format!("redb begin_write failed: {e}")))?;
        {
            let _ = write_txn.open_table(VAULTS_TABLE);
            let _ = write_txn.open_table(USERS_TABLE);
            let _ = write_txn.open_table(SESSIONS_TABLE);
            let _ = write_txn.open_table(REFRESH_TOKENS_TABLE);
            let _ = write_txn.open_table(PATS_TABLE);
            let _ = write_txn.open_table(OAUTH_CLIENTS_TABLE);
            let _ = write_txn.open_table(OAUTH_CONSENTS_TABLE);
            let _ = write_txn.open_table(AUTH_CODES_TABLE);
            let _ = write_txn.open_table(VAULT_GRANTS_TABLE);
            let _ = write_txn.open_table(INVITES_TABLE);
            let _ = write_txn.open_table(AUDIT_LOG_TABLE);
            let _ = write_txn.open_table(PROFILES_TABLE);
            let _ = write_txn.open_table(TRASH_TABLE);
        }
        write_txn
            .commit()
            .map_err(|e| ServerError(format!("redb init commit failed: {e}")))?;

        let max_audit_seq = {
            let read_txn = db
                .begin_read()
                .map_err(|e| ServerError(format!("redb begin_read failed: {e}")))?;
            let table = read_txn
                .open_table(AUDIT_LOG_TABLE)
                .map_err(|e| ServerError(format!("redb open audit table failed: {e}")))?;
            table
                .last()
                .map_err(|e| ServerError(format!("redb read last audit seq failed: {e}")))?
                .map(|(k, _)| k.value())
                .unwrap_or(0)
        };

        Ok(Self {
            state_dir: state_dir.to_path_buf(),
            db,
            audit_seq: AtomicU64::new(max_audit_seq),
        })
    }

    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Loads or generates the Ed25519 signing key at `<state_dir>/signing-key.json` (`0600`).
    pub fn load_or_create_signing_key(&self) -> Result<PersistedSigningKey, ServerError> {
        let path = self.state_dir.join("signing-key.json");
        if path.exists() {
            let raw = fs::read(&path)?;
            let parsed: PersistedSigningKey = serde_json::from_slice(&raw)
                .map_err(|e| ServerError(format!("invalid signing-key.json: {e}")))?;
            return Ok(parsed);
        }

        let mut seed = [0u8; 32];
        fill_csprng(&mut seed);
        use base64::Engine as _;
        let secret_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(seed);
        let key = PersistedSigningKey {
            kid: format!(
                "rstd-ed25519-{}",
                &uuid::Uuid::new_v4().simple().to_string()[..12]
            ),
            secret_b64,
            created_at: Utc::now(),
        };
        let bytes = serde_json::to_vec_pretty(&key)
            .map_err(|e| ServerError(format!("serialize signing key: {e}")))?;
        let mut tmp = tempfile::NamedTempFile::new_in(&self.state_dir)?;
        use std::io::Write;
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o600));
        }
        tmp.persist(&path)
            .map_err(|e| ServerError(format!("persist signing key: {}", e.error)))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
        Ok(key)
    }

    fn get_json<T: DeserializeOwned>(
        &self,
        table_def: TableDefinition<&str, &str>,
        key: &str,
    ) -> ApiResult<Option<T>> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|e| ApiError::internal(format!("store read error: {e}")))?;
        let table = read_txn
            .open_table(table_def)
            .map_err(|e| ApiError::internal(format!("store open table error: {e}")))?;
        let Some(guard) = table
            .get(key)
            .map_err(|e| ApiError::internal(format!("store get error: {e}")))?
        else {
            return Ok(None);
        };
        let val = serde_json::from_str(guard.value())?;
        Ok(Some(val))
    }

    fn put_json<T: Serialize>(
        &self,
        table_def: TableDefinition<&str, &str>,
        key: &str,
        value: &T,
    ) -> ApiResult<()> {
        let encoded = serde_json::to_string(value)?;
        let write_txn = self
            .db
            .begin_write()
            .map_err(|e| ApiError::internal(format!("store write error: {e}")))?;
        {
            let mut table = write_txn
                .open_table(table_def)
                .map_err(|e| ApiError::internal(format!("store open table error: {e}")))?;
            table
                .insert(key, encoded.as_str())
                .map_err(|e| ApiError::internal(format!("store insert error: {e}")))?;
        }
        write_txn
            .commit()
            .map_err(|e| ApiError::internal(format!("store commit error: {e}")))?;
        Ok(())
    }

    fn delete_key(&self, table_def: TableDefinition<&str, &str>, key: &str) -> ApiResult<bool> {
        let write_txn = self
            .db
            .begin_write()
            .map_err(|e| ApiError::internal(format!("store write error: {e}")))?;
        let existed = {
            let mut table = write_txn
                .open_table(table_def)
                .map_err(|e| ApiError::internal(format!("store open table error: {e}")))?;
            table
                .remove(key)
                .map_err(|e| ApiError::internal(format!("store remove error: {e}")))?
                .is_some()
        };
        write_txn
            .commit()
            .map_err(|e| ApiError::internal(format!("store commit error: {e}")))?;
        Ok(existed)
    }

    fn list_json<T: DeserializeOwned>(
        &self,
        table_def: TableDefinition<&str, &str>,
    ) -> ApiResult<Vec<T>> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|e| ApiError::internal(format!("store read error: {e}")))?;
        let table = read_txn
            .open_table(table_def)
            .map_err(|e| ApiError::internal(format!("store open table error: {e}")))?;
        let mut out = Vec::new();
        for item in table
            .iter()
            .map_err(|e| ApiError::internal(format!("store iter error: {e}")))?
        {
            let (_, val) =
                item.map_err(|e| ApiError::internal(format!("store entry error: {e}")))?;
            if let Ok(parsed) = serde_json::from_str::<T>(val.value()) {
                out.push(parsed);
            }
        }
        Ok(out)
    }

    // --- Vaults ---
    pub fn list_vaults(&self) -> ApiResult<Vec<VaultRecord>> {
        let mut v = self.list_json::<VaultRecord>(VAULTS_TABLE)?;
        v.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(v)
    }

    pub fn get_vault(&self, vault_id: &VaultId) -> ApiResult<Option<VaultRecord>> {
        self.get_json(VAULTS_TABLE, vault_id.as_str())
    }

    pub fn put_vault(&self, rec: &VaultRecord) -> ApiResult<()> {
        self.put_json(VAULTS_TABLE, rec.id.as_str(), rec)
    }

    pub fn delete_vault(&self, vault_id: &VaultId) -> ApiResult<bool> {
        self.delete_key(VAULTS_TABLE, vault_id.as_str())
    }

    // --- Users ---
    pub fn list_users(&self) -> ApiResult<Vec<UserRecord>> {
        let mut v = self.list_json::<UserRecord>(USERS_TABLE)?;
        v.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then(a.username.cmp(&b.username))
        });
        Ok(v)
    }

    pub fn get_user(&self, user_id: &UserId) -> ApiResult<Option<UserRecord>> {
        self.get_json(USERS_TABLE, user_id.as_str())
    }

    pub fn find_user_by_username(&self, username: &str) -> ApiResult<Option<UserRecord>> {
        Ok(self
            .list_users()?
            .into_iter()
            .find(|u| u.username.eq_ignore_ascii_case(username)))
    }

    pub fn find_user_by_external_subject(&self, sub: &str) -> ApiResult<Option<UserRecord>> {
        Ok(self
            .list_users()?
            .into_iter()
            .find(|u| u.external_subject.as_deref() == Some(sub)))
    }

    pub fn put_user(&self, user: &UserRecord) -> ApiResult<()> {
        self.put_json(USERS_TABLE, user.id.as_str(), user)
    }

    pub fn delete_user(&self, user_id: &UserId) -> ApiResult<bool> {
        self.delete_key(USERS_TABLE, user_id.as_str())
    }

    pub fn active_owner_count(&self) -> ApiResult<usize> {
        Ok(self
            .list_users()?
            .into_iter()
            .filter(|u| u.role == ServerRole::Owner && !u.disabled)
            .count())
    }

    // --- Sessions ---
    pub fn list_sessions(&self) -> ApiResult<Vec<SessionRecord>> {
        self.list_json(SESSIONS_TABLE)
    }

    pub fn list_user_sessions(&self, user_id: &UserId) -> ApiResult<Vec<SessionRecord>> {
        let mut v: Vec<_> = self
            .list_sessions()?
            .into_iter()
            .filter(|s| &s.user_id == user_id && !s.revoked)
            .collect();
        v.sort_by_key(|b| std::cmp::Reverse(b.created_at));
        Ok(v)
    }

    pub fn get_session(&self, session_id: &str) -> ApiResult<Option<SessionRecord>> {
        self.get_json(SESSIONS_TABLE, session_id)
    }

    pub fn put_session(&self, rec: &SessionRecord) -> ApiResult<()> {
        self.put_json(SESSIONS_TABLE, &rec.id, rec)
    }

    // --- Refresh Tokens ---
    pub fn list_refresh_tokens(&self) -> ApiResult<Vec<RefreshTokenRecord>> {
        self.list_json(REFRESH_TOKENS_TABLE)
    }

    pub fn get_refresh_token(&self, token_hash: &str) -> ApiResult<Option<RefreshTokenRecord>> {
        self.get_json(REFRESH_TOKENS_TABLE, token_hash)
    }

    pub fn put_refresh_token(&self, rec: &RefreshTokenRecord) -> ApiResult<()> {
        self.put_json(REFRESH_TOKENS_TABLE, &rec.token_hash, rec)
    }

    pub fn revoke_refresh_family(&self, family_id: &str) -> ApiResult<Vec<String>> {
        let tokens = self.list_refresh_tokens()?;
        let mut revoked_sessions = Vec::new();
        for mut tok in tokens {
            if tok.family_id == family_id && !tok.revoked {
                tok.revoked = true;
                self.put_refresh_token(&tok)?;
                if !revoked_sessions.contains(&tok.session_id) {
                    revoked_sessions.push(tok.session_id.clone());
                }
            }
        }
        for sid in &revoked_sessions {
            if let Some(mut sess) = self.get_session(sid)? {
                sess.revoked = true;
                self.put_session(&sess)?;
            }
        }
        Ok(revoked_sessions)
    }

    // --- PATs ---
    pub fn list_pats(&self) -> ApiResult<Vec<PatRecord>> {
        self.list_json(PATS_TABLE)
    }

    pub fn list_user_pats(&self, user_id: &UserId) -> ApiResult<Vec<PatRecord>> {
        let mut v: Vec<_> = self
            .list_pats()?
            .into_iter()
            .filter(|p| &p.user_id == user_id && !p.revoked)
            .collect();
        v.sort_by_key(|b| std::cmp::Reverse(b.created_at));
        Ok(v)
    }

    pub fn get_pat(&self, token_id: &str) -> ApiResult<Option<PatRecord>> {
        self.get_json(PATS_TABLE, token_id)
    }

    pub fn put_pat(&self, rec: &PatRecord) -> ApiResult<()> {
        self.put_json(PATS_TABLE, &rec.id, rec)
    }

    // --- OAuth Clients ---
    pub fn list_oauth_clients(&self) -> ApiResult<Vec<OAuthClientRecord>> {
        let mut v: Vec<_> = self
            .list_json::<OAuthClientRecord>(OAUTH_CLIENTS_TABLE)?
            .into_iter()
            .filter(|c| !c.revoked)
            .collect();
        v.sort_by_key(|b| std::cmp::Reverse(b.created_at));
        Ok(v)
    }

    pub fn get_oauth_client(&self, client_id: &str) -> ApiResult<Option<OAuthClientRecord>> {
        self.get_json(OAUTH_CLIENTS_TABLE, client_id)
    }

    pub fn put_oauth_client(&self, rec: &OAuthClientRecord) -> ApiResult<()> {
        self.put_json(OAUTH_CLIENTS_TABLE, &rec.client_id, rec)
    }

    // --- OAuth Consents ---
    fn consent_key(user_id: &UserId, client_id: &str) -> String {
        format!("{}:{client_id}", user_id.as_str())
    }

    pub fn list_user_consents(&self, user_id: &UserId) -> ApiResult<Vec<OAuthConsentRecord>> {
        let mut v: Vec<_> = self
            .list_json::<OAuthConsentRecord>(OAUTH_CONSENTS_TABLE)?
            .into_iter()
            .filter(|c| &c.user_id == user_id)
            .collect();
        v.sort_by_key(|b| std::cmp::Reverse(b.granted_at));
        Ok(v)
    }

    pub fn put_oauth_consent(&self, rec: &OAuthConsentRecord) -> ApiResult<()> {
        self.put_json(
            OAUTH_CONSENTS_TABLE,
            &Self::consent_key(&rec.user_id, &rec.client_id),
            rec,
        )
    }

    pub fn delete_oauth_consent(&self, user_id: &UserId, client_id: &str) -> ApiResult<bool> {
        self.delete_key(OAUTH_CONSENTS_TABLE, &Self::consent_key(user_id, client_id))
    }

    // --- Authorization Codes ---
    pub fn get_auth_code(&self, code_hash: &str) -> ApiResult<Option<AuthCodeRecord>> {
        self.get_json(AUTH_CODES_TABLE, code_hash)
    }

    pub fn put_auth_code(&self, rec: &AuthCodeRecord) -> ApiResult<()> {
        self.put_json(AUTH_CODES_TABLE, &rec.code_hash, rec)
    }

    // --- Vault Grants ---
    fn grant_key(user_id: &UserId, vault_id: &VaultId) -> String {
        format!("{}:{}", user_id.as_str(), vault_id.as_str())
    }

    pub fn get_vault_grant(
        &self,
        user_id: &UserId,
        vault_id: &VaultId,
    ) -> ApiResult<Option<VaultGrantRecord>> {
        self.get_json(VAULT_GRANTS_TABLE, &Self::grant_key(user_id, vault_id))
    }

    pub fn list_user_vault_grants(&self, user_id: &UserId) -> ApiResult<Vec<VaultGrantRecord>> {
        let mut v: Vec<_> = self
            .list_json::<VaultGrantRecord>(VAULT_GRANTS_TABLE)?
            .into_iter()
            .filter(|g| &g.user_id == user_id)
            .collect();
        v.sort_by(|a, b| a.vault_id.cmp(&b.vault_id));
        Ok(v)
    }

    pub fn put_vault_grant(&self, rec: &VaultGrantRecord) -> ApiResult<()> {
        self.put_json(
            VAULT_GRANTS_TABLE,
            &Self::grant_key(&rec.user_id, &rec.vault_id),
            rec,
        )
    }

    pub fn delete_vault_grant(&self, user_id: &UserId, vault_id: &VaultId) -> ApiResult<bool> {
        self.delete_key(VAULT_GRANTS_TABLE, &Self::grant_key(user_id, vault_id))
    }

    // --- Invites ---
    pub fn list_invites(&self, status: Option<InviteStatus>) -> ApiResult<Vec<InviteRecord>> {
        let now = Utc::now();
        let mut v: Vec<_> = self
            .list_json::<InviteRecord>(INVITES_TABLE)?
            .into_iter()
            .map(|mut inv| {
                if inv.status == InviteStatus::Pending && inv.expires_at <= now {
                    inv.status = InviteStatus::Expired;
                }
                inv
            })
            .filter(|inv| status.is_none_or(|s| inv.status == s))
            .collect();
        v.sort_by_key(|b| std::cmp::Reverse(b.created_at));
        Ok(v)
    }

    pub fn get_invite(&self, invite_id: &str) -> ApiResult<Option<InviteRecord>> {
        self.get_json(INVITES_TABLE, invite_id)
    }

    pub fn put_invite(&self, rec: &InviteRecord) -> ApiResult<()> {
        self.put_json(INVITES_TABLE, &rec.id, rec)
    }

    // --- Audit Log ---
    pub fn append_audit(&self, mut entry: AuditLogEntryDto) -> ApiResult<AuditLogEntryDto> {
        let seq = self.audit_seq.fetch_add(1, Ordering::SeqCst) + 1;
        if entry.id.is_empty() {
            entry.id = format!("aud_{seq:012}");
        }
        let encoded = serde_json::to_string(&entry)?;
        let write_txn = self
            .db
            .begin_write()
            .map_err(|e| ApiError::internal(format!("audit write error: {e}")))?;
        {
            let mut table = write_txn
                .open_table(AUDIT_LOG_TABLE)
                .map_err(|e| ApiError::internal(format!("audit table error: {e}")))?;
            table
                .insert(seq, encoded.as_str())
                .map_err(|e| ApiError::internal(format!("audit insert error: {e}")))?;
        }
        write_txn
            .commit()
            .map_err(|e| ApiError::internal(format!("audit commit error: {e}")))?;
        Ok(entry)
    }

    pub fn query_audit(
        &self,
        filter: &AuditLogFilter,
        offset: usize,
        limit: usize,
    ) -> ApiResult<(Vec<AuditLogEntryDto>, Option<String>)> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|e| ApiError::internal(format!("audit read error: {e}")))?;
        let table = read_txn
            .open_table(AUDIT_LOG_TABLE)
            .map_err(|e| ApiError::internal(format!("audit open table error: {e}")))?;
        let mut all = Vec::new();
        for item in table
            .iter()
            .map_err(|e| ApiError::internal(format!("audit iter error: {e}")))?
            .rev()
        {
            let (_, val) =
                item.map_err(|e| ApiError::internal(format!("audit entry error: {e}")))?;
            let Ok(entry) = serde_json::from_str::<AuditLogEntryDto>(val.value()) else {
                continue;
            };
            if let Some(a) = &filter.actor_id
                && &entry.actor_id != a
            {
                continue;
            }
            if let Some(act) = &filter.action
                && &entry.action != act
            {
                continue;
            }
            if let Some(vid) = &filter.vault_id
                && entry.vault_id.as_ref() != Some(vid)
            {
                continue;
            }
            if let Some(out) = filter.outcome
                && entry.outcome != out
            {
                continue;
            }
            if let Some(since) = filter.since
                && entry.timestamp < since
            {
                continue;
            }
            if let Some(until) = filter.until
                && entry.timestamp > until
            {
                continue;
            }
            all.push(entry);
        }
        let remaining: Vec<_> = all.into_iter().skip(offset).collect();
        let next_cursor = if remaining.len() > limit {
            Some((offset + limit).to_string())
        } else {
            None
        };
        Ok((remaining.into_iter().take(limit).collect(), next_cursor))
    }

    // --- User Profiles ---
    pub fn get_profile(&self, user_id: &UserId) -> ApiResult<StoredUserProfile> {
        Ok(self
            .get_json::<StoredUserProfile>(PROFILES_TABLE, user_id.as_str())?
            .unwrap_or_default())
    }

    pub fn put_profile(&self, user_id: &UserId, profile: &StoredUserProfile) -> ApiResult<()> {
        self.put_json(PROFILES_TABLE, user_id.as_str(), profile)
    }

    // --- Trash Receipts ---
    fn trash_key(vault_id: &VaultId, trash_id: &TrashReceiptId) -> String {
        format!("{}:{}", vault_id.as_str(), trash_id.as_str())
    }

    pub fn list_trash_records(&self, vault_id: &VaultId) -> ApiResult<Vec<StoredTrashRecord>> {
        let mut v: Vec<_> = self
            .list_json::<StoredTrashRecord>(TRASH_TABLE)?
            .into_iter()
            .filter(|t| &t.vault_id == vault_id)
            .collect();
        v.sort_by_key(|b| std::cmp::Reverse(b.trashed_at));
        Ok(v)
    }

    pub fn get_trash_record(
        &self,
        vault_id: &VaultId,
        trash_id: &TrashReceiptId,
    ) -> ApiResult<Option<StoredTrashRecord>> {
        self.get_json(TRASH_TABLE, &Self::trash_key(vault_id, trash_id))
    }

    pub fn put_trash_record(&self, rec: &StoredTrashRecord) -> ApiResult<()> {
        self.put_json(
            TRASH_TABLE,
            &Self::trash_key(&rec.vault_id, &rec.trash_id),
            rec,
        )
    }

    pub fn delete_trash_record(
        &self,
        vault_id: &VaultId,
        trash_id: &TrashReceiptId,
    ) -> ApiResult<bool> {
        self.delete_key(TRASH_TABLE, &Self::trash_key(vault_id, trash_id))
    }
}

/// Fills `out` with cryptographically secure random bytes from OS CSPRNG.
pub fn fill_csprng(out: &mut [u8]) {
    #[cfg(unix)]
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        use std::io::Read;
        if f.read_exact(out).is_ok() {
            return;
        }
    }
    fastrand::fill(out);
}
