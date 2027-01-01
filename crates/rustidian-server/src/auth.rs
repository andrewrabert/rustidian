//! OAuth 2.1 AS/RS, EdDSA (`Ed25519`) JWT signing & verification, Personal Access Tokens,
//! Argon2id password hashing, RBAC/ACL enforcement, audit helpers, and live WS revocation bus.

use crate::{
    config::ServerConfig,
    error::{ApiError, ApiResult, ServerError},
    store::{PatRecord, ServerStore, SessionRecord, UserRecord, fill_csprng},
};
use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
};
use axum::http::{HeaderMap, header};
use base64::Engine as _;
use chrono::{Duration, Utc};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rustidian_protocol::{
    AuditActorKind, AuditLogEntryDto, AuditOutcome, AuthMode, JwkKey, JwksDocument, OAuthScope,
    PermissionRevokedReason, ProblemDetails, ServerRole, UserId, VaultId, VaultPermission,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Write,
    str::FromStr,
    sync::{Arc, RwLock},
};
use subtle::ConstantTimeEq;
use tokio::sync::broadcast;
use uuid::Uuid;

/// Target resource boundary used for RFC 8707 `aud` and RFC 9728 `WWW-Authenticate`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceKind {
    ApiV1,
    Mcp,
}

impl ResourceKind {
    #[must_use]
    pub fn resource_uri(self, base_url: &str) -> String {
        let base = base_url.trim_end_matches('/');
        match self {
            Self::ApiV1 => format!("{base}/v1"),
            Self::Mcp => format!("{base}/mcp"),
        }
    }

    #[must_use]
    pub fn metadata_uri(self, base_url: &str) -> String {
        let base = base_url.trim_end_matches('/');
        match self {
            Self::ApiV1 => format!("{base}/.well-known/oauth-protected-resource"),
            Self::Mcp => format!("{base}/.well-known/oauth-protected-resource/mcp"),
        }
    }
}

/// Authenticated caller context extracted per HTTP request or WS upgrade.
#[derive(Clone, Debug)]
pub struct AuthContext {
    pub user_id: UserId,
    pub username: String,
    pub display_name: String,
    pub email: Option<String>,
    pub role: ServerRole,
    pub scopes: Vec<OAuthScope>,
    pub vault_ids_allowlist: Option<Vec<VaultId>>,
    pub session_id: Option<String>,
    pub client_id: Option<String>,
    pub pat_id: Option<String>,
    pub actor_kind: AuditActorKind,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
}

impl AuthContext {
    #[must_use]
    pub fn local_synthetic() -> Self {
        Self {
            user_id: UserId::new("local"),
            username: "local".into(),
            display_name: "Local Owner".into(),
            email: None,
            role: ServerRole::Owner,
            scopes: OAuthScope::ALL.to_vec(),
            vault_ids_allowlist: None,
            session_id: None,
            client_id: None,
            pat_id: None,
            actor_kind: AuditActorKind::System,
            ip_address: None,
            user_agent: None,
        }
    }

    #[must_use]
    pub fn has_scope(&self, scope: OAuthScope) -> bool {
        self.scopes.contains(&scope)
    }
}

