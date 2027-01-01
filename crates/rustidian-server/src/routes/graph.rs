//! Knowledge graph global, local, and facet routes.

use crate::{error::ApiResult, routes::vaults::auth_vault, state::AppState};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use rustidian_protocol::{
    GraphDto, GraphFacetsDto, GraphOptionsDto, LocalGraphRequestDto, OAuthScope, VaultPermission,
};
use std::sync::Arc;

pub async fn graph_global(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    body: Option<Json<GraphOptionsDto>>,
) -> ApiResult<Json<GraphDto>> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::NotesRead,
    )
    .await?;
    let opts = body.map(|b| b.0).unwrap_or_default();
    Ok(Json(state.vaults.graph_global(&managed, &opts)?))
}

pub async fn graph_local(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Json(req): Json<LocalGraphRequestDto>,
) -> ApiResult<Json<GraphDto>> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::NotesRead,
    )
    .await?;
    Ok(Json(state.vaults.graph_local(&managed, &req)?))
}

pub async fn graph_facets(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
) -> ApiResult<Json<GraphFacetsDto>> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::NotesRead,
    )
    .await?;
    Ok(Json(state.vaults.graph_facets(&managed)))
}
