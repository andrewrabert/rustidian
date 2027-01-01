//! Note aids routes: templates, daily, periodic, unique, and random notes.

use crate::{
    error::{ApiError, ApiResult},
    routes::vaults::auth_vault,
    state::AppState,
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::HeaderMap,
};
use rustidian_protocol::{
    DailyNoteRequest, NoteAidDocumentDto, OAuthScope, PeriodicGranularity, PeriodicNoteRequest,
    RandomNoteResponse, TemplateRenderRequest, TemplateRenderResponse, TemplateSummaryDto,
    UniqueNoteRequest, UniqueNoteResponse, VaultPath, VaultPermission,
};
use serde::Deserialize;
use std::sync::Arc;

pub async fn list_templates(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
) -> ApiResult<Json<Vec<TemplateSummaryDto>>> {
    let (_ctx, managed, rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::NotesRead,
    )
    .await?;
    Ok(Json(state.vaults.list_templates(&managed, &rec)?))
}

pub async fn render_template(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Json(req): Json<TemplateRenderRequest>,
) -> ApiResult<Json<TemplateRenderResponse>> {
    let (_ctx, managed, rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::NotesRead,
    )
    .await?;
    let rendered = state.vaults.render_template(
        &managed,
        &rec,
        req.template_path.as_ref(),
        req.snippet.as_deref(),
        &req.title,
        req.now,
    )?;
    Ok(Json(TemplateRenderResponse { rendered }))
}

pub async fn open_or_create_daily(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    body: Option<Json<DailyNoteRequest>>,
) -> ApiResult<Json<NoteAidDocumentDto>> {
    let (_ctx, managed, rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;
    let req = body.map(|b| b.0).unwrap_or_default();
    Ok(Json(
        state
            .vaults
            .open_or_create_daily(&managed, &rec, req.date, req.now)?,
    ))
}

pub async fn open_or_create_periodic(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((vault_id, periodicity)): Path<(String, String)>,
    body: Option<Json<PeriodicNoteRequest>>,
) -> ApiResult<Json<NoteAidDocumentDto>> {
    let (_ctx, managed, rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;
    let gran = match periodicity.to_ascii_lowercase().as_str() {
        "weekly" => PeriodicGranularity::Weekly,
        "monthly" => PeriodicGranularity::Monthly,
        "quarterly" => PeriodicGranularity::Quarterly,
        "yearly" => PeriodicGranularity::Yearly,
        other => {
            return Err(ApiError::invalid_request(format!(
                "Unsupported periodicity '{other}'; expected weekly, monthly, quarterly, or yearly."
            )));
        }
    };
    let (date, now) = match body {
        Some(Json(r)) => (r.date, r.now),
        None => (None, None),
    };
    Ok(Json(state.vaults.open_or_create_periodic(
        &managed, &rec, gran, date, now,
    )?))
}

pub async fn create_unique_note(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    body: Option<Json<UniqueNoteRequest>>,
) -> ApiResult<Json<UniqueNoteResponse>> {
    let (_ctx, managed, rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Write,
        OAuthScope::NotesWrite,
    )
    .await?;
    let req = body.map(|b| b.0).unwrap_or_default();
    Ok(Json(state.vaults.create_unique_note(&managed, &rec, req)?))
}

#[derive(Deserialize, Default)]
pub struct RandomQuery {
    pub exclude: Option<String>,
}

pub async fn pick_random_note(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Query(q): Query<RandomQuery>,
) -> ApiResult<Json<RandomNoteResponse>> {
    let (_ctx, managed, _rec, _eff) = auth_vault(
        &state,
        &headers,
        &vault_id,
        VaultPermission::Read,
        OAuthScope::NotesRead,
    )
    .await?;
    let excl = q
        .exclude
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(VaultPath::new)
        .transpose()?;
    let path = state.vaults.pick_random_note(&managed, excl.as_ref());
    Ok(Json(RandomNoteResponse { path }))
}
