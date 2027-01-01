//! Note listing, CRUD, CAS saving, concurrent `PATCH`, and all colon custom-method routes:
//! - `GET /v1/vaults/{vault_id}/notes`
//! - `POST /v1/vaults/{vault_id}/notes`
//! - `GET/PUT/PATCH /v1/vaults/{vault_id}/notes/{*rest}`
//! - Custom suffixes: `:duplicate`, `:import-html`, `:outline`, `:blocks`, `:links`,
//!   `:backlinks`, `:properties`, `:properties/{key}`, `:collab`, `:collab/sync`, `:collab/flush`.

use crate::{
    error::{ApiError, ApiResult},
    routes::vaults::auth_vault,
    state::AppState,
};
use axum::{
    Json,
    body::Bytes,
    extract::{OriginalUri, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use percent_encoding::percent_decode_str;
use rustidian_protocol::{
    CollabFlushRequest, CollabSyncRequest, CreateNoteRequest, ImportHtmlRequest, MutationId,
    NoteDocumentDto, NotePatchRequest, NoteSummary, OAuthScope, PaginatedResponse,
    PropertyPatchRequest, Revision, SaveNoteRequest, VaultPath, VaultPermission,
};
use serde::Deserialize;
use std::sync::Arc;

#[derive(Deserialize, Default)]
pub struct ListNotesQuery {
    pub prefix: Option<String>,
    pub tag: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

pub async fn list_notes(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Query(q): Query<ListNotesQuery>,
) -> ApiResult<Json<PaginatedResponse<NoteSummary>>> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::NotesRead,
    )
    .await?;
    Ok(Json(state.vaults.list_notes(
        &managed,
        q.prefix.as_deref(),
        q.tag.as_deref(),
        q.cursor.as_deref(),
        q.limit,
    )))
}

pub async fn create_note(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Json(req): Json<CreateNoteRequest>,
) -> ApiResult<Response> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;
    let lock_id = extract_lock_id(&headers);
    if let Some(p) = &req.path {
        state
            .locks
            .check_write_allowed(&managed.id, p, lock_id.as_deref())?;
    }
    let doc = state.vaults.create_note(&managed, req)?;
    let mut resp_headers = HeaderMap::new();
    if let Ok(etag) = HeaderValue::from_str(&doc.revision.to_etag()) {
        resp_headers.insert(header::ETAG, etag);
    }
    Ok((StatusCode::CREATED, resp_headers, Json(doc)).into_response())
}

/// Parsed note path + optional colon custom method.
enum NoteSubRoute {
    Note(VaultPath),
    Duplicate(VaultPath),
    ImportHtml(VaultPath),
    Outline(VaultPath),
    Blocks(VaultPath),
    Links(VaultPath),
    Backlinks(VaultPath),
    Properties(VaultPath),
    PropertyKey(VaultPath, String),
    CollabStatus(VaultPath),
    CollabSync(VaultPath),
    CollabFlush(VaultPath),
}

fn decode_vault_path(raw: &str) -> ApiResult<VaultPath> {
    let decoded = percent_decode_str(raw)
        .decode_utf8()
        .map_err(|_| ApiError::invalid_request("Path contains invalid UTF-8 percent-encoding."))?;
    Ok(VaultPath::new(decoded.as_ref())?)
}

fn extract_raw_after_notes(uri: &OriginalUri, fallback: &str) -> String {
    let path = uri.0.path();
    if let Some(pos) = path.find("/notes/") {
        return path[pos + "/notes/".len()..].to_owned();
    }
    fallback.to_owned()
}

