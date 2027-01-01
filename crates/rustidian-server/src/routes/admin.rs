//! Server administration endpoints (`/v1/admin/*`).

use crate::{
    auth::{AuthRevocationEvent, ResourceKind, hash_password, random_token, sha256_hex_str},
    error::{ApiError, ApiResult},
    state::AppState,
    store::{InviteRecord, UserRecord, VaultGrantRecord},
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use chrono::{DateTime, Duration, Utc};
use rustidian_protocol::{
    AdminCollabSessionDto, AdminCreateUserRequest, AdminCreateUserResponse, AdminInviteDto,
    AdminOAuthClientDto, AdminResetPasswordRequest, AdminResetPasswordResponse,
    AdminUpdateUserRequest, AdminUserDto, AdminVaultGrantDto, AuditLogEntryDto, AuditLogFilter,
    AuditOutcome, CreateInviteRequest, CreateInviteResponse, InviteStatus, OAuthScope,
    PaginatedResponse, PermissionRevokedReason, ServerRole, SetVaultGrantRequest, UserId, VaultId,
    VaultPermission,
};
use serde::Deserialize;
use std::{collections::BTreeMap, sync::Arc};
use uuid::Uuid;

fn user_to_dto(u: UserRecord) -> AdminUserDto {
    AdminUserDto {
        id: u.id,
        username: u.username,
        display_name: u.display_name,
        email: u.email,
        external_subject: u.external_subject,
        role: u.role,
        disabled: u.disabled,
        created_at: u.created_at,
        last_login_at: u.last_login_at,
    }
}

fn invite_to_dto(inv: InviteRecord) -> AdminInviteDto {
    AdminInviteDto {
        id: inv.id,
        email: inv.email,
        role: inv.role,
        vault_grants: inv.vault_grants,
        created_by: inv.created_by,
        created_at: inv.created_at,
        expires_at: inv.expires_at,
        redeemed_by: inv.redeemed_by,
        status: inv.status,
    }
}

#[derive(Deserialize, Default)]
pub struct ListUsersQuery {
    pub q: Option<String>,
    pub role: Option<ServerRole>,
    pub disabled: Option<bool>,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

pub async fn list_users(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<ListUsersQuery>,
) -> ApiResult<Json<PaginatedResponse<AdminUserDto>>> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::AdminUsers, ResourceKind::ApiV1)?;
    state.auth.require_admin(&ctx)?;

    let needle = q.q.as_deref().map(str::to_ascii_lowercase);
    let filtered: Vec<AdminUserDto> = state
        .store
        .list_users()?
        .into_iter()
        .filter(|u| q.role.is_none_or(|r| u.role == r))
        .filter(|u| q.disabled.is_none_or(|d| u.disabled == d))
        .filter(|u| {
            needle.as_ref().is_none_or(|n| {
                u.username.to_ascii_lowercase().contains(n)
                    || u.display_name.to_ascii_lowercase().contains(n)
                    || u.email
                        .as_deref()
                        .is_some_and(|e| e.to_ascii_lowercase().contains(n))
            })
        })
        .map(user_to_dto)
        .collect();

    let offset = q
        .cursor
        .as_deref()
        .and_then(|c| c.parse::<usize>().ok())
        .unwrap_or(0);
    let lim = q
        .limit
        .unwrap_or(100)
        .clamp(1, state.config.limits.max_list_limit) as usize;
    let remaining: Vec<_> = filtered.into_iter().skip(offset).collect();
    let next_cursor = if remaining.len() > lim {
        Some((offset + lim).to_string())
    } else {
        None
    };
    Ok(Json(PaginatedResponse {
        items: remaining.into_iter().take(lim).collect(),
        next_cursor,
    }))
}

