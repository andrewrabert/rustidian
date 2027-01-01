//! Collaborative WebSocket (`rustidian.collab.v1`), vault sessions, ephemeral presence,
//! and renewable advisory lease lock routes.

use crate::{
    auth::ResourceKind,
    error::{ApiError, ApiResult},
    routes::vaults::auth_vault,
    state::AppState,
};
use axum::{
    Json,
    extract::{Path, Query, State, ws::WebSocketUpgrade},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use rustidian_protocol::{
    AcquireLockRequest, AdvisoryLock, AuditOutcome, COLLAB_SUBPROTOCOL, CollabClientKind,
    CollabSessionListDto, LockListResponse, OAuthScope, SetPresenceRequest, VaultId, VaultPath,
    VaultPermission, VaultPresenceResponse,
};
use serde::Deserialize;
use std::{collections::BTreeMap, sync::Arc};

/// `GET /v1/vaults/{vault_id}/collab/ws` (`connectCollabWs`)
///
/// Enforces:
/// - Strict `Origin` validation EVEN in `AuthMode::None` (CSWSH defense)
/// - `Sec-WebSocket-Protocol: rustidian.collab.v1` negotiation (+ optional `rustidian.auth.<ticket>`)
/// - Vault ACL & scope enforcement
pub async fn collab_ws(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    ws: WebSocketUpgrade,
) -> Response {
    // 1. Strict Origin check EVEN in AuthMode::None!
    let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
    if !state.config.is_allowed_origin(origin) {
        return ApiError::forbidden("Disallowed WebSocket Origin header.").into_response();
    }

    // 2. Validate Sec-WebSocket-Protocol includes `rustidian.collab.v1` (+ optional auth ticket).
    let protocols: Vec<String> = headers
        .get_all(header::SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    if !protocols.iter().any(|p| p == COLLAB_SUBPROTOCOL) {
        return ApiError::invalid_request(format!(
            "Sec-WebSocket-Protocol must include '{COLLAB_SUBPROTOCOL}'."
        ))
        .into_response();
    }

    // 3. Authenticate via Authorization header or `rustidian.auth.<ticket>` subprotocol.
    let ticket_ctx = protocols
        .iter()
        .find_map(|p| p.strip_prefix("rustidian.auth."))
        .and_then(|t| state.auth.consume_ws_ticket(t));

    let ctx = if let Some(c) = ticket_ctx {
        c
    } else {
        match state.auth.authenticate(&headers, ResourceKind::ApiV1).await {
            Ok(c) => c,
            Err(err) => return err.into_response(),
        }
    };

    let vid = VaultId::new(vault_id.clone());
    let rec = match state.store.get_vault(&vid) {
        Ok(Some(r)) => r,
        Ok(None) => {
            return ApiError::not_found(format!("Vault '{vault_id}' not found.")).into_response();
        }
        Err(err) => return err.into_response(),
    };

    let eff = match state.auth.authorize_vault(
        &ctx,
        &vid,
        rec.default_permission,
        VaultPermission::Read,
        OAuthScope::NotesRead,
        ResourceKind::ApiV1,
    ) {
        Ok(p) => p,
        Err(err) => return err.into_response(),
    };

    if !rec.settings.collab.enabled {
        return ApiError::capability_unsupported(
            "Collaborative editing is disabled for this vault.",
        )
        .into_response();
    }

    let collab = Arc::clone(&state.collab);
    let shutdown_rx = state.shutdown_tx.subscribe();
    ws.protocols([COLLAB_SUBPROTOCOL])
        .on_upgrade(move |socket| async move {
            collab
                .handle_ws_connection(socket, vid, ctx, eff, shutdown_rx)
                .await;
        })
        .into_response()
}

pub async fn list_collab_sessions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
) -> ApiResult<Json<CollabSessionListDto>> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::VaultsRead,
    )
    .await?;
    let sessions = state.collab.list_vault_sessions(&managed.id);
    Ok(Json(CollabSessionListDto {
        vault_id: managed.id.clone(),
        sessions,
    }))
}

#[derive(Deserialize, Default)]
pub struct PresenceQuery {
    pub path: Option<String>,
}

