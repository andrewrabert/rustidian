//! Vault-scoped state routes: bookmarks, explorer order, workspaces, and table layouts.

use crate::{
    error::{ApiError, ApiResult},
    routes::{notes::extract_if_match, vaults::auth_vault},
    state::AppState,
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use chrono::Utc;
use rustidian_core::snapshot::sha256_revision;
use rustidian_protocol::{
    BookmarkItemDto, BookmarksDto, ExplorerOrderDto, OAuthScope, ProblemDetails, ServerEvent,
    TableLayoutsDto, VaultPermission, WorkspaceEntryDto, WorkspaceLayoutDto, WorkspaceListDto,
};
use serde::Deserialize;
use std::sync::Arc;

// --- Bookmarks ---

pub async fn get_bookmarks(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
) -> ApiResult<Json<BookmarksDto>> {
    let (_ctx, _managed, rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::VaultsRead,
    )
    .await?;
    Ok(Json(BookmarksDto {
        revision: rec.bookmarks_revision,
        items: rec.bookmarks,
    }))
}

pub async fn add_bookmark(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Json(item): Json<BookmarkItemDto>,
) -> ApiResult<(StatusCode, Json<BookmarksDto>)> {
    let (_ctx, managed, mut rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;
    rec.bookmarks.push(item);
    let bytes = serde_json::to_vec(&rec.bookmarks)?;
    rec.bookmarks_revision = sha256_revision(&bytes);
    state.store.put_vault(&rec)?;
    state.events.publish(
        &managed.id,
        managed.revision(),
        ServerEvent::BookmarksUpdated,
        None,
    );
    Ok((
        StatusCode::CREATED,
        Json(BookmarksDto {
            revision: rec.bookmarks_revision,
            items: rec.bookmarks,
        }),
    ))
}

#[derive(Deserialize)]
pub struct PutBookmarksBody {
    pub items: Vec<BookmarkItemDto>,
}

pub async fn put_bookmarks(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Json(body): Json<PutBookmarksBody>,
) -> ApiResult<Json<BookmarksDto>> {
    let (_ctx, managed, mut rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;
    if let Some(exp) = extract_if_match(&headers)
        && exp != rec.bookmarks_revision
    {
        return Err(ApiError::new(ProblemDetails::revision_mismatch(
            "Bookmarks changed concurrently.",
            rec.bookmarks_revision,
            "",
            Utc::now(),
        )));
    }
    rec.bookmarks = body.items;
    let bytes = serde_json::to_vec(&rec.bookmarks)?;
    rec.bookmarks_revision = sha256_revision(&bytes);
    state.store.put_vault(&rec)?;
    state.events.publish(
        &managed.id,
        managed.revision(),
        ServerEvent::BookmarksUpdated,
        None,
    );
    Ok(Json(BookmarksDto {
        revision: rec.bookmarks_revision,
        items: rec.bookmarks,
    }))
}

#[derive(Deserialize)]
pub struct PatchBookmarkBody {
    pub title: Option<String>,
    pub new_index: Option<usize>,
}

pub async fn patch_bookmark(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((vault_id, index)): Path<(String, usize)>,
    Json(body): Json<PatchBookmarkBody>,
) -> ApiResult<Json<BookmarksDto>> {
    let (_ctx, managed, mut rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;
    if index >= rec.bookmarks.len() {
        return Err(ApiError::not_found("Bookmark index out of range."));
    }
    if let Some(t) = body.title {
        rec.bookmarks[index].title = Some(t);
    }
    if let Some(new_idx) = body.new_index {
        let item = rec.bookmarks.remove(index);
        let dest = new_idx.min(rec.bookmarks.len());
        rec.bookmarks.insert(dest, item);
    }
    let bytes = serde_json::to_vec(&rec.bookmarks)?;
    rec.bookmarks_revision = sha256_revision(&bytes);
    state.store.put_vault(&rec)?;
    state.events.publish(
        &managed.id,
        managed.revision(),
        ServerEvent::BookmarksUpdated,
        None,
    );
    Ok(Json(BookmarksDto {
        revision: rec.bookmarks_revision,
        items: rec.bookmarks,
    }))
}

pub async fn delete_bookmark(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((vault_id, index)): Path<(String, usize)>,
) -> ApiResult<Json<BookmarksDto>> {
    let (_ctx, managed, mut rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;
    if index >= rec.bookmarks.len() {
        return Err(ApiError::not_found("Bookmark index out of range."));
    }
    rec.bookmarks.remove(index);
    let bytes = serde_json::to_vec(&rec.bookmarks)?;
    rec.bookmarks_revision = sha256_revision(&bytes);
    state.store.put_vault(&rec)?;
    state.events.publish(
        &managed.id,
        managed.revision(),
        ServerEvent::BookmarksUpdated,
        None,
    );
    Ok(Json(BookmarksDto {
        revision: rec.bookmarks_revision,
        items: rec.bookmarks,
    }))
}

// --- Explorer Order ---

pub async fn get_explorer_order(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
) -> ApiResult<Json<ExplorerOrderDto>> {
    let (_ctx, _managed, rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::VaultsRead,
    )
    .await?;
    Ok(Json(ExplorerOrderDto {
        revision: rec.explorer_order_revision,
        order: rec.explorer_order,
    }))
}

pub async fn put_explorer_order(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Json(body): Json<ExplorerOrderDto>,
) -> ApiResult<Json<ExplorerOrderDto>> {
    let (_ctx, managed, mut rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;
    if let Some(exp) = extract_if_match(&headers)
        && exp != rec.explorer_order_revision
    {
        return Err(ApiError::new(ProblemDetails::revision_mismatch(
            "Explorer order changed concurrently.",
            rec.explorer_order_revision,
            "",
            Utc::now(),
        )));
    }
    rec.explorer_order = body.order;
    let bytes = serde_json::to_vec(&rec.explorer_order)?;
    rec.explorer_order_revision = sha256_revision(&bytes);
    state.store.put_vault(&rec)?;
    state.events.publish(
        &managed.id,
        managed.revision(),
        ServerEvent::ExplorerOrderUpdated,
        None,
    );
    Ok(Json(ExplorerOrderDto {
        revision: rec.explorer_order_revision,
        order: rec.explorer_order,
    }))
}

// --- Workspaces ---

pub async fn list_workspaces(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
) -> ApiResult<Json<WorkspaceListDto>> {
    let (_ctx, _managed, rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::VaultsRead,
    )
    .await?;
    Ok(Json(WorkspaceListDto {
        active_name: rec.active_workspace,
        workspaces: rec.workspaces,
    }))
}

pub async fn get_workspace(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((vault_id, name)): Path<(String, String)>,
) -> ApiResult<Json<WorkspaceEntryDto>> {
    let (_ctx, _managed, rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::VaultsRead,
    )
    .await?;
    let entry = rec
        .workspaces
        .into_iter()
        .find(|w| w.name == name)
        .ok_or_else(|| ApiError::not_found(format!("Workspace '{name}' not found.")))?;
    Ok(Json(entry))
}

#[derive(Deserialize)]
pub struct PutWorkspaceBody {
    pub layout: WorkspaceLayoutDto,
}

pub async fn put_workspace(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((vault_id, name)): Path<(String, String)>,
    Json(body): Json<PutWorkspaceBody>,
) -> ApiResult<Json<WorkspaceEntryDto>> {
    let (_ctx, managed, mut rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;
    let bytes = serde_json::to_vec(&body.layout)?;
    let entry = WorkspaceEntryDto {
        name: name.clone(),
        revision: sha256_revision(&bytes),
        modified_ms: Utc::now().timestamp_millis(),
        layout: body.layout,
    };
    if let Some(existing) = rec.workspaces.iter_mut().find(|w| w.name == name) {
        *existing = entry.clone();
    } else {
        rec.workspaces.push(entry.clone());
    }
    state.store.put_vault(&rec)?;
    state.events.publish(
        &managed.id,
        managed.revision(),
        ServerEvent::WorkspacesUpdated,
        None,
    );
    Ok(Json(entry))
}

pub async fn delete_workspace(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((vault_id, name)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let (_ctx, managed, mut rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;
    let before = rec.workspaces.len();
    rec.workspaces.retain(|w| w.name != name);
    if rec.workspaces.len() == before {
        return Err(ApiError::not_found(format!(
            "Workspace '{name}' not found."
        )));
    }
    if rec.active_workspace.as_deref() == Some(name.as_str()) {
        rec.active_workspace = None;
    }
    state.store.put_vault(&rec)?;
    state.events.publish(
        &managed.id,
        managed.revision(),
        ServerEvent::WorkspacesUpdated,
        None,
    );
    Ok(StatusCode::NO_CONTENT)
}

pub async fn activate_workspace(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((vault_id, name)): Path<(String, String)>,
) -> ApiResult<Json<WorkspaceEntryDto>> {
    let (_ctx, managed, mut rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;
    let entry = rec
        .workspaces
        .iter()
        .find(|w| w.name == name)
        .cloned()
        .ok_or_else(|| ApiError::not_found(format!("Workspace '{name}' not found.")))?;
    rec.active_workspace = Some(name);
    state.store.put_vault(&rec)?;
    state.events.publish(
        &managed.id,
        managed.revision(),
        ServerEvent::WorkspacesUpdated,
        None,
    );
    Ok(Json(entry))
}

// --- Table Layouts ---

pub async fn get_table_layouts(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
) -> ApiResult<Json<TableLayoutsDto>> {
    let (_ctx, _managed, rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::VaultsRead,
    )
    .await?;
    Ok(Json(TableLayoutsDto {
        revision: rec.table_layouts_revision,
        layouts: rec.table_layouts,
    }))
}

pub async fn put_table_layouts(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Json(body): Json<TableLayoutsDto>,
) -> ApiResult<Json<TableLayoutsDto>> {
    let (_ctx, managed, mut rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;
    if let Some(exp) = extract_if_match(&headers)
        && exp != rec.table_layouts_revision
    {
        return Err(ApiError::new(ProblemDetails::revision_mismatch(
            "Table layouts changed concurrently.",
            rec.table_layouts_revision,
            "",
            Utc::now(),
        )));
    }
    rec.table_layouts = body.layouts;
    let bytes = serde_json::to_vec(&rec.table_layouts)?;
    rec.table_layouts_revision = sha256_revision(&bytes);
    state.store.put_vault(&rec)?;
    state.events.publish(
        &managed.id,
        managed.revision(),
        ServerEvent::TableLayoutsUpdated,
        None,
    );
    Ok(Json(TableLayoutsDto {
        revision: rec.table_layouts_revision,
        layouts: rec.table_layouts,
    }))
}