pub async fn create_user(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<AdminCreateUserRequest>,
) -> ApiResult<(StatusCode, Json<AdminCreateUserResponse>)> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::AdminUsers, ResourceKind::ApiV1)?;
    state.auth.require_admin(&ctx)?;

    // Admins cannot create `owner` accounts.
    if req.role == ServerRole::Owner && ctx.role != ServerRole::Owner {
        return Err(ApiError::forbidden(
            "Only server owners can create owner accounts.",
        ));
    }
    let username = req.username.trim().to_owned();
    if username.is_empty() {
        return Err(ApiError::invalid_request("username must not be empty."));
    }
    if state.store.find_user_by_username(&username)?.is_some() {
        return Err(ApiError::conflict(format!(
            "Username '{username}' is already taken."
        )));
    }

    let (password_hash, temporary_password) = match req.password {
        Some(pw) => (Some(hash_password(&pw).map_err(ApiError::internal)?), None),
        None if state.config.auth_mode == rustidian_protocol::AuthMode::OAuth2Embedded => {
            let tmp = random_token(18);
            (
                Some(hash_password(&tmp).map_err(ApiError::internal)?),
                Some(tmp),
            )
        }
        None => (None, None),
    };

    let now = Utc::now();
    let user = UserRecord {
        id: UserId::new(format!(
            "usr_{}",
            &Uuid::new_v4().simple().to_string()[..12]
        )),
        username: username.clone(),
        display_name: req.display_name.unwrap_or(username),
        email: req.email,
        external_subject: req.external_subject,
        role: req.role,
        disabled: false,
        password_hash,
        created_at: now,
        updated_at: now,
        last_login_at: None,
    };
    state.store.put_user(&user)?;

    state.auth.record_audit(
        Some(&ctx),
        "admin.user.created",
        AuditOutcome::Success,
        None,
        Some(user.id.as_str().to_owned()),
        BTreeMap::new(),
    );

    Ok((
        StatusCode::CREATED,
        Json(AdminCreateUserResponse {
            user: user_to_dto(user),
            temporary_password,
        }),
    ))
}

pub async fn get_user(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
) -> ApiResult<Json<AdminUserDto>> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::AdminUsers, ResourceKind::ApiV1)?;
    state.auth.require_admin(&ctx)?;

    let user = state
        .store
        .get_user(&UserId::new(user_id))?
        .ok_or_else(|| ApiError::not_found("User not found."))?;
    Ok(Json(user_to_dto(user)))
}

pub async fn update_user(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
    Json(patch): Json<AdminUpdateUserRequest>,
) -> ApiResult<Json<AdminUserDto>> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::AdminUsers, ResourceKind::ApiV1)?;
    state.auth.require_admin(&ctx)?;

    let uid = UserId::new(user_id);
    let mut user = state
        .store
        .get_user(&uid)?
        .ok_or_else(|| ApiError::not_found("User not found."))?;

    // Admins cannot modify owners or promote users to owner.
    if ctx.role != ServerRole::Owner
        && (user.role == ServerRole::Owner || patch.role == Some(ServerRole::Owner))
    {
        return Err(ApiError::forbidden(
            "Only server owners can modify owner accounts or promote to owner.",
        ));
    }

    // Last active owner invariant: cannot demote or disable the last active owner (`409 conflict`)!
    let demoting_owner =
        user.role == ServerRole::Owner && patch.role.is_some_and(|r| r != ServerRole::Owner);
    let disabling_owner =
        user.role == ServerRole::Owner && !user.disabled && patch.disabled == Some(true);
    if (demoting_owner || disabling_owner) && state.store.active_owner_count()? <= 1 {
        return Err(ApiError::conflict(
            "Cannot demote or disable the last active server owner.",
        ));
    }

    let was_disabled = user.disabled;
    if let Some(dn) = patch.display_name {
        user.display_name = dn;
    }
    if let Some(em) = patch.email {
        user.email = Some(em);
    }
    if let Some(role) = patch.role {
        user.role = role;
    }
    if let Some(dis) = patch.disabled {
        user.disabled = dis;
    }
    user.updated_at = Utc::now();
    state.store.put_user(&user)?;

    if !was_disabled && user.disabled {
        state
            .auth
            .broadcast_revocation(AuthRevocationEvent::UserRevoked {
                user_id: user.id.clone(),
                reason: PermissionRevokedReason::UserSuspended,
                detail: "User account was suspended by administrator.".into(),
            });
    }

    state.auth.record_audit(
        Some(&ctx),
        "admin.user.updated",
        AuditOutcome::Success,
        None,
        Some(user.id.as_str().to_owned()),
        BTreeMap::new(),
    );

    Ok(Json(user_to_dto(user)))
}