fn parse_note_subroute(raw_rest: &str) -> ApiResult<NoteSubRoute> {
    if let Some(p) = raw_rest.strip_suffix(":collab/sync") {
        return Ok(NoteSubRoute::CollabSync(decode_vault_path(p)?));
    }
    if let Some(p) = raw_rest.strip_suffix(":collab/flush") {
        return Ok(NoteSubRoute::CollabFlush(decode_vault_path(p)?));
    }
    if let Some(p) = raw_rest.strip_suffix(":collab") {
        return Ok(NoteSubRoute::CollabStatus(decode_vault_path(p)?));
    }
    if let Some(p) = raw_rest.strip_suffix(":duplicate") {
        return Ok(NoteSubRoute::Duplicate(decode_vault_path(p)?));
    }
    if let Some(p) = raw_rest.strip_suffix(":import-html") {
        return Ok(NoteSubRoute::ImportHtml(decode_vault_path(p)?));
    }
    if let Some(p) = raw_rest.strip_suffix(":outline") {
        return Ok(NoteSubRoute::Outline(decode_vault_path(p)?));
    }
    if let Some(p) = raw_rest.strip_suffix(":blocks") {
        return Ok(NoteSubRoute::Blocks(decode_vault_path(p)?));
    }
    if let Some(p) = raw_rest.strip_suffix(":links") {
        return Ok(NoteSubRoute::Links(decode_vault_path(p)?));
    }
    if let Some(p) = raw_rest.strip_suffix(":backlinks") {
        return Ok(NoteSubRoute::Backlinks(decode_vault_path(p)?));
    }
    if let Some(p) = raw_rest.strip_suffix(":properties") {
        return Ok(NoteSubRoute::Properties(decode_vault_path(p)?));
    }
    if let Some((p, raw_key)) = raw_rest.rsplit_once(":properties/") {
        let key = percent_decode_str(raw_key)
            .decode_utf8()
            .map_err(|_| ApiError::invalid_request("Invalid property key encoding."))?
            .into_owned();
        return Ok(NoteSubRoute::PropertyKey(decode_vault_path(p)?, key));
    }
    Ok(NoteSubRoute::Note(decode_vault_path(raw_rest)?))
}

#[derive(Deserialize, Default)]
pub struct NoteGetQuery {
    pub offset: Option<u64>,
    pub limit: Option<u64>,
    pub fragment: Option<String>,
}

pub async fn get_note_dispatch(
    State(state): State<Arc<AppState>>,
    uri: OriginalUri,
    headers: HeaderMap,
    Path((vault_id, rest)): Path<(String, String)>,
    Query(q): Query<NoteGetQuery>,
) -> ApiResult<Response> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::NotesRead,
    )
    .await?;

    let raw = extract_raw_after_notes(&uri, &rest);
    match parse_note_subroute(&raw)? {
        NoteSubRoute::Note(path) => {
            let doc: NoteDocumentDto = if q.offset.is_none() && q.limit.is_none() {
                if let Some((live_text, live_rev)) =
                    state.collab.live_text_and_revision(&managed.id, &path)
                {
                    let mut disk_doc = managed.read_note_disk(&path)?;
                    disk_doc.content = live_text.clone();
                    disk_doc.revision = live_rev;
                    disk_doc.sha256 =
                        Some(rustidian_core::snapshot::sha256_hex(live_text.as_bytes()));
                    disk_doc.bytes = live_text.len() as u64;
                    disk_doc.total_bytes = live_text.len() as u64;
                    disk_doc
                } else {
                    managed.read_note_disk(&path)?
                }
            } else {
                managed.read_note_disk_paged(&path, q.offset, q.limit)?
            };
            let mut resp_headers = HeaderMap::new();
            if let Ok(etag) = HeaderValue::from_str(&doc.revision.to_etag()) {
                resp_headers.insert(header::ETAG, etag);
            }
            Ok((StatusCode::OK, resp_headers, Json(doc)).into_response())
        }
        NoteSubRoute::Outline(path) => {
            let live = state.collab.live_text_and_revision(&managed.id, &path);
            Ok(Json(state.vaults.note_outline(&managed, &path, live)?).into_response())
        }
        NoteSubRoute::Blocks(path) => {
            let live = state.collab.live_text_and_revision(&managed.id, &path);
            Ok(Json(
                state
                    .vaults
                    .note_blocks(&managed, &path, q.fragment.as_deref(), live)?,
            )
            .into_response())
        }
        NoteSubRoute::Links(path) => {
            let live = state.collab.live_text_and_revision(&managed.id, &path);
            Ok(Json(state.vaults.note_links(&managed, &path, live)?).into_response())
        }
        NoteSubRoute::Backlinks(path) => {
            Ok(Json(state.vaults.note_backlinks(&managed, &path)).into_response())
        }
        NoteSubRoute::Properties(path) => {
            let (content, rev) = match state.collab.live_text_and_revision(&managed.id, &path) {
                Some(pair) => pair,
                None => {
                    let doc = managed.read_note_disk(&path)?;
                    (doc.content, doc.revision)
                }
            };
            Ok(Json(crate::vault_engine::VaultRegistry::extract_properties(
                &path, &content, rev,
            )?)
            .into_response())
        }
        NoteSubRoute::CollabStatus(path) => {
            Ok(Json(state.collab.note_status(&managed.id, &path)?).into_response())
        }
        _ => Err(ApiError::invalid_request(
            "Unsupported GET method on this note sub-resource.",
        )),
    }
}

