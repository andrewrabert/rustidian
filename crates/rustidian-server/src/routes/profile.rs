//! Synced user profile endpoints (`/v1/profile/*`).

use crate::{auth::ResourceKind, error::ApiResult, state::AppState};
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use chrono::Utc;
use rustidian_core::snapshot::sha256_revision;
use rustidian_protocol::{
    DrawingLibraryDto, FrecencyDto, FrecencyEntryDto, FrecencyRecordRequest, HomeNoteDto,
    HomeNoteTargetDto, HotkeysDto, OAuthScope, ProfilePreferencesDto, ProfilePreferencesPatch,
    ThemeCssDto,
};
use serde::Deserialize;
use std::{collections::BTreeMap, sync::Arc};

pub async fn get_preferences(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<ProfilePreferencesDto>> {
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::ProfileRead, ResourceKind::ApiV1)?;
    let prof = state.store.get_profile(&ctx.user_id)?;
    Ok(Json(ProfilePreferencesDto {
        revision: prof.preferences_revision,
        preferences: prof.preferences,
    }))
}

pub async fn patch_preferences(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(patch): Json<ProfilePreferencesPatch>,
) -> ApiResult<Json<ProfilePreferencesDto>> {
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::ProfileWrite, ResourceKind::ApiV1)?;
    let mut prof = state.store.get_profile(&ctx.user_id)?;
    if patch.palette.is_some() {
        prof.preferences.palette = patch.palette;
    }
    if patch.appearance.is_some() {
        prof.preferences.appearance = patch.appearance;
    }
    if patch.button_outlines.is_some() {
        prof.preferences.button_outlines = patch.button_outlines;
    }
    if patch.fonts.is_some() {
        prof.preferences.fonts = patch.fonts;
    }
    if patch.font_size.is_some() {
        prof.preferences.font_size = patch.font_size;
    }
    if patch.math_percent.is_some() {
        prof.preferences.math_percent = patch.math_percent;
    }
    if patch.autosave.is_some() {
        prof.preferences.autosave = patch.autosave;
    }
    if patch.autosave_delay_ms.is_some() {
        prof.preferences.autosave_delay_ms = patch.autosave_delay_ms;
    }
    if patch.confirm_trash.is_some() {
        prof.preferences.confirm_trash = patch.confirm_trash;
    }
    if patch.editor.is_some() {
        prof.preferences.editor = patch.editor;
    }
    if patch.ribbon_shortcuts.is_some() {
        prof.preferences.ribbon_shortcuts = patch.ribbon_shortcuts;
    }
    if patch.sidebar_layout.is_some() {
        prof.preferences.sidebar_layout = patch.sidebar_layout;
    }
    let bytes = serde_json::to_vec(&prof.preferences)?;
    prof.preferences_revision = sha256_revision(&bytes);
    state.store.put_profile(&ctx.user_id, &prof)?;
    Ok(Json(ProfilePreferencesDto {
        revision: prof.preferences_revision,
        preferences: prof.preferences,
    }))
}

pub async fn get_theme_css(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<ThemeCssDto>> {
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::ProfileRead, ResourceKind::ApiV1)?;
    let prof = state.store.get_profile(&ctx.user_id)?;
    Ok(Json(ThemeCssDto {
        revision: prof.theme_css_revision,
        css: prof.theme_css,
    }))
}

#[derive(Deserialize)]
pub struct PutThemeCssBody {
    pub css: String,
}

pub async fn put_theme_css(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<PutThemeCssBody>,
) -> ApiResult<Json<ThemeCssDto>> {
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::ProfileWrite, ResourceKind::ApiV1)?;
    let mut prof = state.store.get_profile(&ctx.user_id)?;
    prof.theme_css_revision = sha256_revision(body.css.as_bytes());
    prof.theme_css = body.css;
    state.store.put_profile(&ctx.user_id, &prof)?;
    Ok(Json(ThemeCssDto {
        revision: prof.theme_css_revision,
        css: prof.theme_css,
    }))
}

pub async fn get_hotkeys(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<HotkeysDto>> {
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::ProfileRead, ResourceKind::ApiV1)?;
    let prof = state.store.get_profile(&ctx.user_id)?;
    Ok(Json(HotkeysDto {
        revision: prof.hotkeys_revision,
        bindings: prof.hotkeys,
    }))
}