pub async fn delete_user(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
) -> ApiResult<StatusCode> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::AdminUsers, ResourceKind::ApiV1)?;
    state.auth.require_admin(&ctx)?;

    let uid = UserId::new(user_id);
    let user = state
        .store
        .get_user(&uid)?
        .ok_or_else(|| ApiError::not_found("User not found."))?;
    if ctx.role != ServerRole::Owner && user.role == ServerRole::Owner {
        return Err(ApiError::forbidden(
            "Only server owners can delete owner accounts.",
        ));
    }
    if user.role == ServerRole::Owner && !user.disabled && state.store.active_owner_count()? <= 1 {
        return Err(ApiError::conflict(
            "Cannot delete the last active server owner.",
        ));
    }

    state.store.delete_user(&uid)?;
    state
        .auth
        .broadcast_revocation(AuthRevocationEvent::UserRevoked {
            user_id: uid.clone(),
            reason: PermissionRevokedReason::UserSuspended,
            detail: "User account was deleted.".into(),
        });
    state.auth.record_audit(
        Some(&ctx),
        "admin.user.deleted",
        AuditOutcome::Success,
        None,
        Some(uid.as_str().to_owned()),
        BTreeMap::new(),
    );
    Ok(StatusCode::NO_CONTENT)
}

pub async fn reset_user_password(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
    Json(req): Json<AdminResetPasswordRequest>,
) -> ApiResult<Json<AdminResetPasswordResponse>> {
    state.auth.require_embedded_oauth()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::AdminUsers, ResourceKind::ApiV1)?;
    state.auth.require_admin(&ctx)?;

    let uid = UserId::new(user_id);
    let mut user = state
        .store
        .get_user(&uid)?
        .ok_or_else(|| ApiError::not_found("User not found."))?;
    if ctx.role != ServerRole::Owner && user.role == ServerRole::Owner {
        return Err(ApiError::forbidden(
            "Only server owners can reset an owner's password.",
        ));
    }

    let (raw_pw, temp_pw) = match req.new_password {
        Some(p) => (p, None),
        None => {
            let tmp = random_token(18);
            (tmp.clone(), Some(tmp))
        }
    };
    user.password_hash = Some(hash_password(&raw_pw).map_err(ApiError::internal)?);
    user.updated_at = Utc::now();
    state.store.put_user(&user)?;

    let mut sessions_revoked = 0u32;
    if req.revoke_sessions {
        for mut sess in state.store.list_user_sessions(&uid)? {
            sess.revoked = true;
            let _ = state.store.put_session(&sess);
            sessions_revoked += 1;
            state
                .auth
                .broadcast_revocation(AuthRevocationEvent::SessionRevoked {
                    session_id: sess.id,
                    reason: PermissionRevokedReason::SessionRevoked,
                    detail: "Password reset by administrator.".into(),
                });
        }
    }

    Ok(Json(AdminResetPasswordResponse {
        user_id: uid,
        temporary_password: temp_pw,
        sessions_revoked,
    }))
}

#[derive(Deserialize, Default)]
pub struct RevokeUserSessionsQuery {
    pub include_oauth_tokens: Option<bool>,
}