pub async fn put_note_dispatch(
    State(state): State<Arc<AppState>>,
    uri: OriginalUri,
    headers: HeaderMap,
    Path((vault_id, rest)): Path<(String, String)>,
    Json(mut req): Json<SaveNoteRequest>,
) -> ApiResult<Response> {
    let (ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;

    let raw = extract_raw_after_notes(&uri, &rest);
    let NoteSubRoute::Note(path) = parse_note_subroute(&raw)? else {
        return Err(ApiError::invalid_request(
            "PUT is only valid on note document paths.",
        ));
    };

    let lock_id = req.lock_id.clone().or_else(|| extract_lock_id(&headers));
    state
        .locks
        .check_write_allowed(&managed.id, &path, lock_id.as_deref())?;

    req.path = Some(path.clone());
    if req.expected_revision.is_none() {
        req.expected_revision = extract_if_match(&headers);
    }
    if req.mutation_id.is_none() {
        req.mutation_id = extract_mutation_id(&headers);
    }
    req.lock_id = lock_id;

    let res = state
        .collab
        .put_note_with_collab(&managed.id, &path, req, &ctx.user_id)
        .await?;
    let status = if res.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    let mut resp_headers = HeaderMap::new();
    if let Ok(etag) = HeaderValue::from_str(&res.revision.to_etag()) {
        resp_headers.insert(header::ETAG, etag);
    }
    Ok((status, resp_headers, Json(res)).into_response())
}

pub async fn patch_note_dispatch(
    State(state): State<Arc<AppState>>,
    uri: OriginalUri,
    headers: HeaderMap,
    Path((vault_id, rest)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult<Response> {
    let (ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;

    let raw = extract_raw_after_notes(&uri, &rest);
    match parse_note_subroute(&raw)? {
        NoteSubRoute::Note(path) => {
            let mut req: NotePatchRequest = serde_json::from_slice(&body)?;
            let lock_id = req.lock_id.clone().or_else(|| extract_lock_id(&headers));
            state
                .locks
                .check_write_allowed(&managed.id, &path, lock_id.as_deref())?;
            req.path = Some(path.clone());
            if req.mutation_id.is_none() {
                req.mutation_id = extract_mutation_id(&headers);
            }
            req.lock_id = lock_id;
            let res = state
                .collab
                .patch_note(&managed.id, &path, req, &ctx.user_id)
                .await?;
            let mut resp_headers = HeaderMap::new();
            if let Ok(etag) = HeaderValue::from_str(&res.revision.to_etag()) {
                resp_headers.insert(header::ETAG, etag);
            }
            Ok((StatusCode::OK, resp_headers, Json(res)).into_response())
        }
        NoteSubRoute::PropertyKey(path, key) => {
            let lock_id = extract_lock_id(&headers);
            state
                .locks
                .check_write_allowed(&managed.id, &path, lock_id.as_deref())?;
            let patch: PropertyPatchRequest = serde_json::from_slice(&body)?;
            let expected = extract_if_match(&headers);
            let updated = state
                .collab
                .mutate_note_property(
                    &managed.id,
                    &path,
                    &key,
                    Some(patch.value),
                    expected.as_ref(),
                    &ctx.user_id,
                )
                .await?;
            Ok(Json(updated).into_response())
        }
        _ => Err(ApiError::invalid_request(
            "Unsupported PATCH target under /notes/.",
        )),
    }
}

pub async fn post_note_dispatch(
    State(state): State<Arc<AppState>>,
    uri: OriginalUri,
    headers: HeaderMap,
    Path((vault_id, rest)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult<Response> {
    let raw = extract_raw_after_notes(&uri, &rest);
    match parse_note_subroute(&raw)? {
        NoteSubRoute::Duplicate(path) => {
            let (_ctx, managed, _rec, _eff) = auth_vault(
                &state,
                &headers,
                &vault_id,
                VaultPermission::Write,
                OAuthScope::NotesWrite,
            )
            .await?;
            state.collab.preflush_subtree(&managed.id, &path).await;
            let dest = state.vaults.duplicate_note(&managed, &path)?;
            Ok((
                StatusCode::CREATED,
                Json(serde_json::json!({ "path": dest })),
            )
                .into_response())
        }
        NoteSubRoute::ImportHtml(_placeholder) => {
            let (_ctx, managed, _rec, _eff) = auth_vault(
                &state,
                &headers,
                &vault_id,
                VaultPermission::Write,
                OAuthScope::NotesWrite,
            )
            .await?;
            let req: ImportHtmlRequest = serde_json::from_slice(&body)?;
            let doc = state.vaults.import_html(&managed, req)?;
            Ok((StatusCode::CREATED, Json(doc)).into_response())
        }
        NoteSubRoute::CollabSync(path) => {
            let req: CollabSyncRequest = serde_json::from_slice(&body)?;
            let needs_write = !req.updates_b64.is_empty() || req.flush;
            let (ctx, managed, _rec, eff) = auth_vault(
                &state,
                &headers,
                &vault_id,
                if needs_write {
                    VaultPermission::Write
                } else {
                    VaultPermission::Read
                },
                if needs_write {
                    OAuthScope::NotesWrite
                } else {
                    OAuthScope::NotesRead
                },
            )
            .await?;
            if needs_write {
                let lock_id = req.lock_id.clone().or_else(|| extract_lock_id(&headers));
                state
                    .locks
                    .check_write_allowed(&managed.id, &path, lock_id.as_deref())?;
            }
            let resp = state
                .collab
                .sync_note_http(&managed.id, &path, req, eff.can_write(), &ctx.user_id)
                .await?;
            Ok(Json(resp).into_response())
        }
        NoteSubRoute::CollabFlush(path) => {
            let (_ctx, managed, _rec, _eff) = auth_vault(
                &state,
                &headers,
                &vault_id,
                VaultPermission::Write,
                OAuthScope::NotesWrite,
            )
            .await?;
            let req: CollabFlushRequest = if body.is_empty() {
                CollabFlushRequest::default()
            } else {
                serde_json::from_slice(&body)?
            };
            let resp = state
                .collab
                .flush_note(&managed.id, &path, req.capture_recovery)
                .await?;
            Ok(Json(resp).into_response())
        }
        _ => Err(ApiError::invalid_request(
            "Unsupported POST target under /notes/.",
        )),
    }
}

pub async fn delete_note_dispatch(
    State(state): State<Arc<AppState>>,
    uri: OriginalUri,
    headers: HeaderMap,
    Path((vault_id, rest)): Path<(String, String)>,
) -> ApiResult<Response> {
    let (ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;

    let raw = extract_raw_after_notes(&uri, &rest);
    match parse_note_subroute(&raw)? {
        NoteSubRoute::PropertyKey(path, key) => {
            let lock_id = extract_lock_id(&headers);
            state
                .locks
                .check_write_allowed(&managed.id, &path, lock_id.as_deref())?;
            let expected = extract_if_match(&headers);
            let updated = state
                .collab
                .mutate_note_property(
                    &managed.id,
                    &path,
                    &key,
                    None,
                    expected.as_ref(),
                    &ctx.user_id,
                )
                .await?;
            Ok(Json(updated).into_response())
        }
        _ => Err(ApiError::invalid_request(
            "Use POST /entries/trash to delete notes; DELETE is supported on :properties/{key}.",
        )),
    }
}

pub fn extract_if_match(headers: &HeaderMap) -> Option<Revision> {
    headers
        .get(header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "*")
        .map(Revision::from_etag)
}

pub fn extract_lock_id(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-rustidian-lock-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

pub fn extract_mutation_id(headers: &HeaderMap) -> Option<MutationId> {
    headers
        .get("x-rustidian-mutation-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| MutationId::new(s.to_owned()))
}
