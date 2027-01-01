//! File recovery routes (`/v1/vaults/{vault_id}/recovery/*`).

use crate::{
    error::{ApiError, ApiResult},
    routes::vaults::auth_vault,
    state::AppState,
};
use axum::{
    Json,
    body::Bytes,
    extract::{OriginalUri, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use percent_encoding::percent_decode_str;
use rustidian_protocol::{
    ConflictResolution, OAuthScope, RecoveryFileDto, RecoveryRestoreRequest, VaultPath,
    VaultPermission,
};
use serde::Deserialize;
use std::sync::Arc;

pub async fn list_recovery_files(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
) -> ApiResult<Json<Vec<RecoveryFileDto>>> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::RecoveryRead,
    )
    .await?;
    Ok(Json(state.vaults.recovery_list_files(&managed)?))
}

pub async fn clear_recovery(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
) -> ApiResult<StatusCode> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Admin,
        OAuthScope::RecoveryWrite,
    )
    .await?;
    state.vaults.recovery_clear(&managed)?;
    Ok(StatusCode::NO_CONTENT)
}

enum RecoverySubRoute {
    Versions(VaultPath),
    Version(VaultPath, u64),
    VersionDiff(VaultPath, u64),
    VersionRestore(VaultPath, u64),
}

fn extract_raw_after_recovery_files(uri: &OriginalUri, fallback: &str) -> String {
    let p = uri.0.path();
    if let Some(pos) = p.find("/recovery/files/") {
        return p[pos + "/recovery/files/".len()..].to_owned();
    }
    fallback.to_owned()
}

fn decode_path(raw: &str) -> ApiResult<VaultPath> {
    let decoded = percent_decode_str(raw)
        .decode_utf8()
        .map_err(|_| ApiError::invalid_request("Invalid UTF-8 in recovery path."))?;
    Ok(VaultPath::new(decoded.as_ref())?)
}

fn parse_recovery_subroute(raw: &str) -> ApiResult<RecoverySubRoute> {
    if let Some(prefix) = raw.strip_suffix("/versions") {
        return Ok(RecoverySubRoute::Versions(decode_path(prefix)?));
    }
    if let Some(before_diff) = raw.strip_suffix("/diff")
        && let Some((path_raw, ver_raw)) = before_diff.rsplit_once("/versions/")
    {
        let vid: u64 = ver_raw
            .parse()
            .map_err(|_| ApiError::invalid_request("Invalid recovery version_id."))?;
        return Ok(RecoverySubRoute::VersionDiff(decode_path(path_raw)?, vid));
    }
    if let Some(before_restore) = raw.strip_suffix("/restore")
        && let Some((path_raw, ver_raw)) = before_restore.rsplit_once("/versions/")
    {
        let vid: u64 = ver_raw
            .parse()
            .map_err(|_| ApiError::invalid_request("Invalid recovery version_id."))?;
        return Ok(RecoverySubRoute::VersionRestore(
            decode_path(path_raw)?,
            vid,
        ));
    }
    if let Some((path_raw, ver_raw)) = raw.rsplit_once("/versions/") {
        let vid: u64 = ver_raw
            .parse()
            .map_err(|_| ApiError::invalid_request("Invalid recovery version_id."))?;
        return Ok(RecoverySubRoute::Version(decode_path(path_raw)?, vid));
    }
    Err(ApiError::not_found("Unknown recovery path."))
}

#[derive(Deserialize, Default)]
pub struct DiffQuery {
    pub against: Option<String>,
}

pub async fn get_recovery_file_dispatch(
    State(state): State<Arc<AppState>>,
    uri: OriginalUri,
    headers: HeaderMap,
    Path((vault_id, rest)): Path<(String, String)>,
    Query(q): Query<DiffQuery>,
) -> ApiResult<Response> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::RecoveryRead,
    )
    .await?;

    let raw = extract_raw_after_recovery_files(&uri, &rest);
    match parse_recovery_subroute(&raw)? {
        RecoverySubRoute::Versions(path) => {
            Ok(Json(state.vaults.recovery_list_versions(&managed, &path)?).into_response())
        }
        RecoverySubRoute::Version(path, vid) => {
            Ok(Json(state.vaults.recovery_read_version(&managed, &path, vid)?).into_response())
        }
        RecoverySubRoute::VersionDiff(path, vid) => Ok(Json(state.vaults.recovery_diff_version(
            &managed,
            &path,
            vid,
            q.against.as_deref(),
        )?)
        .into_response()),
        RecoverySubRoute::VersionRestore(_, _) => Err(ApiError::invalid_request(
            "Use POST to restore a recovery version.",
        )),
    }
}

#[derive(Deserialize)]
struct CaptureBody {
    content: String,
    #[serde(default)]
    force: bool,
}

#[derive(Deserialize, Default)]
struct RestoreBody {
    #[serde(default)]
    on_conflict: ConflictResolution,
}

pub async fn post_recovery_file_dispatch(
    State(state): State<Arc<AppState>>,
    uri: OriginalUri,
    headers: HeaderMap,
    Path((vault_id, rest)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult<Response> {
    let (_ctx, managed, rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::RecoveryWrite,
    )
    .await?;

    let raw = extract_raw_after_recovery_files(&uri, &rest);
    match parse_recovery_subroute(&raw)? {
        RecoverySubRoute::Versions(path) => {
            let req: CaptureBody = serde_json::from_slice(&body)?;
            let (captured, version_id) =
                state
                    .vaults
                    .recovery_capture(&managed, &rec, &path, &req.content, req.force)?;
            Ok((
                StatusCode::CREATED,
                Json(serde_json::json!({
                    "captured": captured,
                    "version_id": version_id,
                })),
            )
                .into_response())
        }
        RecoverySubRoute::VersionRestore(path, vid) => {
            let rb: RestoreBody = if body.is_empty() {
                RestoreBody::default()
            } else {
                serde_json::from_slice(&body)?
            };
            let doc = state.vaults.recovery_restore(
                &managed,
                RecoveryRestoreRequest {
                    path,
                    version_id: vid,
                    on_conflict: rb.on_conflict,
                },
            )?;
            Ok(Json(doc).into_response())
        }
        _ => Err(ApiError::invalid_request(
            "Unsupported POST target under /recovery/files/.",
        )),
    }
}