#[derive(Deserialize)]
pub struct PutHotkeysBody {
    pub bindings: BTreeMap<String, Vec<String>>,
}

pub async fn put_hotkeys(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<PutHotkeysBody>,
) -> ApiResult<Json<HotkeysDto>> {
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::ProfileWrite, ResourceKind::ApiV1)?;
    let mut prof = state.store.get_profile(&ctx.user_id)?;
    let bytes = serde_json::to_vec(&body.bindings)?;
    prof.hotkeys_revision = sha256_revision(&bytes);
    prof.hotkeys = body.bindings;
    state.store.put_profile(&ctx.user_id, &prof)?;
    Ok(Json(HotkeysDto {
        revision: prof.hotkeys_revision,
        bindings: prof.hotkeys,
    }))
}

pub async fn get_home_note(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<HomeNoteDto>> {
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::ProfileRead, ResourceKind::ApiV1)?;
    let prof = state.store.get_profile(&ctx.user_id)?;
    Ok(Json(HomeNoteDto {
        revision: prof.home_note_revision,
        target: prof.home_note,
    }))
}

#[derive(Deserialize)]
pub struct PutHomeNoteBody {
    pub target: Option<HomeNoteTargetDto>,
}

pub async fn put_home_note(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<PutHomeNoteBody>,
) -> ApiResult<Json<HomeNoteDto>> {
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::ProfileWrite, ResourceKind::ApiV1)?;
    let mut prof = state.store.get_profile(&ctx.user_id)?;
    let bytes = serde_json::to_vec(&body.target)?;
    prof.home_note_revision = sha256_revision(&bytes);
    prof.home_note = body.target;
    state.store.put_profile(&ctx.user_id, &prof)?;
    Ok(Json(HomeNoteDto {
        revision: prof.home_note_revision,
        target: prof.home_note,
    }))
}

#[derive(Deserialize, Default)]
pub struct FrecencyQuery {
    pub limit: Option<usize>,
}

pub async fn get_frecency(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<FrecencyQuery>,
) -> ApiResult<Json<FrecencyDto>> {
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::ProfileRead, ResourceKind::ApiV1)?;
    let prof = state.store.get_profile(&ctx.user_id)?;
    let mut entries = prof.frecency;
    entries.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.last_opened_epoch.cmp(&a.last_opened_epoch))
    });
    if let Some(lim) = q.limit {
        entries.truncate(lim);
    }
    Ok(Json(FrecencyDto { entries }))
}

pub async fn record_frecency(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<FrecencyRecordRequest>,
) -> ApiResult<StatusCode> {
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::ProfileWrite, ResourceKind::ApiV1)?;
    let mut prof = state.store.get_profile(&ctx.user_id)?;
    let now_epoch = Utc::now().timestamp();
    for item in req.opens {
        let ts = item.opened_at_epoch.unwrap_or(now_epoch);
        if let Some(existing) = prof
            .frecency
            .iter_mut()
            .find(|e| e.vault_id == item.vault_id && e.path == item.path)
        {
            existing.count += 1;
            existing.last_opened_epoch = ts;
            existing.score = existing.count as f64;
        } else {
            prof.frecency.push(FrecencyEntryDto {
                vault_id: item.vault_id,
                path: item.path,
                count: 1,
                last_opened_epoch: ts,
                score: 1.0,
            });
        }
    }
    state.store.put_profile(&ctx.user_id, &prof)?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn get_drawing_library(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<DrawingLibraryDto>> {
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::ProfileRead, ResourceKind::ApiV1)?;
    let prof = state.store.get_profile(&ctx.user_id)?;
    Ok(Json(prof.drawing_library))
}

pub async fn put_drawing_library(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(mut lib): Json<DrawingLibraryDto>,
) -> ApiResult<Json<DrawingLibraryDto>> {
    let ctx = state
        .auth
        .authenticate(&headers, ResourceKind::ApiV1)
        .await?;
    state
        .auth
        .require_scope(&ctx, OAuthScope::ProfileWrite, ResourceKind::ApiV1)?;
    let mut prof = state.store.get_profile(&ctx.user_id)?;
    let bytes = serde_json::to_vec(&lib.library_items)?;
    lib.revision = sha256_revision(&bytes);
    prof.drawing_library = lib.clone();
    state.store.put_profile(&ctx.user_id, &prof)?;
    Ok(Json(lib))
}
