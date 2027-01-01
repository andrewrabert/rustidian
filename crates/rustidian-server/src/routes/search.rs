//! Search, query, Dataview evaluation, and link resolution routes.

use crate::{error::ApiResult, routes::vaults::auth_vault, state::AppState};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::HeaderMap,
};
use rustidian_protocol::{
    DataviewOutcomeDto, DataviewRequest, FileSearchResponseDto, OAuthScope, QueryRequest,
    QueryResultDto, ResolveLinkRequest, ResolveLinkResponse, VaultPermission,
};
use serde::Deserialize;
use std::sync::Arc;

#[derive(Deserialize, Default)]
pub struct FileSearchQuery {
    #[serde(default)]
    pub q: String,
    pub limit: Option<usize>,
}

pub async fn search_files(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Query(q): Query<FileSearchQuery>,
) -> ApiResult<Json<FileSearchResponseDto>> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::NotesRead,
    )
    .await?;
    let matches = state
        .vaults
        .search_files(&managed, &q.q, q.limit.unwrap_or(20));
    Ok(Json(FileSearchResponseDto {
        query: q.q,
        vault_revision: managed.revision(),
        matches,
    }))
}

pub async fn search_query(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Json(req): Json<QueryRequest>,
) -> ApiResult<Json<QueryResultDto>> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::NotesRead,
    )
    .await?;
    Ok(Json(state.vaults.run_query(
        &managed,
        &req.query,
        req.limit,
        req.cursor.as_deref(),
    )?))
}

pub async fn evaluate_dataview(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Json(req): Json<DataviewRequest>,
) -> ApiResult<Json<DataviewOutcomeDto>> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::NotesRead,
    )
    .await?;
    Ok(Json(state.vaults.evaluate_dataview(&managed, &req.query)))
}

pub async fn resolve_link(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Json(req): Json<ResolveLinkRequest>,
) -> ApiResult<Json<ResolveLinkResponse>> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::NotesRead,
    )
    .await?;
    Ok(Json(state.vaults.resolve_link(
        &managed,
        req.source_path.as_ref(),
        &req.target,
    )))
}
