//! Folder, drawing, copy, guarded rename, move, and server-side trash/restore routes.

use crate::{
    error::ApiResult,
    routes::{notes::extract_lock_id, vaults::auth_vault},
    state::AppState,
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use rustidian_protocol::{
    CollabCloseReason, CopyEntryRequest, CopyEntryResponse, CreateDrawingRequest,
    CreateFolderRequest, FolderEntryDto, MoveEntriesRequest, MoveEntriesResult, NoteDocumentDto,
    OAuthScope, RenameEntryRequest, TrashEntriesRequest, TrashEntryDto, TrashReceipt,
    TrashReceiptId, TrashRestoreRequest, TrashRestoreResult, UpdateLinksMode, VaultPermission,
};
use std::sync::Arc;

pub async fn create_folder(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Json(req): Json<CreateFolderRequest>,
) -> ApiResult<(StatusCode, Json<FolderEntryDto>)> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;
    let created = state
        .vaults
        .create_folder(&managed, &req.path, req.parents)?;
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        Json(FolderEntryDto {
            path: req.path,
            created,
        }),
    ))
}

pub async fn copy_entry(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Json(req): Json<CopyEntryRequest>,
) -> ApiResult<(StatusCode, Json<CopyEntryResponse>)> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;
    state.collab.preflush_subtree(&managed.id, &req.from).await;
    let res = state
        .vaults
        .copy_entry(&managed, &req.from, req.target_parent.as_ref())?;
    Ok((StatusCode::CREATED, Json(res)))
}

pub async fn create_drawing(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Json(req): Json<CreateDrawingRequest>,
) -> ApiResult<(StatusCode, Json<NoteDocumentDto>)> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;
    let doc = state.vaults.create_drawing(&managed, req)?;
    Ok((StatusCode::CREATED, Json(doc)))
}

pub async fn rename_entry(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Json(req): Json<RenameEntryRequest>,
) -> ApiResult<Response> {
    let (_ctx, managed, rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;

    if req.update_links == UpdateLinksMode::PlanOnly {
        let plan = state.vaults.plan_rename(&managed, &req.from, &req.to)?;
        return Ok(Json(plan).into_response());
    }

    let lock_id = extract_lock_id(&headers);
    state
        .locks
        .check_write_allowed(&managed.id, &req.from, lock_id.as_deref())?;
    state
        .locks
        .check_write_allowed(&managed.id, &req.to, lock_id.as_deref())?;

    let update_links = match req.update_links {
        UpdateLinksMode::Auto => rec.settings.always_update_links,
        UpdateLinksMode::Yes => true,
        UpdateLinksMode::No => false,
        UpdateLinksMode::PlanOnly => false,
    };

    state.collab.preflush_subtree(&managed.id, &req.from).await;
    let (outcome, rewrites) =
        state
            .vaults
            .execute_rename(&managed, &req.from, &req.to, update_links)?;
    state
        .collab
        .post_rename_sync(&managed.id, &req.from, &req.to, &rewrites)
        .await;
    Ok(Json(outcome).into_response())
}

pub async fn move_entries(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Json(req): Json<MoveEntriesRequest>,
) -> ApiResult<Json<MoveEntriesResult>> {
    let (_ctx, managed, rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;

    let lock_id = extract_lock_id(&headers);
    for p in &req.paths {
        state
            .locks
            .check_write_allowed(&managed.id, p, lock_id.as_deref())?;
        state.collab.preflush_subtree(&managed.id, p).await;
    }

    let update_links = match req.update_links {
        UpdateLinksMode::Auto => rec.settings.always_update_links,
        UpdateLinksMode::Yes => true,
        UpdateLinksMode::No => false,
        UpdateLinksMode::PlanOnly => false,
    };

    let (result, rewrites) = state.vaults.move_entries(
        &managed,
        &req.paths,
        &req.target_folder,
        req.create_folder,
        update_links,
    )?;
    for mv in &result.moved {
        state
            .collab
            .post_rename_sync(&managed.id, &mv.from, &mv.to, &rewrites)
            .await;
    }
    Ok(Json(result))
}

pub async fn trash_entries(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Json(req): Json<TrashEntriesRequest>,
) -> ApiResult<Json<TrashReceipt>> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesDelete,
    )
    .await?;

    let lock_id = extract_lock_id(&headers);
    for p in &req.paths {
        state
            .locks
            .check_write_allowed(&managed.id, p, lock_id.as_deref())?;
        state.collab.preflush_subtree(&managed.id, p).await;
    }

    let receipt = state
        .vaults
        .trash_entries(&managed, &req.paths, &req.expected_revisions)?;
    state
        .collab
        .close_rooms_for_trash(&managed.id, &req.paths, CollabCloseReason::Trashed)
        .await;
    Ok(Json(receipt))
}

pub async fn list_trash(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
) -> ApiResult<Json<Vec<TrashEntryDto>>> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::NotesRead,
    )
    .await?;
    Ok(Json(state.vaults.list_trash(&managed.id)?))
}

pub async fn restore_trash(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((vault_id, trash_id)): Path<(String, String)>,
    body: Option<Json<TrashRestoreRequest>>,
) -> ApiResult<Json<TrashRestoreResult>> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;
    let overwrite = body.as_ref().is_some_and(|b| b.overwrite);
    let tid = TrashReceiptId::new(trash_id);
    Ok(Json(state.vaults.restore_trash(&managed, &tid, overwrite)?))
}
