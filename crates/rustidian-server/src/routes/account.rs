//! Self-service account endpoints (`/v1/me/*`).

use crate::{
    auth::{AuthRevocationEvent, ResourceKind, hash_password, verify_password},
    error::{ApiError, ApiResult},
    state::AppState,
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use chrono::Utc;
use rustidian_protocol::{
    AuditOutcome, AuthMode, ChangePasswordRequest, CreatePatRequest, CreatePatResponse,
    OAuthConsentDto, OAuthScope, PatSummaryDto, PermissionRevokedReason, SessionDto,
    UpdateProfileRequest, UserProfileDto,
};
use std::{collections::BTreeMap, sync::Arc};

pub async fn get_me(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<UserProfileDto>> {
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    if state.config.auth_mode != AuthMode::None {
        state
            .auth
            .require_scope(&ctx, OAuthScope::ProfileRead, ResourceKind::ApiV1)?;
    }
    let vault_permissions = state.auth.all_vault_permissions(&ctx)?;
    let created_at = state.store.get_user(&ctx.user_id)?.map(|u| u.created_at);

    Ok(Json(UserProfileDto {
        id: ctx.user_id,
        username: ctx.username,
        display_name: ctx.display_name,
        email: ctx.email,
        role: ctx.role,
        auth_mode: state.config.auth_mode,
        scopes: ctx.scopes,
        vault_permissions,
        created_at,
    }))
}

pub async fn update_me(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(patch): Json<UpdateProfileRequest>,
) -> ApiResult<Json<UserProfileDto>> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::ProfileWrite, ResourceKind::ApiV1)?;

    let mut user = state
        .store
        .get_user(&ctx.user_id)?
        .ok_or_else(|| ApiError::not_found("User record not found."))?;
    if let Some(dn) = patch.display_name {
        user.display_name = dn;
    }
    if let Some(em) = patch.email {
        user.email = Some(em);
    }
    user.updated_at = Utc::now();
    state.store.put_user(&user)?;
    let vault_permissions = state.auth.all_vault_permissions(&ctx)?;
    Ok(Json(UserProfileDto {
        id: user.id,
        username: user.username,
        display_name: user.display_name,
        email: user.email,
        role: user.role,
        auth_mode: state.config.auth_mode,
        scopes: ctx.scopes,
        vault_permissions,
        created_at: Some(user.created_at),
    }))
}

pub async fn change_password(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ChangePasswordRequest>,
) -> ApiResult<StatusCode> {
    state.auth.require_embedded_oauth()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::ProfileWrite, ResourceKind::ApiV1)?;

    if req.new_password.len() < 8 {
        return Err(ApiError::invalid_request(
            "New password must be at least 8 characters.",
        ));
    }
    let mut user = state
        .store
        .get_user(&ctx.user_id)?
        .ok_or_else(|| ApiError::not_found("User record not found."))?;
    let valid = user
        .password_hash
        .as_deref()
        .is_some_and(|h| verify_password(&req.current_password, h));
    if !valid {
        return Err(ApiError::forbidden("Current password is incorrect."));
    }
    user.password_hash = Some(hash_password(&req.new_password).map_err(ApiError::internal)?);
    user.updated_at = Utc::now();
    state.store.put_user(&user)?;

    if req.revoke_other_sessions {
        for mut sess in state.store.list_user_sessions(&ctx.user_id)? {
            if ctx.session_id.as_deref() != Some(sess.id.as_str()) {
                sess.revoked = true;
                let _ = state.store.put_session(&sess);
                state
                    .auth
                    .broadcast_revocation(AuthRevocationEvent::SessionRevoked {
                        session_id: sess.id,
                        reason: PermissionRevokedReason::SessionRevoked,
                        detail: "Password changed; other sessions revoked.".into(),
                    });
            }
        }
    }

    state.auth.record_audit(
        Some(&ctx),
        "account.password.changed",
        AuditOutcome::Success,
        None,
        Some(ctx.user_id.as_str().to_owned()),
        BTreeMap::new(),
    );
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_sessions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<Vec<SessionDto>>> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::ProfileRead, ResourceKind::ApiV1)?;

    let sessions = state
        .store
        .list_user_sessions(&ctx.user_id)?
        .into_iter()
        .map(|s| SessionDto {
            current: ctx.session_id.as_deref() == Some(s.id.as_str()),
            id: s.id,
            client_name: s.client_name,
            user_agent: s.user_agent,
            ip_address: s.ip_address,
            created_at: s.created_at,
            last_seen_at: s.last_seen_at,
            expires_at: s.expires_at,
        })
        .collect();
    Ok(Json(sessions))
}