/// Mid-session authorization change event pushed to all open collab WebSockets.
#[derive(Clone, Debug)]
pub enum AuthRevocationEvent {
    UserRevoked {
        user_id: UserId,
        reason: PermissionRevokedReason,
        detail: String,
    },
    SessionRevoked {
        session_id: String,
        reason: PermissionRevokedReason,
        detail: String,
    },
    PatRevoked {
        pat_id: String,
        reason: PermissionRevokedReason,
        detail: String,
    },
    OAuthClientRevoked {
        client_id: String,
        user_id: Option<UserId>,
        reason: PermissionRevokedReason,
        detail: String,
    },
    VaultGrantChanged {
        user_id: UserId,
        vault_id: VaultId,
        new_permission: VaultPermission,
    },
    AdminDisconnectCollabSession {
        collab_session_id: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct JwtHeader {
    alg: String,
    typ: String,
    kid: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JwtClaims {
    pub iss: String,
    pub sub: String,
    pub aud: JwtAudience,
    pub exp: i64,
    pub iat: i64,
    #[serde(default)]
    pub nbf: Option<i64>,
    pub jti: String,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub scp: Option<Vec<String>>,
    #[serde(default)]
    pub sid: Option<String>,
    #[serde(default)]
    pub client_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum JwtAudience {
    One(String),
    Many(Vec<String>),
}

impl JwtAudience {
    #[must_use]
    pub fn contains(&self, expected: &str) -> bool {
        let exp = expected.trim_end_matches('/');
        match self {
            Self::One(s) => s.trim_end_matches('/') == exp,
            Self::Many(list) => list.iter().any(|s| s.trim_end_matches('/') == exp),
        }
    }
}

/// Short-lived (30 s) single-use WebSocket auth ticket for browser clients.
#[derive(Clone, Debug)]
struct WsTicket {
    ctx: AuthContext,
    expires_at: chrono::DateTime<Utc>,
}

/// Central authentication, token, RBAC/ACL, and audit service.
pub struct AuthService {
    config: ServerConfig,
    store: Arc<ServerStore>,
    signing_key: SigningKey,
    verifying_key: VerifyingKey,
    kid: String,
    revocation_tx: broadcast::Sender<AuthRevocationEvent>,
    ws_tickets: RwLock<HashMap<String, WsTicket>>,
    mcp_dispatch_tickets: RwLock<HashMap<String, AuthContext>>,
    csrf_tokens: RwLock<HashMap<String, chrono::DateTime<Utc>>>,
    external_jwks_cache: RwLock<Option<(JwksDocument, chrono::DateTime<Utc>)>>,
}

impl AuthService {
    /// Initializes `AuthService`, loading/generating the Ed25519 signing keypair and
    /// bootstrapping any configured initial owner user + PAT file.
    pub fn new(config: ServerConfig, store: Arc<ServerStore>) -> Result<Self, ServerError> {
        let persisted = store.load_or_create_signing_key()?;
        let seed_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(&persisted.secret_b64)
            .map_err(|e| ServerError(format!("invalid signing key seed: {e}")))?;
        let seed: [u8; 32] = seed_bytes
            .try_into()
            .map_err(|_| ServerError("signing key seed must be 32 bytes".into()))?;
        let signing_key = SigningKey::from_bytes(&seed);
        let verifying_key = signing_key.verifying_key();
        let (revocation_tx, _) = broadcast::channel(512);

        let svc = Self {
            config,
            store,
            signing_key,
            verifying_key,
            kid: persisted.kid,
            revocation_tx,
            ws_tickets: RwLock::new(HashMap::new()),
            mcp_dispatch_tickets: RwLock::new(HashMap::new()),
            csrf_tokens: RwLock::new(HashMap::new()),
            external_jwks_cache: RwLock::new(None),
        };
        svc.bootstrap_owner_if_configured()?;
        Ok(svc)
    }

    fn bootstrap_owner_if_configured(&self) -> Result<(), ServerError> {
        let Some((username, password)) = self.config.bootstrap_owner.as_ref() else {
            return Ok(());
        };
        let existing = self
            .store
            .find_user_by_username(username)
            .map_err(|e| ServerError(e.problem.to_string()))?;
        let owner = if let Some(u) = existing {
            u
        } else {
            let now = Utc::now();
            let hash = hash_password(password)
                .map_err(|e| ServerError(format!("hash bootstrap owner password: {e}")))?;
            let user = UserRecord {
                id: UserId::new(format!(
                    "usr_{}",
                    &Uuid::new_v4().simple().to_string()[..12]
                )),
                username: username.clone(),
                display_name: username.clone(),
                email: None,
                external_subject: None,
                role: ServerRole::Owner,
                disabled: false,
                password_hash: Some(hash),
                created_at: now,
                updated_at: now,
                last_login_at: None,
            };
            self.store
                .put_user(&user)
                .map_err(|e| ServerError(e.problem.to_string()))?;
            user
        };

        if let Some(pat_file) = self.config.bootstrap_owner_pat_file.as_ref()
            && !pat_file.exists()
        {
            let (_, plaintext) = self
                .create_pat(
                    &owner.id,
                    "bootstrap-owner".into(),
                    OAuthScope::ALL.to_vec(),
                    None,
                    None,
                )
                .map_err(|e| ServerError(e.problem.to_string()))?;
            if let Some(parent) = pat_file.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut tmp = tempfile::NamedTempFile::new_in(
                pat_file
                    .parent()
                    .unwrap_or_else(|| std::path::Path::new(".")),
            )?;
            tmp.write_all(plaintext.as_bytes())?;
            tmp.write_all(b"\n")?;
            tmp.as_file().sync_all()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o600));
            }
            tmp.persist(pat_file)
                .map_err(|e| ServerError(format!("persist bootstrap PAT file: {}", e.error)))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(pat_file, fs::Permissions::from_mode(0o600));
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn auth_mode(&self) -> AuthMode {
        self.config.auth_mode
    }

    #[must_use]
    pub fn subscribe_revocations(&self) -> broadcast::Receiver<AuthRevocationEvent> {
        self.revocation_tx.subscribe()
    }

    pub fn broadcast_revocation(&self, event: AuthRevocationEvent) {
        let _ = self.revocation_tx.send(event);
    }

    /// Returns `501 auth_disabled` when `auth_mode == AuthMode::None`.
    pub fn require_auth_enabled(&self) -> ApiResult<()> {
        if self.config.auth_mode == AuthMode::None {
            return Err(ApiError::auth_disabled(
                "Authentication is disabled on this server (auth_mode=none).",
            ));
        }
        Ok(())
    }

    /// Returns `501 auth_disabled` in `none`, or `501 capability_unsupported` in `oauth2-external`.
    pub fn require_embedded_oauth(&self) -> ApiResult<()> {
        match self.config.auth_mode {
            AuthMode::None => Err(ApiError::auth_disabled(
                "OAuth 2.1 authorization server is disabled when auth_mode=none.",
            )),
            AuthMode::OAuth2External => Err(ApiError::capability_unsupported(
                "Embedded OAuth 2.1 endpoints are disabled when auth_mode=oauth2-external.",
            )),
            AuthMode::OAuth2Embedded => Ok(()),
        }
    }

    /// Returns the public Ed25519 JWKS document (`GET /.well-known/jwks.json`).
    #[must_use]
    pub fn jwks(&self) -> JwksDocument {
        let x =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(self.verifying_key.as_bytes());
        JwksDocument {
            keys: vec![JwkKey {
                kty: "OKP".into(),
                kid: self.kid.clone(),
                use_field: "sig".into(),
                alg: "EdDSA".into(),
                crv: Some("Ed25519".into()),
                x: Some(x),
                y: None,
                n: None,
                e: None,
            }],
        }
    }

    /// Issues an EdDSA (`Ed25519`) signed JWT access token bound to `resource`.
    pub fn issue_access_token(
        &self,
        user_id: &UserId,
        scopes: &[OAuthScope],
        resource: &str,
        session_id: Option<&str>,
        client_id: Option<&str>,
    ) -> ApiResult<(String, u64)> {
        let now = Utc::now().timestamp();
        let ttl = self.config.access_token_ttl_secs;
        let scope_str = scopes
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let header = JwtHeader {
            alg: "EdDSA".into(),
            typ: "JWT".into(),
            kid: self.kid.clone(),
        };
        let claims = JwtClaims {
            iss: self.config.effective_base_url(),
            sub: user_id.as_str().to_owned(),
            aud: JwtAudience::One(resource.to_owned()),
            exp: now + ttl as i64,
            iat: now,
            nbf: Some(now),
            jti: format!("jti_{}", Uuid::new_v4().simple()),
            scope: Some(scope_str),
            scp: None,
            sid: session_id.map(ToOwned::to_owned),
            client_id: client_id.map(ToOwned::to_owned),
        };
        let h_b64 =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header)?);
        let p_b64 =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?);
        let signing_input = format!("{h_b64}.{p_b64}");
        let sig: Signature = self.signing_key.sign(signing_input.as_bytes());
        let s_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sig.to_bytes());
        Ok((format!("{signing_input}.{s_b64}"), ttl))
    }

    /// Creates and persists a Personal Access Token (`rstd_pat_<8-char>_<secret>`).
    pub fn create_pat(
        &self,
        user_id: &UserId,
        name: String,
        scopes: Vec<OAuthScope>,
        vault_ids: Option<Vec<VaultId>>,
        expires_in_days: Option<u32>,
    ) -> ApiResult<(PatRecord, String)> {
        let mut prefix_bytes = [0u8; 4];
        let mut secret_bytes = [0u8; 32];
        fill_csprng(&mut prefix_bytes);
        fill_csprng(&mut secret_bytes);
        let prefix = format!(
            "{:02x}{:02x}{:02x}{:02x}",
            prefix_bytes[0], prefix_bytes[1], prefix_bytes[2], prefix_bytes[3]
        );
        let secret = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(secret_bytes);
        let plaintext = format!("rstd_pat_{prefix}_{secret}");
        let secret_hash = sha256_hex_str(&secret);
        let now = Utc::now();
        let expires_at = expires_in_days.map(|d| now + Duration::days(i64::from(d)));
        let rec = PatRecord {
            id: format!("pat_{}", &Uuid::new_v4().simple().to_string()[..12]),
            user_id: user_id.clone(),
            name,
            prefix: format!("rstd_pat_{prefix}"),
            secret_hash,
            scopes,
            vault_ids,
            created_at: now,
            last_used_at: None,
            expires_at,
            revoked: false,
        };
        self.store.put_pat(&rec)?;
        Ok((rec, plaintext))
    }

    /// Issues a short-lived (30s) single-use CSRF token for `/oauth/authorize`.
    pub fn issue_csrf_token(&self) -> String {
        let mut raw = [0u8; 24];
        fill_csprng(&mut raw);
        let tok = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
        let mut map = self.csrf_tokens.write().unwrap_or_else(|e| e.into_inner());
        let now = Utc::now();
        map.retain(|_, exp| *exp > now);
        map.insert(tok.clone(), now + Duration::minutes(10));
        tok
    }

    /// Consumes and verifies a CSRF token from `/oauth/authorize` POST.
    pub fn consume_csrf_token(&self, token: &str) -> bool {
        let mut map = self.csrf_tokens.write().unwrap_or_else(|e| e.into_inner());
        let now = Utc::now();
        map.retain(|_, exp| *exp > now);
        map.remove(token).is_some()
    }

    /// Issues a single-use 30 s WS authentication ticket for browser clients.
    pub fn issue_ws_ticket(&self, ctx: AuthContext) -> String {
        let mut raw = [0u8; 24];
        fill_csprng(&mut raw);
        let ticket = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
        let mut map = self.ws_tickets.write().unwrap_or_else(|e| e.into_inner());
        let now = Utc::now();
        map.retain(|_, t| t.expires_at > now);
        map.insert(
            ticket.clone(),
            WsTicket {
                ctx,
                expires_at: now + Duration::seconds(30),
            },
        );
        ticket
    }

    /// Redeems a single-use WS ticket from `Sec-WebSocket-Protocol: rustidian.auth.<ticket>`.
    pub fn consume_ws_ticket(&self, ticket: &str) -> Option<AuthContext> {
        let mut map = self.ws_tickets.write().unwrap_or_else(|e| e.into_inner());
        let now = Utc::now();
        map.retain(|_, t| t.expires_at > now);
        map.remove(ticket).map(|t| t.ctx)
    }

    /// Issues a single-use process-private internal dispatch ticket for forwarding an already
    /// authenticated MCP `AuthContext` (whose OAuth JWT carries `aud = <base>/mcp`) into the
    /// internal `/v1/*` Axum router without weakening external `aud` validation.
    pub fn issue_mcp_dispatch_ticket(&self, ctx: AuthContext) -> String {
        let mut raw = [0u8; 32];
        fill_csprng(&mut raw);
        let token = format!(
            "rstd_mcp_internal_{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
        );
        self.mcp_dispatch_tickets
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(token.clone(), ctx);
        token
    }

    /// Revokes an unused internal MCP dispatch ticket (called by RAII drop guard on `/v1/health` etc.).
    pub fn revoke_mcp_dispatch_ticket(&self, token: &str) {
        self.mcp_dispatch_tickets
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(token);
    }

    /// Builds a RFC 9728 `WWW-Authenticate` header for `401` or `403 insufficient_scope`.
    #[must_use]
    pub fn www_authenticate_header(
        &self,
        resource: ResourceKind,
        error: Option<&str>,
        error_description: Option<&str>,
        scopes: &[OAuthScope],
    ) -> String {
        let base = self.config.effective_base_url();
        let meta = resource.metadata_uri(&base);
        let mut parts = vec![
            r#"Bearer realm="rustidian""#.to_owned(),
            format!(r#"resource_metadata="{meta}""#),
        ];
        if let Some(err) = error {
            parts.push(format!(r#"error="{err}""#));
        }
        if let Some(desc) = error_description {
            let safe = desc.replace('"', "'");
            parts.push(format!(r#"error_description="{safe}""#));
        }
        if !scopes.is_empty() {
            let scope_str = scopes
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            parts.push(format!(r#"scope="{scope_str}""#));
        }
        parts.join(", ")
    }

    /// Authenticates an incoming HTTP request according to `auth_mode`.
    pub async fn authenticate(
        &self,
        headers: &HeaderMap,
        resource: ResourceKind,
    ) -> ApiResult<AuthContext> {
        let ip_address = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(',').next())
            .map(|s| s.trim().to_owned());
        let user_agent = headers
            .get(header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);

        if self.config.auth_mode == AuthMode::None {
            let mut ctx = AuthContext::local_synthetic();
            ctx.ip_address = ip_address;
            ctx.user_agent = user_agent;
            return Ok(ctx);
        }

        let auth_header = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| {
                let default_scopes = &[OAuthScope::VaultsRead, OAuthScope::NotesRead];
                ApiError::unauthorized("Provide a valid OAuth 2.1 Bearer token or PAT.")
                    .with_www_authenticate(self.www_authenticate_header(
                        resource,
                        None,
                        None,
                        default_scopes,
                    ))
            })?;

        let token = auth_header
            .strip_prefix("Bearer ")
            .or_else(|| auth_header.strip_prefix("bearer "))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ApiError::unauthorized("Authorization header must use Bearer scheme.")
                    .with_www_authenticate(self.www_authenticate_header(
                        resource,
                        Some("invalid_token"),
                        Some("Malformed Bearer authorization header"),
                        &[],
                    ))
            })?;

        if token.starts_with("rstd_mcp_internal_") {
            if let Some(ctx) = self
                .mcp_dispatch_tickets
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .remove(token)
            {
                return Ok(ctx);
            }
            return Err(
                ApiError::unauthorized("Invalid or expired internal dispatch token.")
                    .with_www_authenticate(self.www_authenticate_header(
                        resource,
                        Some("invalid_token"),
                        Some("Invalid or expired internal dispatch token"),
                        &[],
                    )),
            );
        }

        if token.starts_with("rstd_pat_") {
            self.verify_pat(token, resource, ip_address, user_agent)
        } else {
            self.verify_jwt(token, resource, ip_address, user_agent)
                .await
        }
    }

    fn verify_pat(
        &self,
        token: &str,
        resource: ResourceKind,
        ip_address: Option<String>,
        user_agent: Option<String>,
    ) -> ApiResult<AuthContext> {
        let invalid = |desc: &str| {
            ApiError::unauthorized(desc).with_www_authenticate(self.www_authenticate_header(
                resource,
                Some("invalid_token"),
                Some(desc),
                &[],
            ))
        };

        let rest = token
            .strip_prefix("rstd_pat_")
            .ok_or_else(|| invalid("Invalid PAT format"))?;
        let (prefix_part, secret_part) = rest
            .split_once('_')
            .ok_or_else(|| invalid("Invalid PAT format"))?;
        let full_prefix = format!("rstd_pat_{prefix_part}");
        let presented_hash = sha256_hex_str(secret_part);

        let pats = self.store.list_pats()?;
        let mut matched: Option<PatRecord> = None;
        for pat in pats {
            if pat.prefix == full_prefix
                && !pat.revoked
                && constant_time_eq(pat.secret_hash.as_bytes(), presented_hash.as_bytes())
            {
                matched = Some(pat);
                break;
            }
        }
        let mut pat =
            matched.ok_or_else(|| invalid("Personal access token is invalid or revoked"))?;

        let now = Utc::now();
        if let Some(exp) = pat.expires_at
            && exp <= now
        {
            return Err(invalid("Personal access token has expired"));
        }

        let user = self
            .store
            .get_user(&pat.user_id)?
            .ok_or_else(|| invalid("Token owner no longer exists"))?;
        if user.disabled {
            return Err(invalid("Account is disabled"));
        }

        pat.last_used_at = Some(now);
        let _ = self.store.put_pat(&pat);

        Ok(AuthContext {
            user_id: user.id,
            username: user.username,
            display_name: user.display_name,
            email: user.email,
            role: user.role,
            scopes: pat.scopes,
            vault_ids_allowlist: pat.vault_ids,
            session_id: None,
            client_id: None,
            pat_id: Some(pat.id),
            actor_kind: AuditActorKind::Pat,
            ip_address,
            user_agent,
        })
    }

    async fn verify_jwt(
        &self,
        token: &str,
        resource: ResourceKind,
        ip_address: Option<String>,
        user_agent: Option<String>,
    ) -> ApiResult<AuthContext> {
        let invalid = |desc: &str| {
            ApiError::unauthorized(desc).with_www_authenticate(self.www_authenticate_header(
                resource,
                Some("invalid_token"),
                Some(desc),
                &[],
            ))
        };

        let mut parts = token.split('.');
        let (Some(h_b64), Some(p_b64), Some(s_b64), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(invalid("Malformed JWT"));
        };

        let header_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(h_b64)
            .map_err(|_| invalid("Malformed JWT header"))?;
        let header: JwtHeader = serde_json::from_slice(&header_bytes)
            .map_err(|_| invalid("Invalid JWT header JSON"))?;

        // Strictly reject `none` and symmetric HMAC algorithms.
        if header.alg != "EdDSA" {
            return Err(invalid("Unsupported JWT signature algorithm"));
        }

        let payload_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(p_b64)
            .map_err(|_| invalid("Malformed JWT payload"))?;
        let claims: JwtClaims =
            serde_json::from_slice(&payload_bytes).map_err(|_| invalid("Invalid JWT claims"))?;

        let sig_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(s_b64)
            .map_err(|_| invalid("Malformed JWT signature"))?;
        let sig_arr: [u8; 64] = sig_bytes
            .try_into()
            .map_err(|_| invalid("Invalid Ed25519 signature length"))?;
        let signature = Signature::from_bytes(&sig_arr);
        let signing_input = format!("{h_b64}.{p_b64}");

        let verifying_key = match self.config.auth_mode {
            AuthMode::OAuth2Embedded => {
                if header.kid != self.kid {
                    return Err(invalid("Unknown JWT key ID"));
                }
                self.verifying_key
            }
            AuthMode::OAuth2External => self
                .resolve_external_ed25519_key(&header.kid)
                .await
                .map_err(|_| invalid("Unable to verify token against external JWKS"))?,
            AuthMode::None => return Err(invalid("Auth disabled")),
        };

        verifying_key
            .verify(signing_input.as_bytes(), &signature)
            .map_err(|_| invalid("JWT signature verification failed"))?;

        // Check issuer
        let expected_iss = match self.config.auth_mode {
            AuthMode::OAuth2Embedded => self.config.effective_base_url(),
            AuthMode::OAuth2External => self
                .config
                .external_idp_issuer
                .clone()
                .unwrap_or_default()
                .trim_end_matches('/')
                .to_owned(),
            AuthMode::None => String::new(),
        };
        if claims.iss.trim_end_matches('/') != expected_iss.trim_end_matches('/') {
            return Err(invalid("JWT issuer mismatch"));
        }

        // Check RFC 8707 audience
        let expected_aud = resource.resource_uri(&self.config.effective_base_url());
        if !claims.aud.contains(&expected_aud) {
            return Err(invalid("Access token audience mismatch"));
        }

        // Check temporal validity (60s clock skew)
        let now = Utc::now().timestamp();
        const SKEW: i64 = 60;
        if claims.exp + SKEW < now {
            return Err(invalid("Access token expired"));
        }
        if let Some(nbf) = claims.nbf
            && nbf - SKEW > now
        {
            return Err(invalid("Access token not yet valid"));
        }
        if claims.iat - SKEW > now {
            return Err(invalid("Access token issued in the future"));
        }

        // Check active session and OAuth client if embedded
        if let Some(sid) = claims.sid.as_deref() {
            if let Some(mut sess) = self.store.get_session(sid)? {
                if sess.revoked {
                    return Err(invalid("Session has been revoked"));
                }
                sess.last_seen_at = Utc::now();
                let _ = self.store.put_session(&sess);
            } else {
                return Err(invalid("Session not found"));
            }
        }
        if let Some(cid) = claims.client_id.as_deref()
            && let Some(client) = self.store.get_oauth_client(cid)?
            && client.revoked
        {
            return Err(invalid("OAuth client has been revoked"));
        }

        // Resolve local user record
        let user = match self.config.auth_mode {
            AuthMode::OAuth2Embedded => self.store.get_user(&UserId::new(claims.sub.clone()))?,
            AuthMode::OAuth2External => self
                .store
                .find_user_by_external_subject(&claims.sub)?
                .or(self.store.get_user(&UserId::new(claims.sub.clone()))?),
            AuthMode::None => None,
        }
        .ok_or_else(|| invalid("Token subject is not mapped to an active user"))?;

        if user.disabled {
            return Err(invalid("Account is disabled"));
        }

        // Parse scopes from `scope` string or `scp` array
        let mut scopes = Vec::new();
        if let Some(scope_str) = claims.scope.as_deref() {
            for tok in scope_str.split_whitespace() {
                if let Ok(sc) = OAuthScope::from_str(tok)
                    && !scopes.contains(&sc)
                {
                    scopes.push(sc);
                }
            }
        }
        if let Some(scp_arr) = claims.scp {
            for tok in scp_arr {
                if let Ok(sc) = OAuthScope::from_str(&tok)
                    && !scopes.contains(&sc)
                {
                    scopes.push(sc);
                }
            }
        }

        Ok(AuthContext {
            user_id: user.id,
            username: user.username,
            display_name: user.display_name,
            email: user.email,
            role: user.role,
            scopes,
            vault_ids_allowlist: None,
            session_id: claims.sid,
            client_id: claims.client_id,
            pat_id: None,
            actor_kind: AuditActorKind::OAuthClient,
            ip_address,
            user_agent,
        })
    }

    async fn resolve_external_ed25519_key(&self, kid: &str) -> Result<VerifyingKey, String> {
        let jwks = {
            let cached = self
                .external_jwks_cache
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some((doc, exp)) = cached
                && exp > Utc::now()
            {
                Some(doc)
            } else {
                None
            }
        };
        let doc = if let Some(d) = jwks {
            d
        } else {
            let uri = self
                .config
                .external_idp_jwks_uri
                .clone()
                .ok_or_else(|| "external_idp_jwks_uri not configured".to_owned())?;
            let resp = reqwest::Client::new()
                .get(&uri)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let fetched: JwksDocument = resp.json().await.map_err(|e| e.to_string())?;
            *self
                .external_jwks_cache
                .write()
                .unwrap_or_else(|e| e.into_inner()) =
                Some((fetched.clone(), Utc::now() + Duration::minutes(5)));
            fetched
        };

        let key = doc
            .keys
            .iter()
            .find(|k| k.kid == kid && k.kty == "OKP" && k.crv.as_deref() == Some("Ed25519"))
            .ok_or_else(|| format!("JWKS key '{kid}' not found"))?;
        let x = key.x.as_deref().ok_or_else(|| "missing JWK x".to_owned())?;
        let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(x)
            .map_err(|e| e.to_string())?;
        let arr: [u8; 32] = raw
            .try_into()
            .map_err(|_| "invalid Ed25519 public key length".to_owned())?;
        VerifyingKey::from_bytes(&arr).map_err(|e| e.to_string())
    }

    /// Checks that `ctx` carries `scope`; returns `403 insufficient_scope` with
    /// `WWW-Authenticate: Bearer ..., error="insufficient_scope", scope="..."`.
    pub fn require_scope(
        &self,
        ctx: &AuthContext,
        scope: OAuthScope,
        resource: ResourceKind,
    ) -> ApiResult<()> {
        if self.config.auth_mode == AuthMode::None {
            return Ok(());
        }
        if ctx.has_scope(scope) {
            return Ok(());
        }
        let problem = ProblemDetails::insufficient_scope(
            format!("This operation requires scope '{}'.", scope.as_str()),
            vec![scope],
        );
        Err(
            ApiError::new(problem).with_www_authenticate(self.www_authenticate_header(
                resource,
                Some("insufficient_scope"),
                None,
                &[scope],
            )),
        )
    }

    /// Checks server admin role (`owner` or `admin`).
    pub fn require_admin(&self, ctx: &AuthContext) -> ApiResult<()> {
        if !ctx.role.is_admin() {
            return Err(ApiError::forbidden(
                "Administrator privileges are required for this operation.",
            ));
        }
        Ok(())
    }

    /// Computes effective `VaultPermission` for `(user, vault)`.
    pub fn effective_vault_permission(
        &self,
        user_role: ServerRole,
        user_id: &UserId,
        vault_id: &VaultId,
        vault_default_permission: VaultPermission,
        pat_vault_ids: Option<&[VaultId]>,
    ) -> ApiResult<VaultPermission> {
        if self.config.auth_mode == AuthMode::None {
            return Ok(VaultPermission::Admin);
        }
        if let Some(allowlist) = pat_vault_ids
            && !allowlist.contains(vault_id)
        {
            return Ok(VaultPermission::None);
        }
        let base = match user_role {
            ServerRole::Owner => VaultPermission::Admin,
            ServerRole::Admin => {
                if let Some(grant) = self.store.get_vault_grant(user_id, vault_id)? {
                    grant.permission
                } else {
                    VaultPermission::Admin
                }
            }
            ServerRole::Member => {
                if let Some(grant) = self.store.get_vault_grant(user_id, vault_id)? {
                    grant.permission
                } else {
                    vault_default_permission
                }
            }
            ServerRole::Viewer => {
                let raw = if let Some(grant) = self.store.get_vault_grant(user_id, vault_id)? {
                    grant.permission
                } else {
                    vault_default_permission
                };
                // Viewers are strictly capped at Read.
                if raw >= VaultPermission::Read {
                    VaultPermission::Read
                } else {
                    VaultPermission::None
                }
            }
        };
        Ok(base)
    }

    /// Enforces scope, PAT vault allowlist, `ServerRole`, and per-vault `VaultPermission`.
    ///
    /// Returns `404 Not Found` (vault existence privacy) when effective permission is `None`
    /// and caller is not an admin. Returns `403 Forbidden` (without `insufficient_scope`)
    /// when effective permission is lower than `required`.
    pub fn authorize_vault(
        &self,
        ctx: &AuthContext,
        vault_id: &VaultId,
        vault_default_permission: VaultPermission,
        required_perm: VaultPermission,
        required_scope: OAuthScope,
        resource: ResourceKind,
    ) -> ApiResult<VaultPermission> {
        self.require_scope(ctx, required_scope, resource)?;
        let effective = self.effective_vault_permission(
            ctx.role,
            &ctx.user_id,
            vault_id,
            vault_default_permission,
            ctx.vault_ids_allowlist.as_deref(),
        )?;

        if effective == VaultPermission::None {
            let is_admin_scoped = ctx.role.is_admin()
                && (ctx.has_scope(OAuthScope::AdminServer)
                    || ctx.has_scope(OAuthScope::AdminUsers));
            if is_admin_scoped {
                return Err(ApiError::forbidden(format!(
                    "Access denied to vault '{}'.",
                    vault_id.as_str()
                )));
            }
            return Err(ApiError::not_found(format!(
                "Vault '{}' not found.",
                vault_id.as_str()
            )));
        }

        if effective < required_perm {
            return Err(ApiError::forbidden(format!(
                "Insufficient vault permission on '{}': requires {:?}, effective {:?}.",
                vault_id.as_str(),
                required_perm,
                effective
            )));
        }
        Ok(effective)
    }

    /// Computes effective vault permissions across all vaults for a user.
    pub fn all_vault_permissions(
        &self,
        ctx: &AuthContext,
    ) -> ApiResult<BTreeMap<VaultId, VaultPermission>> {
        let vaults = self.store.list_vaults()?;
        let mut map = BTreeMap::new();
        for v in vaults {
            let perm = self.effective_vault_permission(
                ctx.role,
                &ctx.user_id,
                &v.id,
                v.default_permission,
                ctx.vault_ids_allowlist.as_deref(),
            )?;
            if perm != VaultPermission::None {
                map.insert(v.id, perm);
            }
        }
        Ok(map)
    }

    /// Creates a new persisted session record.
    pub fn create_session(
        &self,
        user_id: &UserId,
        client_id: Option<String>,
        client_name: Option<String>,
        ip_address: Option<String>,
        user_agent: Option<String>,
    ) -> ApiResult<SessionRecord> {
        let now = Utc::now();
        let rec = SessionRecord {
            id: format!("ses_{}", &Uuid::new_v4().simple().to_string()[..16]),
            user_id: user_id.clone(),
            client_id,
            client_name,
            user_agent,
            ip_address,
            created_at: now,
            last_seen_at: now,
            expires_at: Some(now + Duration::days(self.config.refresh_token_abs_ttl_days)),
            revoked: false,
        };
        self.store.put_session(&rec)?;
        Ok(rec)
    }

    /// Appends a structured audit log entry.
    pub fn record_audit(
        &self,
        ctx: Option<&AuthContext>,
        action: impl Into<String>,
        outcome: AuditOutcome,
        vault_id: Option<VaultId>,
        resource: Option<String>,
        details: BTreeMap<String, serde_json::Value>,
    ) {
        let entry = AuditLogEntryDto {
            id: String::new(),
            timestamp: Utc::now(),
            actor_id: ctx
                .map(|c| c.user_id.as_str().to_owned())
                .unwrap_or_else(|| "anonymous".into()),
            actor_kind: Some(ctx.map_or(AuditActorKind::Anonymous, |c| c.actor_kind)),
            action: action.into(),
            vault_id,
            resource,
            outcome,
            ip_address: ctx.and_then(|c| c.ip_address.clone()),
            details,
        };
        let _ = self.store.append_audit(entry);
    }
}

/// Hashes a plaintext password using Argon2id with a CSPRNG salt.
pub fn hash_password(password: &str) -> Result<String, String> {
    let mut salt_bytes = [0u8; 16];
    fill_csprng(&mut salt_bytes);
    let salt = SaltString::encode_b64(&salt_bytes).map_err(|e| e.to_string())?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| e.to_string())
}

/// Verifies a plaintext password against an Argon2id PHC string.
#[must_use]
pub fn verify_password(password: &str, hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

/// Computes lowercase hex SHA-256 of a UTF-8 string.
#[must_use]
pub fn sha256_hex_str(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Constant-time PKCE `S256` verification: `BASE64URL_NO_PAD(SHA256(verifier)) == challenge`.
#[must_use]
pub fn verify_pkce_s256(code_verifier: &str, expected_challenge: &str) -> bool {
    if code_verifier.len() < 43 || code_verifier.len() > 128 {
        return false;
    }
    let digest = Sha256::digest(code_verifier.as_bytes());
    let computed = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);
    constant_time_eq(computed.as_bytes(), expected_challenge.as_bytes())
}

/// Constant-time byte-slice comparison using `subtle`.
#[must_use]
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    bool::from(a.ct_eq(b))
}

/// Generates a URL-safe random secret token with `num_bytes` of CSPRNG entropy.
#[must_use]
pub fn random_token(num_bytes: usize) -> String {
    let mut buf = vec![0u8; num_bytes];
    fill_csprng(&mut buf);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf)
}
