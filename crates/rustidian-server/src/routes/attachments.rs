//! Attachment listing, import, byte-range streaming (`206 Partial Content`), and CAS upload.

use crate::{
    error::{ApiError, ApiResult},
    routes::{
        notes::{extract_if_match, extract_lock_id},
        vaults::auth_vault,
    },
    state::AppState,
};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use rustidian_protocol::{
    AttachmentSummary, ImportAttachmentRequest, OAuthScope, VaultPath, VaultPermission,
};
use std::sync::Arc;

pub async fn list_attachments(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
) -> ApiResult<Json<Vec<AttachmentSummary>>> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::NotesRead,
    )
    .await?;
    Ok(Json(state.vaults.list_attachments(&managed)))
}

pub async fn import_attachment(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Json(req): Json<ImportAttachmentRequest>,
) -> ApiResult<(StatusCode, Json<AttachmentSummary>)> {
    let (_ctx, managed, rec, _eff) = auth_vault(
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
    let summary = state.vaults.import_attachment(&managed, &rec, req)?;
    Ok((StatusCode::CREATED, Json(summary)))
}

pub async fn get_attachment(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((vault_id, raw_path)): Path<(String, String)>,
) -> ApiResult<Response> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::NotesRead,
    )
    .await?;
    let path = VaultPath::new(&raw_path)?;
    let (bytes, mime, rev, _sha) = state.vaults.read_attachment(&managed, &path)?;
    let total = bytes.len();

    let mut resp_headers = HeaderMap::new();
    if let Ok(ct) = HeaderValue::from_str(&mime) {
        resp_headers.insert(header::CONTENT_TYPE, ct);
    }
    if let Ok(etag) = HeaderValue::from_str(&rev.to_etag()) {
        resp_headers.insert(header::ETAG, etag);
    }
    resp_headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));

    if let Some(range_hdr) = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
        && let Some((start, end)) = parse_single_byte_range(range_hdr, total)
    {
        let slice = bytes[start..=end].to_vec();
        if let Ok(cr) = HeaderValue::from_str(&format!("bytes {start}-{end}/{total}")) {
            resp_headers.insert(header::CONTENT_RANGE, cr);
        }
        return Ok((StatusCode::PARTIAL_CONTENT, resp_headers, slice).into_response());
    }

    Ok((StatusCode::OK, resp_headers, bytes).into_response())
}

pub async fn put_attachment(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((vault_id, raw_path)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult<Response> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;
    let path = VaultPath::new(&raw_path)?;
    let lock_id = extract_lock_id(&headers);
    state
        .locks
        .check_write_allowed(&managed.id, &path, lock_id.as_deref())?;

    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let expected = extract_if_match(&headers);

    let summary = state.vaults.put_attachment(
        &managed,
        &path,
        body.to_vec(),
        content_type.as_deref(),
        expected.as_ref(),
    )?;
    let mut resp_headers = HeaderMap::new();
    if let Ok(etag) = HeaderValue::from_str(&summary.revision.to_etag()) {
        resp_headers.insert(header::ETAG, etag);
    }
    Ok((StatusCode::OK, resp_headers, Json(summary)).into_response())
}

fn parse_single_byte_range(header: &str, total: usize) -> Option<(usize, usize)> {
    if total == 0 {
        return None;
    }
    let spec = header.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (start_s, end_s) = spec.split_once('-')?;
    if start_s.is_empty() {
        let suffix: usize = end_s.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: usize = start_s.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if end_s.is_empty() {
        total - 1
    } else {
        end_s.parse::<usize>().ok()?.min(total - 1)
    };
    if start <= end {
        Some((start, end))
    } else {
        None
    }
}

#[allow(dead_code)]
fn _err_use(_: ApiError) {}
