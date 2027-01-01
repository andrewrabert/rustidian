//! Vault catalog, status, reindex, config, tree, settings, and 24-event SSE stream routes.

use crate::{
    auth::{AuthContext, ResourceKind},
    error::{ApiError, ApiResult},
    state::AppState,
    store::VaultRecord,
    vault_engine::ManagedVault,
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::sse::{Event, KeepAlive, Sse},
};
use futures_util::stream::{self, Stream, StreamExt as _};
use rustidian_protocol::{
    AuditOutcome, CreateVaultRequest, EventEnvelope, OAuthScope, ServerEvent, UpdateVaultRequest,
    VaultConfigDto, VaultDetailDto, VaultId, VaultPermission, VaultSettingsDto, VaultSettingsPatch,
    VaultStatusDto, VaultSummary, VaultTreeDto,
};
use serde::Deserialize;
use std::{collections::BTreeMap, convert::Infallible, sync::Arc, time::Duration};

/// Shared authorization helper for every vault-scoped handler.
pub async fn auth_vault(
    state: &AppState,
    headers: &HeaderMap,
    vault_id: &str,
    required_perm: VaultPermission,
    required_scope: OAuthScope,
) -> ApiResult<(AuthContext, Arc<ManagedVault>, VaultRecord, VaultPermission)> {
    let ctx = state
        .auth
        .authenticate(headers, ResourceKind::ApiV1)
        .await?;
    let vid = VaultId::new(vault_id.to_owned());
    let rec = match state.store.get_vault(&vid)? {
        Some(r) => r,
        None => {
            // Still enforce scope check before 404 if needed, or return 404.
            state
                .auth
                .require_scope(&ctx, required_scope, ResourceKind::ApiV1)?;
            return Err(ApiError::not_found(format!(
                "Vault '{vault_id}' not found."
            )));
        }
    };
    let eff = state.auth.authorize_vault(
        &ctx,
        &vid,
        rec.default_permission,
        required_perm,
        required_scope,
        ResourceKind::ApiV1,
    )?;
    let (managed, latest_rec) = state.vaults.get(&vid)?;
    Ok((ctx, managed, latest_rec, eff))
}

pub async fn list_vaults(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<Vec<VaultSummary>>> {
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::VaultsRead, ResourceKind::ApiV1)?;

    let mut out = Vec::new();
    for rec in state.store.list_vaults()? {
        let perm = state.auth.effective_vault_permission(
            ctx.role,
            &ctx.user_id,
            &rec.id,
            rec.default_permission,
            ctx.vault_ids_allowlist.as_deref(),
        )?;
        if perm == VaultPermission::None {
            continue;
        }
        if let Ok(summary) = state.vaults.build_summary(&rec, perm) {
            out.push(summary);
        }
    }
    Ok(Json(out))
}

pub async fn create_vault(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CreateVaultRequest>,
) -> ApiResult<(StatusCode, Json<VaultDetailDto>)> {
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::VaultsWrite, ResourceKind::ApiV1)?;
    state.auth.require_admin(&ctx)?;

    let (_managed, rec) = state.vaults.create_vault(req)?;
    let detail = state.vaults.build_detail(&rec, VaultPermission::Admin)?;
    state.auth.record_audit(
        Some(&ctx),
        "vault.created",
        AuditOutcome::Success,
        Some(rec.id),
        None,
        BTreeMap::new(),
    );
    Ok((StatusCode::CREATED, Json(detail)))
}

pub async fn get_vault(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
) -> ApiResult<Json<VaultDetailDto>> {
    let (_ctx, _managed, rec, eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::VaultsRead,
    )
    .await?;
    Ok(Json(state.vaults.build_detail(&rec, eff)?))
}

pub async fn update_vault(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Json(req): Json<UpdateVaultRequest>,
) -> ApiResult<Json<VaultDetailDto>> {
    let (_ctx, _managed, mut rec, eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Admin,
        OAuthScope::VaultsWrite,
    )
    .await?;

    if let Some(name) = req.name {
        rec.name = name;
    }
    if let Some(pinned) = req.pinned {
        rec.pinned = pinned;
    }
    if let Some(dp) = req.default_permission {
        rec.default_permission = dp;
    }
    state.store.put_vault(&rec)?;
    Ok(Json(state.vaults.build_detail(&rec, eff)?))
}

#[derive(Deserialize, Default)]
pub struct DeleteVaultQuery {
    #[serde(default)]
    pub delete_files: bool,
}

