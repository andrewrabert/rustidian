//! MCP Streamable HTTP transport mounted at `/mcp`, built directly on
//! `rmcp::transport::streamable_http_server::StreamableHttpService`.
//!
//! Layers Rustidian's normative security & OAuth 2.1 defenses directly in front of `rmcp`:
//! - Strict `Origin` DNS-rebinding defense even in `auth_mode = "none"` (`403 Forbidden`)
//! - RFC 8707 `aud = <base>/mcp` + RFC 9728 `WWW-Authenticate` authentication (`401`)
//! - Pre-flight OAuth scope step-up (`403 insufficient_scope` with MCP `WWW-Authenticate`)
//! - Cross-caller `Mcp-Session-Id` ownership binding (`403 Forbidden`)

use crate::{
    auth::{AuthContext, ResourceKind},
    error::ApiError,
    mcp::dispatch::{RustidianMcpHandler, required_scopes_for_jsonrpc_body},
    state::AppState,
};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{HeaderName, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use rustidian_protocol::{AuthMode, OAuthScope, ProblemDetails};
use std::{sync::Arc, time::Duration};
use url::Url;

const HDR_MCP_SESSION_ID: HeaderName = HeaderName::from_static("mcp-session-id");

/// Builds the Streamable HTTP `/mcp` sub-router backed by `rmcp::StreamableHttpService`.
pub fn router() -> Router<Arc<AppState>> {
    Router::new().route("/mcp", any(handle_mcp_http))
}

fn build_rmcp_http_service(
    state: Arc<AppState>,
) -> StreamableHttpService<RustidianMcpHandler, LocalSessionManager> {
    let mut allowed_hosts = vec![
        "localhost".to_owned(),
        "127.0.0.1".to_owned(),
        "::1".to_owned(),
    ];
    if let Some(raw) = state.config.public_base_url.as_deref()
        && let Ok(parsed) = Url::parse(raw)
        && let Some(host) = parsed.host_str()
    {
        allowed_hosts.push(host.to_owned());
        if let Some(port) = parsed.port() {
            allowed_hosts.push(format!("{host}:{port}"));
        }
    }

    let max_body = (state
        .config
        .limits
        .max_attachment_bytes
        .max(state.config.limits.max_note_bytes) as usize)
        .saturating_add(1024 * 1024);

    let cfg = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(true)
        .with_sse_keep_alive(Some(Duration::from_secs(20)))
        .with_sse_retry(Some(Duration::from_secs(3)))
        .with_allowed_hosts(allowed_hosts)
        // Origin validation is enforced strictly by Rustidian's `is_allowed_origin` guard below
        // (supporting loopback any-port + public_base_url + explicit allowed_origins even in auth_mode=none).
        .disable_allowed_origins()
        .with_max_request_body_bytes(max_body);

    let session_mgr = state.mcp_sessions.rmcp_session_manager();
    let state_for_factory = Arc::clone(&state);
    StreamableHttpService::new(
        move || {
            Ok(RustidianMcpHandler::new(
                Arc::clone(&state_for_factory),
                AuthContext::local_synthetic(),
            ))
        },
        session_mgr,
        cfg,
    )
}

async fn handle_mcp_http(State(state): State<Arc<AppState>>, mut req: Request) -> Response {
    // 1. Strict Origin DNS-rebinding defense EVEN in `AuthMode::None`.
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok());
    if !state.config.is_allowed_origin(origin) {
        return ApiError::forbidden("Disallowed MCP Origin header.").into_response();
    }

    // 2. Authenticate via RFC 8707 `aud = <base>/mcp` and RFC 9728 `WWW-Authenticate`.
    let ctx = match state
        .auth
        .authenticate(req.headers(), ResourceKind::Mcp)
        .await
    {
        Ok(c) => c,
        Err(err) => return err.into_response(),
    };

    // 3. Enforce cross-caller `Mcp-Session-Id` ownership binding (`403 Forbidden`).
    let incoming_session_id = req
        .headers()
        .get(&HDR_MCP_SESSION_ID)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    if let Some(ref sid) = incoming_session_id
        && !state
            .mcp_sessions
            .is_session_owner_allowed(sid, &ctx, state.config.auth_mode)
    {
        return ApiError::forbidden("Mcp-Session-Id is bound to a different caller.")
            .into_response();
    }

    // 4. On `POST /mcp` when auth is enabled, enforce pre-flight OAuth scope step-up so
    //    missing scopes return HTTP `403 Forbidden` with RFC 9728 `WWW-Authenticate` before
    //    `rmcp` commits an SSE `200 OK` response stream.
    let method = req.method().clone();
    if method == Method::POST && state.config.auth_mode != AuthMode::None {
        let max_body = (state
            .config
            .limits
            .max_attachment_bytes
            .max(state.config.limits.max_note_bytes) as usize)
            .saturating_add(1024 * 1024);
        let (parts, body) = req.into_parts();
        let bytes = match to_bytes(body, max_body).await {
            Ok(b) => b,
            Err(_) => {
                return ApiError::payload_too_large("MCP request body exceeds configured limit.")
                    .into_response();
            }
        };

        if let Some(required_scopes) = required_scopes_for_jsonrpc_body(&bytes) {
            let missing: Vec<OAuthScope> = required_scopes
                .into_iter()
                .filter(|s| !ctx.has_scope(*s))
                .collect();
            if !missing.is_empty() {
                let problem = ProblemDetails::insufficient_scope(
                    format!(
                        "Operation requires OAuth scope(s): {}.",
                        missing
                            .iter()
                            .map(|s| s.as_str())
                            .collect::<Vec<_>>()
                            .join(" ")
                    ),
                    missing.clone(),
                );
                let www = state.auth.www_authenticate_header(
                    ResourceKind::Mcp,
                    Some("insufficient_scope"),
                    None,
                    &missing,
                );
                return ApiError::new(problem)
                    .with_www_authenticate(www)
                    .into_response();
            }
        }
        req = Request::from_parts(parts, Body::from(bytes));
    }

    // Inject verified `AuthContext` into request extensions so `rmcp` passes it via `Parts`.
    req.extensions_mut().insert(ctx.clone());

    // 5. Delegate protocol handling, session lifecycle, SSE streaming, and Last-Event-ID
    //    resume directly to `rmcp::transport::streamable_http_server::StreamableHttpService`.
    let svc = build_rmcp_http_service(Arc::clone(&state));
    let rmcp_resp = svc.handle(req).await;

    // Track newly issued `Mcp-Session-Id` ownership on `initialize`, and clean up on `DELETE`.
    if method == Method::POST
        && incoming_session_id.is_none()
        && rmcp_resp.status().is_success()
        && let Some(new_sid) = rmcp_resp
            .headers()
            .get(&HDR_MCP_SESSION_ID)
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.is_empty())
    {
        state
            .mcp_sessions
            .bind_session_owner(new_sid.to_owned(), &ctx);
    }

    if method == Method::DELETE && rmcp_resp.status().is_success() {
        if let Some(ref sid) = incoming_session_id {
            state.mcp_sessions.remove_session_owner(sid);
        }
        return StatusCode::NO_CONTENT.into_response();
    }

    let (parts, body) = rmcp_resp.into_parts();
    Response::from_parts(parts, Body::new(body))
}
