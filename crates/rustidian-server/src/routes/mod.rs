//! Axum router assembly for all 125 `/v1/*` + 9 Discovery/OAuth routes + optional Stage 4b MCP hook.

pub mod account;
pub mod admin;
pub mod attachments;
pub mod collab;
pub mod entries;
pub mod graph;
pub mod note_aids;
pub mod notes;
pub mod oauth;
pub mod profile;
pub mod recovery;
pub mod search;
pub mod system;
pub mod vault_state;
pub mod vaults;

use crate::state::AppState;
use axum::{
    Router,
    extract::DefaultBodyLimit,
    http::{HeaderName, HeaderValue, Method, header},
    routing::{delete, get, patch, post, put},
};
use std::sync::Arc;
use tower_http::cors::{AllowOrigin, CorsLayer};

/// Builds the complete `rustidian-server` Axum router including `/v1/*`, OAuth/Discovery, and `/mcp`.
pub fn build_router(state: Arc<AppState>) -> Router {
    build_router_with_mcp(state, Some(crate::mcp::http::router()))
}

/// Builds the internal `/v1/*` + Discovery/OAuth Axum router without `/mcp`
/// (used by `mcp::dispatch` for zero-duplication internal tool/resource execution).
pub fn build_v1_router(state: Arc<AppState>) -> Router {
    build_router_with_mcp(state, None)
}