pub async fn delete_vault(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Query(q): Query<DeleteVaultQuery>,
) -> ApiResult<StatusCode> {
    let (ctx, _managed, rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Admin,
        OAuthScope::VaultsWrite,
    )
    .await?;
    state.auth.require_admin(&ctx)?;
    state.vaults.delete_vault(&rec.id, q.delete_files)?;
    state.auth.record_audit(
        Some(&ctx),
        "vault.deleted",
        AuditOutcome::Success,
        Some(rec.id),
        None,
        BTreeMap::new(),
    );
    Ok(StatusCode::NO_CONTENT)
}

pub async fn vault_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
) -> ApiResult<Json<VaultStatusDto>> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::VaultsRead,
    )
    .await?;
    Ok(Json(state.vaults.build_status(&managed)))
}

#[derive(Deserialize, Default)]
pub struct ReindexBody {
    #[serde(default)]
    pub force: bool,
}

pub async fn reindex_vault(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    body: Option<Json<ReindexBody>>,
) -> ApiResult<Json<VaultStatusDto>> {
    let _ = body;
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Admin,
        OAuthScope::VaultsWrite,
    )
    .await?;
    managed.refresh_from_disk()?;
    state.events.publish(
        &managed.id,
        managed.revision(),
        ServerEvent::VaultReindexed,
        None,
    );
    Ok(Json(state.vaults.build_status(&managed)))
}

pub async fn vault_config(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
) -> ApiResult<Json<VaultConfigDto>> {
    let (_ctx, managed, rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::VaultsRead,
    )
    .await?;
    Ok(Json(state.vaults.build_vault_config(&managed, &rec)))
}

pub async fn vault_tree(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
) -> ApiResult<Json<VaultTreeDto>> {
    let (_ctx, managed, rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::VaultsRead,
    )
    .await?;
    Ok(Json(state.vaults.build_tree(&managed, &rec)))
}

pub async fn get_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
) -> ApiResult<Json<VaultSettingsDto>> {
    let (_ctx, _managed, rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::VaultsRead,
    )
    .await?;
    Ok(Json(rec.settings))
}

pub async fn patch_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Json(patch): Json<VaultSettingsPatch>,
) -> ApiResult<Json<VaultSettingsDto>> {
    let (_ctx, _managed, mut rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Admin,
        OAuthScope::VaultsWrite,
    )
    .await?;
    let updated = state.vaults.update_settings(&mut rec, patch)?;
    Ok(Json(updated))
}

#[derive(Deserialize, Default)]
pub struct EventsQuery {
    pub last_event_id: Option<String>,
}

fn envelope_to_sse(env: &EventEnvelope) -> Event {
    let data = serde_json::to_string(env).unwrap_or_else(|_| "{}".into());
    let mut ev = Event::default().event(env.event.event_name()).data(data);
    if !env.id.is_empty() {
        ev = ev.id(env.id.clone());
    }
    ev
}

pub async fn vault_events(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Query(q): Query<EventsQuery>,
) -> ApiResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::VaultsRead,
    )
    .await?;

    let last_event_id = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned)
        .or(q.last_event_id);

    let sub = state
        .events
        .subscribe(&managed.id, last_event_id.as_deref());

    let replay_stream = stream::iter(
        sub.replay
            .into_iter()
            .map(|env| Ok::<Event, Infallible>(envelope_to_sse(&env))),
    );

    let vid_for_lag = managed.id.clone();
    let shutdown_rx = state.shutdown_tx.subscribe();
    let shutdown_signal = async move {
        let mut rx = shutdown_rx;
        let _ = rx.recv().await;
    };
    let live_stream = futures_util::StreamExt::filter_map(
        tokio_stream::wrappers::BroadcastStream::new(sub.rx),
        move |res| {
            let vid = vid_for_lag.clone();
            async move {
                match res {
                    Ok(env) => Some(Ok::<Event, Infallible>(envelope_to_sse(&env))),
                    Err(_) => {
                        let resync = EventEnvelope {
                            id: String::new(),
                            event: ServerEvent::VaultResyncRequired {
                                reason: "SSE subscriber lagged behind broadcast buffer".into(),
                            },
                            vault_id: vid,
                            vault_revision: 0,
                            timestamp: chrono::Utc::now(),
                            mutation_id: None,
                        };
                        Some(Ok(envelope_to_sse(&resync)))
                    }
                }
            }
        },
    )
    .take_until(shutdown_signal);

    let combined = replay_stream.chain(live_stream);

    let hb_vid = managed.id.clone();
    let hb_payload = serde_json::to_string(&EventEnvelope {
        id: String::new(),
        event: ServerEvent::Heartbeat,
        vault_id: hb_vid,
        vault_revision: 0,
        timestamp: chrono::Utc::now(),
        mutation_id: None,
    })
    .unwrap_or_else(|_| "{}".into());

    Ok(Sse::new(combined).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(30))
            .event(Event::default().event("heartbeat").data(hb_payload)),
    ))
}