pub async fn get_presence(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Query(q): Query<PresenceQuery>,
) -> ApiResult<Json<VaultPresenceResponse>> {
    let (_ctx, managed, rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::VaultsRead,
    )
    .await?;
    let path_filter = q
        .path
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(VaultPath::new)
        .transpose()?;
    let entries = state.presence.list(
        &managed.id,
        path_filter.as_ref(),
        rec.settings.collab.show_agent_presence,
    );
    Ok(Json(VaultPresenceResponse {
        vault_id: managed.id.clone(),
        entries,
    }))
}

pub async fn set_presence(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Json(req): Json<SetPresenceRequest>,
) -> ApiResult<StatusCode> {
    let (ctx, managed, rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::VaultsRead,
    )
    .await?;
    let session_key = ctx
        .session_id
        .clone()
        .or_else(|| ctx.pat_id.clone())
        .unwrap_or_else(|| format!("http:{}", ctx.user_id.as_str()));
    state.presence.upsert_http(
        &managed.id,
        session_key,
        ctx.user_id,
        ctx.display_name,
        &req,
        rec.settings.collab.show_agent_presence,
    );
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
pub struct LocksQuery {
    pub prefix: Option<String>,
}

pub async fn list_locks(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Query(q): Query<LocksQuery>,
) -> ApiResult<Json<LockListResponse>> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::VaultsRead,
    )
    .await?;
    let prefix = q
        .prefix
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(VaultPath::new_folder)
        .transpose()?;
    let locks = state.locks.list(&managed.id, prefix.as_ref());
    Ok(Json(LockListResponse {
        vault_id: managed.id.clone(),
        locks,
    }))
}

pub async fn acquire_lock(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((vault_id, raw_path)): Path<(String, String)>,
    body: Option<Json<AcquireLockRequest>>,
) -> ApiResult<(StatusCode, Json<AdvisoryLock>)> {
    let (ctx, managed, _rec, eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;
    let path = VaultPath::new(&raw_path)?;
    let req = body.map(|b| b.0).unwrap_or_default();
    let can_force = eff.can_admin() || ctx.role.is_admin();
    let outcome = state.locks.acquire(
        &managed.id,
        &path,
        &ctx.user_id,
        &ctx.display_name,
        CollabClientKind::Http,
        &req,
        can_force,
    )?;

    if let Some(prev_owner) = outcome.forced_previous_owner {
        let mut details = BTreeMap::new();
        details.insert(
            "previous_owner".into(),
            serde_json::Value::String(prev_owner.as_str().to_owned()),
        );
        state.auth.record_audit(
            Some(&ctx),
            "lock.force_released",
            AuditOutcome::Success,
            Some(managed.id.clone()),
            Some(path.as_str().to_owned()),
            details,
        );
    }

    let status = if outcome.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(outcome.lock)))
}

#[derive(Deserialize, Default)]
pub struct ReleaseLockQuery {
    pub lock_id: Option<String>,
    #[serde(default)]
    pub force: bool,
}

pub async fn release_lock(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((vault_id, raw_path)): Path<(String, String)>,
    Query(q): Query<ReleaseLockQuery>,
) -> ApiResult<StatusCode> {
    let (ctx, managed, _rec, eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;
    let path = VaultPath::new(&raw_path)?;
    let can_force = eff.can_admin() || ctx.role.is_admin();
    let outcome = state.locks.release(
        &managed.id,
        &path,
        q.lock_id.as_deref(),
        &ctx.user_id,
        can_force,
        q.force,
    )?;

    if outcome.forced {
        let mut details = BTreeMap::new();
        if let Some(lock) = outcome.released_lock {
            details.insert(
                "previous_owner".into(),
                serde_json::Value::String(lock.owner_user_id.as_str().to_owned()),
            );
        }
        state.auth.record_audit(
            Some(&ctx),
            "lock.force_released",
            AuditOutcome::Success,
            Some(managed.id.clone()),
            Some(path.as_str().to_owned()),
            details,
        );
    }
    Ok(StatusCode::NO_CONTENT)
}