/// Builds the complete `rustidian-server` Axum router, optionally merging a Stage 4b MCP
/// sub-router (`Router<Arc<AppState>>`) that shares `AppState`, CORS, and body limits.
pub fn build_router_with_mcp(
    state: Arc<AppState>,
    mcp_router: Option<Router<Arc<AppState>>>,
) -> Router {
    let max_body = state
        .config
        .limits
        .max_attachment_bytes
        .max(state.config.limits.max_note_bytes) as usize
        + 1024 * 1024;

    let mut router: Router<Arc<AppState>> = Router::new()
        // --- System & URI Resolution ---
        .route("/v1/health", get(system::health))
        .route("/v1/capabilities", get(system::capabilities))
        .route("/v1/uri/resolve", post(system::resolve_uri))
        // --- 9 Discovery & OAuth 2.1 Endpoints ---
        .route(
            "/.well-known/oauth-protected-resource",
            get(oauth::protected_resource_v1),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(oauth::protected_resource_mcp),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(oauth::authorization_server_metadata),
        )
        .route("/.well-known/jwks.json", get(oauth::jwks))
        .route("/oauth/register", post(oauth::register_client))
        .route(
            "/oauth/authorize",
            get(oauth::authorize_get).post(oauth::authorize_post),
        )
        .route("/oauth/token", post(oauth::token_endpoint))
        .route("/oauth/revoke", post(oauth::revoke_endpoint))
        // --- Self-Service Account (`/v1/me/*`) ---
        .route("/v1/me", get(account::get_me).patch(account::update_me))
        .route("/v1/me/password", post(account::change_password))
        .route("/v1/me/sessions", get(account::list_sessions))
        .route(
            "/v1/me/sessions/{session_id}",
            delete(account::revoke_session),
        )
        .route(
            "/v1/me/tokens",
            get(account::list_tokens).post(account::create_token),
        )
        .route("/v1/me/tokens/{token_id}", delete(account::revoke_token))
        .route("/v1/me/oauth-consents", get(account::list_oauth_consents))
        .route(
            "/v1/me/oauth-consents/{client_id}",
            delete(account::revoke_oauth_consent),
        )
        // --- Admin (`/v1/admin/*`) ---
        .route(
            "/v1/admin/users",
            get(admin::list_users).post(admin::create_user),
        )
        .route(
            "/v1/admin/users/{user_id}",
            get(admin::get_user)
                .patch(admin::update_user)
                .delete(admin::delete_user),
        )
        .route(
            "/v1/admin/users/{user_id}/reset-password",
            post(admin::reset_user_password),
        )
        .route(
            "/v1/admin/users/{user_id}/sessions",
            delete(admin::revoke_user_sessions),
        )
        .route(
            "/v1/admin/users/{user_id}/vault-grants",
            get(admin::list_user_vault_grants),
        )
        .route(
            "/v1/admin/users/{user_id}/vault-grants/{vault_id}",
            put(admin::set_user_vault_grant).delete(admin::delete_user_vault_grant),
        )
        .route(
            "/v1/admin/invites",
            get(admin::list_invites).post(admin::create_invite),
        )
        .route(
            "/v1/admin/invites/{invite_id}",
            delete(admin::revoke_invite),
        )
        .route("/v1/admin/oauth-clients", get(admin::list_oauth_clients))
        .route(
            "/v1/admin/oauth-clients/{client_id}",
            delete(admin::revoke_oauth_client),
        )
        .route("/v1/admin/audit-log", get(admin::list_audit_log))
        .route(
            "/v1/admin/collab/sessions",
            get(admin::admin_list_collab_sessions),
        )
        .route(
            "/v1/admin/collab/sessions/{session_id}",
            delete(admin::admin_disconnect_collab_session),
        )
        // --- Synced User Profile (`/v1/profile/*`) ---
        .route(
            "/v1/profile/preferences",
            get(profile::get_preferences).patch(profile::patch_preferences),
        )
        .route(
            "/v1/profile/theme-css",
            get(profile::get_theme_css).put(profile::put_theme_css),
        )
        .route(
            "/v1/profile/hotkeys",
            get(profile::get_hotkeys).put(profile::put_hotkeys),
        )
        .route(
            "/v1/profile/home-note",
            get(profile::get_home_note).put(profile::put_home_note),
        )
        .route(
            "/v1/profile/frecency",
            get(profile::get_frecency).post(profile::record_frecency),
        )
        .route(
            "/v1/profile/drawing-library",
            get(profile::get_drawing_library).put(profile::put_drawing_library),
        )
        // --- Vault Catalog & Sync ---
        .route(
            "/v1/vaults",
            get(vaults::list_vaults).post(vaults::create_vault),
        )
        .route(
            "/v1/vaults/{vault_id}",
            get(vaults::get_vault)
                .patch(vaults::update_vault)
                .delete(vaults::delete_vault),
        )
        .route("/v1/vaults/{vault_id}/status", get(vaults::vault_status))
        .route("/v1/vaults/{vault_id}/reindex", post(vaults::reindex_vault))
        .route("/v1/vaults/{vault_id}/config", get(vaults::vault_config))
        .route("/v1/vaults/{vault_id}/tree", get(vaults::vault_tree))
        .route("/v1/vaults/{vault_id}/events", get(vaults::vault_events))
        .route(
            "/v1/vaults/{vault_id}/settings",
            get(vaults::get_settings).patch(vaults::patch_settings),
        )
        // --- Notes & Custom Methods (`:duplicate`, `:outline`, `:properties`, `:collab`, etc.) ---
        .route(
            "/v1/vaults/{vault_id}/notes",
            get(notes::list_notes).post(notes::create_note),
        )
        .route(
            "/v1/vaults/{vault_id}/notes/{*rest}",
            get(notes::get_note_dispatch)
                .put(notes::put_note_dispatch)
                .patch(notes::patch_note_dispatch)
                .post(notes::post_note_dispatch)
                .delete(notes::delete_note_dispatch),
        )
        // --- Folders, Drawings, Entries & Trash ---
        .route(
            "/v1/vaults/{vault_id}/folders",
            post(entries::create_folder),
        )
        .route(
            "/v1/vaults/{vault_id}/folders/copy",
            post(entries::copy_entry),
        )
        .route(
            "/v1/vaults/{vault_id}/drawings",
            post(entries::create_drawing),
        )
        .route(
            "/v1/vaults/{vault_id}/entries/rename",
            post(entries::rename_entry),
        )
        .route(
            "/v1/vaults/{vault_id}/entries/move",
            post(entries::move_entries),
        )
        .route(
            "/v1/vaults/{vault_id}/entries/trash",
            post(entries::trash_entries),
        )
        .route("/v1/vaults/{vault_id}/trash", get(entries::list_trash))
        .route(
            "/v1/vaults/{vault_id}/trash/{trash_id}/restore",
            post(entries::restore_trash),
        )
        // --- Attachments ---
        .route(
            "/v1/vaults/{vault_id}/attachments",
            get(attachments::list_attachments).post(attachments::import_attachment),
        )
        .route(
            "/v1/vaults/{vault_id}/attachments/{*path}",
            get(attachments::get_attachment).put(attachments::put_attachment),
        )
        // --- Search, Query, Dataview, Link Resolution ---
        .route(
            "/v1/vaults/{vault_id}/search/files",
            get(search::search_files),
        )
        .route(
            "/v1/vaults/{vault_id}/search/query",
            post(search::search_query),
        )
        .route(
            "/v1/vaults/{vault_id}/dataview/evaluate",
            post(search::evaluate_dataview),
        )
        .route(
            "/v1/vaults/{vault_id}/links/resolve",
            post(search::resolve_link),
        )
        // --- Knowledge Graph ---
        .route(
            "/v1/vaults/{vault_id}/graph",
            post(graph::graph_global).get(graph::graph_global),
        )
        .route(
            "/v1/vaults/{vault_id}/graph/local",
            post(graph::graph_local),
        )
        .route(
            "/v1/vaults/{vault_id}/graph/facets",
            get(graph::graph_facets),
        )
        // --- Note Aids ---
        .route(
            "/v1/vaults/{vault_id}/templates",
            get(note_aids::list_templates),
        )
        .route(
            "/v1/vaults/{vault_id}/templates/render",
            post(note_aids::render_template),
        )
        .route(
            "/v1/vaults/{vault_id}/daily",
            post(note_aids::open_or_create_daily),
        )
        .route(
            "/v1/vaults/{vault_id}/periodic/{periodicity}",
            post(note_aids::open_or_create_periodic),
        )
        .route(
            "/v1/vaults/{vault_id}/unique",
            post(note_aids::create_unique_note),
        )
        .route(
            "/v1/vaults/{vault_id}/random",
            get(note_aids::pick_random_note),
        )
        // --- File Recovery ---
        .route(
            "/v1/vaults/{vault_id}/recovery",
            delete(recovery::clear_recovery),
        )
        .route(
            "/v1/vaults/{vault_id}/recovery/files",
            get(recovery::list_recovery_files),
        )
        .route(
            "/v1/vaults/{vault_id}/recovery/files/{*rest}",
            get(recovery::get_recovery_file_dispatch).post(recovery::post_recovery_file_dispatch),
        )
        // --- Vault State (Bookmarks, Explorer Order, Workspaces, Table Layouts) ---
        .route(
            "/v1/vaults/{vault_id}/bookmarks",
            get(vault_state::get_bookmarks)
                .post(vault_state::add_bookmark)
                .put(vault_state::put_bookmarks),
        )
        .route(
            "/v1/vaults/{vault_id}/bookmarks/{index}",
            patch(vault_state::patch_bookmark).delete(vault_state::delete_bookmark),
        )
        .route(
            "/v1/vaults/{vault_id}/explorer-order",
            get(vault_state::get_explorer_order).put(vault_state::put_explorer_order),
        )
        .route(
            "/v1/vaults/{vault_id}/workspaces",
            get(vault_state::list_workspaces),
        )
        .route(
            "/v1/vaults/{vault_id}/workspaces/{name}",
            get(vault_state::get_workspace)
                .put(vault_state::put_workspace)
                .delete(vault_state::delete_workspace),
        )
        .route(
            "/v1/vaults/{vault_id}/workspaces/{name}/activate",
            post(vault_state::activate_workspace),
        )
        .route(
            "/v1/vaults/{vault_id}/table-layouts",
            get(vault_state::get_table_layouts).put(vault_state::put_table_layouts),
        )
        // --- Collaborative WS, Sessions, Presence, Advisory Locks ---
        .route("/v1/vaults/{vault_id}/collab/ws", get(collab::collab_ws))
        .route(
            "/v1/vaults/{vault_id}/collab/sessions",
            get(collab::list_collab_sessions),
        )
        .route(
            "/v1/vaults/{vault_id}/presence",
            get(collab::get_presence).put(collab::set_presence),
        )
        .route("/v1/vaults/{vault_id}/locks", get(collab::list_locks))
        .route(
            "/v1/vaults/{vault_id}/locks/{*path}",
            post(collab::acquire_lock).delete(collab::release_lock),
        );

    if let Some(mcp) = mcp_router {
        router = router.merge(mcp);
    }

    let cfg_for_cors = state.config.clone();
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin: &HeaderValue, _| {
            origin
                .to_str()
                .ok()
                .is_some_and(|o| cfg_for_cors.is_allowed_origin(Some(o)))
        }))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            header::ACCEPT,
            header::IF_MATCH,
            header::IF_NONE_MATCH,
            HeaderName::from_static("mcp-protocol-version"),
            HeaderName::from_static("mcp-session-id"),
            HeaderName::from_static("last-event-id"),
            HeaderName::from_static("x-rustidian-lock-id"),
            HeaderName::from_static("x-rustidian-mutation-id"),
        ])
        .expose_headers([
            header::ETAG,
            header::WWW_AUTHENTICATE,
            HeaderName::from_static("mcp-session-id"),
            HeaderName::from_static("mcp-protocol-version"),
        ]);

    router
        .layer(DefaultBodyLimit::max(max_body))
        .layer(cors)
        .with_state(state)
}
