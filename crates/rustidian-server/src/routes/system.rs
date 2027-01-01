//! System discovery & URI resolution routes:
//! - `GET /v1/health`
//! - `GET /v1/capabilities`
//! - `POST /v1/uri/resolve`

use crate::{
    auth::ResourceKind,
    error::{ApiError, ApiResult},
    state::AppState,
};
use axum::{Json, extract::State, http::HeaderMap};
use chrono::Utc;
use rustidian_core::url_scheme;
use rustidian_protocol::{
    AppUriScheme, AuthMode, HealthResponse, HealthStatus, OAuthScope, ResolveUriRequest,
    ResolvedAppUri, ServerCapabilities, ServerFeatures, VaultPath, VaultPermission,
};
use std::sync::Arc;

pub async fn health(State(state): State<Arc<AppState>>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: HealthStatus::Ok,
        uptime_seconds: state.started_at.elapsed().as_secs(),
        timestamp: Some(Utc::now()),
    })
}

pub async fn capabilities(State(state): State<Arc<AppState>>) -> Json<ServerCapabilities> {
    let auth_mode = state.config.auth_mode;
    let issuer = match auth_mode {
        AuthMode::None => None,
        AuthMode::OAuth2Embedded => Some(state.config.effective_base_url()),
        AuthMode::OAuth2External => state.config.external_idp_issuer.clone(),
    };
    Json(ServerCapabilities {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        api_version: "v1".into(),
        auth_mode,
        issuer,
        mcp_protocol_versions: vec![
            "2025-11-25".into(),
            "2025-06-18".into(),
            "2025-03-26".into(),
        ],
        features: ServerFeatures {
            oauth_dcr: auth_mode == AuthMode::OAuth2Embedded,
            oauth_cimd: auth_mode == AuthMode::OAuth2Embedded,
            sse_events: true,
            realtime_collab: true,
            file_recovery: true,
            dataview_table: true,
            excalidraw: true,
            html_import: true,
            paged_large_files: true,
        },
        limits: state.config.limits.clone(),
    })
}

pub async fn resolve_uri(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ResolveUriRequest>,
) -> ApiResult<Json<ResolvedAppUri>> {
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::VaultsRead, ResourceKind::ApiV1)?;

    let scheme = if req.uri.starts_with("rustidian://") {
        AppUriScheme::Rustidian
    } else if req.uri.starts_with("obsidian://") {
        AppUriScheme::Obsidian
    } else {
        return Err(ApiError::invalid_request(
            "URI must start with obsidian:// or rustidian://.",
        ));
    };

    let parsed = url_scheme::parse(&req.uri).map_err(ApiError::invalid_request)?;

    let action = parsed.action;
    let vault_hint = parsed.vault;
    let file_hint = parsed.file.or(parsed.path);
    let heading_hint = parsed.fragment;

    let all_vaults = state.store.list_vaults()?;
    let target_vault = if let Some(hint) = vault_hint.as_deref() {
        all_vaults
            .into_iter()
            .find(|v| v.id.as_str() == hint || v.name.eq_ignore_ascii_case(hint))
    } else if let Some(cur) = req.current_vault_id.as_ref() {
        all_vaults.into_iter().find(|v| &v.id == cur)
    } else {
        all_vaults.into_iter().next()
    }
    .ok_or_else(|| ApiError::not_found("No matching vault found for URI."))?;

    state.auth.authorize_vault(
        &ctx,
        &target_vault.id,
        target_vault.default_permission,
        VaultPermission::Read,
        OAuthScope::VaultsRead,
        ResourceKind::ApiV1,
    )?;

    let resolved_path = if let Some(f) = file_hint {
        let (managed, _) = state.vaults.get(&target_vault.id)?;
        let res = state.vaults.resolve_link(&managed, None, &f);
        res.path.or_else(|| VaultPath::new(&f).ok())
    } else {
        None
    };

    Ok(Json(ResolvedAppUri {
        scheme,
        action,
        vault_id: target_vault.id,
        path: resolved_path,
        fragment: heading_hint,
    }))
}