pub async fn revoke_session(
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
        .require_scope(&ctx, OAuthScope::ProfileWrite, ResourceKind::ApiV1)?;

    let Some(mut sess) = state.store.get_session(&session_id)? else {
        return Err(ApiError::not_found("Session not found."));
    };
    if sess.user_id != ctx.user_id {
        return Err(ApiError::not_found("Session not found."));
    }
    sess.revoked = true;
    state.store.put_session(&sess)?;
    state
        .auth
        .broadcast_revocation(AuthRevocationEvent::SessionRevoked {
            session_id,
            reason: PermissionRevokedReason::SessionRevoked,
            detail: "Session revoked by user.".into(),
        });
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_tokens(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<Vec<PatSummaryDto>>> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::ProfileRead, ResourceKind::ApiV1)?;

    let items = state
        .store
        .list_user_pats(&ctx.user_id)?
        .into_iter()
        .map(|p| PatSummaryDto {
            id: p.id,
            name: p.name,
            prefix: p.prefix,
            scopes: p.scopes,
            vault_ids: p.vault_ids,
            created_at: p.created_at,
            last_used_at: p.last_used_at,
            expires_at: p.expires_at,
        })
        .collect();
    Ok(Json(items))
}

pub async fn create_token(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CreatePatRequest>,
) -> ApiResult<(StatusCode, Json<CreatePatResponse>)> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::ProfileWrite, ResourceKind::ApiV1)?;

    if req.name.trim().is_empty() {
        return Err(ApiError::invalid_request("Token name must not be empty."));
    }
    if req.scopes.is_empty() {
        return Err(ApiError::invalid_request("At least one scope is required."));
    }
    // PAT cannot request admin scopes if user is not an admin.
    if !ctx.role.is_admin()
        && req
            .scopes
            .iter()
            .any(|s| matches!(s, OAuthScope::AdminUsers | OAuthScope::AdminServer))
    {
        return Err(ApiError::forbidden(
            "Non-admin users cannot create PATs with admin scopes.",
        ));
    }

    let (rec, plaintext) = state.auth.create_pat(
        &ctx.user_id,
        req.name,
        req.scopes,
        req.vault_ids,
        req.expires_in_days,
    )?;

    state.auth.record_audit(
        Some(&ctx),
        "pat.created",
        AuditOutcome::Success,
        None,
        Some(rec.id.clone()),
        BTreeMap::new(),
    );

    Ok((
        StatusCode::CREATED,
        Json(CreatePatResponse {
            summary: PatSummaryDto {
                id: rec.id,
                name: rec.name,
                prefix: rec.prefix,
                scopes: rec.scopes,
                vault_ids: rec.vault_ids,
                created_at: rec.created_at,
                last_used_at: rec.last_used_at,
                expires_at: rec.expires_at,
            },
            token: plaintext,
        }),
    ))
}

pub async fn revoke_token(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(token_id): Path<String>,
) -> ApiResult<StatusCode> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::ProfileWrite, ResourceKind::ApiV1)?;

    let Some(mut pat) = state.store.get_pat(&token_id)? else {
        return Err(ApiError::not_found("PAT not found."));
    };
    if pat.user_id != ctx.user_id {
        return Err(ApiError::not_found("PAT not found."));
    }
    pat.revoked = true;
    state.store.put_pat(&pat)?;
    state
        .auth
        .broadcast_revocation(AuthRevocationEvent::PatRevoked {
            pat_id: token_id.clone(),
            reason: PermissionRevokedReason::SessionRevoked,
            detail: "Personal access token revoked.".into(),
        });
    state.auth.record_audit(
        Some(&ctx),
        "pat.revoked",
        AuditOutcome::Success,
        None,
        Some(token_id),
        BTreeMap::new(),
    );
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_oauth_consents(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<Vec<OAuthConsentDto>>> {
    state.auth.require_auth_enabled()?;
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::ProfileRead, ResourceKind::ApiV1)?;

    let items = state
        .store
        .list_user_consents(&ctx.user_id)?
        .into_iter()
        .map(|c| OAuthConsentDto {
            client_id: c.client_id,
            client_name: c.client_name,
            client_kind: Some(c.client_kind),
            scopes: c.scopes,
            resources: c.resources,
            granted_at: c.granted_at,
            last_used_at: c.last_used_at,
        })
        .collect();
    Ok(Json(items))
}

pub async fn revoke_oauth_consent(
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
        .require_scope(&ctx, OAuthScope::ProfileWrite, ResourceKind::ApiV1)?;

    let _ = state.store.delete_oauth_consent(&ctx.user_id, &client_id)?;
    // Revoke refresh tokens for this (user, client).
    for rt in state.store.list_refresh_tokens()? {
        if rt.user_id == ctx.user_id && rt.client_id == client_id && !rt.revoked {
            let _ = state.store.revoke_refresh_family(&rt.family_id);
        }
    }
    state
        .auth
        .broadcast_revocation(AuthRevocationEvent::OAuthClientRevoked {
            client_id,
            user_id: Some(ctx.user_id),
            reason: PermissionRevokedReason::OAuthClientRevoked,
            detail: "OAuth consent revoked by user.".into(),
        });
    Ok(StatusCode::NO_CONTENT)
}