pub async fn revoke_user_sessions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
    Query(q): Query<RevokeUserSessionsQuery>,
) -> ApiResult<StatusCode> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::AdminUsers, ResourceKind::ApiV1)?;
    state.auth.require_admin(&ctx)?;

    let uid = UserId::new(user_id);
    for mut sess in state.store.list_user_sessions(&uid)? {
        sess.revoked = true;
        let _ = state.store.put_session(&sess);
    }
    if q.include_oauth_tokens.unwrap_or(true) {
        for rt in state.store.list_refresh_tokens()? {
            if rt.user_id == uid && !rt.revoked {
                let _ = state.store.revoke_refresh_family(&rt.family_id);
            }
        }
    }
    state
        .auth
        .broadcast_revocation(AuthRevocationEvent::UserRevoked {
            user_id: uid,
            reason: PermissionRevokedReason::SessionRevoked,
            detail: "All user sessions revoked by administrator.".into(),
        });
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_user_vault_grants(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
) -> ApiResult<Json<Vec<AdminVaultGrantDto>>> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::AdminUsers, ResourceKind::ApiV1)?;
    state.auth.require_admin(&ctx)?;

    let uid = UserId::new(user_id);
    let grants = state
        .store
        .list_user_vault_grants(&uid)?
        .into_iter()
        .map(|g| AdminVaultGrantDto {
            user_id: g.user_id,
            vault_id: g.vault_id,
            permission: g.permission,
            updated_at: g.updated_at,
        })
        .collect();
    Ok(Json(grants))
}

pub async fn set_user_vault_grant(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((user_id, vault_id)): Path<(String, String)>,
    Json(req): Json<SetVaultGrantRequest>,
) -> ApiResult<Json<AdminVaultGrantDto>> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::AdminUsers, ResourceKind::ApiV1)?;
    state.auth.require_admin(&ctx)?;

    let uid = UserId::new(user_id);
    let vid = VaultId::new(vault_id);
    let user = state
        .store
        .get_user(&uid)?
        .ok_or_else(|| ApiError::not_found("User not found."))?;
    let _ = state.vaults.get(&vid)?;

    // Viewers are strictly capped at Read (reject write/admin grant with 422!).
    if user.role == ServerRole::Viewer && req.permission > VaultPermission::Read {
        return Err(ApiError::unprocessable(
            "Users with role 'viewer' cannot be granted write or admin vault permissions.",
        ));
    }

    let rec = VaultGrantRecord {
        user_id: uid.clone(),
        vault_id: vid.clone(),
        permission: req.permission,
        updated_at: Utc::now(),
    };
    state.store.put_vault_grant(&rec)?;

    // Immediately notify live collab WS sessions of permission upgrade/downgrade/removal!
    state
        .auth
        .broadcast_revocation(AuthRevocationEvent::VaultGrantChanged {
            user_id: uid,
            vault_id: vid.clone(),
            new_permission: req.permission,
        });
    state.events.publish(
        &vid,
        0,
        rustidian_protocol::ServerEvent::AuthPermissionsChanged,
        None,
    );

    state.auth.record_audit(
        Some(&ctx),
        "admin.vault_grant.updated",
        AuditOutcome::Success,
        Some(vid),
        Some(rec.user_id.as_str().to_owned()),
        BTreeMap::new(),
    );

    Ok(Json(AdminVaultGrantDto {
        user_id: rec.user_id,
        vault_id: rec.vault_id,
        permission: rec.permission,
        updated_at: rec.updated_at,
    }))
}

pub async fn delete_user_vault_grant(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((user_id, vault_id)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::AdminUsers, ResourceKind::ApiV1)?;
    state.auth.require_admin(&ctx)?;

    let uid = UserId::new(user_id);
    let vid = VaultId::new(vault_id);
    let _ = state.store.delete_vault_grant(&uid, &vid)?;

    let new_perm = if let (Ok(Some(user)), Ok(Some(vault))) =
        (state.store.get_user(&uid), state.store.get_vault(&vid))
    {
        state
            .auth
            .effective_vault_permission(user.role, &uid, &vid, vault.default_permission, None)
            .unwrap_or(VaultPermission::None)
    } else {
        VaultPermission::None
    };

    state
        .auth
        .broadcast_revocation(AuthRevocationEvent::VaultGrantChanged {
            user_id: uid,
            vault_id: vid.clone(),
            new_permission: new_perm,
        });
    state.events.publish(
        &vid,
        0,
        rustidian_protocol::ServerEvent::AuthPermissionsChanged,
        None,
    );
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
pub struct ListInvitesQuery {
    pub status: Option<InviteStatus>,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

pub async fn list_invites(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<ListInvitesQuery>,
) -> ApiResult<Json<PaginatedResponse<AdminInviteDto>>> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::AdminUsers, ResourceKind::ApiV1)?;
    state.auth.require_admin(&ctx)?;

    let all: Vec<AdminInviteDto> = state
        .store
        .list_invites(q.status)?
        .into_iter()
        .map(invite_to_dto)
        .collect();
    let offset = q
        .cursor
        .as_deref()
        .and_then(|c| c.parse::<usize>().ok())
        .unwrap_or(0);
    let lim = q
        .limit
        .unwrap_or(100)
        .clamp(1, state.config.limits.max_list_limit) as usize;
    let remaining: Vec<_> = all.into_iter().skip(offset).collect();
    let next_cursor = if remaining.len() > lim {
        Some((offset + lim).to_string())
    } else {
        None
    };
    Ok(Json(PaginatedResponse {
        items: remaining.into_iter().take(lim).collect(),
        next_cursor,
    }))
}

pub async fn create_invite(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CreateInviteRequest>,
) -> ApiResult<(StatusCode, Json<CreateInviteResponse>)> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::AdminUsers, ResourceKind::ApiV1)?;
    state.auth.require_admin(&ctx)?;

    if req.role == ServerRole::Owner && ctx.role != ServerRole::Owner {
        return Err(ApiError::forbidden(
            "Only server owners can create owner invites.",
        ));
    }
    if req.role == ServerRole::Viewer
        && req
            .vault_grants
            .values()
            .any(|&p| p > VaultPermission::Read)
    {
        return Err(ApiError::unprocessable(
            "Viewer invites cannot grant write or admin vault permissions.",
        ));
    }

    let now = Utc::now();
    let invite_token = random_token(32);
    let id = format!("inv_{}", &Uuid::new_v4().simple().to_string()[..12]);
    let rec = InviteRecord {
        id: id.clone(),
        token_hash: sha256_hex_str(&invite_token),
        email: req.email,
        role: req.role,
        vault_grants: req.vault_grants,
        created_by: ctx.user_id.clone(),
        created_at: now,
        expires_at: now + Duration::hours(i64::from(req.expires_in_hours.clamp(1, 720))),
        redeemed_by: None,
        status: InviteStatus::Pending,
    };
    state.store.put_invite(&rec)?;

    let invite_url = format!(
        "{}/invite?token={invite_token}",
        state.config.effective_base_url()
    );
    Ok((
        StatusCode::CREATED,
        Json(CreateInviteResponse {
            invite: invite_to_dto(rec),
            invite_token,
            invite_url,
        }),
    ))
}

pub async fn revoke_invite(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(invite_id): Path<String>,
) -> ApiResult<StatusCode> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::AdminUsers, ResourceKind::ApiV1)?;
    state.auth.require_admin(&ctx)?;

    let Some(mut inv) = state.store.get_invite(&invite_id)? else {
        return Err(ApiError::not_found("Invite not found."));
    };
    inv.status = InviteStatus::Revoked;
    state.store.put_invite(&inv)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
pub struct CursorLimitQuery {
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

pub async fn list_oauth_clients(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<CursorLimitQuery>,
) -> ApiResult<Json<PaginatedResponse<AdminOAuthClientDto>>> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::AdminServer, ResourceKind::ApiV1)?;
    state.auth.require_admin(&ctx)?;

    let all: Vec<AdminOAuthClientDto> = state
        .store
        .list_oauth_clients()?
        .into_iter()
        .map(|c| AdminOAuthClientDto {
            client_id: c.client_id,
            client_name: c.client_name,
            kind: c.kind,
            redirect_uris: c.redirect_uris,
            token_endpoint_auth_method: c.token_endpoint_auth_method,
            created_at: c.created_at,
            last_used_at: c.last_used_at,
        })
        .collect();
    let offset = q
        .cursor
        .as_deref()
        .and_then(|c| c.parse::<usize>().ok())
        .unwrap_or(0);
    let lim = q
        .limit
        .unwrap_or(100)
        .clamp(1, state.config.limits.max_list_limit) as usize;
    let remaining: Vec<_> = all.into_iter().skip(offset).collect();
    let next_cursor = if remaining.len() > lim {
        Some((offset + lim).to_string())
    } else {
        None
    };
    Ok(Json(PaginatedResponse {
        items: remaining.into_iter().take(lim).collect(),
        next_cursor,
    }))
}

pub async fn revoke_oauth_client(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(client_id): Path<String>,
) -> ApiResult<StatusCode> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::AdminServer, ResourceKind::ApiV1)?;
    state.auth.require_admin(&ctx)?;

    let Some(mut client) = state.store.get_oauth_client(&client_id)? else {
        return Err(ApiError::not_found("OAuth client not found."));
    };
    client.revoked = true;
    state.store.put_oauth_client(&client)?;
    for rt in state.store.list_refresh_tokens()? {
        if rt.client_id == client_id && !rt.revoked {
            let _ = state.store.revoke_refresh_family(&rt.family_id);
        }
    }
    state
        .auth
        .broadcast_revocation(AuthRevocationEvent::OAuthClientRevoked {
            client_id: client_id.clone(),
            user_id: None,
            reason: PermissionRevokedReason::OAuthClientRevoked,
            detail: "OAuth client revoked by administrator.".into(),
        });
    state.auth.record_audit(
        Some(&ctx),
        "admin.oauth_client.revoked",
        AuditOutcome::Success,
        None,
        Some(client_id),
        BTreeMap::new(),
    );
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
pub struct AuditLogQuery {
    pub actor_id: Option<String>,
    pub action: Option<String>,
    pub vault_id: Option<String>,
    pub outcome: Option<AuditOutcome>,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

pub async fn list_audit_log(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<AuditLogQuery>,
) -> ApiResult<Json<PaginatedResponse<AuditLogEntryDto>>> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::AdminServer, ResourceKind::ApiV1)?;
    state.auth.require_admin(&ctx)?;

    let filter = AuditLogFilter {
        actor_id: q.actor_id,
        action: q.action,
        vault_id: q.vault_id.map(VaultId::new),
        outcome: q.outcome,
        since: q.since,
        until: q.until,
    };
    let offset = q
        .cursor
        .as_deref()
        .and_then(|c| c.parse::<usize>().ok())
        .unwrap_or(0);
    let lim = q
        .limit
        .unwrap_or(100)
        .clamp(1, state.config.limits.max_list_limit) as usize;
    let (items, next_cursor) = state.store.query_audit(&filter, offset, lim)?;
    Ok(Json(PaginatedResponse { items, next_cursor }))
}

#[derive(Deserialize, Default)]
pub struct AdminCollabSessionsQuery {
    pub vault_id: Option<String>,
    pub user_id: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

pub async fn admin_list_collab_sessions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<AdminCollabSessionsQuery>,
) -> ApiResult<Json<PaginatedResponse<AdminCollabSessionDto>>> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::AdminServer, ResourceKind::ApiV1)?;
    state.auth.require_admin(&ctx)?;

    let offset = q
        .cursor
        .as_deref()
        .and_then(|c| c.parse::<usize>().ok())
        .unwrap_or(0);
    let lim = q
        .limit
        .unwrap_or(100)
        .clamp(1, state.config.limits.max_list_limit) as usize;
    let vid = q.vault_id.map(VaultId::new);
    let uid = q.user_id.map(UserId::new);
    let (items, next_cursor) =
        state
            .collab
            .admin_list_sessions(vid.as_ref(), uid.as_ref(), offset, lim);
    Ok(Json(PaginatedResponse { items, next_cursor }))
}

pub async fn admin_disconnect_collab_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
) -> ApiResult<StatusCode> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::AdminServer, ResourceKind::ApiV1)?;
    state.auth.require_admin(&ctx)?;

    state
        .collab
        .admin_disconnect_session(&ctx, &session_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
